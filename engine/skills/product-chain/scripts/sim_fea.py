"""结构等效分析（Euler-Bernoulli 梁 + Kirchhoff 薄板，零依赖）。

不是三维有限元：没有网格、没有单元、没有求解器。
用两套经典解把“会不会断、会不会软、螺栓会不会被压塌”算出来：

  机臂  = 端部受集中力的悬臂梁        σ = M·c / I（方管截面）
  底板  = 四边简支均布载荷薄板        σ = 0.617·p·b²/t²，w = 0.0102·p·b⁴/D（a/b≈2）
  螺栓  = 孔壁挤压                     σ = F / (d·t)，孔边再乘 Kt=3
  坠落  = 能量法折成等效静载          a = v²/(2s)，F = m·a

边界：等效静载把 1.2 m 自由落体折成一次静力加载，忽略回弹、塑性耗散与整机翻转；
真实结论必须做跌落试验或显式动力学（LS-DYNA / Abaqus）。

系数来源：a/b≈2 四边简支板的 Timoshenko 表值（w 系数 0.0102、弯矩系数 0.1028，
σ 系数 6×0.1028=0.617）；数值有限元复核见 sim_fem.py（FE 与 Navier 级数互相验证）。
"""

from __future__ import annotations

import argparse
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import load_json, utf8_stdout
from sim_common import dump, finish, head, info_row, row, summarize, table

G = 9.81

INPUTS = {
    "material": {"value": "6061-T6", "source": "nominal.json 结构件材料"},
    "E_gpa": {"value": 68.9, "source": "6061-T6 弹性模量"},
    "nu": {"value": 0.33, "source": "6061-T6 泊松比"},
    "yield_mpa": {"value": 276.0, "source": "6061-T6 屈服强度（保守取 T6 下限）"},
    "density": {"value": 2700.0, "source": "铝密度 kg/m³"},
    "mass_kg": {"value": 1.35, "source": "brief §3 起飞重量上限（最不利）"},
    "drop_m": {"value": 1.2, "source": "brief §4 1.2 m 自由落体工况"},
    "stop_mm": {"value": 2.0, "source": "起落架压溃行程 2 mm（PA12 腿 + 硅胶垫）"},
    "arm_tip_n": {"value": 50.0, "source": "brief §4 桨端横向冲击 50 N"},
    "arm_wall_mm": {"value": 1.6, "source": "机臂 21×21 方管壁厚（part_geom tube）"},
    "screw_d_mm": {"value": 3.0, "source": "BOM SCR-M3X10：M3"},
    "screw_n": {"value": 16, "source": "BOM M3 螺钉 16 颗"},
    "sf_min": {"value": 1.5, "source": "无人机结构惯例：静强度安全系数 ≥1.5"},
    "kt_hole": {"value": 3.0, "source": "光孔边应力集中系数 Kt≈3（无衬套）"},
    "rotor_1p_hz": {"value": 227.0, "source": "920KV × 14.8 V → 13616 rpm → 1P ≈ 227 Hz"},
}


def plate_sigma(p_pa: float, b_m: float, t_m: float) -> float:
    """四边简支矩形板（a/b≈2）中心最大弯曲应力，Pa。系数 0.617 = 6×0.1028。"""
    return 0.617 * p_pa * (b_m ** 2) / (t_m ** 2)


def plate_w(p_pa: float, b_m: float, t_m: float, E: float, nu: float) -> float:
    """四边简支矩形板（a/b≈2）中心挠度，m；系数 0.0102 对应 D = E·t³/12(1−ν²)。"""
    d = E * t_m ** 3 / (12.0 * (1.0 - nu ** 2))
    return 0.0102 * p_pa * (b_m ** 4) / d


