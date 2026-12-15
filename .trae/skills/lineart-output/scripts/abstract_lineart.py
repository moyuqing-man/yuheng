"""步骤 3b：抽象结构线稿（只保留结构线与外形轮廓）。

问题：直接拿细节线稿去建模，阴影过渡、材质纹理、斑杂短笔会一起被当成结构，
做出来的 3D 体积是脏的。这一步把细节线稿"提纯"成结构线稿：

  1. 梯度门限：只保留真实强边缘，柔和阴影过渡（低梯度）整条丢弃；
  2. 长连通过滤：Canny 边缘按连通域保留"长曲线"，短碎笔（纹理、网点、噪点）丢弃；
  3. 直线检测：LSD 提取长直线段，只留长且梯度足够的，保证平板/机臂/边线是直的；
  4. 轮廓重建：主体掩码轮廓简化后保留，确保外形闭合、可封体积；
  5. 统一线宽：骨架化后按固定笔宽重绘，避免粗细不一的毛笔感；
  6. 矢量路径：输出 polyline 列表，可直接给建模/Blender 当参考线。

输出：
  02c_lineart_abstract.png          白底黑线结构线稿（建模主用）
  02c_lineart_abstract_overlay.png  原图淡底 + 红色结构线
  abstract_paths.json               矢量路径（points / length / straight）
  abstract_report.json              门禁指标（轮廓保留率、线密度、长线占比）

用法：
  python abstract_lineart.py --subject runs/x/lineart/01_original_subject.png \
      --lineart runs/x/lineart/02_lineart.png --mask runs/x/lineart/02_mask.png \
      --out runs/x/lineart
"""

from __future__ import annotations

import argparse
import math
import os

import cv2
import numpy as np

from lib_common import ensure_dir, imread, imwrite, save_json

NBR = [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)]


def subject_mask_from(bgr: np.ndarray) -> np.ndarray:
    gray = cv2.cvtColor(bgr, cv2.COLOR_BGR2GRAY)
    hsv = cv2.cvtColor(bgr, cv2.COLOR_BGR2HSV)
    m = ((gray < 248) | (hsv[:, :, 1] > 25)).astype(np.uint8) * 255
    return cv2.morphologyEx(m, cv2.MORPH_CLOSE, np.ones((9, 9), np.uint8))


def long_edge_components(edge: np.ndarray, min_len: float, texture: np.ndarray | None = None,
                         texture_keep_len: float = 0.0) -> np.ndarray:
    """只保留长度达标的边缘连通域；Canny 边缘近似 1px，面积≈长度。

    纹理密集区（头发、织物、网点）里，只有足够长的结构线才保留，
    短的平行笔触按纹理丢掉。
    """
    dil = cv2.dilate(edge, np.ones((3, 3), np.uint8))
    n, labels, stats, _ = cv2.connectedComponentsWithStats((dil > 0).astype(np.uint8), 8)
    keep = np.zeros_like(edge)
    for i in range(1, n):
        area = float(stats[i, cv2.CC_STAT_AREA])
        sel = (labels == i) & (edge > 0)
        if area < min_len:
            continue
        if texture is not None and area < texture_keep_len and float(texture[sel].mean()) > 0.5:
            continue
        keep[sel] = 255
    return keep


def lsd_segments(gray: np.ndarray, grad: np.ndarray, min_len: float, grad_min: float,
                 texture: np.ndarray | None = None, texture_keep_len: float = 0.0):
    canvas = np.zeros_like(gray)
    segments = []
    try:
        lsd = cv2.createLineSegmentDetector(cv2.LSD_REFINE_STD)
        res = lsd.detect(gray)
    except cv2.error:
        res = None
    lines = res[0] if res else None
    if lines is None:
        return segments, canvas
    h, w = gray.shape[:2]
    for row in lines.reshape(-1, 4):
        x1, y1, x2, y2 = [float(v) for v in row]
        length = math.hypot(x2 - x1, y2 - y1)
        if length < min_len:
            continue
        n = max(2, int(length / 2))
        xs = np.clip(np.linspace(x1, x2, n).round().astype(int), 0, w - 1)
        ys = np.clip(np.linspace(y1, y2, n).round().astype(int), 0, h - 1)
        if float(grad[ys, xs].mean()) < grad_min:
            continue
        if texture is not None and length < texture_keep_len and float(texture[ys, xs].mean()) > 0.5:
            continue
        segments.append({
            "p1": [round(x1, 1), round(y1, 1)],
            "p2": [round(x2, 1), round(y2, 1)],
            "length": round(length, 1),
        })
        cv2.line(canvas, (int(round(x1)), int(round(y1))), (int(round(x2)), int(round(y2))), 255, 1)
    return segments, canvas


