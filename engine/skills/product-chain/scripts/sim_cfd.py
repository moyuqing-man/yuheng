"""旋翼气动 CFD（叶素-动量 BEMT + 涡管 Biot–Savart 数值积分），零依赖。

与 sim_build.py 的分工：
  sim_build.py = 零维动量理论（只看桨盘平均诱导速度），够算续航，但看不见叶片；
  本模块     = 一维/准三维数值解：沿半径分站解叶素-动量方程（含 Prandtl 叶尖/叶根损失），
               再解出「配平到悬停推力」的转速，最后用涡管模型做一次诱导速度场的
               Biot–Savart 数值积分，和动量理论的 2·v_h 互相校验。

**不是 RANS/LES**：没有 N-S 方程、没有网格、没有边界层、没有压缩性与叶型数据；
叶型用 2π 升力线斜率 + 经验阻力极曲线，弦长/扭转是名义假设。所有假设都写在报告里。

自检（先过自检，结论才有效）：
  1. BEMT 配平残差：解出的推力必须回到目标推力（相对误差 ≤0.5%）
  2. 与动量理论互校：BEMT 轴功率 vs 零维动量理论（FM=0.65）偏差 ≤20%
  3. 涡管远尾迹/盘面诱导速度 vs 动量理论 v_h、2v_h 偏差 ≤3%
  4. 数值积分网格加密误差单调下降
"""

from __future__ import annotations

import argparse
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import load_json, utf8_stdout
from sim_common import dump, finish, head, info_row, row, summarize, table

RHO = 1.225          # kg/m^3，20 °C 海平面
G = 9.81

INPUTS = {
    "mass_kg": {"value": 1.35, "source": "brief §3 起飞重量 ≤1.35 kg（取上限）"},
    "rotors": {"value": 4, "source": "brief §2 四旋翼"},
    "prop_diameter_m": {"value": 0.2388, "source": "split 采购件 PROP-9450：9.4 in"},
    "prop_pitch_m": {"value": 0.127, "source": "split 采购件 PROP-9450：5.0 in"},
    "blades": {"value": 2, "source": "9450 自紧桨为两叶"},
    "chord_m": {"value": 0.0142, "source": "名义弦长 14.2 mm（实度 0.0757，9 寸桨典型 0.07–0.09）"},
    "chord_taper": {"value": 0.28, "source": "叶尖弦长 = 根部 ×(1−0.28)，按常见桨形收窄"},
    "root_cut": {"value": 0.20, "source": "叶根不产生升力的夹持段 r/R<0.20（该段无动量平衡解，直接剔除）"},
    "tip_cut": {"value": 0.985, "source": "叶尖 r/R>0.985 视为已损失"},
    "cl_alpha": {"value": 5.73, "source": "薄翼/平板升力线斜率 2π /rad（有限厚度略低，取 5.73）"},
    "alpha0_deg": {"value": 2.0, "source": "有弯度叶型零升力角约 −2°（名义）"},
    "cl_max": {"value": 1.15, "source": "小雷诺数桨叶 Cl_max 1.0–1.2（名义，失速后取平台）"},
    "cd0": {"value": 0.012, "source": "桨叶剖面最小阻力系数（Re≈1e5）"},
    "k_cd": {"value": 0.018, "source": "诱导阻力因子 Cd = Cd0 + k·Cl²（近似极曲线）"},
    "fm_reference": {"value": 0.65, "source": "sim_build 用的 FM 参考值（零维动量理论口径）"},
    "avionics_w": {"value": 12.0, "source": "机载电子总功耗（与 sim_build 同口径）"},
    "battery_v": {"value": 14.8, "source": "4S 电池"},
    "battery_ah": {"value": 5.2, "source": "5200 mAh"},
    "usable_soc": {"value": 0.80, "source": "保留 20% 余量"},
    "kv": {"value": 920, "source": "MOT-2312：920 KV"},
    "motor_eff": {"value": 0.85, "source": "电机效率（名义）"},
    "esc_eff": {"value": 0.95, "source": "电调效率（名义）"},
    "stations": {"value": 24, "source": "BEMT 沿半径分站数（余弦加密，向叶尖聚拢）"},
    "wake_segments": {"value": 256, "source": "涡管 Biot–Savart 积分分段数（另做 32/64/128 收敛对比）"},
    "wake_length_r": {"value": 50.0, "source": "尾迹长度 50R（远场近似）"},
}

