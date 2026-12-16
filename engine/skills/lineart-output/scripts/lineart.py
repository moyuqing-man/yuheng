"""步骤 3：主体隔离 + 细节保真线稿（多尺度 XDoG + 自适应阈值细节层 + Canny 强轮廓）。

引擎要点（相对单次阈值/描边）：
  1. 双边滤波压噪，保留螺丝、接缝、睫毛这类高频细节；
  2. 两个尺度的 XDoG 取较强者，弱边缘不会因为单一 sigma 被抹掉；
  3. 自适应阈值补细节层，Canny 强轮廓压成纯黑，保证外轮廓不丢；
  4. GrabCut 隔离主体后，把贴近主体、有真实边缘的细长末端（桨叶、天线、发丝）补回掩码；
  5. 按墨线二次紧裁，去掉 GrabCut 误收进来的阴影与背景残边。

输出（与后续步骤的命名约定一致）：
  01_original_subject.png   主体紧裁原图（标注坐标基准）
  02_lineart.png            白底黑线细节线稿
  02_mask.png               主体掩码
  02_lineart_overlay.png    原图淡底 + 红色线稿
  lineart_stats.json        裁剪偏移 / 墨线密度 / 边缘召回 / 掩码外残留

用法：
  python lineart.py --image runs/x/00_selected_frame.jpg --out runs/x/lineart \
      --subject bbox:0.18,0.12,0.64,0.76 --detail high
"""

from __future__ import annotations

import argparse
import os

import cv2
import numpy as np

from lib_common import ensure_dir, imread, imwrite, parse_subject, save_json

PRESETS = {
    "high": {
        "sigmas": (0.55, 1.25), "k": 1.7, "tau": 0.965, "eps": 0.010, "phi": 34.0,
        "adaptive_block": 31, "adaptive_c": 25.0, "min_area": 2,
        "bilateral": (5, 22, 22), "canny": (45, 130),
    },
    "medium": {
        "sigmas": (0.75, 1.7), "k": 1.75, "tau": 0.965, "eps": 0.016, "phi": 26.0,
        "adaptive_block": 35, "adaptive_c": 32.0, "min_area": 4,
        "bilateral": (7, 32, 32), "canny": (55, 150),
    },
    "low": {
        "sigmas": (1.0, 2.2), "k": 1.8, "tau": 0.97, "eps": 0.022, "phi": 20.0,
        "adaptive_block": 41, "adaptive_c": 40.0, "min_area": 6,
        "bilateral": (9, 45, 45), "canny": (65, 170),
    },
}


# --------------------------------------------------------------------------- 主体隔离


def _fill_holes(mask: np.ndarray) -> np.ndarray:
    contours, _ = cv2.findContours(mask, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
    out = np.zeros_like(mask)
    if contours:
        cv2.drawContours(out, contours, -1, 255, thickness=cv2.FILLED)
    return out


def _refine_mask(mask: np.ndarray, total: int):
    notes = []
    m = (mask > 127).astype(np.uint8) * 255
    m = cv2.morphologyEx(m, cv2.MORPH_CLOSE, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (5, 5)))
    m = cv2.morphologyEx(m, cv2.MORPH_OPEN, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (3, 3)))
    n, labels, stats, _ = cv2.connectedComponentsWithStats((m > 0).astype(np.uint8), 8)
    keep = np.zeros_like(m)
    min_comp = max(40, int(total * 0.0015))
    for i in range(1, n):
        if int(stats[i, cv2.CC_STAT_AREA]) >= min_comp:
            keep[labels == i] = 255
    if keep.sum() == 0:
        notes.append("掩码细化后为空，回退全图。")
        return None, notes
    keep = _fill_holes(keep)
    ratio = float((keep > 0).sum()) / max(1, total)
    if ratio < 0.01:
        notes.append(f"前景占比过小 ({ratio:.3f})，主体框/掩码可能不准。")
    if ratio > 0.985:
        notes.append(f"前景占比过大 ({ratio:.3f})，按全图处理。")
        return None, notes
    return keep, notes


