"""闭式物理校核（G4）：只做可复算的工程公式，不做"看起来合理"的判断。

约定：长度 mm、力 N、弹性模量 MPa(=N/mm^2)、密度 kg/m^3、热膨胀 1e-6/K。
每个结果都带 formula 与 assumptions，便于人工复核与写进报告。
"""

from __future__ import annotations

import math

METRIC_PITCH = {2.0: 0.4, 2.5: 0.45, 3.0: 0.5, 4.0: 0.7, 5.0: 0.8, 6.0: 1.0,
                8.0: 1.25, 10.0: 1.5, 12.0: 1.75, 16.0: 2.0, 20.0: 2.5, 24.0: 3.0}

BOLT_GRADES = {
    "4.6": 240.0, "8.8": 640.0, "10.9": 940.0, "12.9": 1100.0,
    "a2-70": 450.0, "a4-70": 450.0,
}


def _need(inputs, *keys):
    missing = [k for k in keys if k not in inputs]
    if missing:
        raise ValueError(f"缺少输入参数: {', '.join(missing)}")
    return [inputs[k] for k in keys]


def _out(name, calc_type, inputs, result, unit, formula, assumptions):
    return {
        "name": name,
        "type": calc_type,
        "inputs": inputs,
        "result": round(float(result), 6),
        "unit": unit,
        "formula": formula,
        "assumptions": assumptions,
    }


def thermal_drift(inputs, name=""):
    cte, length, dT = _need(inputs, "cte_1e6", "length_mm", "dT_C")
    um = cte * 1e-6 * length * dT * 1000.0
    return _out(name, "thermal_drift", inputs, um, "um",
                "dL = a*L*dT",
                ["单向自由膨胀", "CTE 取常温典型值", "不含热梯度引起的弯曲"])


def abbe_error(inputs, name=""):
    offset, angle = _need(inputs, "offset_mm", "angle_urad")
    um = offset * angle * 1e-3
    return _out(name, "abbe_error", inputs, um, "um",
                "e = L*tan(theta) ~= L*theta",
                ["小角度近似", "转角为整机角误差"])


def cantilever_deflection(inputs, name=""):
    force, length, E, I = _need(inputs, "force_N", "length_mm", "E_MPa", "I_mm4")
    mm = force * length ** 3 / (3.0 * E * I)
    return _out(name, "cantilever_deflection", inputs, mm, "mm",
                "d = F*L^3/(3*E*I)",
                ["小变形线弹性", "端部集中载荷", "忽略剪切变形"])


def cantilever_stress(inputs, name=""):
    force, length, I = _need(inputs, "force_N", "length_mm", "I_mm4")
    c = inputs.get("c_mm", 1.0)
    sigma = force * length * c / I
    return _out(name, "cantilever_stress", inputs, sigma, "MPa",
                "sigma = M*c/I, M = F*L",
                ["根部最大应力", "c 取中性轴到危险纤维距离"])


def cantilever_freq(inputs, name=""):
    E, I, rho, area, length = _need(inputs, "E_MPa", "I_mm4", "rho_kg_m3", "area_mm2", "length_mm")
    e_pa = E * 1e6
    i_m4 = I * 1e-12
    a_m2 = area * 1e-6
    l_m = length * 1e-3
    omega = 1.875104 ** 2 * math.sqrt(e_pa * i_m4 / (rho * a_m2 * l_m ** 4))
    hz = omega / (2 * math.pi)
    return _out(name, "cantilever_freq", inputs, hz, "Hz",
                "f1 = (beta1^2/2pi)*sqrt(EI/(rho*A*L^4)), beta1=1.875",
                ["等截面均质悬臂", "一阶弯曲模态", "不含附加质量与预紧"])


def rect_i(inputs, name=""):
    b, h = _need(inputs, "width_mm", "height_mm")
    return _out(name, "rect_i", inputs, b * h ** 3 / 12.0, "mm^4",
                "I = b*h^3/12", ["绕宽度方向中性轴"])


def round_i(inputs, name=""):
    (d,) = _need(inputs, "diameter_mm")
    return _out(name, "round_i", inputs, math.pi * d ** 4 / 64.0, "mm^4",
                "I = pi*d^4/64", ["实心圆截面"])


def tube_i(inputs, name=""):
    do, di = _need(inputs, "outer_mm", "inner_mm")
    return _out(name, "tube_i", inputs, math.pi * (do ** 4 - di ** 4) / 64.0, "mm^4",
                "I = pi*(Do^4-Di^4)/64", ["同心圆管"])


