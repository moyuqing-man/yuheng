# -*- coding: utf-8 -*-
"""PC-23 多视图/视频 → 视觉外壳 → STL 用例（合成正交环拍剪影，验证尺寸/体积/单连通/可打印）。"""
from __future__ import annotations

import json
import math
import struct
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "chain"))
from intake import hull  # noqa: E402

W_MM, H_MM, D_MM = 100.0, 60.0, 40.0
PX_PER_MM = 1.5
IMG = 260


def render_view(az_deg: float) -> Image.Image:
    th = math.radians(az_deg)
    ext_w = W_MM * abs(math.cos(th)) + D_MM * abs(math.sin(th))
    w_px = max(2, int(round(ext_w * PX_PER_MM)))
    h_px = int(round(H_MM * PX_PER_MM))
    arr = np.zeros((IMG, IMG), dtype=np.uint8)
    r0 = (IMG - h_px) // 2
    c0 = (IMG - w_px) // 2
    arr[r0:r0 + h_px, c0:c0 + w_px] = 255
    return Image.fromarray(arr, mode="L")


def write_views(directory: Path, n: int = 8) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    for i in range(n):
        render_view(360.0 * i / n).save(directory / f"v{i:02d}.png")


class HullTest(unittest.TestCase):
    def test_multiview_carve_recovers_box_and_writes_stl(self):
        with tempfile.TemporaryDirectory() as td:
            td = Path(td)
            views = td / "views"
            write_views(views, 8)
            res = hull.run_multiview_carve(views_dir=str(views), out_dir=str(td / "out"),
                                           sku="box-demo", height_mm=H_MM, voxel=40)
            rep = json.loads((td / "out" / "hull_report.json").read_text(encoding="utf-8"))
            self.assertTrue(rep["pass"], rep.get("checks"))
            self.assertEqual(rep["views_valid"], 8)
            self.assertEqual(rep["pose_source"], "assumed_ring")
            self.assertTrue(rep["single_body"])
            bb = rep["bbox_mm"]
            self.assertAlmostEqual(bb["x"], W_MM, delta=10.0)
            self.assertAlmostEqual(bb["y"], H_MM, delta=6.0)
            self.assertAlmostEqual(bb["z"], D_MM, delta=10.0)
            expect_vol = W_MM * H_MM * D_MM
            self.assertAlmostEqual(rep["volume_mm3"], expect_vol, delta=expect_vol * 0.2)
            # STL 校验：80 字节头 + uint32 面数 + 50 字节/面
            stl = td / "out" / "models" / "visual_hull.stl"
            self.assertTrue(stl.is_file())
            data = stl.read_bytes()
            ntri = struct.unpack("<I", data[80:84])[0]
            self.assertGreater(ntri, 100)
            self.assertEqual(len(data), 84 + 50 * ntri)
            self.assertEqual(ntri, rep["triangles"])
            # views.json 契约 + 诊断
            vj = json.loads((td / "out" / "views.json").read_text(encoding="utf-8"))
            self.assertEqual(vj["schema"], "mf.views/1")
            self.assertEqual(vj["diagnostics"]["carving"], "visual_hull_voxel")
            self.assertTrue(vj["diagnostics"]["masks_ready"])
            self.assertTrue(vj["diagnostics"]["scale_calibrated"])
            # G0：有角度假设 → degraded，但允许继续
            g0 = res["g0"]
            self.assertEqual(g0["status"], "degraded")
            self.assertTrue(any(a["field"] == "azimuth_deg" for a in res["assumed"]))

    def test_multiview_without_height_fails_scale_check(self):
        with tempfile.TemporaryDirectory() as td:
            td = Path(td)
            write_views(td / "views", 4)
            res = hull.run_multiview_carve(views_dir=str(td / "views"), out_dir=str(td / "out"),
                                           sku="nodim", height_mm=None, voxel=24)
            rep = json.loads((td / "out" / "hull_report.json").read_text(encoding="utf-8"))
            self.assertFalse(rep["pass"])
            chk = {c["id"]: c["pass"] for c in rep["checks"]}
            self.assertFalse(chk["SCALE_CALIBRATED"])
            self.assertTrue(any("scale" in f for f in res["g0"]["assumed_fields"]))

    def test_video_gif_frames_to_hull(self):
        with tempfile.TemporaryDirectory() as td:
            td = Path(td)
            frames = [render_view(360.0 * i / 8) for i in range(8)]
            video = td / "spin.gif"
            frames[0].save(video, save_all=True, append_images=frames[1:], duration=200, loop=0)
            try:
                res = hull.run_video_carve(video=str(video), out_dir=str(td / "out"),
                                           sku="spin", height_mm=H_MM, max_frames=8, voxel=28)
            except Exception as exc:  # 无解码器则跳过
                self.skipTest(f"imageio 无法读 GIF：{exc}")
            if res.get("frames_extracted", 0) < 2:
                self.skipTest("imageio 抽帧不足（环境解码限制）")
            self.assertEqual(res["mode"], "video")
            rep = json.loads((td / "out" / "hull_report.json").read_text(encoding="utf-8"))
            self.assertTrue(rep["pass"], rep.get("checks"))
            self.assertTrue((td / "out" / "models" / "visual_hull.stl").is_file())
            vj = json.loads((td / "out" / "views.json").read_text(encoding="utf-8"))
            self.assertIsNone(vj["diagnostics"]["pending"])
            self.assertGreaterEqual(vj["diagnostics"]["video_frames_extracted"], 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
