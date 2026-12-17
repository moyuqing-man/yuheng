# -*- coding: utf-8 -*-
"""P6 · G7 fwlab 产品能力判定的合成工作区测试。"""
from __future__ import annotations

import copy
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

from chain.fwlab import common, images, profiles as fw_profiles, report  # noqa: E402
from chain.tests.test_fwlab_common import target_doc  # noqa: E402

_G7_PATH = ROOT / "engine" / "skills" / "product-chain" / "scripts" / "g7_gate.py"
_SPEC = importlib.util.spec_from_file_location("g7_gate_under_test", _G7_PATH)
assert _SPEC and _SPEC.loader
g7 = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(g7)


class G7FirmwareSimulationTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.targets = self.root / "targets"
        self.targets.mkdir()
        self.target = target_doc()
        self.write_target(self.target)
        self.old_targets_env = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets)

        self.work = self.root / "work" / "atlas4"
        self.fw = self.work / "firmware"
        (self.fw / "src").mkdir(parents=True)
        (self.fw / "include").mkdir()
        (self.fw / "main.c").write_text("entry\n", encoding="utf-8")
        (self.fw / "build.ps1").write_text("build\n", encoding="utf-8")
        (self.fw / "src/main.c").write_text("main\n", encoding="utf-8")
        (self.fw / "include/board.h").write_text("board\n", encoding="utf-8")
        (self.fw / "build").mkdir()
        (self.fw / "build/app.elf").write_bytes(b"synthetic-elf")
        (self.fw / "pinmap.json").write_text(
            json.dumps({"mcu": "STM32F405RGT6"}), encoding="utf-8"
        )
        self.manifest = images.build_manifest(self.target, self.fw, {"tool": "test-gcc"})
        self.manifest_path = self.root / self.target["images"]["manifest"]
        self.fwlab = self.fw / "fwlab"
        self.source_hash = self.manifest["source_set_sha256"]
        self.image_hash = images.image_set_sha256(self.manifest)
        self.env = {
            "YUHENG_FWLAB_TARGETS": str(self.targets),
            "PRODUCTCHAIN_FW_SIM_TARGETS": "test-fc405",
        }

    def tearDown(self):
        if self.old_targets_env is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_targets_env
        self.td.cleanup()

    def write_target(self, target):
        (self.targets / f"{target['id']}.json").write_text(
            json.dumps(target), encoding="utf-8"
        )

    def make_report(self, *, target=None, task_id="fw-g7-0001", mode="simulate",
                    verdict="pass", executed=True, evidence=None, error=None,
                    markers_found=None, uart_text=None, extra=None, logs=None):
        target = target or self.target
        if markers_found is None and mode == "simulate" and verdict == "pass":
            markers_found = list(target["simulation"]["success_markers"])
        if logs is None and mode == "simulate":
            log_dir = self.fwlab / "tasks" / task_id / "logs"
            log_dir.mkdir(parents=True, exist_ok=True)
            log_file = log_dir / "uart.log"
            if uart_text is None:
                uart_text = "\n".join(target["simulation"]["success_markers"]) + "\n"
            log_file.write_text(uart_text, encoding="utf-8")
            logs = [{
                "name": "uart", "path": "logs/uart.log",
                "size_bytes": log_file.stat().st_size,
                "sha256": common.sha256_file(log_file),
            }]
        if evidence is None:
            if mode == "visual":
                evidence = "visual_only"
            elif mode == "simulate" and verdict == "pass":
                evidence = "instruction_simulation"
            elif mode == "flash" and verdict == "pass":
                evidence = "real_flash"
            else:
                evidence = "none"
        data = report.build_report(
            target,
            task_id=task_id,
            mode=mode,
            verdict=verdict,
            executed=executed,
            manifest=self.manifest,
            manifest_sha256=common.sha256_file(self.manifest_path),
            image_set_sha256=self.image_hash,
            tool={
                "name": "renode" if mode == "simulate" else
                        ("visual" if mode == "visual" else "openocd"),
                "version": None if verdict == "blocked" else "1.15.0",
                "path_kind": "not_found" if verdict == "blocked" else "PATH",
                "command_argv": [] if verdict == "blocked" else ["tool", "run"],
                "timeout_s": 30,
            },
            markers_found=markers_found or [],
            logs=logs or [],
            error=error,
            evidence_level=evidence,
            extra=extra,
        )
        if mode == "simulate" and verdict == "pass":
            data["target_support_verified"] = True
            data["tool"]["target_support_verified"] = True
            data["g7_eligible"] = True
        if mode == "simulate" and verdict == "pass":
            data["checks"].insert(1, {
                "id": "FW-SIM-01", "name": "模拟器执行",
                "pass": True, "detail": "按标记正常停止",
            })
        return data

    def finalize(self, data):
        return report.finalize_report(self.fwlab, data)

    def write_report_with_rehashed_latest(self, data):
        """构造校验器不允许 finalize、但 latest 摘要哈希自洽的磁盘报告。"""
        task_dir = self.fwlab / "tasks" / data["report_id"]
        task_dir.mkdir(parents=True, exist_ok=True)
        report_path = task_dir / "report.json"
        common.write_json_atomic(report_path, data)
        image = data.get("image") or {}
        latest = {
            "schema": "yuheng/fwlab-latest@1",
            "updated_at": common.utc_now_iso(),
            "targets": {
                self.target["id"]: {
                    "report_path": f"tasks/{data['report_id']}/report.json",
                    "mode": data.get("mode"), "verdict": data.get("verdict"),
                    "source_set_sha256": image.get("source_set_sha256"),
                    "image_set_sha256": image.get("image_set_sha256"),
                    "generated_at": data.get("generated_at"),
                    "report_sha256": common.sha256_file(report_path),
                }
            },
        }
        common.write_json_atomic(self.fwlab / "latest.json", latest)
        return report_path

    def evaluate(self, **overrides):
        kwargs = {
            "work_dir": self.work,
            "firmware_dir": self.fw,
            "project_root": self.root,
            "env": self.env,
            "validation_mode": "workspace",
            "require_current_source": True,
        }
        kwargs.update(overrides)
        return g7.evaluate_firmware_simulation(**kwargs)

    def codes(self, result):
        return [v["code"] for v in result["violations"]]

    def test_current_source_and_image_stm32_sim_pass(self):
        self.finalize(self.make_report())
        result = self.evaluate()
        self.assertEqual(result["violations"], [], result["violations"])
        stats = result["stats"]["firmware_simulation"]
        self.assertTrue(stats["required"])
        self.assertEqual(stats["required_targets"], ["test-fc405"])
        self.assertEqual(stats["passed_targets"], ["test-fc405"])
        self.assertEqual(stats["failed_targets"], [])
        self.assertEqual(stats["evidence_level"], "instruction_simulation")
        self.assertTrue(stats["all_required_pass"])
        self.assertFalse(result["stats"]["real_flash"]["attempted"])
        self.assertIn("未烧录", result["scope_detail"]["physical"])

    def test_visual_only_is_fw_sim_missing(self):
        doc = self.make_report(mode="visual", verdict="pass", evidence="visual_only")
        self.finalize(doc)
        result = self.evaluate()
        self.assertIn("FW_SIM_MISSING", self.codes(result))
        self.assertNotIn("FW_SIM_STALE", self.codes(result))

    def test_only_esp_bringup_report_is_target_mismatch(self):
        esp = copy.deepcopy(self.target)
        esp.update({
            "id": "esp32s3-bringup",
            "role": "bringup",
        })
        esp["mcu"]["part"] = "ESP32-S3"
        esp["simulation"]["success_markers"] = ["SELFTEST 6/6 PASS", "BOOT_LOG_OK"]
        esp["simulation"]["required_scope"] = ["cpu", "flash", "sram", "uart0"]
        esp["simulation"]["not_covered"] = ["imu", "wifi"]
        esp["images"]["manifest"] = "work/atlas4/firmware/fwlab/images/esp.json"
        self.write_target(esp)
        self.finalize(self.make_report(
            target=esp, task_id="fw-esp-0001",
            uart_text="SELFTEST 6/6 PASS\nBOOT_LOG_OK\n",
        ))
        result = self.evaluate()
        self.assertIn("FW_SIM_TARGET_MISMATCH", self.codes(result))
        violation = next(v for v in result["violations"]
                         if v["code"] == "FW_SIM_TARGET_MISMATCH")
        self.assertIn("test-fc405", violation["detail"])
        self.assertIn("esp32s3-bringup", violation["detail"])

    def test_one_source_byte_mutation_is_stale(self):
        self.finalize(self.make_report())
        source = self.fw / "src/main.c"
        source.write_bytes(source.read_bytes() + b"x")
        result = self.evaluate()
        self.assertIn("FW_SIM_STALE", self.codes(result))
        violation = next(v for v in result["violations"] if v["code"] == "FW_SIM_STALE")
        self.assertIn("expected", violation)
        self.assertIn("actual", violation)
        self.assertNotEqual(violation["expected"], violation["actual"])

    def test_pass_without_uart_markers_is_failed(self):
        doc = self.make_report(
            markers_found=[], uart_text="boot without success markers\n"
        )
        # 故意绕过 finalize 的防伪造校验，模拟磁盘上被改写但重新计算 latest
        # report_sha256 的 pass 报告；G7 仍必须读取 UART 正文并拒绝。
        self.write_report_with_rehashed_latest(doc)
        result = self.evaluate()
        self.assertIn("FW_SIM_FAILED", self.codes(result))
        self.assertFalse(result["stats"]["firmware_simulation"]["all_required_pass"])

    def test_missing_renode_or_unverified_platform_is_blocked(self):
        for index, error_code in enumerate(("FW_TOOL_MISSING", "FW_PLATFORM_UNVERIFIED")):
            with self.subTest(error_code=error_code):
                task_id = f"fw-blocked-{index}"
                doc = self.make_report(
                    task_id=task_id, verdict="blocked", executed=False,
                    evidence="none",
                    error={"code": error_code, "message": "not executable in test"},
                    markers_found=[], logs=[],
                )
                self.finalize(doc)
                result = self.evaluate()
                self.assertIn("FW_SIM_BLOCKED", self.codes(result))
                self.assertNotIn("FW_SIM_STALE", self.codes(result))

    def test_executed_marker_failure_is_failed_even_if_platform_flag_false(self):
        self.target["simulation"]["platform_verified"] = False
        self.write_target(self.target)
        doc = self.make_report(
            verdict="fail", executed=True, evidence="none",
            markers_found=[], uart_text="no success markers\n",
            error={"code": "FW_SIM_MARKER_MISSING", "message": "markers missing"},
        )
        doc["checks"] = [c for c in doc["checks"] if c.get("id") != "FW-SIM-01"]
        doc["checks"].insert(1, {
            "id": "FW-SIM-01", "name": "模拟器执行", "pass": True,
            "detail": "进程已执行并退出",
        })
        self.write_report_with_rehashed_latest(doc)
        result = self.evaluate()
        self.assertIn("FW_SIM_FAILED", self.codes(result))
        self.assertNotIn("FW_SIM_BLOCKED", self.codes(result))

    def test_blocked_remains_primary_when_source_changed_but_keeps_hashes(self):
        doc = self.make_report(
            verdict="blocked", executed=False, evidence="none",
            error={"code": "FW_PLATFORM_UNVERIFIED", "message": "platform unverified"},
            markers_found=[], logs=[],
        )
        self.finalize(doc)
        source = self.fw / "src/main.c"
        source.write_bytes(source.read_bytes() + b"changed-after-block")
        result = self.evaluate()
        violation = next(v for v in result["violations"]
                         if v["target"] == "test-fc405")
        self.assertEqual(violation["code"], "FW_SIM_BLOCKED")
        self.assertIn("expected", violation)
        self.assertIn("actual", violation)
        self.assertIn("FW_PLATFORM_UNVERIFIED", violation["detail"])

    def test_firmware_none_remains_na_without_reading_targets(self):
        missing_env = {
            "PRODUCTCHAIN_FIRMWARE": "none",
            "PRODUCTCHAIN_FW_SIM_TARGETS": "does-not-exist",
        }
        result = self.evaluate(env=missing_env)
        self.assertEqual(result["violations"], [])
        self.assertFalse(result["stats"]["firmware_simulation"]["required"])
        self.assertFalse(result["stats"]["firmware_simulation"]["all_required_pass"])

    def test_real_flash_pass_without_sim_does_not_pass_and_is_reported_separately(self):
        doc = self.make_report(
            mode="flash", verdict="pass", executed=True, evidence="real_flash",
            markers_found=[], logs=[],
            extra={"real_flash": {
                "write_pass": True, "verify_pass": True, "reset_pass": True,
                "erase_scope": "written_regions_only",
            }},
        )
        self.finalize(doc)
        result = self.evaluate()
        self.assertIn("FW_SIM_MISSING", self.codes(result))
        flash = result["stats"]["real_flash"]
        self.assertTrue(flash["attempted"])
        self.assertTrue(flash["passed"])
        self.assertFalse(flash["hardware_boot"])
        self.assertIn("烧录并读回校验", result["scope_detail"]["physical"])
        self.assertIn("未取得实物启动", result["scope_detail"]["physical"])

    def test_tampered_real_flash_report_not_counted_and_warns(self):
        doc = self.make_report(
            mode="flash", verdict="pass", executed=True, evidence="real_flash",
            markers_found=[], logs=[],
            extra={"real_flash": {
                "write_pass": True, "verify_pass": True, "reset_pass": True,
                "erase_scope": "written_regions_only",
            }},
        )
        path = self.finalize(doc)
        tampered = json.loads(path.read_text(encoding="utf-8"))
        tampered["real_flash"]["verify_pass"] = False
        common.write_json_atomic(path, tampered)
        result = self.evaluate()
        flash = result["stats"]["real_flash"]
        self.assertFalse(flash["attempted"])
        self.assertFalse(flash["passed"])
        self.assertIn(self.target["id"], flash["invalid_targets"])
        self.assertTrue(any("real_flash" in warning for warning in result["warnings"]))
        # 必需 sim 的违规仍保留，不被 flash 校验替代。
        self.assertIn("FW_SIM_MISSING", self.codes(result))

    def test_auto_mcu_match_selects_required_target_not_bringup(self):
        esp = copy.deepcopy(self.target)
        esp["id"] = "esp32s3-bringup"
        esp["role"] = "bringup"
        esp["mcu"]["part"] = "ESP32-S3"
        self.write_target(esp)
        self.finalize(self.make_report())
        # 隔离仓库内置 Atlas target，仅保留本测试目录；自动匹配不能依赖全局列表。
        with unittest.mock.patch.object(
            fw_profiles, "target_directories",
            return_value=[self.targets],
        ):
            result = self.evaluate(env={"YUHENG_FWLAB_TARGETS": str(self.targets)})
        self.assertEqual(result["violations"], [], result["violations"])
        self.assertEqual(result["stats"]["firmware_simulation"]["required_targets"],
                         ["test-fc405"])

    def test_explicit_bringup_or_other_mcu_is_rejected(self):
        esp = copy.deepcopy(self.target)
        esp["id"] = "esp32s3-bringup"
        esp["role"] = "bringup"
        esp["mcu"]["part"] = "ESP32-S3"
        self.write_target(esp)
        result = self.evaluate(env={
            "YUHENG_FWLAB_TARGETS": str(self.targets),
            "PRODUCTCHAIN_FW_SIM_TARGETS": "esp32s3-bringup",
        })
        self.assertIn("FW_SIM_TARGET_MISMATCH", self.codes(result))
        self.assertTrue(any("role=required" in v["detail"] or "MCU" in v["detail"]
                            for v in result["violations"]))

        other = copy.deepcopy(self.target)
        other["id"] = "other-required"
        other["mcu"]["part"] = "OTHER-MCU"
        self.write_target(other)
        result = self.evaluate(env={
            "YUHENG_FWLAB_TARGETS": str(self.targets),
            "PRODUCTCHAIN_FW_SIM_TARGETS": "other-required",
        })
        self.assertIn("FW_SIM_TARGET_MISMATCH", self.codes(result))

    def test_explicit_multi_mcu_requires_target_mcus_mapping(self):
        second = copy.deepcopy(self.target)
        second["id"] = "second-fc"
        second["mcu"]["part"] = "STM32F405RGT6"
        self.write_target(second)
        env = {
            "YUHENG_FWLAB_TARGETS": str(self.targets),
            "PRODUCTCHAIN_FW_SIM_TARGETS": "test-fc405,second-fc",
        }
        result = self.evaluate(env=env)
        self.assertIn("FW_SIM_TARGET_MISSING", self.codes(result))
        self.assertIn("target_mcus", result["violations"][0]["detail"])

        profile = self.root / "multi-profile.json"
        profile.write_text(json.dumps({
            "firmware_simulation": {
                "required_targets": ["test-fc405", "second-fc"],
                "target_mcus": {
                    "test-fc405": "STM32F405RGT6",
                    "second-fc": "STM32F405RGT6",
                },
            }
        }), encoding="utf-8")
        # 映射一致后不再因“无法确认其他 MCU”报 TARGET_MISSING；没有报告
        # 只会产生 FW_SIM_MISSING。
        result = self.evaluate(env={
            **env, "PRODUCTCHAIN_PROFILE": str(profile),
        })
        self.assertNotIn("FW_SIM_TARGET_MISSING", self.codes(result))
        self.assertEqual(result["stats"]["firmware_simulation"]["required_targets"],
                         ["test-fc405", "second-fc"])

    def test_direct_profile_firmware_none_is_na_without_env_injection(self):
        profile = self.root / "none-profile.json"
        profile.write_text(json.dumps({
            "capabilities": {"firmware": "none"},
            "firmware_simulation": {"required_targets": ["missing-target"]},
        }), encoding="utf-8")
        result = self.evaluate(env={"PRODUCTCHAIN_PROFILE": str(profile)})
        self.assertEqual(result["violations"], [])
        self.assertFalse(result["stats"]["firmware_simulation"]["required"])

    def test_g7_requires_eligible_flag_and_verified_platform(self):
        doc = self.make_report()
        doc["g7_eligible"] = False
        self.write_report_with_rehashed_latest(doc)
        result = self.evaluate()
        self.assertFalse(result["stats"]["firmware_simulation"]["all_required_pass"])
        self.assertTrue(result["violations"])

        doc = self.make_report(task_id="fw-g7-support-2")
        doc["g7_eligible"] = True
        doc["target_support_verified"] = False
        doc["tool"]["target_support_verified"] = False
        self.write_report_with_rehashed_latest(doc)
        result = self.evaluate()
        self.assertFalse(result["stats"]["firmware_simulation"]["all_required_pass"])
        self.assertTrue(any("target_support_verified" in v["detail"]
                            for v in result["violations"]))

    def test_profile_required_targets_and_spec_fallback(self):
        profile = self.root / "profile.json"
        profile.write_text(json.dumps({
            "firmware_simulation": {"required_targets": ["from-profile"]}
        }), encoding="utf-8")
        ids, source, error = g7.resolve_required_targets(
            str(self.work), env={"PRODUCTCHAIN_PROFILE": str(profile)},
            project_root=str(self.root),
        )
        self.assertEqual(ids, ["from-profile"])
        self.assertIsNone(error)
        spec_repo = self.root / "spec"
        spec_repo.mkdir()
        (spec_repo / "spec.v2.json").write_text(json.dumps({
            "capabilities": {"firmware_simulation": {
                "required_targets": ["from-spec", "second-target"]
            }}
        }), encoding="utf-8")
        ids, source, error = g7.resolve_required_targets(
            str(self.work), spec_repo=str(spec_repo), env={},
            project_root=str(self.root),
        )
        self.assertEqual(ids, ["from-spec", "second-target"])
        self.assertIn("spec.v2.json", source)

    def test_zero_or_multiple_mcu_matches_are_target_missing(self):
        with unittest.mock.patch.object(
            fw_profiles, "target_directories", return_value=[self.targets]
        ):
            # 加入同 MCU 的第二个 required，自动匹配不得猜测选哪个。
            second = copy.deepcopy(self.target)
            second["id"] = "test-fc405-dup"
            self.write_target(second)
            result = self.evaluate(env={"YUHENG_FWLAB_TARGETS": str(self.targets)})
        self.assertIn("FW_SIM_TARGET_MISSING", self.codes(result))
        self.assertIn("2", next(v["detail"] for v in result["violations"]
                                if v["code"] == "FW_SIM_TARGET_MISSING"))

    def test_archive_source_verification_does_not_require_binaries(self):
        self.finalize(self.make_report())
        # 模拟交付包：保留完整源码、清单和日志，删除实际 ELF。
        (self.fw / "build/app.elf").unlink()
        result = self.evaluate(validation_mode="archive")
        self.assertEqual(result["violations"], [], result["violations"])
        self.assertTrue(result["stats"]["firmware_simulation"]["all_required_pass"])

    def test_scope_gap_is_unsupported(self):
        doc = self.make_report()
        doc["scope"]["simulated"] = ["cpu", "flash"]
        self.write_report_with_rehashed_latest(doc)
        result = self.evaluate()
        self.assertIn("FW_SIM_SCOPE_UNSUPPORTED", self.codes(result))


if __name__ == "__main__":
    unittest.main()