def build(nominal: dict, pcb: dict) -> tuple:
    parts = {p["part"]: p for p in (nominal.get("parts") or [])}
    frame = parts.get("body_frame") or {"dims_mm": [212.2, 105.0, 4.0]}
    L_mm, B_mm, T_mm = [float(v) for v in frame["dims_mm"]]
    arm = max((p for p in parts.values() if p["part"].startswith("arm")),
              key=lambda p: max(p["dims_mm"]), default={"part": "arm", "dims_mm": [71.8, 21, 21]})
    arm_len = max(arm["dims_mm"]) / 1000.0
    arm_t = min(arm["dims_mm"]) / 1000.0

    E = INPUTS["E_gpa"]["value"] * 1e9
    nu = INPUTS["nu"]["value"]
    sy = INPUTS["yield_mpa"]["value"] * 1e6
    rho = INPUTS["density"]["value"]
    m = INPUTS["mass_kg"]["value"]
    checks = []

    # ---------------- 坠落：能量法 → 等效静载 ----------------
    v = math.sqrt(2.0 * G * INPUTS["drop_m"]["value"])
    s = INPUTS["stop_mm"]["value"] / 1000.0
    a_eq = v ** 2 / (2.0 * s)
    f_eq = m * a_eq
    area = (L_mm / 1000.0) * (B_mm / 1000.0)
    p_eq = f_eq / area

    sig = plate_sigma(p_eq, B_mm / 1000.0, T_mm / 1000.0)
    sf = sy / sig
    checks.append(row(
        "FEA-1", "FEA", "1.2 m 坠落：底板弯曲应力",
        "a = v²/2s；p = m·a/A；σ = 0.617·p·b²/t²（a/b≈2）",
        f"v={v:.2f} m/s, a={a_eq:.0f} m/s²({a_eq / G:.0f}g), F={f_eq:.0f} N, "
        f"p={p_eq / 1e3:.0f} kPa, σ={sig / 1e6:.1f} MPa",
        round(sig / 1e6, 1), "MPa", f"<= {sy / 1e6 / INPUTS['sf_min']['value']:.0f} MPa"
        f"（屈服 {sy / 1e6:.0f} / SF {INPUTS['sf_min']['value']}）",
        sf >= INPUTS["sf_min"]["value"], "hard",
        ["坠落按一次等效静载，忽略回弹与塑性耗散",
         "底板按四边简支、均布载荷、a/b≈2 的板解，实际边界由 16 颗螺钉约束，偏保守"],
        "INPUTS + nominal.json body_frame.dims_mm"))

    w = plate_w(p_eq, B_mm / 1000.0, T_mm / 1000.0, E, nu)
    checks.append(row(
        "FEA-2", "FEA", "坠落：底板中心挠度",
        "w = 0.0102·p·b⁴/D，D = E·t³/12(1−ν²)",
        f"D={E * (T_mm / 1000) ** 3 / (12 * (1 - nu ** 2)):.1f} N·m, w={w * 1e3:.2f} mm",
        round(w * 1e3, 2), "mm", f"<= {T_mm / 2:.1f} mm（板厚一半）",
        w * 1e3 <= T_mm / 2.0, "soft",
        ["挠度在板厚一半以内，但余量不大；真正敏感的是起落架压溃行程（行程减半 → 挠度翻倍）",
         "简支边界偏保守；实际螺钉连接介于简支与固支之间"],
        "板解 + nominal.json body_frame.dims_mm"))

    # ---------------- 机臂：端部 50 N ----------------
    t_arm = arm_t
    wall = INPUTS["arm_wall_mm"]["value"] / 1000.0
    i_arm = (t_arm ** 4 - (t_arm - 2.0 * wall) ** 4) / 12.0
    mom = INPUTS["arm_tip_n"]["value"] * arm_len
    sig_arm = mom * (t_arm / 2.0) / i_arm
    sf_arm = sy / sig_arm
    checks.append(row(
        "FEA-3", "FEA", "机臂端部 50 N：根部弯曲应力",
        "σ = M·c/I，I = (t⁴−(t−2s)⁴)/12（方管）",
        f"M={mom:.1f} N·m, I={i_arm * 1e12:.0f} mm⁴, σ={sig_arm / 1e6:.2f} MPa",
        round(sig_arm / 1e6, 2), "MPa", f"<= {sy / 1e6 / INPUTS['sf_min']['value']:.0f} MPa",
        sf_arm >= INPUTS["sf_min"]["value"], "hard",
        [f"按最长机臂 {arm['part']} 取 L={arm_len * 1000:.1f} mm、"
         f"方管 {t_arm * 1000:.0f} mm、壁厚 {wall * 1000:.1f} mm",
         "未计桨端陀螺力矩与电机振动叠加"],
        "INPUTS.arm_tip_n + nominal.json arm dims"))

    # ---------------- 螺栓挤压 ----------------
    f_screw = f_eq / INPUTS["screw_n"]["value"]
    d = INPUTS["screw_d_mm"]["value"] / 1000.0
    sig_br = f_screw / (d * (T_mm / 1000.0))
    sf_br = sy / sig_br
    checks.append(row(
        "FEA-4", "FEA", "M3 螺钉孔壁挤压应力",
        "σ = F_screw / (d·t)",
        f"F={f_screw:.0f} N / ({d * 1000:.0f} mm × {T_mm:.1f} mm)，σ={sig_br / 1e6:.1f} MPa",
        round(sig_br / 1e6, 1), "MPa", f"<= {sy / 1e6 / INPUTS['sf_min']['value']:.0f} MPa",
        sf_br >= INPUTS["sf_min"]["value"], "hard",
        ["按坠落等效静载平均分到 16 颗螺钉，未计偏载", "孔壁无衬套，承压面积按 d·t 计"],
        "INPUTS.screw + BOM 数量"))

    sig_local = sig_br * INPUTS["kt_hole"]["value"]
    checks.append(row(
        "FEA-5", "FEA", "孔边峰值应力（Kt=3）",
        "σ_peak = Kt · σ_bearing",
        f"3 × {sig_br / 1e6:.1f} = {sig_local / 1e6:.1f} MPa",
        round(sig_local / 1e6, 1), "MPa", f"<= {sy / 1e6:.0f} MPa（屈服）",
        sig_local <= sy, "soft",
        ["Kt=3 取光孔经验值；倒角或加衬套可降到 2 以下",
         "峰值应力区局部屈服会被周围弹性区约束，不直接等于断裂"],
        "Kt 经验值 + FEA-4 结果"))

    # ---------------- 频率 ----------------
    A = t_arm ** 2 - (t_arm - 2.0 * wall) ** 2
    f_arm = 0.5595 / (arm_len ** 2) * math.sqrt(E * i_arm / (rho * A))
    d_pl = E * (T_mm / 1000) ** 3 / (12.0 * (1.0 - nu ** 2))
    f_plate = (math.pi / 2.0) * math.sqrt(d_pl / (rho * T_mm / 1000.0)) * \
              (1.0 / (L_mm / 1000.0) ** 2 + 1.0 / (B_mm / 1000.0) ** 2)
    one_p = INPUTS["rotor_1p_hz"]["value"]
    margin = min(f_arm, f_plate) / one_p
    checks.append(row(
        "FEA-6", "FEA", "一阶频率对旋翼 1P 的裕度",
        "f_arm = 0.5595/L²·√(EI/ρA)；f_plate = (π/2)√(D/ρt)(1/a²+1/b²)",
        f"臂 {f_arm:.0f} Hz、板 {f_plate:.0f} Hz；1P = {one_p:.0f} Hz → 最小裕度 {margin:.1f}×",
        round(margin, 2), "×", ">= 2×",
        margin >= 2.0, "soft",
        ["单梁/单板一阶弯曲，未做整机模态与桨-臂耦合", "1P 按满油门转速估，实际工作转速更低"],
        "INPUTS.rotor_1p_hz"))

    checks.append(info_row(
        "FEA-7", "FEA", "模型适用性", 1, "bool",
        "梁+板两套闭式解，无网格；二维有限元（梁单元+板单元、带网格收敛）见 FEM.md；"
        "两者都没有三维实体网格、接触、塑性、疲劳",
        ["用于判断量级与整改方向，不用于签署结构强度结论"], "本脚本"))

    # ---------------- 整改复算（what-if，不是已改设计） ----------------
    t2 = 4.0 / 1000.0 * 1.5          # 底板 4 → 6 mm（加厚 50%）
    sig2 = plate_sigma(p_eq, B_mm / 1000.0, t2)
    w2 = plate_w(p_eq, B_mm / 1000.0, t2, E, nu)
    checks.append(row(
        "FEA-8", "FEA", "整改复算：底板 4→6 mm",
        "同上，t=6 mm（σ ∝ 1/t²、w ∝ 1/t³）",
        f"σ {sig / 1e6:.1f} → {sig2 / 1e6:.1f} MPa，w {w * 1e3:.2f} → {w2 * 1e3:.2f} mm",
        round(w2 * 1e3, 2), "mm", f"<= {t2 * 1e3 / 2:.1f} mm（新板厚一半）",
        w2 * 1e3 <= t2 * 1e3 / 2.0, "soft",
        ["这是**方案复算**：主模型仍是 4 mm，改厚会动到 STL/STEP/质量/包络，未执行",
         "加厚比加筋更好算；加筋需要截面惯性矩，本脚本不含"],
        "本脚本 what-if",
        {"requires_design_change": True, "baseline_id": "FEA-2",
         "sigma_mpa": round(sig2 / 1e6, 1), "delta_mm": round(w2 * 1e3 - w * 1e3, 2)}))

    meta = {
        "impact": {"v_ms": round(v, 2), "a_ms2": round(a_eq, 0), "g": round(a_eq / G, 0),
                   "F_n": round(f_eq, 0), "p_kpa": round(p_eq / 1e3, 1)},
        "sigma_plate_mpa": round(sig / 1e6, 1), "sf_plate": round(sf, 2),
        "w_plate_mm": round(w * 1e3, 2),
        "w_plate_fix_mm": round(w2 * 1e3, 2), "sigma_plate_fix_mpa": round(sig2 / 1e6, 1),
        "sigma_arm_mpa": round(sig_arm / 1e6, 2), "sf_arm": round(sf_arm, 1),
        "sigma_bearing_mpa": round(sig_br / 1e6, 1), "sf_bearing": round(sf_br, 1),
        "f_arm_hz": round(f_arm, 0), "f_plate_hz": round(f_plate, 0),
        "freq_margin": round(margin, 2), "board_mm": (pcb.get("board") or {}).get("board_mm"),
    }
    return checks, meta