def _grabcut_mask(img: np.ndarray, rect: tuple[int, int, int, int]):
    notes = []
    h, w = img.shape[:2]
    scale = min(1.0, 640.0 / max(h, w))
    small = cv2.resize(img, (int(w * scale), int(h * scale)), interpolation=cv2.INTER_AREA) if scale < 0.999 else img
    sh, sw = small.shape[:2]
    x, y, rw, rh = rect
    x = max(0, min(sw - 2, int(round(x * scale))))
    y = max(0, min(sh - 2, int(round(y * scale))))
    rw = max(3, min(sw - x, int(round(rw * scale))))
    rh = max(3, min(sh - y, int(round(rh * scale))))
    mask = np.zeros((sh, sw), np.uint8)
    bgd = np.zeros((1, 65), np.float64)
    fgd = np.zeros((1, 65), np.float64)
    try:
        cv2.grabCut(small, mask, (x, y, rw, rh), bgd, fgd, 4, cv2.GC_INIT_WITH_RECT)
        fg = np.where((mask == cv2.GC_FGD) | (mask == cv2.GC_PR_FGD), 255, 0).astype(np.uint8)
    except cv2.error as exc:
        notes.append(f"GrabCut 失败: {exc}")
        fg = np.zeros((sh, sw), np.uint8)
        fg[y:y + rh, x:x + rw] = 255
    if scale < 0.999:
        fg = cv2.resize(fg, (w, h), interpolation=cv2.INTER_NEAREST)
    return fg, notes


def _border_flood_mask(img: np.ndarray):
    """从可信背景角落泛洪，被轮廓围住的区域即主体。

    紧裁后的原图四边都可能压到主体（胸像的肩、机臂的末端），所以不能沿整圈边缘撒种子：
    先用四个角块估计背景色，只在"颜色像背景"的边缘位置起灌，避免从皮肤灌进主体。
    """
    h, w = img.shape[:2]
    gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
    edges = cv2.Canny(gray, 24, 70)
    barrier = cv2.dilate(edges, np.ones((5, 5), np.uint8), iterations=1)

    cw = max(6, int(0.04 * min(h, w)))
    patches = [img[:cw, :cw], img[:cw, -cw:], img[-cw:, :cw], img[-cw:, -cw:]]
    cols = [np.median(p.reshape(-1, 3), axis=0) for p in patches]
    # 取最一致的三个角作为背景色（主体压到某个角时，该角色差会明显偏大）
    best = None
    for i in range(4):
        for j in range(i + 1, 4):
            for k in range(j + 1, 4):
                trio = np.stack([cols[i], cols[j], cols[k]])
                spread = float(np.linalg.norm(trio - trio.mean(axis=0), axis=1).max())
                if best is None or spread < best[0]:
                    best = (spread, trio.mean(axis=0))
    bgc = best[1]

    step = max(6, int(min(h, w) * 0.01))
    seeds = []
    for x in range(0, w, step):
        for y in (0, 1, h - 2, h - 1):
            if float(np.linalg.norm(img[y, x].astype(np.float32) - bgc)) < 16:
                seeds.append((x, y))
    for y in range(0, h, step):
        for x in (0, 1, w - 2, w - 1):
            if float(np.linalg.norm(img[y, x].astype(np.float32) - bgc)) < 16:
                seeds.append((x, y))

    ff = img.copy()
    flood_mask = np.zeros((h + 2, w + 2), np.uint8)
    flood_mask[1:h + 1, 1:w + 1] = (barrier > 0).astype(np.uint8)
    sentinel = (255, 0, 255)
    sent = np.array(sentinel, np.uint8)
    for sx, sy in seeds:
        if barrier[sy, sx] or np.all(ff[sy, sx] == sent):
            continue
        cv2.floodFill(ff, flood_mask, (sx, sy), sentinel, (14, 14, 14), (14, 14, 14), 4)
    bg = np.all(ff == sent, axis=2).astype(np.uint8)
    fg = (1 - bg) * 255
    fg[barrier > 0] = 255
    k = max(3, int(0.008 * min(h, w)) | 1)
    fg = cv2.morphologyEx(fg, cv2.MORPH_CLOSE, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (k, k)))
    fg = _fill_holes(fg)
    n, labels, stats, _ = cv2.connectedComponentsWithStats((fg > 0).astype(np.uint8), 8)
    if n <= 1:
        return None, ["边缘泛洪为空"]
    areas = [(i, int(stats[i, cv2.CC_STAT_AREA])) for i in range(1, n)]
    biggest = max(a for _, a in areas)
    keep = np.zeros_like(fg)
    for i, a in areas:
        if a >= max(int(0.002 * h * w), int(0.06 * biggest)):
            keep[labels == i] = 255
    keep = _fill_holes(keep)
    return keep, [f"边缘泛洪主体掩码: 覆盖率={float((keep > 0).mean()):.3f}"]