def silhouette(mask: np.ndarray, eps_ratio: float = 0.004):
    contours, _ = cv2.findContours((mask > 127).astype(np.uint8), cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_NONE)
    canvas = np.zeros_like(mask)
    if not contours:
        return [], canvas
    contour = max(contours, key=cv2.contourArea)
    peri = cv2.arcLength(contour, True)
    approx = cv2.approxPolyDP(contour, max(1.5, eps_ratio * peri), True)
    cv2.polylines(canvas, [approx], True, 255, 1)
    return approx.reshape(-1, 2).tolist(), canvas


def drop_small_components(binary: np.ndarray, min_area: int) -> np.ndarray:
    n, labels, stats, _ = cv2.connectedComponentsWithStats((binary > 0).astype(np.uint8), 8)
    out = binary.copy()
    for i in range(1, n):
        if int(stats[i, cv2.CC_STAT_AREA]) < min_area:
            out[labels == i] = 0
    return out


def walk_chains(points: set) -> list[list[tuple[int, int]]]:
    """把骨架像素按 8 邻接顺序串成折线（遇到分叉就新开一条）。"""
    deg = {p: sum(1 for dx, dy in NBR if (p[0] + dx, p[1] + dy) in points) for p in points}
    remaining = set(points)
    endpoints = [p for p in points if deg[p] == 1]
    chains = []
    while remaining:
        start = endpoints.pop() if endpoints else next(iter(remaining))
        if start not in remaining:
            continue
        chain = [start]
        remaining.discard(start)
        cur = start
        while True:
            nxt = None
            for dx, dy in NBR:
                q = (cur[0] + dx, cur[1] + dy)
                if q in remaining:
                    nxt = q
                    break
            if nxt is None:
                break
            chain.append(nxt)
            remaining.discard(nxt)
            cur = nxt
        if len(chain) >= 2:
            chains.append(chain)
    return chains


def trace_paths(skeleton: np.ndarray, min_len: float, eps: float) -> list[dict]:
    pts = {(int(x), int(y)) for y, x in zip(*np.nonzero(skeleton))}
    paths = []
    while pts:
        seed = next(iter(pts))
        comp = [seed]
        pts.discard(seed)
        stack = [seed]
        while stack:
            cur = stack.pop()
            for dx, dy in NBR:
                q = (cur[0] + dx, cur[1] + dy)
                if q in pts:
                    pts.discard(q)
                    comp.append(q)
                    stack.append(q)
        for chain in walk_chains(set(comp)):
            arr = np.array(chain, np.int32).reshape(-1, 1, 2)
            approx = cv2.approxPolyDP(arr, eps, False).reshape(-1, 2)
            if len(approx) < 2:
                continue
            seg = np.diff(approx.astype(np.float32), axis=0)
            length = float(np.linalg.norm(seg, axis=1).sum())
            if length < min_len:
                continue
            chord = float(np.linalg.norm(approx[-1].astype(np.float32) - approx[0].astype(np.float32)))
            paths.append({
                "points": [[int(x), int(y)] for x, y in approx],
                "length": round(length, 1),
                "straight": round(chord / max(1e-6, length), 3),
            })
    paths.sort(key=lambda p: -p["length"])
    return paths


def prune_spurs(skeleton: np.ndarray, iterations: int) -> np.ndarray:
    """形态学毛刺剪除：反复删掉端点。

    斑点、噪点、短碎笔会在若干轮内整体消失；闭合轮廓（外形、孔位）不受影响；
    开放结构线只在自由端缩短有限长度。比按区域密度判定纹理更稳。
    """
    out = (skeleton > 0).astype(np.uint8)
    for _ in range(max(0, int(iterations))):
        if int(out.sum()) == 0:
            break
        kernel = np.array([[1, 1, 1], [1, 10, 1], [1, 1, 1]], np.uint8)
        conv = cv2.filter2D(out, -1, kernel, borderType=cv2.BORDER_CONSTANT)
        endpoints = ((out == 1) & (conv == 11)).astype(np.uint8)
        if int(endpoints.sum()) == 0:
            break
        out[endpoints > 0] = 0
    return out * 255


