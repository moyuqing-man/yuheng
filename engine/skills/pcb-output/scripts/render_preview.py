"""步骤 6：出图审图。把 Gerber 重新画一遍——不是给客户看，是给自己抓"导错了"。

判据：能画出来 + 各层范围合理 + 图片文件真的生成。画不出来通常意味着文件本身有问题。
"""

from __future__ import annotations

import argparse
import re
from pathlib import Path

from pcb_common import classify_layer, parse_gerber, rel, save_json

PALETTE = {
    "top": "#C0392B",
    "bottom": "#1F618D",
    "inner1": "#7D6608",
    "inner2": "#6C3483",
    "inner3": "#117A65",
    "inner4": "#873600",
    "mask_top": "#1E8449",
    "mask_bottom": "#196F3D",
    "silk_top": "#F4F6F7",
    "silk_bottom": "#D5DBDB",
    "paste_top": "#95A5A6",
    "paste_bottom": "#7F8C8D",
    "outline": "#F1C40F",
}
ORDER = ["outline", "top", "inner1", "inner2", "inner3", "inner4", "bottom",
         "mask_top", "mask_bottom", "silk_top", "silk_bottom", "paste_top", "paste_bottom"]


def collect(root: Path):
    files = {}
    for f in sorted(root.rglob("*")):
        if not f.is_file():
            continue
        layer = classify_layer(f.name)
        if layer == "drill":
            continue
        if layer == "unknown":
            m = re.search(r"\.g(\d+)$", f.name.lower())
            if not m:
                continue
            layer = f"inner{m.group(1)}"
        files.setdefault(layer, str(f))
    return files


def svg_for(layers, bounds, width_px=1200):
    min_x, min_y, max_x, max_y = bounds
    w = max(max_x - min_x, 0.001)
    h = max(max_y - min_y, 0.001)
    pad = max(w, h) * 0.04
    vb_w, vb_h = w + pad * 2, h + pad * 2
    scale = width_px / vb_w
    out = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{width_px}" '
           f'height="{round(vb_h * scale)}" viewBox="{min_x - pad:.3f} {min_y - pad:.3f} '
           f'{vb_w:.3f} {vb_h:.3f}">',
           '<rect x="-100000" y="-100000" width="200000" height="200000" fill="#0F1417"/>',
           '<g transform="scale(1,-1)" stroke-linecap="round">']

    for layer in ORDER:
        g = layers.get(layer)
        if not g:
            continue
        color = PALETTE.get(layer, "#AAAAAA")
        opacity = 0.9 if layer in ("top", "bottom", "outline") else 0.55
        out.append(f'<g stroke="{color}" fill="{color}" stroke-opacity="{opacity}" fill-opacity="0.35">')
        for prim in g.primitives:
            if prim["t"] == "line":
                out.append(f'<line x1="{prim["x0"]:.3f}" y1="{prim["y0"]:.3f}" '
                           f'x2="{prim["x1"]:.3f}" y2="{prim["y1"]:.3f}" '
                           f'stroke-width="{max(prim["w"], 0.01):.3f}"/>')
            elif prim["t"] == "flash":
                x, y = prim["x"], prim["y"]
                ap = prim.get("ap") or ("C", [0.2])
                kind, params = ap
                if kind == "C" and params:
                    out.append(f'<circle cx="{x:.3f}" cy="{y:.3f}" r="{params[0] / 2:.3f}"/>')
                elif kind in ("R", "O") and len(params) >= 2:
                    out.append(f'<rect x="{x - params[0] / 2:.3f}" y="{y - params[1] / 2:.3f}" '
                               f'width="{params[0]:.3f}" height="{params[1]:.3f}" rx="{params[1] / 2 if kind == "O" else 0:.3f}"/>')
                elif kind == "P" and params:
                    r = params[0] / 2
                    out.append(f'<circle cx="{x:.3f}" cy="{y:.3f}" r="{r:.3f}"/>')
            elif prim["t"] == "region":
                pts = " ".join(f"{p[0]:.3f},{p[1]:.3f}" for p in prim["pts"])
                out.append(f'<polygon points="{pts}" stroke-width="0.05"/>')
        out.append("</g>")
    out.append("</g></svg>")
    return "\n".join(out)


