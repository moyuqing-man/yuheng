# -*- coding: utf-8 -*-
"""多视图/视频 → 视觉外壳 → 可打印几何（PC-23，按 docs/多视图与视频建模实施.md 落地）。

步骤：
1. 主体锁定：按透明通道或四角背景色差去背景 → 前景 mask；
2. 角度：声明 poses 用声明值；否则按环拍等分假设（pose_source=assumed_ring，误差未反解）；
3. 视觉外壳：正交体素雕刻（N³ 体素，对每个视角投影采样 mask，全部前景才保留）；
4. 可制造化检查：单连通体、包围盒 ≤ 打印幅面、体素分辨率≥0.5 mm、比例尺来源必须显式；
5. 输出：models/visual_hull.stl（二进制 STL，真实可打开）、views.json、hull_report.json。

诚实边界：正交近似 + 等分角度假设 + 单一背景阈值；没有做角度反解/纹理/凹特征恢复；
需要 `height_mm`（已知高度/最大尺寸）才能把体素换算成毫米，否则只给归一化结果并判 degraded。
"""
from __future__ import annotations

import json
import math
import struct
from datetime import datetime
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

from .quality import build_g0

IMG_EXT = {".png", ".jpg", ".jpeg", ".webp", ".bmp"}


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def load_mask(path: Path, threshold: int = 18) -> np.ndarray | None:
    try:
        im = Image.open(path).convert("RGBA")
        arr = np.asarray(im)
    except Exception:
        return None
    alpha = arr[..., 3]
    if (alpha < 250).any():
        mask = alpha > 32
    else:
        rgb = arr[..., :3].astype(np.int16)
        border = np.concatenate([rgb[0, :, :], rgb[-1, :, :], rgb[:, 0, :], rgb[:, -1, :]], axis=0)
        bg = np.median(border, axis=0)
        diff = np.abs(rgb - bg).sum(axis=2)
        mask = diff > threshold * 3
    if not mask.any():
        return None
    return mask


def _bbox(mask: np.ndarray) -> tuple[int, int, int, int] | None:
    rows = np.any(mask, axis=1)
    cols = np.any(mask, axis=0)
    if not rows.any() or not cols.any():
        return None
    rmin = int(np.argmax(rows))
    rmax = int(len(rows) - 1 - np.argmax(rows[::-1]))
    cmin = int(np.argmax(cols))
    cmax = int(len(cols) - 1 - np.argmax(cols[::-1]))
    return rmin, rmax, cmin, cmax


def _largest_component_frac(occ: np.ndarray) -> float:
    total = int(occ.sum())
    if total == 0:
        return 0.0
    nx, ny, nz = occ.shape
    visited = np.zeros_like(occ, dtype=bool)
    best = 0
    idxs = np.argwhere(occ)
    for start in idxs:
        sx, sy, sz = (int(start[0]), int(start[1]), int(start[2]))
        if visited[sx, sy, sz]:
            continue
        stack = [(sx, sy, sz)]
        visited[sx, sy, sz] = True
        count = 0
        while stack:
            x, y, z = stack.pop()
            count += 1
            for dx, dy, dz in ((1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)):
                a, b, c = x + dx, y + dy, z + dz
                if 0 <= a < nx and 0 <= b < ny and 0 <= c < nz and occ[a, b, c] and not visited[a, b, c]:
                    visited[a, b, c] = True
                    stack.append((a, b, c))
        if count > best:
            best = count
    return best / total


def _write_binary_stl(path: Path, triangles: list[tuple[tuple[float, float, float], ...]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("wb") as fh:
        fh.write(b"yuheng visual hull (PC-23)".ljust(80, b" "))
        fh.write(struct.pack("<I", len(triangles)))
        for tri in triangles:
            p0, p1, p2 = tri
            ux, uy, uz = p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]
            vx, vy, vz = p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]
            nx, ny, nz = uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx
            ln = math.sqrt(nx * nx + ny * ny + nz * nz) or 1.0
            fh.write(struct.pack("<12fH", nx / ln, ny / ln, nz / ln,
                                 p0[0], p0[1], p0[2], p1[0], p1[1], p1[2],
                                 p2[0], p2[1], p2[2], 0))


