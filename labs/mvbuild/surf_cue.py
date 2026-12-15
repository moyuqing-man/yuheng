"""表面线索实验（隔离区，不接入现有链路）。

目的：验证"用色差 / 局部明暗推断凹陷、分件线"这条路在实拍图上到底能出多少可信信息。

核心判据（按重要性排序）：
1. 局部高通：真正的凹陷/缝隙是"比自己的邻域更暗"，而不是"绝对暗"。
   这一条自动排除整块黑色部件（相机、电机）——它们相对自身邻域并不暗。
2. 色度一致性：同一材料的阴影只降明度、不换色相。用局部色度偏离做软权重，
   抑制"彩色装饰条的暗边"被误当成阴影。
3. 形态学凹凸判别：底帽变换（closing - I）响应凹，顶帽变换（I - opening）响应凸。
   这是区分"凹槽"与"背光凸面"的传统做法，只依赖局部结构，不需要已知光源方向。

输出：
  cue_overlay.png  三色叠加（红=线状暗纹/分件线，蓝=面状暗区，绿=局部亮斑/凸起）
  height.png       伪高度图（凹为暗），可直接喂 bake 做高度/法线贴图
  ao.png           伪 AO（凹处变暗），用于材质烘托
  cue.json         连通域清单（bbox / 长宽比 / 深度估计 / 置信度）
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

import numpy as np
import scipy.ndimage as ndi
from PIL import Image

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / ".trae" / "skills" / "model3d-output" / "scripts"))

from mf import mathutil as mu  # noqa: E402
from mf.mask import saliency_mask  # noqa: E402


def load_rgb(path: str) -> np.ndarray:
    with Image.open(path) as im:
        return np.asarray(im.convert("RGB"), dtype=np.float64) / 255.0


def otsu(values: np.ndarray) -> float:
    hist, edges = np.histogram(values, bins=256)
    hist = hist.astype(np.float64)
    total = hist.sum()
    if total <= 0:
        return 0.0
    p = hist / total
    centers = (edges[:-1] + edges[1:]) / 2.0
    w0 = np.cumsum(p)
    m0 = np.cumsum(p * centers)
    mt = m0[-1]
    denom = w0 * (1.0 - w0)
    denom[denom <= 1e-12] = 1e-12
    between = (mt * w0 - m0) ** 2 / denom
    return float(centers[int(np.argmax(between))])


def largest_component(binary: np.ndarray) -> np.ndarray:
    lab, n = ndi.label(binary)
    if n <= 1:
        return binary
    sizes = ndi.sum(binary, lab, range(1, n + 1))
    return lab == (int(np.argmax(sizes)) + 1)


def edge_mask(rgb: np.ndarray) -> np.ndarray:
    """边缘闭合法：浅色主体 + 白底时，显著性会漏掉受光面，靠"轮廓边缘闭合 + 填洞"补回来。"""
    gray = rgb[..., 0] * 0.299 + rgb[..., 1] * 0.587 + rgb[..., 2] * 0.114
    gx = ndi.sobel(ndi.gaussian_filter(gray, 1.0), axis=1)
    gy = ndi.sobel(ndi.gaussian_filter(gray, 1.0), axis=0)
    mag = np.hypot(gx, gy)
    e = mag > max(otsu(mag), 1e-6)
    e = ndi.binary_dilation(e, iterations=2)
    e = ndi.binary_closing(e, iterations=max(4, int(0.006 * min(rgb.shape[:2]))))
    e = ndi.binary_fill_holes(e)
    e = largest_component(e)
    return e


def plain_mask(rgb: np.ndarray) -> np.ndarray:
    """白底专用：边界连通背景 + 内部填洞。

    白底拍白色主体时，上表面被顶光照亮，L 值可能**高于**背景，
    所以任何"比背景暗"的判据都必然漏掉受光面。这里改用绝对偏差做粗前景，
    再从图像边界做连通域泛洪标记背景——主体内部的高光被前景环围住，
    泛洪渗不进去，自然被保留。
    """
    L, A, B = lab_channels(rgb)
    h, w = L.shape[:2]
    bw = max(4, int(0.03 * min(h, w)))
    border = np.concatenate([
        L[:bw].ravel(), L[-bw:].ravel(), L[:, :bw].ravel(), L[:, -bw:].ravel()
    ])
    b0 = float(np.median(border))
    s = 1.4826 * float(np.median(np.abs(border - b0))) + 1e-6

    dev = np.abs(L - b0)
    rough = dev > max(0.9 * s, 1.2)
    rough = ndi.binary_opening(rough, structure=np.ones((3, 3), bool), iterations=1)

    free = ~rough
    lab, n = ndi.label(free)
    if n:
        ids = np.unique(np.concatenate([lab[0, :], lab[-1, :], lab[:, 0], lab[:, -1]]))
        ids = ids[ids > 0]
        bg = np.isin(lab, ids) if ids.size else np.zeros_like(free)
    else:
        bg = np.zeros_like(free)
    fg = ~bg
    fg = ndi.binary_fill_holes(fg)
    fg = ndi.binary_closing(fg, structure=np.ones((3, 3), bool),
                            iterations=max(2, int(0.003 * min(h, w))))
    return largest_component(fg)


def get_mask(rgb: np.ndarray, mask_path: str | None, mode: str = "auto") -> tuple[np.ndarray, str]:
    if mask_path and os.path.exists(mask_path):
        with Image.open(mask_path) as im:
            m = np.asarray(im.convert("L")) > 127
        if m.any() and m.mean() < 0.98:
            return m, "file"
    img = Image.fromarray((np.clip(rgb, 0, 1) * 255).astype(np.uint8), "RGB")
    sal = saliency_mask(img)
    if mode == "saliency":
        return (sal if sal is not None else np.ones(rgb.shape[:2], bool)), "saliency"
    edg = edge_mask(rgb)
    if mode == "edge":
        return edge_mask(rgb), "edge"
    if mode == "plain":
        return plain_mask(rgb), "plain"
    # auto：显著性 + 边缘 + 白底背景模型三者并集，填洞取最大连通域
    edg = edge_mask(rgb)
    pln = plain_mask(rgb)
    base = pln if sal is None else (sal | edg | pln)
    merged = ndi.binary_fill_holes(base)
    merged = largest_component(merged)
    return merged, "auto"


def lab_channels(rgb: np.ndarray):
    h, w = rgb.shape[:2]
    lab = mu.rgb_to_lab(rgb.reshape(-1, 3)).reshape(h, w, 3)
    return lab[..., 0], lab[..., 1], lab[..., 2]


def robust_sigma(x: np.ndarray) -> float:
    med = float(np.median(x))
    return 1.4826 * float(np.median(np.abs(x - med))) + 1e-6


def highpass(L: np.ndarray, r: int) -> np.ndarray:
    return L - ndi.uniform_filter(L, size=2 * r + 1, mode="nearest")


def morphological_sign(L: np.ndarray, k: int):
    """底帽响应凹（返回正值），顶帽响应凸（返回正值）。"""
    closed = ndi.grey_closing(L, size=(2 * k + 1, 2 * k + 1))
    opened = ndi.grey_opening(L, size=(2 * k + 1, 2 * k + 1))
    return closed - L, L - opened


def split_blob_line(binary: np.ndarray, r: int):
    """面状暗区 vs 线状暗纹。开运算能留下的算"面"，被开掉的算"线"。"""
    it = max(1, r // 2)
    blob = ndi.binary_opening(binary, structure=np.ones((3, 3), bool), iterations=it)
    line = binary & ~blob
    return blob, line


def blobs_report(binary: np.ndarray, depth: np.ndarray, h: int, w: int, kind: str, min_area: float):
    lab, n = ndi.label(binary)
    out = []
    if n == 0:
        return out
    for i, sl in enumerate(ndi.find_objects(lab), start=1):
        if sl is None:
            continue
        sub = lab[sl] == i
        area = int(sub.sum())
        if area < min_area:
            continue
        bh, bw = sub.shape
        aspect = max(bh, bw) / max(1, min(bh, bw))
        d = depth[sl][sub]
        out.append({
            "kind": kind,
            "bbox_norm": [
                round(sl[1].start / w, 4), round(sl[0].start / h, 4),
                round(bw / w, 4), round(bh / h, 4),
            ],
            "area_px": area,
            "area_ratio": round(area / float(h * w), 5),
            "aspect": round(float(aspect), 2),
            "depth_peak": round(float(np.abs(d).max()), 4),
            "confidence": round(float(min(1.0, abs(float(np.median(d))) / 3.0)), 3),
        })
    out.sort(key=lambda x: -x["area_px"])
    return out


def overlay(rgb: np.ndarray, mask: np.ndarray, line, blob, bright) -> Image.Image:
    base = rgb.mean(axis=2)
    base = np.clip(base * 0.45 + 0.32, 0, 1)
    out = np.stack([base, base, base], axis=2)
    ink = 0.86
    for sel, color in ((blob, np.array([0.18, 0.42, 0.95])),
                       (line, np.array([0.94, 0.20, 0.22])),
                       (bright, np.array([0.15, 0.72, 0.35]))):
        out[sel] = out[sel] * (1 - ink) + color * ink
    edge = mask & ~ndi.binary_erosion(mask, iterations=1)
    out[edge] = np.array([1.0, 0.85, 0.1])
    return Image.fromarray((np.clip(out, 0, 1) * 255).astype(np.uint8), "RGB")


def gray_img(a: np.ndarray) -> Image.Image:
    return Image.fromarray((np.clip(a, 0, 1) * 255).astype(np.uint8), "L").convert("RGB")


def main() -> int:
    ap = argparse.ArgumentParser(description="表面线索实验：暗斑 / 凹凸 / 分件线")
    ap.add_argument("--image", required=True)
    ap.add_argument("--mask", default=None)
    ap.add_argument("--mask-mode", default="auto", choices=["auto", "saliency", "edge", "plain"])
    ap.add_argument("--out", default=None)
    ap.add_argument("--radius-ratio", type=float, default=0.02, help="高通半径占短边比例")
    ap.add_argument("--thr-sigma", type=float, default=1.2, help="阈值（稳健标准差倍数）")
    ap.add_argument("--min-area-ratio", type=float, default=0.00012)
    args = ap.parse_args()

    rgb = load_rgb(args.image)
    h, w = rgb.shape[:2]
    mask, mask_src = get_mask(rgb, args.mask, args.mask_mode)
    r = max(3, int(round(args.radius_ratio * min(h, w))))

    L, A, B = lab_channels(rgb)

    # 只在不贴边的内部区域出线索：主体边界与背景的强反差会污染高通响应
    valid = ndi.binary_erosion(mask, iterations=max(2, r // 2))

    d = highpass(L, r)

    # 色度一致性权重：局部色度偏离越大，越可能不是"同一材料的阴影"
    a_dev = np.abs(A - ndi.median_filter(A, size=2 * r + 1))
    b_dev = np.abs(B - ndi.median_filter(B, size=2 * r + 1))
    chroma_dev = a_dev + b_dev
    cs = float(np.median(chroma_dev[valid])) + 1e-6
    weight = np.exp(-chroma_dev / (2.0 * cs))

    d_w = d * weight
    sigma = robust_sigma(d_w[valid])
    thr = args.thr_sigma * sigma

    dark_raw = (d_w < -thr) & valid
    bright_raw = (d_w > thr) & valid

    # 形态学复核：暗必须同时是"底帽响应"，否则是背光凸面的渐变
    bot, top = morphological_sign(L, max(2, r // 3))
    bot_thr = 0.6 * float(np.percentile(bot[valid], 99)) + 1e-6
    top_thr = 0.6 * float(np.percentile(top[valid], 99)) + 1e-6
    dark = dark_raw & (bot > bot_thr)
    bright = bright_raw & (top > top_thr)

    blob, line = split_blob_line(dark, r)
    min_area = args.min_area_ratio * h * w
    # 线状暗纹再滤一道：太短太粗的丢掉
    line_lab, line_n = ndi.label(line)
    if line_n:
        keep = np.zeros(line_n + 1, bool)
        for i, sl in enumerate(ndi.find_objects(line_lab), start=1):
            if sl is None:
                continue
            sub = line_lab[sl] == i
            if sub.sum() < max(24, min_area * 0.2):
                continue
            bh, bw = sub.shape
            if max(bh, bw) / max(1, min(bh, bw)) < 2.0:
                continue
            keep[i] = True
        line = keep[line_lab]

    depth = np.clip(-d_w / max(thr * 4.0, 1e-6), -1.0, 1.0)
    height = np.clip(0.5 + 0.5 * depth, 0, 1)
    ao = np.clip(1.0 + 0.55 * depth, 0, 1)
    ao[~mask] = 1.0

    out_dir = args.out or str(Path(__file__).parent / "out" / Path(args.image).stem)
    os.makedirs(out_dir, exist_ok=True)

    overlay(rgb, mask, line, blob, bright).save(os.path.join(out_dir, "cue_overlay.png"))
    gray_img(height).save(os.path.join(out_dir, "height.png"))
    gray_img(ao).save(os.path.join(out_dir, "ao.png"))

    report = {
        "image": os.path.abspath(args.image),
        "size": [w, h],
        "mask_source": mask_src,
        "params": {"radius_px": r, "thr": round(float(thr), 4),
                   "robust_sigma": round(sigma, 4), "chroma_scale": round(cs, 4)},
        "coverage": {
            "mask_ratio": round(float(mask.mean()), 4),
            "dark_px_ratio": round(float(dark.sum() / max(1, mask.sum())), 5),
            "line_px_ratio": round(float(line.sum() / max(1, mask.sum())), 5),
            "bright_px_ratio": round(float(bright.sum() / max(1, mask.sum())), 5),
        },
        "line_marks": blobs_report(line, d_w, h, w, "line", max(24, min_area * 0.2))[:24],
        "blob_marks": blobs_report(blob, d_w, h, w, "blob", min_area)[:24],
    }
    with open(os.path.join(out_dir, "cue.json"), "w", encoding="utf-8") as f:
        json.dump(report, f, ensure_ascii=False, indent=2)

    print(json.dumps({"out": out_dir, **report["coverage"],
                      "lines": len(report["line_marks"]),
                      "blobs": len(report["blob_marks"])}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
