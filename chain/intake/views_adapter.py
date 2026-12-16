# -*- coding: utf-8 -*-
"""多视图 / 视频 adapter 接口位（PC-10；算法实现留 PC-23）。

按 docs/多视图与视频建模实施.md 的 `mf.views/1` 契约输出 views.json：
- 多视图：收集视图图片 → views[]（id/image/azimuth_deg/elevation_deg/pixel_scale/usable…）+ 假设角度/标定；
- 视频：只建接口骨架（frames → views 由 PC-23 抽帧与主体锁定实现），不假装产出模型。
"""
from __future__ import annotations

import os
from pathlib import Path
from typing import Any

from .quality import build_g0

IMG_EXT = {".png", ".jpg", ".jpeg", ".webp", ".bmp"}


def _views_watermark(kind: str, images: list[Path], poses: list[dict[str, Any]] | None) -> dict[str, Any]:
    n = len(images)
    poses = poses or []
    views = []
    declared = len(poses) >= n and n > 0
    for i, p in enumerate(images):
        az = None
        if i < len(poses) and isinstance(poses[i], dict) and poses[i].get("azimuth_deg") is not None:
            az = float(poses[i]["azimuth_deg"])
        elif not poses:
            az = round(360.0 * i / max(n, 1), 1)
        views.append({
            "id": f"v{i:02d}",
            "image": p.name,
            "mask": None,
            "azimuth_deg": az,
            "elevation_deg": 0.0,
            "pixel_scale": 1.0,
            "track_quality": None,
            "quality": None,
            "usable": True,
            "pose_source": "declared" if declared else "assumed_ring",
        })
    span = 0.0
    if n >= 2 and all(v["azimuth_deg"] is not None for v in views):
        azs = sorted(v["azimuth_deg"] for v in views)
        span = round(max(azs) - min(azs), 1)
    return {
        "schema": "mf.views/1",
        "name": kind,
        "subject_type": "artifact",
        "coordinate_system": "Y-up, +Z toward viewer, orthographic; az=0/el=0 <=> front view",
        "height_units": 2.0,
        "scale_ref": {"view": "v00" if views else None, "px_per_unit": None, "ref_height_px": None},
        "pose_source": "declared" if declared else "assumed_ring",
        "views": views,
        "diagnostics": {
            "view_span_deg": span,
            "valid_views": len(views),
            "dropped_views": [],
            "masks_ready": False,
            "scale_calibrated": False,
            "carving": "interface_only",
            "note": "PC-10 只接契约与接口位；多视图雕刻/主体锁定/角度反解由 PC-23 实现（docs/多视图与视频建模实施.md）",
        },
    }


def run_multiview(*, views_dir: str, sku: str | None = None, poses: list[dict[str, Any]] | None = None,
                  out_dir: str = "") -> dict[str, Any]:
    vd = Path(views_dir) if views_dir else Path("")
    images: list[Path] = []
    if views_dir and vd.is_dir():
        images = sorted(p for p in vd.iterdir() if p.is_file() and p.suffix.lower() in IMG_EXT)
    n = len(images)
    sku = sku or "multiview"
    assumed: list[dict[str, Any]] = []
    missing: list[str] = []
    if not poses:
        assumed.append({"field": "azimuth_deg", "value": "even_ring",
                        "why": "未声明各视图角度：按 0–360° 均匀环假设（PC-23 可用主体/轮廓反解角度）"})
    if n == 0:
        missing.append("views")
    if n < 2:
        missing.append("valid_views>=2")
    assumed.append({"field": "scale_ref.px_per_unit", "value": None,
                    "why": "未给比例尺/参照物：像素-世界单位换算待标定"})
    assumed.append({"field": "mask", "value": None,
                    "why": "主体 mask 尚未生成（由 lineart-output/PC-23 主体锁定产生）"})
    views_json = _views_watermark(sku, images, poses)
    confidence = 0.3 if n < 2 else (0.45 if not poses else 0.55)
    checks = [
        {"id": "INPUT_PRESENT", "pass": bool(views_dir),
         "detail": f"视图目录：{views_dir}" if views_dir else "缺少视图目录"},
        {"id": "VIEW_COUNT", "pass": n >= 2, "detail": f"发现 {n} 张视图（需 ≥2）"},
        {"id": "SCALE_CALIBRATED", "pass": False, "detail": "缺比例尺：scale_ref.px_per_unit 待标定"},
        {"id": "MASKS_READY", "pass": False, "detail": "mask 未生成（PC-23）"},
    ]
    g0 = build_g0("multiview", input_ok=bool(views_dir), checks=checks, assumed=assumed,
                  missing=missing, confidence=confidence,
                  notes=["多视图仅输出 views.json 契约（interface_only）；不做视觉外壳雕刻（PC-23）"])
    concept = {
        "status": "pending_multi_view_impl",
        "L1_whole": {"form": "由多视图视觉外壳重建（PC-23 实现）", "truth_level": "designed"},
        "L2_disciplines": [],
        "L3_layout": {},
    }
    geometry_strategy = {
        "kind": "visual_hull_multiview",
        "status": "interface_only",
        "views_json": "views.json",
        "next": "PC-23：主体锁定/角度标定 → 视觉外壳雕刻 → 工艺修复（壁厚/圆角/孔）→ 可制造几何",
    }
    brief = "\n".join([
        f"# 多视图输入简报 · {sku}", "",
        f"- 视图目录：`{views_dir}`（发现 {n} 张）",
        "- 产出：`views.json`（mf.views/1 契约，interface_only）",
        f"- G0 状态：**{g0['status']}**（置信度 {g0['confidence']}）",
        "- 当前不做：主体锁定 mask、角度反解、视觉外壳雕刻（PC-23 实现）", "",
    ])
    return {
        "mode": "multiview",
        "schema": "yuheng/intake.result@1",
        "sku": sku,
        "brief": brief,
        "concept": concept,
        "geometry_strategy": geometry_strategy,
        "assumed": assumed,
        "confidence": confidence,
        "g0": g0,
        "views": views_json,
        "warnings": ["多视图算法未实现（PC-23）：当前只落 views.json 契约与 G0 记录"],
    }