def _mask_coverage_ok(mask: np.ndarray | None) -> bool:
    if mask is None:
        return False
    ratio = float((mask > 127).mean())
    return 0.02 <= ratio <= 0.95


def _boundary_ink_support(mask: np.ndarray, ink: np.ndarray, band_px: int = 9) -> float:
    """掩码边界贴着墨线的比例。

    真正的主体剪影边应该就是画出来的轮廓线；若边界大片悬在空白/背景里（GrabCut 吞了背景），
    这条比例会很低，用它可以把"一大坨"的假掩码筛掉。
    """
    m = (mask > 127).astype(np.uint8)
    er = cv2.erode(m, np.ones((3, 3), np.uint8))
    boundary = (m - er) > 0
    if not boundary.any():
        return 0.0
    band = cv2.dilate(ink.astype(np.uint8), np.ones((band_px, band_px), np.uint8)) > 0
    return float((boundary & band).sum() / boundary.sum())


def _ink_silhouette_mask(img: np.ndarray, ink: np.ndarray):
    """用画出来的墨线围合出主体剪影：闭合处理的墨线当屏障，从画外灌入，取补集。

    适合"浅色主体 + 浅色背景"这种色差法失效、GrabCut 会把背景一起吞掉的情况：
    剪影边界严格落在画出的轮廓上，不会凭空多出一大块背景。
    """
    h, w = ink.shape
    k = max(5, int(0.008 * min(h, w)) | 1)
    barrier = cv2.dilate(ink.astype(np.uint8), np.ones((k, k), np.uint8))
    free = (barrier == 0).astype(np.uint8)
    n, lab = cv2.connectedComponents(free, 4)
    if n <= 1:
        return None, ["墨线围合失败：没有可灌入的外部区域"]
    border = np.unique(np.concatenate([lab[0], lab[-1], lab[:, 0], lab[:, -1]]))
    outside = np.isin(lab, border[border > 0])
    m = np.where(outside, 0, 255).astype(np.uint8)
    m[barrier > 0] = 255
    m = cv2.morphologyEx(m, cv2.MORPH_CLOSE, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (9, 9)))
    m = _fill_holes(m)
    ratio = float((m > 0).mean())
    if not _mask_coverage_ok(m):
        return None, [f"墨线围合剪影覆盖率异常={ratio:.3f}"]
    return m, [f"墨线围合剪影: 核={k} 覆盖率={ratio:.3f}"]


def _background_diff_mask(img: np.ndarray, rect_px):
    """背景色差 + Otsu + 连通域净化：白底/浅底棚拍的主路径。

    整图 bbox（人物胸像、纯色背景产品）走不了 GrabCut 时，用四边中位色当背景，
    Lab 距离 + Otsu 分出前景，再闭运算、填洞、按面积去掉碎块。
    """
    h, w = img.shape[:2]
    lab = cv2.cvtColor(img, cv2.COLOR_BGR2LAB).astype(np.float32)
    bw = max(2, int(0.015 * min(h, w)))
    ring = np.concatenate([
        lab[:bw].reshape(-1, 3), lab[-bw:].reshape(-1, 3),
        lab[:, :bw].reshape(-1, 3), lab[:, -bw:].reshape(-1, 3),
    ])
    bg = np.median(ring, axis=0)
    dist = np.linalg.norm(lab - bg, axis=2)
    dmax = max(1e-6, float(dist.max()))
    d8 = np.clip(dist / dmax * 255.0, 0, 255).astype(np.uint8)
    thr, _ = cv2.threshold(d8, 0, 255, cv2.THRESH_BINARY + cv2.THRESH_OTSU)
    fg = (dist > max(6.0, float(thr) / 255.0 * dmax)).astype(np.uint8) * 255
    k = max(3, int(0.012 * min(h, w)) | 1)
    fg = cv2.morphologyEx(fg, cv2.MORPH_CLOSE, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (k, k)))
    fg = _fill_holes(fg)
    n, labels, stats, _ = cv2.connectedComponentsWithStats((fg > 0).astype(np.uint8), 8)
    if n <= 1:
        return None, ["背景差分为空，无法提取主体"]
    areas = [(i, int(stats[i, cv2.CC_STAT_AREA])) for i in range(1, n)]
    biggest = max(a for _, a in areas)
    keep = np.zeros_like(fg)
    for i, a in areas:
        if a >= max(int(0.002 * h * w), int(0.08 * biggest)):
            keep[labels == i] = 255
    keep = _fill_holes(keep)
    ratio = float((keep > 0).mean())
    return keep, [f"背景差分主体掩码: 覆盖率={ratio:.3f}"]


