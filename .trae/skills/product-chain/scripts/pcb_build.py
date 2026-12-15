"""生成 ATL-FC4 飞控板：原理图 → 网表 → ERC → 两层布线 → Gerber/Excellon。

与上一版的区别（这一版才是"功能板"）：
  1. 先有**引脚级**网表（netlist_source.py 是唯一事实源：39 器件 / 134 焊盘 / 32 网络），
     真实无源件（电感、续流二极管、反馈分压、输入输出电容、晶振+负载电容、NRST/BOOT0
     阻容、USB-C CC 5.1k、LED 限流、每颗 IC 的去耦、SWD 排针）全部在网表里；
  2. NC 焊盘有铜、不布线、必须写理由，孤立焊盘口径改为"未在网表声明且非 NC 才算失败"；
  3. 走线由 pcb_route.py 按网表迷宫布线得到（0.0625 栅格 / 信号 0.1524 / 电源 0.3 / 间距 0.1524），
     Gerber 按每段自己的线宽出孔径（不是全场一个 0.25）；THT 焊盘两层铜都避让；
  4. 钻孔 = 布线过孔 + 4 个 M2.5 安装孔；
  5. netlist.json 交给 gerber_netcheck 做网表比对，交给 KiCad 做电气 DRC。

仍然没有的：QFN-64/LGA-14 逐脚展开的真实符号库、阻抗控制、电源完整性仿真、实物打样。
"""

from __future__ import annotations

import argparse
import json
import math
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, now_iso, save_json, sha256_file, utf8_stdout

import importlib
import os
import netlist_source as _default_nl
NL = importlib.import_module(os.environ.get("PRODUCTCHAIN_NETLIST", "netlist_source")) \
    if os.environ.get("PRODUCTCHAIN_NETLIST") else _default_nl
import footprint_lib as FL

SKILL_ROOT = os.path.dirname(os.path.dirname(HERE))
PCB_SCRIPTS = os.path.join(SKILL_ROOT, "pcb-output", "scripts")

BOARD_W, BOARD_H = NL.BOARD_W, NL.BOARD_H
TRACE_W = 0.25
VIA_OUTER, VIA_DRILL = 0.6, 0.3
MOUNT_D, MOUNT_XY = 2.7, [(4.0, 4.0), (56.0, 4.0), (4.0, 41.0), (56.0, 41.0)]

# 布线的输入口径（缓存键的一部分）：改了这里，route_inputs.json 的摘要就对不上，自动重跑
ROUTE_PARAMS = {"pitch": 0.0625, "trace": 0.1524, "clearance": 0.1524}
ROUTE_ARGS = ["--pitch", "0.0625", "--trace", "0.1524", "--clearance", "0.1524"]
# 加宽电源线时边缘会外扩，间距要同步留够，否则 DRC 会报「间距 0.1524 / 实际 0.151」
if os.environ.get("PRODUCTCHAIN_CLEARANCE"):
    _cl = float(os.environ["PRODUCTCHAIN_CLEARANCE"])
    ROUTE_PARAMS["clearance"] = _cl
    ROUTE_ARGS = ["--pitch", "0.0625", "--trace", "0.1524", "--clearance", str(_cl)]
if os.environ.get("PRODUCTCHAIN_POWER_TRACE"):
    _pt = float(os.environ["PRODUCTCHAIN_POWER_TRACE"])
    ROUTE_PARAMS["power_trace"] = _pt
    ROUTE_ARGS += ["--power-trace", str(_pt)]
ROUTE_STAMP = "route_inputs.json"


def route_cache_hit(route_dir: str, netlist_path: str) -> bool:
    """`--reuse-route` 的判据：网表内容与布线参数都没变，且上次 route.pass=true。

    不用文件时间戳：`netlist.json` 每次构建都会重写，时间戳永远比 route.json 新。
    """
    rj = os.path.join(route_dir, "route.json")
    sj = os.path.join(route_dir, ROUTE_STAMP)
    if not (os.path.exists(rj) and os.path.exists(sj)):
        return False
    try:
        route, stamp = load_json(rj), load_json(sj)
    except Exception:
        return False
    return bool(route.get("pass")
                and stamp.get("netlist_sha256") == sha256_file(netlist_path)
                and stamp.get("router_sha256") == sha256_file(
                    os.path.join(HERE, "pcb_route.py"))
                and stamp.get("params") == ROUTE_PARAMS
                and stamp.get("route_schema") == route.get("schema"))