def carve_hull(image_paths: list[Path], azimuths: list[float], *, height_mm: float | None,
               voxel_res: int = 40, max_build_mm: float = 300.0,
               stl_rel: str = "models/visual_hull.stl") -> dict[str, Any]:
    masks: list[np.ndarray] = []
    used_paths: list[Path] = []
    used_az: list[float] = []
    for p, az in zip(image_paths, azimuths):
        m = load_mask(p)
        if m is None:
            continue
        masks.append(m)
        used_paths.append(p)
        used_az.append(float(az))
    n = len(masks)
    if n < 2:
        return {"schema": "yuheng/visual_hull@1", "pass": False, "views_valid": n,
                "violations": [{"code": "VIEWS_INSUFFICIENT", "node_id": "views",
                                "detail": f"有效前景 mask 只有 {n} 张（需 ≥2，建议 6–12 张环拍）"}]}
    boxes = [_bbox(m) for m in masks]
    side = max(max(b[1] - b[0] + 1, b[3] - b[2] + 1) for b in boxes if b)
    centers = [((b[0] + b[1]) / 2.0, (b[2] + b[3]) / 2.0) for b in boxes]

    N = int(max(16, min(72, voxel_res)))
    step = 2.0 / N
    xs = -1.0 + (np.arange(N) + 0.5) * step
    X, Y, Z = np.meshgrid(xs, xs, xs, indexing="ij")
    occ = np.ones((N, N, N), dtype=bool)
    for m, (cy, cx), az in zip(masks, centers, used_az):
        th = math.radians(az)
        u = X * math.cos(th) + Z * math.sin(th)
        v = Y
        cols = np.clip(np.rint(cx + u * side / 2.0).astype(int), 0, m.shape[1] - 1)
        rows = np.clip(np.rint(cy - v * side / 2.0).astype(int), 0, m.shape[0] - 1)
        occ &= m[rows, cols]

    voxels = int(occ.sum())
    if voxels == 0:
        return {"schema": "yuheng/visual_hull@1", "pass": False, "views_valid": n,
                "violations": [{"code": "HULL_EMPTY", "node_id": "views",
                                "detail": "所有视角交集为空：角度假设或主体居中假设不成立"}]}
    idx = np.argwhere(occ)
    mn, mx = idx.min(axis=0), idx.max(axis=0)
    ext_u = [(int(mx[i]) - int(mn[i]) + 1) * step for i in range(3)]
    scale_source = "height_mm（假定为 y 向高度/最大尺寸，待实测标定）"
    if height_mm and height_mm > 0:
        scale_mm_per_u = float(height_mm) / ext_u[1]
    else:
        scale_mm_per_u = 100.0 / max(ext_u)
        scale_source = "未给 height_mm：按最大尺寸 100 mm 假设（degraded）"
    voxel_mm = step * scale_mm_per_u
    bbox_mm = [round(e * scale_mm_per_u, 2) for e in ext_u]
    volume_mm3 = round(voxels * (voxel_mm ** 3), 1)
    frac = _largest_component_frac(occ)

    # 表面提取（每体素 6 面；邻接为空才出面）→ 二进制 STL（单位 mm，以 occupied 最小角对齐原点）
    def P(i: int, j: int, k: int) -> tuple[float, float, float]:
        return (
            round((i * step) * scale_mm_per_u, 3),
            round((j * step) * scale_mm_per_u, 3),
            round((k * step) * scale_mm_per_u, 3),
        )

    occ_pad = np.pad(occ, 1, mode="constant", constant_values=False)
    tris: list[tuple[tuple[float, float, float], ...]] = []
    ii, jj, kk = np.nonzero(occ)
    for i, j, k in zip(ii.tolist(), jj.tolist(), kk.tolist()):
        a, b, c = i + 1, j + 1, k + 1
        if not occ_pad[a - 1, b, c]:
            tris.append((P(i, j, k), P(i, j, k + 1), P(i, j + 1, k)))
            tris.append((P(i, j, k), P(i, j + 1, k), P(i, j + 1, k + 1)))
        if not occ_pad[a + 1, b, c]:
            tris.append((P(i + 1, j, k), P(i + 1, j + 1, k), P(i + 1, j, k + 1)))
            tris.append((P(i + 1, j, k), P(i + 1, j + 1, k), P(i + 1, j + 1, k + 1)))
        if not occ_pad[a, b - 1, c]:
            tris.append((P(i, j, k), P(i + 1, j, k), P(i, j, k + 1)))
            tris.append((P(i, j, k), P(i, j, k + 1), P(i + 1, j, k + 1)))
        if not occ_pad[a, b + 1, c]:
            tris.append((P(i, j + 1, k), P(i, j + 1, k + 1), P(i + 1, j + 1, k)))
            tris.append((P(i, j + 1, k + 1), P(i + 1, j + 1, k + 1), P(i + 1, j + 1, k)))
        if not occ_pad[a, b, c - 1]:
            tris.append((P(i, j, k), P(i, j + 1, k), P(i + 1, j, k)))
            tris.append((P(i, j + 1, k), P(i + 1, j + 1, k), P(i + 1, j, k)))
        if not occ_pad[a, b, c + 1]:
            tris.append((P(i, j, k + 1), P(i + 1, j, k + 1), P(i, j + 1, k + 1)))
            tris.append((P(i, j + 1, k + 1), P(i + 1, j, k + 1), P(i + 1, j + 1, k + 1)))

    checks = [
        {"id": "SUBJECT_LOCK", "pass": True,
         "detail": f"{n} 张视图均提取到前景 mask（背景色差/透明通道，阈值 54）"},
        {"id": "VISUAL_HULL_NONEMPTY", "pass": voxels > 0,
         "detail": f"体素 {N}³，占用 {voxels} 个（{volume_mm3} mm³）"},
        {"id": "SINGLE_BODY", "pass": frac >= 0.9,
         "detail": f"最大连通体占比 {frac:.2%}（阈值 ≥90%）"},
        {"id": "BUILD_VOLUME", "pass": max(bbox_mm) <= max_build_mm,
         "detail": f"包围盒 {bbox_mm[0]}×{bbox_mm[1]}×{bbox_mm[2]} mm，可打印幅面 ≤{max_build_mm:.0f} mm"},
        {"id": "VOXEL_RESOLUTION", "pass": voxel_mm >= 0.5,
         "detail": f"体素边长 {voxel_mm:.2f} mm（≥0.5 mm 才不丢细节）"},
        {"id": "SCALE_CALIBRATED", "pass": bool(height_mm and height_mm > 0),
         "detail": scale_source},
    ]
    passed = all(c["pass"] for c in checks)
    return {
        "schema": "yuheng/visual_hull@1",
        "pass": passed,
        "generated_at": now_iso(),
        "views_valid": n,
        "voxel_res": N,
        "occupied_voxels": voxels,
        "bbox_mm": {"x": bbox_mm[0], "y": bbox_mm[1], "z": bbox_mm[2]},
        "volume_mm3": volume_mm3,
        "triangles": len(tris),
        "voxel_mm": round(voxel_mm, 3),
        "single_body": frac >= 0.9,
        "largest_component_frac": round(frac, 4),
        "scale_mm_per_unit": round(scale_mm_per_u, 4),
        "scale_source": scale_source,
        "stl": stl_rel,
        "_triangles": tris,  # 供调用方写文件，输出 JSON 前移除
        "checks": checks,
        "assumptions": [
            "正交投影近似（无透视校正）",
            "各视图主体已居中、同一比例尺；未做镜头畸变校正",
            "角度为声明值或环拍等分假设（未做轮廓 IoU 反解，角度误差按 ±6° 估）",
            scale_source,
        ],
        "limitations": [
            "视觉外壳只能恢复凸包轮廓，凹腔/孔洞/背面细节会丢失",
            "无纹理/颜色；薄壁与配合面需按制造工艺再修（壁厚/圆角/孔）",
        ],
    }


