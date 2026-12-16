"""步骤 5：色彩分析（大部位色系 → 小部位 → 同色系差异），并给线稿上色。

合并两套源码后的判定链路：
  1. 采样：先对部位掩码做"核心收缩"（小部位收缩 20%，大部位 6%），
     避免 bbox 把相邻的皮肤/背景带进来 —— 眼睛、虹膜、唇线这类小结构才准；
  2. 取色：k-means 聚类成调色板，按标注色系优先选簇，neutral 则取最不彩的簇；
  3. 色系：14 色系 + 冷暖（暖/冷/中性）+ Lab/HSV；
  4. 差异：同父级兄弟部位给 ΔL/ΔS/ΔH/ΔE 的中文描述（更亮/更暗/更饱和/更低饱和/色相偏移）；
  5. 出图：色卡分析图、线稿上色、原图上色（用来核对"部位 ↔ 颜色"是否对得上）。

输出：color_report.json / color_palette.png / lineart_color.png / original_color_overlay.png
"""

from __future__ import annotations

import argparse
import math
import os

import cv2
import numpy as np
from PIL import Image, ImageDraw

from lib_common import (
    FAMILY_CN, ensure_dir, family_color, get_font, hue_to_family, imread, imwrite,
    load_json, part_mask, rgb_to_hex, save_json,
)

TEMP_CN = {"warm": "暖", "cool": "冷", "neutral": "中性"}


# --------------------------------------------------------------------------- 采样


