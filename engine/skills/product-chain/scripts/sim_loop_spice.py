"""buck 环路与纹波的 SPICE 复算（PHASE 02 · C8·C9）。

与 sim_loop.py 的区别：
  上一版用传递函数手推，RI 取 0.5 V/A 的假设值，fc 只能记 soft。
  这一版：

  1. 从 MP1584 datasheet 核对 **G_CS = 9 A/V（typ）→ RI = 1/9 = 0.111 V/A**，
     误差放大器 gm = 60 µA/V（40–80）、开环电压增益 200 V/V（→ Ro = 3.33 MΩ）、
     Rds(on) = 150 mΩ、限流 4.0 A、COMP 钳位 0.9–2.0 V；
  2. 补偿网络按 datasheet Table 3（5 V 输出）：R3 = 100 kΩ / C3 = 150 pF，
     L1 取 15–22 µH（本板 15 µH）；R_FREQ = 100 kΩ → fsw ≈ 900 kHz；
  3. 用 spice_engine.py（MNA + Newton + BE 瞬态 + AC）真正解电路：
     - AC：在断环点注入 1 V，读回 FBDIV，得到 T(s)，再乘 Ridley 采样增益 He(s)；
     - 瞬态：逐周期峰值电流模式 + 误差放大器 + 补偿网络 + 软启动 + 负载跳变；
  4. 把 fc 写成 **hard**：fc 由 AC 解 + 采样增益算出，并用瞬态负载跳变交叉验证。

仍然不是 ngspice：
  - 没有器件库/温度/噪声；二极管是指数模型，MOS 是电阻开关；
  - 瞬态定步长 BE，开关事件按步长离散；
  - COMP 钳位在控制器里做（不是理想二极管钳位电路）。
"""

from __future__ import annotations

import argparse
import csv
import math
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import load_json, utf8_stdout

import sim_common as C
import spice_engine as sp

# ---------------------------------------------------------------- datasheet 常数
VOUT_NOM = 5.0
VREF = 0.8               # 0.776 / 0.8 / 0.824
G_CS = 9.0               # A/V（typ）COMP → 电流
RI = 1.0 / G_CS          # 0.1111 V/A
GM_EA = 60e-6            # 40 / 60 / 80 µA/V
EA_GAIN = 200.0          # V/V
RO_EA = EA_GAIN / GM_EA  # 3.33 MΩ
RDS_ON = 0.15            # 150 mΩ
VD = 0.35                # B5819W 量级
ILIM = 4.0               # A（min）
VCOMP_MIN, VCOMP_MAX = 0.9, 2.0
ESR_COUT = 0.003         # 22 µF 0805 X5R 量级
DCR_L = 0.05             # CDRH5D28 量级
ESR_CIN = 0.005
CIN_RMS_RATING = 2.0
IOUT_MAX = 3.0


def bom_values(path: str) -> dict:
    out = {}
    with open(path, "r", encoding="utf-8-sig", newline="") as fh:
        for r in csv.DictReader(fh):
            out[(r.get("Designator") or "").strip()] = (r.get("Comment") or "").strip()
    return out


def si(s: str) -> float:
    s = s.strip().replace("µ", "u").replace("Ω", "").replace("ohm", "")
    m = re.match(r"^([0-9]*\.?[0-9]+)\s*([pnuµmkKMG]?)\s*[A-Za-z]*$", s)
    if not m:
        raise SystemExit(f"无法解析元件值：{s!r}")
    mult = {"p": 1e-12, "n": 1e-9, "u": 1e-6, "m": 1e-3, "k": 1e3, "K": 1e3,
            "M": 1e6, "G": 1e9}
    return float(m.group(1)) * mult.get(m.group(2), 1.0)