def _expand_mask_with_edges(img: np.ndarray, mask: np.ndarray) -> np.ndarray:
    """把紧贴主体的细长结构从边缘图里补回掩码（只在有真实边缘处扩，不吞背景）。"""
    gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
    med = float(np.median(gray))
    lo = int(max(0, 0.66 * med))
    hi = int(min(255, max(lo + 20, 1.33 * med)))
    edges = cv2.Canny(gray, lo, hi, L2gradient=True)
    edges = cv2.dilate(edges, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (5, 5)))
    n, labels = cv2.connectedComponents(edges, 8)
    m = mask.copy()
    if n > 1:
        seeds = np.unique(labels[(mask > 127) & (edges > 0)])
        seeds = seeds[seeds > 0]
        if len(seeds):
            lut = np.zeros(n, dtype=bool)
            lut[seeds] = True
            extra = lut[labels]
            m[extra] = 255
    m = cv2.morphologyEx(m, cv2.MORPH_CLOSE, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (9, 9)))
    return _fill_holes(m)


def isolate_subject(img: np.ndarray, rect_px, use_grabcut: bool, expand_edges: bool = True,
                    preset: dict | None = None):
    h, w = img.shape[:2]
    notes: list[str] = []
    preset = preset or PRESETS["high"]
    mask = None
    if use_grabcut:
        raw, n = _grabcut_mask(img, rect_px)
        notes += n
        mask, n = _refine_mask(raw, h * w)
        notes += n
        notes.append(f"GrabCut 主体框: {tuple(int(v) for v in rect_px)}")
    # GrabCut 不可用/结果无效（全图或近乎全图）时：多档内缩框试分割，按"墨线召回"挑最优
    if not _mask_coverage_ok(mask):
        notes.append("窗口框不足，改用多档内缩框 GrabCut 试分割")
        la_probe = build_lineart(img, np.full((h, w), 255, np.uint8), preset, 1.0)
        ink = la_probe < 200
        ink_total = max(1, int(ink.sum()))
        best = None
        for inset in (0.01, 0.02, 0.04, 0.06, 0.08):
            x0, y0 = int(w * inset), int(h * inset)
            raw, n = _grabcut_mask(img, (x0, y0, w - 2 * x0, h - 2 * y0))
            notes += n
            m, n = _refine_mask(raw, h * w)
            notes += n
            if not _mask_coverage_ok(m):
                continue
            cov = float((m > 127).mean())
            recall = float(((m > 127) & ink).sum() / ink_total)
            support = _boundary_ink_support(m, ink)
            score = recall + 0.7 * support - 0.25 * max(0.0, cov - 0.70) - 1.5 * max(0.0, 0.12 - cov)
            notes.append(f"内缩 {inset:.2f}: 覆盖={cov:.3f} 墨线召回={recall:.3f} 边界贴合={support:.2f}")
            if best is None or score > best[0]:
                best = (score, m, support, cov)
        if best is not None:
            if best[2] < 0.5 or best[3] < 0.12:
                # 边界不太贴墨线 / 只圈到几条线：形状不可信，改用墨线围合
                notes.append(f"内缩框不可信(贴合={best[2]:.2f}, 覆盖={best[3]:.3f})，改用墨线围合兜底")
            else:
                mask = best[1]
        if not _mask_coverage_ok(mask):
            ink_m, n = _ink_silhouette_mask(img, ink)
            notes += n
            if ink_m is not None:
                mask = ink_m
    if not _mask_coverage_ok(mask):
        rough, n1 = _border_flood_mask(img)
        diff, n2 = _background_diff_mask(img, rect_px)
        notes += n1 + n2
        alt = rough if rough is not None else diff
        notes.append(f"兜底掩码覆盖率={float((alt > 0).mean()) if alt is not None else 0:.3f}")
        if _mask_coverage_ok(alt):
            mask = alt
        elif mask is None:
            mask = alt
    if mask is None:
        mask = np.full((h, w), 255, np.uint8)
        notes.append("主体掩码不可用，回退全图（02_mask 无效，3D 剪影不可用）")
    if expand_edges and (mask <= 127).any():
        before = int((mask > 127).sum())
        original = mask.copy()
        mask = _expand_mask_with_edges(img, mask)
        after = int((mask > 127).sum())
        if after / max(1, mask.size) > 0.985:
            mask = original
            notes.append("边缘补全后前景过高，回退原掩码。")
        elif after > before:
            notes.append(f"边缘补全掩码: {before} -> {after} px")
    return mask, notes