def prune_texture(skeleton: np.ndarray, texture: np.ndarray, keep_len: float, rounds: int = 1,
                  min_comp: int = 8) -> np.ndarray:
    """纹理区短枝剪除：以分叉点为界把骨架拆成枝，只有"短 + 落在纹理区"的枝才剪。

    贴着头顶轮廓的碎发会被清掉，而脸型轮廓、闭合孔位这些长枝不受影响。
    """
    out = (skeleton > 0)
    for _ in range(rounds):
        pts = {(int(x), int(y)) for y, x in zip(*np.nonzero(out))}
        if not pts:
            break
        deg = {p: sum(1 for dx, dy in NBR if (p[0] + dx, p[1] + dy) in pts) for p in pts}
        nonj = {p for p in pts if deg[p] <= 2}
        seen, removed = set(), 0
        for p in nonj:
            if p in seen:
                continue
            comp = [p]
            seen.add(p)
            stack = [p]
            while stack:
                cur = stack.pop()
                for dx, dy in NBR:
                    q = (cur[0] + dx, cur[1] + dy)
                    if q in nonj and q not in seen:
                        seen.add(q)
                        comp.append(q)
                        stack.append(q)
            if len(comp) >= keep_len:
                continue
            ys = [c[1] for c in comp]
            xs = [c[0] for c in comp]
            if float(texture[ys, xs].mean()) < 0.5:
                continue
            out[ys, xs] = False
            removed += len(comp)
        if removed == 0:
            break
    n, labels, stats, _ = cv2.connectedComponentsWithStats(out.astype(np.uint8), 8)
    for i in range(1, n):
        if int(stats[i, cv2.CC_STAT_AREA]) < min_comp:
            out[labels == i] = False
    return out.astype(np.uint8) * 255


def long_ink_ratio(skeleton: np.ndarray, min_len: float) -> float:
    n, labels, stats, _ = cv2.connectedComponentsWithStats((skeleton > 0).astype(np.uint8), 8)
    total = int((skeleton > 0).sum())
    if total == 0:
        return 0.0
    keep = sum(int(stats[i, cv2.CC_STAT_AREA]) for i in range(1, n)
               if int(stats[i, cv2.CC_STAT_AREA]) >= min_len)
    return float(keep / total)


