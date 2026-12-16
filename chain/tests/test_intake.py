# -*- coding: utf-8 -*-
"""PC-10 输入适配层用例：文字/参考图各产出合规 model.graph；缺尺寸 assumed[] 非空且 G0 可查；
多视图/视频接口位输出 views.json 契约（不假装建模）。
"""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "chain"))
sys.path.insert(0, str(ROOT / "tools"))
import intake  # noqa: E402
import validate_graph  # noqa: E402

FIX = ROOT / "fixtures" / "intake"


class IntakeTest(unittest.TestCase):
    def test_text_bracket_wish_produces_valid_graph(self):
        res = intake.run("text", text="墙面自行车挂架，壁挂安装，承重 15kg", sku="bike-hook")
        self.assertTrue(validate_graph.validate_graph(res["graph"])["pass"])
        self.assertEqual(res["category"], "bracket")
        self.assertTrue(res["assumed"], "缺尺寸必须 assumed[] 非空")
        self.assertEqual(res["g0"]["gate"], "G0")
        self.assertEqual(res["g0"]["status"], "degraded")
        self.assertTrue(res["g0"]["pass"])
        self.assertGreater(res["g0"]["assumed_count"], 0)
        for key in ("brief", "concept", "geometry_strategy", "assumed", "confidence", "g0"):
            self.assertIn(key, res)
        self.assertIn("L1_whole", res["concept"])
        self.assertIn("L2_disciplines", res["concept"])
        self.assertIn("L3_layout", res["concept"])
        # 载荷被正确解析：15 kg → 147.2 N
        lc = next(x for x in res["graph"]["loadcases"] if x["type"] == "static")
        self.assertAlmostEqual(lc["params"]["load_n"], 147.2, places=1)

    def test_text_enclosure_template_with_sizes(self):
        res = intake.run("text", text="做一个 90×60×25mm 的 ABS 外壳，壁厚 2mm", sku="box-demo")
        self.assertEqual(res["category"], "enclosure")
        v = validate_graph.validate_graph(res["graph"])
        self.assertTrue(v["pass"], v["errors"][:4])
        disc_cats = {d["category"] for d in res["graph"]["disciplines"]}
        self.assertEqual(disc_cats, {"structural", "thermal", "safety"})
        # 给出的 3 维尺寸进了 dims，未给的（如材料/内部功耗）仍在 assumed 或默认里
        part_ids = {p["id"] for p in res["graph"]["parts"]}
        self.assertEqual(part_ids, {"P-shell-top", "P-shell-bottom", "P-screw"})
        self.assertTrue(res["assumed"])

    def test_image_adapter_fixture(self):
        img = FIX / "reference_bracket.png"
        self.assertTrue(img.is_file(), "需要参考图 fixture")
        res = intake.run("image", image=str(img), hint="壁挂支架参考图", sku="ref-bracket")
        v = validate_graph.validate_graph(res["graph"])
        self.assertTrue(v["pass"], v["errors"][:4])
        self.assertEqual(res["mode"], "image")
        self.assertEqual(res["g0"]["mode"], "image")
        self.assertEqual(res["g0"]["status"], "degraded")
        self.assertTrue(res["assumed"])
        self.assertIn("scale_mm", res["g0"]["assumed_fields"])
        self.assertIn("input_limitation", res["geometry_strategy"])
        self.assertFalse(res["geometry_strategy"]["image_meta"]["scale_known"])

    def test_run_to_dir_writes_g0_and_graph(self):
        with tempfile.TemporaryDirectory() as td:
            res = intake.run_to_dir("text", td, text="做一个挂架", sku="wish-g0")
            self.assertTrue((Path(td) / "model.graph.json").is_file())
            self.assertTrue((Path(td) / "input_quality.json").is_file())
            self.assertTrue((Path(td) / "brief.md").is_file())
            g0 = json.loads((Path(td) / "input_quality.json").read_text(encoding="utf-8"))
            self.assertEqual(g0["status"], "degraded")
            self.assertGreater(g0["assumed_count"], 0)
            self.assertTrue(res["written"])

    def test_fixture_files_exist_and_validate(self):
        for case in ("text_bike_hook", "image_bracket"):
            gpath = FIX / case / "model.graph.json"
            qpath = FIX / case / "input_quality.json"
            self.assertTrue(gpath.is_file(), gpath)
            self.assertTrue(qpath.is_file(), qpath)
            graph = json.loads(gpath.read_text(encoding="utf-8"))
            res = validate_graph.validate_graph(graph)
            self.assertTrue(res["pass"], f"{case}: {res['errors'][:4]}")
            q = json.loads(qpath.read_text(encoding="utf-8"))
            self.assertEqual(q["gate"], "G0")
            self.assertGreater(q["assumed_count"], 0)

    def test_multiview_interface_outputs_views_contract(self):
        with tempfile.TemporaryDirectory() as td:
            for i in range(2):
                (Path(td) / f"v{i}.png").write_bytes(b"\x89PNG\r\n\x1a\n")
            res = intake.run("multiview", views_dir=td, sku="mv-demo")
            views = res["views"]
            self.assertEqual(views["schema"], "mf.views/1")
            self.assertEqual(len(views["views"]), 2)
            self.assertEqual(views["diagnostics"]["carving"], "interface_only")
            self.assertTrue(res["assumed"])
            self.assertEqual(res["g0"]["mode"], "multiview")
            self.assertEqual(res["g0"]["status"], "degraded")
            self.assertEqual(res["geometry_strategy"]["status"], "interface_only")

    def test_video_interface_pending_frames(self):
        res = intake.run("video", video="demo.mp4", sku="vid-demo")
        self.assertEqual(res["views"]["schema"], "mf.views/1")
        self.assertEqual(res["views"]["diagnostics"]["pending"], "video_frame_extract")
        self.assertEqual(res["g0"]["mode"], "video")
        self.assertEqual(res["g0"]["status"], "degraded")
        self.assertIn("抽帧", res["brief"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