# --------------------------------------------------------------------------- 线稿引擎


def _xdog(gray: np.ndarray, sigma: float, k: float, tau: float, eps: float, phi: float) -> np.ndarray:
    f = gray.astype(np.float32)
    g1 = cv2.GaussianBlur(f, (0, 0), sigma)
    g2 = cv2.GaussianBlur(f, (0, 0), sigma * k)
    d = (g1 - tau * g2) / 255.0
    t = np.where(d >= eps, 1.0, 1.0 + np.tanh(phi * (d - eps)))
    return np.clip(t, 0.0, 1.0).astype(np.float32)


def _remove_specks(t: np.ndarray, min_area: int) -> np.ndarray:
    if min_area <= 1:
        return t
    ink = (t < 0.86).astype(np.uint8)
    n, labels, stats, _ = cv2.connectedComponentsWithStats(ink, 8)
    if n <= 1:
        return t
    small = np.array([i for i in range(1, n) if int(stats[i, cv2.CC_STAT_AREA]) < min_area], np.int32)
    if len(small) == 0:
        return t
    lut = np.zeros(n, dtype=bool)
    lut[small] = True
    out = t.copy()
    out[lut[labels]] = 1.0
    return out


def build_lineart(img: np.ndarray, mask: np.ndarray, preset: dict, line_boost: float = 1.0):
    gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
    bd, bc, bs = preset["bilateral"]
    smooth = cv2.bilateralFilter(gray, bd, bc, bs)

    s1, s2 = preset["sigmas"]
    t1 = _xdog(smooth, s1, preset["k"], preset["tau"], preset["eps"], preset["phi"])
    t2 = _xdog(smooth, s2, preset["k"], preset["tau"], preset["eps"], preset["phi"])
    t = np.minimum(t1, t2)

    ad = cv2.adaptiveThreshold(
        smooth, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY,
        int(preset["adaptive_block"]) | 1, float(preset["adaptive_c"]),
    )
    t = np.minimum(t, 0.42 + 0.58 * (ad.astype(np.float32) / 255.0))

    lo, hi = preset["canny"]
    edges = cv2.Canny(smooth, lo, hi)
    t = np.where(edges > 0, 0.0, t)

    # 细边缘层：睫毛、唇线、发丝这类弱边缘靠低阈值 Canny 补回，
    # 只压到 0.30（仍是墨线），不会像强轮廓那样糊成一片黑。
    fine = cv2.Canny(smooth, max(8, int(lo * 0.5)), max(24, int(hi * 0.55)))
    t = np.where(fine > 0, np.minimum(t, 0.30), t)

    t[mask <= 127] = 1.0
    t = _remove_specks(t, int(preset["min_area"]))
    if line_boost and abs(line_boost - 1.0) > 1e-3:
        t = np.clip(t ** float(line_boost), 0.0, 1.0)
    return np.clip(t * 255.0, 0, 255).astype(np.uint8)


def edge_recall(gray8: np.ndarray, ink: np.ndarray, tol: float = 2.0) -> float:
    edges = cv2.Canny(gray8, 60, 170)
    if edges.sum() == 0:
        return 1.0
    inv = np.where(ink > 0, 0, 255).astype(np.uint8)
    dist = cv2.distanceTransform(inv, cv2.DIST_L2, 3)
    ys, xs = np.nonzero(edges)
    if len(xs) == 0:
        return 1.0
    return float(np.mean(dist[ys, xs] <= tol))


# --------------------------------------------------------------------------- 主流程


