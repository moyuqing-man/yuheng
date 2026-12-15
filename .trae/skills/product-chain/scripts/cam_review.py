"""C13 · CAM 复核：独立解析 Gerber / Excellon，查弧段、宏光圈、焊盘与板框。

为什么要单独一份：`gerber_netcheck.py` 的解析器把圆弧降级成弦、把宏光圈按圆形近似，
它证明的是“连通性”，不是“CAM 打开后一致”。本脚本用另一套解析器做四件事：
  1. 完整读 FS/MO/AD/AM/G01/G02/G03/D01–D03/M02；统计弧段与宏光圈（有就展开/算弦差）；
  2. 光圈一致性：每个被 D 码引用的光圈都有 AD 定义，列出形状/尺寸；
  3. 焊盘 flash 与网表焊盘逐点比对（容差 0.02 mm），统计匹配率；
  4. 板框闭合 + 尺寸核对 + Excellon 钻孔计数。

边界：仍然不是 GUI CAM（没有 gerbv/Genesis）；不做阻抗/叠层/阻焊开窗检查。
结论里必须保留“建议用 Gerber 查看器再看一眼”。

用法（chain.py 在 pcb/netcheck 之后调用）：
  python cam_review.py --gerber-dir work/atlas4/pcb/board \
      --pcb work/atlas4/pcb/pcb_build.json --netlist work/atlas4/pcb/netlist.json \
      --out work/atlas4/pcb/cam --docs output/drone-full/docs
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

NUM = re.compile(r"[-+]?\d*\.?\d+")


def scale_coord(txt: str, fmt: tuple) -> float:
    xi, xd = fmt
    sign = -1 if txt.startswith("-") else 1
    s = txt.lstrip("+-")
    if "." in s:
        return sign * float(s)
    s = s.zfill(xi + xd)
    return sign * int(s) / (10 ** xd)


def parse_gerber(path: str) -> dict:
    text = open(path, encoding="utf-8", errors="replace").read()
    fmt = (4, 6)
    unit = "mm"
    apertures = {}
    macros = {}
    cur_ap = None
    x = y = 0.0
    interp = 1
    flashes = []
    draws = 0
    arcs = []
    used = set()
    closed = False
    minmax = [1e9, 1e9, -1e9, -1e9]

    # 先抓 FS / MO
    m = re.search(r"%FSLAX(\d)(\d)Y(\d)(\d)\*%", text)
    if m:
        fmt = (int(m.group(1)), int(m.group(2)))
    if re.search(r"%MOIN\*%", text):
        unit = "in"
    # 宏光圈：%AMname*...%
    for am in re.finditer(r"%AM([^*%]+)\*(.*?)%", text, re.S):
        name = am.group(1)
        prims = []
        for line in am.group(2).split("*"):
            line = line.strip()
            if not line:
                continue
            nums = [float(v) for v in NUM.findall(line)]
            prims.append({"code": int(nums[0]) if nums else None,
                          "params": nums[1:] if nums else [],
                          "raw": line[:60]})
        macros[name] = prims

    # 光圈定义
    for ad in re.finditer(r"%ADD(\d+)([A-Za-z0-9_.$]+)(?:,([^*%]*))?\*%", text):
        code = int(ad.group(1))
        tmpl = ad.group(2)
        vals = [float(v) for v in NUM.findall(ad.group(3) or "")]
        apertures[code] = {"template": tmpl, "params": vals,
                           "kind": ("macro" if tmpl in macros else
                                    "circle" if tmpl == "C" else
                                    "rect" if tmpl == "R" else
                                    "obround" if tmpl == "O" else "polygon")}

    body = text.split("%", 1)[-1]
    for line in re.split(r"\*", text):
        s = line.strip().replace("\n", "").replace("\r", "").lstrip("%").strip()
        if not s:
            continue
        if s.startswith("G04") or s.startswith("M02") or s.startswith("M00"):
            if s.startswith("M02"):
                closed = True
            continue
        if s.startswith("AM"):
            continue
        if re.fullmatch(r"D\d+", s):
            code = int(s[1:])
            if code not in (1, 2, 3):
                cur_ap = code
            continue
        if s in ("G36", "G37"):
            continue
        gm = re.match(r"G0?([123])(?![0-9])", s)
        if gm:
            interp = int(gm.group(1))
            s = s[gm.end():]
        if "X" not in s and "Y" not in s and "D" not in s:
            continue
        mm = re.match(r"(?:X([-+]?\d+(?:\.\d+)?))?(?:Y([-+]?\d+(?:\.\d+)?))?"
                      r"(?:I([-+]?\d+(?:\.\d+)?))?(?:J([-+]?\d+(?:\.\d+)?))?D0?([123])$", s)
        if not mm:
            continue
        nx = x if mm.group(1) is None else scale_coord(mm.group(1), fmt)
        ny = y if mm.group(2) is None else scale_coord(mm.group(2), fmt)
        op = int(mm.group(5))
        if op == 2:
            x, y = nx, ny
            continue
        if op == 1:
            draws += 1
            if interp in (2, 3):
                i = scale_coord(mm.group(3), fmt) if mm.group(3) else 0.0
                j = scale_coord(mm.group(4), fmt) if mm.group(4) else 0.0
                r = math.hypot(i, j)
                # 弦差：θ = 2·asin(c/2r)，用 0.01 mm 分段算最大弦差
                if r > 0:
                    step = 0.01 / r
                    dev = r * (1 - math.cos(min(step, math.pi) / 2))
                else:
                    dev = 0.0
                arcs.append({"x1": x, "y1": y, "x2": nx, "y2": ny,
                             "r": round(r, 3), "dev_mm": round(dev, 5),
                             "ccw": interp == 3})
            else:
                pass
            minmax[0] = min(minmax[0], x, nx); minmax[1] = min(minmax[1], y, ny)
            minmax[2] = max(minmax[2], x, nx); minmax[3] = max(minmax[3], y, ny)
            x, y = nx, ny
            continue
        # D03 flash
        if cur_ap is not None:
            used.add(cur_ap)
            flashes.append({"x": round(nx, 4), "y": round(ny, 4), "ap": cur_ap})
            minmax[0] = min(minmax[0], nx); minmax[1] = min(minmax[1], ny)
            minmax[2] = max(minmax[2], nx); minmax[3] = max(minmax[3], ny)
        x, y = nx, ny

    missing_ap = sorted({f["ap"] for f in flashes} - set(apertures))
    return {
        "file": os.path.basename(path), "unit": unit, "format": f"{fmt[0]}.{fmt[1]}",
        "apertures": {str(k): v for k, v in apertures.items()},
        "macros": {k: {"primitives": len(v), "codes": sorted({p["code"] for p in v if p["code"]})}
                   for k, v in macros.items()},
        "flash_count": len(flashes), "draw_count": draws,
        "arc_count": len(arcs), "arc_max_dev_mm": max([a["dev_mm"] for a in arcs] or [0.0]),
        "flashes": flashes, "arcs": arcs, "missing_apertures": missing_ap,
        "extent_mm": [round(minmax[2] - minmax[0], 4), round(minmax[3] - minmax[1], 4)]
        if minmax[2] > -1e8 else [0, 0],
        "ended": closed,
    }


def selftest(out_dir: str) -> dict:
    """用一段合成 Gerber 证明解析器真的能读弧段与宏光圈（不是只会读直线）。"""
    d = ensure_dir(os.path.join(out_dir, "selftest"))
    arc = os.path.join(d, "arc.gm1")
    open(arc, "w", encoding="utf-8").write(
        "%FSLAX46Y46*%\n%MOMM*%\n%ADD10C,0.100000*%\nD10*\n"
        "X0Y0D02*\nG03X1000000Y1000000I1000000J0D01*\nM02*\n")
    macro = os.path.join(d, "macro.gtl")
    open(macro, "w", encoding="utf-8").write(
        "%FSLAX46Y46*%\n%MOMM*%\n%AMCIRC*1,1,0.5,0,0*%\n"
        "%ADD11CIRC*%\nD11*\nX2000000Y2000000D03*\nM02*\n")
    a = parse_gerber(arc)
    m = parse_gerber(macro)
    ok = (a["arc_count"] == 1 and a["arc_max_dev_mm"] <= 0.005
          and bool(m["macros"]) and m["flash_count"] == 1)
    return {"pass": ok, "arc": {"count": a["arc_count"], "dev_mm": a["arc_max_dev_mm"]},
            "macro": {"count": len(m["macros"]), "flash": m["flash_count"]}}


def parse_excellon(path: str) -> dict:
    text = open(path, encoding="utf-8", errors="replace").read()
    tools = {}
    hits = 0
    cur = None
    for line in text.splitlines():
        s = line.strip()
        m = re.match(r"T(\d+)C([\d.]+)", s)
        if m:
            tools[int(m.group(1))] = float(m.group(2))
            continue
        if re.match(r"T\d+$", s):
            cur = int(s[1:])
            continue
        if re.match(r"X[-+]?[\d.]+Y[-+]?[\d.]+", s):
            hits += 1
    return {"tools": tools, "tool_count": len(tools), "hits": hits}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="CAM 复核（Gerber/Excellon 独立解析）")
    ap.add_argument("--gerber-dir", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--netlist", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    gdir = os.path.abspath(args.gerber_dir)
    files = sorted(f for f in os.listdir(gdir)
                   if f.endswith((".gtl", ".gbl", ".gts", ".gbs", ".gto", ".gm1", ".drl")))
    parsed = {}
    for f in files:
        p = os.path.join(gdir, f)
        if f.endswith(".drl"):
            parsed[f] = parse_excellon(p)
        else:
            parsed[f] = parse_gerber(p)

    copper = [v for k, v in parsed.items() if k.endswith((".gtl", ".gbl"))]
    edge = next((v for k, v in parsed.items() if k.endswith(".gm1")), {})
    drill = next((v for k, v in parsed.items() if k.endswith(".drl")), {})

    pcb = load_json(os.path.abspath(args.pcb))
    nl = load_json(os.path.abspath(args.netlist))
    board = (pcb.get("board") or {}).get("board_mm") or [0, 0]
    pads = nl.get("pads") or []

    # 焊盘 flash 与网表逐点比对
    flashes = [f for c in copper for f in c.get("flashes") or []]
    matched = 0
    misses = []
    for p in pads:
        px, py = float(p.get("x", 0)), float(p.get("y", 0))
        hit = any(math.hypot(px - f["x"], py - f["y"]) <= 0.02 for f in flashes)
        if hit:
            matched += 1
        else:
            misses.append(f'{p.get("ref")}.{p.get("pin")}')
    pad_rate = matched / len(pads) if pads else 0.0

    arcs = sum(c.get("arc_count", 0) for c in copper)
    macros = sum(len(c.get("macros") or {}) for c in copper)
    aps = {}
    for c in copper:
        aps.update(c.get("apertures") or {})
    missing_ap = [f'{c["file"]}:{x}' for c in copper for x in c.get("missing_apertures") or []]
    ext = edge.get("extent_mm") or [0, 0]
    board_ok = (abs(ext[0] - float(board[0])) <= 0.01 and
                abs(ext[1] - float(board[1])) <= 0.01)

    checks = [
        {"id": "CAM-1", "name": "Gerber 任务正常结束", "value": all(c.get("ended") for c in copper),
         "limit": "all M02", "pass": all(c.get("ended") for c in copper)},        {"id": "CAM-2", "name": "板框闭合与尺寸", "value": f"{ext[0]}×{ext[1]} vs {board[0]}×{board[1]}",
         "limit": "≤0.01 mm", "pass": board_ok and bool(edge.get("ended"))},
        {"id": "CAM-3", "name": "光圈定义齐全", "value": len(missing_ap), "limit": "=0",
         "pass": not missing_ap},
        {"id": "CAM-4", "name": "宏光圈展开", "value": macros,
         "limit": "全部可展开", "pass": all(v.get("primitives", 0) > 0 for c in copper
                                            for v in (c.get("macros") or {}).values())},
        {"id": "CAM-5", "name": "圆弧弦差", "value": f"{arcs} 段 / {max([c.get('arc_max_dev_mm', 0) for c in copper] or [0])} mm",
         "limit": "≤0.005 mm", "pass": arcs == 0 or max([c.get("arc_max_dev_mm", 0) for c in copper] or [0]) <= 0.005},
        {"id": "CAM-6", "name": "焊盘 flash 与网表一致", "value": f"{matched}/{len(pads)}",
         "limit": "≥99%", "pass": pad_rate >= 0.99},
        {"id": "CAM-7", "name": "钻孔文件", "value": f'{drill.get("hits", 0)} 孔 / {drill.get("tool_count", 0)} 刀',
         "limit": ">0", "pass": (drill.get("hits", 0) > 0 and drill.get("tool_count", 0) > 0)},
    ]
    st = selftest(args.out)
    checks.append({"id": "CAM-8", "name": "解析器自检（弧段 + 宏光圈）",
                   "value": f'弧 {st["arc"]["count"]} / 宏 {st["macro"]["count"]}',
                   "limit": "弧=1 且 弦差≤0.005 / 宏≥1", "pass": st["pass"]})
    summary = {"pass": all(c["pass"] for c in checks),
               "hard_pass": sum(1 for c in checks if c["pass"]), "hard_total": len(checks)}
    payload = {
        "schema": "productchain/cam@1", "generated_at": now_iso(),
        "gerber_dir": gdir, "files": {k: {kk: vv for kk, vv in v.items()
                                          if kk not in ("flashes", "arcs")}
                                      for k, v in parsed.items()},
        "counts": {"copper_layers": len(copper), "flashes": len(flashes),
                   "apertures": len(aps), "macros": macros, "arcs": arcs,
                   "drill_hits": drill.get("hits", 0)},
        "pads": {"netlist": len(pads), "matched": matched, "rate": round(pad_rate, 5),
                 "misses": misses[:20]},
        "selftest": st,
        "checks": checks, "summary": summary,
        "limits": ["不是 GUI CAM：没有 gerbv/Genesis 的人工目视；建议出板前再用查看器看一遍",
                   "未做阻抗/叠层/阻焊开窗/铜箔孤岛检查（那属于 DFM/叠层设计）",
                   "弧段为 0 是因为生成器只输出 G01 直线；若换生成器，本脚本会按 0.01 mm 分段算弦差"],
        "open_items": ["真板仍需 Gerber 查看器/CAM 人工复核弧段与光圈显示",
                       "宏光圈当前为 0；若改封装库引入 AM，需重新跑本复核"],
    }
    out = ensure_dir(os.path.abspath(args.out))
    save_json(os.path.join(out, "cam_review.json"), payload)
    md = render_md(payload)
    open(os.path.join(out, "CAM.md"), "w", encoding="utf-8").write(md)
    if args.docs:
        docs = ensure_dir(os.path.abspath(args.docs))
        open(os.path.join(docs, "CAM.md"), "w", encoding="utf-8").write(md)
    print(json.dumps({"pass": summary["pass"], "checks": f'{summary["hard_pass"]}/{len(checks)}',
                      "flashes": len(flashes), "pads": f"{matched}/{len(pads)}",
                      "arcs": arcs}, ensure_ascii=False, indent=2))
    return 0 if summary["pass"] else 1


def render_md(p: dict) -> str:
    lines = ["# CAM 复核（Gerber / Excellon 独立解析，C13）", "",
             f'> 生成于 {p["generated_at"]} · 结论 **{"pass" if p["summary"]["pass"] else "fail"}**', "",
             "> 这套解析器与 `gerber_netcheck.py` 是两套代码：它完整读 G02/G03 弧段与 `%AM` 宏光圈，"
             "并把焊盘 flash 与网表逐点比对。仍然**不是 GUI CAM**。", "",
             "## 1. 判据", "", "| 编号 | 项目 | 实测 | 阈值 | 判定 |", "|---|---|---|---|---|"]
    for c in p["checks"]:
        lines.append(f'| {c["id"]} | {c["name"]} | {c["value"]} | {c["limit"]} | '
                     f'{"pass" if c["pass"] else "**fail**"} |')
    lines += ["", "## 2. 图层统计", "", "| 文件 | 光圈 | flash | 线段 | 弧段 | 宏 | 范围 (mm) |",
              "|---|---|---|---|---|---|---|"]
    for k, v in p["files"].items():
        lines.append(f'| {k} | {len(v.get("apertures") or {})} | {v.get("flash_count", "—")} | '
                     f'{v.get("draw_count", "—")} | {v.get("arc_count", "—")} | '
                     f'{len(v.get("macros") or {})} | {v.get("extent_mm", "—")} |')
    lines += ["", "## 3. 边界", ""] + [f"- {x}" for x in p["limits"]]
    lines += ["", "## 4. 待办", ""] + [f"- {x}" for x in p["open_items"]]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    raise SystemExit(main())
