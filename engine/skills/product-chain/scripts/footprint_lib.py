"""厂商/IPC 工程库：直接取 KiCad 10 官方封装库的 land pattern（IPC-7351B 名义）。

为什么不用自建「焊盘=引脚组」：
  自建库尺寸自洽但焊盘形状、钢网开孔、掩膜开窗都是自己定的，落厂前必须换成
  厂商/官方封装并逐项复核。本模块把官方 .kicad_mod 原样 vendor 进仓库
  （work/atlas4/pcb/lib/footprints/），并从同一份文件里读出每个焊盘的
  铜/掩膜/钢网开窗与位置，板级 Gerber 直接用这些值，不再有第二套尺寸。

数据流（单一事实源）：
  KiCad 官方 .kicad_mod  →  parse_footprint()  →  FP[pkg].pads
                                                →  place_pads(comp) → 板级焊盘
                                                →  aperture 表（Gerber）
                                                →  verify_table() 焊盘尺寸复核

口径：
  1. 只 vendor 官方库文件，不手改尺寸；库内文件 sha256 进 parts.json，可追溯。
  2. 引脚组 → 封装焊盘号 的映射写在 PINMAP，逐组声明；未映射的脚（NC/机械脚）
     不落铜，写进 unplaced 并给理由（与 netlist 的 unplaced 口径一致）。
  3. 0.5 mm pitch 的两颗 IC（LQFP-64 / LGA-14）仍用建模站点排布：本链布线器
     是 0.05 mm 栅格、0.1524/0.1524 规则，0.5 mm pitch 的逃逸只能在站点上做，
     真实 land pattern 的 0.5 mm 逃逸需要 4 层或扇出，见 pad_verify.json 的 site 字段。
"""

from __future__ import annotations

import hashlib
import os
import re

KICAD_ROOT = r"C:\Program Files\KiCad\10.0\share\kicad\footprints"

# 封装名 → (KiCad 库, 文件名, 归属料号, 依据)
# 官方库文件本身就是 IPC-7351B 名义 land pattern（KiCad Library Convention），
# 这里不二次改尺寸，只负责取用与复核。
FP = {
    "LQFP-64_10x10mm_P0.5mm": (
        "Package_QFP", "LQFP-64_10x10mm_P0.5mm",
        "U1 STM32F405RGT6（LQFP-64 10×10 / P0.5）"),
    "LGA-14_3x2.5mm_P0.5mm": (
        "Package_LGA", "LGA-14_3x2.5mm_P0.5mm_LayoutBorder3x4y",
        "U2 ICM-42688-P（LGA-14 2.5×3.0 / P0.5，长边朝 X 旋转 90° 使用）"),
    "LGA-8_2x2.5mm_P0.65mm": (
        "Package_LGA", "Bosch_LGA-8_2x2.5mm_P0.65mm_ClockwisePinNumbering",
        "U3 DPS310（Bosch PG-LGA-8 2×2.5 / P0.65）"),
    "SOIC-8-1EP_3.9x4.9mm_P1.27mm": (
        "Package_SO", "SOIC-8-1EP_3.9x4.9mm_P1.27mm_EP2.29x3mm",
        "U4 MP1584EN（SOIC-8E，EP=焊盘9 2.29×3.00）"),
    "SOT-223-3_TabPin2": (
        "Package_TO_SOT_SMD", "SOT-223-3_TabPin2",
        "U5 AMS1117-3.3（SOT-223，Tab=焊盘4）"),
    "USB_C_Receptacle_HRO_TYPE-C-31-M-12": (
        "Connector_USB", "USB_C_Receptacle_HRO_TYPE-C-31-M-12",
        "J1 TYPE-C-31-M-12（16P SMD + 4 固定脚）"),
    "AMASS_XT60PW-M_1x02_P7.20mm_Horizontal": (
        "Connector_AMASS", "AMASS_XT60PW-M_1x02_P7.20mm_Horizontal",
        "J2 XT60PW-M（卧式，P7.2，含 2 个固定脚）"),
    "JST_GH_SM04B-GHS-TB_1x04-1MP_P1.25mm_Horizontal": (
        "Connector_JST", "JST_GH_SM04B-GHS-TB_1x04-1MP_P1.25mm_Horizontal",
        "J3–J7 SM04B-GHS-TB（JST GH 1.25 mm，4 触点 + 2 固定脚）"),
    "PinHeader_1x05_P1.27mm_Vertical_SMD_Pin1Left": (
        "Connector_PinHeader_1.27mm", "PinHeader_1x05_P1.27mm_Vertical_SMD_Pin1Left",
        "J8 PZ127-1-05-Z-SMT（1.27 mm 立贴 5P）"),
    "Crystal_SMD_3225-4Pin_3.2x2.5mm": (
        "Crystal", "Crystal_SMD_3225-4Pin_3.2x2.5mm",
        "Y1 X32258MSB4SI（3225 四脚，1/3=晶体，2/4=外壳地）"),
    "C_0603_1608Metric": ("Capacitor_SMD", "C_0603_1608Metric", "0402/0603 电容"),
    "R_0603_1608Metric": ("Resistor_SMD", "R_0603_1608Metric", "0603 电阻"),
    "C_0805_2012Metric": ("Capacitor_SMD", "C_0805_2012Metric", "0805 电容"),
    "D_SOD-123": ("Diode_SMD", "D_SOD-123", "D2 B5819W（SOD-123）"),
    "L_Bourns_SRP5030T": ("Inductor_SMD", "L_Bourns_SRP5030T", "L1 SRP5030T-150M（5.2×5.2）"),
    "LED_0603_1608Metric": ("LED_SMD", "LED_0603_1608Metric", "D1 LTST-C191KRKT（0603 LED）"),
    "CP_Radial_D8.0mm_P3.50mm": ("Capacitor_THT", "CP_Radial_D8.0mm_P3.50mm",
                                 "C3 EEU-FR1E471（φ8×11.5 / P3.5）"),
}