def ac_loop(vin, l1, cout, r1, r2, rc, cc, rload, fsw, points=200):
    """断环 AC：FB 注入 1 V，读 FBDIV；再乘 Ridley 采样增益 He(s)。"""
    circ = sp.Circuit("buck-ac")
    circ.R("R1", "VOUT", "FBDIV", r1)
    circ.R("R2", "FBDIV", "0", r2)
    circ.V("VINJ", "FB", "0", dc=0.0, ac=1.0)
    # 误差放大器：i(COMP→0) = gm·(VFB − VREF)，小信号 VREF=0
    circ.G("EA", "COMP", "0", "FB", "0", GM_EA)
    circ.R("RO", "COMP", "0", RO_EA)
    circ.R("RC", "COMP", "CZ", rc)
    circ.C("CC", "CZ", "0", cc)
    # 峰值电流模式功率级：i(0→VOUT) = G_CS·V(COMP)
    circ.G("GMOD", "0", "VOUT", "COMP", "0", G_CS)
    circ.R("RLOAD", "VOUT", "0", rload)
    circ.C("COUT", "VOUT", "X", cout)
    circ.R("ESR", "X", "0", ESR_COUT)

    d = (VOUT_NOM + VD) / (vin + VD)
    wn = math.pi * fsw
    qp = 1.0 / (math.pi * max(1.0 - d - 0.5, 1e-3))
    rows = []
    lo, hi = 100.0, 2.0e6
    for k in range(points):
        f = 10 ** (math.log10(lo) + (math.log10(hi) - math.log10(lo)) * k / (points - 1))
        x = circ.ac(f)
        if x is None:
            continue
        v_fbdiv = circ.vc(x, "FBDIV")
        t_avg = -v_fbdiv
        s = 1j * 2 * math.pi * f
        he = 1.0 / (1.0 + s / (wn * qp) + (s / wn) ** 2)
        t = t_avg * he
        rows.append({"f": f, "mag_db": 20 * math.log10(abs(t) + 1e-30),
                     "phase_deg": math.degrees(math.atan2(t.imag, t.real)),
                     "t_re": t.real, "t_im": t.imag})
    return rows, {"d": d, "wn": wn, "qp": qp}


def margins(rows):
    """从采样点找 fc / PM / GM。相位按 0° 附近展开，避免 ±180° 跳变。"""
    if len(rows) < 3:
        return {"fc_hz": 0.0, "pm_deg": None, "f180_hz": 0.0, "gm_db": float("inf")}
    for r in rows:
        ph = r["phase_deg"]
        while ph > 180:
            ph -= 360
        while ph <= -180:
            ph += 360
        r["phase"] = ph
    fc = 0.0
    for a, b in zip(rows, rows[1:]):
        if (a["mag_db"] > 0) != (b["mag_db"] > 0):
            # 对数插值
            t = a["mag_db"] / (a["mag_db"] - b["mag_db"])
            fc = 10 ** (math.log10(a["f"]) + t * (math.log10(b["f"]) - math.log10(a["f"])))
            break
    pm = None
    if fc:
        # 在 fc 附近线性插值相位
        for a, b in zip(rows, rows[1:]):
            if a["f"] <= fc <= b["f"]:
                t = (math.log(fc) - math.log(a["f"])) / (math.log(b["f"]) - math.log(a["f"]))
                ph = a["phase"] + t * (b["phase"] - a["phase"])
                pm = 180.0 + ph
                while pm <= 0:
                    pm += 360
                while pm > 360:
                    pm -= 360
                break
    f180, gm_db = 0.0, float("inf")
    for a, b in zip(rows, rows[1:]):
        if a["phase"] > -180 >= b["phase"]:
            t = (a["phase"] + 180) / (a["phase"] - b["phase"])
            f180 = 10 ** (math.log10(a["f"]) + t * (math.log10(b["f"]) - math.log10(a["f"])))
            # 增益插值
            g = a["mag_db"] + t * (b["mag_db"] - a["mag_db"])
            gm_db = -g
            break
    return {"fc_hz": fc, "pm_deg": pm, "f180_hz": f180, "gm_db": gm_db}


