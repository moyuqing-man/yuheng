"""从引脚级网表唯一事实源导出原理图级产物：schematic.json / atlas4.net / schematic.svg + ERC。

数据全部取自 netlist_source.py（COMPONENTS / NETS / pads() / net_table()），本脚本不复制
任何器件坐标、引脚或网络成员，ERC 的每一项都在运行时现算，因此故意写错一个脚就能红。

产物：
  schematic.json   schema productchain/schematic@1
  atlas4.net       KiCad 风格 s-expression 网表（自建导出，非 eeschema 原生）
  schematic.svg    符号式原理图：器件方框 + 引脚名 + 网络标签（KiCad 全局标签语义）+ 图例

口径：焊盘 = 引脚组（LQFP-64 等未逐脚展开），网络连接用「同名标签即同网」表达，
不是可投产的标准图框，也没有符号库与封装库。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import importlib
import netlist_source as _default_ns
ns = importlib.import_module(os.environ.get("PRODUCTCHAIN_NETLIST", "netlist_source")) \
    if os.environ.get("PRODUCTCHAIN_NETLIST") else _default_ns
from pc_core import ensure_dir, now_iso, save_json, utf8_stdout
from sim_common import info_row, row, summarize

SCHEMA = "productchain/schematic@1"
TITLE = "ATL-FC4 功能原理图（引脚级网表导出，非标准图框）"
MODELING = ("焊盘 = 引脚组：LQFP-64 / LGA-14 / USB-C 未逐脚展开（如 U1 的 \"1,2\" 是 VDD 两个脚）；"
            "未使用的脚写进 unplaced 并给出理由；网络用同名标签表达（KiCad 全局标签语义）。"
            "因此本图证明「引脚级网表自洽 + 布线可达」，不是可直接投产的标准原理图。")
SKU = (os.environ.get("PRODUCTCHAIN_SKU") or "atlas4").strip()
NET_FILE = f"{SKU}.net"

# ERC-6 判据阈值（口径可查，不是从结果反推）
DECOUP_MAX_UF = 1.0       # ≤1 µF 的电容算高频去耦
DECOUP_DIST_MM = 15.0     # 去耦电容到电源脚的最大曼哈顿距离
BULK_MIN_UF = 10.0        # 电源轨储能电容最小容值

POWER_OUT_ETYPES = ("power_out",)

NET_COLORS = {"VBAT": "#ff6b6b", "GND": "#9aa7bb", "+5V": "#ffbe4d",
              "VDD33": "#3ddc9a", "SW": "#ff9f43"}
PALETTE = ["#c792ea", "#f78fb3", "#7ee0e0", "#d4e157", "#ffab91", "#84d8ff",
           "#b0bec5", "#a5d6a7", "#f48fb1", "#b39ddb"]


# ----------------------------------------------------------------- 模型装配
def components() -> list:
    return ns.components()


def _cap_uf(value: str):
    """容值字符串 → µF；不是电容返回 None（'100nF'→0.1, '10uF'→10, '470uF'→470）。"""
    m = re.match(r"^\s*(\d+(?:\.\d+)?)\s*([pnumµ]?)F\s*$", str(value), re.I)
    if not m:
        return None
    x = float(m.group(1))
    scale = {"p": 1e-6, "n": 1e-3, "u": 1.0, "µ": 1.0, "m": 1e3, "": 1e6}[m.group(2).lower()]
    return x * scale


def _pins(comp: dict) -> list:
    return comp["pins"]


# --------------------------------------------------------------------- ERC
def build_checks(comps: list, nets: list) -> list:
    checks = []
    pads_all = ns.pads()
    pad_total = len(pads_all)
    nc_all = ns.nc_pins()
    unplaced = ns.unplaced_pins()
    net_names = {n["name"]: n for n in nets}

    checks.append(info_row(
        "ERC-0", "ERC", "建模口径", pad_total, "个焊盘",
        f"{len(comps)} 器件 / {pad_total} 焊盘（其中 NC {len(nc_all)}）/ "
        f"{len(nets)} 网络 / 未落焊盘脚 {len(unplaced)} 组",
        [MODELING,
         "NC = 有铜焊盘但不接任何网络，必须在引脚表里写明理由",
         "未落焊盘脚 = 引脚存在但不画铜焊盘，必须写明理由（焊盘数不足以在 60×45 双层板上布通）"],
        "netlist_source.py COMPONENTS 引脚表"))

    # ERC-1：焊盘归属唯一且网络已登记
    bad_net = []
    members = {}
    for n in nets:
        for nd in n["nodes"]:
            members.setdefault((nd["ref"], nd["pin"]), []).append(n["name"])
    dups = [f"{r}.{p}" for (r, p), v in members.items() if len(v) > 1]
    for pd in pads_all:
        if pd["net"] is not None and pd["net"] not in net_names:
            bad_net.append(f'{pd["ref"]}.{pd["pin"]}→{pd["net"]}')
    owned = sum(1 for p in pads_all if p["net"] is not None)
    checks.append(row(
        "ERC-1", "ERC", "焊盘归属唯一且网络已登记",
        "P_owned + P_nc = P_total；重复归属 0；未登记网络 0",
        f'{pad_total} 焊盘 = {owned} 接网 + {len(nc_all)} NC；重复 {len(dups)}、'
        f'未登记网络 {len(bad_net)}'
        + (f'（{", ".join(dups[:4])}）' if dups else "")
        + (f'（{", ".join(bad_net[:4])}）' if bad_net else ""),
        owned, "个", f'= {owned} 且 NC {len(nc_all)} 均有理由',
        (not dups) and (not bad_net) and owned + len(nc_all) == pad_total
        and all(p["reason"].strip() for p in nc_all), "hard",
        ["焊盘全集由引脚表展开，网络成员由同一张表的 net 字段反推，天然一一对应；"
         "本条抓的是「网络名打错 / NC 忘记写理由 / 引脚被展开两次」"],
        "netlist_source.py pads() + net_table() + nc_pins()"))

    # ERC-2：每个网络 ≥2 个焊盘
    thin = {n["name"]: n["count"] for n in nets if n["count"] < 2}
    min_pins = min((n["count"] for n in nets), default=0)
    checks.append(row(
        "ERC-2", "ERC", "每个网络 ≥2 个焊盘",
        "N_min = min(len(net.pins))",
        f"{len(nets)} 网，最小 {min_pins} 脚（" + ", ".join(
            f'{n["name"]}={n["count"]}' for n in sorted(nets, key=lambda x: x["count"])[:5])
        + "…）" + (f'；不足 2 脚：{", ".join(f"{k}({v})" for k, v in thin.items())}' if thin else ""),
        min_pins, "个/网", "≥ 2 个/网（少于 2 即悬空）",
        not thin, "hard",
        ["单端网络意味着该脚没有对端，物理上无法成网"],
        "netlist_source.py net_table() 计数"))

    # ERC-3：引脚电压域 = 网络电压域
    mismatch = []
    for n in nets:
        for nd in n["nodes"]:
            pd = ns.device(nd["ref"])["pins"]
            dom = next(p["domain"] for p in pd if p["pin"] == nd["pin"])
            if dom != n["domain"]:
                mismatch.append(f'{nd["ref"]}.{nd["pin"]}:{dom}≠{n["domain"]}({n["name"]})')
    checks.append(row(
        "ERC-3", "ERC", "引脚电压域 = 网络电压域",
        "M = |{(pin,net) : domain(pin) ≠ domain(net)}|",
        f"逐引脚比对 {sum(n['count'] for n in nets)} 个节点；不一致 {len(mismatch)} 处"
        + (f'：{"; ".join(mismatch[:5])}' if mismatch else ""),
        len(mismatch), "处", "= 0 处",
        not mismatch, "hard",
        ["GND 引脚只能落在 GND 网络；3V3 引脚不得挂到 5V/VBAT 网络；信号脚域为 SIG"],
        "netlist_source.py 引脚 domain vs NETS domain"))

    # ERC-4：电源树唯一输入源 + 所有电源域可达
    power_nets = [n for n in nets if n["role"] == "power"]
    power_names = {n["name"] for n in power_nets}
    sources = []      # 连接器上的电源输出脚 = 电池/外部输入
    for c in comps:
        if not c["ref"].startswith("J"):
            continue
        for p in _pins(c):
            if p["etype"] in POWER_OUT_ETYPES and p["net"]:
                sources.append((c["ref"], p["pin"], p["name"], p["net"]))

    edges = []        # (from_net, to_net, via_ref)
    for c in comps:
        ins = [p for p in _pins(c) if p["etype"] == "power_in" and p["net"]]
        outs = [p for p in _pins(c) if p["etype"] in ("power_out", "output")
                and p["net"] and ns.NET_DOMAIN.get(p["net"]) in ns.POWER_DOMAINS]
        for i in ins:
            for o in outs:
                if i["net"] != o["net"]:
                    edges.append((i["net"], o["net"], c["ref"]))
        connected = [p for p in _pins(c) if p["net"]]
        if len(connected) == 2 and c["layout"] == "row":
            a, b = connected
            if (ns.NET_DOMAIN.get(a["net"]) in ns.POWER_DOMAINS
                    and ns.NET_DOMAIN.get(b["net"]) in ns.POWER_DOMAINS
                    and a["net"] != b["net"]):
                edges.append((a["net"], b["net"], c["ref"]))

    roots = sorted({s[3] for s in sources})
    reach, frontier = set(roots), list(roots)
    while frontier:
        cur = frontier.pop()
        for a, b, _r in edges:
            if a == cur and b not in reach:
                reach.add(b)
                frontier.append(b)
            if b == cur and a not in reach:      # 无源件（电感/0Ω）双向导通
                reach.add(a)
                frontier.append(a)
    missing = sorted(power_names - reach)
    checks.append(row(
        "ERC-4", "ERC", "电源树：唯一输入源 + 全电源域可达",
        "|sources| = 1 且 ∀D∈power: D ∈ reachable(source)",
        ("电源网 " + ", ".join(sorted(power_names))
         + "；输入源 " + (", ".join(f'{r}.{p}({name})→{net}' for r, p, name, net in sources) or "无")
         + "；变换链 " + ("；".join(f'{r}: {a}→{b}' for a, b, r in edges) or "无")
         + (f"；不可达：{', '.join(missing)}" if missing
            else f"；可达 {len(reach & power_names)}/{len(power_names)} 个电源网")),
        len(reach & power_names), "个网",
        f"= {len(power_names)} 且输入源唯一（连接器上的 power_out 脚）",
        (len(roots) == 1) and not missing, "hard",
        ["输入源由「连接器 J* 上的 power_out 引脚」自动识别，不在代码里写死 VBAT",
         "变换器/无源件把电源网连成图：buck 的 VIN→SW（U4）、电感 SW→+5V（L1）、"
         "LDO 的 VIN→VOUT（U5）；摘掉任一器件该网即不可达"],
        "netlist_source.py 引脚 etype + 网络域 + 器件互连图"))

    # ERC-5：GND 覆盖所有 ground 引脚
    gnd_nets = {n["name"]: n for n in nets if n["role"] == "ground"}
    declared = [(c["ref"], p) for c in comps for p in _pins(c) if p["etype"] == "ground"]
    uncovered = [f'{r}.{p["pin"]}' for r, p in declared
                 if p["net"] not in gnd_nets]
    checks.append(row(
        "ERC-5", "ERC", "GND 覆盖所有 ground 引脚",
        "C = |{pin : etype=ground} ∩ GND_net|",
        f"声明 ground 引脚 {len(declared)} 个，落在 {'/'.join(gnd_nets) or '（无）'} 上 "
        f"{len(declared) - len(uncovered)} 个"
        + (f"；未覆盖 {', '.join(uncovered)}" if uncovered else ""),
        len(declared) - len(uncovered), "个", f"= {len(declared)} 个",
        not uncovered, "hard",
        ["GND 网络以 role=ground 认定，不按网名匹配"],
        "netlist_source.py 引脚 etype=ground"))

    # ERC-6：去耦与储能（按 IC 电源脚逐个核算距离）
    caps = []
    for c in comps:
        uf = _cap_uf(c["value"])
        if uf is None:
            continue
        on = [(p, ns.NET_DOMAIN.get(p["net"])) for p in _pins(c) if p["net"]]
        pnets = {p["net"] for p in _pins(c) if p["net"] and p["net"] not in gnd_nets}
        if len(on) == 2 and pnets and any(p["net"] in gnd_nets for p in _pins(c)):
            caps.append({"ref": c["ref"], "value": c["value"], "uf": uf,
                         "net": sorted(pnets)[0],
                         "pads": [(p["x"], p["y"]) for p in _pins(c) if p["net"] in pnets]})

    rows_dec = []
    for c in comps:
        for p in _pins(c):
            if p["etype"] != "power_in" or not p["net"]:
                continue
            cand = [k for k in caps if k["net"] == p["net"] and k["uf"] <= DECOUP_MAX_UF]
            best, bd = None, 1e18
            for k in cand:
                d = min(abs(px - p["x"]) + abs(py - p["y"]) for px, py in k["pads"])
                if d < bd:
                    best, bd = k, d
            rows_dec.append({"ref": c["ref"], "pin": p["pin"], "name": p["name"],
                             "net": p["net"], "cap": best["ref"] if best else None,
                             "dist_mm": round(bd, 2) if best else None})
    uncovered_dec = [r for r in rows_dec if r["cap"] is None or r["dist_mm"] > DECOUP_DIST_MM]
    bulk = {}
    for k in caps:
        if k["uf"] >= BULK_MIN_UF:
            bulk.setdefault(k["net"], []).append(f'{k["ref"]}({k["value"]})')
    bulk_need = [n["name"] for n in power_nets if n["name"] != "SW"]
    bulk_missing = [n for n in bulk_need if n not in bulk]
    checks.append(row(
        "ERC-6", "ERC", "去耦与储能（按 IC 电源脚逐个核算）",
        f"∀power_in 脚: ∃C≤{DECOUP_MAX_UF:g}µF 且曼哈顿距离 ≤{DECOUP_DIST_MM:g}mm；"
        f"∀电源轨: ∃C≥{BULK_MIN_UF:g}µF",
        f"{len(rows_dec)} 个电源脚："
        + "、".join(f'{r["ref"]}.{r["pin"]}→{r["cap"] or "无"}({r["dist_mm"]}mm)'
                    for r in rows_dec)
        + "；储能 " + ("、".join(f"{k}={v}" for k, v in sorted(bulk.items())) or "无"),
        len(rows_dec) - len(uncovered_dec), "个脚",
        f"= {len(rows_dec)} 个脚（每个电源脚一颗去耦）且 {len(bulk_need)} 条电源轨都有 ≥"
        f"{BULK_MIN_UF:g}µF",
        (not uncovered_dec) and (not bulk_missing), "hard",
        [f"去耦判定：容值 ≤{DECOUP_MAX_UF:g}µF、一端在电源网、另一端在 GND 的电容；"
         f"距离按焊盘中心曼哈顿距离，阈值 {DECOUP_DIST_MM:g} mm",
         "储能判定：同一电源网（SW 开关节点除外）至少一颗 ≥10 µF 的电容"],
        "netlist_source.py 容值字段 + 引脚坐标 + 网络成员"))

    # ERC-7：无跨电源域短接
    mixed, max_dom = [], 0
    for n in nets:
        doms = {ns.device(nd["ref"])["pins"][0]["domain"] for nd in n["nodes"][:0]}
        for nd in n["nodes"]:
            doms |= {p["domain"] for p in ns.device(nd["ref"])["pins"] if p["pin"] == nd["pin"]}
        doms = {d for d in doms if d in ns.POWER_DOMAINS}
        max_dom = max(max_dom, len(doms))
        if len(doms) > 1:
            mixed.append(f'{n["name"]}:{"/".join(sorted(doms))}')
    checks.append(row(
        "ERC-7", "ERC", "无跨电源域短接",
        "for each net: |set(power_domain(pin))| ≤ 1",
        f"{len(nets)} 网中单网最大电源域数 {max_dom}"
        + (f'；混域网络：{", ".join(mixed)}' if mixed else "；无混域"),
        max_dom, "个域/网", "≤ 1 个域/网",
        not mixed, "hard",
        ["同一网络里出现两个 power 域即为短接（例如 VBAT 与 3V3 被连到一起）"],
        "netlist_source.py 网络成员 + 引脚域"))

    # ERC-8：电源/地脚归属合法（不得 NC、不得挂信号网）
    bad = []
    for c in comps:
        for p in _pins(c):
            if p["etype"] == "power_in":
                if not p["net"] or ns.NET_DOMAIN.get(p["net"]) not in ns.POWER_DOMAINS:
                    bad.append(f'{c["ref"]}.{p["pin"]}({p["name"]})→{p["net"] or "NC"}')
            if p["etype"] == "ground" and (not p["net"] or p["net"] not in gnd_nets):
                bad.append(f'{c["ref"]}.{p["pin"]}({p["name"]})→{p["net"] or "NC"}')
    n_pw = sum(1 for c in comps for p in _pins(c) if p["etype"] in ("power_in", "ground"))
    checks.append(row(
        "ERC-8", "ERC", "电源/地脚不得悬空或挂信号网",
        "∀pin(etype∈{power_in,ground}): net ∈ power_nets / GND",
        f"{n_pw} 个电源/地脚逐个核对；非法 {len(bad)} 个"
        + (f'：{", ".join(bad[:5])}' if bad else ""),
        len(bad), "个", "= 0 个",
        not bad, "hard",
        ["电源脚声明为 NC 或落到 SIG 网络即为设计错误（器件不会工作）"],
        "netlist_source.py 引脚 etype + 网络域"))

    # ERC-9：NC 声明完整性
    no_reason = [f'{p["ref"]}.{p["pin"]}' for p in nc_all if not p["reason"].strip()]
    leaked = [f'{p["ref"]}.{p["pin"]}' for p in nc_all
              if (p["ref"], p["pin"]) in members]
    unpl_no_reason = [f'{u["ref"]}:{u["pins"]}' for u in unplaced if not u["reason"].strip()]
    checks.append(row(
        "ERC-9", "ERC", "NC 必须显式声明理由",
        "∀pad(net=None): reason ≠ '' 且不在任何网络内；∀unplaced: reason ≠ ''",
        f"NC 焊盘 {len(nc_all)} 个（无理由 {len(no_reason)}、误入网络 {len(leaked)}）；"
        f"未落焊盘脚 {len(unplaced)} 组（无理由 {len(unpl_no_reason)}）",
        len(no_reason) + len(leaked) + len(unpl_no_reason), "处", "= 0 处",
        not (no_reason or leaked or unpl_no_reason), "hard",
        ["NC 不是「忘了连」，而是设计决定；理由为空或同时出现在网络里都判失败",
         "未落焊盘脚（unplaced）同样必须写理由，避免用「简化封装」当挡箭牌"],
        "netlist_source.py nc_pins() + unplaced_pins()"))

    # ERC-10：信号网驱动/负载
    bad_sig, sig_nets = [], 0
    for n in nets:
        if n["role"] != "signal":
            continue
        sig_nets += 1
        et = [(nd["ref"], nd["pin"], next(p["etype"] for p in ns.device(nd["ref"])["pins"]
                                          if p["pin"] == nd["pin"])) for nd in n["nodes"]]
        outs = [e for e in et if e[2] == "output"]
        loads = [e for e in et if e[2] in ("input", "tristate", "passive")]
        if len(outs) > 1:
            bad_sig.append(f'{n["name"]}:{len(outs)} 个推挽输出')
        elif outs and not loads:
            bad_sig.append(f'{n["name"]}: 有驱动无负载')
        elif not outs and not any(e[2] in ("bidir", "tristate") for e in et) and n["count"] < 2:
            bad_sig.append(f'{n["name"]}: 无源且单端')
    checks.append(row(
        "ERC-10", "ERC", "信号网：驱动唯一、负载存在",
        "∀sig_net: #output ≤ 1；若有 output 则 #load ≥ 1",
        f"{sig_nets} 个信号网逐个核对；违规 {len(bad_sig)} 个"
        + (f'：{", ".join(bad_sig[:5])}' if bad_sig else "（多输出总线按 tristate 建模，"
                                                          "如 SPI MISO 的两颗传感器 SDO）"),
        len(bad_sig), "个", "= 0 个",
        not bad_sig, "hard",
        ["推挽输出并接会烧驱动；只判拓扑，不判驱动能力与上下拉取值"],
        "netlist_source.py 引脚 etype"))
    return checks


# ------------------------------------------------------------------ 网表导出
def kicad_sexpr(comps: list, nets: list) -> str:
    def q(s) -> str:
        return '"' + str(s).replace('"', '\\"') + '"'

    lines = ["# 本文件为自建导出，非 KiCad 原生 eeschema 产出；仅供自检与版本比对",
             "# NC 焊盘不属于任何网络，故不出现在 (nets) 里，见 schematic.json nc[]",
             "(export (version D)", "  (components"]
    for c in comps:
        lines.append(f'    (comp (ref {q(c["ref"])}) (value {q(c["value"])}) '
                     f'(footprint {q(c["footprint"])}))')
    lines.append("  )")
    lines.append("  (nets")
    for i, net in enumerate(nets, start=1):
        lines.append(f'    (net (code {i}) (name {q(net["name"])})')
        for node in net["nodes"]:
            lines.append(f'      (node (ref {q(node["ref"])}) (pin {q(node["pin"])}) '
                         f'(pinfunction {q(node["name"])}))')
        lines.append("    )")
    lines.append("  )")
    lines.append(")")
    return "\n".join(lines) + "\n"


def sexpr_balance(text: str):
    depth, in_str, esc, max_depth = 0, False, False, 0
    for line in text.splitlines():
        if line.lstrip().startswith("#"):
            continue
        for ch in line:
            if in_str:
                if esc:
                    esc = False
                elif ch == "\\":
                    esc = True
                elif ch == '"':
                    in_str = False
                continue
            if ch == '"':
                in_str = True
            elif ch == "(":
                depth += 1
                max_depth = max(max_depth, depth)
            elif ch == ")":
                depth -= 1
                if depth < 0:
                    return False, "出现多余的 )"
    if in_str:
        return False, "字符串引号未闭合"
    if depth != 0:
        return False, f"括号未配平，剩余深度 {depth}"
    return True, f"配平 OK（最大嵌套 {max_depth} 层）"


# --------------------------------------------------------------------- SVG
def _esc(s) -> str:
    return (str(s).replace("&", "&amp;").replace("<", "&lt;")
            .replace(">", "&gt;").replace('"', "&quot;"))


def _net_color(name: str, idx: int) -> str:
    return NET_COLORS.get(name, PALETTE[idx % len(PALETTE)])


COLUMNS = [
    ("电源级（buck + LDO）", ["U4", "L1", "D2", "Cin", "C3", "C_bst", "R_c", "C_c",
                            "R1", "R2", "C_d4", "U5", "C_d5", "C_d6"]),
    ("主控 + 时钟/复位", ["U1", "C_d1", "Y1", "C_Y1a", "C_Y1b", "R_NRST", "C_NRST", "R_BOOT"]),
    ("传感器 + 指示", ["U2", "C_d2", "U3", "C_d3", "R_LED", "D1"]),
    ("连接器", ["J1", "J2", "J3", "J4", "J5", "J6", "J7", "J8", "R_CC1", "R_CC2"]),
]

ROW_H = 15.0
HEAD_H = 26.0
BOX_W = 188.0
STUB = 14.0
COL_GAP = 148.0
TOP = 96.0


def _symbol(comp: dict, x: float, y: float, net_idx: dict, out: list) -> float:
    pins = comp["pins"]
    rows = (len(pins) + 1) // 2
    h = HEAD_H + rows * ROW_H + 6.0
    out.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{BOX_W:.1f}" height="{h:.1f}" rx="4" '
               f'fill="#171c25" stroke="#5f6b82" stroke-width="1.1"/>')
    out.append(f'<text x="{x + 8:.1f}" y="{y + 15:.1f}" fill="#e8eaf0" font-size="11" '
               f'font-weight="bold">{_esc(comp["ref"])} · {_esc(comp["value"])}</text>')
    out.append(f'<text x="{x + BOX_W - 8:.1f}" y="{y + 15:.1f}" fill="#6b7689" font-size="7.5" '
               f'text-anchor="end">{_esc(comp["footprint"])}</text>')
    for i, p in enumerate(pins):
        row = i if i < rows else i - rows
        py = y + HEAD_H + row * ROW_H + 10.0
        left = i < rows
        sx1, sx2 = (x - STUB, x) if left else (x + BOX_W, x + BOX_W + STUB)
        out.append(f'<line x1="{sx1:.1f}" y1="{py:.1f}" x2="{sx2:.1f}" y2="{py:.1f}" '
                   f'stroke="#4d5566" stroke-width="0.9"/>')
        name_x = x + 7 if left else x + BOX_W - 7
        anchor = "start" if left else "end"
        out.append(f'<text x="{name_x:.1f}" y="{py + 2.6:.1f}" fill="#c9d1de" font-size="7.5" '
                   f'text-anchor="{anchor}">{_esc(p["name"])}</text>')
        if p["net"]:
            color = _net_color(p["net"], net_idx.get(p["net"], 0))
            lx = sx1 - 4 if left else sx2 + 4
            anchor = "end" if left else "start"
            out.append(f'<text x="{lx:.1f}" y="{py + 2.6:.1f}" fill="{color}" font-size="7.5" '
                       f'font-weight="bold" text-anchor="{anchor}">{_esc(p["net"])}</text>')
        else:
            lx = sx1 - 4 if left else sx2 + 4
            anchor = "end" if left else "start"
            out.append(f'<text x="{lx:.1f}" y="{py + 2.6:.1f}" fill="#79839a" font-size="7.5" '
                       f'text-anchor="{anchor}">NC</text>')
        out.append(f'<text x="{sx1 - 2 if left else sx2 + 2:.1f}" '
                   f'y="{py - 3.4:.1f}" fill="#59637a" font-size="5.6" '
                   f'text-anchor="{"end" if left else "start"}">{_esc(p["pin"])}</text>')
    return h


def build_svg(comps: list, nets: list, checks: list) -> str:
    net_idx = {n["name"]: i for i, n in enumerate(nets)}
    by_ref = {c["ref"]: c for c in comps}
    placed, cols = set(), []
    for title, refs in COLUMNS:
        items = [by_ref[r] for r in refs if r in by_ref]
        placed |= {r for r in refs if r in by_ref}
        cols.append((title, items))
    rest = [c for c in comps if c["ref"] not in placed]
    if rest:
        cols.append(("其他", rest))

    ML, MT = 40.0, TOP
    col_x, col_y, col_h = [], [], []
    x = ML
    for _title, items in cols:
        y = MT + 30.0
        for c in items:
            rows = (len(c["pins"]) + 1) // 2
            y += HEAD_H + rows * ROW_H + 6.0 + 14.0
        col_x.append(x)
        col_y.append(MT + 30.0)
        col_h.append(y)
        x += BOX_W + COL_GAP

    max_y = max(col_h) if col_h else MT + 400
    LGX = x + 10
    LGW = 300.0
    W = int(LGX + LGW + 30)
    H = int(max_y + 150)

    out = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" '
           f'viewBox="0 0 {W} {H}">',
           '<rect width="100%" height="100%" fill="#0f1115"/>',
           f'<text x="{ML:.0f}" y="40" fill="#e8eaf0" font-size="17" font-weight="bold" '
           f'font-family="Microsoft YaHei,Segoe UI,sans-serif">{_esc(TITLE)}</text>',
           f'<text x="{ML:.0f}" y="62" fill="#8b93a7" font-size="10.5" '
           f'font-family="Consolas,monospace">{len(comps)} 器件 / '
           f'{sum(len(c["pins"]) for c in comps)} 焊盘（NC {len(ns.nc_pins())}）/ {len(nets)} 网络 · '
           f'板 {ns.BOARD_W:g}×{ns.BOARD_H:g} mm · 数据源 netlist_source.py</text>',
           f'<text x="{ML:.0f}" y="78" fill="#6b7689" font-size="10" '
           f'font-family="Microsoft YaHei,Segoe UI,sans-serif">'
           f'同名网络标签即同一网络（KiCad 全局标签语义）；NC = 有铜焊盘但不接网，理由见 '
           f'schematic.json nc[]</text>']

    out.append('<g font-family="Consolas,monospace">')
    for (title, items), x0, y0 in zip(cols, col_x, col_y):
        out.append(f'<text x="{x0:.1f}" y="{y0 - 12:.1f}" fill="#7f8ba3" font-size="9.5" '
                   f'font-family="Microsoft YaHei,Segoe UI,sans-serif">{_esc(title)}</text>')
        y = y0
        for c in items:
            h = _symbol(c, x0, y, net_idx, out)
            y += h + 14.0
    out.append('</g>')

    # 图例：网络清单
    hard = [c for c in checks if c["severity"] == "hard"]
    soft = [c for c in checks if c["severity"] == "soft"]
    hpass = sum(1 for c in hard if c["status"] == "pass")
    spass = sum(1 for c in soft if c["status"] == "pass")
    ok = all(c["status"] == "pass" for c in hard)
    out.append(f'<text x="{LGX:.0f}" y="{MT + 20:.0f}" fill="#e8eaf0" font-size="12" '
               f'font-weight="bold" font-family="Microsoft YaHei,Segoe UI,sans-serif">'
               f'网络清单（脚数 / 电压域 / 角色）</text>')
    out.append('<g font-family="Consolas,monospace">')
    for i, n in enumerate(nets):
        y = MT + 44 + i * 15.5
        color = _net_color(n["name"], i)
        out.append(f'<rect x="{LGX:.0f}" y="{y - 8:.1f}" width="10" height="10" rx="2" '
                   f'fill="{color}"/>')
        out.append(f'<text x="{LGX + 18:.0f}" y="{y:.1f}" fill="{color}" font-size="9">'
                   f'{_esc(n["name"])}</text>')
        out.append(f'<text x="{LGX + 108:.0f}" y="{y:.1f}" fill="#c9d1de" font-size="8.5">'
                   f'{n["count"]} 脚</text>')
        out.append(f'<text x="{LGX + 148:.0f}" y="{y:.1f}" fill="#8b93a7" font-size="8.5">'
                   f'{_esc(n["domain"])} · {_esc(n["role"])}</text>')
    out.append('</g>')

    fy = max_y + 30
    rows = [
        (f'ERC：hard {hpass}/{len(hard)} · soft {spass}/{len(soft)} · '
         f'判定 {"PASS" if ok else "FAIL"}（逐条见 schematic.json erc[]）',
         "#3ddc9a" if ok else "#ff6b6b"),
        (f'网表：{NET_FILE}（KiCad 风格 s-expression，自建导出）· 节点 '
         f'{sum(n["count"] for n in nets)} 个 · NC 焊盘 {len(ns.nc_pins())} 个', "#8b93a7"),
        ("口径：焊盘 = 引脚组（未逐脚展开）；未落焊盘脚 3 组见 schematic.json unplaced[]；"
         "无阻抗/叠层/PI 仿真，未打样。", "#6b7689"),
    ]
    out.append('<g font-family="Microsoft YaHei,Segoe UI,sans-serif">')
    for i, (txt, color) in enumerate(rows):
        out.append(f'<text x="{ML:.0f}" y="{fy + i * 20:.0f}" fill="{color}" font-size="10.5">'
                   f'{_esc(txt)}</text>')
    out.append('</g>')
    out.append('</svg>')
    return "\n".join(out) + "\n"


# ---------------------------------------------------------------- 主流程
def build_payload(comps: list, nets: list) -> dict:
    checks = build_checks(comps, nets)
    return {
        "schema": SCHEMA,
        "generated_at": now_iso(),
        "title": TITLE,
        "board": {"w_mm": ns.BOARD_W, "h_mm": ns.BOARD_H},
        "modeling": MODELING,
        "sources": {"netlist": "netlist_source.py（COMPONENTS 引脚表 / NETS / pads() / net_table()）",
                    "row_schema": "sim_common.row / info_row / summarize"},
        "components": comps,
        "nets": nets,
        "nc": ns.nc_pins(),
        "unplaced": ns.unplaced_pins(),
        "erc": checks,
        "summary": summarize(checks, True,
                             "数据取自 netlist_source.py 唯一事实源，ERC 现算；"
                             "引脚级网表（焊盘=引脚组），未做 SI/PI 与打样"),
    }


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="ATL-FC4 原理图 / 网表 / ERC 导出（引脚级）")
    ap.add_argument("--out", default=os.path.join("work", "atlas4", "pcb", "schematic"))
    ap.add_argument("--svg", default="", help="schematic.svg 的另一份输出路径（可选）")
    args = ap.parse_args()

    problems = ns.self_check()
    comps = components()
    nets = ns.net_table()
    payload = build_payload(comps, nets)

    out_dir = ensure_dir(os.path.abspath(args.out))
    json_path = os.path.join(out_dir, "schematic.json")
    save_json(json_path, payload)

    net_text = kicad_sexpr(comps, nets)
    net_path = os.path.join(out_dir, NET_FILE)
    with open(net_path, "w", encoding="utf-8") as f:
        f.write(net_text)
    bal_ok, bal_note = sexpr_balance(net_text)

    svg_text = build_svg(comps, nets, payload["erc"])
    svg_path = os.path.join(out_dir, "schematic.svg")
    with open(svg_path, "w", encoding="utf-8") as f:
        f.write(svg_text)
    if args.svg:
        extra = os.path.abspath(args.svg)
        ensure_dir(os.path.dirname(extra))
        with open(extra, "w", encoding="utf-8") as f:
            f.write(svg_text)

    hard = [c for c in payload["erc"] if c["severity"] == "hard"]
    soft = [c for c in payload["erc"] if c["severity"] == "soft"]
    print(json.dumps({
        "pass": payload["summary"]["pass"],
        "hard": f'{sum(1 for c in hard if c["status"] == "pass")}/{len(hard)}',
        "soft": f'{sum(1 for c in soft if c["status"] == "pass")}/{len(soft)}',
        "components": len(comps), "pads": len(ns.pads()),
        "nc": len(ns.nc_pins()),
        "nets": {n["name"]: n["count"] for n in nets},
        "net_file": {"path": net_path, "balance": bal_note},
        "svg": svg_path,
        "netlist_self_check": problems,
        "erc_fail": [c["id"] for c in payload["erc"] if c["status"] == "fail"],
    }, ensure_ascii=False, indent=2))
    return 0 if payload["summary"]["pass"] and bal_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())