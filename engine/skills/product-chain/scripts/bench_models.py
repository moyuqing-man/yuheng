"""公开案例实验台的模型库：全部为闭式解或一维数值解，零依赖。

每个模型只吃「公开参数」，只吐「可手算复核的量」，不读任何本项目的设计假设。
叶素-动量（BEMT）与 sim_cfd.py 同一套方程，但几何改为外部传入的数字化桨型表，
因此可以拿 UIUC 风洞实测的同一副桨做对照，而不是自证。
"""

from __future__ import annotations

import math

RHO = 1.225          # kg/m^3，20 °C 海平面
G = 9.81

def load_polar(path: str) -> list:
    """读实测极曲线：alpha_deg (Cl) (Cd)，返回按 alpha 升序的 (alpha, cl, cd)。"""
    rows = []
    with open(path, "r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            parts = line.replace("\t", " ").split()
            if len(parts) < 3:
                continue
            try:
                rows.append((float(parts[0]), float(parts[1]), float(parts[2])))
            except ValueError:
                continue
    rows.sort(key=lambda x: x[0])
    return rows


# 名义极曲线（叶素剖面）：与 sim_cfd.py 同口径，改动需两边同步并写进假设
POLAR = {"cl_alpha": 5.73, "alpha0_deg": 2.0, "cl_max": 1.15,
         "cd0": 0.012, "k_cd": 0.018}

# ISO 898-1:2013 各性能等级的名义保证应力 Sp（MPa）
PROOF_STRESS_MPA = {"4.6": 225, "4.8": 310, "5.6": 280, "5.8": 380,
                    "6.8": 440, "8.8": 580, "9.8": 640, "10.9": 830, "12.9": 970}


# ----------------------------------------------------------------- 数据读取
def load_geom(path: str) -> list:
    """读桨型表：r/R  c/R  beta(deg)，返回按 r/R 升序的 (r/R, c/R, beta)。"""
    rows = []
    with open(path, "r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            parts = line.split()
            if len(parts) < 3:
                continue
            try:
                rows.append((float(parts[0]), float(parts[1]), float(parts[2])))
            except ValueError:
                continue
    rows.sort(key=lambda x: x[0])
    return rows


def load_static(path: str) -> list:
    """读静态实测表：RPM  CT  CP。"""
    rows = []
    with open(path, "r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            parts = line.split()
            if len(parts) < 3:
                continue
            try:
                rows.append((float(parts[0]), float(parts[1]), float(parts[2])))
            except ValueError:
                continue
    rows.sort(key=lambda x: x[0])
    return rows


def interp(table: list, x: float) -> tuple:
    """对按首列升序的表做线性插值，端点外取端点值。"""
    if x <= table[0][0]:
        return table[0][1:]
    if x >= table[-1][0]:
        return table[-1][1:]
    for i in range(1, len(table)):
        if x <= table[i][0]:
            x0, x1 = table[i - 1][0], table[i][0]
            t = (x - x0) / (x1 - x0) if x1 > x0 else 0.0
            return tuple(table[i - 1][j] + t * (table[i][j] - table[i - 1][j])
                         for j in range(1, len(table[0])))
    return table[-1][1:]


# ----------------------------------------------------------------- 气动
def _polar(alpha_deg: float, table: list | None = None) -> tuple:
    """没有实测表时用名义极曲线；有表则插值实测值，超界按端点斜率延长。"""
    if table:
        a = float(alpha_deg)
        if a <= table[0][0]:
            x0, x1 = table[0][0], table[1][0]
            k = (table[1][1] - table[0][1]) / (x1 - x0)
            kd = (table[1][2] - table[0][2]) / (x1 - x0)
            return (table[0][1] + k * (a - x0),
                    max(table[0][2] + kd * (a - x0), 0.004))
        if a >= table[-1][0]:
            x0, x1 = table[-2][0], table[-1][0]
            k = (table[-1][1] - table[-2][1]) / (x1 - x0)
            kd = (table[-1][2] - table[-2][2]) / (x1 - x0)
            # 失速后 Cl 不再线性上涨，按端点平台处理
            return (table[-1][1] + 0.25 * k * (a - table[-1][0]),
                    table[-1][2] + kd * (a - table[-1][0]))
        for i in range(1, len(table)):
            if a <= table[i][0]:
                x0, x1 = table[i - 1][0], table[i][0]
                t = (a - x0) / (x1 - x0) if x1 > x0 else 0.0
                return (table[i - 1][1] + t * (table[i][1] - table[i - 1][1]),
                        table[i - 1][2] + t * (table[i][2] - table[i - 1][2]))
    a = math.radians(alpha_deg) + math.radians(POLAR["alpha0_deg"])
    cl = POLAR["cl_alpha"] * a
    cl = max(-POLAR["cl_max"], min(POLAR["cl_max"], cl))
    cd = POLAR["cd0"] + POLAR["k_cd"] * cl * cl
    return cl, cd


def _prandtl(r: float, R: float, phi: float, blades: int) -> float:
    s = math.sin(max(abs(phi), 1e-4))
    f_tip = (blades / 2.0) * (R - r) / max(r * s, 1e-9)
    ft = (2.0 / math.pi) * math.acos(max(-1.0, min(1.0, math.exp(-f_tip))))
    return max(ft, 1e-3)


def bemt_static(rpm: float, R: float, blades: int, geom: list,
                stations: int = 40, root_cut: float = 0.15,
                tip_cut: float = 0.995, polar: list | None = None) -> dict:
    """静态（J=0）BEMT：逐站解诱导速度，积分得推力/扭矩，折算 CT/CP。"""
    omega = rpm * 2.0 * math.pi / 60.0
    r0, r1 = root_cut * R, tip_cut * R
    rs = []
    for i in range(stations):
        t = 0.5 * (1.0 - math.cos(math.pi * (i + 0.5) / stations))
        rs.append(r0 + (r1 - r0) * t)

    thrust = torque = 0.0
    for idx, r in enumerate(rs):
        if idx == 0:
            dr = 0.5 * (rs[1] - rs[0])
        elif idx == stations - 1:
            dr = 0.5 * (rs[-1] - rs[-2])
        else:
            dr = 0.5 * (rs[idx + 1] - rs[idx - 1])
        c_over_R, beta_deg = interp(geom, r / R)
        chord = c_over_R * R
        beta = math.radians(beta_deg)
        om_r = omega * r

        def bal(v: float) -> float:
            if v <= 1e-9:
                return 1.0
            phi = math.atan2(v, om_r)
            F = _prandtl(r, R, phi, blades)
            w = math.hypot(om_r, v)
            cl, _ = _polar(math.degrees(beta - phi), polar)
            dt_be = 0.5 * RHO * w * w * blades * chord * cl * dr
            dt_mom = 4.0 * math.pi * RHO * r * v * v * F * dr
            return dt_be - dt_mom

        lo, hi = 0.0, 0.5
        f_hi = bal(hi)
        guard = 0
        while f_hi > 0 and guard < 20 and hi < 60.0:
            hi = min(hi * 1.6, 60.0)
            f_hi = bal(hi)
            guard += 1
        if f_hi > 0:
            lo = hi
        for _ in range(80):
            mid = 0.5 * (lo + hi)
            if bal(mid) > 0:
                lo = mid
            else:
                hi = mid
        v = 0.5 * (lo + hi)
        phi = math.atan2(v, om_r)
        w = math.hypot(om_r, v)
        cl, cd = _polar(math.degrees(beta - phi), polar)
        thrust += 0.5 * RHO * w * w * blades * chord * cl * dr
        torque += 0.5 * RHO * w * w * blades * chord * (cd * math.cos(phi)
                                                        + cl * math.sin(phi)) * r * dr

    n = rpm / 60.0
    p_shaft = omega * torque
    a_disk = math.pi * R * R
    p_ideal = thrust ** 1.5 / math.sqrt(2.0 * RHO * a_disk) if thrust > 0 else 0.0
    return {"thrust_n": thrust, "torque_nm": torque, "p_shaft_w": p_shaft,
            "ct": thrust / (RHO * n * n * (2 * R) ** 4) if n > 0 else 0.0,
            "cp": p_shaft / (RHO * n ** 3 * (2 * R) ** 5) if n > 0 else 0.0,
            "fm": (p_ideal / p_shaft) if p_shaft > 0 else 0.0,
            "p_ideal_w": p_ideal}


def bemt_static_cal(rpm: float, R: float, blades: int, geom: list,
                    rho: float = RHO, mu: float = 1.7894e-5,
                    polar: list | None = None, cl_exp: float = 0.0,
                    k_cd: float = 1.0, cd_exp: float = 0.0, re_ref: float = 40000.0,
                    stations: int = 24, root_cut: float = 0.15,
                    tip_cut: float = 0.995) -> dict:
    """与 bemt_static 同一套方程，另带台架标定项（供 sim_rig.py 调用）。

    标定项只动剖面特性，不动动量平衡：
      Cl(Re) = Cl_table · (Re/re_ref)^cl_exp
      Cd(Re) = Cd_table · k_cd · (Re/re_ref)^cd_exp
    k_cd 是「参考极曲线与实际桨叶剖面的阻力水平差」（换翼型/表面粗糙度的量级），
    cl_exp / cd_exp 是低雷诺数端的幂律修正。默认 (0, 1, 0) 即退回名义/实测原表。
    """
    omega = rpm * 2.0 * math.pi / 60.0
    r0, r1 = root_cut * R, tip_cut * R
    rs = []
    for i in range(stations):
        t = 0.5 * (1.0 - math.cos(math.pi * (i + 0.5) / stations))
        rs.append(r0 + (r1 - r0) * t)

    def scaled(alpha_deg: float, re: float) -> tuple:
        cl, cd = _polar(alpha_deg, polar)
        if re > 0 and re_ref > 0:
            f = re / re_ref
            cl *= f ** cl_exp
            cd *= k_cd * f ** cd_exp
        else:
            cd *= k_cd
        return cl, cd

    thrust = torque = 0.0
    re_acc = re_w = 0.0
    for idx, r in enumerate(rs):
        if idx == 0:
            dr = 0.5 * (rs[1] - rs[0])
        elif idx == stations - 1:
            dr = 0.5 * (rs[-1] - rs[-2])
        else:
            dr = 0.5 * (rs[idx + 1] - rs[idx - 1])
        c_over_R, beta_deg = interp(geom, r / R)
        chord = c_over_R * R
        beta = math.radians(beta_deg)
        om_r = omega * r

        def bal(v: float) -> float:
            if v <= 1e-9:
                return 1.0
            phi = math.atan2(v, om_r)
            F = _prandtl(r, R, phi, blades)
            w = math.hypot(om_r, v)
            re = rho * w * chord / mu
            cl, _ = scaled(math.degrees(beta - phi), re)
            dt_be = 0.5 * rho * w * w * blades * chord * cl * dr
            dt_mom = 4.0 * math.pi * rho * r * v * v * F * dr
            return dt_be - dt_mom

        lo, hi = 0.0, 0.5
        f_hi = bal(hi)
        guard = 0
        while f_hi > 0 and guard < 20 and hi < 60.0:
            hi = min(hi * 1.6, 60.0)
            f_hi = bal(hi)
            guard += 1
        if f_hi > 0:
            lo = hi
        for _ in range(50):
            mid = 0.5 * (lo + hi)
            if bal(mid) > 0:
                lo = mid
            else:
                hi = mid
        v = 0.5 * (lo + hi)
        phi = math.atan2(v, om_r)
        w = math.hypot(om_r, v)
        re = rho * w * chord / mu
        cl, cd = scaled(math.degrees(beta - phi), re)
        thrust += 0.5 * rho * w * w * blades * chord * cl * dr
        torque += 0.5 * rho * w * w * blades * chord * (cd * math.cos(phi)
                                                        + cl * math.sin(phi)) * r * dr
        re_acc += re * dr
        re_w += dr

    n = rpm / 60.0
    p_shaft = omega * torque
    a_disk = math.pi * R * R
    p_ideal = thrust ** 1.5 / math.sqrt(2.0 * rho * a_disk) if thrust > 0 else 0.0
    return {"thrust_n": thrust, "torque_nm": torque, "p_shaft_w": p_shaft,
            "ct": thrust / (rho * n * n * (2 * R) ** 4) if n > 0 else 0.0,
            "cp": p_shaft / (rho * n ** 3 * (2 * R) ** 5) if n > 0 else 0.0,
            "fm": (p_ideal / p_shaft) if p_shaft > 0 else 0.0,
            "p_ideal_w": p_ideal, "re_mean": re_acc / max(re_w, 1e-9)}


def measured_static(rpm: float, R: float, static_table: list) -> dict:
    """由实测 CT/CP 还原推力/功率：T=CT·ρn²D⁴，P=CP·ρn³D⁵。"""
    ct, cp = interp(static_table, rpm)
    n = rpm / 60.0
    D = 2.0 * R
    t = ct * RHO * n * n * D ** 4
    p = cp * RHO * n ** 3 * D ** 5
    p_ideal = t ** 1.5 / math.sqrt(2.0 * RHO * math.pi * R * R) if t > 0 else 0.0
    return {"ct": ct, "cp": cp, "thrust_n": t, "p_shaft_w": p,
            "fm": (p_ideal / p) if p > 0 else 0.0, "p_ideal_w": p_ideal}


def hover_power_augmented(thrust_n: float, radius_m: float, rotors: int,
                          fm: float, avionics_w: float = 0.0) -> dict:
    """动量理论 + 给定优度：从「要托起多少牛」直接反推电功率需求。

    P_ideal = T·v_h（单旋翼），v_h = sqrt(T/(2ρA))；P_shaft = P_ideal/FM。
    """
    a = math.pi * radius_m * radius_m
    t_each = thrust_n / max(rotors, 1)
    v_h = math.sqrt(t_each / (2.0 * RHO * a)) if t_each > 0 else 0.0
    p_ideal = thrust_n * v_h
    p_shaft = p_ideal / max(fm, 1e-3)
    return {"v_h_mps": v_h, "p_ideal_w": p_ideal, "p_shaft_w": p_shaft,
            "p_per_rotor_w": p_shaft / max(rotors, 1) + avionics_w / max(rotors, 1)}


def plenum_leak_power(weight_n: float, area_m2: float, gap_m: float,
                      perimeter_m: float, cd: float = 0.61) -> dict:
    """气垫（地面效应）悬停泄漏功率：Δp·Q 的一阶估算，用来给「不可实现」找现实替代。"""
    dp = weight_n / max(area_m2, 1e-6)
    v = cd * math.sqrt(2.0 * dp / RHO)
    q = v * (gap_m * perimeter_m)
    return {"dp_pa": dp, "jet_v_mps": v, "q_m3s": q, "p_w": dp * q}


# ----------------------------------------------------------------- 结构 / 传动
def bolt_metrics(d_mm: float, pitch_mm: float, prop_class: str,
                 nut_factor: float = 0.20, preload_ratio: float = 0.85) -> dict:
    """ISO 898-1 应力面积 → 保证载荷 → 目标预紧 → 拧紧扭矩（T=K·F·d）。"""
    sp = PROOF_STRESS_MPA[prop_class]
    as_nom = math.pi / 4.0 * (d_mm - 0.9382 * pitch_mm) ** 2
    fp_n = as_nom * sp
    fm_n = preload_ratio * fp_n
    t_nm = nut_factor * fm_n * (d_mm / 1000.0)
    return {"as_mm2": as_nom, "sp_mpa": sp, "fp_kn": fp_n / 1000.0,
            "fm_kn": fm_n / 1000.0, "torque_nm": t_nm,
            "clamp_mpa": fm_n / as_nom}


def bearing_l10h(c_kn: float, p_n: float, rpm: float, p_exp: float = 3.0) -> dict:
    """基本额定寿命 L10 = (C/P)^p·10^6 转 → 小时。"""
    c_n = c_kn * 1000.0
    rev = (c_n / max(p_n, 1e-9)) ** p_exp * 1e6
    return {"l10_rev": rev, "l10h": rev / (60.0 * max(rpm, 1e-9)),
            "util": p_n / c_n}


def spring_rate(d_mm: float, mean_d_mm: float | None, active_coils: float,
                g_pa: float = 79.3e9, od_mm: float | None = None) -> dict:
    """圆柱压缩弹簧刚度 k = G·d⁴/(8·D³·Na)。D 取中径；给外径时 D = OD − d。"""
    if mean_d_mm is None:
        if od_mm is None:
            raise ValueError("需要 mean_d_mm 或 od_mm")
        mean_d_mm = od_mm - d_mm
    d, D = d_mm / 1000.0, mean_d_mm / 1000.0
    k = g_pa * d ** 4 / (8.0 * D ** 3 * active_coils)
    return {"k_n_per_mm": k / 1000.0, "index": mean_d_mm / d_mm,
            "mean_d_mm": mean_d_mm}


def leadscrew_torque(load_n: float, lead_m: float, d_mean_m: float,
                     mu: float = 0.15) -> dict:
    """梯形丝杠举升扭矩：η = tanλ/tan(λ+φ)，T = F·l/(2πη)。"""
    lam = math.atan(lead_m / (math.pi * d_mean_m))
    phi = math.atan(mu)
    eta = math.tan(lam) / math.tan(lam + phi)
    t = load_n * lead_m / (2.0 * math.pi * max(eta, 1e-6))
    return {"lead_angle_deg": math.degrees(lam), "eff": eta, "torque_nm": t}