"""零依赖「电路算子」：把 SPICE 里最常用的四类算子单独实现，不引第三方求解器。

为什么要有它：
  本机没有 ngspice，也不许为了一两个结论去装 200 MB 的仿真器。
  但「环路稳不稳」不该只靠一句话搪塞，于是把 SPICE 里真正被用到的那四类算子
  抽出来单独实现，每一类都带明确的适用边界：

  1. 直流工作点（dc_op）     —— 改进节点法（MNA）+ 高斯消元，线性电阻/独立源网络
  2. 复阻抗网络（z_*）        —— R/L/C 的复阻抗、串并联、分压
  3. 传递函数（TF）+ Bode     —— 升幂多项式表示，求值/相乘/扫频/穿越点/相位裕度/增益裕度
  4. 定步长瞬态（rk4）        —— 状态空间 RK4，含开关分段，用于非同步 buck 的纹波与稳态

边界（写进报告，别当通用 SPICE 用）：
  - 没有器件模型库（二极管只当恒压降、MOS 只当导通电阻）
  - 非线性只支持分段线性（开关 on/off 两段），不做牛顿迭代
  - 传递函数最高按 2 阶解析求极点；更高阶只做数值求值，不给根
  - 没有蒙特卡洛、没有温度扫描、没有噪声分析、没有收敛算法
  - 瞬态是定步长，不保证刚性系统稳定；本项目的 buck 开关周期远大于 LC 时间常数，够用
"""

from __future__ import annotations

import cmath
import math


# ---------------------------------------------------------------- 1. 直流工作点

def dc_op(n_nodes: int, elements: list) -> dict:
    """改进节点法求直流工作点。

    elements 每项是元组：
      ("R", n1, n2, R_ohm)      节点 0 是地
      ("V", n1, n2, V_volt)     理想电压源（n1 为正）
      ("I", n1, n2, I_amp)      电流源（从 n1 流向 n2，n1 流出为正）

    返回 {"v": [节点电压], "i": {元件序号: 支路电流}, "ok": bool, "note": str}
    实现是稠密高斯消元 + 部分主元，节点数 < 200 时足够。
    """
    vs = [(k, e) for k, e in enumerate(elements) if e[0] == "V"]
    n = n_nodes + len(vs)
    a = [[0.0] * (n + 1) for _ in range(n)]
    vidx = {k: n_nodes + j for j, (k, _e) in enumerate(vs)}

    def stamp(i, j, val):
        if i >= 0:
            a[i][j] += val

    for e in elements:
        kind = e[0]
        if kind == "R":
            _, p, q, r = e
            g = 1.0 / r
            if p > 0 and q > 0:
                a[p - 1][p - 1] += g
                a[q - 1][q - 1] += g
                a[p - 1][q - 1] -= g
                a[q - 1][p - 1] -= g
            elif p > 0:
                a[p - 1][p - 1] += g
            elif q > 0:
                a[q - 1][q - 1] += g
        elif kind == "I":
            _, p, q, i = e
            if p > 0:
                a[p - 1][n] -= i
            if q > 0:
                a[q - 1][n] += i
    for k, e in vs:
        _, p, q, v = e
        row = vidx[k]
        if p > 0:
            a[p - 1][row] += 1.0
            a[row][p - 1] += 1.0
        if q > 0:
            a[q - 1][row] -= 1.0
            a[row][q - 1] -= 1.0
        a[row][n] += v

    # 高斯消元（部分主元）
    for c in range(n):
        piv = max(range(c, n), key=lambda r: abs(a[r][c]))
        if abs(a[piv][c]) < 1e-18:
            return {"v": [], "i": {}, "ok": False,
                    "note": f"矩阵在列 {c} 奇异：节点悬空或电压源成环"}
        a[c], a[piv] = a[piv], a[c]
        pv = a[c][c]
        for j in range(c, n + 1):
            a[c][j] /= pv
        for r in range(n):
            if r != c and a[r][c] != 0.0:
                f = a[r][c]
                for j in range(c, n + 1):
                    a[r][j] -= f * a[c][j]

    v = [0.0] + [a[i][n] for i in range(n_nodes)]
    cur = {}
    for j, (k, _e) in enumerate(vs):
        cur[k] = a[n_nodes + j][n]
    return {"v": v, "i": cur, "ok": True, "note": ""}


# ---------------------------------------------------------------- 2. 复阻抗

def z_r(r: float) -> complex:
    return complex(r, 0.0)


def z_l(l_h: float, f: float) -> complex:
    return complex(0.0, 2.0 * math.pi * f * l_h)


def z_c(c_f: float, f: float) -> complex:
    if f <= 0.0:
        return complex(float("inf"), 0.0)
    return complex(0.0, -1.0 / (2.0 * math.pi * f * c_f))


def z_series(*zs: complex) -> complex:
    return sum(zs)


