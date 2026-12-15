"""生产图纸：带尺寸上下偏差、形位公差框、基准符号与标题栏的 2D 图（SVG / PDF / DXF）。

为什么不只给 STEP：
  车间编程与首件检验看的是 2D 图：哪一维是 ±0.05、哪个面是基准 A、孔位是 ⌀0.10 还是 ⌀0.40。
  STEP 负责几何与产品属性（公差以 PROPERTY_DEFINITION 随文件走），2D 图负责可检验的标注，
  两者同读一份 mfg_spec.py 的公差表，数字不会各说各话。

输出：
  drawings/<part>_drawing.svg / .pdf / .dxf
  drawings/tolerance_matrix.json + docs/TOLERANCE.md
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

import mfg_spec
import part_geom

SHEET_W, SHEET_H = 420.0, 297.0
MONO = "Consolas, 'Courier New', monospace"
EDGE_CANDIDATES = [
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
]


def find_browser() -> str:
    for p in EDGE_CANDIDATES:
        if os.path.exists(p):
            return p
    return shutil.which("msedge") or shutil.which("chrome") or ""


def fmt_mm(v: float) -> str:
    return f"{v:.2f}".rstrip("0").rstrip(".")


def tol_text(d: dict) -> str:
    up, lo = d["plus"], d["minus"]
    if abs(up) < 1e-9 and abs(lo) < 1e-9:
        return fmt_mm(d["nominal"])
    if abs(up + lo) < 1e-9:
        return f'{fmt_mm(d["nominal"])} ±{fmt_mm(up)}'
    return f'{fmt_mm(d["nominal"])} {up:+.3f}/{lo:+.3f}'


def fcf_cells(g: dict) -> list:
    """形位公差框：用中文类型名代替 ⌖/⏥ 等符号，避免 PDF 里缺字形显示成方框。"""
    cells = [g["type"], fmt_mm(g["value"])]
    if g.get("datum"):
        cells += g["datum"].split("|")
    return cells


def scale_label(s: float) -> str:
    return f"{s:g}:1" if s >= 1 else f"1:{1 / s:g}"


def pick_scale(L: float, W: float) -> float:
    """按 GB/T 14690 优先比例取 2:1 / 1:1 / 1:2，标题栏写的就是图上的真实比例。"""
    for s in (2.0, 1.0, 0.5):
        if L * s <= 230.0 and W * s <= 120.0:
            return s
    return 0.25


def render_svg(part: dict, dims, tol: dict, geo_features: dict, mass_g: float) -> str:
    L, W, T = [float(x) for x in dims]
    s = pick_scale(L, W)
    rows = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{SHEET_W}mm" '
            f'height="{SHEET_H}mm" viewBox="0 0 {SHEET_W} {SHEET_H}">',
            '<rect width="100%" height="100%" fill="#ffffff"/>',
            '<g font-family="%s" fill="#111" stroke="#111" stroke-width="0.25">' % MONO]
    # 图框 + 分区刻度
    rows.append(f'<rect x="8" y="8" width="{SHEET_W-16}" height="{SHEET_H-16}" fill="none" stroke-width="0.6"/>')
    for k in range(1, 8):
        x = 8 + (SHEET_W - 16) * k / 8
        rows.append(f'<line x1="{x:.1f}" y1="8" x2="{x:.1f}" y2="13" />')
        rows.append(f'<line x1="{x:.1f}" y1="{SHEET_H-13}" x2="{x:.1f}" y2="{SHEET_H-8}" />')
    for k in range(1, 6):
        y = 8 + (SHEET_H - 16) * k / 6
        rows.append(f'<line x1="8" y1="{y:.1f}" x2="13" y2="{y:.1f}" />')
        rows.append(f'<line x1="{SHEET_W-13}" y1="{y:.1f}" x2="{SHEET_W-8}" y2="{y:.1f}" />')

    def text(x, y, t, size=3.0, anchor="start", weight="normal"):
        rows.append(f'<text x="{x:.2f}" y="{y:.2f}" font-size="{size}" '
                    f'text-anchor="{anchor}" font-weight="{weight}" stroke="none">{t}</text>')

    def line(x1, y1, x2, y2, dash=""):
        d = f' stroke-dasharray="{dash}"' if dash else ""
        rows.append(f'<line x1="{x1:.2f}" y1="{y1:.2f}" x2="{x2:.2f}" y2="{y2:.2f}"{d}/>')

    def rect(x, y, w, h, dash=""):
        d = f' stroke-dasharray="{dash}"' if dash else ""
        rows.append(f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{h:.2f}" fill="none"{d}/>')

    # 俯视（L×W）
    ox, oy = 34.0, 40.0
    tw, th = L * s, W * s
    rect(ox, oy, tw, th, "")
    # 真实孔位（比例换算）
    for h in geo_features.get("holes", []):
        cx = ox + tw / 2.0 + float(h["cx"]) * s
        cy = oy + th / 2.0 - float(h["cy"]) * s
        r = max(float(h["d"]) / 2.0 * s, 0.7)
        rows.append(f'<circle cx="{cx:.2f}" cy="{cy:.2f}" r="{r:.2f}" fill="none"/>')
    for sl in geo_features.get("slots", []):
        cx = ox + tw / 2.0 + float(sl["cx"]) * s
        cy = oy + th / 2.0 - float(sl["cy"]) * s
        rect(cx - float(sl["w"]) / 2 * s, cy - float(sl["h"]) / 2 * s,
             float(sl["w"]) * s, float(sl["h"]) * s)
    # 中心线
    line(ox, oy + th / 2, ox + tw, oy + th / 2, "8 2 1.5 2")
    line(ox + tw / 2, oy, ox + tw / 2, oy + th, "8 2 1.5 2")

    # 尺寸 L（上方）与 W（右侧）
    line(ox, oy - 8, ox + tw, oy - 8)
    for x in (ox, ox + tw):
        line(x, oy - 10, x, oy - 6)
    text((ox + ox + tw) / 2, oy - 10.5, f'L {tol_text(tol["dims"][0])}', 3.4, "middle")
    line(ox + tw + 10, oy, ox + tw + 10, oy + th)
    line(ox + tw + 8, oy, ox + tw + 12, oy)
    line(ox + tw + 8, oy + th, ox + tw + 12, oy + th)
    rows.append(f'<text x="{ox + tw + 12:.2f}" y="{oy + th / 2:.2f}" font-size="3.4" '
                f'stroke="none" transform="rotate(90 {ox + tw + 12:.2f} {oy + th / 2:.2f})" '
                f'text-anchor="middle">W {tol_text(tol["dims"][1])}</text>')

    # 主视（L×T）
    fy = oy + th + 26
    fh = max(T * s, 4.0)
    rect(ox, fy, tw, fh)
    line(ox, fy + fh + 8, ox + tw, fy + fh + 8)
    for x in (ox, ox + tw):
        line(x, fy + fh + 6, x, fy + fh + 10)
    text(ox + tw / 2, fy + fh + 11.5, f'T {tol_text(tol["dims"][2])}', 3.4, "middle")

    # 左视（W×T）
    lx = ox + tw + 34
    rect(lx, fy, th, fh)
    text(lx + th / 2, fy + fh + 6, "左视", 2.8, "middle")
    text(ox + tw / 2, oy + th + 6, "俯视", 2.8, "middle")

    # 基准符号 A（底面）/ B（左侧面）/ C（前端面）
    def datum(x, y, letter):
        rows.append(f'<rect x="{x:.2f}" y="{y:.2f}" width="6" height="6" fill="#fff"/>')
        text(x + 3, y + 4.3, letter, 3.6, "middle", "bold")
        rows.append(f'<line x1="{x+3:.2f}" y1="{y+6:.2f}" x2="{x+3:.2f}" y2="{y+9:.2f}"/>')
        rows.append(f'<path d="M{x+1.6:.2f} {y+9:.2f} L{x+4.4:.2f} {y+9:.2f} L{x+3:.2f} {y+11:.2f} Z" fill="#111"/>')

    datum(ox + tw / 2 - 3, fy + fh + 16, "A")
    datum(ox - 12, oy + th / 2 - 3, "B")
    datum(ox + tw + 16, oy + th / 2 + 16, "C")

    # 孔标注 + 形位公差框
    holes = geo_features.get("holes", [])
    hx, hy = ox + tw + 26, oy + 12
    if holes:
        d0 = float(holes[0]["d"])
        up = next((d["plus"] for d in tol["dims"] if d["id"] == "H1"), 0.0)
        txt = f'{len(holes)}×φ{d0:g} {"H8" if up > 0 else ""}{f"({up:+.3f}/0)" if up else ""} 通孔'
        text(hx, hy, txt, 3.0)
        g4 = next((g for g in tol["gdt"] if g["id"] == "G4"), None)
        if g4:
            cells = fcf_cells(g4)
            x = hx
            for c in cells:
                w = 7.0 if c in ("⌖", "⏥", "∥", "⊥") else max(9.0, 4.2 * len(c))
                rect(x, hy + 3, w, 7)
                text(x + w / 2, hy + 8, c, 3.2, "middle")
                x += w
            rows.append(f'<path d="M{hx:.2f} {hy+3:.2f} L{hx-14:.2f} {hy-2:.2f}" fill="none"/>')
            rows.append(f'<circle cx="{hx-14:.2f}" cy="{hy-2:.2f}" r="0.8" fill="#111"/>')

    # 批注（左侧）
    notes = list(tol.get("notes") or [])
    ny = fy + fh + 26
    text(14, ny, "技术要求", 4.0, "start", "bold")
    for i, n in enumerate(notes[:8], start=1):
        text(14, ny + 6 * i, f"{i}. {n}", 2.7)

    # 标题栏
    bx, by = SHEET_W - 8 - 186, SHEET_H - 8 - 44
    rows.append(f'<rect x="{bx}" y="{by}" width="186" height="44" fill="none" stroke-width="0.5"/>')
    for dy in (11, 22, 33):
        line(bx, by + dy, bx + 186, by + dy)
    for dx in (46, 96, 136):
        line(bx + dx, by, bx + dx, by + 33)
    text(bx + 2, by + 4.5, tol.get("part_number") or part["part"], 4.2, "start", "bold")
    text(bx + 2, by + 9, f'版本 v1 · 张 1/1', 2.8)
    text(bx + 48, by + 4.5, "名称", 2.5)
    text(bx + 48, by + 9, tol.get("label") or part["label"], 3.4)
    text(bx + 98, by + 4.5, "材料/工艺", 2.5)
    text(bx + 98, by + 9, f'{part.get("material", "")} / {tol.get("process", "")}', 2.7)
    text(bx + 138, by + 4.5, "质量", 2.5)
    text(bx + 138, by + 9, f"{mass_g:.1f} g", 3.2)
    # 标题栏（单元格宽度有限：长串只取主值，全文见技术要求与 TOLERANCE.md）
    gt_short = str(tol.get("general_tolerance") or "").split("（")[0]
    sf_short = str(tol.get("surface") or "").split("（")[0]
    text(bx + 2, by + 15, f'未注公差 {gt_short}', 2.5)
    text(bx + 48, by + 15, f'表面 {sf_short}', 2.5)
    text(bx + 2, by + 20.5, '基准 A/B/C = 底面/左侧/前端', 2.5)
    text(bx + 138, by + 15, f"比例 {scale_label(s)}", 2.9)
    text(bx + 2, by + 26, f'检验 {tol.get("inspection")}', 2.9)
    text(bx + 2, by + 31, "设计：ATLAS4（自动生成）", 2.7)
    text(bx + 138, by + 26, now_iso()[:10], 2.9)
    # 版本记录
    line(bx, by + 36.5, bx + 186, by + 36.5)
    text(bx + 2, by + 39.5, "v1", 2.9)
    text(bx + 14, by + 39.5, "曲面圆角（圆柱/圆环面）+ 公差联动 + FreeCAD 回读校验", 2.7)
    text(bx + 169, by + 39.5, now_iso()[:10], 2.5)

    text(14, 21, f'{part.get("label", "")} · {part["part"]} · 生产图（mm，第三角投影）', 5.0, "start", "bold")
    text(14, 24.6, f'产品链自动生成：几何 = STEP（真曲面圆角），标注 = mfg_spec 公差表；'
                   f'改版本必须同步改 STEP 与 2D 图', 2.4)
    rows.append('</g></svg>')
    return "\n".join(rows)


def svg_to_pdf(svg_text: str, out_pdf: str, browser: str) -> dict:
    if not browser:
        return {"ok": False, "reason": "no browser"}
    tmp = tempfile.mkdtemp(prefix="pc_dwg_")
    svg_path = os.path.join(tmp, "sheet.svg")
    html_path = os.path.join(tmp, "sheet.html")
    with open(svg_path, "w", encoding="utf-8") as f:
        f.write(svg_text)
    with open(html_path, "w", encoding="utf-8") as f:
        f.write('<!doctype html><html><head><meta charset="utf-8"><style>'
                '@page{size:420mm 297mm;margin:0}html,body{margin:0;padding:0;'
                'width:420mm;height:297mm;overflow:hidden}svg{display:block}'
                '</style></head><body>' + svg_text + '</body></html>')
    proc = subprocess.run([browser, "--headless=new", "--disable-gpu", "--no-sandbox",
                           "--no-first-run", "--disable-extensions",
                           f"--user-data-dir={os.path.join(tmp, 'profile')}",
                           "--no-pdf-header-footer",
                           f"--print-to-pdf={out_pdf}", "file:///" + html_path.replace("\\", "/")],
                          capture_output=True, text=True, timeout=180)
    ok = os.path.exists(out_pdf) and os.path.getsize(out_pdf) > 2000
    return {"ok": ok, "size": os.path.getsize(out_pdf) if ok else 0,
            "exit": proc.returncode}


def dxf_text(dims, features, tol) -> str:
    L, W, T = [float(x) for x in dims]
    out = ["0", "SECTION", "2", "HEADER", "0", "ENDSEC", "0", "SECTION", "2", "ENTITIES"]

    def line(x1, y1, x2, y2, layer="OUTLINE"):
        out.extend(["0", "LINE", "8", layer, "10", f"{x1:.4f}", "20", f"{y1:.4f}",
                    "11", f"{x2:.4f}", "21", f"{y2:.4f}"])

    def circle(cx, cy, r, layer="HOLES"):
        out.extend(["0", "CIRCLE", "8", layer, "10", f"{cx:.4f}", "20", f"{cy:.4f}",
                    "40", f"{r:.4f}"])

    def text(x, y, h, t, layer="TEXT"):
        t = str(t).replace("φ", "%%c").replace("±", "%%p")
        out.extend(["0", "TEXT", "8", layer, "10", f"{x:.4f}", "20", f"{y:.4f}",
                    "40", f"{h:.3f}", "1", t])

    # 俯视外框 + 孔
    line(0, 0, L, 0)
    line(L, 0, L, W)
    line(L, W, 0, W)
    line(0, W, 0, 0)
    for h in features.get("holes", []):
        circle(L / 2 + h["cx"], W / 2 + h["cy"], h["d"] / 2.0)
    for sl in features.get("slots", []):
        x0 = L / 2 + sl["cx"] - sl["w"] / 2
        y0 = W / 2 + sl["cy"] - sl["h"] / 2
        line(x0, y0, x0 + sl["w"], y0)
        line(x0 + sl["w"], y0, x0 + sl["w"], y0 + sl["h"])
        line(x0 + sl["w"], y0 + sl["h"], x0, y0 + sl["h"])
        line(x0, y0 + sl["h"], x0, y0)
    # 尺寸文字（DXF 只用注释文字，尺寸线由 CAM 端按需生成）
    text(0, -6, 3.5, f'L {tol_text(tol["dims"][0])}')
    text(L + 4, W / 2, 3.5, f'W {tol_text(tol["dims"][1])}')
    text(0, -12, 3.0, f'T {tol_text(tol["dims"][2])}  未注公差 {tol["general_tolerance"]}')
    if features.get("holes"):
        d0 = features["holes"][0]["d"]
        text(0, -17, 3.0, f'{len(features["holes"])}x HOLE D{d0:g} POS 0.10 A B C')
    out.extend(["0", "ENDSEC", "0", "EOF"])
    return "\n".join(out)


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="生产图纸（SVG/PDF/DXF + 公差表）")
    ap.add_argument("--split", required=True)
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--cad-report", default="")
    ap.add_argument("--out", required=True, help="drawings 目录")
    ap.add_argument("--docs", default="", help="TOLERANCE.md 输出目录")
    args = ap.parse_args()

    split = load_json(args.split)
    nominal = load_json(args.nominal)
    nom_idx = {p["part"]: p for p in nominal.get("parts", [])}
    cad = load_json(args.cad_report) if args.cad_report and os.path.exists(args.cad_report) else {}
    cad_idx = {p["part"]: p for p in cad.get("parts", []) if p.get("tolerance")}
    out = ensure_dir(os.path.abspath(args.out))
    browser = find_browser()
    rows, pdf_ok = [], 0
    for part in split["engineering"]:
        pid = part["part"]
        dims = [float(x) for x in part["dims_mm"]]
        fs = part_geom.feature_spec(pid, dims, part.get("process", ""))
        tol = (cad_idx.get(pid) or {}).get("tolerance") or mfg_spec.tolerance_table(
            pid, part["process"], dims, fs, part.get("spec_node", ""), part.get("label", ""))
        nom = nom_idx.get(pid) or {}
        mass = float(nom.get("mass_g") or 0.0)
        svg = render_svg(part, dims, tol, fs, mass)
        svg_path = os.path.join(out, f"{pid}_drawing.svg")
        with open(svg_path, "w", encoding="utf-8") as f:
            f.write(svg)
        pdf_path = os.path.join(out, f"{pid}_drawing.pdf")
        pr = svg_to_pdf(svg, pdf_path, browser)
        pdf_ok += 1 if pr["ok"] else 0
        dxf_path = os.path.join(out, f"{pid}_drawing.dxf")
        with open(dxf_path, "w", encoding="utf-8", newline="\n") as f:
            f.write(dxf_text(dims, fs, tol))
        rows.append({"part": pid, "drawing_svg": os.path.basename(svg_path),
                     "drawing_pdf": os.path.basename(pdf_path) if pr["ok"] else None,
                     "drawing_dxf": os.path.basename(dxf_path),
                     "pdf_bytes": pr.get("size"), "tolerance": tol})

    matrix = {"schema": "productchain/tolerance-matrix@1", "generated_at": now_iso(),
              "source": "mfg_spec.py（IT8/IT13、H8、位置度 A|B|C）",
              "browser": browser, "pdf_ok": pdf_ok, "parts": rows}
    save_json(os.path.join(out, "tolerance_matrix.json"), matrix)

    if args.docs:
        ensure_dir(args.docs)
        md = ["# 公差与检验要求（随 STEP + 2D 图交付）", "",
              "每件公差表由 `mfg_spec.py` 生成；STEP 内以 `PROPERTY_DEFINITION` 承载，"
              "2D 图（PDF/DXF）按同一份表标注。改公差必须同时改 STEP 与 2D 图（同版本）。", "",
              "| 件 | 尺寸公差 | 形位公差 | 表面 | 未注公差 |", "|---|---|---|---|---|"]
        for r in rows:
            t = r["tolerance"]
            dims_txt = "；".join(f'{d["feature"]} {tol_text(d)}' for d in t["dims"][:3])
            gdt_txt = "；".join(f'{g["type"]} {g["value"]}{("(" + g["datum"] + ")") if g["datum"] else ""}'
                               for g in t["gdt"])
            md.append(f'| {r["part"]} | {dims_txt} | {gdt_txt} | {t["surface"]} | '
                      f'{t["general_tolerance"]} |')
        md += ["", "## 口径", "",
               "- CNC 铝件：线性 ±0.05（IT8）、孔 H8、孔位 ⌀0.10|A|B|C、平面度 0.05、Ra 1.6；",
               "- SLS PA12：线性 ±0.30（IT13）、孔 +0.20/0、孔位 ⌀0.40|A|B|C、平面度 0.30；",
               "- 基准：A = 安装底面，B = 左侧定位面，C = 前端面；",
               "- 未做 AP242 语义 PMI（需要基准+标注+关联整套实体），公差以 STEP 产品属性 + 2D 图双落；",
               "- 孔位仍是设计假设，投产前按实物机架配作或改用长圆槽（见 nominal.json 的 hole_audit）。", ""]
        with open(os.path.join(args.docs, "TOLERANCE.md"), "w", encoding="utf-8") as f:
            f.write("\n".join(md))

    print(json.dumps({"drawings": len(rows), "pdf": pdf_ok, "browser": bool(browser),
                      "out": out}, ensure_ascii=False, indent=2))
    return 0 if len(rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())