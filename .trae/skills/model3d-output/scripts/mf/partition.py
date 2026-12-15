"""从原稿一键粗分辨模块 / 部位 / 色彩（无标注冷启动）。

做法：Lab 空间 k-means 量化 → 连通域 → 区域层级 → 图元建议 + 色卡。
结果是"粗分辨假设"，必须由多模态复核后再写进 annotations。
"""

from __future__ import annotations

import json
import math
import os

import numpy as np
from PIL import Image, ImageDraw

from . import mathutil as mu
from .fonts import get_font


def _kmeans_lab(px: np.ndarray, k: int = 6, iters: int = 14, seed: int = 11):
    rng = np.random.default_rng(seed)
    if len(px) <= k:
        return np.arange(len(px)) % max(1, k), px.copy()
    idx = rng.choice(len(px), size=k, replace=False)
    centers = px[idx].copy()
    labels = np.zeros(len(px), dtype=np.int64)
    for _ in range(iters):
        d = ((px[:, None, :] - centers[None, :, :]) ** 2).sum(axis=2)
        labels = np.argmin(d, axis=1)
        for c in range(k):
            sel = labels == c
            if sel.any():
                centers[c] = px[sel].mean(axis=0)
    return labels, centers


def _family_of(rgb: np.ndarray) -> str:
    r, g, b = rgb / 255.0
    mx, mn = max(r, g, b), min(r, g, b)
    if mx - mn < 0.08:
        return "neutral"
    if mx == r:
        h = 60 * ((g - b) / (mx - mn)) % 360
    elif mx == g:
        h = 60 * ((b - r) / (mx - mn) + 2)
    else:
        h = 60 * ((r - g) / (mx - mn) + 4)
    if h < 8 or h >= 340:
        return "red"
    if h < 14:
        return "vermilion"
    if h < 32:
        return "orange"
    if h < 50:
        return "amber"
    if h < 68:
        return "yellow"
    if h < 100:
        return "lime"
    if h < 145:
        return "green"
    if h < 175:
        return "teal"
    if h < 198:
        return "cyan"
    if h < 232:
        return "blue"
    if h < 258:
        return "indigo"
    if h < 288:
        return "violet"
    return "magenta"


