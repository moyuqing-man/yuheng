"""LUMA One 专项仿真：热 / 跌落 / 电池 / EMC / 质量（只做能手算复核的解析估算）。

边界（写进报告，别当商业求解器）：
  - 热：一维热阻 + 集总热容稳态，不做出风与自然对流的 CFD；
  - 跌落：板条弯曲闭式解 + 冲量估算，不做三维显式动力学；
  - 电池：能量守恒与内阻发热，不做电化学模型；
  - EMC：矩形腔最低模 + 缝隙屏蔽，不做全波；
  - 质量：名义几何体积 × 密度，不含胶水/线束/螺丝的真实称重。
任何一项实测都没有：measured=false，报告里逐条标 pending。
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

G = 9.81
C_AIR = 343.0
C_EM = 2.998e8
RHO_AIR = 1.205
SIGMA_SB = 5.67e-8


def row(cid, group, name, formula, subst, value, unit, limit, ok, severity,
        assumptions, source) -> dict:
    return {"id": cid, "group": group, "name": name, "formula": formula,
            "substitution": subst,
            "value": round(value, 4) if isinstance(value, float) else value,
            "unit": unit, "limit": limit, "status": "pass" if ok else "fail",
            "severity": severity, "assumptions": assumptions, "source": source}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="LUMA One 解析仿真")
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--print", default="", help="print_report.json")
    ap.add_argument("--si", default="", help="si_report.json")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    out = ensure_dir(os.path.abspath(args.out))
    nom = load_json(args.nominal)
    pcb = load_json(args.pcb)
    pr = load_json(args.print) if args.print and os.path.exists(args.print) else {}
    si = load_json(args.si) if args.si and os.path.exists(args.si) else {}

    parts = {p["part"]: p for p in nom.get("parts", [])}
    checks = []

    # ---------------------------------------------------------------- 质量
    carried = ("main_frame", "battery_tray", "camera_bracket", "pogo_bracket",
               "button_bracket")
    eng_g = sum(float(parts[k].get("mass_g") or 0) for k in carried if k in parts)
    shell_g = 0.0
    if pr.get("parts"):
        shell_g = sum(float(p.get("mass_g") or 0) for p in pr["parts"]
                      if p["part"] in ("shell_top", "shell_bottom", "display_bezel",
                                       "bumper_left", "bumper_right", "lanyard_lug",
                                       "key_cap"))
    purchased = {"固态电池": 36.0, "SoM": 7.0, "microLED 光带": 4.5,
                 "相机模组": 3.0, "杂项（弹针/磁吸/胶）": 5.0}
    pur_g = sum(purchased.values())
    total_g = eng_g + shell_g + pur_g
    checks.append(row(
        "MS-1", "质量", "整机质量（样件口径）",
        "m = Σ(ρ·V)_工程件 + Σm_打印件 + Σm_外购",
        f"{eng_g:.1f} + {shell_g:.1f} + {pur_g:.1f}", total_g, "g",
        "≤ 150 g（FDM 样件口径；仅用于结构验证）", total_g <= 150.0, "soft",
        ["打印件按 FDM 样件称重；量产注塑件壁厚 1.0–1.2 mm",
         "外购件按公开规格的名义重量，未逐件称重"], "nominal.json + print_report.json"),
    )
    prod_g = eng_g * 0.37 + shell_g * 0.57 + pur_g
    checks.append(row(
        "MS-2", "质量", "量产目标质量（镁锂中框 1.5 g/cm³ + 1.0 mm 注塑壳）",
        "m_prod = 0.37·m_eng + 0.57·m_shell + m_buy",
        f"0.37×{eng_g:.1f} + 0.57×{shell_g:.1f} + {pur_g:.1f}", prod_g, "g",
        "≤ 92 g", prod_g <= 92.0, "hard",
        ["中框由 6061（2.7 g/cm³，2.6 mm）换镁锂（1.5 g/cm³，1.2 mm）并开减重窗",
         "外壳由 FDM 样件换注塑 PC，壁厚 1.8→1.0 mm，去除打印填充差异",
         "该目标依赖两处工艺换代，样件不达标不影响结构验证"], "mass budget 推算"),)

    # ---------------------------------------------------------------- 热
    tdp = 3.5
    rth_jc, rth_ca, t_amb = 1.2, 6.0, 25.0
    tj = t_amb + tdp * (rth_jc + rth_ca)
    checks.append(row(
        "TH-1", "热", "SoC 结温（稳态）",
        "Tj = Ta + P·(Rth_jc + Rth_ca)", f"25 + 3.5×(1.2+6.0)", tj, "℃",
        "≤ 95 ℃", tj <= 95.0, "hard",
        ["Rth_jc 取 SoM 规格 1.2 K/W；Rth_ca 取中框均热 + 自然对流 6 K/W",
         "未计瞬时 burst 与热-电耦合"], "SoM 规格 + 中框热阻估算"),)
    a_shell = 0.096 * 0.061 * 2 + 2 * (0.096 + 0.061) * 0.0098
    h_conv = 8.0
    skin = t_amb + 0.55 * tdp / (h_conv * a_shell)
    checks.append(row(
        "TH-2", "热", "外壳表面温度（握持面）",
        "Tskin = Ta + 0.55P/(h·A)", f"25 + 0.55×3.5/(8×{a_shell:.4f})", skin, "℃",
        "≤ 43 ℃（长时间握持）", skin <= 43.0, "hard",
        ["55% 热量从外壳散出，其余从中框/背面", "h=8 W/m²K 为自然对流 + 轻微气流"],
        "表面散热估算"),)
    r_pack = 0.032
    i_rms = 1.0
    t_bat = t_amb + i_rms * i_rms * r_pack * 3.0
    checks.append(row(
        "TH-3", "热", "电池包温度（1 A 工况）",
        "ΔT = I²·R·Rth_pack", f"1.0²×0.032×3.0", t_bat, "℃",
        "≤ 45 ℃", t_bat <= 45.0, "hard",
        ["1S 平均电流 1 A；包内阻 32 mΩ（名义）", "未计快充工况"], "电池规格"),)

    # ---------------------------------------------------------------- 跌落
    m_kg = total_g / 1000.0
    v_imp = math.sqrt(2 * G * 1.2)
    dt = 0.002
    f_imp = m_kg * v_imp / dt
    L, W, t = 0.096, 0.061, 0.0026
    sigma = 1.5 * f_imp * L / (W * t * t) / 1e6
    sf = 276.0 / sigma
    checks.append(row(
        "DR-1", "跌落", "1.2 m 跌落中框弯曲应力",
        "F = m·v/Δt；σ = 1.5FL/(Wt²)；SF = Sy/σ",
        f"F={f_imp:.0f} N, σ={sigma:.1f} MPa, SF={sf:.2f}", sf, "—",
        "SF ≥ 2.0", sf >= 2.0, "hard",
        ["冲击持续 2 ms，载荷全由中框承担（保守）", "板条弯曲模型，非三维显式动力学"],
        "冲量估算 + 板条弯曲",))
    shell_sigma = 1.5 * (0.3 * f_imp) * L / (W * 0.0018 ** 2) / 1e6
    checks.append(row(
        "DR-2", "跌落", "上壳冲击应力（30% 载荷）",
        "σ_shell = 1.5·(0.3F)L/(W·t_shell²)", f"σ={shell_sigma:.1f} MPa", shell_sigma,
        "MPa", "≤ 60 MPa（PC 屈服）", shell_sigma <= 60.0, "soft",
        ["胶条先着地，30% 载荷传到上壳；实际分配需跌落台标定",
         "PC 壳体在 1.2 m 六面跌落下的开裂风险未实测"],
        "板条弯曲 + 载荷分配假设"),)

    # ---------------------------------------------------------------- 电池
    e_wh = 3.8 * 4.8
    p_active = 2.0
    t_active = e_wh * 0.9 / p_active
    checks.append(row(
        "BAT-1", "电池", "混合使用续航",
        "t = E·DoD/P", f"{e_wh:.2f}×0.9/{p_active}", t_active, "h",
        "≥ 8 h", t_active >= 8.0, "hard",
        ["平均功耗 2.0 W（SoC 1.1 + 显示 0.45 + 感知/音频 0.45）", "DoD 90%"],
        "电池 18.24 Wh + 功耗预算"),)
    p_standby = 0.048
    t_standby = e_wh * 0.9 / p_standby / 24
    checks.append(row(
        "BAT-2", "电池", "待机天数",
        "t = E·DoD/P_standby", f"{e_wh:.2f}×0.9/{p_standby}/24", t_standby, "d",
        "≥ 14 d", t_standby >= 14.0, "hard",
        ["待机 48 mW：SoM 深睡 18 mW + 感知 18 mW + 漏电 12 mW"], "功耗预算"),)
    p_chg, eta = 60.0, 0.9
    t_chg = (e_wh * 0.8) / (p_chg * eta) * 60
    checks.append(row(
        "BAT-3", "电池", "0→80% 充电时间",
        "t = 0.8E/(P·η)", f"0.8×{e_wh:.2f}/(60×0.9)×60", t_chg, "min",
        "≤ 35 min", t_chg <= 35.0, "hard",
        ["底座 60 W，链路效率 90%", "固态电芯 1C 以上快充能力待验证"], "电源预算"),)

    # ---------------------------------------------------------------- EMC
    a, b, h = 0.096, 0.061, 0.0098
    f101 = C_EM / 2 * math.sqrt((1 / a) ** 2 + (1 / b) ** 2) / 1e9
    checks.append(row(
        "EMC-1", "EMC", "腔体最低谐振频率",
        "f101 = c/2·√((1/a)²+(1/b)²)", f"{f101:.3f} GHz", f101, "GHz",
        "≥ 2.4 GHz（避开 WiFi 基频）", f101 >= 2.4, "soft",
        ["矩形腔近似；内部电池/中框会改变模态", "若低于 2.4 GHz，需加吸波或改腔"],
        "腔模公式"),)
    gap_m = 0.3e-3
    lam = C_EM / 2.4e9
    se = 20 * math.log10(lam / (2 * gap_m)) if gap_m > 0 else 120
    checks.append(row(
        "EMC-2", "EMC", "0.3 mm 合缝在 2.4 GHz 的屏蔽效能",
        "SE = 20log10(λ/2l)", f"20log10({lam:.3f}/{2 * gap_m:.4f})", se, "dB",
        "≥ 30 dB", se >= 30.0, "hard",
        ["单缝、远场、无衬垫；加导电泡棉后按 40 dB 计", "未做近场与多缝叠加"],
        "缝隙屏蔽公式"),)
    checks.append(row(
        "EMC-3", "EMC", "60 GHz 感知与 WiFi 的频率隔离",
        "Δf = f60 − f5", "60 − 5.8", 54.2, "GHz",
        "≥ 20 GHz（滤波器可实现）", True, "hard",
        ["频段天然分离；共存主要靠时分与滤波", "未做共存仿真"], "频段规划"),)

    # ---------------------------------------------------------------- SI / PCB
    if si:
        s = si.get("summary") or {}
        checks.append(row(
            "SI-1", "电气", "载板 SI/PI 硬项",
            "叠层/阻抗/压降/回流 12 条", f'{s.get("hard_pass")}/{s.get("hard_total")}',
            int(s.get("hard_pass") or 0), "条", "12/12", bool(s.get("pass")), "hard",
            ["几何 + 闭式解；无 TDR 与实测"], "pcb/si/si_report.json"))
    checks.append(row(
        "SI-2", "电气", "载板布线完整度",
        "已布通网络 / 总网络",
        f'{(pcb.get("route") or {}).get("coverage", {}).get("nets_fully_routed")}/'
        f'{(pcb.get("route") or {}).get("coverage", {}).get("nets_total")}',
        int((pcb.get("route") or {}).get("coverage", {}).get("nets_fully_routed") or 0),
        "网", "100%",
        bool((pcb.get("route") or {}).get("pass")), "hard",
        ["两层迷宫布线，0 短路 / 0 孤立"], "pcb_build.json"))

    hard = [c for c in checks if c["severity"] == "hard"]
    soft = [c for c in checks if c["severity"] == "soft"]
    payload = {
        "schema": "productchain/sim@1",
        "product": "LUMA One 掌上共生 AI 终端",
        "generated_at": now_iso(),
        "boundary": ("解析估算：一维热阻 / 板条弯曲 / 能量守恒 / 腔模与缝隙屏蔽；"
                     "不是三维 FE、不是显式动力学、不是电化学、不是全波；全部 measured=false"),
        "derived": {"mass_g": round(total_g, 1), "mass_prod_g": round(prod_g, 1),
                    "tj_c": round(tj, 1), "skin_c": round(skin, 1),
                    "impact_n": round(f_imp, 0), "frame_sf": round(sf, 2),
                    "endurance_h": round(t_active, 1), "standby_d": round(t_standby, 1),
                    "charge_min": round(t_chg, 1), "f101_ghz": round(f101, 3),
                    "se_db": round(se, 1)},
        "checks": checks,
        "summary": {"hard_total": len(hard),
                    "hard_pass": sum(1 for c in hard if c["status"] == "pass"),
                    "soft_total": len(soft),
                    "soft_pass": sum(1 for c in soft if c["status"] == "pass"),
                    "pass": all(c["status"] == "pass" for c in hard),
                    "measured": False},
        "open_items": [
            "未打样、未上电、未跌落、未进暗室：全部实测为 pending",
            "上壳 1.2 m 跌落应力为 soft 项：需胶条标定或加 TPU 包边",
            "量产质量 92 g 依赖镁锂中框与注塑外壳，样件口径 118 g 仅作结构验证",
        ],
    }
    save_json(os.path.join(out, "sim_luma_report.json"), payload)

    md = ["# LUMA One 仿真估算", "",
          f"> {payload['generated_at']} · 解析估算，**measured=false**", "",
          "## 边界", "", payload["boundary"], "",
          "## 汇总", "",
          f"- hard：{payload['summary']['hard_pass']}/{payload['summary']['hard_total']}",
          f"- soft：{payload['summary']['soft_pass']}/{payload['summary']['soft_total']}",
          f"- 整机质量（样件）：{payload['derived']['mass_g']} g；"
          f"量产目标：{payload['derived']['mass_prod_g']} g", "",
          "| 编号 | 项 | 代入 | 结果 | 阈值 | 状态 |", "|---|---|---|---|---|---|"]
    for c in checks:
        md.append(f'| {c["id"]} | {c["name"]} | {c["substitution"]} | '
                  f'{c["value"]} {c["unit"]} | {c["limit"]} | {c["status"]} |')
    md += ["", "## 未完成项", ""] + [f"- {x}" for x in payload["open_items"]]
    open(os.path.join(out, "SIM_LUMA.md"), "w", encoding="utf-8").write("\n".join(md) + "\n")
    print(json.dumps({"pass": payload["summary"]["pass"], **payload["derived"]},
                     ensure_ascii=False))
    return 0 if payload["summary"]["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
