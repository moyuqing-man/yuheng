"""步骤 4：三级拆解标注（artifact：模块/子模块/零件；creature：器官/器官内结构/几何基元）。

渲染策略（重做版）：
  1. 线稿保持纯黑白，不再给每个部位整块填色 —— 色块会盖住细节；
  2. 图上只放"编号徽标"，徽标位置冲突时沿径向避让并拉一条极细引线回真实位置；
  3. 编号按层级顺序排列，右侧图例分组显示（L1 → 下属 L2/L3），色系只出现在徽标与色块里；
  4. 结果可读性优先：字号随版面自适应，不靠压缩字号硬塞。
"""

from __future__ import annotations

import argparse
import json
import os

import cv2
import numpy as np
from PIL import Image, ImageDraw

from lib_common import (
    FAMILY_CN, FAMILY_ORDER, ensure_dir, family_color, get_font, hex_to_rgb, imread, imwrite,
    load_json, part_centroid, part_mask, pick_text_color, save_json, slugify,
)

TAXONOMY = {
    "artifact": {"L1": "模块", "L2": "子模块", "L3": "零件"},
    "creature": {"L1": "器官", "L2": "器官内结构", "L3": "几何基元"},
}


def prepare_parts(data: dict, subject_type: str) -> list[dict]:
    parts = data.get("parts", [])
    if not parts:
        raise SystemExit("annotations.json 里没有 parts")
    l1_index = -1
    seen = set()
    for p in parts:
        pid = str(p.get("id", "")).strip()
        if not pid:
            raise SystemExit("存在缺少 id 的部位")
        if pid in seen:
            raise SystemExit(f"id 重复: {pid}")
        seen.add(pid)
        p["id"] = pid
        p["level"] = int(p.get("level", 1))
        if p["level"] == 1:
            l1_index += 1
            p["_l1"] = pid
            if not p.get("color_family"):
                p["color_family"] = FAMILY_ORDER[l1_index % len(FAMILY_ORDER)]
        else:
            parent = p.get("parent")
            if not parent or str(parent) not in seen:
                raise SystemExit(f"{pid} 的 parent 不存在: {parent}")
            p["parent"] = str(parent)
        p.setdefault("hypothesis", False)
        # 正视图能画出的部位默认"可见"，来源标为 front_view，避免下游把未声明当未知
        p.setdefault("visibility", "visible")
        p.setdefault("inference", "front_view")
        if p.get("bbox"):
            p["bbox"] = [float(v) for v in p["bbox"]]
        if p.get("polygon"):
            p["polygon"] = [[float(v) for v in pt] for pt in p["polygon"]]

    by_id = {p["id"]: p for p in parts}
    for p in parts:
        if p["level"] > 1:
            l1 = by_id[p["parent"]]
            while l1.get("parent") and l1["level"] > 1:
                l1 = by_id[l1["parent"]]
            p["_l1"] = l1["id"]
            p.setdefault("color_family", l1.get("color_family", "neutral"))
    data["taxonomy"] = TAXONOMY.get(subject_type, TAXONOMY["artifact"])
    return parts


def label_text(p: dict, taxonomy: dict) -> tuple[str, str]:
    tag = taxonomy.get(f"L{p['level']}", "")
    head = f"{p['id']} {p.get('label', tag)}"
    sub = p.get("function") or tag
    if p.get("hypothesis"):
        head += " ?"
    return head, sub


def ordered_parts(parts: list[dict]) -> list[dict]:
    """按 L1 → 子级 → 孙级 的层级顺序编号，保证图例与图上徽标一一对应。"""
    by_parent: dict[str, list[dict]] = {}
    for p in parts:
        if p.get("parent"):
            by_parent.setdefault(p["parent"], []).append(p)
    out: list[dict] = []

    def walk(p: dict) -> None:
        if p in out:
            return
        out.append(p)
        for c in sorted(by_parent.get(p["id"], []), key=lambda x: str(x["id"])):
            walk(c)

    for p in parts:
        if p["level"] == 1:
            walk(p)
    for p in parts:
        if p not in out:
            out.append(p)
    for i, p in enumerate(out, 1):
        p["_no"] = i
    return out