def run_multiview_carve(*, views_dir: str, out_dir: str, sku: str | None = None,
                        height_mm: float | None = None, voxel: int = 40,
                        poses: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    from . import views_adapter

    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    vd = Path(views_dir)
    images = sorted(p for p in vd.iterdir() if p.is_file() and p.suffix.lower() in IMG_EXT) if vd.is_dir() else []
    sku = sku or "multiview"
    n = len(images)
    if poses and len(poses) >= n:
        azimuths = [float(p.get("azimuth_deg", 360.0 * i / max(n, 1))) for i, p in enumerate(poses)]
        pose_source = "declared"
    else:
        azimuths = [round(360.0 * i / max(n, 1), 2) for i in range(n)]
        pose_source = "assumed_ring"
    hull = carve_hull(images, azimuths, height_mm=height_mm, voxel_res=voxel)
    tris = hull.pop("_triangles", [])
    hull["pose_source"] = pose_source
    hull["views"] = n
    if tris:
        _write_binary_stl(out / "models" / "visual_hull.stl", tris)
    elif hull.get("pass") is False:
        pass
    if hull.get("violations") is None:
        hull["violations"] = []
    (out / "hull_report.json").write_text(json.dumps(hull, ensure_ascii=False, indent=2) + "\n",
                                          encoding="utf-8")

    assumed: list[dict[str, Any]] = []
    if pose_source == "assumed_ring":
        assumed.append({"field": "azimuth_deg", "value": "even_ring",
                        "why": "未声明视角角度：按 360° 等分环拍假设（±6° 误差未反解）"})
    if not height_mm:
        assumed.append({"field": "scale_mm_per_unit", "value": 100.0,
                        "why": "未给 height_mm：按最大尺寸 100 mm 假设，尺寸不可用于生产"})
    assumed.append({"field": "orthographic", "value": True,
                    "why": "按正交投影近似，未做透视/畸变校正"})
    confidence = 0.55 if height_mm else 0.3
    checks = list(hull.get("checks") or [])
    assumed_ok = all(isinstance(a, dict) and a.get("field") and a.get("why") for a in assumed)
    g0 = build_g0("multiview", input_ok=True, checks=checks + [
        {"id": "ASSUMED_RECORDED", "pass": assumed_ok, "detail": f"assumed[{len(assumed)}] 每条含 field + why"}
    ], assumed=assumed, missing=[] if height_mm else ["height_mm"], confidence=confidence,
        notes=["视觉外壳：主体锁定→环拍假设→体素雕刻→STL；只恢复凸轮廓，非测量级"])
    views_json = views_adapter._views_watermark(sku, images, poses if pose_source == "declared" else None)
    views_json["diagnostics"].update({
        "masks_ready": True,
        "scale_calibrated": bool(height_mm and height_mm > 0),
        "carving": "visual_hull_voxel",
        "hull": {
            "pass": hull.get("pass"), "views_valid": hull.get("views_valid"),
            "voxel_res": hull.get("voxel_res"), "bbox_mm": hull.get("bbox_mm"),
            "volume_mm3": hull.get("volume_mm3"), "triangles": hull.get("triangles"),
            "stl": hull.get("stl"),
        },
        "note": "PC-23：mask/体素雕刻/STL 已落地；角度反解与薄壁修复见 limitations",
    })
    (out / "views.json").write_text(json.dumps(views_json, ensure_ascii=False, indent=2) + "\n",
                                    encoding="utf-8")
    (out / "input_quality.json").write_text(json.dumps(g0, ensure_ascii=False, indent=2) + "\n",
                                           encoding="utf-8")
    brief = "\n".join([
        f"# 多视图视觉外壳结果 · {sku}", "",
        f"- 输入视图：`{views_dir}`（有效 {hull.get('views_valid')} 张）",
        f"- 体素：{hull.get('voxel_res')}³；占用 {hull.get('occupied_voxels')} 个体素；三角面 {hull.get('triangles')}",
        f"- 包围盒：{hull.get('bbox_mm')} mm；体积：{hull.get('volume_mm3')} mm³",
        f"- STL：`{hull.get('stl')}`（二进制，可由切片器打开）",
        f"- 结论：**{'pass' if hull.get('pass') else 'fail'}**；G0：{g0.get('status')}（置信度 {confidence}）",
        "- 边界：视觉外壳只恢复凸轮廓；凹腔/孔洞/薄壁需工艺修复；未给 height_mm 时尺寸不可用于生产。", "",
    ])
    (out / "brief.md").write_text(brief, encoding="utf-8")
    result = {
        "mode": "multiview",
        "schema": "yuheng/intake.result@1",
        "sku": sku,
        "brief": brief,
        "concept": {"status": "visual_hull_done",
                    "L1_whole": {"form": "多视图视觉外壳（体素雕刻）",
                                 "envelope_mm": [hull.get("bbox_mm", {}).get(k) for k in ("x", "y", "z")],
                                 "truth_level": "numerical"},
                    "L2_disciplines": [], "L3_layout": {}},
        "geometry_strategy": {"kind": "visual_hull_multiview", "status": "implemented",
                              "stl": hull.get("stl"), "voxel_res": hull.get("voxel_res"),
                              "next": "工艺修复（壁厚/圆角/孔）与结构/热校核（可由 intake 外壳模板继续）"},
        "assumed": assumed,
        "confidence": confidence,
        "g0": g0,
        "views": views_json,
        "hull": hull,
        "warnings": ["视觉外壳非测量级：尺寸依赖 height_mm 与居中/等分角度假设"],
        "written": ["brief.md", "views.json", "hull_report.json", "models/visual_hull.stl",
                    "input_quality.json"],
    }
    (out / "intake.json").write_text(json.dumps(
        {k: v for k, v in result.items() if k not in ("views", "hull")},
        ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return result


def run_video_carve(*, video: str, out_dir: str, sku: str | None = None,
                    height_mm: float | None = None, max_frames: int = 8,
                    voxel: int = 40) -> dict[str, Any]:
    from . import views_adapter

    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    vp = Path(video) if video else Path("")
    sku = sku or "video"
    if not vp.is_file():
        res = views_adapter.run_video(video=video, sku=sku, out_dir=str(out))
        res["warnings"] = res.get("warnings", []) + ["视频文件不存在：视频抽帧未执行"]
        return res
    frames_dir = out / "frames"
    frames_dir.mkdir(parents=True, exist_ok=True)
    frames: list[Path] = []
    err = ""
    try:
        import imageio.v2 as imageio  # type: ignore
        reader = imageio.get_reader(str(vp))
        all_frames: list[Any] = []
        for idx, frame in enumerate(reader):
            all_frames.append(np.asarray(frame))
            if len(all_frames) >= 480:
                break
        try:
            reader.close()
        except Exception:
            pass
        n_frames = len(all_frames)
        if n_frames >= 2:
            picks = sorted(set(int(round(k * (n_frames - 1) / max(1, max_frames - 1)))
                               for k in range(max_frames)))
            for j, idx in enumerate(picks):
                fp = frames_dir / f"v{j:02d}.png"
                Image.fromarray(all_frames[idx]).save(fp)
                frames.append(fp)
        else:
            err = f"视频抽帧不足：仅 {n_frames} 帧"
    except Exception as exc:  # 抽帧失败：退回接口位，明确说明
        err = f"视频抽帧失败：{exc}"
    if len(frames) < 2:
        res = views_adapter.run_video(video=video, sku=sku, out_dir=str(out))
        res["warnings"] = res.get("warnings", []) + [err or "视频有效帧不足 2 张"]
        res["g0"] = {**(res.get("g0") or {}), "status": "degraded",
                     "notes": (res.get("g0") or {}).get("notes", []) + [err or "抽帧不足"]}
        return res
    res = run_multiview_carve(views_dir=str(frames_dir), out_dir=str(out), sku=sku,
                              height_mm=height_mm, voxel=voxel)
    res["mode"] = "video"
    res["frames_extracted"] = len(frames)
    res["video"] = str(video)
    res["views"]["diagnostics"]["pending"] = None
    res["views"]["diagnostics"]["video_frames_extracted"] = len(frames)
    res["views"]["diagnostics"]["note"] = "PC-23：视频抽帧 → 多视图视觉外壳已落地；角度/比例尺仍为假设"
    # 补写 views.json / intake.json / brief
    (out / "views.json").write_text(json.dumps(res["views"], ensure_ascii=False, indent=2) + "\n",
                                    encoding="utf-8")
    res["brief"] = f"# 视频视觉外壳结果 · {sku}\n\n- 视频：`{video}`，抽取 {len(frames)} 帧 → 多视图\n" + res["brief"].split("\n", 2)[-1]
    (out / "brief.md").write_text(res["brief"], encoding="utf-8")
    (out / "intake.json").write_text(json.dumps(
        {k: v for k, v in res.items() if k not in ("views", "hull")},
        ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return res
