"""C10 · 关键总线时序预算（SPI1 + USB FS），零依赖。

为什么要有它：PCB 只过 DRC/连通性，不代表“采样窗口够”。没有时序分析时，
“SPI 10 MHz 能不能稳定读 IMU”只是嘴说。本脚本用走线长度 + 手册量级参数
算建立/保持裕量，并把假设逐条写出来。

不是 SI/PI：不求解传输线、不做眼图、不跑 IBIS；阻抗未控制（C3）。
不是实测：没有示波器波形，`measured=false`。

输入全部来自现有产物：
  - work/atlas4/pcb/route/route.json     逐网线段长度
  - work/atlas4/pcb/netlist.json          网络/焊盘
  - work/atlas4/pcb/pcb_build.json        板厚/板尺寸

用法（chain.py 在 sim_build 之后调用）：
  python sim_timing.py --pcb work/atlas4/pcb/pcb_build.json --out work/atlas4/sim
"""

from __future__ import annotations

import argparse
import math
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import load_json, utf8_stdout

import sim_common as C

# 传播与器件参数：全部是“手册量级/工程假设”，不是实测
PS_PER_MM = 6.7        # FR-4 微带 ≈ 6.7 ps/mm（εr≈4.3），未做阻抗控制
SPI_HZ = 10e6          # 固件假设：SPI1 10 MHz（未在固件里硬编码核对）
T_LAUNCH_NS = 3.0      # MCU 时钟→数据有效（假设）
T_SU_NS = 5.0          # ICM-42688 SPI setup（手册量级，未逐页核对）
T_H_NS = 5.0           # ICM-42688 SPI hold（手册量级，未逐页核对）
USB_UI_NS = 83.333     # USB FS 12 Mbps
USB_TR_NS = 10.0       # 驱动器上升时间假设（FS 规范 4–20 ns）
USB_MAX_MM = 150.0
SKEW_LIMIT_NS = 1.0


def net_len(route: dict, name: str) -> dict:
    for n in route.get("nets") or []:
        if n.get("name") != name:
            continue
        total = 0.0
        vias = 0
        for s in n.get("segments") or []:
            dx = float(s.get("x2", 0)) - float(s.get("x1", 0))
            dy = float(s.get("y2", 0)) - float(s.get("y1", 0))
            total += math.hypot(dx, dy)
            if s.get("layer") == "B":
                vias += 1
        return {"length_mm": round(total, 2), "segments": len(n.get("segments") or []),
                "back_segments": vias, "routed": n.get("routed")}
    return {"length_mm": None, "segments": 0, "back_segments": 0, "routed": None}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="SPI1 / USB FS 时序预算")
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--nominal", default="", help="占位：与其它 sim_* 保持同一签名")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    pcb = load_json(os.path.abspath(args.pcb))
    base = os.path.dirname(os.path.abspath(args.pcb))
    route_path = os.path.join(base, "route", "route.json")
    route = load_json(route_path) if os.path.exists(route_path) else {}

    nets = {k: net_len(route, k) for k in
            ("SPI_SCLK", "SPI_MOSI", "SPI_MISO", "USB_DP", "USB_DM")}
    l_sclk = nets["SPI_SCLK"]["length_mm"] or 0.0
    l_mosi = nets["SPI_MOSI"]["length_mm"] or 0.0
    l_miso = nets["SPI_MISO"]["length_mm"] or 0.0
    l_dp = nets["USB_DP"]["length_mm"] or 0.0
    l_dm = nets["USB_DM"]["length_mm"] or 0.0

    t_clk = 1e9 / SPI_HZ                      # ns
    spi_skew = abs(l_sclk - l_mosi) * PS_PER_MM / 1000.0   # ns
    setup_margin = t_clk / 2 - T_LAUNCH_NS - spi_skew - T_SU_NS
    hold_margin = t_clk / 2 - T_LAUNCH_NS - spi_skew - T_H_NS
    usb_skew = abs(l_dp - l_dm) * PS_PER_MM / 1000.0
    usb_len = max(l_dp, l_dm)

    checks = [
        C.row("TIM-1", "总线", "SPI1 时钟周期", "T=1/f",
              f"1/{SPI_HZ / 1e6:g} MHz", t_clk, "ns", "—", True, "info",
              ["SPI 频率是固件假设，未在固件里逐行核对"], route_path),
        C.row("TIM-2", "总线", "SPI SCLK/MOSI 走线长", "L = Σ√(Δx²+Δy²)",
              f"{l_sclk:g} / {l_mosi:g} mm", max(l_sclk, l_mosi), "mm", "—", True, "info",
              ["走线长度取自 route.json；不计过孔与焊盘"], route_path),
        C.row("TIM-3", "建立", "SPI 建立裕量", "T/2 − t_launch − Δskew − t_su",
              f"{t_clk / 2:g} − {T_LAUNCH_NS} − {spi_skew:.2f} − {T_SU_NS}",
              setup_margin, "ns", ">10", setup_margin > 10, "hard",
              ["t_launch 与 t_su 为手册量级/工程假设"], route_path),
        C.row("TIM-4", "保持", "SPI 保持裕量", "T/2 − t_launch − Δskew − t_h",
              f"{t_clk / 2:g} − {T_LAUNCH_NS} − {spi_skew:.2f} − {T_H_NS}",
              hold_margin, "ns", ">10", hold_margin > 10, "hard",
              ["同上；MISO 方向另需从机输出延迟，未计"], route_path),
        C.row("TIM-5", "差分", "USB FS 对内偏斜", "ΔL × 6.7 ps/mm",
              f"|{l_dp:g}−{l_dm:g}| mm", usb_skew, "ns", "≤1.0", usb_skew <= SKEW_LIMIT_NS,
              "hard", ["未做等长绕线；DP/DM 为普通走线"], route_path),
        C.row("TIM-6", "差分", "USB FS 走线长度", "max(L_DP, L_DM)",
              f"{usb_len:g} mm", usb_len, "mm", "≤150", usb_len <= USB_MAX_MM, "hard",
              ["长度上限按 FS 工程经验值"], route_path),
        C.row("TIM-7", "差分", "USB FS 上升时间预算", "t_r ≤ 0.2 UI",
              f"假设 {USB_TR_NS} ns vs 0.2×{USB_UI_NS:.1f}", USB_TR_NS, "ns",
              "≤16.7", USB_TR_NS <= 0.2 * USB_UI_NS, "soft",
              ["t_r 未实测；MCU 内部 PHY + 无串阻"], "datasheet-not-verified"),
        C.row("TIM-8", "阻抗", "USB 差分阻抗", "目标 90 Ω ±10%", "未控制", 0, "Ω",
              "85–95", False, "info",
              ["1.6 mm 两层板未做阻抗控制/叠层设计（C3 gap）"], "pcb/profile.json"),
    ]
    summary = C.summarize(checks, measured=False,
                          note="走线长度来自 route.json；器件参数为手册量级假设，未做 SI/PI 与实测")
    payload = {
        "schema": "productchain/timing@1",
        "inputs": {"route": route_path, "board_mm": (pcb.get("board") or {}).get("board_mm"),
                   "ps_per_mm": PS_PER_MM, "spi_hz": SPI_HZ},
        "nets": nets,
        "derived": {"t_clk_ns": round(t_clk, 3), "spi_skew_ns": round(spi_skew, 3),
                    "setup_margin_ns": round(setup_margin, 3),
                    "hold_margin_ns": round(hold_margin, 3),
                    "usb_ui_ns": USB_UI_NS, "usb_skew_ns": round(usb_skew, 3),
                    "usb_len_mm": round(usb_len, 2)},
        "checks": checks, "summary": summary,
        "open_items": [
            "SPI 时序参数（t_launch / t_su / t_h）是手册量级值，未逐页核对 datasheet（A2/C9）",
            "USB FS 未做阻抗控制与等长绕线；t_r 未实测，只有预算",
            "无示波器实测：建立/保持裕量最终要用眼图或回环误码验证",
            "只覆盖 SPI1 与 USB FS；不含 SDIO/以太网/其他外设",
        ],
    }
    C.finish(args.out, "timing", payload, render(checks, payload), args.out)
    print(f'{{"pass": {"true" if summary["pass"] else "false"}, '
          f'"hard": "{summary["hard_pass"]}/{summary["hard_total"]}", '
          f'"setup_margin_ns": {payload["derived"]["setup_margin_ns"]}, '
          f'"usb_skew_ns": {payload["derived"]["usb_skew_ns"]}}}')
    return 0 if summary["pass"] else 1