def sample_pixels(img: np.ndarray, mask: np.ndarray, shrink: float) -> np.ndarray | None:
    """核心收缩采样：只取部位内部的像素，减少边界混色。"""
    m = mask
    if shrink > 0:
        h, w = mask.shape[:2]
        k = max(3, int(round(min(h, w) * shrink)) | 1)
        eroded = cv2.erode(mask, cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (k, k)))
        if int((eroded > 0).sum()) >= 40:
            m = eroded
    pix = img[m > 0]
    if len(pix) == 0:
        return None
    hsv = cv2.cvtColor(pix.reshape(-1, 1, 3), cv2.COLOR_BGR2HSV).reshape(-1, 3).astype(np.float32)
    flat = (hsv[:, 2] > 252) & (hsv[:, 1] < 7)
    keep = pix[~flat] if (~flat).sum() >= max(30, len(pix) // 8) else pix
    return keep


def kmeans_palette(pix: np.ndarray, k: int = 4) -> list[dict]:
    data = pix.reshape(-1, 3).astype(np.float32)
    if len(data) > 20000:
        idx = np.random.default_rng(42).choice(len(data), 20000, replace=False)
        data = data[idx]
    k = int(max(1, min(k, len(np.unique(data, axis=0)))))
    if k == 1:
        mean = data.mean(axis=0)
        return [{"rgb": [int(round(v)) for v in mean], "ratio": 1.0}]
    criteria = (cv2.TERM_CRITERIA_EPS + cv2.TERM_CRITERIA_MAX_ITER, 20, 1.0)
    _, labels, centers = cv2.kmeans(data, k, None, criteria, 4, cv2.KMEANS_PP_CENTERS)
    labels = labels.reshape(-1)
    counts = np.bincount(labels, minlength=k).astype(float)
    total = max(1.0, counts.sum())
    order = np.argsort(-counts)
    out = []
    for i in order:
        if counts[i] / total < 0.04:
            continue
        out.append({
            "rgb": [int(round(max(0, min(255, v)))) for v in centers[i]],
            "ratio": round(float(counts[i] / total), 4),
        })
    if not out:
        mean = data.mean(axis=0)
        out = [{"rgb": [int(round(v)) for v in mean], "ratio": 1.0}]
    return out


def cluster_family(rgb: list[int]) -> str:
    bgr = np.array([[rgb[::-1]]], np.uint8)
    h, s, v = cv2.cvtColor(bgr, cv2.COLOR_BGR2HSV)[0, 0]
    if s < 30 or v < 45:
        return "neutral"
    if v > 190 and s < 56:  # 眼白、瓷白件这类"亮而不彩"归中性，避免被邻近肤色带偏
        return "neutral"
    return hue_to_family(float(h) * 2.0)


def temperature(rgb: list[int]) -> str:
    h, s, v = cv2.cvtColor(np.array([[rgb[::-1]]], np.uint8), cv2.COLOR_BGR2HSV)[0, 0]
    if s < 30:
        return "neutral"
    hue = float(h) * 2.0
    if hue < 65 or hue >= 330:
        return "warm"
    if 180 <= hue < 300:
        return "cool"
    return "neutral"


def choose_dominant(palette: list[dict], family: str | None) -> int:
    """按标注色系优先挑主色簇；neutral 取占比最大的一簇（背景色已被主体掩码排除）。"""
    if family == "neutral":
        costs = []
        for c in palette:
            near_white = 0.35 if min(c["rgb"]) > 245 else 0.0
            colorfulness = float(max(c["rgb"]) - min(c["rgb"])) / 255.0
            costs.append(-c["ratio"] + near_white + 0.05 * colorfulness)
        return int(np.argmin(costs))
    if family:
        matches = [i for i, c in enumerate(palette) if cluster_family(c["rgb"]) == family]
        if matches:
            return max(matches, key=lambda i: palette[i]["ratio"])
    return 0


def hex_of(rgb: list[int]) -> str:
    return rgb_to_hex(tuple(rgb))


def lab_of(rgb: list[int]) -> list[float]:
    lab = cv2.cvtColor(np.array([[rgb[::-1]]], np.uint8), cv2.COLOR_BGR2LAB)[0, 0].astype(np.float32)
    return [round(float(lab[0]) * 100.0 / 255.0, 1), round(float(lab[1]) - 128.0, 1), round(float(lab[2]) - 128.0, 1)]


def hsv_of(rgb: list[int]) -> list[float]:
    h, s, v = cv2.cvtColor(np.array([[rgb[::-1]]], np.uint8), cv2.COLOR_BGR2HSV)[0, 0]
    return [round(float(h) * 2.0, 1), round(float(s) / 255.0, 3), round(float(v) / 255.0, 3)]


# --------------------------------------------------------------------------- 分析


def analyze_part(img: np.ndarray, part: dict, w: int, h: int,
                 subject_mask: np.ndarray | None = None) -> dict | None:
    mask = part_mask(part, w, h)
    # 只取"部位 ∩ 主体"内的像素：bbox 覆盖到背景时不会把背景色算成头发色
    if subject_mask is not None:
        inter = cv2.bitwise_and(mask, subject_mask)
        if int((inter > 0).sum()) >= max(40, int(0.15 * (mask > 0).sum())):
            mask = inter
    area_ratio = float((mask > 0).sum()) / max(1, w * h)
    shrink = 0.20 if area_ratio < 0.02 else 0.06
    pix = sample_pixels(img, mask, shrink)
    if pix is None:
        return None

    palette_raw = kmeans_palette(pix[:, ::-1], 4)  # BGR -> RGB 后统一按 RGB 处理
    palette = []
    for c in palette_raw:
        fam = cluster_family(c["rgb"])
        palette.append({
            "hex": hex_of(c["rgb"]),
            "rgb": c["rgb"],
            "ratio": c["ratio"],
            "family": fam,
            "family_cn": FAMILY_CN.get(fam, fam),
            "temperature": temperature(c["rgb"]),
        })

    family = part.get("color_family")
    idx = choose_dominant(palette, family)
    dom = palette[idx]
    real_family = dom["family"]

    pix_rgb = pix[:, ::-1].reshape(-1, 1, 3)
    lab = cv2.cvtColor(pix_rgb, cv2.COLOR_RGB2LAB).reshape(-1, 3).astype(np.float32)
    hsv = cv2.cvtColor(pix_rgb, cv2.COLOR_RGB2HSV).reshape(-1, 3).astype(np.float32)
    hh, ss = hsv[:, 0] * 2.0, hsv[:, 1] / 255.0
    wsum = max(1e-6, float(ss.sum()))
    mean_h = math.degrees(math.atan2(float((np.sin(np.deg2rad(hh)) * ss).sum() / wsum),
                                     float((np.cos(np.deg2rad(hh)) * ss).sum() / wsum))) % 360

    return {
        "id": part["id"],
        "label": part.get("label", ""),
        "level": part.get("level", 1),
        "parent": part.get("parent"),
        "family": real_family,
        "family_cn": FAMILY_CN.get(real_family, real_family),
        "annotation_family": family,
        "family_match": real_family == family,
        "color_hex": dom["hex"],
        "share": dom["ratio"],
        "temperature": TEMP_CN.get(dom["temperature"], dom["temperature"]),
        "dominant_lab": lab_of(dom["rgb"]),
        "dominant_hsv": hsv_of(dom["rgb"]),
        "mean_lab": [round(float(x), 1) for x in lab.mean(axis=0)],
        "mean_hsv": [round(mean_h, 1), round(float(ss.mean()), 3), round(float(hsv[:, 2].mean() / 255.0), 3)],
        "palette": palette,
        "pixels": int(len(pix)),
        "shrink": shrink,
        "delta_vs_parent": "",
    }


def describe_delta(child: dict, parent: dict) -> str:
    cl, pl = child["dominant_lab"], parent["dominant_lab"]
    de = math.sqrt(sum((a - b) ** 2 for a, b in zip(cl, pl)))
    dl = cl[0] - pl[0]
    cs, ps = child["mean_hsv"][1], parent["mean_hsv"][1]
    dh = abs(child["mean_hsv"][0] - parent["mean_hsv"][0])
    dh = min(dh, 360.0 - dh)
    notes = []
    if dl > 5:
        notes.append("更亮")
    elif dl < -5:
        notes.append("更暗")
    if cs - ps > 0.06:
        notes.append("更饱和")
    elif cs - ps < -0.06:
        notes.append("更低饱和/更灰")
    if dh > 12 and cs > 0.10 and ps > 0.10 and child["family"] != "neutral" and parent["family"] != "neutral":
        notes.append(f"色相偏移{dh:.0f}°")
    if de >= 18:
        notes.append(f"整体色差明显(ΔE≈{de:.0f})")
    if not notes:
        notes.append("与父级接近")
    return "、".join(notes)


def build_hierarchy(parts: list[dict]) -> tuple[list[dict], list[dict]]:
    by_parent: dict[str, list[dict]] = {}
    for p in parts:
        if p.get("parent"):
            by_parent.setdefault(p["parent"], []).append(p)
    hierarchy, diffs = [], []
    for p in parts:
        if p.get("level") != 1:
            continue
        kids = sorted(by_parent.get(p["id"], []), key=lambda x: str(x["id"]))
        hierarchy.append({
            "id": p["id"], "label": p.get("label", ""),
            "family": p["family"], "family_cn": p["family_cn"], "color_hex": p["color_hex"],
            "children": [{"id": k["id"], "label": k["label"], "family": k["family"],
                          "color_hex": k["color_hex"]} for k in kids],
        })
        for a, b in zip(kids, kids[1:]):
            dl = round(a["dominant_lab"][0] - b["dominant_lab"][0], 1)
            ds = round(a["mean_hsv"][1] - b["mean_hsv"][1], 3)
            dh = abs(a["mean_hsv"][0] - b["mean_hsv"][0])
            dh = round(min(dh, 360.0 - dh), 1)
            de = round(math.sqrt(sum((x - y) ** 2 for x, y in zip(a["dominant_lab"], b["dominant_lab"]))), 1)
            same = a["family"] == b["family"]
            if a["family"] == "neutral" and b["family"] == "neutral":
                desc = f"{a['label']} vs {b['label']}：ΔL={dl:+}，ΔE={de}（中性同色系的明度差异）"
            else:
                desc = (f"{a['label']} vs {b['label']}：ΔL={dl:+}，ΔS={ds:+}，ΔH={dh}°，ΔE={de}"
                        + ("（同色系内差异）" if same else "（跨色系差异）"))
            diffs.append({
                "parent": p["id"], "a": a["id"], "b": b["id"], "same_family": same,
                "delta_l": dl, "delta_s": ds, "delta_h": dh, "delta_e": de,
                "desc": desc,
            })
    return hierarchy, diffs


# --------------------------------------------------------------------------- 出图


def render_palette(parts: list[dict], path: str) -> None:
    row_h, width, header = 58, 1360, 72
    height = header + row_h * max(1, len(parts)) + 24
    img = Image.new("RGB", (width, height), (250, 251, 253))
    draw = ImageDraw.Draw(img)
    draw.text((22, 18), "色彩分析色卡 · 部位 / 色系 / 调色板 / 真实主色 / 占比", font=get_font(26), fill=(20, 26, 38))
    body = get_font(17)
    small = get_font(14)
    for i, p in enumerate(parts):
        y = header + i * row_h
        if i % 2 == 0:
            draw.rectangle([0, y - 4, width, y + row_h - 6], fill=(255, 255, 255))
        draw.text((22, y + 4), f"{p['id']}  {p['label']}", font=body, fill=(30, 36, 48))
        draw.text((22, y + 30), f"{p['family_cn']}（{p['family']}）· {p['temperature']}",
                  font=small, fill=(96, 104, 120))
        x = 330
        for c in p["palette"][:4]:
            draw.rectangle([x, y + 6, x + 44, y + 46], fill=tuple(c["rgb"]), outline=(180, 186, 198))
            draw.text((x + 50, y + 8), c["hex"], font=small, fill=(40, 46, 58))
            draw.text((x + 50, y + 27), f"{c['ratio'] * 100:.0f}%", font=small, fill=(120, 128, 142))
            x += 168
        draw.rectangle([width - 210, y + 6, width - 26, y + 46],
                       fill=tuple(int(p["color_hex"][j:j + 2], 16) for j in (1, 3, 5)), outline=(120, 126, 138))
        draw.text((width - 200, y + 48), p["color_hex"], font=small, fill=(80, 88, 102))
    ensure_dir(os.path.dirname(os.path.abspath(path)) or ".")
    img.save(path)


def colorize_lineart(lineart: np.ndarray, parts: list[dict], out_path: str, w: int, h: int) -> None:
    """只给结构线本身着色：线保留、颜色不发糊，适合当建模参考。

    深色结构线直接用部位色；接近白色的部位压暗，否则在白底上看不见。
    """
    gray = cv2.cvtColor(lineart, cv2.COLOR_BGR2GRAY)
    ink = gray < 128
    canvas = np.full((h, w, 3), 255, np.uint8)
    canvas[ink] = (88, 86, 82)  # 未归属任何部位的线用中性深灰，保证线不消失
    for p in sorted(parts, key=lambda x: -int(x.get("level", 1))):
        mask = part_mask(p, w, h) > 0
        sel = ink & mask
        if not sel.any():
            continue
        hexv = p.get("color_hex") or family_color(p.get("color_family", "neutral"), 2)
        r, g, b = [int(hexv[i:i + 2], 16) for i in (1, 3, 5)]
        if max(r, g, b) - min(r, g, b) < 22 and min(r, g, b) > 190:
            # 近白/近灰：按层级给中性灰阶，避免整张线稿糊成一片浅灰
            hexv = family_color("neutral", max(1, min(3, 4 - int(p.get("level", 1)))))
            r, g, b = [int(hexv[i:i + 2], 16) for i in (1, 3, 5)]
        luma = 0.299 * r + 0.587 * g + 0.114 * b
        if luma > 150:  # 浅色部位压暗，否则白底上看不见
            k = 105.0 / max(1.0, luma)
            r, g, b = [int(v * k) for v in (r, g, b)]
        canvas[sel] = (b, g, r)
    imwrite(out_path, canvas)


def overlay_original(original: np.ndarray, parts: list[dict], out_path: str, alpha: float = 0.34) -> None:
    arr = original.astype(np.float32)
    h, w = original.shape[:2]
    parents = {p.get("parent") for p in parts if p.get("parent")}
    for p in parts:
        if p.get("id") in parents:
            continue
        mask = part_mask(p, w, h) > 0
        if not mask.any():
            continue
        rgb = np.array([int(p["color_hex"][j:j + 2], 16) for j in (5, 3, 1)], np.float32)
        arr[mask] = arr[mask] * (1 - alpha) + rgb * alpha
    imwrite(out_path, np.clip(arr, 0, 255).astype(np.uint8))


# --------------------------------------------------------------------------- 入口


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--image", required=True, help="主体原图（01_original_subject.png）")
    ap.add_argument("--annotations", required=True)
    ap.add_argument("--lineart", default=None, help="结构线稿 02c_lineart_abstract.png（推荐）")
    ap.add_argument("--mask", default=None, help="主体掩码 02_mask.png；缺省时自动在 image 同目录查找")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    ensure_dir(args.out)
    img = imread(args.image)
    h, w = img.shape[:2]
    subject_mask = None
    cands = [args.mask] if args.mask else []
    cands += [os.path.join(os.path.dirname(os.path.abspath(args.image)), "02_mask.png"),
              os.path.join(os.path.dirname(os.path.abspath(args.image)), "lineart", "02_mask.png")]
    for c in cands:
        if c and os.path.exists(c):
            m = imread(c)
            if m.ndim == 3:
                m = cv2.cvtColor(m, cv2.COLOR_BGR2GRAY)
            if m.any() and float((m > 127).mean()) < 0.95:
                subject_mask = m
                print(f"[INFO] 主体掩码: {c}")
            break
    data = load_json(args.annotations)
    parts_src = data.get("parts", [])
    if not parts_src:
        raise SystemExit("annotations.json 里没有 parts")

    by_id = {p["id"]: p for p in parts_src if p.get("id")}
    for p in parts_src:  # 未标色系的继承父级
        cur = p
        while cur is not None and not cur.get("color_family") and cur.get("parent"):
            cur = by_id.get(cur["parent"])
        if cur is not None and cur.get("color_family"):
            p["color_family"] = cur["color_family"]

    results, skipped = [], []
    for p in parts_src:
        res = analyze_part(img, p, w, h, subject_mask)
        if res is None:
            skipped.append(p.get("id"))
            continue
        res["suggested_family"] = res["family"]
        results.append(res)
    if not results:
        raise SystemExit("所有部位采样为空，请检查 bbox/polygon")

    by_result = {r["id"]: r for r in results}
    for r in results:
        parent = by_result.get(r.get("parent"))
        if parent:
            r["delta_vs_parent"] = describe_delta(r, parent)

    hierarchy, diffs = build_hierarchy(results)
    report = {
        "image": os.path.abspath(args.image),
        "order": "大部位色系 → 小部位色系 → 同色系差异",
        "parts": results,
        "hierarchy": hierarchy,
        "differences": diffs,
        "skipped": skipped,
        "note": "family 为真实主色判定；与标注不一致时以 family 为准，同色系差异看 differences",
    }
    save_json(os.path.join(args.out, "color_report.json"), report)
    render_palette(results, os.path.join(args.out, "color_palette.png"))

    if args.lineart:
        lineart = imread(args.lineart)
        if lineart.shape[:2] != (h, w):
            lineart = cv2.resize(lineart, (w, h), interpolation=cv2.INTER_NEAREST)
        tint_parts = []
        for p in parts_src:
            r = by_result.get(p.get("id"))
            if not r:
                continue
            q = dict(p)
            q["color_hex"] = r["color_hex"]
            tint_parts.append(q)
        colorize_lineart(lineart, tint_parts, os.path.join(args.out, "lineart_color.png"), w, h)
        overlay_original(img, [by_result[p["id"]] for p in tint_parts if p["id"] in by_result],
                         os.path.join(args.out, "original_color_overlay.png"))

    print(f"[OK] 色彩分析: {len(results)} 个部位，差异 {len(diffs)} 组，跳过 {len(skipped)} 个")
    for f in ("color_report.json", "color_palette.png", "lineart_color.png", "original_color_overlay.png"):
        p = os.path.join(args.out, f)
        if os.path.exists(p):
            print(f"[OUT] {p}")


if __name__ == "__main__":
    main()