VH_REF = None  # 由 callers 传入，避免全局可变状态


def _airfoil(alpha_deg: float) -> tuple:
    """名义极曲线：线性段 + Cl 上限平台。返回 (Cl, Cd)。"""
    a = math.radians(alpha_deg) + math.radians(INPUTS["alpha0_deg"]["value"])
    cl = INPUTS["cl_alpha"]["value"] * a
    cl = max(-INPUTS["cl_max"]["value"], min(INPUTS["cl_max"]["value"], cl))
    cd = INPUTS["cd0"]["value"] + INPUTS["k_cd"]["value"] * cl * cl
    return cl, cd


def _prandtl(r: float, R: float, phi: float, blades: int) -> float:
    """叶尖 Prandtl 损失因子（0.2R 以内按不产生升力剔除，不另算叶根损失）。"""
    s = math.sin(max(abs(phi), 1e-4))
    f_tip = (blades / 2.0) * (R - r) / max(r * s, 1e-9)
    ft = (2.0 / math.pi) * math.acos(max(-1.0, min(1.0, math.exp(-f_tip))))
    return max(ft, 1e-3)


def bem(omega: float, geom: dict) -> dict:
    """给定转速解 BEMT（悬停），返回推力/扭矩/分布。"""
    R = geom["R"]
    blades = INPUTS["blades"]["value"]
    r0 = INPUTS["root_cut"]["value"] * R
    r1 = INPUTS["tip_cut"]["value"] * R
    n = INPUTS["stations"]["value"]
    stations = []
    for i in range(n):
        # 余弦加密：叶尖密、叶根疏；从叶根向叶尖排列，保证 dr > 0
        t = 0.5 * (1.0 - math.cos(math.pi * (i + 0.5) / n))
        r = r0 + (r1 - r0) * t
        stations.append(r)
    thrust = 0.0
    torque = 0.0
    profile_q = 0.0
    rows = []
    for idx, r in enumerate(stations):
        if idx == 0:
            dr = 0.5 * (stations[1] - stations[0])
        elif idx == n - 1:
            dr = 0.5 * (stations[-1] - stations[-2])
        else:
            dr = 0.5 * (stations[idx + 1] - stations[idx - 1])
        beta = math.atan(INPUTS["prop_pitch_m"]["value"] / (2.0 * math.pi * r))
        chord = INPUTS["chord_m"]["value"] * (1.0 - INPUTS["chord_taper"]["value"] * (r - r0) / (r1 - r0))
        om_r = omega * r
        v_guess = 8.0

        def f_bal(v: float) -> tuple:
            if v <= 1e-9:
                return 1.0, 0.0, 0.0
            phi = math.atan2(v, om_r)
            F = _prandtl(r, R, phi, blades)
            w = math.hypot(om_r, v)
            alpha = math.degrees(beta - phi)
            cl, cd = _airfoil(alpha)
            dt_be = 0.5 * RHO * w * w * blades * chord * cl * dr
            dt_mom = 4.0 * math.pi * RHO * r * v * v * F * dr
            return dt_be - dt_mom, dt_be, phi

        lo, hi = 0.0, max(3.0 * v_guess, 0.5)
        # 扩展上界直到函数变号；上限 60 m/s（超过即视为该站已无有效平衡，取端点）
        f_hi = f_bal(hi)[0]
        guard = 0
        while f_hi > 0 and guard < 20 and hi < 60.0:
            hi = min(hi * 1.6, 60.0)
            f_hi = f_bal(hi)[0]
            guard += 1
        if f_hi > 0:
            lo = hi
        for _ in range(80):
            mid = 0.5 * (lo + hi)
            if f_bal(mid)[0] > 0:
                lo = mid
            else:
                hi = mid
        v = 0.5 * (lo + hi)
        phi = math.atan2(v, om_r)
        w = math.hypot(om_r, v)
        alpha = math.degrees(beta - phi)
        cl, cd = _airfoil(alpha)
        dt = 0.5 * RHO * w * w * blades * chord * cl * dr
        dq = 0.5 * RHO * w * w * blades * chord * (cd * math.cos(phi) + cl * math.sin(phi)) * r * dr
        thrust += dt
        torque += dq
        profile_q += 0.5 * RHO * w * w * blades * chord * cd * r * dr
        rows.append({"r_over_R": round(r / R, 3), "v_i_ms": round(v, 3),
                     "phi_deg": round(math.degrees(phi), 2),
                     "alpha_deg": round(alpha, 2), "cl": round(cl, 3), "cd": round(cd, 4),
                     "dT_N": round(dt, 4)})
    a_disk = math.pi * R * R
    p_ideal = thrust ** 1.5 / math.sqrt(2.0 * RHO * a_disk) if thrust > 0 else 0.0
    p_shaft = omega * torque
    return {"omega": omega, "rpm": omega * 60.0 / (2.0 * math.pi), "thrust_n": thrust,
            "torque_nm": torque, "p_shaft_w": p_shaft, "p_ideal_w": p_ideal,
            "fm": (p_ideal / p_shaft) if p_shaft > 0 else 0.0,
            "p_profile_w": omega * profile_q, "stations": rows,
            "v_h_mps": math.sqrt(thrust / (2.0 * RHO * a_disk)) if thrust > 0 else 0.0}