# 网表 footprint 名 → 库键（网表里存的是真实封装名，这里只做一次核对）
ALIAS = {k: k for k in FP}

# 引脚组 → 封装焊盘号。组号按 netlist_source 的建模编号（A2 逐脚核对后再细到功能脚）。
PINMAP = {
    "U1": {"1,2": ["1", "2"], "3,4": ["3", "4"], "5": ["5"], "6": ["6"], "7": ["7"],
           "8": ["8"], "9": ["9"], "10": ["10"], "11": ["11"], "12": ["12"], "13": ["13"],
           "14": ["14"], "15": ["15"], "16": ["16"], "17": ["17"], "18": ["18"],
           "19": ["19"], "20": ["20"], "21": ["21"], "22": ["22"], "23": ["23"],
           "24": ["24"]},
    "U2": {str(i): [str(i)] for i in range(1, 8)},
    "U3": {str(i): [str(i)] for i in range(1, 7)},
    "U4": {"1": ["1"], "2": ["2"], "3": ["3"], "4": ["4"], "5": ["5"], "EP": ["9"],
           "6": ["6"], "7": ["7"], "8": ["8"]},
    # SOT-223 的 Tab 就是焊盘 2（VOUT），不重复落铜
    "U5": {"1": ["1"], "2": ["2"], "3": ["3"], "4": ["2"]},
    "J1": {"A4/B4": ["A4", "B4"], "A1/B1": ["A1", "B1"], "A5": ["A5"], "B5": ["B5"],
           "A6": ["A6"], "A7": ["A7"], "A8": ["A8"], "B8": ["B8"]},
    "J2": {"1": ["1"], "2": ["2"]},
    "J3": {"1": ["1"], "2": ["2"], "3": ["3"], "4": ["4"]},
    "J4": {"1": ["1"], "2": ["2"], "3": ["3"], "4": ["4"]},
    "J5": {"1": ["1"], "2": ["2"], "3": ["3"], "4": ["4"]},
    "J6": {"1": ["1"], "2": ["2"], "3": ["3"], "4": ["4"]},
    "J7": {"1": ["1"], "2": ["2"], "3": ["3"], "4": ["4"]},
    "J8": {str(i): [str(i)] for i in range(1, 6)},
    "Y1": {"1": ["1"], "2": ["2"], "3": ["3"], "4": ["4"]},
}
for _ref in ("C_Y1a", "C_Y1b", "R_NRST", "C_NRST", "R_BOOT", "R_CC1", "R_CC2", "R_LED",
             "D1", "L1", "D2", "R1", "R2", "C_bst", "R_c", "C_c", "R_FREQ", "Cin",
             "Cout", "Cout2", "C3", "C_d1", "C_d2", "C_d3", "C_d4", "C_d5", "C_d6"):
    PINMAP[_ref] = {"1": ["1"], "2": ["2"], "P1": ["1"], "P2": ["2"],
                    "A": ["1"], "K": ["2"], "L1": ["1"], "L2": ["2"]}

