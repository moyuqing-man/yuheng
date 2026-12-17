# -*- coding: utf-8 -*-
"""P6 · G7 CLI 最小集成：仅由 fwlab 证据决定新增失败码。"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


class G7CliTest(unittest.TestCase):
    def test_overall_chain_cannot_ignore_failed_g7(self):
        import importlib.util
        script = ROOT / "engine/skills/product-chain/scripts/chain.py"
        spec = importlib.util.spec_from_file_location("product_chain_for_g7", script)
        module = importlib.util.module_from_spec(spec)
        sys.path.insert(0, str(script.parent))
        try:
            spec.loader.exec_module(module)
        finally:
            sys.path.pop(0)
        gates = {"G8": True, "G9": True, "G10": True,
                 "G11": True, "G12": True, "G7": False}
        self.assertFalse(module.overall_chain_pass(gates, True, True, True))
        gates["G7"] = True
        self.assertTrue(module.overall_chain_pass(gates, True, True, True))

    def test_chain_final_fw_sync_is_before_g7_and_not_after(self):
        source = (ROOT / "engine/skills/product-chain/scripts/chain.py").read_text(
            encoding="utf-8"
        )
        g7_run = source.index('g7_argv = [')
        final_sync = source.index("最终证据同步（G7 前）")
        g7_load = source.index('g7 = load_json(g7_path)')
        post_g7 = source.index("G13 总检")
        self.assertLess(final_sync, g7_run)
        self.assertLess(g7_run, g7_load)
        # G7 加载后到 G13 之间不得再调用 fw_package.sync。
        self.assertNotIn("fw_package.sync(", source[g7_load:post_g7])

    def test_cli_profile_firmware_none_suppresses_legacy_firmware_missing(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            work = root / "work/atlas4"
            (work / "firmware").mkdir(parents=True)
            spec = root / "spec"
            gates = root / "gates"
            old_gates = root / "old-gates"
            for path in (spec, gates, old_gates):
                path.mkdir()
            (gates / "G10.json").write_text(json.dumps({"pass": True}), encoding="utf-8")
            profile = root / "none.json"
            profile.write_text(json.dumps({"capabilities": {"firmware": "none"}}),
                               encoding="utf-8")
            out = root / "G7.json"
            env = dict(os.environ)
            env.update({
                "PYTHONPATH": str(ROOT),
                "PRODUCTCHAIN_PROFILE": str(profile),
                "PRODUCTCHAIN_FUNCTIONAL_TEST": "none",
                "PRODUCTCHAIN_SPEC_CHANGE": "none",
            })
            proc = subprocess.run([
                sys.executable,
                str(ROOT / "engine/skills/product-chain/scripts/g7_gate.py"),
                "--work", str(work), "--spec-repo", str(spec),
                "--gates", str(gates), "--old-gates", str(old_gates),
                "--out", str(out), "--project-root", str(root),
            ], cwd=ROOT, env=env, capture_output=True, text=True, timeout=60)
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            gate = json.loads(out.read_text(encoding="utf-8"))
            self.assertTrue(gate["pass"])
            self.assertEqual(gate["stats"]["firmware"], "n/a")

    def test_cli_writes_schema_shape_and_fw_violation(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            work = root / "work/atlas4"
            fw = work / "firmware"
            fw.mkdir(parents=True)
            spec = root / "spec"
            gates = root / "gates"
            old_gates = root / "old-gates"
            for path in (spec, gates, old_gates):
                path.mkdir()
            (gates / "G10.json").write_text(json.dumps({"pass": True}), encoding="utf-8")
            env = dict(os.environ)
            env.update({
                "PYTHONPATH": str(ROOT),
                "PRODUCTCHAIN_FIRMWARE": "on",
                "PRODUCTCHAIN_FUNCTIONAL_TEST": "none",
                "PRODUCTCHAIN_SPEC_CHANGE": "none",
                "PRODUCTCHAIN_FW_SIM_TARGETS": "missing-target",
            })
            out = root / "G7.json"
            out.write_text('{"historical": true}', encoding="utf-8")
            refresh = root / "work/atlas4/g7-refresh.json"
            proc = subprocess.run([
                sys.executable,
                str(ROOT / "engine/skills/product-chain/scripts/g7_gate.py"),
                "--work", str(work), "--spec-repo", str(spec),
                "--gates", str(gates), "--old-gates", str(old_gates),
                "--out", str(out), "--refresh-out", str(refresh),
                "--project-root", str(root),
            ], cwd=ROOT, env=env, capture_output=True, text=True, timeout=60)
            self.assertTrue(refresh.is_file(), proc.stderr + "\nSTDOUT:\n" + proc.stdout)
            self.assertEqual(proc.returncode, 1, proc.stderr + proc.stdout)
            self.assertEqual(json.loads(out.read_text(encoding="utf-8")),
                             {"historical": True})
            gate = json.loads(refresh.read_text(encoding="utf-8"))
            self.assertFalse(gate["pass"])
            self.assertEqual(gate["schema"], "designchain/gate@1")
            self.assertIn("FW_SIM_TARGET_MISSING",
                          [v["code"] for v in gate["violations"]])
            self.assertNotIn("FUNCTIONAL_TEST_MISSING",
                             [v["code"] for v in gate["violations"]])
            self.assertNotIn("SPEC_VERSIONING_MISSING",
                             [v["code"] for v in gate["violations"]])
            self.assertIn("firmware_simulation", gate["stats"])
            self.assertIn("real_flash", gate["stats"])
            self.assertIsInstance(gate["scope"], str)
            self.assertIsInstance(gate["scope_detail"], dict)


if __name__ == "__main__":
    unittest.main()
