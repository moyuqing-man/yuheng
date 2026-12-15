"""主体掩码与轮廓：从 lineart-output 产物中取得"原稿主体区域"，用于 3D 拟合与自检。

掩码来源分级（前者优先，后者兜底）：
1. `02_mask.png`（有效时最权威，人工/自动分割结果）；
2. `01_original_subject.png` 的 alpha 通道；
3. 线稿墨线 → 膨胀 → 填洞（`lineart_fill`，只对闭合线稿可靠）；
4. 原图背景差分显著性（`saliency`，对照片可靠），与 3 取并集。

同时提供：凸包轮廓提取（用于"按原稿轮廓挤出"的粗模）、容差 IoU / 召回 / 精度。
"""

from __future__ import annotations

import os

import numpy as np
from PIL import Image

from . import mathutil as mu


def _valid(m: np.ndarray) -> bool:
    return bool(m.any()) and float(m.mean()) < 0.98


def _lineart_fill(run_dir: str):
    for name in ("02_lineart.png", os.path.join("lineart", "02_lineart.png")):
        p = os.path.join(run_dir, name)
        if not os.path.exists(p):
            continue
        ink = np.array(Image.open(p).convert("L")) < 200
        if not ink.any():
            return None
        from scipy import ndimage

        it = max(4, int(0.017 * max(ink.shape)))
        m = ndimage.binary_dilation(ink, iterations=it)
        m = ndimage.binary_closing(m, iterations=it)
        m = ndimage.binary_fill_holes(m)
        lab, n = ndimage.label(m)
        if n > 1:
            sizes = ndimage.sum(m, lab, range(1, n + 1))
            keep = int(np.argmax(sizes)) + 1
            m = lab == keep
        m = ndimage.binary_erosion(m, iterations=max(1, it // 2))
        return m if m.any() else None
    return None


def _photo(run_dir: str):
    for name in ("01_original_subject.png", os.path.join("lineart", "01_original_subject.png")):
        p = os.path.join(run_dir, name)
        if os.path.exists(p):
            return Image.open(p).convert("RGB")
    return None


def saliency_mask(img: Image.Image) -> np.ndarray | None:
    """背景差分显著性：以四边中位色为背景，Lab 距离超阈值者为前景。

    对"浅色背景 + 白主体 + 阴影"的产品照有效；结果再做闭运算、填洞、去小块。
    """
    if img is None:
        return None
    from scipy import ndimage

    rgb = np.asarray(img, dtype=np.float64) / 255.0
    h, w = rgb.shape[:2]
    bw = max(2, int(0.02 * min(h, w)))
    border = np.concatenate(
        [
            rgb[:bw].reshape(-1, 3),
            rgb[-bw:].reshape(-1, 3),
            rgb[:, :bw].reshape(-1, 3),
            rgb[:, -bw:].reshape(-1, 3),
        ]
    )
    bg = np.median(border, axis=0)
    lab = mu.rgb_to_lab(rgb.reshape(-1, 3))
    blab = mu.rgb_to_lab(bg[None, :])
    dist = np.linalg.norm(lab - blab, axis=1).reshape(h, w)
    far = np.linalg.norm(mu.rgb_to_lab(border) - blab, axis=1)
    thr = float(max(6.0, 3.0 * np.percentile(far, 95)))
    m = dist > thr
    it = max(2, int(0.006 * max(h, w)))
    m = ndimage.binary_closing(m, iterations=it)
    m = ndimage.binary_fill_holes(m)
    lab2, n = ndimage.label(m)
    if n == 0:
        return None
    sizes = ndimage.sum(m, lab2, range(1, n + 1))
    keep = np.zeros(m.shape, bool)
    for i, s in enumerate(sizes, start=1):
        if s >= 0.002 * h * w:
            keep |= lab2 == i
    return keep if keep.any() else None


def load_subject_mask(run_dir: str):
    """返回 (mask, source)。mask 为 bool(H,W)，无可用掩码时返回 (None, "none")。"""
    run_dir = os.path.abspath(run_dir)
    for name in ("02_mask.png", os.path.join("lineart", "02_mask.png")):
        p = os.path.join(run_dir, name)
        if os.path.exists(p):
            m = np.array(Image.open(p).convert("L")) > 127
            if _valid(m):
                return m, "02_mask"

    img = _photo(run_dir)
    for name in ("01_original_subject.png", os.path.join("lineart", "01_original_subject.png")):
        p = os.path.join(run_dir, name)
        if os.path.exists(p):
            im = Image.open(p)
            if im.mode in ("RGBA", "LA"):
                a = np.array(im.convert("RGBA"))[..., 3] > 10
                if _valid(a):
                    return a, "alpha"
            break

    fill = _lineart_fill(run_dir)
    sal = saliency_mask(img)
    if fill is not None and sal is not None:
        if fill.shape == sal.shape:
            merged = fill | sal
            from scipy import ndimage

            merged = ndimage.binary_closing(merged, iterations=max(2, int(0.004 * max(merged.shape))))
            merged = ndimage.binary_fill_holes(merged)
            return merged, "lineart+saliency"
    if fill is not None:
        return fill, "lineart_fill"
    if sal is not None:
        return sal, "saliency"
    return None, "none"


# ---------------------------------------------------------------- 轮廓


def _simplify_closed(pts: np.ndarray, tol: float) -> np.ndarray:
    """去掉近似共线的顶点（闭合多边形），tol 单位为像素。"""
    pts = np.asarray(pts, dtype=np.float64)
    changed = True
    guard = 0
    while changed and len(pts) > 4 and guard < 200:
        changed = False
        guard += 1
        keep = []
        n = len(pts)
        for i in range(n):
            a = pts[(i - 1) % n]
            b = pts[i]
            c = pts[(i + 1) % n]
            ab = c - a
            L = float(np.linalg.norm(ab))
            if L < 1e-9:
                changed = True
                continue
            d = abs(float(np.cross(ab, b - a))) / L
            if d < tol:
                changed = True
                continue
            keep.append(b)
        if len(keep) < 4:
            break
        pts = np.array(keep)
    return pts


def contour_polygon(
    mask: np.ndarray,
    bbox_norm,
    image_size,
    min_fill: float = 0.12,
    max_fill: float = 0.96,
    min_pts: int = 24,
    simplify_ratio: float = 0.02,
):
    """取 bbox 内掩码的凸包轮廓（像素坐标）。掩码支持不足时返回 None。

    凸包是有意的取舍：线稿粗模阶段只要"外形块面"，凸包能吃掉锯齿噪声，
    又不会像轴对齐矩形那样把斜置机臂糊成大方块。
    """
    if mask is None or not bbox_norm:
        return None
    H, W = mask.shape[:2]
    x0 = int(np.floor(bbox_norm[0] * W))
    y0 = int(np.floor(bbox_norm[1] * H))
    x1 = int(np.ceil((bbox_norm[0] + bbox_norm[2]) * W))
    y1 = int(np.ceil((bbox_norm[1] + bbox_norm[3]) * H))
    x0, y0 = max(0, x0), max(0, y0)
    x1, y1 = min(W, x1), min(H, y1)
    if x1 - x0 < 2 or y1 - y0 < 2:
        return None
    sub = mask[y0:y1, x0:x1]
    fill = float(sub.mean())
    if fill < min_fill or fill > max_fill:
        return None
    ys, xs = np.nonzero(sub)
    if len(xs) < min_pts:
        return None
    pts = np.stack([xs + x0, ys + y0], axis=1).astype(np.float64)
    try:
        from scipy.spatial import ConvexHull

        hull = ConvexHull(pts)
        poly = pts[hull.vertices]
    except Exception:
        lo, hi = pts.min(axis=0), pts.max(axis=0)
        poly = np.array(
            [[lo[0], lo[1]], [hi[0], lo[1]], [hi[0], hi[1]], [lo[0], hi[1]]], dtype=np.float64
        )
    poly = _simplify_closed(poly, tol=max(1.5, simplify_ratio * min(x1 - x0, y1 - y0)))
    return poly if len(poly) >= 3 else None


# ---------------------------------------------------------------- 指标


def oriented_extent(mask: np.ndarray, bbox_norm, image_size, min_fill: float = 0.3):
    """用 bbox 内掩码像素的主轴拟合"定向矩形"：返回 (angle_deg, cx, cy, w, h, fill)。

    斜置的机臂/起落架用轴对齐框会外溢到大片空白，用主轴旋转框贴合得多；
    同时保留掩码的整体长度（不像凸包那样在浅色主体上缩水）。
    """
    if mask is None or not bbox_norm:
        return None
    H, W = mask.shape[:2]
    x0 = max(0, int(np.floor(bbox_norm[0] * W)))
    y0 = max(0, int(np.floor(bbox_norm[1] * H)))
    x1 = min(W, int(np.ceil((bbox_norm[0] + bbox_norm[2]) * W)))
    y1 = min(H, int(np.ceil((bbox_norm[1] + bbox_norm[3]) * H)))
    if x1 - x0 < 3 or y1 - y0 < 3:
        return None
    sub = mask[y0:y1, x0:x1]
    fill = float(sub.mean())
    if fill < min_fill:
        return None
    ys, xs = np.nonzero(sub)
    if len(xs) < 12:
        return None
    pts = np.stack([xs + x0, ys + y0], axis=1).astype(np.float64)
    c = pts.mean(axis=0)
    d = pts - c
    cov = np.cov(d.T)
    if not np.all(np.isfinite(cov)):
        return None
    w_, v = np.linalg.eigh(cov)
    axis = v[:, int(np.argmax(w_))]
    ang = float(np.degrees(np.arctan2(axis[1], axis[0])))
    ca, sa = np.cos(np.radians(ang)), np.sin(np.radians(ang))
    r = np.stack([d[:, 0] * ca + d[:, 1] * sa, -d[:, 0] * sa + d[:, 1] * ca], axis=1)
    lo, hi = r.min(axis=0), r.max(axis=0)
    if (hi - lo).min() < 3:
        return None
    return ang, float(c[0]), float(c[1]), float(hi[0] - lo[0]), float(hi[1] - lo[1]), fill


def tolerant_iou(a: np.ndarray, b: np.ndarray, tol_px: float) -> float:
    """容差 IoU：双方各膨胀 tol 像素后再算交并比。

    粗模阶段轮廓与照片边缘存在像素级偏差（阴影、描边、抗锯齿），
    严格 IoU 会系统性低估；容差 IoU 是轮廓对比的常规做法。
    """
    from scipy import ndimage

    it = max(1, int(round(tol_px)))
    da = ndimage.binary_dilation(a, iterations=it)
    db = ndimage.binary_dilation(b, iterations=it)
    inter = np.logical_and(da, db).sum()
    union = np.logical_or(da, db).sum()
    return float(inter / union) if union else 0.0


def coverage_stats(render: np.ndarray, mask: np.ndarray) -> dict:
    r = render.astype(bool)
    m = mask.astype(bool)
    inter = float(np.logical_and(r, m).sum())
    union = float(np.logical_or(r, m).sum())
    return {
        "iou": round(inter / union, 4) if union else 0.0,
        "recall": round(inter / max(m.sum(), 1), 4),
        "precision": round(inter / max(r.sum(), 1), 4),
        "render_ratio": round(float(r.mean()), 4),
        "mask_ratio": round(float(m.mean()), 4),
    }


def ink_mask(run_dir: str):
    """原稿墨线（画出来的结构线）二值掩码。用于"模型是否覆盖全部画到的结构"检查。"""
    run_dir = os.path.abspath(run_dir)
    for name in ("02_lineart.png", os.path.join("lineart", "02_lineart.png")):
        p = os.path.join(run_dir, name)
        if os.path.exists(p):
            return np.array(Image.open(p).convert("L")) < 200
    return None


def covered_ratio(render: np.ndarray, target: np.ndarray, dilate: int = 2) -> float:
    """render 膨胀 dilate 像素后覆盖 target 的比例（结构线覆盖率）。"""
    from scipy import ndimage

    r = render.astype(bool)
    if dilate > 0:
        r = ndimage.binary_dilation(r, iterations=int(dilate))
    t = target.astype(bool)
    if not t.any():
        return 1.0
    return float(np.logical_and(r, t).sum() / t.sum())