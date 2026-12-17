# -*- coding: utf-8 -*-
"""P2：visual 纯演练、三种故障注入、任务/报告/CLI 边界测试。"""
from __future__ import annotations

import io
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from chain.fwlab import cli, common, images, profiles, report, source_hash, tasks  # noqa: E402
from chain.fwlab.runners import visual  # noqa: E402
from chain.tests.test_fwlab_common import target_doc  # noqa: E402


class VisualTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.targets = self.root / "targets"
        self.targets.mkdir()
        self.target = target_doc()
        self.target["flash"].update({
            "requires_package_pin_check": True,
            "package_pin_verified": False,
        })
        self.target["pcb"].update({
            "netlist": None,
            "required_nets": [],
            "board_scope": "esp32s3_bringup_only",
            "pinmap": None,
            "board_pins_header": None,
            "mcu_ref": "U1",
            "required_refs": ["U1"],
            "connectors": {},
        })
        (self.targets / "test-fc405.json").write_text(json.dumps(self.target), encoding="utf-8")
        self.old_env = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets)

        self.fw = self.root / "work/atlas4/firmware"
        (self.fw / "src").mkdir(parents=True)
        (self.fw / "include").mkdir()
        (self.fw / "src/main.c").write_text("int main(void) { return 0; }\n", encoding="utf-8")
        (self.fw / "include/board.h").write_text("#pragma once\n", encoding="utf-8")
        (self.fw / "main.c").write_text("entry\n", encoding="utf-8")
        (self.fw / "build.ps1").write_text("build\n", encoding="utf-8")
        (self.fw / "build").mkdir()
        (self.fw / "build/app.elf").write_bytes(b"synthetic-elf-not-real-target-code")
        self.manifest = images.build_manifest(self.target, self.fw, {"tool": "synthetic"})
        self.manifest_path = self.root / self.target["images"]["manifest"]
        self.manifest_hash = common.sha256_file(self.manifest_path)
        self.image_set = images.image_set_sha256(self.manifest)
        self.fwlab_root = self.fw / "fwlab"
        self.info = {
            "manifest": self.manifest,
            "manifest_sha256": self.manifest_hash,
            "image_set_sha256": self.image_set,
        }
        self.precheck = {
            "ready": True,
            "pcb": {
                "status": "pass", "pass": True, "blocking_codes": [],
                "netlist": None, "package_pin_verified": False,
            },
        }

    def tearDown(self):
        if self.old_env is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_env
        self.td.cleanup()

    def allocate(self, task_id="fw-test-visual"):
        return tasks.allocate_task(self.fwlab_root, self.target["id"], "visual", task_id=task_id)

    def args(self, scenario=None, mode="visual"):
        return type("Args", (), {
            "target": "test-fc405", "mode": mode, "wait": True,
            "scenario": scenario, "work": "work/atlas4", "firmware": None,
            "netlist": None, "port": None, "probe": None,
            "physical_confirm": False, "project_root": str(self.root),
        })()

    def run_doc(self, scenario=None, precheck=None):
        task_id, directory, _ = self.allocate(
            f"fw-visual-{scenario or 'pass'}"
        )
        with mock.patch.object(common, "run_argv", side_effect=AssertionError("visual 不得调用外部进程")):
            doc = visual.run_visual(
                directory, self.target, self.info, precheck or self.precheck,
                scenario=scenario,
            )
        path = report.finalize_report(self.fwlab_root, doc)
        tasks.finish_task(self.fwlab_root, directory, doc, exit_code=0)
        return doc, directory, path

    def test_success_is_visual_only_not_executed_or_g7_eligible(self):
        doc, directory, path = self.run_doc()
        self.assertEqual(doc["verdict"], "pass")
        self.assertFalse(doc["executed"])
        self.assertEqual(doc["evidence_level"], "visual_only")
        self.assertFalse(doc["g7_eligible"])
        self.assertEqual(doc["scope"]["simulated"], [])
        self.assertFalse(doc["scope"]["physical_flash"])
        self.assertFalse(doc["scope"]["physical_power_on"])
        self.assertEqual(doc["tool"], {
            "name": "visual", "version": "built-in", "path_kind": "configured",
            "command_argv": [], "timeout_s": None,
        })
        self.assertEqual(len(doc["checks"]), 6)
        self.assertTrue(all(check["pass"] for check in doc["checks"]))
        self.assertTrue(doc["extra"]["demo_completed"])
        self.assertNotIn("FW-IMG-01", [check["id"] for check in doc["checks"]])
        self.assertNotIn("FW-SIM-02", [check["id"] for check in doc["checks"]])
        log = directory / "logs/visual.log"
        text = log.read_text(encoding="utf-8")
        self.assertIn("[VISUAL-ONLY]", text)
        self.assertIn("演练，未操作硬件", text)
        self.assertIn("擦除", text)
        self.assertIn("写入", text)
        self.assertIn("读回", text)
        self.assertEqual(doc["logs"][0]["sha256"], common.sha256_file(log))
        self.assertEqual(doc["logs"][0]["size_bytes"], log.stat().st_size)
        self.assertEqual(report.validate_report_shape(doc), [])
        latest = common.read_json(self.fwlab_root / "latest.json")
        self.assertEqual(latest["targets"][self.target["id"]]["verdict"], "pass")
        task = common.read_json(directory / "task.json")
        self.assertEqual(task["state"], "succeeded")
        self.assertEqual(task["report_path"], f"tasks/{directory.name}/report.json")
        verified = report.verify_latest(
            self.fwlab_root, self.target["id"], self.root,
            firmware_root=self.fw, validation_mode="workspace",
        )
        self.assertTrue(verified.ok, verified.violations)

    def test_three_fault_scenarios_fail_at_expected_stage_and_record_scenario(self):
        expected = {
            "wrong_chip": "prepare",
            "hash_mismatch": "image",
            "missing_swd": "pcb",
        }
        for scenario, stage in expected.items():
            with self.subTest(scenario=scenario):
                doc, directory, _path = self.run_doc(scenario)
                self.assertEqual(doc["verdict"], "fail")
                self.assertFalse(doc["executed"])
                self.assertFalse(doc["g7_eligible"])
                self.assertEqual(doc["extra"]["scenario"], scenario)
                self.assertEqual(doc["extra"]["failed_stage"], stage)
                self.assertEqual(doc["error"]["code"], {
                    "wrong_chip": "FW_CHIP_MISMATCH",
                    "hash_mismatch": "FW_IMAGE_HASH_MISMATCH",
                    "missing_swd": "FW_SWD_MISSING",
                }[scenario])
                self.assertFalse(next(c for c in doc["checks"] if c["id"] == f"FW-VIS-{stage.upper()}")["pass"]
                                 if stage != "prepare" else
                                 next(c for c in doc["checks"] if c["id"] == "FW-VIS-PREPARE")["pass"])
                self.assertIn("[VISUAL-ONLY]", (directory / "logs/visual.log").read_text(encoding="utf-8"))
                self.assertEqual(report.validate_report_shape(doc), [])

    def test_real_pcb_precheck_failure_keeps_failure_and_completes_demo(self):
        precheck = {
            "ready": False,
            "pcb": {
                "status": "fail", "pass": False,
                "blocking_codes": ["FW_SWD_MISSING", "FW_PCB_CHECK_FAILED"],
                "checks": [{"pass": False, "detail": "J8.5 GND missing"}],
                "netlist": None,
            },
        }
        doc, directory, _ = self.run_doc(precheck=precheck)
        self.assertEqual(doc["verdict"], "fail")
        self.assertEqual(doc["extra"]["failed_stage"], "pcb")
        self.assertEqual(doc["error"]["code"], "FW_SWD_MISSING")
        self.assertFalse(next(c for c in doc["checks"] if c["id"] == "FW-VIS-PCB")["pass"])
        for stage in ("ERASE", "WRITE", "VERIFY"):
            self.assertTrue(next(c for c in doc["checks"] if c["id"] == f"FW-VIS-{stage}")["pass"])
        self.assertTrue(doc["extra"]["demo_completed"])
        self.assertFalse(doc["g7_eligible"])

    def test_cli_run_wait_writes_task_report_and_does_not_fallback_for_simulate(self):
        stdout = io.StringIO()
        stderr = io.StringIO()
        argv = [
            "run", "--target", "test-fc405", "--mode", "visual", "--wait",
            "--work", "work/atlas4", "--json", "--project-root", str(self.root),
        ]
        with redirect_stdout(stdout), redirect_stderr(stderr), \
             mock.patch.object(common, "run_argv", side_effect=AssertionError("no subprocess")):
            code = cli.main(argv)
        payload = json.loads(stdout.getvalue().strip())
        self.assertEqual(code, 0, stderr.getvalue())
        self.assertTrue(payload["ok"])
        data = payload["data"]
        self.assertTrue(data["task_id"].startswith("fw-"))
        self.assertEqual(data["verdict"], "pass")
        self.assertFalse(data["g7_eligible"])
        task_dir = self.fwlab_root / "tasks" / data["task_id"]
        self.assertTrue((task_dir / "task.json").is_file())
        self.assertTrue((task_dir / "report.json").is_file())

        # simulate 后端未实现/平台缺失必须 blocked + 退出 3，不能转 visual。
        argv[argv.index("visual")] = "simulate"
        with redirect_stdout(stdout), redirect_stderr(stderr):
            code = cli.main(argv)
        text = stdout.getvalue().strip()
        payload = json.loads(text[text.rfind('{"ok"'):])
        self.assertEqual(code, 3)
        self.assertFalse(payload["ok"])
        self.assertEqual(payload["error"]["code"], "FW_TOOL_MISSING")
        self.assertEqual(payload["error"]["verdict"], "blocked")
        self.assertEqual(payload["error"]["report"]["evidence_level"], "none")
        self.assertTrue(payload["error"]["task_id"])
        self.assertTrue(payload["error"]["report_path"])

    def test_missing_manifest_allows_visual_nonpass_report_and_null_latest(self):
        self.manifest_path.unlink()
        with mock.patch.object(common, "run_argv", side_effect=AssertionError("no subprocess")):
            data = cli.command_run(self.args())
        self.assertEqual(data["verdict"], "blocked")
        self.assertTrue(data["report"]["extra"]["demo_completed"])
        image = data["report"]["image"]
        for field in ("manifest_sha256", "image_set_sha256", "source_set_sha256"):
            # source hash can still be computed; manifest/image_set must be null.
            if field != "source_set_sha256":
                self.assertIsNone(image[field])
        self.assertEqual(report.validate_report_shape(data["report"]), [])
        latest = common.read_json(self.fwlab_root / "latest.json")
        summary = latest["targets"]["test-fc405"]
        self.assertIsNone(summary["image_set_sha256"])
        doc, path, _ = report.read_latest_report(self.fwlab_root, "test-fc405")
        self.assertEqual(doc["report_id"], data["task_id"])
        verification = report.verify_latest(
            self.fwlab_root, "test-fc405", self.root, firmware_root=self.fw
        )
        self.assertFalse(verification.ok)
        self.assertTrue(any("null" in item or "哈希" in item for item in verification.violations))
        task_doc = common.read_json(self.fwlab_root / "tasks" / data["task_id"] / "task.json")
        self.assertEqual(task_doc["state"], "failed")
        self.assertIsNotNone(task_doc["finished_at"])
        self.assertEqual(task_doc["report_path"], f"tasks/{data['task_id']}/report.json")

    def test_all_scenarios_without_manifest_reach_their_own_stage(self):
        self.manifest_path.unlink()
        expected = {
            "wrong_chip": ("prepare", "FW_CHIP_MISMATCH"),
            "hash_mismatch": ("image", "FW_IMAGE_HASH_MISMATCH"),
            "missing_swd": ("pcb", "FW_SWD_MISSING"),
        }
        for scenario, (stage, code) in expected.items():
            with self.subTest(scenario=scenario):
                data = cli.command_run(self.args(scenario))
                doc = data["report"]
                self.assertEqual(doc["verdict"], "fail")
                self.assertEqual(doc["error"]["code"], code)
                self.assertEqual(doc["extra"]["failed_stage"], stage)
                self.assertTrue(doc["extra"]["demo_completed"])
                self.assertIn(
                    "FW_IMAGE_MANIFEST_MISSING",
                    {item["code"] for item in doc["extra"]["precheck_failures"]},
                )
                for demo in ("ERASE", "WRITE", "VERIFY"):
                    self.assertTrue(next(c for c in doc["checks"] if c["id"] == f"FW-VIS-{demo}")["pass"])
                self.assertEqual(report.validate_report_shape(doc), [])
                task_path = self.fwlab_root / "tasks" / data["task_id"] / "task.json"
                self.assertEqual(common.read_json(task_path)["state"], "failed")

    def test_source_dirty_and_bad_manifest_hash_still_finalize(self):
        for kind in ("source_dirty", "hash_mismatch"):
            with self.subTest(kind=kind):
                # 每个子测试使用独立 target/task，避免 latest 和任务 id 冲突。
                task_id = f"fw-{kind}"
                with mock.patch.object(tasks, "new_task_id", return_value=task_id):
                    if kind == "source_dirty":
                        (self.fw / "src/main.c").write_text("changed after build\n", encoding="utf-8")
                    else:
                        manifest = common.read_json(self.manifest_path)
                        manifest["images"][0]["sha256"] = "0" * 64
                        common.write_json_atomic(self.manifest_path, manifest)
                    data = cli.command_run(self.args())
                self.assertIn(data["verdict"], ("fail", "blocked"))
                self.assertTrue(data["report"]["extra"]["demo_completed"])
                self.assertEqual(report.validate_report_shape(data["report"]), [])
                self.assertTrue((self.fwlab_root / "tasks" / task_id / "report.json").is_file())
                self.assertEqual(
                    common.read_json(self.fwlab_root / "tasks" / task_id / "task.json")["state"],
                    "failed",
                )
                # 恢复清单，供下一子测试重新破坏。
                if kind == "source_dirty":
                    (self.fw / "src/main.c").write_text("int main(void) { return 0; }\n", encoding="utf-8")

    def test_visual_pass_still_requires_complete_hashes_and_source_missing_allows_null(self):
        doc, _directory, _path = self.run_doc()
        for field in ("manifest_sha256", "image_set_sha256", "source_set_sha256"):
            bad = json.loads(json.dumps(doc))
            bad["image"][field] = None
            violations = report.validate_report_shape(bad)
            self.assertTrue(any(field in item for item in violations), field)

        # 源码根也不存在时，run 仍应生成 blocked 报告，source hash 与 latest 为 null。
        import shutil
        shutil.rmtree(self.fw / "src")
        self.manifest_path.unlink()
        data = cli.command_run(self.args())
        self.assertEqual(data["verdict"], "blocked")
        self.assertIsNone(data["report"]["image"]["source_set_sha256"])
        latest = common.read_json(self.fwlab_root / "latest.json")
        self.assertIsNone(latest["targets"]["test-fc405"]["source_set_sha256"])
        self.assertEqual(report.validate_report_shape(data["report"]), [])

    def test_unexpected_runner_exception_still_finishes_task(self):
        with mock.patch.object(cli, "_prepare_for_run", side_effect=RuntimeError("boom")):
            data = cli.command_run(self.args())
        self.assertEqual(data["verdict"], "fail")
        self.assertEqual(data["report"]["error"]["code"], "FW_INTERNAL_ERROR")
        task_path = self.fwlab_root / "tasks" / data["task_id"] / "task.json"
        task_doc = common.read_json(task_path)
        self.assertEqual(task_doc["state"], "failed")
        self.assertIsNotNone(task_doc["finished_at"])

    def test_flash_stays_blocked_by_package_pin_without_physical_actions(self):
        args = type("Args", (), {
            "target": "test-fc405", "mode": "flash", "wait": True,
            "scenario": None, "work": "work/atlas4", "firmware": None,
            "netlist": None, "port": None, "probe": None,
            "physical_confirm": True, "project_root": str(self.root),
        })()
        with mock.patch.object(common, "run_argv", side_effect=AssertionError("no flash tool")):
            data = cli.command_run(args)
        self.assertEqual(data["verdict"], "blocked")
        self.assertEqual(data["report"]["error"]["code"], "FW_PACKAGE_PIN_UNVERIFIED")
        self.assertFalse(data["executed"])
        self.assertFalse(data["report"]["scope"]["physical_flash"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