def partition(
    image_path: str,
    out_dir: str,
    k: int = 6,
    min_area_ratio: float = 0.004,
    max_dim: int = 640,
    subject_type: str = "artifact",
) -> dict:
    img = Image.open(image_path).convert("RGB")
    W, H = img.size
    sc = min(1.0, max_dim / max(W, H))
    small = img.resize((max(16, int(W * sc)), max(16, int(H * sc))), Image.LANCZOS)
    arr = np.asarray(small).astype(np.float64) / 255.0
    h, w = arr.shape[:2]
    flat = arr.reshape(-1, 3)
    lab = mu.rgb_to_lab(flat)
    labels, centers = _kmeans_lab(lab, k=k)
    labels = labels.reshape(h, w)

    from scipy import ndimage

    total = h * w
    regions = []
    for c in range(k):
        mask = labels == c
        if mask.sum() < total * min_area_ratio * 0.5:
            continue
        lab_mask, n = ndimage.label(mask)
        for rid in range(1, n + 1):
            m = lab_mask == rid
            area = int(m.sum())
            if area < total * min_area_ratio:
                continue
            ys, xs = np.nonzero(m)
            x0, x1 = int(xs.min()), int(xs.max())
            y0, y1 = int(ys.min()), int(ys.max())
            color = (arr[m].mean(axis=0) * 255).round().astype(int)
            regions.append({
                "cluster": int(c),
                "mask": m,
                "area": area,
                "area_share": round(float(area / total), 4),
                "bbox_px": [x0, y0, x1 - x0 + 1, y1 - y0 + 1],
                "bbox_norm": [round(x0 / w, 4), round(y0 / h, 4), round((x1 - x0 + 1) / w, 4), round((y1 - y0 + 1) / h, 4)],
                "centroid_norm": [round(float(xs.mean() / w), 4), round(float(ys.mean() / h), 4)],
                "color_hex": "#%02X%02X%02X" % tuple(int(v) for v in color),
                "family": _family_of(color.astype(float)),
            })

    regions.sort(key=lambda r: -r["area"])
    # 层级：最大区域为 L1；完全包含在 L1 框内的中等区域为 L2；最小区域为 L3 候选
    l1 = [r for r in regions if r["area_share"] >= 0.10][:4] or regions[:1]
    for r in regions:
        r["level"] = 1 if any(r is x for x in l1) else 0
    for r in regions:
        if r["level"] == 1:
            continue
        owner = None
        for p in l1:
            px, py, pw, ph = p["bbox_norm"]
            cx, cy = r["centroid_norm"]
            if px <= cx <= px + pw and py <= cy <= py + ph:
                if owner is None or p["area"] > owner["area"]:
                    owner = p
        r["parent_area"] = owner["area"] if owner is not None else None
        r["level"] = 2 if owner is not None else 1

    medium = sorted([r for r in regions if r["level"] == 2], key=lambda r: -r["area"])
    for i, r in enumerate(medium):
        r["level"] = 2 if i < max(3, len(medium) // 2) else 3

    # 图元建议
    for r in regions:
        bw, bh = r["bbox_norm"][2] * w, r["bbox_norm"][3] * h
        area = r["area"]
        rect = max(bw * bh, 1e-9)
        circularity = area / (math.pi * (min(bw, bh) / 2) ** 2 + 1e-9)
        fill = area / rect
        if r["level"] == 3 or (bh <= 6 or bw <= 6):
            prim = "thin_plate"
        elif circularity > 0.82:
            prim = "circle"
        elif fill > 0.86 and abs(bw / max(bh, 1e-9) - 1) < 0.35:
            prim = "box"
        elif fill > 0.7:
            prim = "box"
        else:
            prim = "polygon"
        r["suggested_primitive"] = prim
        r["suggested_size_norm"] = [round(bw / w, 4), round(bh / h, 4)]

    # 输出
    os.makedirs(out_dir, exist_ok=True)
    parts = []
    for i, r in enumerate(regions, start=1):
        pid = f"R{i}"
        parts.append({
            "id": pid,
            "label": f"区域{i}",
            "level": int(r["level"]),
            "parent": None,
            "bbox": r["bbox_norm"],
            "centroid": r["centroid_norm"],
            "color_hex": r["color_hex"],
            "color_family": r["family"],
            "area_share": r["area_share"],
            "suggested_primitive": r["suggested_primitive"],
            "suggested_size_norm": r["suggested_size_norm"],
            "visibility": "visible",
            "hypothesis": True,
            "confidence": round(float(min(0.9, 0.35 + r["area_share"] * 1.4)), 2),
        })
    # 简化父子关系（按包含 + 面积）
    for p in parts:
        px, py, pw, ph = p["bbox"]
        best = None
        for q in parts:
            if q is p or q["level"] >= p["level"]:
                continue
            qx, qy, qw, qh = q["bbox"]
            if qx - 0.02 <= px and px + pw <= qx + qw + 0.02 and qy - 0.02 <= py and py + ph <= qy + qh + 0.02:
                if best is None or q["area_share"] > best["area_share"]:
                    best = q
        p["parent"] = best["id"] if best else None

    overlay = img.resize((w, h), Image.LANCZOS).convert("RGB")
    ov = np.asarray(overlay).copy()
    colors = [mu.hex_to_rgb(p["color_hex"]) for p in parts]
    tint = ov.astype(np.float64)
    for i, r in enumerate(regions):
        m = r["mask"]
        c = np.array(colors[i], dtype=np.float64)
        tint[m] = tint[m] * 0.35 + c * 0.65
    overlay = Image.fromarray(np.clip(tint, 0, 255).astype(np.uint8), "RGB")
    d = ImageDraw.Draw(overlay)
    font = get_font(max(12, int(min(w, h) * 0.022)))
    for i, r in enumerate(regions, start=1):
        x, y, bw, bh = [v * (w if k in (0, 2) else h) for k, v in enumerate(r["bbox_norm"])]
        d.rectangle([x, y, x + bw, y + bh], outline=(255, 255, 255), width=2)
        d.text((x + 3, max(0, y - 14)), f"R{i} L{r['level']}", fill=(255, 240, 120), font=font)
    overlay.save(os.path.join(out_dir, "coarse_partition_overlay.png"))

    report = {
        "image": os.path.abspath(image_path),
        "image_size": [W, H],
        "k": k,
        "subject_type": subject_type,
        "mode": "coarse_hypothesis",
        "note": "粗分辨结果由颜色聚类+连通域得到，只作初稿；必须由多模态核对语义后再写入 annotations",
        "regions": parts,
        "palette": [
            {"color_hex": p["color_hex"], "family": p["color_family"], "share": p["area_share"]} for p in parts
        ],
    }
    with open(os.path.join(out_dir, "coarse_partition.json"), "w", encoding="utf-8") as f:
        json.dump(report, f, ensure_ascii=False, indent=2)
    return report


def to_annotations(report: dict) -> dict:
    """把粗分辨结果转成 annotations 草案（供 build_from_lineart 直接使用）。"""
    return {
        "subject": {"type": report.get("subject_type", "artifact"), "name": "coarse"},
        "taxonomy": {"L1": "模块", "L2": "子模块", "L3": "零件"},
        "draft": True,
        "parts": [
            {
                "id": r["id"],
                "level": r["level"],
                "parent": r["parent"],
                "label": r["label"],
                "function": "粗分辨区域",
                "bbox": r["bbox"],
                "centroid": r["centroid"],
                "color_hex": r["color_hex"],
                "color_family": r["color_family"],
                "visibility": r.get("visibility", "visible"),
                "hypothesis": True,
                "confidence": r.get("confidence", 0.5),
            }
            for r in report.get("regions", [])
        ],
    }