def main() -> None:
    ap = argparse.ArgumentParser(description="抽象结构线稿（去阴影、去斑杂，只留结构线）")
    ap.add_argument("--subject", required=True, help="01_original_subject.png")
    ap.add_argument("--lineart", required=True, help="02_lineart.png")
    ap.add_argument("--lineart-gray", default=None,
                    help="02_lineart_gray.png（灰阶线稿，用强弱分层提纯；缺省时按二值线稿处理）")
    ap.add_argument("--mask", default=None, help="02_mask.png，缺省用原图自动估计")
    ap.add_argument("--out", required=True)
    ap.add_argument("--strong", type=int, default=128,
                    help="墨线强度阈值：≤128 保留整条线稿，数值越小只留越黑的强轮廓")
    ap.add_argument("--shade", type=float, default=0.30,
                    help="阴影抑制强度：只保留梯度 ≥ shade×Otsu 的墨线（越大越干净）")
    ap.add_argument("--curve-ratio", type=float, default=0.02, help="长曲线最短长度（相对对角线）")
    ap.add_argument("--prune-ratio", type=float, default=0.012,
                    help="毛刺剪除轮数（相对对角线）：斑点/碎笔在此长度内会被整条清掉")
    ap.add_argument("--texture-density", type=float, default=0.20,
                    help="细节线稿局部墨线密度超过该值视为强纹理区（头发/织物），区内短枝剪除")
    ap.add_argument("--texture-keep-ratio", type=float, default=0.04,
                    help="纹理区内保留的最短枝长（相对对角线）")
    ap.add_argument("--prune-rounds", type=int, default=1, help="纹理区短枝剪除轮数")
    ap.add_argument("--stroke", type=int, default=2, choices=[1, 2, 3], help="统一笔宽（像素）")
    ap.add_argument("--min-density", type=float, default=0.003)
    ap.add_argument("--max-density", type=float, default=0.15)
    ap.add_argument("--no-silhouette", action="store_true", help="不补主体外轮廓")
    args = ap.parse_args()

    ensure_dir(args.out)
    subject = imread(args.subject)
    detail = imread(args.lineart, cv2.IMREAD_GRAYSCALE)
    if detail.shape[:2] != subject.shape[:2]:
        detail = cv2.resize(detail, (subject.shape[1], subject.shape[0]), interpolation=cv2.INTER_NEAREST)

    h, w = detail.shape[:2]
    diag = math.hypot(w, h)
    gray = cv2.cvtColor(subject, cv2.COLOR_BGR2GRAY)
    smooth = cv2.bilateralFilter(gray, 7, 35, 35)

    gx = cv2.Sobel(smooth, cv2.CV_32F, 1, 0, ksize=3)
    gy = cv2.Sobel(smooth, cv2.CV_32F, 0, 1, ksize=3)
    grad = cv2.magnitude(gx, gy)
    g8 = np.clip(grad, 0, 255).astype(np.uint8)
    otsu, _ = cv2.threshold(g8, 0, 255, cv2.THRESH_OTSU)
    p97 = float(np.percentile(grad, 97))
    grad_min = max(6.0, args.shade * otsu)

    # 强墨线：线稿引擎已经按"强轮廓=纯黑 / 弱细节=灰"分层，直接按强度截断，
    # 比重新在照片上跑一遍高阈值 Canny 更连续（不会把平滑曲面切成虚线段）。
    gray_path = args.lineart_gray or os.path.join(os.path.dirname(os.path.abspath(args.lineart)),
                                                  "02_lineart_gray.png")
    if os.path.exists(gray_path):
        gray_layer = imread(gray_path, cv2.IMREAD_GRAYSCALE)
        if gray_layer.shape[:2] != (h, w):
            gray_layer = cv2.resize(gray_layer, (w, h), interpolation=cv2.INTER_NEAREST)
        strong = (gray_layer <= args.strong).astype(np.uint8) * 255
    else:
        strong = (detail < 128).astype(np.uint8) * 255
    strong = np.where(grad >= grad_min, strong, 0).astype(np.uint8)

    mask = imread(args.mask, cv2.IMREAD_GRAYSCALE) if args.mask else subject_mask_from(subject)
    if mask.shape[:2] != (h, w):
        mask = cv2.resize(mask, (w, h), interpolation=cv2.INTER_NEAREST)

    # 纹理密集区（头发、织物、网点）：用局部墨线密度判定，区内短枝剪除
    detail_density = cv2.boxFilter((detail < 128).astype(np.float32), -1, (41, 41), normalize=True)
    texture = detail_density > args.texture_density
    texture_ratio = float(texture.mean())
    texture_keep = max(40.0, args.texture_keep_ratio * diag)

    curve_min = max(24.0, args.curve_ratio * diag)
    curves = long_edge_components(strong, curve_min)

    segments, seg_canvas = lsd_segments(smooth, grad, max(18.0, 0.03 * diag), grad_min)
    sil_points, sil_canvas = ([], np.zeros_like(mask)) if args.no_silhouette else silhouette(mask)
    if sil_points:
        # 主体贴边时，掩码轮廓会沿图像边框走一圈，去掉这圈假轮廓
        sil_canvas[:2, :] = 0
        sil_canvas[-2:, :] = 0
        sil_canvas[:, :2] = 0
        sil_canvas[:, -2:] = 0
    sil_ref = sil_canvas.copy()

    structure = (curves > 0) | (seg_canvas > 0) | (sil_canvas > 0)
    structure &= cv2.dilate(mask, np.ones((7, 7), np.uint8)) > 0
    structure = structure.astype(np.uint8) * 255
    # 先闭合小断口，避免骨架化后线条变成一串点
    structure = cv2.morphologyEx(structure, cv2.MORPH_CLOSE,
                                 cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (3, 3)))
    structure = drop_small_components(structure, max(5, int(0.00002 * h * w)))

    if hasattr(cv2, "ximgproc"):
        skeleton = cv2.ximgproc.thinning(structure)
    else:
        skeleton = cv2.morphologyEx(structure, cv2.MORPH_OPEN, np.ones((3, 3), np.uint8))
    skeleton = cv2.morphologyEx(skeleton, cv2.MORPH_CLOSE, np.ones((3, 3), np.uint8))
    skeleton = prune_spurs(skeleton, int(max(4, args.prune_ratio * diag)))
    skeleton = prune_texture(skeleton, texture, texture_keep, rounds=args.prune_rounds,
                             min_comp=int(max(8, 0.008 * diag)))
    if args.stroke >= 2:
        k = 3 if args.stroke == 2 else 5
        ink = cv2.dilate(skeleton, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (k, k)))
    else:
        ink = skeleton
    ink = cv2.bitwise_and(ink, cv2.dilate(mask, np.ones((5, 5), np.uint8)))

    white = np.full((h, w, 3), 255, np.uint8)
    white[ink > 0] = (0, 0, 0)

    base = cv2.addWeighted(subject, 0.25, cv2.cvtColor(gray, cv2.COLOR_GRAY2BGR), 0.75, 0)
    overlay = base.copy()
    overlay[ink > 0] = (0, 0, 255)

    paths = trace_paths(skeleton, max(8.0, 0.012 * diag), eps=max(1.0, 0.0018 * diag))

    # 指标
    subject_px = max(1, int((mask > 127).sum()))
    density = float((ink > 0).sum()) / subject_px
    detail_px = max(1, int((detail < 128).sum()))
    skeleton_px = max(1, int((skeleton > 0).sum()))
    reduction = 1.0 - skeleton_px / detail_px

    sil_recall = 1.0
    if sil_points:
        inv = np.where(ink > 0, 0, 255).astype(np.uint8)
        dist = cv2.distanceTransform(inv, cv2.DIST_L2, 3)
        ys, xs = np.nonzero(sil_ref)
        sil_recall = float(np.mean(dist[ys, xs] <= 2.5)) if len(xs) else 1.0

    long_ratio = long_ink_ratio(skeleton, max(10.0, 0.02 * diag))
    checks = {
        "silhouette_recall": {"value": round(sil_recall, 4), "threshold": 0.95, "pass": sil_recall >= 0.95},
        "ink_density": {"value": round(density, 4),
                        "threshold": [args.min_density, args.max_density],
                        "pass": args.min_density <= density <= args.max_density},
        "long_line_ratio": {"value": round(long_ratio, 4), "threshold": 0.75, "pass": long_ratio >= 0.75},
    }
    passed = all(c["pass"] for c in checks.values())

    imwrite(os.path.join(args.out, "02c_lineart_abstract.png"), white)
    imwrite(os.path.join(args.out, "02c_lineart_abstract_overlay.png"), overlay)
    save_json(os.path.join(args.out, "abstract_paths.json"), {
        "size": [int(w), int(h)],
        "count": len(paths),
        "lines": paths,
        "note": "points 为骨架折线像素坐标；straight=弦长/弧长，越接近 1 越直",
    })
    report = {
        "pass": passed,
        "checks": checks,
        "metrics": {
            "size": [int(w), int(h)],
            "detail_ink_pixels": detail_px,
            "structure_ink_pixels": int((ink > 0).sum()),
            "ink_reduction": round(reduction, 4),
            "path_count": len(paths),
            "segment_count": len(segments),
            "silhouette_vertices": len(sil_points),
            "grad_percentile_97": round(p97, 1),
            "otsu_threshold": int(otsu),
            "grad_min": round(grad_min, 1),
            "strong_threshold": args.strong,
            "prune_iterations": int(max(4, args.prune_ratio * diag)),
            "texture_area_ratio": round(texture_ratio, 4),
            "shade_strength": args.shade,
            "stroke": args.stroke,
        },
        "segments": segments[:200],
        "note": "结构线稿是建模交付物；细节线稿 02_lineart.png 仅用于保真核对",
    }
    save_json(os.path.join(args.out, "abstract_report.json"), report)

    print(f"[{'PASS' if passed else 'FAIL'}] 结构线稿: {args.out}")
    for k, v in checks.items():
        print(f"  - {k}: {v['value']} (阈值 {v['threshold']}) {'OK' if v['pass'] else 'FAIL'}")
    print(f"  墨线减少 {reduction * 100:.1f}%　路径 {len(paths)} 条　线段 {len(segments)} 条")


if __name__ == "__main__":
    main()