def run_video(*, video: str, sku: str | None = None, out_dir: str = "") -> dict[str, Any]:
    vp = Path(video) if video else Path("")
    exists = bool(video) and vp.is_file()
    sku = sku or "video"
    views_json = {
        "schema": "mf.views/1",
        "name": sku,
        "subject_type": "artifact",
        "coordinate_system": "Y-up, +Z toward viewer, orthographic; az=0/el=0 <=> front view",
        "height_units": 2.0,
        "scale_ref": {"view": None, "px_per_unit": None, "ref_height_px": None},
        "pose_source": "assumed_ring",
        "views": [],
        "diagnostics": {
            "pending": "video_frame_extract",
            "source_video": str(video),
            "video_exists": exists,
            "carving": "interface_only",
            "note": "视频先走抽帧→多视图（PC-23）；本接口位只声明 views.json 契约，不假装已建模",
        },
    }
    assumed = [
        {"field": "frames", "value": None, "why": "视频抽帧未执行（PC-23）：先抽帧选帧 → 复用多视图"},
        {"field": "azimuth_deg", "value": "assumed_ring", "why": "未做角度反解"},
        {"field": "scale_ref.px_per_unit", "value": None, "why": "未标定比例尺"},
    ]
    checks = [
        {"id": "INPUT_PRESENT", "pass": bool(video), "detail": str(video) if video else "缺少视频路径"},
        {"id": "VIDEO_FILE_EXISTS", "pass": exists,
         "detail": "视频文件存在" if exists else "视频文件不存在"},
        {"id": "FRAMES_EXTRACTED", "pass": False, "detail": "抽帧未执行（PC-23）"},
    ]
    g0 = build_g0("video", input_ok=bool(video), checks=checks, assumed=assumed,
                  missing=["frames"], confidence=0.2,
                  notes=["视频输入 = 抽帧→多视图的前置；算法实现留 PC-23"])
    return {
        "mode": "video",
        "schema": "yuheng/intake.result@1",
        "sku": sku,
        "brief": f"# 视频输入简报 · {sku}\n\n- 视频：`{video}`（存在：{exists}）\n- 产出：`views.json` 接口骨架（pending=video_frame_extract）\n- G0 状态：**{g0['status']}**\n- 下一步：PC-23 抽帧→多视图\n",
        "concept": {"status": "pending_video_frames", "L1_whole": {}, "L2_disciplines": [], "L3_layout": {}},
        "geometry_strategy": {"kind": "video_to_multiview", "status": "interface_only",
                              "next": "PC-23：抽帧 → 选帧 → subject lock → 多视图视觉外壳"},
        "assumed": assumed,
        "confidence": 0.2,
        "g0": g0,
        "views": views_json,
        "warnings": ["视频只做接口位；未抽帧、未建模"],
    }