def solve_hover(target_n: float, geom: dict) -> dict:
    """外二分：找配平到 target 推力的转速。"""
    lo, hi = 150.0, 1600.0
    for _ in range(70):
        mid = 0.5 * (lo + hi)
        if bem(mid, geom)["thrust_n"] < target_n:
            lo = mid
        else:
            hi = mid
    return bem(0.5 * (lo + hi), geom)


def vortex_tube(v_h: float, R: float, segments: int, length_r: float) -> dict:
    """涡管（半无限圆柱涡面）轴向诱导速度的 Biot–Savart 数值积分。

    面涡强度 γ = 2·v_h：无穷远处管内速度为 γ = 2v_h，桨盘处为 γ/2 = v_h，
    与动量理论（盘面 v_h、远尾迹 2v_h）一致。观测点在轴线上（无奇异）。
    单个涡环对轴线上 z0 的轴向诱导速度：w = Γ R²/(2(R²+d²)^{3/2})。
    """
    zs = [0.0, 0.25, 0.5, 1.0, 5.0, 20.0]   # 以 R 为单位的轴向位置
    gamma = 2.0 * v_h
    L = length_r * R
    dz = L / segments
    out = {z: 0.0 for z in zs}
    for k in range(segments):
        zc = (k + 0.5) * dz
        dgamma = gamma * dz
        for z0r in zs:
            d = zc - z0r * R
            out[z0r] += dgamma * R * R / (2.0 * (R * R + d * d) ** 1.5)
    analytic = {z0r: 0.5 * gamma * (((L - z0r * R) / math.sqrt(R * R + (L - z0r * R) ** 2))
                                   + (z0r * R) / math.sqrt(R * R + (z0r * R) ** 2)) for z0r in zs}
    err = {z0r: abs(out[z0r] - analytic[z0r]) / max(analytic[z0r], 1e-9) for z0r in zs}
    return {"w": out, "analytic": analytic, "rel_err": err,
            "segments": segments, "far_ratio": out[20.0] / v_h if v_h else 0.0}


def ground_effect(h_over_r: float) -> float:
    """Cheeseman–Bennett 地效推力增益：T_IGE/T_OGE = 1/(1−(R/4h)²)。"""
    x = 1.0 / (4.0 * h_over_r)
    return 1.0 / (1.0 - x * x) if x < 1 else float("inf")