# 建模站点：0.5 mm pitch 的两颗 IC 不在板上复现 land pattern 位置（逃逸限制），
# 只取封装的焊盘尺寸/开窗/钢网，站点间距由 netlist_source 的 site 布局给。
SITE = {"U1": "LQFP-64（0.5 mm pitch）站点 2.5 mm；真实逃逸需 4 层/扇出",
        "U2": "LGA-14（0.5 mm pitch）站点 2.5 mm；同上",
        "U3": "LGA-8（0.65 mm pitch）站点 2.5 mm；同上"}


# --------------------------------------------------------------------------- #
# S 表达式解析（KiCad 7/8/9/10 的 .kicad_mod 都是 s-expr）
# --------------------------------------------------------------------------- #
def _tokenize(text: str) -> list:
    out, i, n = [], 0, len(text)
    while i < n:
        ch = text[i]
        if ch in "()":
            out.append(ch)
            i += 1
        elif ch == '"':
            j = i + 1
            buf = []
            while j < n:
                if text[j] == "\\" and j + 1 < n:
                    buf.append(text[j + 1])
                    j += 2
                    continue
                if text[j] == '"':
                    break
                buf.append(text[j])
                j += 1
            out.append(("str", "".join(buf)))
            i = j + 1
        elif ch.isspace():
            i += 1
        else:
            j = i
            while j < n and not text[j].isspace() and text[j] not in "()":
                j += 1
            out.append(("atom", text[i:j]))
            i = j
    return out


def _parse(tokens: list) -> list:
    stack = [[]]
    for tok in tokens:
        if tok == "(":
            stack.append([])
        elif tok == ")":
            done = stack.pop()
            stack[-1].append(done)
        else:
            stack[-1].append(tok[1] if isinstance(tok, tuple) else tok)
    return stack[0]


def _kids(node: list, head: str) -> list:
    return [c for c in node if isinstance(c, list) and c and c[0] == head]


def _one(node: list, head: str):
    got = _kids(node, head)
    return got[0] if got else None


def _nums(node: list) -> list:
    return [float(v) for v in node[1:] if isinstance(v, str) and _is_num(v)]


def _is_num(v: str) -> bool:
    try:
        float(v)
        return True
    except ValueError:
        return False