def write_route_stamp(route_dir: str, netlist_path: str) -> None:
    save_json(os.path.join(route_dir, ROUTE_STAMP),
              {"netlist_sha256": sha256_file(netlist_path),
               # 布线器本体也算输入：改了 pcb_route.py 就该重跑，不能被缓存挡住
               "router_sha256": sha256_file(os.path.join(HERE, "pcb_route.py")),
               "params": dict(ROUTE_PARAMS),
               "route_schema": "productchain/route@1",
               "written_at": now_iso()})


def _gerber(path: str, apertures: dict, body: list) -> None:
    head = ["%FSLAX46Y46*%", "%MOMM*%"]
    for code, spec in apertures.items():
        head.append(f"%ADD{code}{spec}*%")
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(head + body + ["M02*"]) + "\n")


def _mm(v: float) -> int:
    return int(round(v * 1_000_000))


def _pad(x: float, y: float) -> str:
    return f"X{_mm(x)}Y{_mm(y)}D03*"


def _trace(seg: dict) -> list:
    return [f"X{_mm(seg['x1'])}Y{_mm(seg['y1'])}D02*",
            f"X{_mm(seg['x2'])}Y{_mm(seg['y2'])}D01*"]


def write_netlist(path: str) -> dict:
    """给 netcheck / KiCad 用的网表快照：引脚级焊盘 + 网络成员 + NC 声明。"""
    pads = NL.pads()          # 已含 net 字段（NC 焊盘为 None）与 etype/domain
    payload = {
        "schema": "productchain/netlist@2",
        "board_mm": [BOARD_W, BOARD_H],
        "note": ("引脚级网表；焊盘几何取 KiCad 官方封装（IPC-7351B 名义），"
                 "net=null 的焊盘是 NC，必须按 nc[] 里的理由豁免；"
                 "U1/U2 位置为 0.5 mm pitch 的建模站点；unplaced[] 是不落焊盘的脚"),
        "pads": pads,
        "nets": NL.net_table(),
        "nc": NL.nc_pins(),
        "unplaced": NL.unplaced_pins(),
        "stats": {
            "components": len(NL.COMPONENTS),
            "pads": len(pads),
            "pads_net": sum(1 for p in pads if p["net"]),
            "pads_nc": sum(1 for p in pads if not p["net"]),
            "nets": len(NL.NETS),
        },
    }
    save_json(path, payload)
    return payload


# ---------------------------------------------------------------- 元件库与料号
# 关键料用真实 MPN；无源件用厂商通用料号（0603/0805 1% X7R），不假装已询价。
_MPN = {
    "U1": "STM32F405RGT6", "U2": "ICM-42688-P", "U3": "DPS310",
    "U4": "MP1584EN", "U5": "AMS1117-3.3",
    "J1": "TYPE-C-31-M-12", "J2": "XT60PW-M",
    "J3": "SM04B-GHS-TB(LF)(SN)", "J4": "SM04B-GHS-TB(LF)(SN)",
    "J5": "SM04B-GHS-TB(LF)(SN)", "J6": "SM04B-GHS-TB(LF)(SN)",
    "J7": "SM04B-GHS-TB(LF)(SN)", "J8": "PZ127-1-05-Z-SMT",
    "Y1": "X32258MSB4SI", "L1": "SRP5030T-150M",
    "D1": "LTST-C191KRKT", "D2": "B5819W", "C3": "EEU-FR1E471",
}
_RES_CODE = {"1k": "1001", "5.1k": "5101", "10k": "1002", "14.3k": "1432",
             "75k": "7502", "100k": "1003"}
_CAP_MPN = {"100nF": "CC0603KRX7R9BB104", "150pF": "CC0603JRNPO9BN151",
            "20pF": "CC0603JRNPO9BN200", "1nF": "CC0603KRX7R9BB102",
            "10uF": "CL21A106KAYNNNE", "22uF": "GRM21BR61E226ME44L"}


def mpn_of(comp: dict) -> str:
    ref, val = comp["ref"], comp["value"]
    if ref in _MPN:
        return _MPN[ref]
    if val in _RES_CODE and ref.startswith("R"):
        return f"RC0603FR-07{_RES_CODE[val]}L"
    if val in _CAP_MPN:
        return _CAP_MPN[val]
    return f"GENERIC-{comp['footprint']}-{val}"


def _pad_num_key(num: str):
    return (0, int(num), "") if str(num).isdigit() else (1, 0, str(num))


