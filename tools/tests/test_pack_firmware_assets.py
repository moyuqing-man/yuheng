# -*- coding: utf-8 -*-
"""发布脚本必须把固件技能及其锁定文件一起带入 stage。"""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]


class PackFirmwareAssetsTests(unittest.TestCase):
    def test_skills_lock_is_copied_and_required_with_firmware_skill(self):
        text = (ROOT / "pack.ps1").read_text(encoding="utf-8-sig")
        self.assertIn('Copy-Item (Join-Path $root "skills.lock.json") $stage', text)
        self.assertIn('"skills\\firmware.verify.json", "skills.lock.json"', text)
        self.assertTrue((ROOT / "skills.lock.json").is_file())
        lock = (ROOT / "skills.lock.json").read_text(encoding="utf-8")
        self.assertIn('"id": "firmware.verify"', lock)


if __name__ == "__main__":
    unittest.main()