def parse_footprint(path: str) -> dict:
    """读出封装里的焊盘（铜/掩膜/钢网分开）与丝印/外框。"""
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        tree = _parse(_tokenize(fh.read()))
    node = next((c for c in tree if isinstance(c, list) and c and c[0] == "footprint"), None)
    if node is None:
        raise ValueError(f"不是 footprint 文件：{path}")
    pads, body = {}, {"silk": [], "courtyard": [], "fab": []}
    for c in node:
        if not isinstance(c, list) or not c:
            continue
        if c[0] == "pad":
            num = c[1]
            ptype = c[2] if len(c) > 2 else "smd"
            shape = c[3] if len(c) > 3 else "rect"
            at = _nums(_one(c, "at") or [])[:3]
            size = _nums(_one(c, "size") or [])[:2]
            layers = [str(v) for v in (_one(c, "layers") or [])[1:]]
            rr = _one(c, "roundrect_rratio")
            drill = _one(c, "drill")
            entry = {
                "num": str(num), "type": ptype, "shape": str(shape),
                "x": at[0] if at else 0.0,
                "y": at[1] if len(at) > 1 else 0.0,
                "rot": at[2] if len(at) > 2 else 0.0,
                "w": size[0] if size else 0.0,
                "h": size[1] if len(size) > 1 else (size[0] if size else 0.0),
                "rratio": float(rr[1]) if rr and len(rr) > 1 and _is_num(str(rr[1])) else 0.0,
                "drill": (float(drill[1]) if drill and len(drill) > 1 and _is_num(str(drill[1]))
                          else 0.0),
                "layers": layers,
            }
            slot = pads.setdefault(entry["num"], {"cu": None, "mask": [], "paste": [], "all": []})
            slot["all"].append(entry)
            if any(l in ("F.Cu", "*.Cu", "F&B.Cu", "B.Cu") for l in layers):
                slot["cu"] = entry
            if any(l in ("F.Mask", "*.Mask") for l in layers):
                slot["mask"].append(entry)
            if any(l in ("F.Paste", "*.Paste") for l in layers):
                slot["paste"].append(entry)
        elif c[0] in ("fp_line", "fp_rect", "fp_circle", "fp_poly", "fp_arc"):
            layer = str((_one(c, "layer") or ["", ""])[1]) if _one(c, "layer") else ""
            key = "silk" if layer.endswith("SilkS") else (
                "courtyard" if layer.endswith("CrtYd") else (
                    "fab" if layer.endswith("Fab") else None))
            if key:
                body[key].append({"kind": c[0], "layer": layer,
                                  "start": _nums(_one(c, "start") or [])[:2],
                                  "end": _nums(_one(c, "end") or [])[:2],
                                  "center": _nums(_one(c, "center") or [])[:2],
                                  "radius": (_nums(_one(c, "radius") or []) or [0])[0]})
    return {"path": path, "pads": pads, "body": body}


_CACHE: dict[str, dict] = {}


def footprint(pkg: str) -> dict:
    """按库键取封装（带缓存）；找不到就如实报错，不退回自建焊盘。"""
    if pkg in _CACHE:
        return _CACHE[pkg]
    if pkg not in FP:
        raise KeyError(f"封装 {pkg} 未在 footprint_lib.FP 登记（不允许退回自建焊盘）")
    lib, name, _who = FP[pkg]
    path = os.path.join(KICAD_ROOT, f"{lib}.pretty", f"{name}.kicad_mod")
    if not os.path.exists(path):
        raise FileNotFoundError(f"KiCad 官方库缺少 {lib}.pretty/{name}.kicad_mod：{path}")
    fp = parse_footprint(path)
    fp["lib"], fp["name"], fp["pkg"] = lib, name, pkg
    fp["sha256"] = hashlib.sha256(open(path, "rb").read()).hexdigest()
    _CACHE[pkg] = fp
    return fp


# --------------------------------------------------------------------------- #
# 摆件：焊盘相对封装原点 → 板坐标（KiCad y 向上，板 y 向下，故取负）
# --------------------------------------------------------------------------- #
def _rot(x: float, y: float, deg: float) -> tuple:
    import math
    a = deg * math.pi / 180.0
    ca, sa = round(math.cos(a), 12), round(math.sin(a), 12)
    return round(x * ca - y * sa, 6), round(x * sa + y * ca, 6)


def _apertures(fp: dict, num: str) -> dict:
    """封装里该焊盘的掩膜/钢网尺寸；缺省按 KiCad 规则（掩膜=铜+0.1，钢网=铜）。"""
    slot = fp["pads"][num]
    cu = slot["cu"]
    mask = slot["mask"][0] if slot["mask"] else None
    paste = slot["paste"][0] if slot["paste"] else None
    return {
        "w": cu["w"], "h": cu["h"], "shape": cu["shape"], "rratio": cu["rratio"],
        "drill": cu["drill"],
        "mask_w": mask["w"] if mask else round(cu["w"] + 0.1, 4),
        "mask_h": mask["h"] if mask else round(cu["h"] + 0.1, 4),
        "paste_w": (paste["w"] if paste else cu["w"]) if cu["type"] == "smd" else 0.0,
        "paste_h": (paste["h"] if paste else cu["h"]) if cu["type"] == "smd" else 0.0,
    }