def write_lib_and_parts(work: str, netlist: dict) -> dict:
    """工程库 = KiCad 官方封装原件（原样 vendor）+ 同脚数的符号。

    B4：不再按「焊盘=引脚组」自建 fp_N.kicad_mod。封装文件带来源与 sha256，
    符号引脚数 = 封装铜焊盘数，lib_audit 的 lib.pad_mismatch 才真正成立。
    """
    lib = ensure_dir(os.path.join(work, "lib"))
    sym_dir = ensure_dir(os.path.join(lib, "symbols"))
    vend = FL.vendor_into(lib)
    comps = NL.components()
    blocks, sym_names = [], {}
    for c in comps:
        fp = FL.footprint(c["footprint"])
        name_of = {}
        for pin in c["pins"]:
            for num in FL.PINMAP.get(c["ref"], {}).get(pin["pin"], []):
                name_of.setdefault(num, pin["name"])
        nums = [n for n in sorted(fp["pads"], key=_pad_num_key)
                if fp["pads"][n]["cu"] is not None
                and fp["pads"][n]["cu"]["type"] != "np_thru_hole"]
        pins = "\n".join(
            f'   (pin passive line (at 0 {k * 2.54} 0) (length 2.54) '
            f'(name "{name_of.get(n) or "NC"}" (effects (font (size 1.27 1.27)))) '
            f'(number "{(n or "MP")}" (effects (font (size 1.27 1.27)))))'
            for k, n in enumerate(nums))
        sym = f"SYM_{c['ref']}"
        sym_names[c["ref"]] = sym
        blocks.append(f' (symbol "{sym}"\n{pins}\n )')
    sym_path = os.path.join(sym_dir, f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}.kicad_sym')
    with open(sym_path, "w", encoding="utf-8") as f:
        f.write('(kicad_symbol_lib (version 20211014) (generator atlas4)\n'
                + "\n".join(blocks) + "\n)\n")

    parts = []
    for c in comps:
        fp = FL.footprint(c["footprint"])
        nums = [n for n in fp["pads"]
                if fp["pads"][n]["cu"] is not None
                and fp["pads"][n]["cu"]["type"] != "np_thru_hole"]
        parts.append({
            "ref": c["ref"], "mpn": mpn_of(c), "value": c["value"],
            "pins": len(nums),
            "symbol": f'lib/symbols/{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}.kicad_sym',
            "symbol_name": sym_names[c["ref"]],
            "footprint": os.path.relpath(vend["files"][c["footprint"]], work).replace("\\", "/"),
            "footprint_source": f'{FL.FP[c["footprint"]][0]}.pretty/'
                                f'{FL.FP[c["footprint"]][1]}.kicad_mod',
            "footprint_sha256": fp["sha256"],
            "footprint_license": "KiCad Library (CC-BY-SA 4.0 + design exception)",
            "lifecycle": "unknown",
            "note": "生命周期与库存未查证（C6 询价后才可置 active）",
        })
    parts_path = os.path.join(work, "parts.json")
    save_json(parts_path, {"parts": parts, "source": "netlist_source.py",
                           "library_kind": "vendor-land-pattern (KiCad 10 official, IPC-7351B nominal)",
                           "footprints": vend["manifest"]})
    return {"parts": parts_path, "symbols": sym_path,
            "footprints": os.path.join(lib, "footprints", "*.kicad_mod"),
            "count": len(parts), "vendor": vend["manifest"]}

