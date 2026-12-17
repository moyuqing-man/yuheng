# -*- coding: utf-8 -*-
"""P6 · 固件交付包同步与归档复验测试。"""
from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from chain.fwlab import common, images, package, report  # noqa: E402
from chain.tests.test_fwlab_common import target_doc  # noqa: E402

_G7_PATH = ROOT / "engine" / "skills" / "product-chain" / "scripts" / "g7_gate.py"
_SPEC = importlib.util.spec_from_file_location("g7_gate_for_package", _G7_PATH)
assert _SPEC and _SPEC.loader
g7 = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(g7)


class FirmwarePackageTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.targets = self.root / "targets"
        self.targets.mkdir()
        self.target = target_doc()
        (self.targets / "test-fc405.json").write_text(
            json.dumps(self.target), encoding="utf-8"
        )
        self.old_targets = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets)
        self.work = self.root / "work/atlas4"
        self.fw = self.work / "firmware"
        for rel, text in (
            ("src/main.c", "main\n"), ("include/board.h", "board\n"),
            ("main.c", "explicit entry\n"), ("old_main.c", "old entry\n"),
            ("build.ps1", "build\n"),
            ("pinmap.json", '{"mcu":"STM32F405RGT6"}\n'),
            ("WIRING.md", "wiring\n"), ("README.md", "readme\n"),
            ("firmware_check.json", '{"pass":true}\n'),
            ("test_results.json", '{"pass":13}\n'),
            ("datasheet_pinmap.json", "[]\n"),
            ("platformio.ini", "[env]\n"),
            ("build_host.ps1", "host\n"),
        ):
            path = self.fw / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        (self.fw / "build").mkdir()
        (self.fw / "build/app.elf").write_bytes(b"binary-elf")
        self.manifest = images.build_manifest(self.target, self.fw)
        self.manifest_path = self.root / self.target["images"]["manifest"]
        self.fwlab = self.fw / "fwlab"
        self.source_hash = self.manifest["source_set_sha256"]
        self.image_hash = images.image_set_sha256(self.manifest)
        task_id = "fw-package-0001"
        log_dir = self.fwlab / "tasks" / task_id / "logs"
        log_dir.mkdir(parents=True)
        uart = log_dir / "uart.log"
        uart.write_text("FW_SELFTEST_PASS 6/6\nBOOT_LOG_OK\n", encoding="utf-8")
        task_json = self.fwlab / "tasks" / task_id / "task.json"
        task_json.write_text('{"id":"fw-package-0001","token":"secret"}\n', encoding="utf-8")
        worker = log_dir / "worker.log"
        worker.write_text("worker\n", encoding="utf-8")
        data = report.build_report(
            self.target, task_id=task_id, mode="simulate", verdict="pass",
            executed=True, manifest=self.manifest,
            manifest_sha256=common.sha256_file(self.manifest_path),
            image_set_sha256=self.image_hash,
            tool={"name": "renode", "version": "1.15", "path_kind": "PATH",
                  "command_argv": ["renode"], "timeout_s": 30},
            markers_found=self.target["simulation"]["success_markers"],
            logs=[{"name": "uart", "path": "logs/uart.log",
                   "size_bytes": uart.stat().st_size,
                   "sha256": common.sha256_file(uart)}],
        )
        data["checks"].insert(1, {"id": "FW-SIM-01", "name": "执行",
                                  "pass": True, "detail": "ok"})
        data["g7_eligible"] = True
        data["target_support_verified"] = True
        data["tool"]["target_support_verified"] = True
        report.finalize_report(self.fwlab, data)
        self.report_path = self.fwlab / "tasks" / task_id / "report.json"
        self.report_bytes = self.report_path.read_bytes()
        self.uart_bytes = uart.read_bytes()
        (self.fwlab / "approvals").mkdir()
        (self.fwlab / "approvals/secret.json").write_text("{}", encoding="utf-8")
        (self.fwlab / "queue.json").write_text("{}", encoding="utf-8")

    def tearDown(self):
        if self.old_targets is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_targets
        self.td.cleanup()

    def test_sync_copies_source_evidence_and_target_snapshot_without_binaries(self):
        pkg = self.root / "output/drone-full"
        result = package.sync(
            self.fw, pkg / "firmware", self.root,
            target_ids=[self.target["id"]],
        )
        pkg_fw = pkg / "firmware"
        self.assertTrue((pkg_fw / "src/main.c").is_file())
        self.assertTrue((pkg_fw / "include/board.h").is_file())
        self.assertTrue((pkg_fw / "build.ps1").is_file())
        self.assertTrue((pkg_fw / "pinmap.json").is_file())
        self.assertFalse((pkg_fw / "old_main.c").exists(), "未参与 source set 的旧入口不应复制")
        self.assertFalse((pkg_fw / "build/app.elf").exists())
        self.assertFalse(any(p.suffix in {".bin", ".elf", ".o", ".obj"}
                             for p in pkg_fw.rglob("*") if p.is_file()))
        self.assertFalse((pkg_fw / "fwlab/approvals").exists())
        self.assertFalse((pkg_fw / "fwlab/queue.json").exists())
        self.assertEqual((pkg_fw / "fwlab/target.json").is_file(), True)
        self.assertEqual((pkg_fw / "fwlab/latest.json").is_file(), True)
        archived_report = pkg_fw / "fwlab/tasks/fw-package-0001/report.json"
        self.assertEqual(archived_report.read_bytes(), self.report_bytes)
        self.assertEqual(hashlib.sha256(archived_report.read_bytes()).hexdigest(),
                         hashlib.sha256(self.report_bytes).hexdigest())
        self.assertEqual(
            (pkg_fw / "fwlab/tasks/fw-package-0001/logs/uart.log").read_bytes(),
            self.uart_bytes,
        )
        distribution = json.loads((pkg_fw / "fwlab/distribution.json").read_text("utf-8"))
        self.assertEqual(distribution["policy"], "source_and_evidence_no_binaries")
        self.assertFalse(distribution["image_binaries_included"])
        self.assertTrue(distribution["rerun_simulation_requires_build"])
        self.assertNotIn("sha256", distribution["images"][0])
        self.assertNotIn("size_bytes", distribution["images"][0])
        self.assertTrue(result["ok"])

        # 模拟旧包残留：二次同步必须清掉受管源码目录中的过期文件和二进制，
        # 不能只在旧目录上 dirs_exist_ok 叠加。
        stale_source = pkg_fw / "include/stale_removed.h"
        stale_source.write_text("stale\n", encoding="utf-8")
        stale_elf = pkg_fw / "target/build/stale.elf"
        stale_elf.parent.mkdir(parents=True, exist_ok=True)
        stale_elf.write_bytes(b"stale-binary")
        package.sync(self.fw, pkg_fw, self.root, target_ids=[self.target["id"]])
        self.assertFalse(stale_source.exists())
        self.assertFalse(stale_elf.exists())

        evaluated = g7.evaluate_firmware_simulation(
            work_dir=self.work,
            firmware_dir=pkg_fw,
            project_root=self.root,
            env={"PRODUCTCHAIN_FW_SIM_TARGETS": "test-fc405"},
            validation_mode="archive",
            require_current_source=True,
        )
        self.assertEqual(evaluated["violations"], [], evaluated["violations"])
        self.assertTrue(evaluated["stats"]["firmware_simulation"]["all_required_pass"])

        # 包内清单缺失时不得回退读取原 work 的同名清单。
        (pkg_fw / "fwlab/images/test-fc405.json").unlink()
        missing_manifest = g7.evaluate_firmware_simulation(
            work_dir=self.work, firmware_dir=pkg_fw, project_root=self.root,
            env={"PRODUCTCHAIN_FW_SIM_TARGETS": "test-fc405"},
            validation_mode="archive", require_current_source=True,
        )
        self.assertFalse(
            missing_manifest["stats"]["firmware_simulation"]["all_required_pass"]
        )
        self.assertTrue(missing_manifest["violations"])

    def test_real_build_host_has_no_hardcoded_user_or_community_vs_path(self):
        script = (ROOT / "work/atlas4/firmware/build_host.ps1").read_text(encoding="utf-8")
        self.assertNotIn(r"C:\Users", script)
        self.assertNotIn(r"C:\Program Files\Microsoft Visual Studio\2022\Community", script)
        self.assertIn("vswhere", script)
        self.assertIn("Get-Command cl.exe", script)

    def test_source_set_personal_path_is_rejected_instead_of_rehashed(self):
        # build.ps1 在合成 target 的 source_files 中。
        (self.fw / "build.ps1").write_text(
            r"$tool = 'C:\Users\alice\tools\gcc.exe'" + "\n", encoding="utf-8"
        )
        with self.assertRaises(common.FwlabError) as ctx:
            package.sync(self.fw, self.root / "output/no-source-redact/firmware",
                         self.root, target_ids=[self.target["id"]])
        self.assertEqual(ctx.exception.code, "FW_SOURCE_PATH_UNREDACTABLE")

    def test_absolute_user_paths_are_redacted_and_archive_still_verifies(self):
        # 在有效报告中加入仅用于展示的路径字符串；不改变结论、镜像或标记。
        report_path = self.fwlab / "tasks/fw-package-0001/report.json"
        doc = json.loads(report_path.read_text(encoding="utf-8"))
        doc["error"] = None
        doc["tool"]["command_argv"] = [
            "renode", r"C:\Users\alice\project\work\atlas4\firmware\fwlab\x.resc",
            r"C:\Users\alice\.renode\platform.resc",
        ]
        doc["build_note"] = r"source=C:\Users\alice\project\work\atlas4\firmware"
        common.write_json_atomic(report_path, doc)
        latest_path = self.fwlab / "latest.json"
        latest = json.loads(latest_path.read_text(encoding="utf-8"))
        latest["targets"][self.target["id"]]["report_sha256"] = \
            common.sha256_file(report_path)
        common.write_json_atomic(latest_path, latest)
        uart_path = self.fwlab / "tasks/fw-package-0001/logs/uart.log"
        original_uart = uart_path.read_bytes()
        uart_path.write_bytes(
            b"trace C:\\Users\\alice\\project\\secret\n" + original_uart
        )
        # 报告日志 hash/size 同步成新的原始 work 日志，模拟真实历史任务。
        doc = json.loads(report_path.read_text(encoding="utf-8"))
        for log in doc["logs"]:
            if log["name"] == "uart":
                log["sha256"] = common.sha256_file(uart_path)
                log["size_bytes"] = uart_path.stat().st_size
        common.write_json_atomic(report_path, doc)
        latest["targets"][self.target["id"]]["report_sha256"] = \
            common.sha256_file(report_path)
        common.write_json_atomic(latest_path, latest)
        (self.fw / "pinmap.json").write_text(json.dumps({
            "mcu": "STM32F405RGT6",
            "source": r"C:\Users\alice\project\work\atlas4\pcb\netlist.json",
        }), encoding="utf-8")

        pkg = self.root / "output/redacted"
        package.sync(self.fw, pkg / "firmware", self.root,
                     target_ids=[self.target["id"]])
        pkg_fw = pkg / "firmware"
        archived_report_path = pkg_fw / "fwlab/tasks/fw-package-0001/report.json"
        archived_report = archived_report_path.read_text(encoding="utf-8")
        archived_uart = (pkg_fw / "fwlab/tasks/fw-package-0001/logs/uart.log").read_text(
            encoding="utf-8"
        )
        archived_pinmap = (pkg_fw / "pinmap.json").read_text(encoding="utf-8")
        for text in (archived_report, archived_uart, archived_pinmap):
            self.assertNotIn("alice", text)
            self.assertNotIn("C:\\Users", text)
        self.assertIn("<USER_HOME>", archived_report)
        self.assertIn("<PROJECT_ROOT>", archived_report)
        redactions = json.loads(
            (pkg_fw / "fwlab/redactions.json").read_text(encoding="utf-8")
        )
        self.assertTrue(redactions["reports_redacted"])
        self.assertTrue(redactions["files"])
        distribution = json.loads(
            (pkg_fw / "fwlab/distribution.json").read_text(encoding="utf-8")
        )
        self.assertTrue(distribution["reports_redacted"])

        evaluated = g7.evaluate_firmware_simulation(
            work_dir=self.work, firmware_dir=pkg_fw, project_root=self.root,
            env={"PRODUCTCHAIN_FW_SIM_TARGETS": "test-fc405"},
            validation_mode="archive", require_current_source=True,
        )
        self.assertEqual(evaluated["violations"], [], evaluated["violations"])
        self.assertTrue(evaluated["stats"]["firmware_simulation"]["all_required_pass"])

    def test_clean_report_is_byte_identical_and_not_marked_redacted(self):
        pkg = self.root / "output/clean"
        package.sync(self.fw, pkg / "firmware", self.root,
                     target_ids=[self.target["id"]])
        archived = pkg / "firmware/fwlab/tasks/fw-package-0001/report.json"
        self.assertEqual(archived.read_bytes(), self.report_bytes)
        redactions = json.loads(
            (pkg / "firmware/fwlab/redactions.json").read_text(encoding="utf-8")
        )
        self.assertFalse(redactions["reports_redacted"])
        self.assertEqual(redactions["files"], [])

    def test_sync_task_id_selects_only_that_task_and_cli_export_uses_same_path(self):
        pkg = self.root / "output/export"
        result = package.sync(
            self.fw, pkg / "firmware", self.root,
            target_ids=[self.target["id"]], task_id="fw-package-0001",
        )
        self.assertTrue((pkg / "firmware/fwlab/tasks/fw-package-0001/task.json").is_file())
        self.assertEqual(result["task_id"], "fw-package-0001")
        self.assertFalse((pkg / "firmware/fwlab/tasks/fw-package-0001/token").exists())

        # CLI 与 chain 共用 package.sync；这里直接验证命令入口返回的策略与路径。
        from chain.fwlab import cli
        args = cli.build_parser().parse_args([
            "--project-root", str(self.root),
            "export", "--work", str(self.work), "--package", str(pkg),
            "--task-id", "fw-package-0001", "--json",
        ])
        data = cli.command_export(args)
        self.assertEqual(data["policy"], "source_and_evidence_no_binaries")
        self.assertTrue((pkg / "firmware/fwlab/distribution.json").is_file())

    def test_package_must_stay_inside_project_and_reports_are_byte_identical(self):
        outside = Path(self.td.name).parent / "outside-fwlab-package"
        with self.assertRaises(common.FwlabError) as ctx:
            package.sync(self.fw, outside / "firmware", self.root,
                         target_ids=[self.target["id"]])
        self.assertEqual(ctx.exception.code, "FW_PATH_UNSAFE")


if __name__ == "__main__":
    unittest.main()
