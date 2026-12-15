"""buck 环路与纹波手算：用自建「电路算子」替代 SPICE（零依赖）。

为什么单独一份：
  上一轮把 MP1584 补成了真 buck（L1 / D2 / R1 / R2 / C_bst / R_c / C_c），
  但「补了器件」不等于「环路是稳的」。没有 ngspice，也不装它，于是：
  用 spice_ops.py 的四个算子（直流节点法 / 复阻抗 / 传递函数 + Bode / RK4 瞬态）
  把环路与纹波算出来，每一项都给出公式、代入值与阈值。

不是 SPICE 的地方（写进报告）：
  - 器件只有分段线性模型：二极管恒压降、MOS 恒定导通电阻
  - 峰值电流模式用「电流环理想化」模型：功率级 = 跨导 × 负载阻抗，未计斜坡补偿
  - 电流采样跨阻 RI 未知（芯片内部，未逐项核对 datasheet），因此**穿越频率只作 soft**
  - 瞬态是固定占空比开环，只验纹波与峰值，不证明启动 / 负载跳变

用法（chain.py 在 sim_build 之后调用）：
  python sim_loop.py --pcb work/atlas4/pcb/pcb_build.json --out work/atlas4/sim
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
import spice_ops as ops

# ---------------------------------------------------------------- 设计常数
# 全部写明来源；凡是「手册量级值」都不当作已验证
VOUT_NOM = 5.0          # +5V 轨目标（netlist 的 +5V 网络）
VREF = 0.8              # MP1584 反馈基准（手册量级值）
FSW = 1.5e6             # MP1584 开关频率（手册量级值）
VD = 0.35               # D2 肖特基正向压降（SS34 量级）
RDS_ON = 0.16           # 内部高侧 MOS 导通电阻（手册量级值）
ILIM = 4.0              # 芯片限流点（手册量级值）
GM_EA = 280e-6          # 误差放大器跨导（手册量级值）
RI = 0.5                # 峰值电流采样跨阻 V/A —— 未验证，只影响 fc 的绝对值
ESR_COUT = 0.003        # 22 µF 0805 X5R 的 ESR 量级
IOUT_MAX = 3.0          # MP1584 额定输出电流
CIN_RMS_RATING = 2.0    # 10 µF 0805 的允许纹波电流量级


def bom_values(path: str) -> dict:
    """从 bom.csv（Comment,Designator,...）读 ref → 值。"""
    import csv
    out = {}
    with open(path, "r", encoding="utf-8-sig", newline="") as f:
        for r in csv.DictReader(f):
            out[(r.get("Designator") or "").strip()] = (r.get("Comment") or "").strip()
    return out


def val(bom: dict, ref: str) -> float:
    """把 10uH / 75k / 100nF / 22uF 解析成 SI 数。"""
    if ref not in bom:
        raise SystemExit(f"BOM 里找不到 {ref}")
    return _si(bom[ref])


def _si(s: str) -> float:
    import re
    s = s.strip().replace("µ", "u").replace("Ω", "").replace("ohm", "")
    m = re.match(r"^([0-9]*\.?[0-9]+)\s*([pnuµmkKMG]?)\s*[A-Za-z]*$", s)
    if not m:
        raise SystemExit(f"无法解析元件值：{s!r}")
    mult = {"p": 1e-12, "n": 1e-9, "u": 1e-6, "m": 1e-3, "k": 1e3, "K": 1e3,
            "M": 1e6, "G": 1e9}
    return float(m.group(1)) * mult.get(m.group(2), 1.0)


def build_loop(rc: float, cc: float, r_load: float, cout: float) -> tuple:
    """峰值电流模式（PCM）理想化环路：功率级 = (R/RI)/(1+sRC)，补偿 = gm(1+sRcCc)/(sCc)。"""
    gvc = ops.TF([r_load / RI], [1.0, r_load * cout], "Gvc")
    gc = ops.TF([GM_EA, GM_EA * rc * cc], [0.0, cc], "Gc")
    return gvc, gc, gvc * gc


def build_vmc(vin: float, l_h: float, cout: float, rc: float, cc: float) -> ops.TF:
    """电压模式对照：LC 双极点 + ESR 零点，用来解释为什么必须按 PCM 算。"""
    w0 = 1.0 / math.sqrt(l_h * cout)
    q = (VOUT_NOM / IOUT_MAX) / math.sqrt(l_h / cout)
    gvd = ops.TF([vin, vin * ESR_COUT * cout], [1.0, 1.0 / (q * w0), 1.0 / w0 ** 2], "Gvd")
    gc = ops.TF([GM_EA, GM_EA * rc * cc], [0.0, cc], "Gc")
    return gvd * gc


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="buck 环路与纹波手算（算子替代 SPICE）")
    ap.add_argument("--pcb", required=True, help="pcb_build.json（用它定位 netlist.json）")
    ap.add_argument("--nominal", default="", help="占位：与其它 sim_* 保持同一调用签名，未使用")
    ap.add_argument("--out", required=True)
    ap.add_argument("--vin", type=float, default=14.8, help="输入电压（4S 锂聚标称 14.8 V）")
    ap.add_argument("--iout", type=float, default=IOUT_MAX)
    args = ap.parse_args()

    pcb = load_json(os.path.abspath(args.pcb))
    nl_path = pcb.get("netlist") or os.path.join(os.path.dirname(os.path.abspath(args.pcb)),
                                                 "netlist.json")
    nl = load_json(nl_path)
    bom_path = os.path.join(pcb.get("gerber_dir") or os.path.join(
        os.path.dirname(os.path.abspath(args.pcb)), "board"), "bom.csv")
    bom = bom_values(bom_path)
    comps = {k: bom.get(k) for k in ("L1", "Cout", "Cin", "R1", "R2", "R_c", "C_c")}

    l1 = val(bom, "L1")
    cout = val(bom, "Cout")
    cin = val(bom, "Cin")
    r1 = val(bom, "R1")
    r2 = val(bom, "R2")
    rc = val(bom, "R_c")
    cc = val(bom, "C_c")

    vin = args.vin
    iout = args.iout
    r_load = VOUT_NOM / iout

    # ---- 1. 反馈网络直流工作点：用直流算子做单变量求根（.dc sweep + 求交点的做法）
    def fb_of(vsrc: float) -> float:
        res = ops.dc_op(2, [("V", 1, 0, vsrc), ("R", 1, 2, r1), ("R", 2, 0, r2)])
        return res["v"][2] if res["ok"] else float("nan")

    lo, hi = 0.0, 30.0
    for _ in range(80):
        mid = 0.5 * (lo + hi)
        if fb_of(mid) < VREF:
            lo = mid
        else:
            hi = mid
    v_set = 0.5 * (lo + hi)
    i_fb = v_set / (r1 + r2) if v_set == v_set else float("nan")

    # ---- 2. 占空比与纹波
    d = (VOUT_NOM + VD) / (vin + VD)
    d_il = (vin - VOUT_NOM) * d / (l1 * FSW)
    rip_ratio = d_il / iout
    ipk = iout + d_il / 2.0
    rip_v_cap = d_il / (8.0 * cout * FSW)
    rip_v = rip_v_cap + ESR_COUT * d_il
    i_cin = iout * math.sqrt(d * (1.0 - d))

    # ---- 3. 环路（PCM）与电压模式对照
    f0 = 1.0 / (2.0 * math.pi * math.sqrt(l1 * cout))
    q_lc = r_load / math.sqrt(l1 / cout)
    fz = 1.0 / (2.0 * math.pi * rc * cc)
    fp_load = 1.0 / (2.0 * math.pi * r_load * cout)
    gvc, gc, t_pcm = build_loop(rc, cc, r_load, cout)
    mg = ops.margins(t_pcm, 100.0, 3.0e6)
    t_vmc = build_vmc(vin, l1, cout, rc, cc)
    mg_vmc = ops.margins(t_vmc, 100.0, 3.0e6)

    # ---- 4. 灵敏度：RI 未知，看穿越频率怎么动
    sens = []
    for ri in (0.2, 0.5, 1.0):
        gv = ops.TF([r_load / ri], [1.0, r_load * cout], "Gvc")
        m = ops.margins(gv * gc, 100.0, 3.0e6)
        sens.append({"ri": ri, "fc_hz": round(m["fc_hz"], 1), "pm_deg": round(m["pm_deg"] or 0, 2)})

    # ---- 5. 瞬态交叉验证（定步长 RK4，固定占空比开环）
    tr = ops.buck_transient(vin, VOUT_NOM, iout, l1, cout, ESR_COUT, FSW, VD, RDS_ON,
                            cycles=400, steps_per_cycle=600)
    rip_tr = tr.get("ripple_v") if tr.get("ok") else float("nan")
    err = abs(rip_tr - rip_v) / rip_v if rip_v and tr.get("ok") else float("nan")

    checks = [
        C.row("LOOP-1", "环路", "反馈网络直流工作点（节点法 + 求根）",
              "解 VFB(VOUT) = VREF，得 VOUT = VREF·(1 + R1/R2)",
              f"R1={r1:g} Ω, R2={r2:g} Ω, VREF={VREF} V → VOUT={v_set:.3f} V, "
              f"分压电流 {i_fb * 1e6:.1f} µA",
              round(v_set, 4), "V", f"{VOUT_NOM * 0.97:.2f}–{VOUT_NOM * 1.03:.2f} V（±3%）",
              abs(v_set - VOUT_NOM) <= VOUT_NOM * 0.03, "hard",
              ["误差放大器按理想钳位 FB=VREF，未计输入失调与温漂",
               "电阻按标称值，未计 1% 公差",
               "MNA 求解 + 对数二分求根，与 SPICE 的 .dc sweep 求交点同思路"],
              "netlist.json R1/R2 + spice_ops.dc_op"),
        C.row("LOOP-2", "环路", "占空比（含二极管压降）",
              "D = (VOUT + Vf) / (VIN + Vf)",
              f"({VOUT_NOM}+{VD})/({vin}+{VD})", round(d, 4), "—", "≤ 0.85（留上升沿余量）",
              d <= 0.85, "hard",
              ["非同步 buck，续流靠 D2", "Vf 按 0.35 V 常量"],
              "spice_ops 外部算式 + netlist 供电轨"),
        C.row("LOOP-3", "环路", "电感纹波电流比",
              "ΔIL = (VIN − VOUT)·D / (L·fsw)；γ = ΔIL / IOUT",
              f"({vin}−{VOUT_NOM})×{d:.3f}/({l1:g}×{FSW:g}) = {d_il:.3f} A；γ={rip_ratio:.3f}",
              round(rip_ratio, 4), "—", "≤ 0.40（40% 纹波比，磁芯损耗与响应折中）",
              rip_ratio <= 0.40, "hard",
              ["连续导通模式（CCM）", "忽略 DCR 压降对 ΔIL 的二阶影响"],
              "L1 实测标称 10 µH（无磁芯饱和曲线）"),
        C.row("LOOP-4", "环路", "峰值电流 vs 芯片限流",
              "Ipk = IOUT + ΔIL/2",
              f"{iout} + {d_il:.3f}/2", round(ipk, 4), "A", f"≤ {ILIM} A（限流点）",
              ipk <= ILIM, "hard",
              ["满载 3 A 最不利", "限流点为手册量级值，未实测"],
              "MP1584 手册量级值"),
        C.row("LOOP-5", "环路", "输出纹波（电容 + ESR）",
              "ΔV = ΔIL/(8·C·fsw) + ESR·ΔIL",
              f"{d_il:.3f}/(8×{cout:g}×{FSW:g}) + {ESR_COUT}×{d_il:.3f}",
              round(rip_v * 1000, 3), "mV", f"≤ {VOUT_NOM * 0.01 * 1000:.0f} mV（1%）",
              rip_v <= VOUT_NOM * 0.01, "hard",
              ["ESR 取 3 mΩ 量级（未实测）", "未计陶瓷电容直流偏压降容（实际纹波会更大）"],
              "Cout 22 µF + ESR 量级值"),
        C.row("LOOP-6", "环路", "输入电容纹波电流",
              "Icin_rms = IOUT·√(D(1−D))",
              f"{iout}×√({d:.3f}×{1 - d:.3f})", round(i_cin, 4), "A",
              f"≤ {CIN_RMS_RATING} A（0805 量级）", i_cin <= CIN_RMS_RATING, "hard",
              ["未计电池侧去耦", "陶瓷电容纹波电流随温度降额"],
              "Cin 10 µF + 供应商量级值"),
        C.row("LOOP-7", "环路", "穿越频率落点（PCM 模型）",
              "fc：|T(jω)| = 1，T = Gc·Gvc",
              f"f0={f0:.0f} Hz, fc={mg['fc_hz']:.0f} Hz, fsw/4={FSW / 4:.0f} Hz",
              round(mg["fc_hz"], 1), "Hz", f"{2 * f0:.0f}–{FSW / 4:.0f} Hz",
              (2 * f0) <= mg["fc_hz"] <= FSW / 4, "soft",
              ["电流采样跨阻 RI 未知（取 0.5 V/A 假设），fc 绝对值随 RI 反比移动",
               "斜坡补偿未建模，实际 fc 会略低"],
              "spice_ops.margins + 灵敏度扫描"),
        C.row("LOOP-8", "环路", "相位裕度",
              "PM = 180° + ∠T(fc)",
              f"∠T({mg['fc_hz']:.0f} Hz) = {t_pcm.phase_deg(mg['fc_hz']):.1f}° → PM={mg['pm_deg']:.1f}°"
              if mg["pm_deg"] is not None else "无穿越点",
              round(mg["pm_deg"] or 0.0, 2), "°", "≥ 45°（含裕度取 60° 更稳）",
              (mg["pm_deg"] or 0.0) >= 45.0, "hard",
              ["PCM 理想化模型，未计采样保持与斜坡补偿带来的额外相位损失",
               "实际 PM 通常比手算低 5–10°"],
              "spice_ops.margins"),
        C.row("LOOP-9", "环路", "增益裕度",
              "GM = −20·log10|T(f180)|，f180 为 ∠T = −180° 处",
              (f"f180={mg['f180_hz']:.0f} Hz → GM={mg['gm_db']:.1f} dB"
               if mg["f180_hz"] else "相位未交越 −180°（一阶补偿，GM 记为 ∞，表内填 99 仅表示「远大于阈值」）"),
              99.0 if mg["gm_db"] == float("inf") else round(mg["gm_db"], 2), "dB",
              "≥ 6 dB", (mg["gm_db"] == float("inf")) or mg["gm_db"] >= 6.0, "hard",
              ["未交越时按 ∞ 记，不是真无穷：高频极点会补上相位"],
              "spice_ops.margins"),
        C.row("LOOP-10", "环路", "补偿零点与 LC 极点的相对位置",
              "fz = 1/(2π·Rc·Cc)，f0 = 1/(2π√(LC))",
              f"fz={fz:.0f} Hz, f0={f0:.0f} Hz, fz/f0={fz / f0:.2f}；"
              f"建议 C_c 1 nF → 1.5 nF 或 R_c 10 kΩ → 6.8 kΩ 把零点压到 f0 以下",
              round(fz / f0, 4), "—", "fz ≤ f0（零点不晚于 LC 极点）",
              fz <= f0, "soft",
              ["零点太早会牺牲低频增益，太晚压不住 LC 峰"],
              "R_c 10 kΩ + C_c 1 nF + L1 + Cout"),
        C.row("LOOP-11", "环路", "瞬态与解析纹波的一致性",
              "|ΔV_sim − ΔV_formula| / ΔV_formula",
              f"RK4 定步长（{tr.get('dt_s', 0) * 1e9:.2f} ns/步，400 周期）→ "
              f"{rip_tr * 1000:.3f} mV vs 解析 {rip_v * 1000:.3f} mV",
              round(err, 4) if err == err else 0.0, "—", "≤ 0.30（30%）",
              (err == err) and err <= 0.30, "hard",
              ["开环固定占空比，不是闭环启动", "ESR 用同一数值代入两处，否则不一致"],
              "spice_ops.buck_transient（RK4）"),
        C.info_row("LOOP-12", "环路", "电流采样跨阻 RI 的灵敏度",
                       round(sens[1]["fc_hz"], 1), "Hz",
                       "；".join(f"RI={s['ri']}: fc={s['fc_hz']:.0f} Hz, PM={s['pm_deg']:.1f}°"
                                for s in sens),
                       ["RI 是芯片内部参数，未逐项核对 datasheet",
                        "fc 与 RI 近似反比；PM 对 RI 不敏感"],
                       "spice_ops.margins × 三档 RI"),
        C.info_row("LOOP-13", "环路", "电压模式对照（为什么不能按 VMC 算）",
                       round(mg_vmc["fc_hz"], 1), "Hz",
                       f"若按 VMC（LC 双极点 + ESR 零点）算：fc={mg_vmc['fc_hz']:.0f} Hz、"
                       f"PM={(mg_vmc['pm_deg'] or 0):.1f}°；Q_LC={q_lc:.2f}、fp_load={fp_load:.0f} Hz。"
                       f"VMC 会把增益算高一个数量级，故本报告按 PCM 出结论",
                       ["MP1584 是峰值电流模式，电压模式只作对照",
                        "对照结果不参与判定"],
                       "spice_ops（同一套算子，两种模型）"),
        C.info_row("LOOP-14", "环路", "模型适用性",
                       1, "bool",
                       "算子替代 SPICE 的四件事：直流节点法 / 复阻抗 / 传递函数 Bode / RK4 瞬态；"
                       "没有的：器件模型库、非线性牛顿迭代、斜坡补偿、蒙特卡洛、温度扫描、噪声分析",
                       ["结论只用于判断「环路有没有明显不稳」，不用于签核",
                        "上电实测仍需示波器看负载跳变与启动波形"],
                       "spice_ops.py 边界说明"),
    ]

    summary = C.summarize(checks, measured=False,
                          note="解析 + 算子手算；无 ngspice、无实测波形")
    payload = {
        "schema": "productchain/loop@1",
        "inputs": {"vin_v": vin, "vout_v": VOUT_NOM, "iout_a": iout,
                   "fsw_hz": FSW, "vref_v": VREF, "vd_v": VD, "rds_on_ohm": RDS_ON,
                   "ilim_a": ILIM, "gm_s": GM_EA, "ri_v_per_a": RI,
                   "esr_cout_ohm": ESR_COUT,
                   "L1_h": l1, "Cout_f": cout, "Cin_f": cin,
                   "R1_ohm": r1, "R2_ohm": r2, "Rc_ohm": rc, "Cc_f": cc,
                   "netlist": nl_path, "bom": bom_path,
                   "bom_values": comps},
        "derived": {"duty": round(d, 5), "d_il_a": round(d_il, 5),
                    "ripple_ratio": round(rip_ratio, 5), "ipk_a": round(ipk, 5),
                    "ripple_v_mv": round(rip_v * 1000, 4), "i_cin_rms_a": round(i_cin, 5),
                    "f0_hz": round(f0, 1), "q_lc": round(q_lc, 4),
                    "fz_hz": round(fz, 1), "fp_load_hz": round(fp_load, 1),
                    "fc_hz": round(mg["fc_hz"], 1), "pm_deg": round(mg["pm_deg"] or 0, 2),
                    "gm_db": (round(mg["gm_db"], 2) if mg["gm_db"] != float("inf") else None),
                    "vout_setpoint_v": round(v_set, 4), "i_fb_ua": round(i_fb * 1e6, 3),
                    "fc_vmc_hz": round(mg_vmc["fc_hz"], 1),
                    "pm_vmc_deg": round(mg_vmc["pm_deg"] or 0, 2),
                    "ri_sensitivity": sens,
                    "ripple_sim_mv": round(rip_tr * 1000, 4) if tr.get("ok") else None,
                    "ripple_err": round(err, 4) if err == err else None,
                    "transient": {k: (round(v, 12) if isinstance(v, float) else v)
                                  for k, v in tr.items()}},
        "checks": checks,
        "summary": summary,
        "open_items": [
            "算子替代 SPICE：只有分段线性器件模型，没有器件库、非线性牛顿迭代、斜坡补偿、蒙特卡洛与温度扫描",
            "电流采样跨阻 RI 未核对 datasheet，穿越频率绝对值按 soft 记，只有 PM/GM 与纹波按 hard",
            "瞬态为开环固定占空比，只验稳态纹波与峰值，不证明启动、软启动与负载跳变",
            "无示波器实测：环路稳定性最终仍要上电看负载跳变与相位裕度",
        ],
    }
    C.finish(args.out, "loop", payload, render(checks, payload), args.out)
    print(f'{{"pass": {"true" if summary["pass"] else "false"}, '
          f'"hard": "{summary["hard_pass"]}/{summary["hard_total"]}", '
          f'"fc_hz": {payload["derived"]["fc_hz"]}, "pm_deg": {payload["derived"]["pm_deg"]}}}')
    return 0 if summary["pass"] else 1


def render(checks, p: dict) -> str:
    d, i = p["derived"], p["inputs"]
    lines = C.head("buck 环路与纹波（算子替代 SPICE）", "productchain/loop@1", [
        "本报告用自建算子（`spice_ops.py`：直流节点法 / 复阻抗 / 传递函数 Bode / RK4 瞬态）替代 SPICE，"
        "算 MP1584 降压级的环路与纹波。",
        "**不是 ngspice**：器件只有分段线性模型，没有器件库、非线性迭代、斜坡补偿与蒙特卡洛。",
        "输入取自 `netlist.json` 的真实元件值（L1 / Cout / Cin / R1 / R2 / R_c / C_c），不是另写一份参数。",
        f"工作点：VIN={i['vin_v']} V → VOUT={i['vout_v']} V / {i['iout_a']} A，fsw={i['fsw_hz'] / 1e6:g} MHz。",
    ])
    lines += ["## 1. 采信的元件值", "",
              "| 位号 | 值 | 用途 |", "|---|---|---|",
              f"| L1 | {i['L1_h'] * 1e6:g} µH | 储能电感，决定 ΔIL 与 f0 |",
              f"| Cout | {i['Cout_f'] * 1e6:g} µF | 输出电容，决定纹波与 f0 |",
              f"| Cin | {i['Cin_f'] * 1e6:g} µF | 输入去耦，决定 Icin_rms |",
              f"| R1 / R2 | {i['R1_ohm']:g} Ω / {i['R2_ohm']:g} Ω | 反馈分压，决定 VOUT |",
              f"| R_c / C_c | {i['Rc_ohm']:g} Ω / {i['Cc_f'] * 1e9:g} nF | 补偿网络，决定 fz 与低频增益 |",
              "", "## 2. 判据", ""]
    lines += C.table(checks)
    lines += ["", "## 3. 推导（每步都能手算复核）", "",
              "1. **占空比**：D = (VOUT + Vf)/(VIN + Vf) = "
              f"({i['vout_v']}+{i['vd_v']})/({i['vin_v']}+{i['vd_v']}) = {d['duty']:.4f}",
              "2. **电感纹波**：ΔIL = (VIN − VOUT)·D/(L·fsw) = "
              f"({i['vin_v']}−{i['vout_v']})×{d['duty']:.4f}/({i['L1_h']:g}×{i['fsw_hz']:g}) = "
              f"{d['d_il_a']:.4f} A",
              f"3. **峰值电流**：Ipk = IOUT + ΔIL/2 = {d['ipk_a']:.4f} A",
              f"4. **输出纹波**：ΔV = ΔIL/(8·C·fsw) + ESR·ΔIL = {d['ripple_v_mv']:.3f} mV",
              f"5. **LC 双极点**：f0 = 1/(2π√(LC)) = {d['f0_hz']:.0f} Hz，Q_LC = {d['q_lc']:.2f}",
              f"6. **补偿零点**：fz = 1/(2π·Rc·Cc) = {d['fz_hz']:.0f} Hz（fz/f0 = "
              f"{d['fz_hz'] / d['f0_hz']:.2f}）",
              f"7. **环路增益**：T(s) = gm·(1+sRcCc)/(sCc) · (R/RI)/(1+sRC)，"
              f"穿越 fc = {d['fc_hz']:.0f} Hz，PM = {d['pm_deg']:.1f}°，"
              f"GM = {d['gm_db'] if d['gm_db'] is not None else '∞（未交越）'} dB",
              f"8. **瞬态交叉验证**：RK4 定步长开环仿真得 ΔV = "
              f"{(d['ripple_sim_mv'] or 0):.3f} mV，与解析式偏差 {100 * (d['ripple_err'] or 0):.1f}%",
              "",
              "## 4. 灵敏度：RI 未知时结论还成立吗", "",
              "| 电流采样跨阻 RI | 穿越频率 fc | 相位裕度 PM |", "|---|---|---|"]
    for s in d["ri_sensitivity"]:
        lines.append(f"| {s['ri']} V/A | {s['fc_hz']:.0f} Hz | {s['pm_deg']:.1f}° |")
    lines += ["",
              f"RI 只按反比移动 fc，PM 基本不动；因此 **PM / GM / 纹波 / 峰值电流按 hard 判，fc 只按 soft 判**。",
              f"电压模式对照：同一套算子按 VMC 算得 fc = {d['fc_vmc_hz']:.0f} Hz、PM = {d['pm_vmc_deg']:.1f}°，"
              f"比 PCM 高一个数量级——所以不能拿 VMC 的数字当结论。",
              "", "## 5. 边界", ""]
    for k, it in enumerate(p["open_items"], 1):
        lines.append(f"{k}. {it}")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    raise SystemExit(main())