def compose_base(original: np.ndarray, lineart: np.ndarray, parts: list[dict], scale: int) -> np.ndarray:
    """白底 + 线稿。只在有 polygon 的部位铺极淡色系提示；bbox 部位不填色，避免大色块盖线稿。"""
    h, w = original.shape[:2]
    base = np.full((h, w, 3), 255, np.uint8)
    for p in parts:
        if not p.get("polygon"):
            continue
        mask = part_mask(p, w, h)
        if not mask.any():
            continue
        rgb = np.array(hex_to_rgb(family_color(p.get("color_family", "neutral"), 2)), np.float32)
        base[mask > 0] = (0.07 * rgb + 0.93 * 255.0).astype(np.uint8)
    ink = lineart if lineart.ndim == 2 else cv2.cvtColor(lineart, cv2.COLOR_BGR2GRAY)
    ink_f = ink.astype(np.float32)[..., None] / 255.0
    merged = (base.astype(np.float32) * ink_f).astype(np.uint8)
    return cv2.resize(merged, (w * scale, h * scale), interpolation=cv2.INTER_CUBIC)


def draw_region_outlines(canvas: np.ndarray, parts: list[dict], w: int, h: int,
                         scale: int, ox: int, oy: int) -> None:
    for p in parts:
        if not p.get("polygon"):
            continue
        mask = (part_mask(p, w, h) > 0).astype(np.uint8)
        if not mask.any():
            continue
        cnts, _ = cv2.findContours(mask, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
        if not cnts:
            continue
        cnt = max(cnts, key=cv2.contourArea)
        pts = (cnt.reshape(-1, 2) * scale + np.array([ox, oy])).astype(np.int32)
        r, g, b = hex_to_rgb(family_color(p.get("color_family", "neutral"), 3))
        cv2.polylines(canvas, [pts], True, (b, g, r), max(1, int(round(1.2 * scale))),
                      cv2.LINE_AA)


def legend_rows(ordered: list[dict]) -> list[dict]:
    rows = []
    for p in ordered:
        rows.append({"part": p, "level": p["level"], "no": p["_no"]})
    return rows


def row_heights(ordered: list[dict], u: float) -> list[int]:
    hs = []
    for p in ordered:
        if p["level"] == 1:
            hs.append(int(46 * u))
        elif p["level"] == 2:
            hs.append(int(34 * u))
        else:
            hs.append(int(29 * u))
    return hs


def draw_badge(draw: ImageDraw.ImageDraw, cx: float, cy: float, no: int, level: int,
               family: str, u: float) -> None:
    r = (16 if level == 1 else 13) * u
    fill = family_color(family, 3 if level == 1 else 2)
    outline = "#FFFFFF"
    draw.ellipse([cx - r - 2 * u, cy - r - 2 * u, cx + r + 2 * u, cy + r + 2 * u],
                 fill=(255, 255, 255))
    draw.ellipse([cx - r, cy - r, cx + r, cy + r], fill=fill, outline=outline,
                 width=max(1, int(1.4 * u)))
    txt = str(no)
    f = get_font(max(10, int((16 if level == 1 else 13) * u)))
    bbox = draw.textbbox((0, 0), txt, font=f)
    tw, th = bbox[2] - bbox[0], bbox[3] - bbox[1]
    draw.text((cx - tw / 2 - bbox[0], cy - th / 2 - bbox[1]), txt, font=f,
              fill=pick_text_color(fill))


def place_badges(draw: ImageDraw.ImageDraw, ordered: list[dict], w: int, h: int, scale: int,
                 ox: int, oy: int, u: float) -> list[dict]:
    placed: list[dict] = []
    img_x1, img_y1 = ox + w * scale, oy + h * scale
    for p in ordered:
        cx0, cy0 = part_centroid(p, w, h)
        gx, gy = ox + cx0 * scale, oy + cy0 * scale
        r = (16 if p["level"] == 1 else 13) * u
        best = None
        offsets = [(0, 0)]
        for k in (1.0, 1.8, 2.6, 3.4):
            for ang in (-90, -45, 0, 45, 90, 135, 180, -135):
                rad = np.deg2rad(ang)
                offsets.append((np.cos(rad) * r * k, np.sin(rad) * r * k))
        for dx, dy in offsets:
            x, y = gx + dx, gy + dy
            if not (img_x1 - r > x > ox + r and img_y1 - r > y > oy + r):
                continue
            clash = False
            for q in placed:
                if (x - q["x"]) ** 2 + (y - q["y"]) ** 2 < (r + q["r"] + 3 * u) ** 2:
                    clash = True
                    break
            if not clash:
                best = (x, y)
                break
        if best is None:
            best = (gx, gy)
        moved = abs(best[0] - gx) > 0.5 or abs(best[1] - gy) > 0.5
        item = {"part": p, "x": best[0], "y": best[1], "gx": gx, "gy": gy, "r": r, "moved": moved}
        placed.append(item)
        if moved:
            draw.line([(best[0], best[1]), (gx, gy)], fill=family_color(
                p.get("color_family", "neutral"), 3), width=max(1, int(1.0 * u)))
            draw.ellipse([gx - 2.5 * u, gy - 2.5 * u, gx + 2.5 * u, gy + 2.5 * u],
                         fill=family_color(p.get("color_family", "neutral"), 3))
        draw_badge(draw, best[0], best[1], p["_no"], p["level"], p.get("color_family", "neutral"), u)
    return placed


def draw_legend(draw: ImageDraw.ImageDraw, rows: list[dict], x: int, y: int, width: int,
                u: float, taxonomy: dict, w: int) -> list[tuple]:
    title_font = get_font(max(16, int(24 * u)))
    l1_font = get_font(max(13, int(21 * u)))
    l2_font = get_font(max(12, int(18 * u)))
    l3_font = get_font(max(11, int(15 * u)))
    sub_font = get_font(max(10, int(14 * u)))
    draw.text((x, y), "拆解图例", font=title_font, fill=(20, 26, 38))
    y += int(34 * u)
    draw.text((x, y), "编号 = 图上徽标｜" + " → ".join(f"L{k} {v}" for k, v in taxonomy.items()),
              font=sub_font, fill=(105, 112, 126))
    y += int(30 * u)

    boxes = []
    last_l1 = None
    for row in rows:
        p = row["part"]
        level = row["level"]
        if level == 1:
            if last_l1 is not None:
                y += int(8 * u)
                draw.line([(x, y), (x + width, y)], fill=(226, 230, 237), width=1)
                y += int(8 * u)
            last_l1 = p["id"]
            fam = p.get("color_family", "neutral")
            chip = family_color(fam, 2)
            draw.rounded_rectangle([x, y + 2 * u, x + 12 * u, y + 26 * u], radius=int(3 * u),
                                   fill=chip, outline=family_color(fam, 3))
            draw.text((x + 20 * u, y), f"{row['no']:02d}", font=sub_font, fill=(120, 126, 138))
            head, sub = label_text(p, taxonomy)
            draw.text((x + 54 * u, y - 2 * u), head, font=l1_font, fill=(18, 24, 36))
            draw.text((x + 54 * u, y + 24 * u), sub, font=sub_font, fill=(110, 118, 132))
            h = int(46 * u)
        elif level == 2:
            head, _ = label_text(p, taxonomy)
            draw.text((x + 54 * u, y + 4 * u), f"{row['no']:02d}", font=sub_font, fill=(150, 156, 168))
            draw.text((x + 82 * u, y), head, font=l2_font, fill=(40, 46, 58))
            h = int(34 * u)
        else:
            tag = taxonomy.get("L3", "")
            head, _ = label_text(p, taxonomy)
            draw.text((x + 82 * u, y + 3 * u), f"{row['no']:02d}", font=sub_font, fill=(168, 174, 186))
            draw.text((x + 108 * u, y + 2 * u), f"{head} · {tag}", font=l3_font, fill=(96, 104, 120))
            h = int(29 * u)
        boxes.append((int(x), int(y), int(x + width), int(y + h)))
        y += h

    # 底部：色系说明 + 统计，避免图例下方留大片空白
    y += int(18 * u)
    draw.line([(x, y), (x + width, y)], fill=(226, 230, 237), width=1)
    y += int(14 * u)
    used = []
    for row in rows:
        fam = row["part"].get("color_family", "neutral")
        if fam not in used:
            used.append(fam)
    draw.text((x, y), "色系", font=sub_font, fill=(120, 126, 138))
    cx = x + int(52 * u)
    for fam in used[:6]:
        draw.rounded_rectangle([cx, y + 1 * u, cx + 14 * u, y + 15 * u], radius=int(3 * u),
                               fill=family_color(fam, 2), outline=family_color(fam, 3))
        label = f"{FAMILY_CN.get(fam, fam)}"
        draw.text((cx + 20 * u, y - 2 * u), label, font=sub_font, fill=(70, 78, 92))
        cx += int((28 + len(label) * 15) * u)
    y += int(30 * u)
    counts = {f"L{k}": sum(1 for r in rows if r["level"] == k) for k in (1, 2, 3)}
    draw.text((x, y), f"统计：L1×{counts['L1']}　L2×{counts['L2']}　L3×{counts['L3']}　共 {len(rows)} 个编号",
              font=sub_font, fill=(96, 104, 120))
    return boxes


def export_parts(original: np.ndarray, lineart: np.ndarray, parts: list[dict],
                 out_dir: str, w: int, h: int) -> None:
    parts_dir = ensure_dir(os.path.join(out_dir, "parts"))
    for p in parts:
        mask = part_mask(p, w, h)
        ys, xs = np.nonzero(mask)
        if len(xs) == 0:
            continue
        pad = int(max(xs.max() - xs.min(), ys.max() - ys.min()) * 0.10) + 3
        x0, y0 = max(0, xs.min() - pad), max(0, ys.min() - pad)
        x1, y1 = min(w, xs.max() + pad), min(h, ys.max() + pad)
        name = f"{slugify(p['id'])}_{slugify(p.get('label', 'part'))}"
        imwrite(os.path.join(parts_dir, f"{name}.png"), original[y0:y1, x0:x1])
        imwrite(os.path.join(parts_dir, f"{name}_lineart.png"), lineart[y0:y1, x0:x1])
        p["pixel_bbox"] = [int(x0), int(y0), int(x1), int(y1)]


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--original", required=True)
    ap.add_argument("--lineart", required=True)
    ap.add_argument("--annotations", required=True)
    ap.add_argument("--type", choices=["artifact", "creature"], default="artifact")
    ap.add_argument("--out", required=True)
    ap.add_argument("--scale", type=int, default=2, help="渲染超采样倍数")
    args = ap.parse_args()

    ensure_dir(args.out)
    original = imread(args.original)
    lineart = imread(args.lineart)
    if lineart.shape[:2] != original.shape[:2]:
        lineart = cv2.resize(lineart, (original.shape[1], original.shape[0]),
                             interpolation=cv2.INTER_NEAREST)

    data = load_json(args.annotations)
    parts = prepare_parts(data, args.type)
    taxonomy = data["taxonomy"]
    ordered = ordered_parts(parts)
    rows = legend_rows(ordered)
    h, w = original.shape[:2]
    S = max(1, args.scale)

    # 版面：左侧线稿，右侧图例；图例太挤时先缩字，再扩画布高度
    u = max(0.55, float(w) * S / 1500.0)
    margin = int(26 * u)
    gap = int(24 * u)
    title_h = int(104 * u)
    panel_w = int(max(360 * u, 0.30 * w * S))
    img_w, img_h = w * S, h * S
    canvas_w = margin * 2 + img_w + gap + panel_w
    heights = row_heights(ordered, u)
    legend_h = sum(heights) + int(72 * u)
    canvas_h = max(title_h + img_h + margin, title_h + legend_h + margin)
    img_x, img_y = margin, title_h

    base = compose_base(original, lineart, parts, S)
    canvas = np.full((canvas_h, canvas_w, 3), 255, np.uint8)
    canvas[img_y:img_y + img_h, img_x:img_x + img_w] = base
    draw_region_outlines(canvas, parts, w, h, S, img_x, img_y)
    # 画面外描一圈极淡的边框，和右侧图例区分开
    cv2.rectangle(canvas, (img_x - 1, img_y - 1), (img_x + img_w, img_y + img_h),
                  (236, 239, 244), 2)

    img = Image.fromarray(cv2.cvtColor(canvas, cv2.COLOR_BGR2RGB))
    draw = ImageDraw.Draw(img)

    subject = data.get("subject", {})
    type_cn = "生命体" if args.type == "creature" else "人造物"
    title_font = get_font(max(22, int(34 * u)))
    sub_font = get_font(max(12, int(18 * u)))
    draw.text((margin, int(22 * u)), f"{subject.get('name', '主体')} · {type_cn}三级拆解标注",
              font=title_font, fill=(16, 22, 34))
    draw.text((margin, int(66 * u)),
              f"{len(parts)} 个部位｜L1 {taxonomy['L1']} → L2 {taxonomy['L2']} → L3 {taxonomy['L3']}"
              f"｜编号对应右侧图例",
              font=sub_font, fill=(104, 112, 126))

    badges = place_badges(draw, ordered, w, h, S, img_x, img_y, u)

    panel_x = img_x + img_w + gap
    boxes = draw_legend(draw, rows, panel_x, img_y, panel_w, u, taxonomy, w)

    annotated = cv2.cvtColor(np.array(img.convert("RGB")), cv2.COLOR_RGB2BGR)
    imwrite(os.path.join(args.out, "03_annotated_with_legend.png"), annotated)

    for p in parts:
        cx, cy = part_centroid(p, w, h)
        p["centroid"] = [round(cx / w, 4), round(cy / h, 4)]
        p["color_hex"] = family_color(p.get("color_family", "neutral"), min(3, p["level"]))
        p["taxonomy_level"] = taxonomy[f"L{p['level']}"]
        p["callout_no"] = p.get("_no")
    data["parts"] = parts
    save_json(os.path.join(args.out, "annotations.enriched.json"), data)

    export_parts(original, lineart, parts, args.out, w, h)

    # 徽标碰撞统计（碰撞=两个编号圈重叠）
    collisions = 0
    for i in range(len(badges)):
        for j in range(i + 1, len(badges)):
            a, b = badges[i], badges[j]
            if (a["x"] - b["x"]) ** 2 + (a["y"] - b["y"]) ** 2 < (a["r"] + b["r"]) ** 2:
                collisions += 1

    report = {
        "type": args.type,
        "canvas": [int(canvas_w), int(canvas_h)],
        "image_origin": [int(img_x), int(img_y)],
        "scale": S,
        "layout": "numbered callout + hierarchical legend",
        "badges": [{"id": b["part"]["id"], "no": b["part"]["_no"], "x": round(b["x"], 1),
                    "y": round(b["y"], 1), "moved": bool(b["moved"])} for b in badges],
        "label_boxes": [[int(v) for v in b] for b in boxes],
        "collisions": collisions,
        "counts": {f"L{k}": sum(1 for p in parts if p["level"] == k) for k in (1, 2, 3)},
        "pass_collisions": collisions == 0,
        "notes": [],
    }
    save_json(os.path.join(args.out, "annotate_report.json"), report)

    print(f"[OK] 标注图: {os.path.join(args.out, '03_annotated_with_legend.png')}")
    print(f"[INFO] 节点 {len(parts)} 个（L1={report['counts']['L1']} L2={report['counts']['L2']} "
          f"L3={report['counts']['L3']}），徽标碰撞={collisions}")
    if collisions:
        print("[WARN] 仍有徽标碰撞，可缩小徽标或减少同级标注")


if __name__ == "__main__":
    main()