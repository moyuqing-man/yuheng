"""步骤 10a：手机竖版重排（1080×1440，原生分辨率局部图，不放大糊图）。

重做要点：
  1. 版面填满 1080×1440，不再出现半页空白；
  2. 每个 L1 一页：原图 / 线稿并排 → 色彩行 → 功能 → 下级缩略图网格 → 几何；
  3. 封面放标注大图 + 三个统计卡；索引页列出全部 L1 与门禁状态。
"""

from __future__ import annotations

import argparse
import glob
import os
import shutil

import numpy as np
from PIL import Image, ImageDraw

from lib_common import ensure_dir, get_font, hex_to_rgb, load_json, slugify

PAGE = (1080, 1440)
BG = (244, 247, 251)
CARD = (255, 255, 255)
INK = (22, 28, 40)
MUTED = (104, 112, 126)
LINE = (226, 231, 238)
ACCENT = (37, 99, 235)


def find_file(run_dir: str, *rel_paths: str) -> str | None:
    for rel in rel_paths:
        p = os.path.join(run_dir, rel)
        if os.path.exists(p):
            return p
    base = os.path.basename(rel_paths[0])
    hits = glob.glob(os.path.join(run_dir, "**", base), recursive=True)
    return hits[0] if hits else None


def fit(img: Image.Image, max_w: int, max_h: int, upscale: bool = False) -> Image.Image:
    w, h = img.size
    scale = min(max_w / w, max_h / h)
    if scale > 1.0 and not upscale:
        scale = 1.0
    if abs(scale - 1.0) > 1e-3:
        img = img.resize((max(1, int(w * scale)), max(1, int(h * scale))), Image.LANCZOS)
    return img


def trim_white(img: Image.Image, thresh: int = 250) -> Image.Image:
    a = np.array(img.convert("RGB"))
    mask = (a < thresh).any(axis=2)
    ys, xs = np.nonzero(mask)
    if len(xs) == 0:
        return img
    pad = 12
    box = (max(0, int(xs.min()) - pad), max(0, int(ys.min()) - pad),
           min(a.shape[1], int(xs.max()) + pad), min(a.shape[0], int(ys.max()) + pad))
    return img.crop(box)


def wrap(draw: ImageDraw.ImageDraw, text: str, font, width: int) -> list[str]:
    lines, cur = [], ""
    for ch in text:
        if draw.textlength(cur + ch, font=font) <= width:
            cur += ch
        else:
            lines.append(cur)
            cur = ch
    if cur:
        lines.append(cur)
    return lines


def card(draw: ImageDraw.ImageDraw, box, fill=CARD, radius: int = 20, outline=None) -> None:
    draw.rounded_rectangle(box, radius=radius, fill=fill, outline=outline or fill)