def bolt_preload(inputs, name=""):
    (d,) = _need(inputs, "d_mm")
    grade = str(inputs.get("grade", "8.8")).lower()
    if grade not in BOLT_GRADES:
        raise ValueError(f"未知强度等级 {grade}，可用: {', '.join(BOLT_GRADES)}")
    pitch = METRIC_PITCH.get(float(d))
    if pitch is None:
        raise ValueError(f"M{d:g} 不在粗牙表中，请显式给出 pitch_mm")
    pitch = inputs.get("pitch_mm", pitch)
    as_mm2 = math.pi / 4.0 * (d - 0.9382 * pitch) ** 2
    sy = BOLT_GRADES[grade]
    preload = 0.7 * sy * as_mm2
    torque = 0.2 * preload * d / 1000.0
    return _out(name, "bolt_preload", inputs, preload, "N",
                "As=pi/4*(d-0.9382p)^2, F=0.7*Sy*As, T=K*F*d (K=0.2)",
                [f"强度等级 {grade} 屈服 {sy:g} MPa", "As 为应力截面积", "扭矩系数按干摩擦 0.2"])


def bolt_slip(inputs, name=""):
    preload, mu, n = _need(inputs, "preload_N", "friction", "joints")
    cap = mu * preload * n
    return _out(name, "bolt_slip", inputs, cap, "N",
                "F_slip = mu*F_pre*n",
                ["摩擦型连接", "界面摩擦系数取输入值"])


def bearing_l10(inputs, name=""):
    C, P = _need(inputs, "C_kN", "P_kN")
    rpm = inputs.get("rpm")
    rev = (C / P) ** 3 * 1e6
    result = rev / (60.0 * rpm) if rpm else rev
    unit = "h" if rpm else "rev"
    return _out(name, "bearing_l10", inputs, result, unit,
                "L10 = (C/P)^3*1e6 rev" + ("; t = L10/(60*n)" if rpm else ""),
                ["ISO 281 基本额定寿命", "载荷与转速恒定", "不含润滑与污染修正"])


def error_budget(inputs, name=""):
    allowance = inputs["allowance_um"]
    items = inputs.get("items", [])
    if not items:
        raise ValueError("error_budget 需要 items 列表")
    values = [float(i["value_um"]) for i in items]
    worst = sum(values)
    rss = math.sqrt(sum(v * v for v in values))
    ratio = rss / allowance if allowance else float("inf")
    return {
        "name": name,
        "type": "error_budget",
        "inputs": inputs,
        "result": round(rss, 4),
        "unit": "um",
        "worst_case_um": round(worst, 4),
        "rss_um": round(rss, 4),
        "allowance_um": allowance,
        "usage_ratio": round(ratio, 4),
        "pass": bool(rss <= allowance),
        "formula": "RSS = sqrt(sum(e_i^2)); worst = sum(e_i)",
        "assumptions": ["各项误差独立随机", "系统误差已折算为等效随机量"],
    }


def tolerance_cpk(inputs, name=""):
    design, process = _need(inputs, "design_tol_mm", "process_tol_mm")
    sigma = process / 3.0
    cpk = design / (3.0 * sigma)
    return _out(name, "tolerance_cpk", inputs, cpk, "-",
                "Cp = T/(6*sigma), sigma = 工艺公差带/3, Cpk = T/(3*sigma)",
                ["工艺公差带视为 ±3 sigma (99.73%)", "Cpk>=1.33 视为稳定可制造"])


CALCS = {
    "thermal_drift": thermal_drift,
    "abbe_error": abbe_error,
    "cantilever_deflection": cantilever_deflection,
    "cantilever_stress": cantilever_stress,
    "cantilever_freq": cantilever_freq,
    "rect_i": rect_i,
    "round_i": round_i,
    "tube_i": tube_i,
    "bolt_preload": bolt_preload,
    "bolt_slip": bolt_slip,
    "bearing_l10": bearing_l10,
    "error_budget": error_budget,
    "tolerance_cpk": tolerance_cpk,
}


def run_calc(item):
    calc_type = item.get("type")
    if calc_type not in CALCS:
        raise ValueError(f"未知计算类型 {calc_type}，可用: {', '.join(sorted(CALCS))}")
    return CALCS[calc_type](item.get("inputs", {}), item.get("name", calc_type))


def run_all(payload):
    items = payload.get("calcs", [])
    if not items:
        raise ValueError("calc 文件中没有 calcs 列表")
    return [run_calc(i) for i in items]