def place_pads(comp: dict, site_xy: dict | None = None) -> dict:
    """把一个器件的网表引脚组落成板级焊盘（几何全部来自官方封装）。

    site_xy 非空时（U1/U2）：一个引脚组只落一个焊盘，位置用站点坐标，
    尺寸/掩膜/钢网仍取封装原值——位置是版图决策，尺寸是封装事实，分开记。
    返回 {"pads": [...], "unmapped": [...], "site": bool, "pkg", "sha256"}
    """
    pkg = comp["footprint"]
    fp = footprint(pkg)
    pinmap = PINMAP.get(comp["ref"], {})
    site = site_xy is not None
    out, unmapped = [], []
    cx, cy = float(comp["x"]), float(comp["y"])
    rot = float(comp.get("rot") or 0.0)
    swap = int(rot) % 180 == 90
    seen_num, seen_xy = set(), set()

    for pin in comp["pins"]:
        key = pin["pin"]
        nums = pinmap.get(key, [])
        if not nums:
            unmapped.append({"pin": key, "reason": "PINMAP 未声明该引脚组的焊盘号"})
            continue
        for idx, num in enumerate(nums):
            slot = fp["pads"].get(num, {}).get("cu")
            if slot is None:
                unmapped.append({"pin": key, "reason": f"封装 {pkg} 无焊盘 {num}"})
                continue
            if site:
                if idx > 0:
                    continue           # 站点模式一个组只落一个焊盘
                px, py = site_xy[key]
            else:
                ox, oy = _rot(slot["x"], -slot["y"], rot)
                px, py = cx + ox, cy + oy
            if num in seen_num:
                continue               # 同一焊盘被两个引脚号引用（SOT-223 Tab / TYPE-C 并脚）
            xy_key = (round(px, 3), round(py, 3))
            if xy_key in seen_xy:
                continue
            seen_num.add(num)
            seen_xy.add(xy_key)
            ap = _apertures(fp, num)
            if swap:
                ap["w"], ap["h"] = ap["h"], ap["w"]
                ap["mask_w"], ap["mask_h"] = ap["mask_h"], ap["mask_w"]
                ap["paste_w"], ap["paste_h"] = ap["paste_h"], ap["paste_w"]
            out.append({"pin": key, "num": num, "x": round(px, 4), "y": round(py, 4),
                        "rot": int(rot), **ap})
    return {"pads": out, "unmapped": unmapped, "site": site,
            "pkg": pkg, "sha256": fp["sha256"], "who": FP[pkg][2]}

def vendor_into(work_lib_dir: str) -> dict:
    """把用到的官方封装原样复制进仓库，返回 名称→相对路径 与清单。"""
    out_dir = os.path.join(work_lib_dir, "footprints")
    os.makedirs(out_dir, exist_ok=True)
    files, manifest = {}, []
    for pkg in FP:
        try:
            fp = footprint(pkg)
        except Exception as exc:  # 缺库如实报，不静默换自建
            manifest.append({"pkg": pkg, "error": str(exc)})
            continue
        dst = os.path.join(out_dir, f"{pkg}.kicad_mod")
        with open(fp["path"], "rb") as src, open(dst, "wb") as fh:
            fh.write(src.read())
        files[pkg] = dst
        manifest.append({"pkg": pkg, "file": os.path.basename(dst),
                         "kicad_lib": f'{FP[pkg][0]}.pretty/{FP[pkg][1]}.kicad_mod',
                         "sha256": fp["sha256"], "for": FP[pkg][2],
                         "license": "KiCad Library (CC-BY-SA 4.0 + design exception)"})
    return {"dir": out_dir, "files": files, "manifest": manifest}