def main() -> None:
    ap = argparse.ArgumentParser(description="主体隔离与细节保真线稿")
    ap.add_argument("--image", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--subject", default="all", help="bbox:x,y,w,h（归一化或像素），默认全图")
    ap.add_argument("--detail", choices=["high", "medium", "low"], default="high")
    ap.add_argument("--line-boost", type=float, default=1.0, help=">1 更黑更实；<1 更淡")
    ap.add_argument("--no-expand-mask", action="store_true", help="不把细长末端补回掩码")
    ap.add_argument("--no-tight-crop", action="store_true", help="不按墨线二次紧裁")
    ap.add_argument("--mask-only", action="store_true",
                    help="只对已裁好的主体图（--image）重算 02_mask.png，不动其他产物")
    args = ap.parse_args()

    ensure_dir(args.out)
    preset = dict(PRESETS[args.detail])
    if args.mask_only:
        img = imread(args.image)
        mask, notes = isolate_subject(img, (0, 0, img.shape[1], img.shape[0]),
                                      use_grabcut=False, expand_edges=not args.no_expand_mask,
                                      preset=preset)
        imwrite(os.path.join(args.out, "02_mask.png"), mask)
        stats = {
            "source": os.path.abspath(args.image),
            "size": {"width": int(img.shape[1]), "height": int(img.shape[0])},
            "coverage": round(float((mask > 127).mean()), 4),
            "valid": _mask_coverage_ok(mask),
            "notes": notes,
        }
        save_json(os.path.join(args.out, "mask_stats.json"), stats)
        print(f"[OK] 主体掩码覆盖 {stats['coverage']:.3f}（valid={stats['valid']}）")
        return

    img = imread(args.image)
    h, w = img.shape[:2]
    rect = parse_subject(args.subject, w, h)
    full = (rect[2] - rect[0]) >= w * 0.98 and (rect[3] - rect[1]) >= h * 0.98

    mask, notes = isolate_subject(img, rect, use_grabcut=not full,
                                   expand_edges=not args.no_expand_mask, preset=preset)
    lineart = build_lineart(img, mask, preset, args.line_boost)
    crop_box = (0, 0, w, h)

    if not args.no_tight_crop:
        ys, xs = np.nonzero(lineart < 200)
        if len(xs):
            x0, x1 = int(xs.min()), int(xs.max()) + 1
            y0, y1 = int(ys.min()), int(ys.max()) + 1
            pad = int(max(8, max(x1 - x0, y1 - y0) * 0.035))
            x0, y0 = max(0, x0 - pad), max(0, y0 - pad)
            x1, y1 = min(w, x1 + pad), min(h, y1 + pad)
            img = img[y0:y1, x0:x1]
            mask = mask[y0:y1, x0:x1]
            lineart = lineart[y0:y1, x0:x1]
            crop_box = (x0, y0, x1 - x0, y1 - y0)
            notes.append(f"按墨线紧裁: {x1 - x0}x{y1 - y0}")

    white = np.full_like(img, 255)
    white[lineart < 128] = (0, 0, 0)

    gray = cv2.cvtColor(img, cv2.COLOR_BGR2GRAY)
    base = cv2.addWeighted(img, 0.28, cv2.cvtColor(gray, cv2.COLOR_GRAY2BGR), 0.72, 0)
    overlay = base.copy()
    overlay[lineart < 205] = (0, 0, 255)

    imwrite(os.path.join(args.out, "01_original_subject.png"), img)
    imwrite(os.path.join(args.out, "02_lineart.png"), white)
    imwrite(os.path.join(args.out, "02_lineart_gray.png"), lineart)
    imwrite(os.path.join(args.out, "02_mask.png"), mask)
    imwrite(os.path.join(args.out, "02_lineart_overlay.png"), overlay)

    ink = (lineart < 128).astype(np.uint8) * 255
    ink_px = int((ink > 0).sum())
    subject_px = max(1, int((mask > 0).sum()))
    mask_dil = cv2.dilate(mask, np.ones((9, 9), np.uint8))
    density = ink_px / subject_px
    residue = float(((ink > 0) & (mask_dil == 0)).sum() / max(1, ink_px))
    recall = edge_recall(gray, ink)

    report = {
        "source": os.path.abspath(args.image),
        "size": {"width": int(img.shape[1]), "height": int(img.shape[0])},
        "crop": [int(crop_box[0]), int(crop_box[1]), int(crop_box[0] + crop_box[2]), int(crop_box[1] + crop_box[3])],
        "detail": args.detail,
        "preset": preset,
        "ink_pixels": ink_px,
        "ink_density": round(density, 4),
        "edge_recall": round(recall, 4),
        "outside_residue": round(residue, 4),
        "mask_coverage": round(float((mask > 127).mean()), 4),
        "mask_valid": _mask_coverage_ok(mask),
        "notes": notes,
    }
    save_json(os.path.join(args.out, "lineart_stats.json"), report)
    print(f"[OK] 细节线稿: {args.out}  {img.shape[1]}x{img.shape[0]}  "
          f"边缘召回={recall:.3f} 墨线密度={density:.3f} 掩码外残留={residue:.3f}")
    for n in notes:
        print(f"[note] {n}")
    print("下一步: python scripts/abstract_lineart.py --subject ... --lineart ... --mask ... --out ...")


if __name__ == "__main__":
    main()