def render(checks, meta) -> str:
    imp = meta["impact"]
    lines = head("结构等效分析（FEA）", "productchain/fea@1", [
        "**不是三维有限元**：机臂按悬臂梁、底板按简支薄板、螺钉按孔壁挤压，全是闭式解；"
        "带网格的二维有限元见 FEM.md。",
        "坠落用能量法折成一次等效静载；没有显式动力学、没有接触、没有塑性。",
        "结论用于判断量级与整改优先级，不能替代跌落试验与结构强度签署。",
    ])
    lines += ["## 1. 判据表", ""] + table(checks)
    lines += ["", "## 2. 坠落工况", "",
              f'- 落高 1.2 m → 触地速度 {imp["v_ms"]} m/s，压溃 2 mm → 等效 {imp["g"]}g、'
              f'{imp["F_n"]} N。',
              f'- 底板均布载荷 {imp["p_kpa"]} kPa → 弯曲应力 {meta["sigma_plate_mpa"]} MPa，'
              f'安全系数 {meta["sf_plate"]}（屈服 276 MPa）。',
              f'- 中心挠度 {meta["w_plate_mm"]} mm，在板厚一半（2.0 mm）以内：'
              f'强度与刚度都过关，但余量不大（约 1.8×）。',
              f'- 灵敏度：挠度 ∝ 1/压溃行程。行程 1 mm → 挠度约 '
              f'{meta["w_plate_mm"] * 2:.1f} mm（超限）；0.5 mm → 约 '
              f'{meta["w_plate_mm"] * 4:.1f} mm。**真正决定成败的是起落架压溃行程，不是铝板本身。**',
              f'- 加厚复算（FEA-8）：板厚 6 mm → 应力 {meta["sigma_plate_fix_mpa"]} MPa、'
              f'挠度 {meta["w_plate_fix_mm"]} mm；**主模型仍是 4 mm**，这是余量方案不是已改设计。',
              "", "## 3. 其它", "",
              f'- 机臂端部 50 N：根部应力 {meta["sigma_arm_mpa"]} MPa，安全系数 {meta["sf_arm"]}。',
              f'- M3 孔壁挤压 {meta["sigma_bearing_mpa"]} MPa（SF {meta["sf_bearing"]}），'
              f'孔边峰值再乘 3 后仍在屈服以下（FEA-5 soft）。',
              f'- 一阶频率：臂 {meta["f_arm_hz"]} Hz、板 {meta["f_plate_hz"]} Hz，'
              f'对 1P 227 Hz 最小裕度 {meta["freq_margin"]}×。',
              "", "## 4. 建议整改（按优先级）", "",
              "1. 起落架做成可更换的压溃薄弱环节：保证 2 mm 行程，比加厚底板更有效。",
              "2. 螺钉孔加倒角/衬套，把 Kt 从 3 降到 2 以下。",
              "3. 若实测挠度接近 2 mm，再加 2 条 3 mm 纵向筋或把板厚提到 6 mm（FEA-8）。",
              "", "## 5. 明确没做的事", "",
              "- 三维实体有限元/显式动力学：接触、塑性铰、回弹都不在闭式解里。",
              "- 无疲劳与振动台：摔一次和摔一百次是两回事，本报告只算静强度。",
              "- 无跌落试验：所有数字都是算出来的，实物必须按 brief 做 1.2 m 跌落验证。"]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="结构等效分析（FEA）")
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    nominal = load_json(args.nominal)
    pcb = load_json(args.pcb)
    checks, meta = build(nominal, pcb)
    summary = summarize(checks, measured=False, note="梁+板闭式解，非有限元、未做跌落试验")
    payload = {"schema": "productchain/fea@1", "inputs": INPUTS, **meta,
               "checks": checks, "summary": summary}
    finish(args.out, "fea", payload, render(checks, meta), args.docs)
    print(dump({"summary": summary, "sf_plate": meta["sf_plate"],
                "w_plate_mm": meta["w_plate_mm"], "freq_margin": meta["freq_margin"]}))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())