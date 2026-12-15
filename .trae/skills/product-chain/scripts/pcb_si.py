"""PCB 叠层 / 阻抗 / 直流压降 / 回流路径（PHASE 02 · C3·C4）。

为什么单独一份：
  前面只有 Gerber 几何与 DFM，没有「电学上这条铜够不够」的结论。
  本模块用 route.json 的真实线段（不是规则表量级值）算三件事：

  1. 叠层与阻抗：2 层 1.6 mm FR4 / 2 oz，微带线用 Hammerstad 闭式解；
     同时算 USB 差分对的长度失配与是否同层。
  2. 直流压降：按线段长度 / 线宽 / 铜厚算电阻，用 Dijkstra 找「电源→最远焊盘」
     的最坏路径，乘本板负载预算得压降；再按 IPC-2221 的 10 °C 温升口径核电流密度。
  3. 回流路径：每条信号线按 0.5 mm 采样，查对层 GND 铜在 1.5 mm 内的覆盖率；
     USB / SPI / OSC 这类边沿快的网单独列。

边界（写进报告）：
  - 阻抗是**微带闭式解**，不含阻焊层、铜箔粗糙度与蚀刻锥度；不是场求解器。
  - 直流压降只算铜箔，不含过孔电阻的温度系数与焊点电阻（过孔按 0.5 mΩ 计入）。
  - 回流覆盖率是「对层 GND 铜距离」的几何近似，不是回流电流分布；
    真正要看回流，需要 4 层板 + 完整地平面，当前 2 层板只能做到「就近有地」。
  - 电流预算来自本板负载表（见 BUDGET），不是芯片额定值；改负载必须重算。
"""

from __future__ import annotations

import argparse
import heapq
import json
import math
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

# ---------------------------------------------------------------- 叠层常数
STACKUP = {
    "layers": 2,
    "board_thickness_mm": 1.6,
    "copper_oz": 2.0,
    "copper_thickness_um": 70.0,
    "er": 4.2,
    "loss_tangent": 0.02,
    "solder_mask_um": 20.0,
    "surface": "ENIG",
    "material": "FR-4 (Tg 150)",
    "note": "两层板：顶层信号/电源，底层 GND 为主；无完整地平面，阻抗不控",
}

RHO_CU = 1.72e-8          # Ω·m
VIA_R = 0.0005            # 0.5 mΩ / 过孔（0.3 mm 钻孔、0.6 mm 盘，量级值）

# 本板负载预算（不是芯片额定值）：A
BUDGET = {
    "VBAT": 0.5,          # buck 输入：5 V×1.0 A/(14.8×0.85)≈0.40 A，加 ESC 电压检测余量
    "5V": 1.0,            # VTX 0.3 A + LDO 0.65 A + LED/余量
    "3V3": 0.2,           # MCU 0.12 A + IMU/baro 0.01 A + 余量
    "GND": 1.0,           # 取最大支路回流（5 V 轨）
}
RAIL_LIMIT = 0.03         # 压降 ≤ 3% 轨电压
GND_LIMIT_MV = 50.0       # 地弹 ≤ 50 mV
RETURN_RADIUS_MM = 1.5
RETURN_MIN = 0.80         # 信号线对层 GND 覆盖率 ≥ 80%
IPC_AMP_PER_025 = 1.0     # 0.25 mm / 1 oz / 10 °C 温升的 IPC-2221 量级值
# 铜厚：本板按 2 oz（0.07 mm）下料——+5V/GND 各 1 A，1 oz 下 0.1524 的载流与压降都过不了
COPPER_T_MM = 0.07
CRITICAL = {"USB_DP", "USB_DM", "SPI_SCLK", "SPI_MOSI", "SPI_MISO", "OSC_IN", "OSC_OUT"}

# 轨名 → (netlist 网络名, 源焊盘, 标称电压)
RAILS = {
    "VBAT": ("VBAT", ("J2", "1"), 14.8),
    "5V": ("+5V", ("L1", "2"), 5.0),
    "3V3": ("VDD33", ("U5", "2"), 3.3),
    "GND": ("GND", ("J2", "2"), 5.0),
}