def chip(draw: ImageDraw.ImageDraw, x: int, y: int, h: int, color: str) -> None:
    r, g, b = hex_to_rgb(color)
    draw.rounded_rectangle([x, y, x + h, y + h], radius=max(3, h // 4), fill=(r, g, b),
                           outline=(210, 214, 222))


class Pages:
    def __init__(self):
        self.items = []

    def new(self, title: str, subtitle: str) -> tuple[Image.Image, ImageDraw.ImageDraw]:
        img = Image.new("RGB", PAGE, BG)
        d = ImageDraw.Draw(img)
        d.rectangle([0, 0, PAGE[0], 132], fill=(255, 255, 255))
        d.text((48, 36), title, font=get_font(46), fill=INK)
        d.text((48, 92), subtitle, font=get_font(24), fill=MUTED)
        d.line([(0, 132), (PAGE[0], 132)], fill=LINE, width=2)
        self.items.append(img)
        return img, d

    def save(self, out_dir: str) -> list[str]:
        paths = []
        for i, img in enumerate(self.items, 1):
            p = os.path.join(out_dir, f"03b_mobile_p{i}.png")
            img.save(p)
            paths.append(p)
        return paths


def subject_groups(data: dict) -> list[dict]:
    parts = data.get("parts", [])
    by_parent: dict[str, list[dict]] = {}
    for p in parts:
        if p.get("parent"):
            by_parent.setdefault(p["parent"], []).append(p)
    groups = []
    for p in parts:
        if p.get("level") != 1:
            continue
        kids = sorted(by_parent.get(p["id"], []), key=lambda x: str(x["id"]))
        groups.append({"l1": p, "children": kids})
    return groups


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run-dir", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    out_dir = ensure_dir(args.out)
    enriched_path = find_file(args.run_dir, "annotate/annotations.enriched.json", "annotations.json")
    if not enriched_path:
        raise SystemExit("找不到 annotations.enriched.json，请先跑 annotate.py")
    data = load_json(enriched_path)
    groups = subject_groups(data)

    annotated_path = find_file(args.run_dir, "annotate/03_annotated_with_legend.png")
    color_report = find_file(args.run_dir, "color/color_report.json")
    color_map = {}
    if color_report:
        for p in load_json(color_report).get("parts", []):
            color_map[p["id"]] = p
    geo_path = find_file(args.run_dir, "geometry/geometry_params.json")
    geo_map = {}
    if geo_path:
        for g in load_json(geo_path).get("parts", []):
            geo_map[g["id"]] = g

    pages = Pages()
    subject = data.get("subject", {})
    counts = {f"L{k}": sum(1 for p in data.get("parts", []) if p.get("level") == k) for k in (1, 2, 3)}

    # ---------------------------------------------------------------- 封面
    img, d = pages.new("线稿输出 · 结构拆解",
                       f"{subject.get('name', '主体')}　|　L1 {counts['L1']} · L2 {counts['L2']} · L3 {counts['L3']}")
    y = 160
    if annotated_path:
        pic = fit(trim_white(Image.open(annotated_path).convert("RGB")), 992, 900)
        x = (1080 - pic.width) // 2
        card(d, [x - 12, y - 12, x + pic.width + 12, y + pic.height + 12])
        img.paste(pic, (x, y))
        y += pic.height + 34

    # 统计卡
    cards = [("L1 器官/模块", counts["L1"], "#2563EB"), ("L2 结构", counts["L2"], "#0E9F6E"),
             ("L3 几何基元", counts["L3"], "#D97706")]
    cw, gap = 312, 18
    for i, (label, num, col) in enumerate(cards):
        x = 48 + i * (cw + gap)
        card(d, [x, y, x + cw, y + 148], outline=LINE)
        d.text((x + 24, y + 22), label, font=get_font(24), fill=MUTED)
        d.text((x + 24, y + 56), str(num), font=get_font(58), fill=col)
    y += 178

    tips = [
        "编号对应标注大图上的徽标；同色系浅深 = 层级 / 深度",
        "色彩：大部位定色系 → 小部位 → 同色系明度/饱和度差异",
        "几何：L3 给出可直接建模的圆 / 椭圆 / 矩形 / 多边形",
    ]
    for t in tips:
        d.text((48, y), "· " + t, font=get_font(25), fill=INK)
        y += 42

    # 剩余空间用 L1 模块索引填满：横图（封面图较矮）时不再下半页空白
    if y < 1300 and groups:
        d.text((48, y + 12), "模块索引", font=get_font(24), fill=MUTED)
        y += 58
        row_h, per_row = 86, 3
        idx = 0
        while y + row_h <= 1368 and idx < len(groups):
            for col in range(per_row):
                if idx >= len(groups):
                    break
                grp = groups[idx]
                idx += 1
                x = 48 + col * 336
                card(d, [x, y, x + 320, y + row_h - 14], outline=LINE)
                col_hex = color_map.get(grp["l1"]["id"], {}).get("color_hex")
                if col_hex:
                    chip(d, x + 16, y + 16, 32, col_hex)
                d.text((x + 60, y + 10), f"{grp['l1']['id']} {grp['l1'].get('label', '')}",
                       font=get_font(24), fill=INK)
                d.text((x + 60, y + 42), f"下辖 {len(grp['children'])} 个结构",
                       font=get_font(19), fill=MUTED)
            y += row_h

    # ---------------------------------------------------------------- 每个 L1 一页
    for g in groups:
        l1 = g["l1"]
        color = color_map.get(l1["id"], {})
        img, d = pages.new(f"{l1['id']} {l1.get('label', '')}",
                           f"{l1.get('taxonomy_level', 'L1')}　·　下辖 {len(g['children'])} 个下级结构")
        y = 156
        base = f"{slugify(l1['id'])}_{slugify(l1.get('label', 'part'))}"
        orig = find_file(args.run_dir, f"annotate/parts/{base}.png")
        lin = find_file(args.run_dir, f"annotate/parts/{base}_lineart.png")

        # 原图 / 线稿并排
        hero_h = 520
        col_w = 476
        for i, (path, caption) in enumerate(((orig, "原图局部"), (lin, "结构线稿"))):
            x = 48 + i * (col_w + 32)
            card(d, [x, y, x + col_w, y + hero_h + 44], outline=LINE)
            d.text((x + 16, y + 12), caption, font=get_font(20), fill=MUTED)
            if path:
                pic = fit(Image.open(path).convert("RGB"), col_w - 32, hero_h - 20)
                px = x + (col_w - pic.width) // 2
                py = y + 44 + (hero_h - pic.height) // 2
                if caption == "结构线稿":
                    pic = trim_white(pic)
                img.paste(pic, (px, py))
        y += hero_h + 66

        # 色彩行
        if color:
            chip(d, 48, y + 4, 40, color["color_hex"])
            d.text((104, y), f"{color.get('family_cn', '')}（{color.get('family', '')}）",
                   font=get_font(28), fill=INK)
            d.text((104, y + 38), f"{color['color_hex']}　占比 {color['share'] * 100:.0f}%　{color.get('temperature', '')}",
                   font=get_font(22), fill=MUTED)
            delta = l1.get("delta_vs_parent") or ""
            if delta:
                d.text((620, y + 6), f"层级差异：{delta}", font=get_font(20), fill=MUTED)
            y += 78

        # 功能
        if l1.get("function"):
            for line in wrap(d, "功能：" + l1["function"], get_font(25), 980)[:2]:
                d.text((48, y), line, font=get_font(25), fill=INK)
                y += 36
            y += 6

        # 下级缩略图网格（2 列；只有 1–2 个下级时用整行大卡），把剩余版面填满
        rows_available = max(0, (1380 - y - 120) // 180)
        thumbs = g["children"][: 2 * min(3, max(1, rows_available))]
        if thumbs:
            d.text((48, y), "下辖结构", font=get_font(24), fill=MUTED)
            y += 40
            wide = len(thumbs) <= 2
            tw, th = (984, 164) if wide else (486, 148)
            for i, k in enumerate(thumbs):
                if wide:
                    x, yy = 48, y + i * (th + 12)
                else:
                    col, row = i % 2, i // 2
                    x = 48 + col * (tw + 12)
                    yy = y + row * (th + 12)
                card(d, [x, yy, x + tw, yy + th], outline=LINE)
                kbase = f"{slugify(k['id'])}_{slugify(k.get('label', 'part'))}"
                kpath = find_file(args.run_dir, f"annotate/parts/{kbase}.png")
                img_w = 124 if not wide else 150
                if kpath:
                    pic = fit(Image.open(kpath).convert("RGB"), img_w, th - 16)
                    img.paste(pic, (x + 12, yy + (th - pic.height) // 2))
                kc = color_map.get(k["id"], {})
                text_x = x + img_w + 28
                if kc:
                    chip(d, text_x, yy + 22, 22, kc["color_hex"])
                d.text((text_x + 32, yy + 20), f"{k['id']} {k.get('label', '')}", font=get_font(23), fill=INK)
                kg = geo_map.get(k["id"], {})
                meta = []
                if kc:
                    meta.append(kc.get("family_cn", ""))
                if kg.get("primitive"):
                    meta.append(f"几何 {kg['primitive']}")
                if meta:
                    d.text((text_x, yy + 58), " · ".join(meta), font=get_font(19), fill=MUTED)
                if k.get("function"):
                    for line in wrap(d, k["function"], get_font(19), tw - img_w - 60)[:2]:
                        d.text((text_x, yy + 88), line, font=get_font(19), fill=(132, 140, 154))
                        break
            y += (len(thumbs) if wide else (len(thumbs) + 1) // 2) * (th + 12)

        # 调色板（主色簇），填满下半版
        palette = color.get("palette", []) if color else []
        if palette and y < 1220:
            d.text((48, y), "部位调色板", font=get_font(24), fill=MUTED)
            y += 40
            sw = 220
            for i, c in enumerate(palette[:4]):
                x = 48 + i * (sw + 16)
                card(d, [x, y, x + sw, y + 132], outline=LINE)
                r, gg, b = c["rgb"]
                d.rounded_rectangle([x + 14, y + 14, x + 74, y + 74], radius=10, fill=(r, gg, b),
                                    outline=(210, 214, 222))
                d.text((x + 88, y + 18), c["hex"], font=get_font(19), fill=INK)
                d.text((x + 88, y + 46), f"{c['ratio'] * 100:.0f}%", font=get_font(19), fill=MUTED)
                d.text((x + 88, y + 72), c.get("family_cn", ""), font=get_font(18), fill=MUTED)
            y += 152

        # 几何参数
        lg = geo_map.get(l1["id"], {})
        if lg and y < 1330:
            size = lg.get("size") or []
            line = f"L1 几何：{lg.get('primitive', '—')}"
            if size:
                line += f"　尺寸 {size[0]:.0f}×{size[1]:.0f}px"
            if lg.get("angle") is not None:
                line += f"　旋转 {float(lg['angle']):.1f}°"
            d.text((48, y), line, font=get_font(21), fill=ACCENT)
            y += 30

        # 几何摘要
        prims = [geo_map[k["id"]] for k in g["children"] if k["id"] in geo_map]
        if prims and y < 1390:
            txt = "几何：" + "；".join(f"{p['id']}={p['primitive']}" for p in prims[:6])
            for line in wrap(d, txt, get_font(21), 980)[:2]:
                d.text((48, y), line, font=get_font(21), fill=ACCENT)
                y += 28

        d.text((48, 1396), f"{l1['id']} · {l1.get('label', '')}", font=get_font(18), fill=(150, 156, 168))
        d.text((952, 1396), f"{len(pages.items)}", font=get_font(18), fill=(150, 156, 168))

    # ---------------------------------------------------------------- 索引页
    img, d = pages.new("模块索引", "L1 器官/模块 · 色系 · 下级数量 · 主几何")
    y = 168
    for g in groups:
        l1 = g["l1"]
        color = color_map.get(l1["id"], {})
        card(d, [48, y, 1032, y + 92], outline=LINE)
        if color:
            chip(d, 68, y + 26, 40, color["color_hex"])
        d.text((132, y + 18), f"{l1['id']}", font=get_font(22), fill=MUTED)
        d.text((132, y + 42), f"{l1.get('label', '')}", font=get_font(32), fill=INK)
        d.text((520, y + 22), f"{color.get('family_cn', '—')}", font=get_font(22), fill=INK)
        d.text((520, y + 50), f"{color.get('color_hex', '')}", font=get_font(20), fill=MUTED)
        d.text((760, y + 22), f"L2×{len(g['children'])}", font=get_font(22), fill=INK)
        prims = [geo_map[k["id"]].get("primitive", "") for k in g["children"] if k["id"] in geo_map]
        d.text((760, y + 50), "/".join([p for p in prims if p][:2]) or "—", font=get_font(19), fill=MUTED)
        y += 104

    # 门禁状态卡
    y = min(y + 8, 1260)
    gates = []
    for name, rel in (("查证", "verification_check.json"), ("一致性", "verify_report.json")):
        p = find_file(args.run_dir, rel)
        gates.append((name, ("PASS" if load_json(p).get("pass") else "FAIL") if p else "未执行"))
    card(d, [48, y, 1032, y + 108], fill=(238, 244, 255), outline=(210, 224, 250))
    d.text((68, y + 14), "交付门禁", font=get_font(24), fill=INK)
    x = 68
    for name, st in gates:
        col = (14, 130, 92) if st == "PASS" else ((190, 60, 60) if st == "FAIL" else MUTED)
        d.text((x, y + 58), f"{name} {st}", font=get_font(24), fill=col)
        x += 190

    paths = pages.save(out_dir)
    if annotated_path:
        full = os.path.join(out_dir, "03_annotated_with_legend.png")
        shutil.copyfile(annotated_path, full)
        paths.append(full)
    print(f"[OK] 手机竖版 {len(pages.items)} 页 + 大图: {out_dir}")


if __name__ == "__main__":
    main()