def z_parallel(*zs: complex) -> complex:
    if any(z == 0 for z in zs):
        return complex(0.0, 0.0)
    y = sum(1.0 / z for z in zs if abs(z) > 0)
    return 1.0 / y if abs(y) > 0 else complex(float("inf"), 0.0)


def z_divider(z_top: complex, z_bot: complex) -> complex:
    """下半臂取出的分压比（复数）。"""
    tot = z_top + z_bot
    return z_bot / tot if abs(tot) > 0 else complex(0.0, 0.0)


# ---------------------------------------------------------------- 3. 传递函数

def poly_mul(a: list, b: list) -> list:
    out = [0.0] * (len(a) + len(b) - 1)
    for i, x in enumerate(a):
        if x == 0.0:
            continue
        for j, y in enumerate(b):
            out[i + j] += x * y
    return out


def poly_add(a: list, b: list) -> list:
    n = max(len(a), len(b))
    out = [0.0] * n
    for i, x in enumerate(a):
        out[i] += x
    for i, y in enumerate(b):
        out[i] += y
    return out


def _poly_eval(coef: list, s: complex) -> complex:
    acc = 0j
    for c in reversed(coef):
        acc = acc * s + c
    return acc


class TF:
    """升幂多项式传递函数 H(s) = num(s) / den(s)。

    num/den 都是 s 的升幂系数列表，例如二阶低通
    H = 1 / (1 + s/(Q w0) + (s/w0)^2) → den = [1, 1/(Q w0), 1/w0^2]。
    """

    def __init__(self, num: list, den: list, name: str = ""):
        self.num = [float(x) for x in num]
        self.den = [float(x) for x in den]
        self.name = name

    def eval(self, s: complex) -> complex:
        d = _poly_eval(self.den, s)
        if abs(d) == 0:
            return complex(float("inf"), 0.0)
        return _poly_eval(self.num, s) / d

    def at(self, f: float) -> complex:
        return self.eval(complex(0.0, 2.0 * math.pi * f))

    def gain_db(self, f: float) -> float:
        m = abs(self.at(f))
        return 20.0 * math.log10(m) if m > 0 else -400.0

    def phase_deg(self, f: float) -> float:
        return math.degrees(cmath.phase(self.at(f)))

    def __mul__(self, other: "TF") -> "TF":
        return TF(poly_mul(self.num, other.num), poly_mul(self.den, other.den),
                  f"{self.name}·{other.name}" if self.name and other.name else "")

    def poles(self) -> list:
        return _roots(self.den)

    def zeros(self) -> list:
        return _roots(self.num)


def _roots(coef: list) -> list:
    """求根：只解析到 2 阶（把前导零剥掉）。更高阶返回空并说明不支持。"""
    c = list(coef)
    while len(c) > 1 and abs(c[-1]) < 1e-18:
        c.pop()
    if len(c) == 1:
        return []
    if len(c) == 2:
        return [complex(-c[0] / c[1], 0.0)]
    if len(c) == 3:
        a2, a1, a0 = c[2], c[1], c[0]
        disc = a1 * a1 - 4.0 * a2 * a0
        if disc >= 0:
            r = math.sqrt(disc)
            return [complex((-a1 + r) / (2 * a2), 0.0), complex((-a1 - r) / (2 * a2), 0.0)]
        r = math.sqrt(-disc)
        return [complex(-a1 / (2 * a2), r / (2 * a2)), complex(-a1 / (2 * a2), -r / (2 * a2))]
    return []


def bode(tf: TF, f_lo: float, f_hi: float, n: int = 400) -> list:
    """对数等间距扫频，返回 [(f, dB, deg)]。"""
    out = []
    if f_lo <= 0 or f_hi <= f_lo or n < 2:
        return out
    lr = math.log10(f_hi / f_lo)
    for i in range(n):
        f = 10.0 ** (math.log10(f_lo) + lr * i / (n - 1))
        out.append((f, tf.gain_db(f), tf.phase_deg(f)))
    return out


def crossover(tf: TF, f_lo: float, f_hi: float, n: int = 800) -> float:
    """|H| = 1（0 dB）的穿越频率；对数二分。找不到返回 0.0。"""
    prev_f, prev_g = None, None
    for i in range(n):
        f = 10.0 ** (math.log10(f_lo) + math.log10(f_hi / f_lo) * i / (n - 1))
        g = tf.gain_db(f)
        if prev_g is not None and (prev_g > 0.0) != (g > 0.0):
            a, b = prev_f, f
            for _ in range(80):
                m = math.sqrt(a * b)
                if (tf.gain_db(a) > 0.0) == (tf.gain_db(m) > 0.0):
                    a = m
                else:
                    b = m
            return math.sqrt(a * b)
        prev_f, prev_g = f, g
    return 0.0