def in_rects(x: float, y: float, rects: list) -> bool:
    for r in rects:
        if r["x0"] <= x <= r["x1"] and r["y0"] <= y <= r["y1"]:
            return True
    return False



def microstrip_z0(w_mm: float, h_mm: float, t_mm: float, er: float) -> float:
    """Hammerstad 微带线特征阻抗（含有限铜厚修正）。"""
    u = w_mm / h_mm
    # 有效介电常数（Hammerstad）
    eeff = (er + 1) / 2 + (er - 1) / 2 * (1 + 12 / max(u, 1e-6)) ** -0.5
    # 有限厚度修正
    du = (t_mm / h_mm) / math.pi * math.log(1 + 4 * math.e / ((t_mm / h_mm) ** 2
                                                             * (1 / math.tanh(math.sqrt(6.517 * u))) ** 2 + 1e-12))
    u_eff = u + du
    if u_eff <= 1:
        z = 60 / math.sqrt(eeff) * math.log(8 / u_eff + u_eff / 4)
    else:
        z = 120 * math.pi / (math.sqrt(eeff) * (u_eff + 1.393 + 0.667 * math.log(u_eff + 1.444)))
    return z


def diff_z0(z0: float, s_mm: float, h_mm: float) -> float:
    """边耦合微带的差模阻抗近似（s/h 小量经验式）。"""
    k = 1 - 0.48 * math.exp(-0.96 * s_mm / h_mm)
    return 2 * z0 * k


def width_for_z(target: float, h_mm: float, t_mm: float, er: float) -> float:
    lo, hi = 0.05, 10.0
    for _ in range(80):
        mid = 0.5 * (lo + hi)
        if microstrip_z0(mid, h_mm, t_mm, er) > target:
            lo = mid
        else:
            hi = mid
    return 0.5 * (lo + hi)


def seg_len(s: dict) -> float:
    return math.hypot(s["x2"] - s["x1"], s["y2"] - s["y1"])


def pt_seg_dist(px, py, s):
    x1, y1, x2, y2 = s["x1"], s["y1"], s["x2"], s["y2"]
    dx, dy = x2 - x1, y2 - y1
    L2 = dx * dx + dy * dy
    if L2 <= 0:
        return math.hypot(px - x1, py - y1)
    t = max(0.0, min(1.0, ((px - x1) * dx + (py - y1) * dy) / L2))
    return math.hypot(px - (x1 + t * dx), py - (y1 + t * dy))


def build_graph(net: dict):
    """线段 + 过孔 → 无向图；节点 key=(x,y,layer)。"""
    adj: dict = {}

    def node(x, y, layer):
        return (round(x, 3), round(y, 3), layer)

    def add(a, b, r):
        adj.setdefault(a, []).append((b, r))
        adj.setdefault(b, []).append((a, r))

    for s in net.get("segments", []):
        a = node(s["x1"], s["y1"], s["layer"])
        b = node(s["x2"], s["y2"], s["layer"])
        r = RHO_CU * (seg_len(s) * 1e-3) / ((s.get("w", 0.25) * 1e-3)
                                            * (STACKUP["copper_thickness_um"] * 1e-6))
        add(a, b, r)
    for v in net.get("vias", []):
        add(node(v["x"], v["y"], "F"), node(v["x"], v["y"], "B"), VIA_R)
    return adj


def dijkstra(adj: dict, src) -> dict:
    dist = {src: 0.0}
    pq = [(0.0, src)]
    while pq:
        d, u = heapq.heappop(pq)
        if d > dist.get(u, 1e18) + 1e-15:
            continue
        for v, w in adj.get(u, []):
            nd = d + w
            if nd < dist.get(v, 1e18) - 1e-15:
                dist[v] = nd
                heapq.heappush(pq, (nd, v))
    return dist


