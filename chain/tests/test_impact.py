# -*- coding: utf-8 -*-
"""PC-37 影响面增量重算用例：改 spec → 下游闭包；未改输入不重算（cached）；impact.json 可查。"""
from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "chain"))
import impact  # noqa: E402

MINI_DEPS = {
    "nodes": [
        {"id": "a", "label": "A", "inputs": [], "outputs": ["{run}/a.txt"], "cmd": "make a"},
        {"id": "b", "label": "B", "inputs": ["a"], "outputs": ["{run}/b.txt"], "cmd": "make b"},
        {"id": "c", "label": "C", "inputs": ["b"], "outputs": ["{run}/c.txt"], "cmd": "make c"},
        {"id": "x", "label": "X", "inputs": [], "outputs": ["{run}/x.txt"], "cmd": "make x"},
        {"id": "y", "label": "Y", "inputs": ["x"], "outputs": ["{run}/y.txt"], "cmd": "make y"},
    ]
}


class ImpactTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.run = "work/r1"
        run_dir = self.root / self.run
        run_dir.mkdir(parents=True)
        for f in ("a", "b", "c", "x", "y"):
            (run_dir / f"{f}.txt").write_text(f"{f}-v1", encoding="utf-8")
        self.state = run_dir / "impact_state.json"
        self.out = run_dir / "impact.json"
        self.tokens = {"run": self.run, "spec": "", "package": "", "asset": ""}

    def tearDown(self):
        self.td.cleanup()

    def test_change_a_impacts_downstream_and_keeps_other_cached(self):
        snap = impact.make_snapshot(MINI_DEPS, root=self.root, tokens=self.tokens)
        impact._dump(self.state, snap)
        # 未改任何输入 → cached
        r0 = impact.compute_impact(MINI_DEPS, root=self.root, tokens=self.tokens,
                                   changed=None, state_path=self.state)
        self.assertTrue(r0["cached"])
        self.assertEqual(r0["recompute_order"], [])
        # 改 a.txt → a,b,c 重算；x,y 不受影响走缓存
        (self.root / self.run / "a.txt").write_text("a-v2", encoding="utf-8")
        r1 = impact.compute_impact(MINI_DEPS, root=self.root, tokens=self.tokens,
                                   changed=None, state_path=self.state)
        self.assertFalse(r1["cached"])
        self.assertEqual(r1["changed"], ["a"])
        self.assertEqual(r1["impacted"], ["b", "c"])
        self.assertEqual(r1["recompute_order"], ["a", "b", "c"])
        self.assertEqual(r1["unaffected"], ["x", "y"])
        self.assertTrue(all(d["because"] for d in r1["impacted_detail"]))
        # 应用后再次运行 → 回到 cached（未改输入不重算）
        impact._dump(self.state, impact.make_snapshot(MINI_DEPS, root=self.root, tokens=self.tokens))
        r2 = impact.compute_impact(MINI_DEPS, root=self.root, tokens=self.tokens,
                                   changed=None, state_path=self.state)
        self.assertTrue(r2["cached"])
        self.assertEqual(r2["recompute_order"], [])

    def test_explicit_changed_and_impact_json_cli(self):
        deps_path = self.root / "deps.json"
        deps_path.write_text(json.dumps(MINI_DEPS, ensure_ascii=False), encoding="utf-8")
        cmd = [sys.executable, str(ROOT / "chain" / "impact.py"),
               "--root", str(self.root), "--deps", str(deps_path), "--run", self.run,
               "--changed", "b", "--out", str(self.out), "--state", str(self.state)]
        p = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8")
        self.assertEqual(p.returncode, 0, p.stderr)
        out = json.loads(p.stdout)
        self.assertEqual(out["changed"], ["b"])
        self.assertEqual(out["recompute_order"], ["b", "c"])
        self.assertEqual(out["unaffected"], ["a", "x", "y"])
        data = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertEqual(data["schema"], "yuheng/impact@1")
        self.assertEqual(data["impacted_detail"][1]["node"], "c")
        self.assertIn("b", data["impacted_detail"][1]["because"])

    def test_real_chain_deps_spec_impacts_multiple_downstream(self):
        deps = json.loads((ROOT / "config" / "chain_deps.json").read_text(encoding="utf-8"))
        tokens = {"run": self.run, "spec": "spec/gauss", "package": "output/g", "asset": "gauss"}
        run_dir = self.root / self.run
        (self.root / "spec" / "gauss").mkdir(parents=True)
        (self.root / "spec" / "gauss" / "spec.v1.json").write_text('{"v":"1"}', encoding="utf-8")
        for rel, txt in [
            ("split/parts_split.json", "{}"),
            ("sim/sim_gauss_report.json", "{}"),
            ("print/print_report.json", "{}"),
            ("pcb/pcb_build.json", "{}"),
        ]:
            (run_dir / rel).parent.mkdir(parents=True, exist_ok=True)
            (run_dir / rel).write_text(txt, encoding="utf-8")
        r = impact.compute_impact(deps, root=self.root, tokens=tokens, changed=["spec"])
        self.assertIn("split", r["impacted"])
        self.assertIn("bom", r["impacted"])
        self.assertIn("docs", r["impacted"])
        self.assertIn("package", r["impacted"])
        self.assertGreaterEqual(len(r["impacted"]), 2)
        # 拓扑序里上游在前：spec → split → ... → package
        order = r["recompute_order"]
        self.assertEqual(order[0], "spec")
        self.assertLess(order.index("split"), order.index("docs"))
        self.assertLess(order.index("docs"), order.index("package"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
