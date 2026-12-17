# -*- coding: utf-8 -*-
"""P1 fwlab：报告结构、原子更新、latest 与历史证据防篡改测试。"""
from __future__ import annotations

import copy
import hashlib
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from chain.fwlab import cli, common, images, report  # noqa: E402
from chain.tests.test_fwlab_common import target_doc  # noqa: E402


class ReportTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.targets = self.root / "targets"
        self.targets.mkdir()
        self.target = target_doc()
        (self.targets / "test-fc405.json").write_text(json.dumps(self.target), encoding="utf-8")
        self.old_env = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets)

        self.fw = self.root / "work/atlas4/firmware"
        (self.fw / "src").mkdir(parents=True)
        (self.fw / "include").mkdir()
        (self.fw / "main.c").write_text("entry\n", encoding="utf-8")
        (self.fw / "build.ps1").write_text("build\n", encoding="utf-8")
        (self.fw / "src/main.c").write_text("main\n", encoding="utf-8")
        (self.fw / "include/board.h").write_text("board\n", encoding="utf-8")
        (self.fw / "build").mkdir()
        (self.fw / "build/app.elf").write_bytes(b"synthetic-elf")
        self.manifest = images.build_manifest(self.target, self.fw, {"tool": "test-gcc"})
        self.manifest_path = self.root / self.target["images"]["manifest"]
        self.fwlab_root = self.fw / "fwlab"
        self.source_hash = self.manifest["source_set_sha256"]
        self.image_hash = images.image_set_sha256(self.manifest)

    def tearDown(self):
        if self.old_env is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_env
        self.td.cleanup()

    def make_report(self, **overrides):
        scope_simulated = overrides.pop("scope_simulated", None)
        task_id = overrides.pop("report_id", "fw-test-0001")
        mode = overrides.get("mode", "simulate")
        logs = overrides.pop("logs", None)
        extra = overrides.pop("extra", None)
        markers_found = overrides.pop("markers_found", None)
        if markers_found is None and mode == "simulate":
            markers_found = self.target["simulation"]["success_markers"]
        if logs is None and mode == "simulate":
            log_dir = self.fwlab_root / "tasks" / task_id / "logs"
            log_dir.mkdir(parents=True, exist_ok=True)
            log_file = log_dir / "uart.log"
            log_file.write_text("FW_SELFTEST_PASS 6/6\nBOOT_LOG_OK\n", encoding="utf-8")
            logs = [{
                "name": "uart", "path": "logs/uart.log",
                "size_bytes": log_file.stat().st_size,
                "sha256": common.sha256_file(log_file),
            }]
        data = report.build_report(
            self.target,
            task_id=task_id,
            mode=mode,
            verdict="pass",
            executed=True,
            manifest=self.manifest,
            manifest_sha256=common.sha256_file(self.manifest_path),
            image_set_sha256=self.image_hash,
            tool={"name": "renode", "version": "1.15.0", "path_kind": "PATH",
                  "command_argv": ["renode", "sim.resc"], "timeout_s": 30},
            markers_found=markers_found or [],
            logs=logs or [],
            error=None,
            scope_simulated=scope_simulated,
            extra=extra,
        )
        if mode == "simulate" and not any(c["id"] == "FW-SIM-01" for c in data["checks"]):
            data["checks"].insert(1, {
                "id": "FW-SIM-01", "name": "模拟器执行",
                "pass": bool(data["executed"]), "detail": "按标记正常停止",
            })
        if mode == "simulate" and data.get("verdict") == "pass":
            data["g7_eligible"] = True
            data["target_support_verified"] = True
            data["tool"]["target_support_verified"] = True
        data.update(overrides)
        return data

    def verify(self, validation_mode="workspace", **kwargs):
        return report.verify_latest(
            self.fwlab_root, "test-fc405", self.root,
            validation_mode=validation_mode, **kwargs
        )

    def assert_verified(self, result):
        self.assertTrue(result.ok, result.violations)
        return result

    def finalize(self, data=None):
        data = data or self.make_report()
        return report.finalize_report(self.fwlab_root, data)

    def latest(self):
        return common.read_json(self.fwlab_root / "latest.json")

    def test_report_structure_and_finalize_latest_summary(self):
        data = self.make_report()
        self.assertEqual(data["schema"], "yuheng/fwlab-report@1")
        self.assertEqual(data["evidence_level"], "instruction_simulation")
        self.assertTrue(data["executed"])
        self.assertIsNone(data["error"])
        self.assertEqual(data["scope"]["required"], self.target["simulation"]["required_scope"])
        self.assertEqual(data["scope"]["simulated"], self.target["simulation"]["required_scope"])
        path = self.finalize(data)
        self.assertEqual(path, self.fwlab_root / "tasks/fw-test-0001/report.json")
        raw = path.read_bytes()
        summary = self.latest()["targets"]["test-fc405"]
        self.assertEqual(summary["report_path"], "tasks/fw-test-0001/report.json")
        self.assertEqual(summary["report_sha256"], hashlib.sha256(raw).hexdigest())
        self.assertEqual(summary["verdict"], "pass")
        result = self.verify(current_source_hash=self.source_hash)
        self.assertTrue(result.ok, result.violations)
        self.assertEqual(result.mode, "workspace")
        self.assertTrue(result.image_binaries_included)
        self.assertFalse(result.rerun_simulation_requires_build)

    def test_simulate_pass_requires_all_checks_sim01_and_nonempty_uart(self):
        path = self.finalize()
        data = common.read_json(path)
        data["checks"][0]["pass"] = False
        common.write_json_atomic(path, data)
        self._sync_latest_report_hash(path)
        result = self.verify(validation_mode="archive")
        self.assertFalse(result.ok)
        self.assertTrue(any("checks" in item for item in result.violations))

        path = self.finalize(self.make_report(report_id="fw-test-0002"))
        data = common.read_json(path)
        data["checks"] = [c for c in data["checks"] if c["id"] != "FW-SIM-01"]
        common.write_json_atomic(path, data)
        self._sync_latest_report_hash(path)
        result = self.verify(validation_mode="archive")
        self.assertFalse(result.ok)
        self.assertTrue(any("FW-SIM-01" in item for item in result.violations))

        path = self.finalize(self.make_report(report_id="fw-test-0003"))
        data = common.read_json(path)
        data["logs"] = []
        common.write_json_atomic(path, data)
        self._sync_latest_report_hash(path)
        result = self.verify(validation_mode="archive")
        self.assertFalse(result.ok)
        self.assertTrue(any("uart" in item.lower() for item in result.violations))

    def test_build_report_does_not_fabricate_sim01(self):
        data = report.build_report(
            self.target, task_id="fw-no-runner-check", mode="simulate", verdict="blocked",
            executed=False, manifest=self.manifest,
            manifest_sha256=common.sha256_file(self.manifest_path),
            image_set_sha256=self.image_hash,
            tool={"name": "renode", "version": None, "path_kind": "not_found",
                  "command_argv": [], "timeout_s": 30},
            error={"code": "FW_TOOL_MISSING", "message": "missing"},
        )
        self.assertNotIn("FW-SIM-01", [c["id"] for c in data["checks"]])

    def test_current_target_unverified_rejects_even_self_claimed_pass(self):
        self.target["simulation"]["platform_verified"] = False
        (self.targets / "test-fc405.json").write_text(
            json.dumps(self.target), encoding="utf-8"
        )
        self.finalize(self.make_report())
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("FW_TARGET_SUPPORT_UNVERIFIED" in v for v in result.violations))

    def test_verification_result_contains_exact_report_snapshot(self):
        path = self.finalize(self.make_report())
        result = self.verify()
        self.assertTrue(result.ok, result.violations)
        self.assertEqual(result.report_id, "fw-test-0001")
        self.assertEqual(result.report_sha256, common.sha256_file(path))
        self.assertEqual(result.report_mode, "simulate")
        self.assertEqual(result.verdict, "pass")
        self.assertTrue(result.basic_eligible)

    def test_report_changed_during_verification_is_inconsistent(self):
        path = self.finalize(self.make_report())
        real_read = common.read_json
        changed = False

        def read_once_then_mutate(path_value):
            nonlocal changed
            doc = real_read(path_value)
            if Path(path_value) == path and not changed:
                changed = True
                mutated = dict(doc)
                mutated["generated_at"] = "2026-12-16T03:00:00Z"
                common.write_json_atomic(path, mutated)
            return doc

        with unittest.mock.patch.object(common, "read_json", side_effect=read_once_then_mutate):
            result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("FW_REPORT_CHANGED_DURING_VERIFICATION" in v
                            for v in result.violations))

    def test_new_report_never_persists_absolute_user_paths(self):
        data = report.build_report(
            self.target, task_id="fw-report-redact-generation", mode="simulate",
            verdict="blocked", executed=False, manifest=self.manifest,
            manifest_sha256=common.sha256_file(self.manifest_path),
            image_set_sha256=self.image_hash,
            tool={"name": "renode", "version": None, "path_kind": "not_found",
                  "command_argv": [r"C:\Users\alice\tools\renode.exe"],
                  "timeout_s": 30},
            error={"code": "FW_IMAGE_MANIFEST_MISSING", "message": "missing",
                   "attempted": [r"C:\Users\alice\project\work\atlas4\firmware\x.json"]},
        )
        encoded = json.dumps(data, ensure_ascii=False)
        self.assertNotIn("alice", encoded)
        self.assertNotIn("C:\\Users", encoded)
        self.assertIn("<USER_HOME>", encoded)
        self.assertIn("<PROJECT_ROOT>", encoded)

    def test_latest_keeps_most_recent_even_fail_and_per_target(self):
        self.finalize(self.make_report())
        failed = self.make_report(
            verdict="fail",
            error={"code": "FW_SIM_MARKER_MISSING", "message": "missing"},
            markers={"expected": ["FW_SELFTEST_PASS 6/6", "BOOT_LOG_OK"],
                     "found": ["BOOT_LOG_OK"], "missing": ["FW_SELFTEST_PASS 6/6"]},
        )
        failed["report_id"] = "fw-test-0002"
        failed["logs"] = []
        failed["g7_eligible"] = False
        path = self.finalize(failed)
        summary = self.latest()["targets"]["test-fc405"]
        self.assertEqual(summary["verdict"], "fail")
        self.assertTrue(summary["report_path"].endswith("fw-test-0002/report.json"))
        result = self.verify( current_source_hash=self.source_hash
        )
        self.assertTrue(result.ok, result.violations)
        self.assertFalse(common.read_json(path)["verdict"] == "pass")

    def test_latest_verdict_tamper_fails_without_trusting_latest(self):
        self.finalize()
        latest_path = self.fwlab_root / "latest.json"
        latest = self.latest()
        latest["targets"]["test-fc405"]["verdict"] = "fail"
        common.write_json_atomic(latest_path, latest)
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("verdict" in item for item in result.violations))

    def test_report_body_tamper_and_report_hash_tamper_fail(self):
        path = self.finalize()
        original = common.read_json(path)
        changed = copy.deepcopy(original)
        changed["verdict"] = "fail"
        path.write_text(json.dumps(changed), encoding="utf-8")
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("report_sha256" in item for item in result.violations))

        path.write_bytes(json.dumps(original).encode("utf-8"))
        latest = self.latest()
        latest["targets"]["test-fc405"]["report_sha256"] = "0" * 64
        common.write_json_atomic(self.fwlab_root / "latest.json", latest)
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("report_sha256" in item for item in result.violations))

    def test_historical_report_without_binaries_still_verifies(self):
        self.finalize()
        (self.fw / "build/app.elf").unlink()
        result = self.verify(validation_mode="archive")
        self.assertTrue(result.ok, result.violations)
        self.assertFalse(result.image_binaries_included)
        self.assertTrue(result.rerun_simulation_requires_build)
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("image" in item for item in result.violations))

    def test_report_cannot_point_to_alternate_manifest(self):
        path = self.finalize()
        alternate = self.fwlab_root / "tasks/fw-test-0001/alternate.json"
        alternate_doc = json.loads(json.dumps(self.manifest))
        alternate_doc["build"] = {"tool": "alternate"}
        common.write_json_atomic(alternate, alternate_doc)
        alternate_hash = common.sha256_file(alternate)

        data = common.read_json(path)
        data["image"]["manifest_path"] = "tasks/fw-test-0001/alternate.json"
        data["image"]["manifest_sha256"] = alternate_hash
        common.write_json_atomic(path, data)
        new_report_hash = common.sha256_file(path)
        latest = self.latest()
        latest["targets"]["test-fc405"]["report_sha256"] = new_report_hash
        common.write_json_atomic(self.fwlab_root / "latest.json", latest)

        result = self.verify(
            current_source_hash=self.source_hash,
        )
        self.assertFalse(result.ok)
        self.assertTrue(any("manifest_sha256" in item for item in result.violations), result.violations)

    def test_hardware_checks_and_netlist_hash_are_required(self):
        path = self.finalize()
        for field in ("hardware", "checks"):
            data = common.read_json(path)
            del data[field]
            common.write_json_atomic(path, data)
            self._sync_latest_report_hash(path)
            result = self.verify()
            self.assertFalse(result.ok)
            self.assertTrue(any(field in item for item in result.violations), (field, result.violations))

        data = common.read_json(path)
        data["hardware"] = {"present": "no", "port": None, "probe": None, "chip_id": None}
        data["checks"] = [{"id": "x", "name": "x", "pass": True}]
        data["target"]["pcb_netlist_sha256"] = "not-a-hash"
        common.write_json_atomic(path, data)
        self._sync_latest_report_hash(path)
        result = self.verify()
        self.assertFalse(result.ok)
        joined = "\n".join(result.violations)
        for word in ("hardware.present", "checks[0].detail", "pcb_netlist_sha256"):
            self.assertIn(word, joined)

    def test_log_content_change_and_missing_log_are_violations(self):
        log_dir = self.fwlab_root / "tasks/fw-test-0001/logs"
        log_dir.mkdir(parents=True)
        log_file = log_dir / "uart.log"
        log_file.write_text("FW_SELFTEST_PASS 6/6\nBOOT_LOG_OK\n", encoding="utf-8")
        data = self.make_report(logs=[{
            "name": "uart", "path": "logs/uart.log",
            "size_bytes": log_file.stat().st_size,
            "sha256": common.sha256_file(log_file),
        }])
        path = self.finalize(data)
        result = self.verify( current_source_hash=self.source_hash
        )
        self.assertTrue(result.ok, result.violations)

        log_file.write_bytes(b"tampered-with-same-or-different-length")
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("logs" in item and ("sha256" in item or "大小" in item) for item in result.violations), result.violations)

        log_file.unlink()
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("logs" in item and "不存在" in item for item in result.violations), result.violations)

    def test_finalize_and_latest_cannot_escape_through_junction(self):
        with tempfile.TemporaryDirectory() as outside_dir:
            link = self.fwlab_root / "tasks"
            link.parent.mkdir(parents=True, exist_ok=True)
            try:
                os.symlink(outside_dir, str(link), target_is_directory=True)
            except (OSError, NotImplementedError):
                try:
                    import _winapi

                    _winapi.CreateJunction(outside_dir, str(link))
                except Exception:
                    self.skipTest("当前 Windows 环境不允许创建目录链接/junction")
            blocked = self.make_report(
                verdict="blocked", executed=False,
                evidence_level=report.EVIDENCE_NONE,
                error={"code": "FW_TOOL_MISSING", "message": "missing"},
                logs=[],
            )
            with self.assertRaises(common.FwlabError) as ctx:
                self.finalize(blocked)
            self.assertEqual(ctx.exception.code, "FW_PATH_UNSAFE")
            self.assertFalse((Path(outside_dir) / "fw-test-0001").exists())

    def _sync_latest_report_hash(self, report_path):
        latest_path = self.fwlab_root / "latest.json"
        latest = common.read_json(latest_path)
        latest["targets"]["test-fc405"]["report_sha256"] = common.sha256_file(report_path)
        common.write_json_atomic(latest_path, latest)

    def test_delivery_without_source_roots_skips_source_file_recompute(self):
        self.finalize()
        import shutil

        shutil.rmtree(self.fw / "src")
        shutil.rmtree(self.fw / "include")
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("source" in item for item in result.violations))

        result = self.verify(validation_mode="archive")
        self.assertTrue(result.ok, result.violations)
        self.assertFalse(result.source_current)

    def test_workspace_rehashes_source_contents_when_file_list_unchanged(self):
        self.finalize()
        (self.fw / "src/main.c").write_text("same path, changed contents\n", encoding="utf-8")
        result = self.verify(validation_mode="workspace")
        self.assertFalse(result.ok)
        self.assertTrue(any("source_set_sha256" in item or "源码" in item for item in result.violations))
        archive = self.verify(validation_mode="archive")
        self.assertFalse(archive.ok)
        self.assertFalse(archive.source_current)
        self.assertTrue(any("源码" in item or "source_set" in item for item in archive.violations))
        self.assertTrue(archive.image_binaries_included)
        (self.fw / "build/app.elf").unlink()
        archive = self.verify(validation_mode="archive")
        self.assertFalse(archive.ok)
        self.assertFalse(archive.image_binaries_included)

    def test_archive_missing_sources_is_explicit_and_require_current_can_fail(self):
        self.finalize()
        import shutil

        shutil.rmtree(self.fw / "src")
        shutil.rmtree(self.fw / "include")
        archive = self.verify(validation_mode="archive")
        self.assertTrue(archive.ok, archive.violations)
        self.assertFalse(archive.source_current)
        self.assertTrue(any("source_current=false" in warning for warning in archive.warnings))
        required = self.verify(validation_mode="archive", require_current_source=True)
        self.assertFalse(required.ok)
        self.assertFalse(required.source_current)
        self.assertTrue(any("源码" in item or "source" in item for item in required.violations))

    def test_blocked_flash_and_forged_real_flash_boot_are_rejected(self):
        blocked = self.make_report(
            mode="flash", verdict="blocked", executed=False,
            evidence_level=report.EVIDENCE_NONE, markers_found=[], scope_simulated=[],
            error={"code": "FW_TOOL_MISSING", "message": "no probe"},
        )
        blocked["g7_eligible"] = False
        blocked["real_flash"] = {"write_pass": False, "verify_pass": False}
        self.assertEqual(blocked["scope"]["physical_flash"], False)
        path = self.finalize(blocked)
        result = self.verify(validation_mode="archive")
        self.assertTrue(result.ok, result.violations)

        forged = self.make_report(
            mode="flash", verdict="blocked", executed=False,
            evidence_level=report.EVIDENCE_REAL_FLASH, markers_found=[], scope_simulated=[],
            error={"code": "FW_EXEC_FAILED", "message": "write failed"},
        )
        forged["g7_eligible"] = False
        forged["real_flash"] = {"write_pass": True, "verify_pass": True}
        path = self.finalize(self.make_report(report_id="fw-forged-flash"))
        common.write_json_atomic(path, forged)
        latest = self.latest()
        latest["targets"]["test-fc405"]["report_path"] = "tasks/fw-forged-flash/report.json"
        latest["targets"]["test-fc405"]["verdict"] = "blocked"
        latest["targets"]["test-fc405"]["report_sha256"] = common.sha256_file(path)
        common.write_json_atomic(self.fwlab_root / "latest.json", latest)
        result = self.verify(validation_mode="archive")
        self.assertFalse(result.ok)
        self.assertTrue(any("real_flash" in item or "physical_flash" in item for item in result.violations))

        boot = self.make_report(
            mode="flash", verdict="pass", executed=True,
            evidence_level=report.EVIDENCE_HARDWARE_BOOT, markers_found=[], scope_simulated=[],
        )
        boot["g7_eligible"] = False
        boot["real_flash"] = {"write_pass": True, "verify_pass": True, "reset_pass": False}
        boot["hardware_boot"] = {"pass": True, "markers": ["BOOT_LOG_OK"]}
        # 没有 UART 日志文件，不允许声称实物上电启动。
        boot["logs"] = []
        boot_path = self.fwlab_root / "tasks/fw-forged-boot/report.json"
        common.write_json_atomic(boot_path, boot)
        latest = self.latest()
        latest["targets"]["test-fc405"]["report_path"] = "tasks/fw-forged-boot/report.json"
        latest["targets"]["test-fc405"]["verdict"] = "pass"
        latest["targets"]["test-fc405"]["report_sha256"] = common.sha256_file(boot_path)
        common.write_json_atomic(self.fwlab_root / "latest.json", latest)
        result = self.verify(validation_mode="archive")
        self.assertFalse(result.ok)
        self.assertTrue(any("hardware_boot" in item or "physical_power_on" in item for item in result.violations))

    def test_empty_uart_and_incomplete_boot_markers_fail(self):
        path = self.finalize()
        data = common.read_json(path)
        uart = data["logs"][0]
        log_path = path.parent / uart["path"]
        log_path.write_bytes(b"")
        uart["size_bytes"] = 0
        uart["sha256"] = common.sha256_bytes(b"")
        common.write_json_atomic(path, data)
        self._sync_latest_report_hash(path)
        result = self.verify(validation_mode="archive")
        self.assertFalse(result.ok)
        self.assertTrue(any("uart" in item.lower() for item in result.violations))

        boot = self.make_report(
            mode="flash", verdict="pass", executed=True,
            evidence_level=report.EVIDENCE_HARDWARE_BOOT,
            markers_found=[], scope_simulated=[],
            logs=[{
                "name": "uart", "path": "logs/uart.log",
                "size_bytes": 1, "sha256": common.sha256_bytes(b"x"),
            }],
            extra={
                "real_flash": {"write_pass": True, "verify_pass": True},
                "hardware_boot": {"pass": True, "markers": ["BOOT_LOG_OK"]},
            },
        )
        # 使用真实存在的非空日志，隔离“标记不完整”这一失败原因。
        log_dir = self.fwlab_root / "tasks/fw-boot-markers/logs"
        log_dir.mkdir(parents=True)
        (log_dir / "uart.log").write_bytes(b"x")
        boot["report_id"] = "fw-boot-markers"
        boot["logs"][0]["path"] = "logs/uart.log"
        # 缺少 reset 或完整标记的硬件启动声明在落盘时即拒绝；target 级
        # 启动标记覆盖仍由 verify_latest 进一步判定。
        with self.assertRaises(common.FwlabError) as ctx:
            report.finalize_report(self.fwlab_root, boot)
        self.assertEqual(ctx.exception.code, "FW_REPORT_INVALID")
        self.assertTrue(any("hardware_boot" in item for item in ctx.exception.details["violations"]))

    def test_finalize_recomputes_sim_markers_from_real_uart_bytes(self):
        data = self.make_report()
        uart_path = self.fwlab_root / "tasks/fw-test-0001/logs/uart.log"
        uart_path.write_text("ordinary output only\n", encoding="utf-8")
        uart = data["logs"][0]
        uart["size_bytes"] = uart_path.stat().st_size
        uart["sha256"] = common.sha256_file(uart_path)
        # 报告仍声称两个标记都找到，必须被正文交叉验证推翻。
        with self.assertRaises(common.FwlabError) as ctx:
            self.finalize(data)
        self.assertEqual(ctx.exception.code, "FW_REPORT_INVALID")
        self.assertTrue(any("FW_SIM_MARKER_MISSING" in item
                             for item in ctx.exception.details["violations"]))

    def test_finalize_recomputes_hardware_boot_markers_from_uart_bytes(self):
        data = self.make_report(
            mode="flash", verdict="pass", executed=True,
            evidence_level=report.EVIDENCE_HARDWARE_BOOT,
            markers_found=[], scope_simulated=[],
            extra={
                "real_flash": {"write_pass": True, "verify_pass": True, "reset_pass": True},
                "hardware_boot": {"pass": True, "markers": ["FW_SELFTEST_PASS 6/6", "BOOT_LOG_OK"]},
            },
        )
        data["tool"] = {"name": "openocd", "version": "0.12", "path_kind": "PATH",
                        "command_argv": ["openocd"], "timeout_s": 30}
        uart_path = self.fwlab_root / "tasks/fw-test-0001/logs/uart.log"
        uart_path.parent.mkdir(parents=True, exist_ok=True)
        uart_path.write_bytes(b"reset done\r\n")
        data["logs"] = [{
            "name": "uart", "path": "logs/uart.log",
            "size_bytes": uart_path.stat().st_size,
            "sha256": common.sha256_file(uart_path),
        }]
        with self.assertRaises(common.FwlabError) as ctx:
            self.finalize(data)
        self.assertEqual(ctx.exception.code, "FW_REPORT_INVALID")
        self.assertTrue(any("FW_BOOT_MARKER_MISSING" in item
                             for item in ctx.exception.details["violations"]))

    def test_source_and_image_hash_mismatch_fail(self):
        self.finalize()
        result = self.verify( current_source_hash="f" * 64
        )
        self.assertFalse(result.ok)
        self.assertTrue(any("source" in item for item in result.violations))

        latest = self.latest()
        latest["targets"]["test-fc405"]["image_set_sha256"] = "f" * 64
        common.write_json_atomic(self.fwlab_root / "latest.json", latest)
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("image_set" in item for item in result.violations))

    def test_required_report_fields_and_evidence_mode_are_checked(self):
        path = self.finalize()
        data = common.read_json(path)
        data["executed"] = False
        data["verdict"] = "pass"
        data["evidence_level"] = "real_flash"
        data["markers"]["missing"] = ["BOOT_LOG_OK"]
        data["scope"]["simulated"] = []
        common.write_json_atomic(path, data)
        raw_hash = common.sha256_file(path)
        latest = self.latest()
        latest["targets"]["test-fc405"]["report_sha256"] = raw_hash
        latest["targets"]["test-fc405"]["verdict"] = "pass"
        common.write_json_atomic(self.fwlab_root / "latest.json", latest)
        result = self.verify( current_source_hash=self.source_hash
        )
        self.assertFalse(result.ok)
        joined = "\n".join(result.violations)
        for word in ["executed", "evidence", "markers", "scope"]:
            self.assertIn(word, joined)

    def test_report_path_traversal_and_external_file_rejected(self):
        self.finalize()
        outside = self.root / "outside-report.json"
        outside.write_text("{}", encoding="utf-8")
        latest = self.latest()
        latest["targets"]["test-fc405"]["report_path"] = "../outside-report.json"
        common.write_json_atomic(self.fwlab_root / "latest.json", latest)
        result = self.verify()
        self.assertFalse(result.ok)
        self.assertTrue(any("report_path" in item for item in result.violations))

        latest["targets"]["test-fc405"]["report_path"] = str(outside)
        common.write_json_atomic(self.fwlab_root / "latest.json", latest)
        result = self.verify()
        self.assertFalse(result.ok)

    def test_log_paths_must_stay_inside_task_report_directory(self):
        data = self.make_report(logs=[
            {"name": "bad", "path": "../../outside.log", "sha256": "0" * 64,
             "size_bytes": 1}
        ])
        with self.assertRaises(common.FwlabError) as ctx:
            self.finalize(data)
        self.assertEqual(ctx.exception.code, "FW_PATH_UNSAFE")
        self.assertIn("logs[0].path", ctx.exception.message)

    def test_valid_log_path_is_accepted_before_task_directory_exists(self):
        log_dir = self.fwlab_root / "tasks/fw-test-0001/logs"
        log_dir.mkdir(parents=True)
        log_file = log_dir / "uart.log"
        log_file.write_text("FW_SELFTEST_PASS 6/6\nBOOT_LOG_OK\n", encoding="utf-8")
        data = self.make_report(logs=[{
            "name": "uart", "path": "logs/uart.log",
            "size_bytes": log_file.stat().st_size,
            "sha256": common.sha256_file(log_file),
        }])
        path = self.finalize(data)
        self.assertTrue(path.is_file())
        result = self.verify( current_source_hash=self.source_hash
        )
        self.assertTrue(result.ok, result.violations)

    def test_visual_pass_is_valid_but_not_g7_eligible(self):
        data = self.make_report(
            mode="visual",
            verdict="pass",
            executed=False,
            evidence_level=report.EVIDENCE_VISUAL_ONLY,
            markers_found=[],
            scope_simulated=[],
        )
        data["tool"] = {"name": "visual", "version": "1", "path_kind": "PATH",
                        "command_argv": ["fwlab", "visual"], "timeout_s": 30}
        data["g7_eligible"] = False
        self.assertEqual(report.validate_report_shape(data), [])
        self.assertFalse(data["g7_eligible"])
        path = self.finalize(data)
        self.assertTrue(path.is_file())
        result = self.verify( current_source_hash=self.source_hash
        )
        self.assertTrue(result.ok, result.violations)

    def test_blocked_missing_tool_report_can_be_finalized(self):
        data = self.make_report(
            verdict="blocked",
            executed=False,
            error={"code": "FW_TOOL_MISSING", "message": "renode 未安装"},
            markers_found=[],
        )
        data["tool"] = {"name": "renode", "version": None, "path_kind": "not_found",
                        "command_argv": [], "timeout_s": 30}
        data["g7_eligible"] = False
        self.assertEqual(report.validate_report_shape(data), [])
        path = self.finalize(data)
        self.assertTrue(path.is_file())
        self.assertEqual(self.latest()["targets"]["test-fc405"]["verdict"], "blocked")

    def test_real_flash_pass_does_not_require_boot_markers(self):
        data = self.make_report(
            mode="flash",
            verdict="pass",
            executed=True,
            evidence_level=report.EVIDENCE_REAL_FLASH,
            markers_found=[],
            scope_simulated=[],
        )
        data["tool"] = {"name": "openocd", "version": "0.12", "path_kind": "PATH",
                        "command_argv": ["openocd"], "timeout_s": 30}
        data["g7_eligible"] = False
        data["real_flash"] = {"write_pass": True, "verify_pass": True, "reset_pass": True}
        data["checks"] = [item for item in data["checks"] if item["id"] != "FW-SIM-02"]
        self.assertEqual(report.validate_report_shape(data), [])

    def test_malformed_mode_and_non_string_report_path_do_not_raise(self):
        path = self.finalize()
        data = common.read_json(path)
        data["mode"] = []
        data["verdict"] = {}
        data["evidence_level"] = 7
        data["target"]["role"] = []
        common.write_json_atomic(path, data)
        self._sync_latest_report_hash(path)
        result = self.verify(validation_mode="archive")
        self.assertFalse(result.ok)

        for bad_path in (123, None, "", [], {}, "../outside.json"):
            latest = self.latest()
            latest["targets"]["test-fc405"]["report_path"] = bad_path
            common.write_json_atomic(self.fwlab_root / "latest.json", latest)
            result = self.verify(validation_mode="archive")
            self.assertFalse(result.ok, bad_path)
            self.assertTrue(any("report_path" in item for item in result.violations))

    def test_report_cli_by_task_id_without_target_config(self):
        path = self.finalize()
        # task-id 路径不应依赖 targets/<id>.json；移走整个测试 target 目录。
        target_file = self.root / "targets/test-fc405.json"
        target_file.unlink()
        stdout = StringIO()
        with redirect_stdout(stdout):
            code = cli.main([
                "report", "--task-id", "fw-test-0001", "--work", "work/atlas4",
                "--json", "--project-root", str(self.root),
            ])
        payload = json.loads(stdout.getvalue().strip())
        self.assertEqual(code, 0, payload)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["data"]["report"]["report_id"], "fw-test-0001")
        self.assertEqual(payload["data"]["report_path"], "tasks/fw-test-0001/report.json")
        self.assertEqual(payload["data"]["report_sha256"], common.sha256_file(path))

    def test_report_cli_by_target_and_conflicting_ids(self):
        self.finalize()
        code, payload = self._report_cli([
            "report", "--target", "test-fc405", "--work", "work/atlas4",
        ])
        self.assertEqual(code, 0, payload)
        self.assertEqual(payload["data"]["report"]["target"]["id"], "test-fc405")

        other = common.read_json(self.fwlab_root / "tasks/fw-test-0001/report.json")
        other["report_id"] = "fw-test-0002"
        other["target"]["id"] = "other-board"
        common.write_json_atomic(
            self.fwlab_root / "tasks/fw-test-0002/report.json", other
        )
        code, payload = self._report_cli([
            "report", "--target", "test-fc405", "--task-id", "fw-test-0002",
            "--work", "work/atlas4",
        ])
        self.assertEqual(code, 2)
        self.assertFalse(payload["ok"])

        code, payload = self._report_cli([
            "report", "--work", "work/atlas4",
        ])
        self.assertEqual(code, 2)

    def _report_cli(self, extra):
        stdout = StringIO()
        with redirect_stdout(stdout):
            code = cli.main(extra + ["--json", "--project-root", str(self.root)])
        return code, json.loads(stdout.getvalue().strip())

    def test_invalid_report_id_and_verdict_rejected(self):
        with self.assertRaises(common.FwlabError):
            self.make_report(report_id="../../escape")
        data = self.make_report()
        data["report_id"] = "../../escape"
        with self.assertRaises(common.FwlabError):
            self.finalize(data)
        data = self.make_report()
        data["verdict"] = "maybe"
        with self.assertRaises(common.FwlabError):
            self.finalize(data)


if __name__ == "__main__":
    unittest.main(verbosity=2)