def margins(tf: TF, f_lo: float, f_hi: float, n: int = 1200) -> dict:
    """穿越频率、相位裕度、-180° 频率与增益裕度。

    PM = 180° + ∠H(fc)，归一化到 (0°, 360°)
    GM = -20·log10|H(f180)|，f180 是相位首次落到 -180° 的频率；无交越则记 inf。
    """
    fc = crossover(tf, f_lo, f_hi, n)
    pm = None
    if fc > 0:
        pm = 180.0 + tf.phase_deg(fc)
        while pm <= 0.0:
            pm += 360.0
        while pm > 360.0:
            pm -= 360.0
    f180, gm_db = 0.0, float("inf")
    prev = None
    for i in range(n):
        f = 10.0 ** (math.log10(f_lo) + math.log10(f_hi / f_lo) * i / (n - 1))
        ph = tf.phase_deg(f)
        if prev is not None and prev[1] > -180.0 >= ph:
            a, b = prev[0], f
            for _ in range(80):
                m = math.sqrt(a * b)
                if tf.phase_deg(m) > -180.0:
                    a = m
                else:
                    b = m
            f180 = math.sqrt(a * b)
            gm_db = -tf.gain_db(f180)
            break
        prev = (f, ph)
    return {"fc_hz": fc, "pm_deg": pm, "f180_hz": f180, "gm_db": gm_db}


# ---------------------------------------------------------------- 4. 瞬态

def rk4(f, x: list, dt: float, n: int, hooks: dict | None = None) -> tuple:
    """定步长 RK4 推进 n 步。

    f(t, x) -> dx/dt；hooks = {"on_step": callable(t, x)} 用于记录波形。
    返回 (x, samples)；samples 每步一条，由 hooks 里的 "on_step" 决定内容。
    """
    samples = []
    t = 0.0
    for _ in range(n):
        k1 = f(t, x)
        x2 = [xi + 0.5 * dt * ki for xi, ki in zip(x, k1)]
        k2 = f(t + 0.5 * dt, x2)
        x3 = [xi + 0.5 * dt * ki for xi, ki in zip(x, k2)]
        k3 = f(t + 0.5 * dt, x3)
        x4 = [xi + dt * ki for xi, ki in zip(x, k3)]
        k4 = f(t + dt, x4)
        x = [xi + dt / 6.0 * (a + 2 * b + 2 * c + d)
             for xi, a, b, c, d in zip(x, k1, k2, k3, k4)]
        t += dt
        if hooks and hooks.get("on_step"):
            samples.append(hooks["on_step"](t, x))
    return x, samples


def buck_transient(vin: float, vout_target: float, i_load: float, l_h: float,
                   c_f: float, esr_ohm: float, f_sw: float, vd: float,
                   rds_on: float, cycles: int = 400, steps_per_cycle: int = 600) -> dict:
    """非同步 buck 的定步长瞬态：固定占空比、理想开关 + 恒压降二极管。

    状态 x = [iL, vC]；输出 v_o = (vC + ESR·iL) / (1 + ESR/R_load)。
    不做闭环（没有 COMP 与电流环），因此只用于**稳态纹波与峰值**的交叉验证，
    不能用来证明启动/负载跳变行为。

    默认 400 个开关周期（≈267 µs，约 7 个 R·C 时间常数），确保进入稳态；
    步长 1/600 周期，兼顾开关边沿与 LC 时间常数。
    """
    duty = (vout_target + vd) / (vin + vd)
    r_load = vout_target / i_load if i_load > 0 else 1e9
    period = 1.0 / f_sw
    dt = period / steps_per_cycle
    t_on = duty * period

    def v_out(x):
        return (x[1] + esr_ohm * x[0]) / (1.0 + esr_ohm / r_load)

    def deriv(t, x):
        i_l, _vc = x
        vo = v_out(x)
        v_sw = vin - i_l * rds_on if (t % period) < t_on else -vd - i_l * 0.02
        d_i = (v_sw - vo) / l_h
        i_c = i_l - vo / r_load
        d_v = i_c / c_f
        return [d_i, d_v]

    total = cycles * steps_per_cycle
    x = [i_load, vout_target]
    tail = []

    def hook(t, x):
        if t > (cycles * period - 3 * period):
            tail.append((t, x[0], v_out(x)))
        return None

    x, _ = rk4(deriv, x, dt, total, {"on_step": hook})
    if not tail:
        return {"ok": False, "note": "瞬态未取到稳态窗口"}
    il = [s[1] for s in tail]
    vo = [s[2] for s in tail]
    return {"ok": True, "duty": duty, "dt_s": dt,
            "ripple_v": max(vo) - min(vo), "v_mean": sum(vo) / len(vo),
            "ripple_i": max(il) - min(il), "i_peak": max(il), "i_valley": min(il)}
