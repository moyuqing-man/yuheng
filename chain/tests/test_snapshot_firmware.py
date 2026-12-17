# -*- coding: utf-8 -*-
"""离线快照 firmware 摘要的防篡改与空态测试（仅标准库）。"""
from __future__ import annotations

import hashlib
import importlib.util
import json
import tempfile
import unittest
import unittest.mock
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("export_snapshot", ROOT / "tools" / "export_snapshot.py")
assert SPEC and SPEC.loader
snapshot = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(snapshot)


def write_json(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class SnapshotFirmwareTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _make_latest(self, *, verdict: str = "blocked", mode: str = "simulate", report=None) -> tuple[Path, Path]:
        fwlab = self.root / "work" / "atlas4" / "firmware" / "fwlab"
        task = "fw-test-001"
        report_path = fwlab / "tasks" / task / "report.json"
        doc = report or {
            "schema": "yuheng/fwlab-report@1",
            "report_id": task,
            "generated_at": "2026-12-16T02:42:54Z",
            "target": {"id": "atl-fc405", "mcu": "STM32F405RGT6", "role": "required"},
            "mode": mode,
            "verdict": verdict,
            "executed": verdict == "pass",
            "evidence_level": "instruction_simulation" if mode == "simulate" else "visual_only",
            "g7_eligible": verdict == "pass" and mode == "simulate",
            "image": {
                "image_set_sha256": None,
                "source_set_sha256": "b" * 64,
                "images": [],
            },
            "checks": [],
            "markers": {"expected": [], "found": [], "missing": []},
            "scope": {"simulated": [], "not_covered": ["imu", "power_tree"],
                      "physical_flash": False, "physical_power_on": False},
            "logs": [],
            "error": None if verdict == "pass" else {
                "code": "FW_PLATFORM_UNVERIFIED", "message": "不得进入摘要的完整错误正文",
                "path": "C:/secret/path",
            },
        }
        write_json(report_path, doc)
        digest = sha(report_path)
        latest = {
            "schema": "yuheng/fwlab-latest@1",
            "updated_at": "2026-12-16T02:42:55Z",
            "targets": {
                "atl-fc405": {
                    "report_path": f"tasks/{task}/report.json",
                    "mode": mode,
                    "verdict": verdict,
                    "source_set_sha256": "b" * 64,
                    "image_set_sha256": None,
                    "generated_at": doc["generated_at"],
                    "report_sha256": digest,
                }
            },
        }
        write_json(fwlab / "latest.json", latest)
        return fwlab, report_path

    def test_no_evidence_is_explicit_not_run(self) -> None:
        result = snapshot.collect_firmware(self.root)
        self.assertEqual(result["status"], "not_run")
        self.assertEqual(result["targets"], [])
        self.assertEqual(result["real_flash"], "not_executed")
        self.assertEqual(result["hardware_boot"], "not_verified")

    def test_blocked_report_is_not_promoted_to_pass(self) -> None:
        self._make_latest(verdict="blocked")
        result = snapshot.collect_firmware(self.root)
        self.assertEqual(result["status"], "blocked")
        self.assertEqual(result["target"], "atl-fc405")
        self.assertEqual(result["mode"], "simulate")
        self.assertEqual(result["verdict"], "blocked")
        self.assertEqual(result["instruction_sim"], "blocked")
        self.assertEqual(result["error_code"], "FW_PLATFORM_UNVERIFIED")
        self.assertEqual(result["image_short"], "—", "source hash 不得冒充镜像短哈希")
        self.assertTrue(result["report_hash_valid"])
        self.assertFalse(result["g7_eligible"])
        self.assertEqual(result["real_flash"], "not_executed")
        self.assertEqual(result["hardware_boot"], "not_verified")
        self.assertNotIn("不得进入摘要的完整错误正文", json.dumps(result, ensure_ascii=False))
        mobile = snapshot.mobile_firmware_payload(result)
        encoded = json.dumps(mobile, ensure_ascii=False)
        self.assertNotIn("work/atlas4", encoded)
        self.assertNotIn("archive_violation_codes", encoded)
        self.assertFalse(mobile["paths_included"])
        self.assertEqual(mobile["source"], "snapshot")

    def test_tampered_pass_report_becomes_invalid(self) -> None:
        _fwlab, report_path = self._make_latest(verdict="blocked")
        doc = json.loads(report_path.read_text(encoding="utf-8"))
        doc["verdict"] = "pass"
        doc["executed"] = True
        doc["g7_eligible"] = True
        write_json(report_path, doc)  # 不改 latest.report_sha256
        result = snapshot.collect_firmware(self.root)
        self.assertEqual(result["status"], "invalid")
        self.assertEqual(result["verdict"], "invalid")
        self.assertFalse(result["report_hash_valid"])
        self.assertFalse(result["g7_eligible"])
        self.assertNotEqual(result["real_flash"], "passed")

    def _make_eligible_candidate(self, *, support: bool = True):
        fwlab, report_path = self._make_latest(verdict="blocked")
        doc = json.loads(report_path.read_text(encoding="utf-8"))
        doc.update({
            "verdict": "pass", "executed": True,
            "evidence_level": "instruction_simulation", "g7_eligible": True,
            "error": None,
            "target_support_verified": support,
            "checks": [
                {"id": "FW-IMG-01", "pass": True},
                {"id": "FW-SIM-01", "pass": True},
                {"id": "FW-SIM-02", "pass": True},
            ],
            "markers": {"expected": ["BOOT_LOG_OK"], "found": ["BOOT_LOG_OK"], "missing": []},
            "scope": {
                "required_scope": ["cpu", "usart1"], "simulated": ["cpu", "usart1"],
                "not_covered": ["imu"], "physical_flash": False, "physical_power_on": False,
            },
            "tool": {"name": "renode", "version": "test", "target_support_verified": support},
            # 报告级候选条件齐全；归档/source_current 由测试桩独立控制。
            "logs": [],
        })
        write_json(report_path, doc)
        latest_path = fwlab / "latest.json"
        latest = json.loads(latest_path.read_text(encoding="utf-8"))
        summary = latest["targets"]["atl-fc405"]
        summary.update({
            "mode": "simulate", "verdict": "pass",
            "source_set_sha256": doc["image"]["source_set_sha256"],
            "image_set_sha256": doc["image"]["image_set_sha256"],
            "generated_at": doc["generated_at"], "report_sha256": sha(report_path),
        })
        write_json(latest_path, latest)
        return fwlab, report_path, latest_path

    def _patch_archive_result(self, source_current):
        class Result:
            ok = True
            violations = []
            warnings = []
        Result.source_current = source_current
        return unittest.mock.patch.object(
            snapshot, "_fw_archive_verify",
            return_value=(True, "archive_pass", [], Result.source_current),
        )

    def test_pass_report_requires_successfully_recomputed_current_source(self) -> None:
        self._make_eligible_candidate()
        for source_current in (False, None):
            with self.subTest(source_current=source_current):
                with self._patch_archive_result(source_current):
                    result = snapshot.collect_firmware(self.root)
                row = result["targets"][0]
                self.assertEqual(row["verdict"], "pass", "原始历史报告状态必须保留")
                self.assertFalse(row["g7_eligible"], "source_current 非 true 时不得判 G7 合格")
                self.assertEqual(row["g7_status"], "source_unverified")
                self.assertFalse(result["g7_eligible"])
                self.assertIn("源码", row["g7_reason"])

    def test_missing_target_support_verified_cannot_be_g7_even_with_rehashed_latest(self) -> None:
        _fwlab, report_path, latest_path = self._make_eligible_candidate(support=False)
        doc = json.loads(report_path.read_text(encoding="utf-8"))
        doc.pop("target_support_verified", None)
        doc["tool"].pop("target_support_verified", None)
        write_json(report_path, doc)
        latest = json.loads(latest_path.read_text(encoding="utf-8"))
        latest["targets"]["atl-fc405"]["report_sha256"] = sha(report_path)
        write_json(latest_path, latest)
        with self._patch_archive_result(True):
            result = snapshot.collect_firmware(self.root)
        row = result["targets"][0]
        self.assertTrue(row["report_hash_valid"], "测试必须绕过哈希不一致，单独验证支持认证条件")
        self.assertFalse(row["g7_eligible"], "缺少 target_support_verified 时不得判 G7 合格")
        self.assertEqual(row["g7_status"], "support_unverified")
        self.assertIn("target_support_verified", row["g7_reason"])

    def test_complete_candidate_with_current_source_passes_g7(self) -> None:
        self._make_eligible_candidate()
        with self._patch_archive_result(True):
            result = snapshot.collect_firmware(self.root)
        row = result["targets"][0]
        self.assertTrue(row["g7_eligible"], row["g7_reason"])
        self.assertEqual(row["g7_status"], "verified")
        self.assertTrue(result["g7_eligible"])

    def _make_flash_candidate(self, *, boot: bool = False):
        fwlab, report_path = self._make_latest(verdict="blocked", mode="flash")
        doc = json.loads(report_path.read_text(encoding="utf-8"))
        doc.update({
            "mode": "flash", "verdict": "pass", "executed": True,
            "evidence_level": "hardware_boot" if boot else "real_flash",
            "g7_eligible": False, "error": None,
            "real_flash": {"write_pass": True, "verify_pass": True,
                           "reset_pass": True},
            "hardware_boot": {"pass": boot, "attempted": True,
                              "markers": ["BOOT_LOG_OK"] if boot else []},
            "scope": {"required_scope": [], "simulated": [], "not_covered": [],
                      "physical_flash": True, "physical_power_on": boot},
            "tool": {"name": "openocd", "version": "test"},
        })
        write_json(report_path, doc)
        latest_path = fwlab / "latest.json"
        latest = json.loads(latest_path.read_text(encoding="utf-8"))
        latest["targets"]["atl-fc405"].update({
            "mode": "flash", "verdict": "pass", "report_sha256": sha(report_path),
        })
        write_json(latest_path, latest)
        return fwlab, report_path, latest_path

    def test_flash_and_boot_require_full_archive_verification(self) -> None:
        self._make_flash_candidate(boot=True)
        with self._patch_archive_result(True):
            result = snapshot.collect_firmware(self.root)
        row = result["targets"][0]
        self.assertEqual(row["real_flash"], "passed")
        self.assertEqual(row["hardware_boot"], "passed")

        # 完整验真失败：即使重算 latest 且原始布尔全 true，也不得显示 passed。
        with unittest.mock.patch.object(
            snapshot, "_fw_archive_verify",
            return_value=(False, "archive_failed", ["FW_BOOT_MARKER_MISSING"], True),
        ):
            result = snapshot.collect_firmware(self.root)
        row = result["targets"][0]
        self.assertNotEqual(row["real_flash"], "passed")
        self.assertNotEqual(row["hardware_boot"], "passed")
        self.assertEqual(row["real_flash"], "unverified")
        self.assertIn(row["hardware_boot"], {"unverified", "not_verified"})

    def test_flash_history_with_source_drift_is_marked_source_unverified(self) -> None:
        self._make_flash_candidate()
        with self._patch_archive_result(False):
            result = snapshot.collect_firmware(self.root)
        row = result["targets"][0]
        self.assertEqual(row["real_flash"], "passed:source_unverified")
        self.assertFalse(row["g7_eligible"])

    def test_delivery_package_fallback(self) -> None:
        fwlab = self.root / "deliverables" / "drone-product" / "firmware" / "fwlab"
        task = "fw-package-001"
        report_path = fwlab / "tasks" / task / "report.json"
        doc = {
            "schema": "yuheng/fwlab-report@1", "report_id": task,
            "generated_at": "2026-12-16T03:00:00Z",
            "target": {"id": "atl-fc405", "mcu": "STM32F405RGT6", "role": "required"},
            "mode": "visual", "verdict": "pass", "executed": True,
            "evidence_level": "visual_only", "g7_eligible": False,
            "image": {"image_set_sha256": None, "source_set_sha256": None, "images": []},
            "checks": [{"pass": True}], "markers": {},
            "scope": {"not_covered": [], "physical_flash": False, "physical_power_on": False},
            "logs": [], "error": None,
        }
        write_json(report_path, doc)
        write_json(fwlab / "latest.json", {
            "schema": "yuheng/fwlab-latest@1", "targets": {"atl-fc405": {
                "report_path": f"tasks/{task}/report.json", "mode": "visual",
                "verdict": "pass", "generated_at": doc["generated_at"],
                "report_sha256": sha(report_path),
            }},
        })
        result = snapshot.collect_firmware(self.root)
        row = result["targets"][0]
        self.assertEqual(row["source_kind"], "package")
        self.assertEqual(row["instruction_sim"], "visual_only")
        self.assertFalse(row["g7_eligible"])


if __name__ == "__main__":
    unittest.main()