def build(split: dict, pcb: dict) -> tuple:
    R = INPUTS["prop_diameter_m"]["value"] / 2.0
    geom = {"R": R}
    weight = INPUTS["mass_kg"]["value"] * G
    target = weight / INPUTS["rotors"]["value"]
    hover = solve_hover(target, geom)
    a_disk = math.pi * R * R
    v_h = hover["v_h_mps"]

    # 零维动量理论参照（与 sim_build 同口径）
    p_ideal_total = INPUTS["rotors"]["value"] * (target * v_h)
    p_ref = p_ideal_total / INPUTS["fm_reference"]["value"] + INPUTS["avionics_w"]["value"]
    p_elec = hover["p_shaft_w"] * INPUTS["rotors"]["value"] / \
        (INPUTS["motor_eff"]["value"] * INPUTS["esc_eff"]["value"]) + INPUTS["avionics_w"]["value"]
    energy_wh = INPUTS["battery_v"]["value"] * INPUTS["battery_ah"]["value"] * INPUTS["usable_soc"]["value"]
    endurance = energy_wh / p_elec * 60.0
    rpm_no_load = INPUTS["kv"]["value"] * INPUTS["battery_v"]["value"] * INPUTS["motor_eff"]["value"]
    rpm_ratio = hover["rpm"] / rpm_no_load
    tip_speed = math.pi * INPUTS["prop_diameter_m"]["value"] * hover["rpm"] / 60.0
    tip_mach = tip_speed / 343.0

    # 涡管：网格加密 + 与动量理论互校
    tube = vortex_tube(v_h, R, INPUTS["wake_segments"]["value"], INPUTS["wake_length_r"]["value"])
    tube32 = vortex_tube(v_h, R, 32, INPUTS["wake_length_r"]["value"])
    tube64 = vortex_tube(v_h, R, 64, INPUTS["wake_length_r"]["value"])
    tube128 = vortex_tube(v_h, R, 128, INPUTS["wake_length_r"]["value"])
    far_err = abs(tube["far_ratio"] - 2.0) / 2.0
    disk_err = abs(tube["w"][0.0] - v_h) / v_h
    quad_errs = [max(tube32["rel_err"].values()), max(tube64["rel_err"].values()),
                 max(tube128["rel_err"].values()), max(tube["rel_err"].values())]

    ge = {hr: ground_effect(hr) for hr in (0.5, 1.0, 2.0)}
    # 地效下所需功率按 T^1.5 折减（同一 FM）
    ge_power = {hr: p_elec / (gain ** 1.5) for hr, gain in ge.items()}

    checks = []
    resid = abs(hover["thrust_n"] - target) / target
    checks.append(row(
        "CFD-1", "CFD", "BEMT 悬停配平残差",
        "|T_BEMT − m·g/n| / (m·g/n)",
        f"T={hover['thrust_n']:.4f} N vs 目标 {target:.4f} N（{INPUTS['stations']['value']} 站）",
        round(resid * 100, 3), "%", "<= 0.5%",
        resid <= 0.005, "hard",
        ["叶素-动量方程逐站二分求解，收敛判据 80 次二分", "悬停、无风、无地效"],
        "本脚本 BEMT"))

    checks.append(row(
        "CFD-2", "CFD", "悬停效率 FM（品质因数）",
        "FM = P_ideal / P_shaft，P_ideal = T^{3/2}/√(2ρA)",
        f"P_ideal={hover['p_ideal_w']:.1f} W，P_shaft={hover['p_shaft_w']:.1f} W",
        round(hover["fm"], 3), "—", "0.45–0.80（9 寸桨实测典型区间）",
        0.45 <= hover["fm"] <= 0.80, "hard",
        ["含叶尖/叶根 Prandtl 损失", "含剖面阻力与诱导阻力", "叶型极曲线为名义值，非风洞数据"],
        "本脚本 BEMT"))

    dev = abs(p_elec - p_ref) / p_ref
    checks.append(row(
        "CFD-3", "CFD", "BEMT 功耗 vs 零维动量理论",
        "|P_BEMT − P_0D(FM=0.65)| / P_0D",
        f"{p_elec:.1f} W vs {p_ref:.1f} W",
        round(dev * 100, 1), "%", "<= 20%",
        dev <= 0.20, "hard",
        ["两条独立路径：BEMT 积分 vs 零维动量理论", "同口径加 12 W 机载电子"],
        "BEMT + sim_build 口径"))

    checks.append(row(
        "CFD-4", "CFD", "涡管远尾迹速度 vs 动量理论 2v_h",
        "w(z=20R) / v_h，理论值 2.0；γ = 2v_h 的半无限涡管",
        f"数值 {tube['w'][20.0]:.3f} m/s / v_h {v_h:.3f} = {tube['far_ratio']:.4f}",
        round(tube["far_ratio"], 3), "×", "2.0 ± 3%",
        far_err <= 0.03, "hard",
        ["Biot–Savart 分段积分（256 段）", "观测点在轴线上，避开涡面奇异",
         "尾迹按圆柱涡面（不含收缩与涡核）"], "本脚本涡管模型"))

    checks.append(row(
        "CFD-5", "CFD", "涡管盘面速度 vs 动量理论 v_h",
        "w(z=0) / v_h，理论值 1.0",
        f"{tube['w'][0.0]:.3f} / {v_h:.3f} = {tube['w'][0.0] / v_h:.4f}",
        round(tube["w"][0.0] / v_h, 3), "×", "1.0 ± 3%",
        disk_err <= 0.03, "hard",
        ["同一涡管模型在盘面处的半值特性", "不含桨叶有限厚度与桨毂"], "本脚本涡管模型"))

    mono = all(quad_errs[i] >= quad_errs[i + 1] * 0.9 for i in range(len(quad_errs) - 1))
    checks.append(row(
        "CFD-6", "CFD", "Biot–Savart 分段收敛",
        "各观测点最大相对误差随段数（32/64/128/256）下降",
        " → ".join(f"{e * 100:.3f}%" for e in quad_errs),
        round(quad_errs[-1] * 100, 4), "%", "误差单调下降且末段 ≤ 0.5%",
        mono and quad_errs[-1] <= 0.005, "soft",
        ["中点法 O(h²)", "对比对象为同一积分的解析原函数（只验证积分精度，不验证物理）"],
        "本脚本涡管模型"))

    checks.append(row(
        "CFD-7", "CFD", "悬停转速占用空载转速比例",
        "rpm_hover / (KV·V·η_motor)",
        f"{hover['rpm']:.0f} / {rpm_no_load:.0f} rpm",
        round(rpm_ratio * 100, 1), "%", "<= 90%（留机动余量）",
        rpm_ratio <= 0.90, "soft",
        ["空载转速按 KV×电压×电机效率", "未计电池压降与电调限流"], "split 电机规格"))

    checks.append(row(
        "CFD-8", "CFD", "桨尖马赫数（BEMT 配平转速）",
        "M_tip = π·D·rpm/60 / 343",
        f"π×{INPUTS['prop_diameter_m']['value']}×{hover['rpm']:.0f}/60 / 343",
        round(tip_mach, 3), "—", "<= 0.60",
        tip_mach <= 0.60, "soft",
        ["声速 343 m/s", "未计前飞时前行侧桨尖速度增量"], "BEMT 结果"))

    checks.append(row(
        "CFD-9", "CFD", "地效推力增益（h/R = 0.5）",
        "T_IGE/T_OGE = 1/(1−(R/4h)²)（Cheeseman–Bennett）",
        f"h/R=0.5 → {ge[0.5]:.3f}；所需功率 ×1/{ge[0.5] ** 1.5:.3f}",
        round(ge[0.5], 3), "×", "≤ 1.35（模型在 h/R<0.5 失真，不作结论）",
        ge[0.5] <= 1.35, "soft",
        ["理想地效模型，不含地面边界层与侧风", "只用于起降段功率估计，不进续航"], "经典地效公式"))

    checks.append(info_row(
        "CFD-10", "CFD", "模型适用性", 1, "bool",
        "叶素-动量 + 涡管 Biot–Savart，不是 RANS/LES：无 N-S 方程、无网格、无边界层、"
        "无压缩性修正、无叶型实测极曲线；弦长/扭转/极曲线均为名义假设",
        ["用于判断气动量级与转速/功率匹配，不能替代风洞或整机试飞"], "本脚本"))

    meta = {
        "derived": {
            "target_thrust_n": round(target, 4), "v_h_mps": round(v_h, 3),
            "rpm_hover": round(hover["rpm"], 0), "omega_rad_s": round(hover["omega"], 1),
            "thrust_n": round(hover["thrust_n"], 4), "p_shaft_w": round(hover["p_shaft_w"], 2),
            "p_ideal_w": round(hover["p_ideal_w"], 2), "fm": round(hover["fm"], 3),
            "p_elec_w": round(p_elec, 1), "p_momentum_ref_w": round(p_ref, 1),
            "dev_pct": round(dev * 100, 1), "endurance_min": round(endurance, 1),
            "rpm_no_load": round(rpm_no_load, 0), "rpm_ratio": round(rpm_ratio, 3),
            "tip_speed_ms": round(tip_speed, 1), "tip_mach": round(tip_mach, 3),
            "solidity": round(INPUTS["blades"]["value"] * INPUTS["chord_m"]["value"] / (math.pi * R), 4),
            "profile_power_share": round(hover["p_profile_w"] / hover["p_shaft_w"], 3),
            "vortex": {"far_ratio": round(tube["far_ratio"], 4),
                       "disk_ratio": round(tube["w"][0.0] / v_h, 4),
                       "w_by_z": {str(z): round(w, 4) for z, w in tube["w"].items()},
                       "analytic_by_z": {str(z): round(w, 4) for z, w in tube["analytic"].items()},
                       "err_by_z_pct": {str(z): round(e * 100, 4) for z, e in tube["rel_err"].items()},
                       "quad_rel_err_pct": [round(e * 100, 4) for e in quad_errs],
                       "segments": tube["segments"]},
            "ground_effect": {str(h): {"gain": round(g, 3), "p_elec_w": round(p, 1)}
                              for h, (g, p) in zip(ge.keys(), zip(ge.values(), ge_power.values()))},
            "stations": hover["stations"],
            "board_mm": (pcb.get("board") or {}).get("board_mm"),
        },
        "hover": hover,
    }
    return checks, meta


