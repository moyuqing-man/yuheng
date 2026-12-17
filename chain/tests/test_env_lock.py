# -*- coding: utf-8 -*-
"""WP12 环境锁的纯标准库回归测试（不依赖已安装的 cv2 / OCP）。"""
from __future__ import annotations

import contextlib
import io
import json
import os
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "chain"))

import env_lock as el  # noqa: E402


def pinned_versions() -> dict[str, str]:
    return {spec["name"]: spec.get("pin", "") for spec in el.CORE}


class EnvLockTest(unittest.TestCase):
    def test_lock_parser_keeps_duplicate_opencv_entries(self) -> None:
        lock = Path(self.id().split(".")[-1] + ".lock")
        try:
            lock.write_text(
                "opencv-contrib-python==5.1.0.95\n"
                "opencv-python==5.0.0.93\n"
                "numpy==2.3.4\n",
                encoding="utf-8",
            )
            entries = el.parse_lock_entries(str(lock))
        finally:
            lock.unlink(missing_ok=True)
        self.assertEqual(len(entries), 3)
        conflicts = el.opencv_lock_conflicts(entries)
        self.assertEqual(
            conflicts,
            ["opencv-contrib-python", "opencv-python"],
        )

    def test_contrib_headless_and_contrib_gui_conflict_is_detected(self) -> None:
        result = el.check_opencv(
            {
                "opencv-contrib-python": "5.1.0.95",
                "opencv-contrib-python-headless": "5.1.0.95",
            },
            pinned_versions(),
            "lineart",
        )
        self.assertEqual(result["status"], "conflict")
        self.assertIn("opencv-contrib-python-headless", result["installed"])
        self.assertTrue(result["fatal"])

    def test_two_contrib_distributions_conflict_in_lock(self) -> None:
        entries = [
            {"name": "opencv-contrib-python", "version": "5.1.0.95", "line": 1},
            {"name": "opencv-contrib-python-headless", "version": "5.1.0.95", "line": 2},
        ]
        self.assertEqual(
            el.opencv_lock_conflicts(entries),
            ["opencv-contrib-python", "opencv-contrib-python-headless"],
        )

    def test_installed_opencv_conflict_is_fatal_even_if_cv2_imports(self) -> None:
        installed = {
            "opencv-contrib-python": "5.1.0.95",
            "opencv-python": "5.0.0.93",
            "opencv-python-headless": "5.0.0.93",
        }
        result = el.check_opencv(installed, pinned_versions(), "lineart")
        self.assertEqual(result["status"], "conflict")
        self.assertTrue(result["fatal"])
        self.assertIn("重建 venv", result["message"])

    def test_lock_opencv_conflict_is_fatal_even_with_one_installed_dist(self) -> None:
        result = el.check_opencv(
            {"opencv-contrib-python": "5.1.0.95"},
            pinned_versions(),
            "lineart",
            lock_conflicts=["opencv-contrib-python", "opencv-python-headless"],
        )
        self.assertEqual(result["status"], "lock_conflict")
        self.assertTrue(result["fatal"])

    def test_headless_only_does_not_satisfy_contrib_lineart(self) -> None:
        result = el.check_opencv(
            {"opencv-python-headless": "5.1.0.95"},
            pinned_versions(),
            "lineart",
        )
        self.assertEqual(result["status"], "wrong_distribution")
        self.assertTrue(result["fatal"])
        self.assertEqual(result["required"], "opencv-contrib-python")

    def test_conflict_skips_cv2_import_entirely(self) -> None:
        installed = {
            "opencv-contrib-python": "5.1.0.95",
            "opencv-python": "5.0.0.93",
        }
        def no_cv2_import(module):
            self.assertNotEqual(module, "cv2", "conflict must fail before importing cv2")
            return True, ""

        with mock.patch.object(el, "import_ok", side_effect=no_cv2_import):
            states = el.scenario_states(
                "lineart",
                pins=pinned_versions(),
                installed=installed,
                skip_import=False,
                python_version=(3, 11, 4),
            )
        self.assertEqual(states["lineart"]["state"], "unmet")
        self.assertIn("opencv-distribution", states["lineart"]["bad"])

    def test_single_contrib_distribution_is_accepted(self) -> None:
        result = el.check_opencv(
            {"opencv-contrib-python": "5.1.0.95"},
            pinned_versions(),
            "full",
        )
        self.assertEqual(result["status"], "ok")
        self.assertFalse(result["fatal"])

    def test_profiles_have_distinct_requirements(self) -> None:
        self.assertEqual(
            [s["name"] for s in el.profile_specs("lineart")],
            ["numpy", "opencv-contrib-python", "pillow"],
        )
        model3d = [s["name"] for s in el.profile_specs("model3d")]
        self.assertIn("scipy", model3d)
        self.assertIn("pillow", model3d)
        self.assertNotIn("opencv-contrib-python", model3d)
        self.assertNotIn("cadquery-ocp", model3d)
        self.assertEqual(el.profile_specs("core"), [])
        self.assertIn("cadquery-ocp", [s["name"] for s in el.profile_specs("step")])

    def test_python_core_allows_310_but_locked_profiles_require_311(self) -> None:
        core = el.python_check((3, 10, 11), "core")
        self.assertEqual(core["status"], "ok")
        full = el.python_check((3, 10, 11), "full")
        self.assertEqual(full["status"], "too_old")
        self.assertFalse(full["ok"])
        verified = el.python_check((3, 11, 4), "lineart")
        self.assertEqual(verified["status"], "ok")
        self.assertTrue(verified["verified"])

    def test_python_312_is_not_treated_as_verified_for_advanced_profiles(self) -> None:
        core = el.python_check((3, 12, 7), "core")
        self.assertEqual(core["status"], "ok")
        lineart = el.python_check((3, 12, 7), "lineart")
        self.assertEqual(lineart["status"], "unverified")
        self.assertFalse(lineart["ok"])
        allowed = el.python_check(
            (3, 12, 7), "lineart", allow_unverified=True
        )
        self.assertEqual(allowed["status"], "ok")
        self.assertFalse(allowed["verified"])

    def test_missing_lock_file_is_explicit_and_strict_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            missing = Path(td) / "does-not-exist.lock"
            result = el.read_lock_state(str(missing))
            self.assertFalse(result["readable"])
            self.assertEqual(result["error_code"], "lock_not_found")
            with mock.patch.object(el, "pkg_version", return_value="2.3.4"):
                rows = el.evaluate_profile(
                    "lineart",
                    pins={},
                    installed=pinned_versions(),
                    skip_import=True,
                    lock_state=result,
                )
            self.assertTrue(all(row["status"] == "lock_unreadable" for row in rows))

    def test_missing_required_pillow_exact_pin_is_not_masked_by_builtin(self) -> None:
        pins = pinned_versions()
        pins.pop("pillow")
        rows = el.evaluate_profile(
            "lineart",
            pins=pins,
            installed=pinned_versions(),
            skip_import=True,
        )
        pillow = next(row for row in rows if row["name"] == "pillow")
        self.assertEqual(pillow["status"], "lock_entry_missing")
        self.assertIsNone(pillow["pinned"])
        self.assertFalse(pillow["ok"])

    def test_malformed_lock_entry_is_reported_and_strict_cli_fails(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            lock = Path(td) / "broken.lock"
            lock.write_text(
                "numpy==2.3.4\nthis line is not a requirement\npillow>=10.0\n",
                encoding="utf-8",
            )
            state = el.read_lock_state(str(lock))
            self.assertTrue(state["readable"])
            self.assertEqual(state["error_code"], "lock_entries_invalid")
            self.assertEqual(len(state["invalid_lines"]), 2)
            out = Path(td) / "env.json"
            code = el.main([
                "--strict", "--profile", "lineart", "--lock", str(lock),
                "--out", str(out), "--no-interpreters", "--skip-import",
            ])
            self.assertEqual(code, 1)
            payload = json.loads(out.read_text(encoding="utf-8"))
            self.assertFalse(payload["lock"]["valid"])
            self.assertFalse(payload["summary"]["pass"])

    def test_core_strict_requires_readable_valid_lock_file(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            missing = root / "missing.lock"
            broken = root / "broken.lock"
            broken.write_text("not-an-exact-pin\n", encoding="utf-8")
            valid = root / "valid.lock"
            valid.write_text("# core requires a readable lock, but no package entries\n", encoding="utf-8")

            for lock in (missing, broken):
                with self.subTest(lock=lock.name):
                    out = root / f"{lock.stem}.json"
                    code = el.main([
                        "--strict", "--profile", "core", "--lock", str(lock),
                        "--out", str(out), "--no-interpreters",
                    ])
                    self.assertEqual(code, 1)
                    payload = json.loads(out.read_text(encoding="utf-8"))
                    self.assertFalse(payload["lock"]["valid"])
                    self.assertFalse(payload["summary"]["pass"])
                    self.assertEqual(payload["scenarios"]["core"]["state"], "unmet")
                    self.assertIn("lock", payload["scenarios"]["core"]["bad"])

            out = root / "valid.json"
            code = el.main([
                "--strict", "--profile", "core", "--lock", str(valid),
                "--out", str(out), "--no-interpreters",
            ])
            self.assertEqual(code, 0)
            payload = json.loads(out.read_text(encoding="utf-8"))
            self.assertTrue(payload["lock"]["valid"])
            self.assertTrue(payload["summary"]["pass"])

    def test_version_drift_is_bad_for_selected_profile(self) -> None:
        installed = pinned_versions()
        installed["numpy"] = "2.3.3"
        rows = el.evaluate_profile(
            "lineart",
            pins=pinned_versions(),
            installed=installed,
            import_results={},
            skip_import=True,
        )
        numpy = next(row for row in rows if row["name"] == "numpy")
        self.assertEqual(numpy["status"], "version_drift")
        self.assertFalse(numpy["ok"])

    def test_skipped_import_is_not_reported_as_verified(self) -> None:
        rows = el.evaluate_profile(
            "lineart",
            pins=pinned_versions(),
            installed=pinned_versions(),
            import_results={},
            skip_import=True,
        )
        self.assertTrue(rows)
        self.assertTrue(all(row["status"] == "import_skipped" for row in rows))
        self.assertTrue(all(not row["ok"] for row in rows))

    def test_full_requirements_exclude_optional_packages(self) -> None:
        entries = [
            {"name": spec["name"], "version": spec["pin"]}
            for spec in el.CORE
        ] + [{"name": "networkx", "version": "3.6.1"}]
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            self.assertEqual(el.print_requirements("full", entries), 0)
        printed = stdout.getvalue()
        self.assertIn("numpy==", printed)
        self.assertIn("cadquery-ocp==", printed)
        self.assertNotIn("networkx==", printed)

    def test_successful_full_imports_verify_subset_scenarios(self) -> None:
        results = {spec["name"]: (True, "") for spec in el.CORE if spec.get("import")}
        states = el.scenario_states(
            "full",
            pins=pinned_versions(),
            installed=pinned_versions(),
            import_results=results,
            skip_import=False,
            python_version=(3, 11, 4),
        )
        self.assertEqual(states["full"]["state"], "ok")
        self.assertEqual(states["lineart"]["state"], "ok")
        self.assertEqual(states["model3d"]["state"], "ok")
        self.assertEqual(states["step"]["state"], "ok")

    def test_ocp_candidates_prioritize_override_current_and_project_venv(self) -> None:
        import importlib.util

        cad_path = ROOT / "engine" / "skills" / "product-chain" / "scripts" / "cad_core.py"
        spec = importlib.util.spec_from_file_location("wp12_cad_core", cad_path)
        self.assertIsNotNone(spec and spec.loader)
        cad_core = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cad_core)

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            venv = root / ".venv" / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
            venv.parent.mkdir(parents=True)
            venv.write_bytes(b"")
            with mock.patch.dict(os.environ, {"YUHENG_PYTHON": "C:/custom/python.exe"}, clear=False), \
                 mock.patch.object(cad_core, "REPO_ROOT", str(root)), \
                 mock.patch.object(
                     cad_core.shutil, "which",
                     side_effect=lambda exe: "C:/Windows/py.exe" if exe == "py" else None,
                 ):
                candidates = cad_core._python_candidates(probe_current=False)
        self.assertEqual(candidates[0], ["C:/custom/python.exe"])
        self.assertIn([str(venv)], candidates)
        self.assertLess(candidates.index([str(venv)]), len(candidates) - 1)
        self.assertEqual(len(candidates), len({tuple(cmd) for cmd in candidates}))

    def test_find_ocp_probe_never_executes_target_script(self) -> None:
        import importlib.util

        cad_path = ROOT / "engine" / "skills" / "product-chain" / "scripts" / "cad_core.py"
        spec = importlib.util.spec_from_file_location("wp12_cad_core_probe", cad_path)
        cad_core = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cad_core)
        proc = mock.Mock(returncode=0, stdout="8.0.1.1.0\n", stderr="")
        with mock.patch.object(cad_core, "_from_config", return_value={}), \
             mock.patch.object(cad_core, "_python_candidates", return_value=[["python42"]]), \
             mock.patch.object(cad_core.subprocess, "run", return_value=proc) as run:
            result = cad_core.find_ocp()
        self.assertEqual(result["status"], "ready")
        argv = run.call_args.args[0]
        self.assertEqual(argv, ["python42", "-c", cad_core.OCP_PROBE])
        self.assertFalse(any(arg.endswith("pmi_export.py") for arg in argv))

    def test_step_import_check_does_not_claim_functional_verification(self) -> None:
        results = {spec["name"]: (True, "") for spec in el.CORE if spec.get("import")}
        states = el.scenario_states(
            "step",
            pins=pinned_versions(),
            installed=pinned_versions(),
            import_results=results,
            skip_import=False,
            python_version=(3, 11, 4),
        )
        step = states["step"]
        self.assertTrue(step["python"]["verified"])
        self.assertEqual(
            step["python"]["verified_scope"], "python-version-baseline-only"
        )
        self.assertFalse(step["functional_verified"])
        self.assertEqual(step["validation"], "import-only/not-clean-verified")
        self.assertIn("真实 STEP", step["functional_note"])

    def test_run_chain_explicit_and_project_venv_precede_py_launcher(self) -> None:
        import run_chain

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            exe = root / ".venv" / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
            exe.parent.mkdir(parents=True)
            exe.write_bytes(b"")
            old_root = run_chain.ROOT
            old_env = os.environ.pop("YUHENG_PYTHON", None)
            try:
                run_chain.ROOT = root
                self.assertEqual(run_chain.resolve_interpreter(), str(exe))
                override = root / "custom-python"
                os.environ["YUHENG_PYTHON"] = str(override)
                self.assertEqual(run_chain.resolve_interpreter(), str(override))
            finally:
                run_chain.ROOT = old_root
                if old_env is None:
                    os.environ.pop("YUHENG_PYTHON", None)
                else:
                    os.environ["YUHENG_PYTHON"] = old_env

    def test_scenario_summary_reports_unmet_and_not_checked_separately(self) -> None:
        installed = pinned_versions()
        installed.pop("scipy")
        installed.pop("cadquery-ocp")
        installed.pop("cadquery-ocp-proxy", None)
        states = el.scenario_states(
            "lineart",
            pins=pinned_versions(),
            installed=installed,
            import_results={},
            skip_import=True,
            python_version=(3, 11, 4),
        )
        self.assertEqual(states["lineart"]["state"], "not_checked")
        self.assertFalse(states["model3d"]["satisfied"])
        self.assertIn("scipy", states["model3d"]["missing"])
        self.assertFalse(states["step"]["satisfied"])
        self.assertIn("cadquery-ocp", states["step"]["missing"])
        self.assertFalse(states["full"]["satisfied"])
        self.assertTrue(states["core"]["satisfied"])


if __name__ == "__main__":
    unittest.main()
