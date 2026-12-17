# -*- coding: utf-8 -*-
"""P6 · gap_register 的 firmware_readiness 细分测试。"""
from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "engine/skills/product-chain/scripts/gap_register.py"
SPEC = importlib.util.spec_from_file_location("gap_register_p6", SCRIPT)
assert SPEC and SPEC.loader
gap = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gap)


class FirmwareReadinessTest(unittest.TestCase):
    def test_missing_fwlab_keeps_four_open_and_no_fabricated_pass(self):
        with tempfile.TemporaryDirectory() as td:
            readiness = gap.build_firmware_readiness(Path(td) / "firmware")
        self.assertEqual(set(readiness), {
            "simulation", "real_flash", "hardware_boot", "peripheral_model"
        })
        self.assertEqual(readiness["simulation"]["status"], "open")
        self.assertEqual(readiness["real_flash"]["status"], "open")
        self.assertEqual(readiness["hardware_boot"]["status"], "open")
        self.assertEqual(readiness["peripheral_model"]["status"], "open")
        for item in readiness.values():
            self.assertEqual(item["gate"], "G7")
            self.assertTrue(item["closure_criteria"])
        self.assertIsNone(readiness["simulation"]["all_required_pass"])

    def test_blocked_latest_is_blocked_and_real_flash_remains_open(self):
        with tempfile.TemporaryDirectory() as td:
            fw = Path(td) / "firmware"
            task = fw / "fwlab/tasks/fw-blocked/report.json"
            task.parent.mkdir(parents=True)
            report = {
                "schema": "yuheng/fwlab-report@1",
                "report_id": "fw-blocked",
                "target": {"id": "atl-fc405", "mcu": "STM32F405RGT6", "role": "required"},
                "mode": "simulate", "verdict": "blocked", "executed": False,
                "evidence_level": "none",
                "scope": {"simulated": [], "not_covered": ["imu", "esc_pwm"]},
                "error": {"code": "FW_PLATFORM_UNVERIFIED", "message": "platform unverified"},
            }
            task.write_text(json.dumps(report), encoding="utf-8")
            (fw / "fwlab/latest.json").write_text(json.dumps({
                "schema": "yuheng/fwlab-latest@1",
                "targets": {"atl-fc405": {
                    "report_path": "tasks/fw-blocked/report.json",
                    "mode": "simulate", "verdict": "blocked",
                }},
            }), encoding="utf-8")
            readiness = gap.build_firmware_readiness(fw)
        self.assertEqual(readiness["simulation"]["status"], "blocked")
        self.assertIn("FW_PLATFORM_UNVERIFIED", readiness["simulation"]["reason"])
        self.assertEqual(readiness["real_flash"]["status"], "open")
        self.assertEqual(readiness["hardware_boot"]["status"], "open")
        self.assertEqual(readiness["peripheral_model"]["status"], "blocked")

    def test_real_flash_and_boot_are_separate_from_simulation(self):
        with tempfile.TemporaryDirectory() as td:
            fw = Path(td) / "firmware"
            task = fw / "fwlab/tasks/fw-flash/report.json"
            task.parent.mkdir(parents=True)
            report = {
                "target": {"id": "atl-fc405"},
                "mode": "flash", "verdict": "pass", "executed": True,
                "evidence_level": "hardware_boot",
                "scope": {"simulated": [], "physical_flash": True,
                          "physical_power_on": True,
                          "not_covered": ["imu", "esc_pwm"]},
                "real_flash": {"write_pass": True, "verify_pass": True,
                               "reset_pass": True},
                "hardware_boot": {"pass": True, "markers": ["BOOT_LOG_OK"]},
            }
            task.write_text(json.dumps(report), encoding="utf-8")
            (fw / "fwlab/latest.json").write_text(json.dumps({
                "targets": {"atl-fc405": {
                    "report_path": "tasks/fw-flash/report.json"
                }}
            }), encoding="utf-8")
            readiness = gap.build_firmware_readiness(fw)
        self.assertEqual(readiness["simulation"]["status"], "open")
        self.assertEqual(readiness["real_flash"]["status"], "closed")
        self.assertEqual(readiness["hardware_boot"]["status"], "closed")
        self.assertEqual(readiness["peripheral_model"]["status"], "blocked")


if __name__ == "__main__":
    unittest.main()