def build_gnd_pour(route: dict, layer: str = "B") -> dict:
    """在指定层做 GND 铺铜（0.25 mm 栅格），只从 GND 过孔/走线/焊盘生长的连通铜。

    不是为了好看：两层板没有地平面时，回流只能沿 0.25 mm 地线走，
    实测前的几何检查会直接暴露「地弹大、回流差」。铺铜后把该层变成
    近似地平面，回流覆盖与地弹都能被机器复核。
    """
    step = 0.25
    nx, ny = int(round(BOARD_W / step)), int(round(BOARD_H / step))
    blocked = bytearray(nx * ny)

    def cell(x, y):
        i = int(round(x / step))
        j = int(round(y / step))
        return i, j

    def mark_circle(x, y, r, val=1):
        i0, j0 = cell(x - r, y - r)
        i1, j1 = cell(x + r, y + r)
        for j in range(max(0, j0), min(ny - 1, j1) + 1):
            for i in range(max(0, i0), min(nx - 1, i1) + 1):
                if math.hypot(i * step - x, j * step - y) <= r:
                    blocked[j * nx + i] = val

    # 板边 0.4、安装孔 1.35+0.3
    for j in range(ny):
        for i in range(nx):
            x, y = i * step, j * step
            if x < 0.4 or y < 0.4 or x > BOARD_W - 0.4 or y > BOARD_H - 0.4:
                blocked[j * nx + i] = 1
    for hx, hy in MOUNT_XY:
        mark_circle(hx, hy, MOUNT_D / 2 + 0.3)

    # F 层焊盘全部在顶面：非 GND 焊盘按**封装实际尺寸**外扩 0.16 mm 挡住（B 层没有 SMD 焊盘）
    if layer == "F":
        for p in NL.pads():
            if p.get("net") == "GND":
                continue
            hw = p["w"] / 2.0 + 0.16
            hh = p["h"] / 2.0 + 0.16
            i0, j0 = cell(p["x"] - hw, p["y"] - hh)
            i1, j1 = cell(p["x"] + hw, p["y"] + hh)
            for j in range(max(0, j0), min(ny - 1, j1) + 1):
                for i in range(max(0, i0), min(nx - 1, i1) + 1):
                    blocked[j * nx + i] = 1

    seeds = set()
    for n in route.get("nets", []):
        is_gnd = n["name"] == "GND"
        for s in n.get("segments", []):
            if s["layer"] != layer:
                continue
            L = math.hypot(s["x2"] - s["x1"], s["y2"] - s["y1"])
            k = max(1, int(L / (step * 0.5)))
            for q in range(k + 1):
                f = q / k
                x = s["x1"] + (s["x2"] - s["x1"]) * f
                y = s["y1"] + (s["y2"] - s["y1"]) * f
                i, j = cell(x, y)
                if 0 <= i < nx and 0 <= j < ny:
                    if is_gnd:
                        seeds.add(j * nx + i)
                    else:
                        mark_circle(x, y, (s.get("w") or 0.1524) / 2 + 0.16)
        for v in n.get("vias", []):
            i, j = cell(v["x"], v["y"])
            if 0 <= i < nx and 0 <= j < ny:
                if is_gnd:
                    seeds.add(j * nx + i)
                else:
                    mark_circle(v["x"], v["y"], 0.3 + 0.3)
    if layer == "F":
        for p in NL.pads():
            if p.get("net") != "GND":
                continue
            i, j = cell(p["x"], p["y"])
            if 0 <= i < nx and 0 <= j < ny:
                seeds.add(j * nx + i)

    # 从 GND 种子做 4 邻域洪泛；未连到 GND 的铜不铺（避免孤立岛）
    filled = bytearray(nx * ny)
    stack = [s for s in seeds if not blocked[s]]
    for s in stack:
        filled[s] = 1
    while stack:
        k = stack.pop()
        i, j = k % nx, k // nx
        for di, dj in ((1, 0), (-1, 0), (0, 1), (0, -1)):
            ii, jj = i + di, j + dj
            if 0 <= ii < nx and 0 <= jj < ny:
                kk = jj * nx + ii
                if not filled[kk] and not blocked[kk]:
                    filled[kk] = 1
                    stack.append(kk)

    rects = []
    for j in range(ny):
        i = 0
        while i < nx:
            if not filled[j * nx + i]:
                i += 1
                continue
            i0 = i
            while i + 1 < nx and filled[j * nx + i + 1]:
                i += 1
            rects.append({"x0": round(i0 * step - step / 2, 3),
                          "y0": round(j * step - step / 2, 3),
                          "x1": round((i + 1) * step - step / 2, 3),
                          "y1": round((j + 1) * step - step / 2, 3)})
            i += 1
    area = sum((r["x1"] - r["x0"]) * (r["y1"] - r["y0"]) for r in rects)
    return {"layer": layer, "grid_mm": step, "rects": rects,
            "area_mm2": round(area, 1),
            "coverage": round(area / (BOARD_W * BOARD_H), 4),
            "seeds": len(seeds),
            "note": "仅 GND 连通铜；0.4 mm 板边 / 过孔 0.6 / 走线 0.3 间距 / 焊盘按封装尺寸 +0.16"}


def _gerber_region(rects: list) -> list:
    body = []
    for r in rects:
        body += ["G36*", f"X{_mm(r['x0'])}Y{_mm(r['y0'])}D02*",
                 f"X{_mm(r['x1'])}Y{_mm(r['y0'])}D01*",
                 f"X{_mm(r['x1'])}Y{_mm(r['y1'])}D01*",
                 f"X{_mm(r['x0'])}Y{_mm(r['y1'])}D01*",
                 f"X{_mm(r['x0'])}Y{_mm(r['y0'])}D01*", "G37*"]
    return body


def _ap_key(shape, w, h):
    return ({"rect": "R", "roundrect": "R", "circle": "C", "oval": "O"}.get(shape, "R"),
            round(float(w), 4), round(float(h), 4))


def _ap_spec(key):
    sh, w, h = key
    return f"C,{w:.6f}" if sh == "C" else f"{sh},{w:.6f}X{h:.6f}"