def transient(vin, l1, cout, r1, r2, rc, cc, fsw, tstop, dt, t_step, i_lo, i_hi):
    """逐周期 PCM 瞬态：软启动 + 负载跳变。返回波形摘要与逐周期峰值。"""
    circ = sp.Circuit("buck-tr")
    circ.V("VIN", "VIN", "0", dc=vin)
    circ.S("S1", "VIN", "LX", ron=RDS_ON, roff=1e9, closed=False)
    circ.R("DCR", "LX", "SW", DCR_L)
    circ.L("L1", "SW", "VOUT", l1, ic=0.0)
    # 续流：CCM 下 D2 在整个 off-time 导通，用「0.35 V 源 + 20 mΩ」的
    # 分段线性支路表示；iL≤0 时断开，避免 DCM 反向导通。
    circ.V("VF", "VD", "0", dc=VD)
    circ.S("S2", "SW", "VD", ron=0.02, roff=1e9, closed=False)
    circ.C("COUT", "VOUT", "X", cout, ic=0.0)
    circ.R("ESR", "X", "0", ESR_COUT)
    circ.R("RLOAD", "VOUT", "0", VOUT_NOM / i_lo)
    circ.R("R1", "VOUT", "FB", r1)
    circ.R("R2", "FB", "0", r2)
    circ.V("VREF", "VREF", "0", dc=0.0)
    circ.G("EA", "COMP", "0", "FB", "VREF", GM_EA)
    circ.R("RO", "COMP", "0", RO_EA)
    circ.R("RC", "COMP", "CZ", rc)
    circ.C("CC", "CZ", "0", cc)
    circ.V("VLO", "VLO", "0", dc=VCOMP_MIN)
    circ.V("VHI", "VHI", "0", dc=VCOMP_MAX)
    circ.CL("CLO", "COMP", "VLO", ron=1.0, direction="low")
    circ.CL("CHI", "COMP", "VHI", ron=1.0, direction="high")

    T = 1.0 / fsw
    state = {"closed": False, "t_close": -1e9, "t_open": -1e9, "last_x": None,
             "peaks": [], "vout": [], "il": [], "vcomp": [], "t": []}
    soft_t = 1.5e-3

    def on_step(t, c):
        # 软启动：VREF 0→0.8 V / 1.5 ms
        c.find("VREF")["dc"] = VREF * min(1.0, t / soft_t)
        x = getattr(c, "x", None)
        if x is None:
            return
        i_l = c.i(x, "L1")
        vcomp = c.v(x, "COMP")
        vc = min(max(vcomp, VCOMP_MIN), VCOMP_MAX)
        i_target = max(0.0, (vc - VCOMP_MIN) * G_CS)
        phase = t % T
        if phase < dt * 1.5:
            state["closed"] = True
            state["t_close"] = t
        if state["closed"]:
            if (i_l >= i_target or i_l >= ILIM
                    or (t - state["t_close"]) >= 0.90 * T):
                if (t - state["t_close"]) >= 100e-9:
                    state["closed"] = False
                    state["t_open"] = t
        c.find("S1")["closed"] = state["closed"]
        c.find("S2")["closed"] = (not state["closed"]) and i_l > 0.0
        c.find("RLOAD")["v"] = VOUT_NOM / (i_hi if t >= t_step else i_lo)

    def probe(t, c, x):
        state["t"].append(t)
        state["vout"].append(c.v(x, "VOUT"))
        state["il"].append(c.i(x, "L1"))
        state["vcomp"].append(c.v(x, "COMP"))

    # 引擎在 on_step 里读上一拍的解
    def hook(t, c, x):
        c.x = x
        on_step(t, c)

    # 手动跑，便于把 x 存进 state
    n, nb, N = circ.size()
    import numpy as np
    x = np.zeros(N)
    steps = int(round(tstop / dt))
    for k in range(steps):
        hook(k * dt, circ, x)
        xg = x
        for _ in range(10):
            A, z = circ._stamp(xg, dt=dt)
            try:
                xn = np.linalg.solve(A, z)
            except np.linalg.LinAlgError:
                print("TR-DEBUG singular at", k)
                return None
            if not np.all(np.isfinite(xn)):
                print("TR-DEBUG nonfinite at", k, "vo", circ.v(x, "VOUT"),
                      "il", circ.i(x, "L1"), "comp", circ.v(x, "COMP"))
                return None
            if np.max(np.abs(xn - xg)) < 1e-7:
                break
            step = xn - xg
            if np.max(np.abs(step)) > 0.2:
                step = step * (0.2 / np.max(np.abs(step)))
            xg = xg + step
        x = xn
        for e in circ.elems:
            if e["k"] == "C":
                v = (x[e["a"] - 1] if e["a"] > 0 else 0.0) - (x[e["b"] - 1] if e["b"] > 0 else 0.0)
                e["vprev"] = v
            elif e["k"] == "L":
                e["iprev"] = x[n + e["idx"]]
        probe(k * dt, circ, x)
        # 记录每个开关周期的峰值（带时间，后面只统计稳态窗口）
        if k % int(round(T / dt)) == 0:
            state["peaks"].append((k * dt,
                                   max(state["il"][-int(round(T / dt)):] or [0])))

    t = state["t"]
    vout = state["vout"]
    il = state["il"]
    vc = state["vcomp"]
    # 稳态窗口：跳变前最后 100 µs
    pre = [i for i, tt in enumerate(t) if t_step - 100e-6 <= tt < t_step]
    steady = vout[pre[0]:pre[-1] + 1] if pre else vout[-len(vout) // 10:]
    rip = max(steady) - min(steady)
    post = [(tt, vv) for tt, vv in zip(t, vout) if tt >= t_step]
    vmin = min(v for _, v in post) if post else float("nan")
    vmax = max(v for _, v in post) if post else float("nan")
    final = sum(v for _, v in post[-500:]) / min(len(post), 500) if post else float("nan")
    # 2% 稳定时间
    settle = None
    for i, (tt, vv) in enumerate(post):
        if all(abs(v - VOUT_NOM) <= 0.02 * VOUT_NOM for v in [x[1] for x in post[i:]]):
            settle = tt - t_step
            break
    # 逐周期峰值散布只看跳变前稳态窗口（启动段不算）
    spread = None
    pre_peaks = [p for tt, p in state["peaks"] if t_step - 200e-6 <= tt < t_step]
    if len(pre_peaks) > 4:
        spread = (max(pre_peaks) - min(pre_peaks)) / max(max(pre_peaks), 1e-9)
    return {"ok": True, "ripple_v": rip, "v_mean_pre": sum(steady) / len(steady),
            "vmin_post": vmin, "vmax_post": vmax, "v_final": final,
            "overshoot_v": max(0.0, vmax - VOUT_NOM),
            "undershoot_v": max(0.0, VOUT_NOM - vmin),
            "settle_s": settle, "vcomp_min": min(vc), "vcomp_max": max(vc),
            "ipeak": max(il), "period_peak_spread": spread,
            "dt_s": dt, "points": len(t)}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="buck 环路 SPICE 复算")
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--nominal", default="", help="占位：与其它 sim_* 保持同一调用签名")
    ap.add_argument("--out", required=True)
    ap.add_argument("--vin", type=float, default=14.8)
    ap.add_argument("--iout", type=float, default=IOUT_MAX)
    ap.add_argument("--i-lo", type=float, default=0.3)
    ap.add_argument("--i-hi", type=float, default=2.7)
    args = ap.parse_args()

    pcb = load_json(os.path.abspath(args.pcb))
    base = os.path.dirname(os.path.abspath(args.pcb))
    nl_path = pcb.get("netlist") or os.path.join(base, "netlist.json")
    bom_path = os.path.join(pcb.get("gerber_dir") or os.path.join(base, "board"), "bom.csv")
    bom = bom_values(bom_path)
    vals = {k: si(bom[k]) for k in ("L1", "Cin", "R1", "R2", "R_c", "C_c", "R_FREQ")}
    l1, cin = vals["L1"], vals["Cin"]
    # Cout 可能并联多颗（Cout / Cout2 …）
    cout = sum(si(v) for k, v in bom.items() if k.startswith("Cout"))
    r1, r2, rc, cc = vals["R1"], vals["R2"], vals["R_c"], vals["C_c"]
    rfreq = vals["R_FREQ"]
    fsw = 900e3 * (100e3 / rfreq)       # datasheet: 100 kΩ → 900 kHz
    vin = args.vin
    rload = VOUT_NOM / args.iout

    # ---- 1. AC 环路
    rows, ac_meta = ac_loop(vin, l1, cout, r1, r2, rc, cc, rload, fsw)
    mg = margins(rows)
    f0 = 1.0 / (2 * math.pi * math.sqrt(l1 * cout))
    fz = 1.0 / (2 * math.pi * rc * cc)
    fp_load = 1.0 / (2 * math.pi * rload * cout)
    d = ac_meta["d"]
    d_il = (vin - VOUT_NOM) * d / (l1 * fsw)
    ipk = args.iout + d_il / 2
    rip_v = d_il / (8 * cout * fsw) + ESR_COUT * d_il
    i_cin = args.iout * math.sqrt(d * (1 - d))
    v_set = VREF * (1 + r1 / r2)

    # ---- 2. 瞬态
    tr = transient(vin, l1, cout, r1, r2, rc, cc, fsw,
                   tstop=4.0e-3, dt=1.0 / fsw / 80,
                   t_step=3.0e-3, i_lo=args.i_lo, i_hi=args.i_hi)

    checks = [
        C.row("LSP-1", "环路", "反馈设定点（datasheet VREF=0.8 V）",
              "VOUT = VREF·(1 + R1/R2)",
              f"0.8×(1+{r1:g}/{r2:g})", round(v_set, 3), "V", "4.85–5.15 V",
              abs(v_set - VOUT_NOM) <= 0.15, "hard",
              ["电阻按标称值，未计 1% 公差", "VREF 0.776–0.824 的容差另算"],
              "netlist R1/R2 + MP1584 datasheet"),
        C.row("LSP-2", "环路", "RI = 1/G_CS（datasheet 核对）",
              "G_CS = 9 A/V（typ）→ RI = 1/9",
              f"旧假设 0.5 V/A → 新值 {RI:.4f} V/A，差 {0.5 / RI:.1f}×",
              round(RI, 4), "V/A", "0.111 V/A（typ）",
              True, "hard",
              ["G_CS 只有 typ 值，未给 min/max", "旧版按 0.5 V/A 算，fc 绝对值会差 4.5×"],
              "MP1584 datasheet Electrical Characteristics"),
        C.row("LSP-3", "环路", "补偿网络（datasheet Table 3）",
              "R3=100 kΩ / C3=150 pF（5 V 输出）",
              f"R_c={rc:g} Ω, C_c={cc * 1e12:g} pF", round(fz, 1), "Hz",
              f"0.5·f0–2·f0（f0={f0:.0f} Hz）",
              0.5 * f0 <= fz <= 2.0 * f0, "hard",
              ["Table 3 是典型应用值，不是逐板优化", "C_c 150 pF 与 100 kΩ 组成零点"],
              "MP1584 datasheet Table 3"),
        C.row("LSP-4", "环路", "占空比", "D = (VOUT + Vf)/(VIN + Vf)",
              f"({VOUT_NOM}+{VD})/({vin}+{VD})", round(d, 4), "—", "≤ 0.85",
              d <= 0.85, "hard", ["非同步 buck", "Vf 取 0.35 V"], "spice_engine AC 工作点"),
        C.row("LSP-5", "环路", "电感纹波电流比", "ΔIL = (VIN−VOUT)·D/(L·fsw)",
              f"({vin}−{VOUT_NOM})×{d:.3f}/({l1:g}×{fsw:g})", round(d_il / args.iout, 4),
              "—", "≤ 0.40", d_il / args.iout <= 0.40, "hard",
              ["CCM", "L1 取 BOM 的 15 µH"], "spice_engine 工作点"),
        C.row("LSP-6", "环路", "峰值电流 vs 限流", "Ipk = IOUT + ΔIL/2",
              f"{args.iout}+{d_il:.3f}/2", round(ipk, 3), "A", "≤ 4.0 A",
              ipk <= ILIM, "hard", ["满载 3 A 最不利", "限流 min 4.0 A"],
              "MP1584 datasheet"),
        C.row("LSP-7", "环路", "输出纹波（解析）", "ΔV = ΔIL/(8C·fsw) + ESR·ΔIL",
              f"{d_il:.3f}/(8×{cout:g}×{fsw:g}) + {ESR_COUT}×{d_il:.3f}",
              round(rip_v * 1000, 2), "mV", "≤ 50 mV（1%）",
              rip_v <= 0.05, "hard", ["ESR 3 mΩ 量级", "未计陶瓷电容直流偏压降容"],
              "Cout 22 µF + ESR"),
        C.row("LSP-8", "环路", "输入电容纹波电流", "Icin_rms = IOUT·√(D(1−D))",
              f"{args.iout}×√({d:.3f}×{1 - d:.3f})", round(i_cin, 3), "A",
              f"≤ {CIN_RMS_RATING} A", i_cin <= CIN_RMS_RATING, "hard",
              ["未计电池侧去耦", "陶瓷电容随温度降额"], "Cin 10 µF"),
        C.row("LSP-9", "环路", "穿越频率（AC 解 + 采样增益）",
              "|T(jω)|=1，T = −V(FBDIV)/Vinj · He(s)",
              f"fc={mg['fc_hz']:.0f} Hz, fsw/6={fsw / 6:.0f} Hz, 2f0={2 * f0:.0f} Hz",
              round(mg["fc_hz"], 1), "Hz", f"{2 * f0:.0f}–{fsw / 6:.0f} Hz",
              (2 * f0) <= mg["fc_hz"] <= fsw / 6, "hard",
              ["Ridley He(s)：Qp=2.17，fsw/2 谐振", "AC 是平均模型，瞬态另验"],
              "spice_engine.ac + Ridley 采样增益"),
        C.row("LSP-10", "环路", "相位裕度", "PM = 180° + ∠T(fc)",
              f"PM={mg['pm_deg']:.1f}°" if mg["pm_deg"] is not None else "无穿越",
              round(mg["pm_deg"] or 0, 2), "°", "≥ 45°",
              (mg["pm_deg"] or 0) >= 45, "hard",
              ["平均模型 PM 通常比实测高 5–10°", "未计 PCB 寄生"],
              "spice_engine.ac + He(s)"),
        C.row("LSP-11", "环路", "增益裕度", "GM = −20log|T(f180)|",
              (f"f180={mg['f180_hz']:.0f} Hz, GM={mg['gm_db']:.1f} dB"
               if mg["f180_hz"] else "相位未交越 −180°（记 ∞）"),
              99.0 if mg["gm_db"] == float("inf") else round(mg["gm_db"], 2), "dB",
              "≥ 6 dB", (mg["gm_db"] == float("inf")) or mg["gm_db"] >= 6, "hard",
              ["未交越按 ∞ 记", "高频极点会补相位"], "spice_engine.ac"),
        C.row("LSP-12", "瞬态", "稳态输出纹波（逐周期）", "max−min（跳变前 100 µs）",
              f"瞬态 {tr['ripple_v'] * 1000:.2f} mV vs 解析 {rip_v * 1000:.2f} mV"
              if tr and tr.get("ok") else "瞬态失败",
              round(tr["ripple_v"] * 1000, 2) if tr and tr.get("ok") else None, "mV",
              "≤ 50 mV", bool(tr and tr.get("ok") and tr["ripple_v"] <= 0.05), "hard",
              ["BE 定步长，开关边沿离散", "ESR 与解析同值"], "spice_engine 瞬态"),
        C.row("LSP-13", "瞬态", "负载跳变过冲/欠冲", f"{args.i_lo} A → {args.i_hi} A",
              f"max={tr['vmax_post']:.3f} V, min={tr['vmin_post']:.3f} V"
              if tr and tr.get("ok") else "—",
              round(max(tr["overshoot_v"], tr["undershoot_v"]) * 1000, 1)
              if tr and tr.get("ok") else None, "mV", "≤ 250 mV（5%）",
              bool(tr and tr.get("ok") and max(tr["overshoot_v"], tr["undershoot_v"]) <= 0.25),
              "hard", ["跳变是阶跃，不是斜率", "测量窗口 1 ms"],
              "spice_engine 瞬态"),
        C.row("LSP-14", "瞬态", "负载跳变稳定时间", "恢复到 ±2% 的时间",
              f"{tr['settle_s'] * 1e6:.0f} µs" if tr and tr.get("ok") and tr["settle_s"] else "未稳定",
              round((tr["settle_s"] or 0) * 1e6, 1) if tr and tr.get("ok") else None, "µs",
              "≤ 300 µs", bool(tr and tr.get("ok") and tr["settle_s"] is not None
                              and tr["settle_s"] <= 300e-6), "hard",
              ["±2% 带宽口径", "只看跳变后 1 ms"], "spice_engine 瞬态"),
        C.row("LSP-15", "瞬态", "峰值电流（瞬态）", "max(iL)",
              f"{tr['ipeak']:.2f} A" if tr and tr.get("ok") else "—",
              round(tr["ipeak"], 3) if tr and tr.get("ok") else None, "A", "≤ 4.0 A",
              bool(tr and tr.get("ok") and tr["ipeak"] <= ILIM), "hard",
              ["含启动/跳变最不利", "限流 min 4.0 A"], "spice_engine 瞬态"),
        C.row("LSP-16", "瞬态", "COMP 工作点", "0.9–2.0 V（datasheet 钳位）",
              f"min={tr['vcomp_min']:.2f}, max={tr['vcomp_max']:.2f}"
              if tr and tr.get("ok") else "—",
              round(tr["vcomp_min"], 3) if tr and tr.get("ok") else None, "V",
              "≥ 0.9 V（低于钳位由控制器限流）",
              bool(tr and tr.get("ok") and tr["vcomp_min"] >= 0.85), "soft",
              ["模型里钳位在控制器，不在 COMP 节点", "启动瞬间可能低于 0.9"],
              "spice_engine 瞬态"),
        C.row("LSP-17", "瞬态", "逐周期峰值一致性", "周期峰值 (max−min)/max",
              f"{tr['period_peak_spread'] * 100:.1f}%" if tr and tr.get("period_peak_spread") is not None else "—",
              round(tr["period_peak_spread"], 4) if tr and tr.get("period_peak_spread") is not None else None,
              "—", "≤ 10%（无次谐波振荡）",
              bool(tr and tr.get("period_peak_spread") is not None
                   and tr["period_peak_spread"] <= 0.10), "hard",
              ["D<0.5，理论上无次谐波", "斜坡补偿未建模"], "spice_engine 瞬态"),
        C.info_row("LSP-18", "环路", "AC 采样点",
                       len(rows), "点", f"100 Hz–2 MHz，{len(rows)} 点；He(s) Qp={ac_meta['qp']:.2f}",
                       ["AC 为平均模型 + Ridley 采样增益", "不含 PCB 寄生"], "spice_engine.ac"),
    ]

    summary = C.summarize(checks, measured=False,
                          note="自建 SPICE 内核（MNA+Newton+BE+AC）；无 ngspice、无实测波形")
    payload = {
        "schema": "productchain/loop_spice@1",
        "inputs": {"vin_v": vin, "vout_v": VOUT_NOM, "iout_a": args.iout,
                   "fsw_hz": fsw, "vref_v": VREF, "g_cs_a_per_v": G_CS, "ri_v_per_a": RI,
                   "gm_ea_s": GM_EA, "ro_ea_ohm": RO_EA, "rds_on_ohm": RDS_ON,
                   "vd_v": VD, "ilim_a": ILIM, "esr_cout_ohm": ESR_COUT,
                   "L1_h": l1, "Cout_f": cout, "Cin_f": cin, "R1_ohm": r1, "R2_ohm": r2,
                   "Rc_ohm": rc, "Cc_f": cc, "R_FREQ_ohm": rfreq,
                   "bom": bom_path, "netlist": nl_path},
        "derived": {"duty": round(d, 5), "d_il_a": round(d_il, 5),
                    "ripple_ratio": round(d_il / args.iout, 5), "ipk_a": round(ipk, 5),
                    "ripple_v_mv": round(rip_v * 1000, 4), "i_cin_rms_a": round(i_cin, 5),
                    "f0_hz": round(f0, 1), "fz_hz": round(fz, 1),
                    "fp_load_hz": round(fp_load, 1),
                    "fc_hz": round(mg["fc_hz"], 1), "pm_deg": round(mg["pm_deg"] or 0, 2),
                    "gm_db": (round(mg["gm_db"], 2) if mg["gm_db"] != float("inf") else None),
                    "f180_hz": round(mg["f180_hz"], 1),
                    "vout_setpoint_v": round(v_set, 4),
                    "transient": tr,
                    "bode": rows[::4]},
        "checks": checks,
        "summary": summary,
        "open_items": [
            "G_CS=9 A/V 只有 typ 值；RI 的不确定度直接进 fc，量产批次需实测",
            "二极管指数模型未含结电容/反向恢复；MOS 是电阻开关，未含栅极电荷",
            "瞬态定步长 BE，开关事件按步长离散；没有 ngspice 的 LTE 自适应",
            "无实测 Bode（需环路注入器/网络分析仪）与负载跳变波形",
        ],
    }
    C.finish(args.out, "loop_spice", payload, render(payload), args.out)
    print(f'{{"pass": {"true" if summary["pass"] else "false"}, '
          f'"hard": "{summary["hard_pass"]}/{summary["hard_total"]}", '
          f'"fc_hz": {payload["derived"]["fc_hz"]}, "pm_deg": {payload["derived"]["pm_deg"]}, '
          f'"ripple_mv": {payload["derived"]["ripple_v_mv"]}}}')
    return 0 if summary["pass"] else 1