def verify_table(placed: list) -> dict:
    """焊盘尺寸复核：封装原值 vs 板级焊盘值，逐封装给最大偏差与站点说明。

    器件转了 90° 时 w/h 会互换，故按「原向 / 换向」两种配对取偏差小的那种，
    铜层、掩膜、钢网三项一起换向——只换铜层会让 D2 这类旋转件报出假偏差。
    """
    def _deltas(p, meta):
        slot = meta["cu"]
        mk = meta["mask"][0] if meta["mask"] else None
        ps = meta["paste"][0] if (meta["paste"] and slot["type"] == "smd") else None
        mw0, mh0 = (mk["w"], mk["h"]) if mk else (p["mask_w"], p["mask_h"])
        pw0, ph0 = (ps["w"], ps["h"]) if ps else (p["paste_w"], p["paste_h"])
        direct = (abs(p["w"] - slot["w"]) + abs(p["h"] - slot["h"])
                  + abs(p["mask_w"] - mw0) + abs(p["mask_h"] - mh0)
                  + abs(p["paste_w"] - pw0) + abs(p["paste_h"] - ph0))
        swapped = (abs(p["w"] - slot["h"]) + abs(p["h"] - slot["w"])
                   + abs(p["mask_w"] - mh0) + abs(p["mask_h"] - mw0)
                   + abs(p["paste_w"] - ph0) + abs(p["paste_h"] - pw0))
        if swapped < direct:
            w0, h0 = slot["h"], slot["w"]
            mw0, mh0 = mh0, mw0
            pw0, ph0 = ph0, pw0
        else:
            w0, h0 = slot["w"], slot["h"]
        return {"dw": round(abs(p["w"] - w0), 4),
                "dh": round(abs(p["h"] - h0), 4),
                "dmask": round(max(abs(p["mask_w"] - mw0), abs(p["mask_h"] - mh0)), 4),
                "dpaste": round(max(abs(p["paste_w"] - pw0), abs(p["paste_h"] - ph0)), 4)}

    rows = []
    for comp in placed:
        if not comp["pads"]:
            continue
        fp = footprint(comp["pkg"])
        flat = []
        for p in comp["pads"]:
            meta = fp["pads"].get(p["num"], {})
            if not meta.get("cu"):
                continue
            flat.append(_deltas(p, meta))
        rows.append({
            "ref": comp["ref"], "pkg": comp["pkg"],
            "footprint": f'{FP[comp["pkg"]][0]}.pretty/{FP[comp["pkg"]][1]}.kicad_mod',
            "pads_placed": len(comp["pads"]),
            "pads_in_footprint": len(fp["pads"]),
            "max_dw": max((m["dw"] for m in flat), default=0.0),
            "max_dh": max((m["dh"] for m in flat), default=0.0),
            "max_dmask": max((m["dmask"] for m in flat), default=0.0),
            "max_dpaste": max((m["dpaste"] for m in flat), default=0.0),
            "site": SITE.get(comp["ref"], ""),
            "sha256": comp["sha256"][:16],
        })
    worst = max((max(r["max_dw"], r["max_dh"], r["max_dmask"], r["max_dpaste"]) for r in rows),
                default=0.0)
    return {"schema": "productchain/pad-verify@1", "rows": rows,
            "worst_delta_mm": round(worst, 4),
            "tolerance_mm": 0.005,
            "pass": worst <= 0.005,
            "note": ("焊盘宽/高/掩膜/钢网四项均取官方封装原值，板级偏差应为 0；"
                     "site 非空的器件位置仍是建模站点，尺寸不受影响")}


if __name__ == "__main__":
    import json
    import sys
    utf8 = getattr(sys.stdout, "reconfigure", None)
    if utf8:
        sys.stdout.reconfigure(encoding="utf-8")
    for key in FP:
        try:
            fp = footprint(key)
        except Exception as exc:
            print(key, "ERR", exc)
            continue
        pads = [v["cu"] for v in fp["pads"].values() if v["cu"]]
        if not pads:
            print(key, "no pads")
            continue
        import math
        minx = min(p["x"] - p["w"] / 2 for p in pads)
        maxx = max(p["x"] + p["w"] / 2 for p in pads)
        miny = min(p["y"] - p["h"] / 2 for p in pads)
        maxy = max(p["y"] + p["h"] / 2 for p in pads)
        print(f'{key:42s} pads={len(pads):3d} ext=({maxx - minx:.3f}x{maxy - miny:.3f}) '
              f'first=({pads[0]["x"]:.3f},{pads[0]["y"]:.3f},{pads[0]["w"]:.3f}x{pads[0]["h"]:.3f},'
              f'{pads[0]["shape"]}) nums={sorted(fp["pads"])[:8]}')