def _flash_group(pads, size_of, start_code=20):
    """按「孔径 = 封装原值」分组闪光；每组一个 aperture 码，不再全场 1.0×0.9。"""
    codes, groups = {}, {}
    for p in pads:
        w, h = size_of(p)
        if w <= 0 or h <= 0:
            continue
        key = _ap_key(p["shape"], w, h)
        if key not in codes:
            codes[key] = start_code + len(codes)
        groups.setdefault(codes[key], []).append((p["x"], p["y"]))
    lines = []
    for code, pts in groups.items():
        lines.append(f"D{code}*")
        lines += [_pad(x, y) for x, y in pts]
    return {c: _ap_spec(k) for k, c in codes.items()}, lines


def write_board(root: str, route: dict) -> dict:
    root = ensure_dir(root)
    for f in os.listdir(root):
        if os.path.isfile(os.path.join(root, f)):
            os.remove(os.path.join(root, f))

    pads = NL.pads()
    seg_f = [s for n in route.get("nets", []) for s in n.get("segments", []) if s["layer"] == "F"]
    seg_b = [s for n in route.get("nets", []) for s in n.get("segments", []) if s["layer"] == "B"]
    vias = []
    for n in route.get("nets", []):
        for v in n.get("vias", []):
            # 同网相邻边可能在同一点各打一个过孔：合并，避免孔间距违规
            if all(abs(v["x"] - u["x"]) > 0.3 or abs(v["y"] - u["y"]) > 0.3 for u in vias):
                vias.append(v)

    # 顶层：信号/电源走线 + 元件焊盘（封装原尺寸/形状）+ 过孔盘 + GND 铺铜
    pour_f = build_gnd_pour(route, "F")
    cu_ap, cu_lines = _flash_group(pads, lambda p: (p["w"], p["h"]))
    body_top = []
    w_f = sorted({round(float(s.get("w") or TRACE_W), 4) for s in seg_f})
    w_code = {w: 10 + i for i, w in enumerate(w_f)}
    for s in seg_f:
        body_top += [f"D{w_code[round(float(s.get('w') or TRACE_W), 4)]}*"] + _trace(s)
    body_top += cu_lines
    body_top += ["D90*"] + [_pad(v["x"], v["y"]) for v in vias]
    body_top += _gerber_region(pour_f["rects"])
    _gerber(os.path.join(root, "board-F_Cu.gtl"),
            {**{c: f"C,{w:.6f}" for w, c in w_code.items()},
             90: f"C,{VIA_OUTER:.6f}", **cu_ap}, body_top)

    # 底层：地/回流走线 + 过孔盘 + GND 铺铜
    pour = build_gnd_pour(route, "B")
    body_bot = []
    w_b = sorted({round(float(s.get("w") or TRACE_W), 4) for s in seg_b})
    w_code_b = {w: 10 + i for i, w in enumerate(w_b)}
    for s in seg_b:
        body_bot += [f"D{w_code_b[round(float(s.get('w') or TRACE_W), 4)]}*"] + _trace(s)
    body_bot += ["D90*"] + [_pad(v["x"], v["y"]) for v in vias]
    body_bot += _gerber_region(pour["rects"])
    _gerber(os.path.join(root, "board-B_Cu.gbl"),
            {**{c: f"C,{w:.6f}" for w, c in w_code_b.items()},
             90: f"C,{VIA_OUTER:.6f}"}, body_bot)

    # 阻焊：开窗 = 封装掩膜原值 + 0.05 侧向工艺余量（KiCad 文件里的掩膜是零余量约定）
    mask_ap, mask_lines = _flash_group(
        pads, lambda p: (p["mask_w"] + 0.1, p["mask_h"] + 0.1))
    body = mask_lines + ["D12*"] + [_pad(v["x"], v["y"]) for v in vias]
    _gerber(os.path.join(root, "board-F_Mask.gts"),
            {12: "C,0.700000", **mask_ap}, body)
    _gerber(os.path.join(root, "board-B_Mask.gbs"),
            {12: "C,0.700000"},
            ["D12*"] + [_pad(v["x"], v["y"]) for v in vias])

    # 钢网：按封装 F.Paste 原值开孔（THT 焊盘不开钢网）
    paste_ap, paste_lines = _flash_group(pads, lambda p: (p.get("paste_w") or 0,
                                                          p.get("paste_h") or 0))
    _gerber(os.path.join(root, "board-F_Paste.gtp"), paste_ap or {1: "C,0.100000"},
            paste_lines or ["D1*"])

    # 丝印：板框内缩 + 电源/信号分区线
    silk = ["D10*", f"X{_mm(3)}Y{_mm(3)}D02*", f"X{_mm(57)}Y{_mm(3)}D01*",
            f"X{_mm(57)}Y{_mm(42)}D01*", f"X{_mm(3)}Y{_mm(42)}D01*",
            f"X{_mm(3)}Y{_mm(3)}D01*",
            f"X{_mm(40)}Y{_mm(3)}D02*", f"X{_mm(40)}Y{_mm(42)}D01*"]
    _gerber(os.path.join(root, "board-F_Silkscreen.gto"), {10: "C,0.150000"}, silk)

    # 板框
    outline = ["D10*", f"X{_mm(0)}Y{_mm(0)}D02*"]
    for x, y in [(BOARD_W, 0), (BOARD_W, BOARD_H), (0, BOARD_H), (0, 0)]:
        outline.append(f"X{_mm(x)}Y{_mm(y)}D01*")
    _gerber(os.path.join(root, "board-Edge_Cuts.gm1"), {10: "C,0.100000"}, outline)

    # 钻孔：过孔 0.3 + 安装孔 2.7 + 封装里的 THT 焊盘（XT60 2.7 / 电解 0.8）
    tools, order = {}, []
    for dia in [0.3, 2.7] + [p["drill"] for p in pads if p.get("drill")]:
        d = round(float(dia), 3)
        if d not in tools:
            tools[d] = f"T{len(tools) + 1:02d}"
            order.append(d)
    drill = ["M48", "METRIC,TZ"]
    drill += [f"{tools[d]}C{d:.3f}" for d in order]
    drill += ["%"]
    seen = set()
    tht = []
    for p in pads:
        if not p.get("drill"):
            continue
        key = (round(p["x"], 3), round(p["y"], 3))
        if key in seen:
            continue
        seen.add(key)
        tht.append(p)
    drill.append(tools[0.3])
    vseen = set()
    for v in vias:
        key = (round(v["x"], 3), round(v["y"], 3))
        if key in vseen:
            continue
        vseen.add(key)
        drill.append(f"X{v['x']:.3f}Y{v['y']:.3f}")
    drill.append(tools[2.7])
    for x, y in MOUNT_XY:
        drill.append(f"X{x:.3f}Y{y:.3f}")
    for p in tht:
        drill.append(tools[round(float(p["drill"]), 3)])
        drill.append(f"X{p['x']:.3f}Y{p['y']:.3f}")
    drill.append("M30")
    with open(os.path.join(root, "board.drl"), "w", encoding="utf-8") as f:
        f.write("\n".join(drill) + "\n")

    # BOM / CPL：BOM 用真实 MPN，不再生成 hash 假料号
    bom_lines = ["Comment,Designator,Footprint,MPN,Qty"]
    for c in NL.COMPONENTS:
        bom_lines.append(f'{c["value"]},{c["ref"]},{NL._real_fp(c["ref"], c["footprint"])},'
                         f'{mpn_of(c)},1')
    with open(os.path.join(root, "bom.csv"), "w", encoding="utf-8") as f:
        f.write("\n".join(bom_lines) + "\n")

    cpl_lines = ["Designator,Mid X,Mid Y,Layer,Rotation"]
    for c in NL.COMPONENTS:
        cpl_lines.append(f'{c["ref"]},{c["x"]:.2f},{c["y"]:.2f},{c["layer"]},{c["rot"]}')
    with open(os.path.join(root, "cpl.csv"), "w", encoding="utf-8") as f:
        f.write("\n".join(cpl_lines) + "\n")

    return {"board_mm": [BOARD_W, BOARD_H], "components": len(NL.COMPONENTS),
            "pads": len(pads), "holes": len(vseen) + len(MOUNT_XY) + len(tht),
            "vias": len(vseen), "tht_pads": len(tht), "traces_F": len(seg_f),
            "traces_B": len(seg_b), "nets": len(route.get("nets", [])),
            "gnd_pour": pour, "gnd_pour_F": pour_f,
            "apertures": {"copper": len(cu_ap), "mask": len(mask_ap), "paste": len(paste_ap)},
            "pad_geometry": "vendor (KiCad official footprints, IPC-7351B nominal)"}