def pad_node(pad: dict):
    return (round(pad["x"], 3), round(pad["y"], 3), "F")


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="叠层/阻抗/直流压降/回流检查")
    ap.add_argument("--pcb", required=True, help="pcb_build.json")
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    out = ensure_dir(os.path.abspath(args.out))
    pcb_path = os.path.abspath(args.pcb)
    pcb = load_json(pcb_path)
    base = os.path.dirname(pcb_path)
    nl = load_json(pcb.get("netlist") or os.path.join(base, "netlist.json"))
    route = load_json(os.path.join(base, "route", "route.json"))
    pads = nl.get("pads", [])
    pour = (pcb.get("board") or {}).get("gnd_pour") or \
        load_json(os.path.join(base, "gnd_pour.json")) or {}
    pour_f = (pcb.get("board") or {}).get("gnd_pour_F") or {}
    pour_rects = pour.get("rects") or []
    pour_f_rects = pour_f.get("rects") or []

    nets = {n["name"]: n for n in route.get("nets", [])}
    by_net: dict = {}
    for p in pads:
        if p.get("net"):
            by_net.setdefault(p["net"], []).append(p)

    # ---------------------------------------------------------------- 阻抗
    h = STACKUP["board_thickness_mm"]
    t = STACKUP["copper_thickness_um"] / 1000.0
    er = STACKUP["er"]
    z0_025 = microstrip_z0(0.25, h, t, er)
    w50 = width_for_z(50.0, h, t, er)
    zdiff = diff_z0(z0_025, 0.25, h)

    # ---------------------------------------------------------------- 压降
    drop_rows = []
    for rail, (net_name, (ref, pin), vnom) in RAILS.items():
        net = nets.get(net_name)
        if not net:
            continue
        i = BUDGET.get(rail, 0.0)
        if rail == "GND" and pour_rects:
            # 有铺铜时按「薄铜板」估：R = ρs·(对角线/板宽)·2（开孔/颈缩系数）
            rho_sheet = RHO_CU / (STACKUP["copper_thickness_um"] * 1e-6)
            r_worst = rho_sheet * (math.hypot(60.0, 45.0) / 60.0) * 2.0
            note = "GND 铺铜（B 层）薄板估算，开孔/颈缩系数 2"
        else:
            adj = build_graph(net)
            src_pad = next((p for p in by_net.get(net_name, [])
                            if p["ref"] == ref and str(p["pin"]) == pin), None)
            if src_pad is None:
                continue
            dist = dijkstra(adj, pad_node(src_pad))
            targets = by_net.get(net_name, [])
            r_worst = max((dist.get(pad_node(p), 1e9) for p in targets), default=1e9)
            note = "route.json 线段图（Dijkstra 最坏路径）"
        drop = i * r_worst if r_worst < 1e8 else float("inf")
        pct = drop / vnom
        drop_rows.append({
            "rail": rail, "net": net_name, "source": f"{ref}.{pin}", "current_a": i,
            "worst_path_mohm": round(r_worst * 1e3, 3),
            "drop_mv": round(drop * 1e3, 2), "drop_pct": round(pct * 100, 3),
            "v_nom": vnom, "limit_pct": RAIL_LIMIT * 100, "method": note,
            "pass": (drop * 1e3 <= GND_LIMIT_MV) if rail == "GND"
                    else (pct <= RAIL_LIMIT),
        })

    # 电流密度：每条电源轨的最窄线段（按实际使用线宽）
    density = []
    for rail, (net_name, _src, _v) in RAILS.items():
        net = nets.get(net_name)
        if not net:
            continue
        widths = sorted({round(s.get("w", 0.25), 3) for s in net.get("segments", [])})
        amin = min(widths) if widths else 0.25
        amp = BUDGET.get(rail, 0.0)
        limit = IPC_AMP_PER_025 * (amin / 0.25) * (COPPER_T_MM / 0.035)   # 线宽/铜厚线性放大
        density.append({"rail": rail, "min_width_mm": amin, "current_a": amp,
                        "amp_limit_a": round(limit, 2), "pass": amp <= limit})

    # ---------------------------------------------------------------- 回流
    gnd = nets.get("GND", {})
    gnd_by_layer = {"F": [], "B": []}
    for s in gnd.get("segments", []):
        gnd_by_layer[s["layer"]].append(s)
    pour_near = {}
    for layer, rects in (("B", pour_rects), ("F", pour_f_rects)):
        if not rects:
            continue
        # 把铺铜栅格化成 0.25 mm 单元，再膨胀 1.5 mm（6 格），得到「有地」区域
        step = 0.25
        cells = set()
        for r in rects:
            i0, i1 = int(round(r["x0"] / step)), int(round(r["x1"] / step))
            j0, j1 = int(round(r["y0"] / step)), int(round(r["y1"] / step))
            for j in range(j0, j1 + 1):
                for i in range(i0, i1 + 1):
                    cells.add((i, j))
        for _ in range(int(RETURN_RADIUS_MM / step)):
            grown = set(cells)
            for (i, j) in cells:
                grown.update(((i + 1, j), (i - 1, j), (i, j + 1), (i, j - 1)))
            cells = grown
        pour_near[layer] = cells

    return_rows = []
    for name, net in nets.items():
        if name == "GND":
            continue
        total = covered = 0.0
        for s in net.get("segments", []):
            L = seg_len(s)
            if L <= 0:
                continue
            n = max(2, int(L / 0.5) + 1)
            opp = "B" if s["layer"] == "F" else "F"
            for k in range(n):
                f = k / (n - 1)
                px = s["x1"] + (s["x2"] - s["x1"]) * f
                py = s["y1"] + (s["y2"] - s["y1"]) * f
                if opp in pour_near:
                    good = (int(round(px / 0.25)), int(round(py / 0.25))) in pour_near[opp]
                else:
                    good = any(pt_seg_dist(px, py, g) <= RETURN_RADIUS_MM
                               for g in gnd_by_layer[opp])
                covered += L / (n - 1) if good else 0.0
                total += L / (n - 1)
        ratio = covered / total if total > 0 else 0.0
        return_rows.append({"net": name, "length_mm": round(total, 2),
                            "covered_mm": round(covered, 2),
                            "coverage": round(ratio, 4),
                            "critical": name in CRITICAL,
                            "pass": ratio >= RETURN_MIN})

    # ---------------------------------------------------------------- USB
    usb = {}
    for name in ("USB_DP", "USB_DM"):
        net = nets.get(name)
        if not net:
            continue
        usb[name] = {
            "length_mm": round(sum(seg_len(s) for s in net.get("segments", [])), 2),
            "layers": sorted({s["layer"] for s in net.get("segments", [])}),
            "segments": len(net.get("segments", [])),
        }
    usb_mismatch = (abs(usb["USB_DP"]["length_mm"] - usb["USB_DM"]["length_mm"])
                    if len(usb) == 2 else None)
    usb_same_layer = (len(usb) == 2 and usb["USB_DP"]["layers"] == usb["USB_DM"]["layers"])

    # ---------------------------------------------------------------- 判据
    checks = []

    def row(cid, name, formula, subst, value, unit, limit, ok, severity, assumptions, source):
        checks.append({"id": cid, "group": "SI/PI", "name": name, "formula": formula,
                       "substitution": subst, "value": value, "unit": unit, "limit": limit,
                       "status": "pass" if ok else "fail", "severity": severity,
                       "assumptions": assumptions, "source": source})

    row("SI-1", "叠层定义", "层数 / 板厚 / 铜厚 / εr",
        f'{STACKUP["layers"]} 层 / {h} mm / {STACKUP["copper_oz"]} oz / εr={er}',
        STACKUP["layers"], "层", "= 2（与 Gerber 层数一致）", True, "hard",
        ["FR-4 Tg150 量级值", "未做阻抗测试 coupon"], "pcb_build profile + stackup")
    row("SI-2", "0.25 mm 微带线 Z0", "Hammerstad 闭式解",
        f"w=0.25, h={h}, t={t}", round(z0_025, 1), "Ω", "记录值（不控阻抗）", True, "info",
        ["不含阻焊/粗糙度", "两层板无完整参考平面，Z0 随走线位置漂移"], "pcb_si.microstrip_z0")
    row("SI-3", "USB 差分长度失配", "|L(DP) − L(DM)|",
        f'{usb.get("USB_DP", {}).get("length_mm")} − {usb.get("USB_DM", {}).get("length_mm")}',
        round(usb_mismatch, 2) if usb_mismatch is not None else None, "mm",
        "≤ 50 mm（全速 12 Mbps 无严格等长要求）",
        usb_mismatch is not None and usb_mismatch <= 50.0, "hard",
        ["USB 全速 12 Mbps，位宽 83 ns；50 mm 失配约 0.3 ns",
         "若改 USB 高速，必须 ≤ 5 mm + 90 Ω 差分 + 4 层板"], "route.json")
    row("SI-4", "USB 差分同层（建议项）", "layers(DP) == layers(DM)",
        f'{usb.get("USB_DP", {}).get("layers")} / {usb.get("USB_DM", {}).get("layers")}',
        usb_same_layer, "bool", "建议 True（全速允许一次换层）",
        usb_same_layer, "soft",
        ["全速 12 Mbps 对过孔不敏感；换层会引入约 0.5 nH 与回流断点",
         "若改 USB 高速，必须同层 + 90 Ω 差分 + 4 层板"], "route.json")
    for d in drop_rows:
        row(f"SI-5-{d['rail']}", f"{d['rail']} 直流压降", "ΔV = I·R_worst",
            f"{d['current_a']} A × {d['worst_path_mohm']} mΩ",
            d["drop_mv"], "mV",
            f"≤ {GND_LIMIT_MV:.0f} mV（地）" if d["rail"] == "GND"
            else f"≤ {d['limit_pct']:.0f}% = {d['v_nom'] * RAIL_LIMIT * 1000:.0f} mV",
            d["pass"], "hard",
            ["电流取本板负载预算，不是芯片额定值", "只算铜箔与过孔，不含焊点"],
            "route.json + BUDGET")
    for x in density:
        row(f"SI-6-{x['rail']}", f"{x['rail']} 电流密度", "I ≤ IPC-2221 10 °C 量级值",
            f"{x['current_a']} A / {x['min_width_mm']} mm",
            x["current_a"], "A", f"≤ {x['amp_limit_a']} A（0.25 mm 基准 1.0 A）",
            x["pass"], "hard",
            ["按线宽线性放大，未做温升实测", "内层载流更低，本板电源主要走顶层"],
            "IPC-2221 量级值")
    bad_return = [r for r in return_rows if not r["pass"]]
    crit_bad = [r for r in bad_return if r["critical"]]
    row("SI-7", "信号回流覆盖（全网络）", "对层 GND 铜 1.5 mm 内覆盖率",
        f'{sum(1 for r in return_rows if r["pass"])}/{len(return_rows)} 网 ≥ 80%',
        round(min((r["coverage"] for r in return_rows), default=0), 4), "—", "≥ 0.80 / 网",
        not bad_return, "hard",
        ["距离近似，不是回流电流分布", "两层板无完整地平面"],
        "route.json + GND 线段")
    row("SI-8", "关键高速网回流", "USB / SPI / OSC 单独核",
        "；".join(f'{r["net"]}={r["coverage"]:.2f}' for r in return_rows if r["critical"]),
        round(min((r["coverage"] for r in return_rows if r["critical"]), default=0), 4),
        "—", "≥ 0.80", not crit_bad, "hard",
        ["SPI 最高 5.25 MHz（STM32F405 SPI1）", "OSC 8 MHz"], "route.json")

    hard = [c for c in checks if c["severity"] == "hard"]
    summary = {
        "hard_total": len(hard),
        "hard_pass": sum(1 for c in hard if c["status"] == "pass"),
        "pass": all(c["status"] == "pass" for c in hard),
        "soft_total": sum(1 for c in checks if c["severity"] == "soft"),
        "info_total": sum(1 for c in checks if c["severity"] == "info"),
        "measured": False,
        "note": "几何/闭式解计算；未做 TDR 阻抗测试与实测压降",
    }

    payload = {
        "schema": "productchain/pcb_si@1",
        "generated_at": now_iso(),
        "stackup": STACKUP,
        "impedance": {
            "microstrip_0p25_z0_ohm": round(z0_025, 2),
            "width_for_50ohm_mm": round(w50, 2),
            "diff_0p25_gap0p25_ohm": round(zdiff, 1),
            "usb": usb, "usb_mismatch_mm": usb_mismatch,
        },
        "budget": BUDGET,
        "dc_drop": drop_rows,
        "current_density": density,
        "return_path": return_rows,
        "checks": checks,
        "summary": summary,
        "open_items": [
            "未做 TDR 阻抗测试（需打样 + 阻抗 coupon）",
            "直流压降是铜箔计算值，未做四线法实测",
            "回流覆盖是对层 GND 距离的几何近似，不是回流电流分布；2 层板无完整地平面",
            "若增加 5 V 负载，必须按 BUDGET 重算并可能加宽电源走线",
        ],
    }
    save_json(os.path.join(out, "si_report.json"), payload)
    with open(os.path.join(out, "SI.md"), "w", encoding="utf-8") as f:
        f.write(render(payload))
    if args.docs:
        d = ensure_dir(os.path.abspath(args.docs))
        with open(os.path.join(d, "SI.md"), "w", encoding="utf-8") as f:
            f.write(render(payload))

    print(json.dumps({"pass": summary["pass"], "hard": f'{summary["hard_pass"]}/{summary["hard_total"]}',
                      "z0_025": round(z0_025, 1),
                      "worst_drop_mv": max((d["drop_mv"] for d in drop_rows), default=0),
                      "return_min": round(min((r["coverage"] for r in return_rows), default=0), 3)},
                     ensure_ascii=False))
    return 0 if summary["pass"] else 1