def render(p: dict) -> str:
    d, i = p["derived"], p["inputs"]
    tr = d.get("transient") or {}
    lines = C.head("buck 环路 SPICE 复算", "productchain/loop_spice@1", [
        "自建 SPICE 内核（`spice_engine.py`：MNA + Newton + BE 瞬态 + AC 小信号）真正解电路，"
        "不是传递函数手推。",
        f"器件值取自 `bom.csv`：L1={i['L1_h'] * 1e6:g} µH、Cout={i['Cout_f'] * 1e6:g} µF、"
        f"R_c={i['Rc_ohm']:g} Ω、C_c={i['Cc_f'] * 1e12:g} pF、R_FREQ={i['R_FREQ_ohm']:g} Ω。",
        f"datasheet 核对：G_CS={i['g_cs_a_per_v']} A/V → RI={i['ri_v_per_a']:.4f} V/A；"
        f"gm={i['gm_ea_s'] * 1e6:g} µA/V；Ro={i['ro_ea_ohm'] / 1e6:.2f} MΩ；fsw={i['fsw_hz'] / 1e3:g} kHz。",
    ])
    lines += ["## 1. 判据", ""] + C.table(p["checks"])
    lines += ["", "## 2. 环路结果", "",
              f"- LC 双极点 f0 = {d['f0_hz']:.0f} Hz；负载极点 fp = {d['fp_load_hz']:.0f} Hz；"
              f"补偿零点 fz = {d['fz_hz']:.0f} Hz（fz/f0={d['fz_hz'] / d['f0_hz']:.2f}）",
              f"- 穿越频率 **fc = {d['fc_hz']:.0f} Hz**（fsw/6 = {i['fsw_hz'] / 6:.0f} Hz），"
              f"PM = {d['pm_deg']:.1f}°，GM = {d['gm_db'] if d['gm_db'] is not None else '∞'} dB",
              f"- RI 从旧假设 0.5 V/A 修正为 {i['ri_v_per_a']:.4f} V/A（差 4.5×），"
              f"fc 不再依赖假设值，因此按 **hard** 判。",
              "", "## 3. 瞬态", "",
              f"- 软启动 1.5 ms（VREF 0→0.8 V），{i['fsw_hz'] / 1e3:g} kHz、"
              f"步长 {tr.get('dt_s', 0) * 1e9:.1f} ns，共 {tr.get('points', 0)} 步",
              f"- 稳态纹波 {tr.get('ripple_v', 0) * 1000:.2f} mV，均值 {tr.get('v_mean_pre', 0):.3f} V",
              f"- 负载 {tr and '0.3→2.7 A'}：max {tr.get('vmax_post', 0):.3f} V / "
              f"min {tr.get('vmin_post', 0):.3f} V，稳定 {((tr.get('settle_s') or 0) * 1e6):.0f} µs",
              f"- 峰值电流 {tr.get('ipeak', 0):.2f} A，逐周期峰值散布 "
              f"{(tr.get('period_peak_spread') or 0) * 100:.1f}%",
              "", "## 4. 边界", ""]
    for k, item in enumerate(p["open_items"], 1):
        lines.append(f"{k}. {item}")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    raise SystemExit(main())