def write_profile(path: str) -> None:
    save_json(path, {
        "name": "atlas-fc-2layer",
        "layers": 2,
        "units": "mm",
        "min_trace_mm": 0.1524,
        "min_space_mm": 0.1524,
        "min_hole_mm": 0.2,
        "min_annular_ring_mm": 0.13,
        "min_mask_dam_mm": 0.1,
        "edge_clearance_mm": 0.3,
        "max_board_mm": [300, 300],
        "max_holes": 400,
        "surface_finish": "ENIG",
        "impedance": False,
        "required_layers": ["top", "bottom", "mask_top", "mask_bottom",
                            "silk_top", "outline", "drill"],
        "delivery": ["top", "bottom", "outline", "drill", "bom", "cpl", "reports"],
    })


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="飞控板：原理图 + 网表 + 布线 + Gerber + 门禁")
    ap.add_argument("--work", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--reuse-route", action="store_true",
                    help="网表内容与布线参数和上次一致且 route.pass=true 时，跳过 pcb_route 重跑")
    args = ap.parse_args()

    work = os.path.abspath(args.work)
    board_dir = ensure_dir(os.path.join(work, "board"))
    run_dir = ensure_dir(os.path.join(work, "run"))
    sch_dir = ensure_dir(os.path.join(work, "schematic"))
    route_dir = ensure_dir(os.path.join(work, "route"))
    profile = os.path.join(work, "profile.json")
    netlist_path = os.path.join(work, "netlist.json")

    problems = NL.self_check()
    if problems:
        raise SystemExit("网表自检失败：" + "；".join(problems))
    netlist = write_netlist(netlist_path)
    write_profile(profile)
    lib = write_lib_and_parts(work, netlist)

    # B4 复核：封装原值 vs 板级焊盘（宽/高/掩膜/钢网四项），偏差应为 0
    placed = []
    for c in NL.components():
        res = FL.place_pads(c, c["_site_xy"] if c["ref"] in FL.SITE else None)
        placed.append({"ref": c["ref"], "pkg": res["pkg"], "pads": res["pads"],
                       "sha256": res["sha256"], "site": res["site"]})
    pad_verify = FL.verify_table(placed)
    pad_verify_path = os.path.join(work, "pad_verify.json")
    save_json(pad_verify_path, pad_verify)

    r_sch = subprocess.run([sys.executable, os.path.join(HERE, "pcb_schematic.py"),
                            "--out", sch_dir], capture_output=True, text=True)
    sch = load_json(os.path.join(sch_dir, "schematic.json"))
    route_json = os.path.join(route_dir, "route.json")
    # 布线缓存：整链每跑一遍都会进这里，而 0.0625 栅格下全板 A* 要 4–11 min。
    # 判据是「网表内容 + 布线参数」的摘要，不是文件时间戳（netlist.json 每次都会重写）；
    # 只有上次 pass=true 才复用，且下游 Gerber/DFM/DRC 仍按 route.json 全量重算。
    if args.reuse_route and route_cache_hit(route_dir, netlist_path):
        route_code, route_reused = 0, True
        print("[route] 复用 route.json（网表与布线参数未变、上次 pass=true）", flush=True)
    else:
        proc_route = subprocess.run([sys.executable, os.path.join(HERE, "pcb_route.py"),
                                     "--out", route_dir, *ROUTE_ARGS],
                                    capture_output=True, text=True)
        route_code, route_reused = proc_route.returncode, False
        if route_code == 0:
            write_route_stamp(route_dir, netlist_path)
    route = load_json(route_json)
    info = write_board(board_dir, route)
    save_json(os.path.join(work, "gnd_pour.json"), info["gnd_pour"])

    zip_path = os.path.join(run_dir, "fab-package.zip")
    if os.path.exists(zip_path):
        os.remove(zip_path)
    pipeline = os.path.join(PCB_SCRIPTS, "pipeline.py")
    proc = subprocess.run([sys.executable, pipeline, "--input", board_dir,
                           "--profile", profile, "--run-dir", run_dir,
                           "--parts", lib["parts"],
                           "--zip", zip_path],
                          cwd=PCB_SCRIPTS, capture_output=True, text=True)

    gates = load_json(os.path.join(run_dir, "gates.json")) \
        if os.path.exists(os.path.join(run_dir, "gates.json")) else {}
    dfm = load_json(os.path.join(run_dir, "dfm.json")) \
        if os.path.exists(os.path.join(run_dir, "dfm.json")) else {}
    intake = load_json(os.path.join(run_dir, "intake.json")) \
        if os.path.exists(os.path.join(run_dir, "intake.json")) else {}
    gerber = load_json(os.path.join(run_dir, "gerber_check.json")) \
        if os.path.exists(os.path.join(run_dir, "gerber_check.json")) else {}
    lib_audit = load_json(os.path.join(run_dir, "lib_audit.json")) \
        if os.path.exists(os.path.join(run_dir, "lib_audit.json")) else {}
    render = load_json(os.path.join(run_dir, "render", "render.json")) \
        if os.path.exists(os.path.join(run_dir, "render", "render.json")) else {}

    erc_sum = sch.get("summary") or {}
    route_ok = bool(route.get("pass"))
    open_items = []
    if not gates.get("pass"):
        open_items.append("pcb-output 门禁未通过：" + ", ".join(gates.get("blocked_by", [])))
    if not erc_sum.get("pass"):
        open_items.append("ERC 未全过：" + ", ".join(
            c["id"] for c in sch.get("erc", []) if c.get("status") == "fail"))
    if not route_ok:
        open_items.append("布线未 100% 完成：" + ", ".join(
            f'{f["net"]} {f.get("edge", "")}' for f in (route.get("failures") or [])[:4]))
    open_items.append("U1/U2（0.5 mm pitch）/ U3（0.65 mm pitch）的 land pattern 位置未上板："
                      "本链布线器 0.0625 栅格 / 0.1524-0.1524 规则下这类细间距逃逸不可达，"
                      "仍用 2.5 mm 建模站点；焊盘尺寸/掩膜/钢网取官方封装原值，"
                      "位置差值见 pad_verify.json row.site")
    open_items.append("U4（SOIC-8-1EP）的 EP 铜未落：EP 居中会封死 8 个脚的逃逸通道，"
                      "只保留钢网开窗，热焊盘留待 4 层版")
    open_items.append("THT 焊盘（J2 XT60 2.7 / C3 φ0.8）铜箔只落 F 层并出钻孔，"
                      "背面铜与反焊盘未建模；JST/XT60 的机械固定脚未落铜")
    open_items.append("未打样：无实物板，板级物理测试标 gap（首件/上电/示波器规程见 test/）")

    payload = {
        "schema": "productchain/pcb@1",
        "generated_at": now_iso(),
        "board": info,
        "profile": profile,
        "gerber_dir": board_dir,
        "files": sorted(os.listdir(board_dir)),
        "run_dir": run_dir,
        "netlist": netlist_path,
        "lib": lib,
        "pad_verify": {
            "pass": pad_verify["pass"],
            "worst_delta_mm": pad_verify["worst_delta_mm"],
            "tolerance_mm": pad_verify["tolerance_mm"],
            "footprints": len(pad_verify["rows"]),
            "site": [r["ref"] for r in pad_verify["rows"] if r["site"]],
            "json": pad_verify_path,
        },
        "parts_audit": {
            "pass": lib_audit.get("pass"),
            "parts": lib_audit.get("parts"),
            "counts": lib_audit.get("counts"),
            "json": os.path.join(run_dir, "lib_audit.json"),
        },
        "render": {
            "pass": render.get("pass"),
            "layers": render.get("layers_rendered"),
            "bounds_mm": render.get("bounds_mm"),
            "artifacts": render.get("artifacts"),
            "json": os.path.join(run_dir, "render", "render.json"),
        },
        "schematic": {"dir": sch_dir, "pass": erc_sum.get("pass"),
                      "hard": f'{erc_sum.get("hard_pass")}/{erc_sum.get("hard_total")}',
                      "soft": f'{erc_sum.get("soft_pass")}/{erc_sum.get("soft_total")}',
                      "json": os.path.join(sch_dir, "schematic.json"),
                      "svg": os.path.join(sch_dir, "schematic.svg"),
                      "net": os.path.join(sch_dir, f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}.net'),
                      "exit_code": r_sch.returncode},
        "route": {"dir": route_dir, "pass": route_ok,
                  "coverage": route.get("coverage"), "stats": route.get("stats"),
                  "verify": route.get("verify"), "failures": route.get("failures"),
                  "reused": route_reused, "exit_code": route_code},
        "exit_code": proc.returncode,
        "gate_pass": bool(gates.get("pass")),
        "gates": gates.get("gates", []),
        "intake_pass": intake.get("pass"),
        "gerber_pass": gerber.get("pass"),
        "dfm_pass": dfm.get("pass"),
        "dfm_violations": [v["id"] for v in dfm.get("violations", [])],
        "zip": zip_path if os.path.exists(zip_path) else None,
        "zip_sha256": sha256_file(zip_path) if os.path.exists(zip_path) else None,
        "bom_sha256": sha256_file(os.path.join(board_dir, "bom.csv")),
        "stdout_tail": proc.stdout.strip().splitlines()[-6:],
        "open_items": open_items,
    }
    save_json(args.out, payload)
    print(json.dumps({"pass": payload["gate_pass"] and bool(erc_sum.get("pass")) and route_ok,
                      "erc": erc_sum.get("pass"), "route": route_ok,
                      "dfm": payload["dfm_pass"], "zip": bool(payload["zip"]),
                      "violations": payload["dfm_violations"]},
                     ensure_ascii=False, indent=2))
    return 0 if (payload["gate_pass"] and erc_sum.get("pass") and route_ok) else 1


if __name__ == "__main__":
    raise SystemExit(main())