def png_for(layers, bounds, path: Path, width_px=1200):
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        return None
    min_x, min_y, max_x, max_y = bounds
    w = max(max_x - min_x, 0.001)
    h = max(max_y - min_y, 0.001)
    pad = max(w, h) * 0.04
    scale = width_px / (w + pad * 2)
    height = max(int((h + pad * 2) * scale), 1)
    img = Image.new("RGB", (width_px, height), (15, 20, 23))
    draw = ImageDraw.Draw(img)

    def tx(x):
        return (x - min_x + pad) * scale

    def ty(y):
        return height - (y - min_y + pad) * scale

    for layer in ORDER:
        g = layers.get(layer)
        if not g:
            continue
        color = PALETTE.get(layer, "#AAAAAA")
        lw = max(int(1), int(0.08 * scale))
        for prim in g.primitives:
            if prim["t"] == "line":
                draw.line([tx(prim["x0"]), ty(prim["y0"]), tx(prim["x1"]), ty(prim["y1"])],
                          fill=color, width=max(1, int(prim["w"] * scale)))
            elif prim["t"] == "flash":
                x, y = tx(prim["x"]), ty(prim["y"])
                ap = prim.get("ap") or ("C", [0.2])
                kind, params = ap
                r = (params[0] / 2 * scale) if params else 2
                if kind in ("C", "P"):
                    draw.ellipse([x - r, y - r, x + r, y + r], outline=color, width=lw)
                elif len(params) >= 2:
                    rw, rh = params[0] / 2 * scale, params[1] / 2 * scale
                    draw.rectangle([x - rw, y - rh, x + rw, y + rh], outline=color, width=lw)
            elif prim["t"] == "region":
                pts = [(tx(p[0]), ty(p[1])) for p in prim["pts"]]
                if len(pts) >= 3:
                    draw.polygon(pts, outline=color)
    img.save(path)
    return str(path)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--input", required=True)
    ap.add_argument("--out", required=True, help="预览输出目录")
    ap.add_argument("--width", type=int, default=1200)
    args = ap.parse_args()

    root = Path(args.input).resolve()
    outdir = Path(args.out)
    outdir.mkdir(parents=True, exist_ok=True)

    files = collect(root)
    parsed = {}
    for layer, path in files.items():
        parsed[layer] = parse_gerber(path)

    boxes = [(g.min_x, g.min_y, g.max_x, g.max_y) for g in parsed.values()
             if g.min_x is not None and g.max_x is not None]
    if not boxes:
        save_json(outdir / "render.json", {"stage": "render", "pass": False,
                                           "error": "没有可渲染的几何"})
        raise SystemExit(1)

    bounds = (min(b[0] for b in boxes), min(b[1] for b in boxes),
              max(b[2] for b in boxes), max(b[3] for b in boxes))

    artifacts = []
    composite = outdir / "composite.svg"
    composite.write_text(svg_for(parsed, bounds, args.width), encoding="utf-8")
    artifacts.append(str(composite))

    for layer, g in parsed.items():
        if not g.primitives:
            continue
        p = outdir / f"layer_{layer}.svg"
        p.write_text(svg_for({layer: g}, bounds, args.width), encoding="utf-8")
        artifacts.append(str(p))

    png = png_for(parsed, bounds, outdir / "composite.png", args.width)
    if png:
        artifacts.append(png)

    report = {
        "stage": "render",
        "input": str(root),
        "bounds_mm": {"x": round(bounds[0], 3), "y": round(bounds[1], 3),
                      "w": round(bounds[2] - bounds[0], 3), "h": round(bounds[3] - bounds[1], 3)},
        "layers_rendered": sorted(parsed.keys()),
        "artifacts": artifacts,
        "pass": composite.exists() and composite.stat().st_size > 200,
        "note": "渲染成功只说明文件自洽，不代表电气正确；仍需人工看图确认极性/丝印/板框。",
    }
    save_json(outdir / "render.json", report)
    print(json_out(report))
    raise SystemExit(0 if report["pass"] else 1)


def json_out(report):
    import json
    return json.dumps({k: report[k] for k in ("stage", "pass", "layers_rendered", "artifacts")},
                      ensure_ascii=False, indent=2)


if __name__ == "__main__":
    main()