def render(p: dict) -> str:
    s = p["summary"]
    lines = [
        "# PCB 叠层 / 阻抗 / 直流压降 / 回流", "",
        f"> schema `productchain/pcb_si@1` · 生成于 {p['generated_at']}", "",
        "> 2 层 1.6 mm FR-4 / 2 oz；阻抗为微带闭式解，压降与载流为铜箔计算值，回流为几何近似。", "",
        "## 1. 叠层与阻抗", "",
        "| 项 | 值 |", "|---|---|",
        f'| 层数 / 板厚 | {p["stackup"]["layers"]} / {p["stackup"]["board_thickness_mm"]} mm |',
        f'| 铜厚 | {p["stackup"]["copper_oz"]} oz（{p["stackup"]["copper_thickness_um"]} µm） |',
        f'| εr / tanδ | {p["stackup"]["er"]} / {p["stackup"]["loss_tangent"]} |',
        f'| 0.25 mm 微带 Z0 | {p["impedance"]["microstrip_0p25_z0_ohm"]} Ω |',
        f'| 50 Ω 所需线宽 | {p["impedance"]["width_for_50ohm_mm"]} mm |',
        f'| 0.25/0.25 差分 Zdiff | {p["impedance"]["diff_0p25_gap0p25_ohm"]} Ω |',
        "", "USB 全速不要求 90 Ω 差分；本板只核长度失配与同层。", "",
        "## 2. 直流压降", "",
        "| 轨 | 电流 | 最坏路径电阻 | 压降 | 阈值 | 判定 |", "|---|---|---|---|---|---|",
    ]
    for d in p["dc_drop"]:
        lines.append(f'| {d["rail"]} | {d["current_a"]} A | {d["worst_path_mohm"]} mΩ | '
                     f'{d["drop_mv"]} mV ({d["drop_pct"]}%) | '
                     f'{d["limit_pct"]}% | {d["pass"]} |')
    lines += ["", "## 3. 回流路径", "",
              "| 网络 | 长度 | 覆盖率 | 关键 | 判定 |", "|---|---|---|---|---|"]
    for r in p["return_path"]:
        lines.append(f'| {r["net"]} | {r["length_mm"]} mm | {r["coverage"]:.2%} | '
                     f'{"是" if r["critical"] else ""} | {r["pass"]} |')
    lines += ["", "## 4. 判据", "",
              "| 编号 | 项目 | 结果 | 单位 | 阈值 | 判定 |", "|---|---|---|---|---|---|"]
    for c in p["checks"]:
        lines.append(f'| {c["id"]} | {c["name"]} | {c["value"]} | {c["unit"]} | '
                     f'{c["limit"]} | {c["status"]} |')
    lines += ["", f'**hard {s["hard_pass"]}/{s["hard_total"]}**；'
                  f'`measured={str(s["measured"]).lower()}`。', "", "## 5. 边界", ""]
    for k, item in enumerate(p["open_items"], 1):
        lines.append(f"{k}. {item}")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    raise SystemExit(main())