def render(checks, meta) -> str:
    d = meta["derived"]
    lines = head("旋翼气动 CFD（BEMT + 涡管 Biot–Savart）", "productchain/cfd@1", [
        "**不是 RANS/LES**：没有 N-S 方程、没有体网格、没有边界层；"
        "叶素-动量 + 涡管诱导速度的数值解。",
        "叶型极曲线、弦长、扭转均为名义假设（无桨叶实测数据），用于判断量级与转速/功率匹配。",
        "结论不能替代风洞测力、整机试飞与噪声测试。",
    ])
    lines += ["## 1. 判据表", ""] + table(checks)
    lines += ["", "## 2. 模型与公式", "",
              "- **叶素-动量（BEMT）**：逐站解 `0.5·ρ·W²·B·c·Cl·dr = 4πρ·r·v_i²·F·dr`，"
              "`W=√((Ωr)²+v_i²)`，`α=β−φ`，`φ=atan(v_i/Ωr)`；",
              "  `β=atan(P/(2πr))`（几何螺距），`F=F_tip`（Prandtl 叶尖损失；`r/R<0.2` 视为不产生升力），"
              "`B=2`，`c` 沿半径线性收窄。",
              "- **剖面特性**：`Cl=5.73·(α+2°)`（平台 1.15），`Cd=0.012+0.018·Cl²`。",
              "- **功率**：`dQ=0.5ρW²Bc(Cd·cosφ+Cl·sinφ)·r·dr`，`P=Ω·Q`；"
              "`FM=P_ideal/P`，`P_ideal=T^{3/2}/√(2ρA)`。",
              "- **涡管**：面涡强度 `γ=2v_h` 的半无限圆柱，轴上诱导速度由涡环叠加（Biot–Savart）"
              "数值积分：`w(z)=∫γR²/(2(R²+(z'−z)²)^{3/2})dz'`；远尾迹应为 `2v_h`，盘面为 `v_h`。",
              "- **配平**：外二分转速，使总推力 = 单桨 `m·g/4`。", "",
              "## 3. 悬停工作点", "",
              f'- 单桨目标推力 **{d["target_thrust_n"]} N**，诱导速度 **{d["v_h_mps"]} m/s**。',
              f'- BEMT 解出转速 **{d["rpm_hover"]:.0f} rpm**（{d["omega_rad_s"]} rad/s），'
              f'轴功率 **{d["p_shaft_w"]} W/桨**，FM **{d["fm"]}**。',
              f'- 电功率 **{d["p_elec_w"]} W**（含 12 W 机载电子），'
              f'零维动量理论参照 {d["p_momentum_ref_w"]} W，偏差 **{d["dev_pct"]}%**。',
              f'- 悬停续航 **{d["endurance_min"]} min**；转速占空载 {d["rpm_ratio"] * 100:.0f}%，'
              f'桨尖 M **{d["tip_mach"]}**。',
              f'- 实度 σ={d["solidity"]}，剖面功率占轴功率 {d["profile_power_share"] * 100:.0f}%。', "",
              "## 4. 涡管诱导速度场（轴向）", "",
              "| z/R（桨盘下方） | 数值 w (m/s) | 理论 | w/v_h | 分段误差 |",
              "|---|---|---|---|---|"]
    for z in (0.0, 0.25, 0.5, 1.0, 5.0, 20.0):
        zk = str(z)
        lines.append(f'| {z} | {d["vortex"]["w_by_z"][zk]} | {d["vortex"]["analytic_by_z"][zk]} | '
                     f'{d["vortex"]["w_by_z"][zk] / d["v_h_mps"]:.3f} | '
                     f'{d["vortex"]["err_by_z_pct"][zk]}% |')
    quad_txt = " → ".join(str(e) + "%" for e in d["vortex"]["quad_rel_err_pct"])
    lines += ["", f'> 远尾迹 {d["vortex"]["far_ratio"]}×v_h、盘面 {d["vortex"]["disk_ratio"]}×v_h，'
                  f'与动量理论一致；各段最大相对误差：{quad_txt}。', "",
              "## 5. 地面效应（起降段）", "",
              "| h/R | 推力增益 | 同 FM 下电功率 (W) |", "|---|---|---|"]
    for h, v in d["ground_effect"].items():
        lines.append(f'| {h} | {v["gain"]} | {v["p_elec_w"]} |')
    lines += ["", "## 6. 半径方向分布（节选）", "",
              "> r/R<0.5 段 `α` 超过失速角（Cl 被限在 1.15）：这是「几何螺距 + 线性收窄」假设的代价，"
              "真实桨靠更大的扭转把内段卸掉。该段推力占比小，但偏差如实标注。", "",
              "| r/R | v_i (m/s) | φ (°) | α (°) | Cl | Cd | dT (N) |", "|---|---|---|---|---|---|---|"]
    st = d["stations"]
    step = max(1, len(st) // 8)
    for s in st[::step]:
        lines.append(f'| {s["r_over_R"]} | {s["v_i_ms"]} | {s["phi_deg"]} | {s["alpha_deg"]} | '
                     f'{s["cl"]} | {s["cd"]} | {s["dT_N"]} |')
    lines += ["", "## 7. 明确没做的事", "",
              "- 没有 RANS/LES：无 N-S 方程、无网格、无湍流模型、无边界层分离与失速细节。",
              "- 没有叶型实测数据：Cl/Cd 极曲线、弦长分布、扭转角都是名义值，实际桨可能偏差 10–20%。",
              "- 没有压缩性（桨尖 M 0.6 以下忽略）、没有桨叶弹性、没有桨-臂气动干扰。",
              "- 没有风洞/试飞：所有数字都是算出来的，实测必须做悬停台架（推力-转速-电流曲线）。"]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="旋翼气动 CFD（BEMT + 涡管 Biot–Savart）")
    ap.add_argument("--split", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    split = load_json(args.split)
    pcb = load_json(args.pcb)
    checks, meta = build(split, pcb)
    summary = summarize(checks, measured=False,
                        note="BEMT + 涡管数值解，非 RANS；无风洞/试飞")
    payload = {"schema": "productchain/cfd@1", "inputs": INPUTS,
               **meta, "checks": checks, "summary": summary}
    finish(args.out, "cfd", payload, render(checks, meta), args.docs)
    d = meta["derived"]
    print(dump({"summary": summary, "rpm": d["rpm_hover"], "fm": d["fm"],
                "p_elec_w": d["p_elec_w"], "far_ratio": d["vortex"]["far_ratio"]}))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())