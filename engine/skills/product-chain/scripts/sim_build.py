"""气动 / 热 / EMC / 结构 四类解析仿真（零维 / 一维），产出 JSON + Markdown。

本模块只做“能被人用计算器复核”的估算，并把公式、代入值、阈值、误差带全部写出来；
带网格/数值解的专项不在这里，另见 `FEM.md`（二维有限元）与 `CFD.md`（BEMT + 涡管）：

  气动：动量理论（actuator disk）+ 桨距速度 + 前飞寄生功率 → 悬停功率、续航、推重比、桨尖马赫
  热  ：集总热阻网络（Rth_jc + Rth_ca）→ 器件结温、板温、电池温升
  EMC ：差模环路辐射、共模电缆发射、平行走线串扰、走线压降/电感、孔径限制的屏蔽效能
  结构：最长机臂当悬臂梁（方管截面）→ 端部静挠度、一阶弯曲频率对旋翼 1P 的裕度

边界写死在报告里：本报告不是 FEA、不是 RANS、不是暗室实测；误差带 ±20%~30%，
凡是要签名负责的结论（能不能过认证）一律标 gap，不冒充已通过。
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, tool_probe, utf8_stdout

RHO_AIR = 1.225          # kg/m^3，20 °C 海平面
G = 9.81                 # m/s^2
MU0 = 4e-7 * math.pi     # H/m

# 设计输入：能追溯到 brief 或采购件规格；改这里等于改设计假设，必须同步 spec
INPUTS = {
    "mass_kg": {"value": 1.35, "source": "brief §3 起飞重量 ≤1.35 kg（取上限做最不利）"},
    "rotors": {"value": 4, "source": "brief §2 四旋翼"},
    "prop_diameter_m": {"value": 0.2388, "source": "split 采购件 PROP-9450：9.4 in = 0.2388 m"},
    "prop_pitch_m": {"value": 0.127, "source": "split 采购件 PROP-9450：5.0 in = 0.127 m"},
    "kv": {"value": 920, "source": "split 采购件 MOT-2312：920 KV"},
    "battery_v": {"value": 14.8, "source": "split 采购件 BAT-4S5200：4S = 14.8 V"},
    "battery_ah": {"value": 5.2, "source": "split 采购件 BAT-4S5200：5200 mAh"},
    "usable_soc": {"value": 0.80, "source": "工程惯例：保留 20% 余量，避免过放"},
    "avionics_w": {"value": 12.0, "source": "云台相机 6 W + 飞控 2 W + 图传 4 W（名义值）"},
    "figure_of_merit": {"value": 0.65, "source": "9 寸桨悬停 FM 典型 0.6–0.7（名义值）"},
    "motor_eff": {"value": 0.85, "source": "2312 电机典型峰值效率"},
    "esc_eff": {"value": 0.95, "source": "BLHeli 类电调典型效率"},
    "max_current_a": {"value": 25.0, "source": "30C 电池与 20A 级电调取 25 A 单路上限（名义）"},
    "cdA_m2": {"value": 0.020, "source": "整机迎风面积 0.02 m^2 名义值"},
    "board_mm": {"value": [60.0, 45.0], "source": "pcb_build.json board_mm"},
    "board_power_w": {"value": 2.5, "source": "MCU 0.6 + 传感器 0.2 + 图传 1.2 + 其他 0.5（名义）"},
    "h_conv": {"value": 10.0, "source": "自然对流换热系数 5–15 W/m²K 取 10"},
    "mosfet_rds_on_mohm": {"value": 3.0, "source": "30 V 级 MOS 典型 3 mΩ"},
    "mosfet_rth_jc": {"value": 2.0, "source": "DFN5x6 封装 Rth_jc 典型 1.5–2.5 K/W"},
    "mosfet_rth_ca": {"value": 25.0, "source": "板级自然对流 Rth_ca 20–30 K/W（名义）"},
    "pack_resistance_mohm": {"value": 32.0, "source": "4S 5200mAh 30C 电池内阻约 8 mΩ/串（名义）"},
    "pack_rth": {"value": 4.0, "source": "电池包等效热阻 3–5 K/W（名义）"},
    "ambient_c": {"value": 25.0, "source": "地面调试环境温度"},
    "ring_freq_mhz": {"value": 30.0, "source": "开关节点振铃主频 20–40 MHz 取 30 MHz"},
    "loop_area_mm2": {"value": 60.0, "source": "电源环路 15 mm × 4 mm（按板布局估算）"},
    "motor_cable_m": {"value": 0.30, "source": "机臂内走线 300 mm"},
    "cm_current_ma": {"value": 5.0, "source": "未加措施时电机线共模电流 5 mA（典型量级）"},
    "trace_width_mm": {"value": 2.0, "source": "25 A 电源走线宽度（2 层 35 µm 铜）"},
    "trace_len_mm": {"value": 10.0, "source": "电池接口到电调焊盘走线长度"},
    "trace_spacing_mm": {"value": 0.2, "source": "平行信号线间距（DFM 最小间距）"},
    "edge_rate_v_ns": {"value": 0.66, "source": "3.3 V / 5 ns 边沿"},
    "slot_mm": {"value": 10.0, "source": "上壳最大开孔/缝隙 10 mm（名义）"},
    "arm_side_mm": {"value": 21.0, "source": "机臂截面 21×21 方管（split）"},
    "arm_wall_mm": {"value": 1.6, "source": "机臂方管壁厚（part_geom tube）"},
    "arm_e_gpa": {"value": 68.9, "source": "6061-T6 弹性模量"},
    "arm_rho": {"value": 2700.0, "source": "6061-T6 密度"},
    "impact_factor": {"value": 2.0, "source": "brief §4 落地冲击按 2 倍自重"},
}

# 产品档案可覆盖设计输入：PRODUCTCHAIN_SIM_INPUTS 指向一份 JSON，键同 INPUTS。
# 值可以是 {"value":..,"source":..}，也可以直接给标量。Atlas-4 不设该变量时行为完全不变。
_INPUTS_OVERRIDE = os.environ.get("PRODUCTCHAIN_SIM_INPUTS", "")
if _INPUTS_OVERRIDE and os.path.exists(_INPUTS_OVERRIDE):
    try:
        with open(_INPUTS_OVERRIDE, "r", encoding="utf-8-sig") as _fh:
            _OV = json.load(_fh)
        if isinstance(_OV, dict):
            for _k, _v in _OV.items():
                if isinstance(_v, dict) and "value" in _v:
                    INPUTS[_k] = {**INPUTS.get(_k, {}), **_v}
                else:
                    INPUTS[_k] = {**(INPUTS.get(_k) or {}), "value": _v,
                                  "source": (INPUTS.get(_k) or {}).get("source", "产品档案覆盖")}
    except Exception:
        pass


def check(cid, group, name, formula, subst, value, unit, limit_txt, ok, severity,
          assumptions, source, extra=None) -> dict:
    row = {"id": cid, "group": group, "name": name, "formula": formula,
           "substitution": subst, "value": round(value, 4) if isinstance(value, float) else value,
           "unit": unit, "limit": limit_txt, "status": "pass" if ok else "fail",
           "severity": severity, "assumptions": assumptions, "source": source}
    if extra:
        row.update(extra)
    return row


def derive(split: dict, pcb: dict) -> dict:
    """把输入算成派生量，所有报告都引用这一份，避免各处各算一遍。"""
    mass = INPUTS["mass_kg"]["value"]
    n = INPUTS["rotors"]["value"]
    d = INPUTS["prop_diameter_m"]["value"]
    a_disk = math.pi * (d / 2.0) ** 2
    a_total = n * a_disk
    weight = mass * G
    thrust_rotor = weight / n
    disk_loading = thrust_rotor / a_disk
    v_h = math.sqrt(thrust_rotor / (2.0 * RHO_AIR * a_disk))
    p_ideal = thrust_rotor * v_h
    fm = INPUTS["figure_of_merit"]["value"]
    p_rotor = p_ideal / fm
    p_total = n * p_rotor + INPUTS["avionics_w"]["value"]
    current_hover = p_total / INPUTS["battery_v"]["value"]
    energy_wh = INPUTS["battery_v"]["value"] * INPUTS["battery_ah"]["value"] * INPUTS["usable_soc"]["value"]
    endurance_min = energy_wh / p_total * 60.0

    p_elec_max = INPUTS["battery_v"]["value"] * INPUTS["max_current_a"]["value"]
    p_shaft_max = p_elec_max * INPUTS["motor_eff"]["value"] * INPUTS["esc_eff"]["value"]
    thrust_max_rotor = (p_shaft_max * fm * math.sqrt(2.0 * RHO_AIR * a_disk)) ** (2.0 / 3.0)
    tw = (n * thrust_max_rotor) / weight

    rpm_max = INPUTS["kv"]["value"] * INPUTS["battery_v"]["value"] * INPUTS["motor_eff"]["value"]
    tip_speed = math.pi * d * rpm_max / 60.0
    tip_mach = tip_speed / 343.0

    v_fwd = 12.0
    v_i_fwd = v_h * v_h / v_fwd
    p_induced_fwd = weight * v_i_fwd
    p_parasite = 0.5 * RHO_AIR * v_fwd ** 3 * INPUTS["cdA_m2"]["value"]
    p_profile = n * p_ideal * (1.0 / fm - 1.0)
    p_fwd = p_induced_fwd / fm + p_parasite + p_profile + INPUTS["avionics_w"]["value"]
    endurance_fwd_min = energy_wh / p_fwd * 60.0

    b = INPUTS["board_mm"]["value"]
    a_board = b[0] * b[1] / 1e6
    # 双面散热 + 元件表面积，等效面积系数 2.2；自然对流 h=10 W/m²K
    rth_board = 1.0 / (INPUTS["h_conv"]["value"] * a_board * 2.2)
    t_board = INPUTS["ambient_c"]["value"] + INPUTS["board_power_w"]["value"] * rth_board

    p_mos = INPUTS["max_current_a"]["value"] ** 2 * INPUTS["mosfet_rds_on_mohm"]["value"] / 1000.0
    rth_ja = INPUTS["mosfet_rth_jc"]["value"] + INPUTS["mosfet_rth_ca"]["value"]
    tj = INPUTS["ambient_c"]["value"] + p_mos * rth_ja

    p_pack = current_hover ** 2 * INPUTS["pack_resistance_mohm"]["value"] / 1000.0
    t_pack = INPUTS["ambient_c"]["value"] + p_pack * INPUTS["pack_rth"]["value"]

    f = INPUTS["ring_freq_mhz"]["value"] * 1e6
    area = INPUTS["loop_area_mm2"]["value"] * 1e-6
    i_ac = INPUTS["max_current_a"]["value"] / 2.0
    e_dm = 1.316e-14 * (INPUTS["ring_freq_mhz"]["value"] ** 2) * (area * 1e4) * i_ac / 3.0
    e_dm_db = 20.0 * math.log10(e_dm * 1e6 / 1.0) if e_dm > 0 else -999.0

    i_cm = INPUTS["cm_current_ma"]["value"] / 1000.0
    r_meas = 10.0
    e_cm = f * MU0 * i_cm * INPUTS["motor_cable_m"]["value"] / (2.0 * r_meas)
    e_cm_db = 20.0 * math.log10(e_cm / 1e-6)
    mitigation_db = 40.0   # 双绞 -20 dB + 屏蔽/磁环 -20 dB（典型量级）
    e_cm_db_after = e_cm_db - mitigation_db

    cm_mutual = 8.854e-12 * 3.3 * (INPUTS["trace_len_mm"]["value"] / 1000.0) * 35e-6 / \
        (INPUTS["trace_spacing_mm"]["value"] / 1000.0)
    i_couple = cm_mutual * (3.3 / 5e-9)
    v_couple = i_couple * 50.0
    xtalk_db = 20.0 * math.log10(v_couple / 3.3)

    len_m = INPUTS["trace_len_mm"]["value"] / 1000.0
    w_m = INPUTS["trace_width_mm"]["value"] / 1000.0
    r_trace = 1.72e-8 * len_m / (w_m * 35e-6)
    drop = r_trace * INPUTS["max_current_a"]["value"]
    l_trace = MU0 * len_m / (2.0 * math.pi) * (math.log(2.0 * 1.6 / (w_m * 1000.0)) + 0.5)
    di_dt = INPUTS["max_current_a"]["value"] / 50e-9
    spike = l_trace * di_dt

    lam = 3e8 / f
    se_aperture = 20.0 * math.log10(lam / (2.0 * INPUTS["slot_mm"]["value"] / 1000.0)) if lam > 0 else 0

    # 结构（物理）：最长机臂当悬臂梁，算端部挠度与一阶弯曲频率
    arms = [p for p in split.get("engineering", []) if p["part"].startswith("arm_")]
    arm_len_m = (max(float(a["dims_mm"][0]) for a in arms) / 1000.0) if arms else 0.0718
    side = INPUTS["arm_side_mm"]["value"] / 1000.0
    wall = INPUTS["arm_wall_mm"]["value"] / 1000.0
    inner = side - 2.0 * wall
    arm_i = (side ** 4 - inner ** 4) / 12.0
    arm_ei = INPUTS["arm_e_gpa"]["value"] * 1e9 * arm_i
    rho_a = INPUTS["arm_rho"]["value"] * (side ** 2 - inner ** 2)
    arm_f1 = (1.875 ** 2 / (2 * math.pi)) * math.sqrt(arm_ei / (rho_a * arm_len_m ** 4))
    f_tip = INPUTS["impact_factor"]["value"] * weight / INPUTS["rotors"]["value"]
    arm_defl = f_tip * arm_len_m ** 3 / (3.0 * arm_ei)
    rotor_1p = rpm_max / 60.0

    return {
        "a_disk_m2": a_disk, "a_total_m2": a_total, "weight_n": weight,
        "thrust_per_rotor_n": thrust_rotor, "disk_loading_pa": disk_loading,
        "v_hover_ms": v_h, "p_ideal_w": n * p_ideal, "p_hover_w": p_total,
        "current_hover_a": current_hover, "energy_wh": energy_wh,
        "endurance_min": endurance_min, "p_shaft_max_w": p_shaft_max,
        "thrust_max_rotor_n": thrust_max_rotor, "tw": tw, "rpm_max": rpm_max,
        "tip_speed_ms": tip_speed, "tip_mach": tip_mach, "p_forward_w": p_fwd,
        "endurance_forward_min": endurance_fwd_min, "v_forward_ms": v_fwd,
        "a_board_m2": a_board, "rth_board": rth_board, "t_board_c": t_board,
        "p_mosfet_w": p_mos, "rth_ja": rth_ja, "tj_c": tj,
        "p_pack_w": p_pack, "t_pack_c": t_pack,
        "e_dm_v_m": e_dm, "e_dm_db_uv": e_dm_db, "e_cm_v_m": e_cm,
        "e_cm_db_uv": e_cm_db, "e_cm_db_after": e_cm_db_after,
        "mitigation_db": mitigation_db, "cm_mutual_f": cm_mutual,
        "xtalk_db": xtalk_db, "r_trace_ohm": r_trace, "drop_v": drop,
        "l_trace_h": l_trace, "spike_v": spike, "se_aperture_db": se_aperture,
        "limit_db_10m": 40.0,
        "arm_len_mm": arm_len_m * 1000.0, "arm_i_m4": arm_i, "arm_ei": arm_ei,
        "arm_f1_hz": arm_f1, "arm_defl_mm": arm_defl * 1000.0, "f_tip_n": f_tip,
        "rotor_1p_hz": rotor_1p, "freq_margin": arm_f1 / rotor_1p if rotor_1p else 0.0,
    }


def build_checks(d: dict) -> list:
    out = []
    out.append(check(
        "AERO-1", "气动", "桨盘载荷", "DL = (m·g/n) / (π·D²/4)",
        f"({INPUTS['mass_kg']['value']}×9.81/4) / {d['a_disk_m2']:.4f}",
        d["disk_loading_pa"], "N/m²", "≤ 150 N/m²（多旋翼常规上限）",
        d["disk_loading_pa"] <= 150.0, "soft",
        ["悬停、海平面 20 °C、无地效"], "brief §3 起飞重量 + split 桨规格"))
    out.append(check(
        "AERO-2", "气动", "悬停诱导速度", "v_h = √(T_rotor / (2·ρ·A))",
        f"√({d['thrust_per_rotor_n']:.2f}/(2×1.225×{d['a_disk_m2']:.4f}))",
        d["v_hover_ms"], "m/s", "—（用于后续功率）", True, "info",
        ["动量理论，均匀入流", "不含叶尖损失"], "经典动量理论"))
    out.append(check(
        "AERO-3", "气动", "悬停续航", "t = E_usable / P_total，E = V·Ah·SoC",
        f"{d['energy_wh']:.1f} Wh / {d['p_hover_w']:.1f} W × 60",
        d["endurance_min"], "min", "≥ 25 min（brief §3）",
        d["endurance_min"] >= 25.0, "hard",
        ["FM=0.65", "可用电量 80%", "不含悬停油门修正与地效"], "brief §3 + 采购件规格"))
    out.append(check(
        "AERO-4", "气动", "推重比", "T/W = n·T_max/(m·g)；T_max 由功率反解动量理论",
        f"{INPUTS['rotors']['value']}×{d['thrust_max_rotor_n']:.1f} / {d['weight_n']:.1f}",
        d["tw"], "—", "≥ 2.0（机动余量下限）", d["tw"] >= 2.0, "hard",
        ["单路电流上限 25 A", "电机 85% / 电调 95%"], "brief §3 最大速度 12 m/s"))
    out.append(check(
        "AERO-5", "气动", "桨尖马赫数", "M_tip = π·D·(KV·V·η)/60 / 343",
        f"π×{INPUTS['prop_diameter_m']['value']}×{d['rpm_max']:.0f}/60 / 343",
        d["tip_mach"], "—", "≤ 0.60（压缩性可忽略）",
        d["tip_mach"] <= 0.60, "soft",
        ["空载转速上限", "声速取 343 m/s"], "split 电机 KV + 桨径"))
    out.append(check(
        "AERO-6", "气动", "12 m/s 前飞续航", "P = P_ind/FM + ½ρV³·CdA + P_profile + P_avionics",
        f"{d['p_forward_w']:.1f} W → {d['energy_wh']:.1f} Wh / P × 60",
        d["endurance_forward_min"], "min", "≥ 15 min（内部目标，无 brief 指标）",
        d["endurance_forward_min"] >= 15.0, "soft",
        ["CdA=0.02 m²", "诱导速度按 v_h²/V 近似", "不含爬升与转弯"], "动量理论 + 寄生阻力"))

    out.append(check(
        "TH-1", "热", "飞控板平均温升", "T = T_amb + P_board·Rth，Rth = 1/(h·A·2.2)",
        f"25 + {INPUTS['board_power_w']['value']}×{d['rth_board']:.2f}",
        d["t_board_c"], "°C", "≤ 85 °C（器件长期工作上限）",
        d["t_board_c"] <= 85.0, "hard",
        [f"板面积 {INPUTS['board_mm']['value'][0]}×{INPUTS['board_mm']['value'][1]} mm",
         "双面散热、无风、无金属外壳导热"], "pcb_build.json 板尺寸"))
    out.append(check(
        "TH-2", "热", "功率 MOS 结温", "Tj = T_amb + I²·Rds(on)·(Rth_jc + Rth_ca)",
        f"25 + {INPUTS['max_current_a']['value']}²×3 mΩ×({INPUTS['mosfet_rth_jc']['value']}+"
        f"{INPUTS['mosfet_rth_ca']['value']})",
        d["tj_c"], "°C", "≤ 125 °C（按 150 °C 结温降额 80%）",
        d["tj_c"] <= 125.0, "hard",
        ["连续 25 A 最不利工况", "不含 PCB 铜箔辅助散热（偏保守）"], "器件手册量级值"))
    out.append(check(
        "TH-3", "热", "电池温升", "T = T_amb + I_hover²·R_pack·Rth_pack",
        f"25 + {d['current_hover_a']:.2f}²×0.032×4",
        d["t_pack_c"], "°C", "≤ 60 °C（锂聚长期工作上限）",
        d["t_pack_c"] <= 60.0, "hard",
        ["悬停稳态电流", "无阳光直射、无保温包裹"], "split 电池规格 + 内阻名义值"))

    out.append(check(
        "EMC-1", "EMC", "差模环路辐射（30 MHz）",
        "E = 1.316e-14·f²(MHz)·A(cm²)·I/r，r=3 m",
        f"1.316e-14×30²×{INPUTS['loop_area_mm2']['value']/100:.2f}×{INPUTS['max_current_a']['value']/2:.1f}/3",
        d["e_dm_db_uv"], "dBµV/m", "≤ 40 dBµV/m（EN 55032 Class B @10 m 参考，3 m 实测距离折算）",
        d["e_dm_db_uv"] <= 40.0, "hard",
        ["小环天线远场公式", "只算 30 MHz 单一振铃频点", "不是全波仿真"], "CISPR 16 测量口径"))
    out.append(check(
        "EMC-2", "EMC", "共模电缆发射（30 MHz，含措施）",
        "E = f·μ0·I_cm·L/(2r)，r=10 m；措施：双绞 + 屏蔽/磁环",
        f"{d['e_cm_db_uv']:.1f} dBµV/m 未加措施 → 减 {d['mitigation_db']:.0f} dB",
        d["e_cm_db_after"], "dBµV/m", "≤ 40 dBµV/m（EN 55032 Class B @10 m）",
        d["e_cm_db_after"] <= d["limit_db_10m"], "hard",
        ["共模电流 5 mA 为量级估计", "双绞 -20 dB + 屏蔽 -20 dB 为典型值，必须实测确认"],
        "短单极子远场公式", extra={"baseline_db_uv": round(d["e_cm_db_uv"], 1),
                                  "measures": ["电机线双绞（缩短环路）", "加磁环（共模扼流）",
                                               "必要时屏蔽线两端 360° 接地"]}))
    out.append(check(
        "EMC-3", "EMC", "平行走线串扰", "Cm ≈ ε0·εr·l·t/d；V_x = Cm·dV/dt·50 Ω",
        f"Cm={d['cm_mutual_f']*1e15:.1f} fF，边沿 5 ns → 耦合 {d['xtalk_db']:.0f} dB",
        d["xtalk_db"], "dB", "≤ -40 dB（相对信号幅度）",
        d["xtalk_db"] <= -40.0, "hard",
        ["边沿 5 ns", "无地平面开槽", "只算容性耦合，不含感性"], "IPC-2251 串扰口径"))
    out.append(check(
        "EMC-4", "EMC", "电源走线压降与尖峰",
        "R = ρl/(w·t)；ΔV = I·R；V_spike = L·di/dt",
        f"R={d['r_trace_ohm']*1000:.2f} mΩ→ΔV={d['drop_v']*1000:.0f} mV；"
        f"L={d['l_trace_h']*1e9:.2f} nH→{d['spike_v']:.2f} V",
        d["drop_v"], "V", "ΔV ≤ 0.15 V 且尖峰 ≤ 10%·V_bus（1.48 V）",
        d["drop_v"] <= 0.15 and d["spike_v"] <= 1.48, "hard",
        ["35 µm 铜厚", "di/dt 按 25 A/50 ns 估算"], "IPC-2152 口径"))
    out.append(check(
        "EMC-5", "EMC", "机壳孔径限制的屏蔽效能",
        "SE = 20·log10(λ/(2·l))，l=最大缝隙",
        f"λ=10 m，l={INPUTS['slot_mm']['value']} mm → SE={d['se_aperture_db']:.1f} dB",
        d["se_aperture_db"], "dB", f"≥ {d['e_cm_db_uv']-40:.0f} dB（共模抑制需求）",
        d["se_aperture_db"] >= max(0.0, d["e_cm_db_uv"] - 40.0), "soft",
        ["上壳为 PC 喷导电漆后的等效导电层", "缝隙按最大开孔估计", "吸收损耗远大于需求，受限于缝隙"],
        "屏蔽效能孔径公式"))

    out.append(check(
        "ST-1", "结构", "机臂端部静挠度", "δ = F·L³/(3·E·I)，F = 2·m·g/n（落地冲击 2 倍自重）",
        f"{d['f_tip_n']:.2f}×{d['arm_len_mm']:.1f}³/(3×{d['arm_ei']:.0f}) mm",
        d["arm_defl_mm"], "mm", "≤ 0.5 mm（桨尖间隙与云台基线）",
        d["arm_defl_mm"] <= 0.5, "soft",
        ["最长机臂当悬臂梁，一端固支", "只算弯曲，不含剪切与扭转变形",
         "截面按实心 21×21 方管（偏保守）"], "brief §4 + split 机臂尺寸"))
    out.append(check(
        "ST-2", "结构", "机臂一阶弯曲频率 / 旋翼 1P",
        "f1 = (1.875²/2π)·√(E·I/(ρ·A·L⁴))，L 为机臂长度",
        f"{d['arm_f1_hz']:.0f} Hz / {d['rotor_1p_hz']:.0f} Hz = {d['freq_margin']:.1f}",
        d["freq_margin"], "倍", "≥ 3（避免旋翼激励与结构耦合）",
        d["freq_margin"] >= 3.0, "hard",
        ["Euler-Bernoulli 等截面悬臂梁", "不含电机/桨质量与紧固件柔度（会降低真实频率）",
         "1P 按满载转速上限折算"], "分流公式 + 材料库"))

    standards = [
        ("GB 42590-2023", "民用无人驾驶航空器系统安全要求", "强检项与标识要求"),
        ("EN 55032 / CISPR 32 Class B", "多媒体设备辐射与传导发射", "整机辐射发射限值"),
        ("EN 55035", "抗扰度", "静电、射频场、电快速瞬变"),
        ("FCC Part 15 Subpart B", "美国无意辐射体", "出口美国时的替代口径"),
        ("SRRC 型号核准", "2.4/5.8 GHz 无线电发射", "图传与遥控必须取得"),
        ("CE RED 2014/53/EU", "欧盟无线电设备指令", "含 EMC + 射频 + 安全"),
    ]
    out.append({"id": "EMC-6", "group": "EMC", "name": "适用标准清单", "status": "info",
                "severity": "info", "value": len(standards), "unit": "项",
                "limit": "清单完整即为 info；未做认证",
                "formula": "—", "substitution": "—", "assumptions": ["未送检、无暗室数据"],
                "source": "标准文本，非实测", "standards": [
                    {"code": c, "title": t, "note": n} for c, t, n in standards]})
    return out


def render_markdown(payload: dict) -> str:
    d = payload["derived"]
    lines = ["# 仿真与估算报告（气动 / 热 / EMC / 结构）", "",
             "> 四类都是**解析估算**：动量理论、集总热阻网络、环天线公式、Euler-Bernoulli 悬臂梁。",
             "> 本报告不做网格/数值解：二维有限元见 `FEM.md`，叶素-动量 + 涡管气动见 `CFD.md`；",
             "> 因此本报告不能替代仿真求解与暗室实测；误差带按 ±20%~30% 计。", "",
             "## 1. 结论表", "",
             "| 编号 | 类别 | 项目 | 结果 | 单位 | 阈值 | 判定 |", "|---|---|---|---|---|---|---|"]
    for c in payload["checks"]:
        lines.append(f'| {c["id"]} | {c["group"]} | {c["name"]} | {c["value"]} | {c["unit"]} | '
                     f'{c["limit"]} | {c["status"]} |')
    lines += ["", f'硬判定：{payload["summary"]["hard_pass"]}/{payload["summary"]["hard_total"]} 通过；'
                  f'软判定：{payload["summary"]["soft_pass"]}/{payload["summary"]["soft_total"]} 通过；'
                  f'整体 {"pass" if payload["summary"]["pass"] else "fail"}。', "",
              "## 2. 关键代入与公式", "",
              "| 编号 | 公式 | 代入 |", "|---|---|---|"]
    for c in payload["checks"]:
        if c.get("formula") and c["formula"] != "—":
            lines.append(f'| {c["id"]} | `{c["formula"]}` | {c["substitution"]} |')
    lines += ["", "## 3. 主要数字的口径", "",
              f'- 桨盘总面积 {d["a_total_m2"]:.4f} m²，桨盘载荷 {d["disk_loading_pa"]:.1f} N/m²。',
              f'- 悬停：单桨推力 {d["thrust_per_rotor_n"]:.2f} N，诱导速度 {d["v_hover_ms"]:.2f} m/s，'
              f'整机功耗 {d["p_hover_w"]:.1f} W，电流 {d["current_hover_a"]:.2f} A。',
              f'- 续航：可用能量 {d["energy_wh"]:.1f} Wh → 悬停 {d["endurance_min"]:.1f} min、'
              f'{d["v_forward_ms"]:.0f} m/s 前飞 {d["endurance_forward_min"]:.1f} min。',
              f'- 推重比 {d["tw"]:.2f}（功率反解），桨尖 {d["tip_speed_ms"]:.1f} m/s / M {d["tip_mach"]:.2f}。',
              f'- 热：飞控板 {d["t_board_c"]:.1f} °C，MOS 结温 {d["tj_c"]:.1f} °C，'
              f'电池 {d["t_pack_c"]:.1f} °C（环境 25 °C）。',
              f'- EMC：差模 {d["e_dm_db_uv"]:.1f} dBµV/m；共模未加措施 {d["e_cm_db_uv"]:.1f} → '
              f'加措施 {d["e_cm_db_after"]:.1f} dBµV/m；串扰 {d["xtalk_db"]:.0f} dB。'
              f'结论：差模环路不是约束，共模电缆发射才是主因，必须靠双绞/磁环/屏蔽压下去。',
              f'- 结构：机臂（{d["arm_len_mm"]:.0f} mm、方管壁厚 1.6 mm）端部挠度 {d["arm_defl_mm"]:.3f} mm'
              f'（2 倍自重），一阶弯曲 {d["arm_f1_hz"]:.0f} Hz 对旋翼 1P {d["rotor_1p_hz"]:.0f} Hz，'
              f'裕度 {d["freq_margin"]:.1f} 倍；网格版见 `FEM.md`。', "",
              "## 4. 假设（改一个数就要重跑）", ""]
    for k, v in INPUTS.items():
        val = v["value"]
        lines.append(f'- `{k}` = {val} —— {v["source"]}')
    lines += ["", "## 5. EMC 措施清单（必须在样机上落实并实测）", "",
              "1. 电机三相线双绞并尽量贴机臂走，缩短共模环路。",
              "2. 电池—电调电源线加共模磁环，靠近电调端。",
              "3. 上壳内壁喷导电漆并留搭接点，形成连续屏蔽层；开孔按 ≤10 mm 控制。",
              "4. 图传天线与飞控保持 ≥30 mm 间距，天线馈线不跨电源环路。",
              "5. 首件用近场探头扫 30–1000 MHz，找出实际峰值再决定是否加屏蔽罩。", "",
              "## 6. 明确没做的事", "",
              "- 本报告没有 CFD：桨叶只按动量理论；BEMT + 涡管见 `CFD.md`（仍非 RANS）。",
              "- 本报告没有 FEA / 热场求解：只有集总热阻；二维梁/板有限元见 `FEM.md`。",
              "- 没有全波电磁仿真与暗室实测：EMC 结论是量级判断，认证必须实测。",
              "- 没有结构动力学：只有等截面悬臂梁的一阶弯曲与静挠度，没有整机模态、颤振、桨-臂耦合。",
              "- 未做飞行试验：续航与推重比均为估算，实测可能低 10%~20%。"]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="气动/热/EMC 解析仿真")
    ap.add_argument("--split", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--out", required=True, help="输出目录（sim_report.json / SIMULATION.md）")
    ap.add_argument("--docs", default="", help="Markdown 输出目录（通常交付包 docs/）")
    args = ap.parse_args()

    split = load_json(args.split)
    pcb = load_json(args.pcb)
    inputs = dict(INPUTS)
    inputs["board_mm"]["value"] = (pcb.get("board") or {}).get("board_mm") or inputs["board_mm"]["value"]

    d = derive(split, pcb)
    checks = build_checks(d)
    hard = [c for c in checks if c["severity"] == "hard"]
    soft = [c for c in checks if c["severity"] == "soft"]
    summary = {
        "hard_total": len(hard), "hard_pass": sum(1 for c in hard if c["status"] == "pass"),
        "soft_total": len(soft), "soft_pass": sum(1 for c in soft if c["status"] == "pass"),
        "pass": all(c["status"] == "pass" for c in hard),
        "emc_verified": False,
        "note": "解析估算，不是仿真求解；EMC 未实测",
    }
    payload = {
        "schema": "productchain/sim@1",
        "generated_at": now_iso(),
        "tool_probe": tool_probe(),
        "inputs": {k: v for k, v in inputs.items()},
        "derived": d,
        "checks": checks,
        "summary": summary,
    }
    out = ensure_dir(os.path.abspath(args.out))
    save_json(os.path.join(out, "sim_report.json"), payload)
    md = render_markdown(payload)
    with open(os.path.join(out, "SIMULATION.md"), "w", encoding="utf-8") as f:
        f.write(md)
    if args.docs:
        docs = ensure_dir(os.path.abspath(args.docs))
        with open(os.path.join(docs, "SIMULATION.md"), "w", encoding="utf-8") as f:
            f.write(md)
    print(json.dumps({"pass": summary["pass"], "hard": f'{summary["hard_pass"]}/{summary["hard_total"]}',
                      "soft": f'{summary["soft_pass"]}/{summary["soft_total"]}',
                      "endurance_min": round(d["endurance_min"], 1), "tw": round(d["tw"], 2),
                      "tj_c": round(d["tj_c"], 1), "t_board_c": round(d["t_board_c"], 1),
                      "emc_after_db": round(d["e_cm_db_after"], 1)},
                     ensure_ascii=False, indent=2))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())