def render(checks, p: dict) -> str:
    d, i = p["derived"], p["inputs"]
    lines = C.head("关键总线时序预算（SPI1 + USB FS）", "productchain/timing@1", [
        "本报告用走线长度 + 手册量级参数算建立/保持裕量；**不是 SI/PI，不是眼图，没有实测**。",
        f"传播常数按 FR-4 微带 {i['ps_per_mm']} ps/mm（εr≈4.3）；板 {i['board_mm']} mm 两层、未控阻抗。",
    ])
    lines += ["## 1. 走线", "", "| 网络 | 长度 (mm) | 线段 | 过孔/背层 |", "|---|---|---|---|"]
    for k, v in p["nets"].items():
        lines.append(f'| {k} | {v["length_mm"]} | {v["segments"]} | {v["back_segments"]} |')
    lines += ["", "## 2. 判据", ""] + C.table(checks)
    lines += ["", "## 3. 推导（可手算复核）", "",
              f'1. SPI 周期 T = 1/{i["spi_hz"] / 1e6:g} MHz = {d["t_clk_ns"]:.2f} ns；半周期 {d["t_clk_ns"] / 2:.2f} ns。',
              f'2. SCLK 与 MOSI 长度差 {abs((p["nets"]["SPI_SCLK"]["length_mm"] or 0) - (p["nets"]["SPI_MOSI"]["length_mm"] or 0)):.2f} mm',
              f'   → 偏斜 {d["spi_skew_ns"]:.3f} ns。',
              f'3. 建立裕量 = {d["t_clk_ns"] / 2:.2f} − {T_LAUNCH_NS} − {d["spi_skew_ns"]:.3f} − {T_SU_NS} = '
              f'{d["setup_margin_ns"]:.2f} ns；保持裕量 = {d["hold_margin_ns"]:.2f} ns。',
              f'4. USB FS UI = 1/12 Mbps = {d["usb_ui_ns"]:.2f} ns；DP/DM 偏斜 {d["usb_skew_ns"]:.3f} ns，'
              f'最长 {d["usb_len_mm"]:.2f} mm。',
              "", "## 4. 边界", ""]
    for k, it in enumerate(p["open_items"], 1):
        lines.append(f"{k}. {it}")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    raise SystemExit(main())
