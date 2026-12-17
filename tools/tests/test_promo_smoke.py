# -*- coding: utf-8 -*-
"""promo/tools 的轻量离线 smoke；不合成音视频、不调用外部生成服务。"""
from __future__ import annotations

import importlib.util
import py_compile
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
TOOLS = ROOT / "promo" / "tools"


class PromoToolsSmokeTest(unittest.TestCase):
    def test_all_promo_scripts_compile(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            for script in TOOLS.glob("*.py"):
                with self.subTest(script=script.name):
                    py_compile.compile(
                        str(script),
                        cfile=str(Path(td) / (script.stem + ".pyc")),
                        doraise=True,
                    )

    @unittest.skipUnless(importlib.util.find_spec("PIL"), "Pillow not installed")
    def test_contact_help_is_offline_import_smoke(self) -> None:
        proc = subprocess.run(
            [sys.executable, str(TOOLS / "contact.py"), "--help"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("--frames", proc.stdout)

    @unittest.skipUnless(importlib.util.find_spec("PIL"), "Pillow not installed")
    def test_prep_assets_import_and_parse_drill(self) -> None:
        spec = importlib.util.spec_from_file_location("promo_prep_assets", TOOLS / "prep_assets.py")
        self.assertIsNotNone(spec)
        self.assertIsNotNone(spec.loader)
        module = importlib.util.module_from_spec(spec)
        # 原模块 import 时会创建 promo/assets；smoke 不应改工作区。
        with mock.patch("pathlib.Path.mkdir"):
            spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as td:
            drill = Path(td) / "board.drl"
            drill.write_text("T1C0.200\nX1.000Y2.000\n", encoding="utf-8")
            holes = module.parse_drill(drill)
        self.assertEqual(len(holes), 1)
        self.assertAlmostEqual(holes[0]["d"], 0.2)


if __name__ == "__main__":
    unittest.main()
