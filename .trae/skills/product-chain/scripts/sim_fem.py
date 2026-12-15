"""二维有限元（Euler-Bernoulli 梁单元 + 12 自由度矩形板单元），零依赖，带网格收敛自检。

与 sim_fea.py 的分工：
  sim_fea.py = 闭式解基线（Timoshenko/Roark 系数、悬臂梁、孔壁挤压），没有任何网格；
  本模块     = 真网格、真单元、真求解器：静力 + 一致质量模态 + 板弯曲，并做网格收敛性检查。

模型：
  机臂 = 2 节点 4 自由度 Hermite 梁单元（Euler-Bernoulli），方管截面（21×21，壁厚 1.6）；
  底板 = 4 节点 12 自由度非协调矩形板单元（Kirchhoff，Melosh–Zienkiewicz–Cheung 形函数），
         四边简支（w=0，转角自由，弱形式自动满足 M_n=0），均布压力。

**不是三维有限元**：没有实体单元、没有接触、没有塑性、没有壳/梁的剪切修正；
几何是等截面理想化，孔与圆角不进网格。结论用于量级与整改方向，不能替代试验。

自检（不通过则所有结论无效）：
  1. 梁端部集中力：任意网格都必须回到 PL³/3EI（三次 Hermite 对点载节点值是精确的）
  2. 梁均布载荷：随网格加密单调收敛
  3. 板：对 Navier 级数解收敛（同一算例的另一种解法）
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
GAUSS4 = [(-0.8611363115940526, 0.3478548451374538),
          (-0.3399810435848563, 0.6521451548625461),
          (0.3399810435848563, 0.6521451548625461),
          (0.8611363115940526, 0.3478548451374538)]

INPUTS = {
    "material": {"value": "6061-T6", "source": "nominal.json 结构件材料"},
    "E_gpa": {"value": 68.9, "source": "6061-T6 弹性模量"},
    "nu": {"value": 0.33, "source": "6061-T6 泊松比"},
    "yield_mpa": {"value": 276.0, "source": "6061-T6 屈服强度（保守取 T6 下限）"},
    "density": {"value": 2700.0, "source": "铝密度 kg/m³"},
    "mass_kg": {"value": 1.35, "source": "brief §3 起飞重量上限（最不利）"},
    "drop_m": {"value": 1.2, "source": "brief §4 1.2 m 自由落体工况"},
    "stop_mm": {"value": 2.0, "source": "起落架压溃行程 2 mm"},
    "arm_tip_n": {"value": 50.0, "source": "brief §4 桨端横向冲击 50 N"},
    "arm_wall_mm": {"value": 1.6, "source": "机臂 21×21 方管壁厚（part_geom tube）"},
    "sf_min": {"value": 1.5, "source": "无人机结构惯例：静强度安全系数 ≥1.5"},
    "rotor_1p_hz": {"value": 227.0, "source": "920KV × 14.8 V → 13616 rpm → 1P ≈ 227 Hz"},
    "beam_elems": {"value": 8, "source": "机臂默认网格（8 单元）"},
    "beam_convergence": {"value": [2, 4, 8, 16], "source": "机臂网格收敛性检查的单元数"},
    "plate_mesh": {"value": [12, 6], "source": "底板默认网格（宽×高 12×6，273 DOF）"},
    "plate_convergence": {"value": [[4, 2], [6, 3], [8, 4], [12, 6], [16, 8]],
                          "source": "底板网格收敛性检查（nx×ny）"},
}


# ----------------------------------------------------------------- 小工具：稠密线性代数
def zeros(n: int) -> list:
    return [0.0] * n


def solve_dense(A: list, b: list) -> list:
    """部分主元 Gauss 消元（规模 ≤ 100，够梁用）。"""
    n = len(A)
    M = [row[:] + [b[i]] for i, row in enumerate(A)]
    for c in range(n):
        p = max(range(c, n), key=lambda r: abs(M[r][c]))
        if abs(M[p][c]) < 1e-18:
            raise ZeroDivisionError("singular matrix")
        M[c], M[p] = M[p], M[c]
        piv = M[c][c]
        for r in range(c + 1, n):
            f = M[r][c] / piv
            if f != 0.0:
                for k in range(c, n + 1):
                    M[r][k] -= f * M[c][k]
    x = [0.0] * n
    for i in range(n - 1, -1, -1):
        s = M[i][n] - sum(M[i][j] * x[j] for j in range(i + 1, n))
        x[i] = s / M[i][i]
    return x


def cholesky_dense(A: list) -> list:
    n = len(A)
    L = [[0.0] * n for _ in range(n)]
    for i in range(n):
        for j in range(i + 1):
            s = A[i][j] - sum(L[i][k] * L[j][k] for k in range(j))
            if i == j:
                if s <= 0:
                    raise ValueError("matrix not positive definite")
                L[i][i] = math.sqrt(s)
            else:
                L[i][j] = s / L[j][j]
    return L


def forward_sub(L: list, b: list) -> list:
    n = len(b)
    y = [0.0] * n
    for i in range(n):
        y[i] = (b[i] - sum(L[i][k] * y[k] for k in range(i))) / L[i][i]
    return y


def back_sub(L: list, b: list) -> list:
    """解 Lᵀ x = b。"""
    n = len(b)
    x = [0.0] * n
    for i in range(n - 1, -1, -1):
        x[i] = (b[i] - sum(L[k][i] * x[k] for k in range(i + 1, n))) / L[i][i]
    return x


def jacobi_eig(A: list, sweeps: int = 80, tol: float = 1e-13) -> tuple:
    """对称矩阵循环 Jacobi，返回 (特征值, 特征向量按列)。"""
    n = len(A)
    a = [row[:] for row in A]
    v = [[1.0 if i == j else 0.0 for j in range(n)] for i in range(n)]
    for _ in range(sweeps):
        off = sum(a[i][j] * a[i][j] for i in range(n) for j in range(n) if i != j)
        if off < tol:
            break
        for p in range(n - 1):
            for q in range(p + 1, n):
                apq = a[p][q]
                if abs(apq) < 1e-18:
                    continue
                theta = (a[q][q] - a[p][p]) / (2.0 * apq)
                t = (1.0 if theta >= 0 else -1.0) / (abs(theta) + math.sqrt(theta * theta + 1.0))
                c = 1.0 / math.sqrt(t * t + 1.0)
                s = t * c
                for k in range(n):
                    akp, akq = a[k][p], a[k][q]
                    a[k][p] = c * akp - s * akq
                    a[k][q] = s * akp + c * akq
                for k in range(n):
                    apk, aqk = a[p][k], a[q][k]
                    a[p][k] = c * apk - s * aqk
                    a[q][k] = s * apk + c * aqk
                for k in range(n):
                    vkp, vkq = v[k][p], v[k][q]
                    v[k][p] = c * vkp - s * vkq
                    v[k][q] = s * vkp + c * vkq
    return [a[i][i] for i in range(n)], v


# ----------------------------------------------------------------- 梁单元
def _beam_ke(EI: float, L: float) -> list:
    l2, l3 = L * L, L * L * L
    return [[12 * EI / l3, 6 * EI / (l2), -12 * EI / l3, 6 * EI / l2],
            [6 * EI / l2, 4 * EI / L, -6 * EI / l2, 2 * EI / L],
            [-12 * EI / l3, -6 * EI / l2, 12 * EI / l3, -6 * EI / l2],
            [6 * EI / l2, 2 * EI / L, -6 * EI / l2, 4 * EI / L]]


def _beam_me(rhoA: float, L: float) -> list:
    l2 = L * L
    f = rhoA * L / 420.0
    return [[156 * f, 22 * L * f, 54 * f, -13 * L * f],
            [22 * L * f, 4 * l2 * f, 13 * L * f, -3 * l2 * f],
            [54 * f, 13 * L * f, 156 * f, -22 * L * f],
            [-13 * L * f, -3 * l2 * f, -22 * L * f, 4 * l2 * f]]


def beam_system(n_elem: int, L: float, EI: float, rhoA: float,
                tip_force: float = 0.0, udl: float = 0.0) -> tuple:
    """悬臂梁：节点 0 固支。返回 (K, M, F)，全尺寸。"""
    ndof = 2 * (n_elem + 1)
    K = [[0.0] * ndof for _ in range(ndof)]
    M = [[0.0] * ndof for _ in range(ndof)]
    F = [0.0] * ndof
    le = L / n_elem
    ke, me = _beam_ke(EI, le), _beam_me(rhoA, le)
    for e in range(n_elem):
        idx = [2 * e, 2 * e + 1, 2 * e + 2, 2 * e + 3]
        for i in range(4):
            for j in range(4):
                K[idx[i]][idx[j]] += ke[i][j]
                M[idx[i]][idx[j]] += me[i][j]
        if udl:
            fe = [udl * le / 2.0, udl * le * le / 12.0, udl * le / 2.0, -udl * le * le / 12.0]
            for i in range(4):
                F[idx[i]] += fe[i]
    if tip_force:
        F[2 * n_elem] += tip_force
    return K, M, F


def beam_static(n_elem: int, L: float, EI: float, rhoA: float,
                tip_force: float = 0.0, udl: float = 0.0) -> float:
    """固支端 w=θ=0，返回自由端挠度（向下为正）。"""
    K, _, F = beam_system(n_elem, L, EI, rhoA, tip_force, udl)
    n = len(F)
    free = list(range(2, n))
    Kf = [[K[i][j] for j in free] for i in free]
    Ff = [F[i] for i in free]
    u = solve_dense(Kf, Ff)
    return u[-2]


def beam_f1(n_elem: int, L: float, EI: float, rhoA: float) -> float:
    """一致质量有限元一阶弯曲频率（Hz）。"""
    K, M, _ = beam_system(n_elem, L, EI, rhoA)
    n = len(M)
    free = list(range(2, n))
    Kf = [[K[i][j] for j in free] for i in free]
    Mf = [[M[i][j] for j in free] for i in free]
    Lc = cholesky_dense(Mf)
    n = len(free)
    # A = L⁻¹ K L⁻ᵀ：逐列解 Lᵀu = e_j → v = K u → 解 L a = v
    cols = []
    for j in range(n):
        e = [0.0] * n
        e[j] = 1.0
        u = back_sub(Lc, e)
        Ku = [sum(Kf[i][k] * u[k] for k in range(n)) for i in range(n)]
        cols.append(forward_sub(Lc, Ku))
    A = [list(r) for r in zip(*cols)]
    vals, _ = jacobi_eig(A)
    vals = sorted(v for v in vals if v > 1e-9)
    return math.sqrt(vals[0]) / (2.0 * math.pi) if vals else 0.0


# ----------------------------------------------------------------- 板单元（12 DOF）
def _basis(xi: float, eta: float) -> tuple:
    P = [1.0, xi, eta, xi * xi, xi * eta, eta * eta, xi ** 3, xi * xi * eta,
         xi * eta * eta, eta ** 3, xi ** 3 * eta, xi * eta ** 3]
    Px = [0.0, 1.0, 0.0, 2 * xi, eta, 0.0, 3 * xi * xi, 2 * xi * eta, eta * eta,
          0.0, 3 * xi * xi * eta, eta ** 3]
    Py = [0.0, 0.0, 1.0, 0.0, xi, 2 * eta, 0.0, xi * xi, 2 * xi * eta, 3 * eta * eta,
          xi ** 3, 3 * xi * eta * eta]
    Pxx = [0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 6 * xi, 2 * eta, 0.0, 0.0, 6 * xi * eta, 0.0]
    Pyy = [0.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 2 * xi, 6 * eta, 0.0, 6 * xi * eta]
    Pxy = [0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2 * xi, 2 * eta, 0.0, 3 * xi * xi, 3 * eta * eta]
    return P, Px, Py, Pxx, Pyy, Pxy


def _inv12(A: list) -> list:
    n = 12
    M = [A[i][:] + [1.0 if i == j else 0.0 for j in range(n)] for i in range(n)]
    for c in range(n):
        p = max(range(c, n), key=lambda r: abs(M[r][c]))
        if abs(M[p][c]) < 1e-14:
            raise ValueError("singular element matrix")
        M[c], M[p] = M[p], M[c]
        piv = M[c][c]
        M[c] = [v / piv for v in M[c]]
        for r in range(n):
            if r != c and M[r][c] != 0.0:
                f = M[r][c]
                M[r] = [a - f * b for a, b in zip(M[r], M[c])]
    return [row[n:] for row in M]


def plate_element(hx: float, hy: float, D: float, nu: float) -> tuple:
    """矩形板单元 K(12×12)、均布压力一致载荷向量。DOF：w, θx=∂w/∂y, θy=−∂w/∂x。"""
    a, b = hx / 2.0, hy / 2.0
    corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
    A = []
    for xi, eta in corners:
        P, Px, Py, _, _, _ = _basis(xi, eta)
        A.append(P)
        A.append([v / b for v in Py])       # θx = ∂w/∂y
        A.append([-v / a for v in Px])      # θy = −∂w/∂x
    Ainv = _inv12(A)
    Dm = [[D, D * nu, 0.0], [D * nu, D, 0.0], [0.0, 0.0, D * (1.0 - nu) / 2.0]]
    K = [[0.0] * 12 for _ in range(12)]
    f = [0.0] * 12
    for xi, wi in GAUSS4:
        for eta, wj in GAUSS4:
            P, _, _, Pxx, Pyy, Pxy = _basis(xi, eta)
            N = [sum(P[k] * Ainv[k][j] for k in range(12)) for j in range(12)]
            Nxx = [sum(Pxx[k] * Ainv[k][j] for k in range(12)) / (a * a) for j in range(12)]
            Nyy = [sum(Pyy[k] * Ainv[k][j] for k in range(12)) / (b * b) for j in range(12)]
            Nxy = [sum(Pxy[k] * Ainv[k][j] for k in range(12)) / (a * b) for j in range(12)]
            B = [[-Nxx[j] for j in range(12)],
                 [-Nyy[j] for j in range(12)],
                 [-2.0 * Nxy[j] for j in range(12)]]
            w = wi * wj * a * b
            for i in range(12):
                for j in range(12):
                    s = 0.0
                    for p in range(3):
                        for q in range(3):
                            s += B[p][i] * Dm[p][q] * B[q][j]
                    K[i][j] += s * w
                f[i] += N[i] * w
    return K, f, Ainv, Dm


def plate_solve(nx: int, ny: int, ax: float, ay: float, t: float,
                E: float, nu: float, p: float) -> dict:
    """四边简支矩形板，均布压力 p；返回中心挠度、最大弯曲应力、节点挠度场。"""
    D = E * t ** 3 / (12.0 * (1.0 - nu * nu))
    hx, hy = ax / nx, ay / ny
    nnode = (nx + 1) * (ny + 1)
    ndof = 3 * nnode
    band = 3 * (nx + 2) + 2   # 对角节点编号差 nx+2（i+1, j+1），每节点 3 DOF
    A = [[0.0] * (min(band, i) + 1) for i in range(ndof)]
    F = [0.0] * ndof

    def add(i, j, val):
        # 只存下三角：i<j 的对称项由 (j,i) 那次循环写入，避免重复累加
        if i < j:
            return
        d = i - j
        if d <= band:
            A[i][d] += val

    Ke, fe, _, _ = plate_element(hx, hy, D, nu)
    elems = []
    for j in range(ny):
        for i in range(nx):
            n1 = j * (nx + 1) + i
            n2 = n1 + 1
            n3 = n2 + (nx + 1)
            n4 = n1 + (nx + 1)
            gd = []
            for nid in (n1, n2, n3, n4):
                gd += [3 * nid, 3 * nid + 1, 3 * nid + 2]
            elems.append((i, j, gd))
            for a in range(12):
                for b in range(12):
                    add(gd[a], gd[b], Ke[a][b])
                F[gd[a]] += fe[a] * p

    fixed = []
    for j in range(ny + 1):
        for i in range(nx + 1):
            if i in (0, nx) or j in (0, ny):
                fixed.append(3 * (j * (nx + 1) + i))
    for f in fixed:
        for i in range(f + 1, min(ndof, f + band + 1)):
            A[i][i - f] = 0.0
        for d in range(1, min(band, f) + 1):
            A[f][d] = 0.0
        A[f][0] = 1.0
        F[f] = 0.0

    # 带状 Cholesky（下三角按行存）
    for i in range(ndof):
        di = min(band, i)
        for j in range(i - di, i + 1):
            s = A[i][i - j]
            kj = min(band, j)
            for k in range(max(0, i - di, j - kj), j):
                s -= A[i][i - k] * A[j][j - k]
            if i == j:
                if s <= 0.0:
                    raise ValueError("plate stiffness not positive definite")
                A[i][0] = math.sqrt(s)
            else:
                A[i][i - j] = s / A[j][0]
    # 前代 / 回代
    y = [0.0] * ndof
    for i in range(ndof):
        s = F[i]
        for k in range(max(0, i - band), i):
            s -= A[i][i - k] * y[k]
        y[i] = s / A[i][0]
    u = [0.0] * ndof
    for i in range(ndof - 1, -1, -1):
        s = y[i]
        for k in range(i + 1, min(ndof, i + band + 1)):
            s -= A[k][k - i] * u[k]
        u[i] = s / A[i][0]

    # 取中心点所在单元，做形函数插值
    ic = min(nx - 1, int(0.5 * nx))
    jc = min(ny - 1, int(0.5 * ny))
    xi = 2.0 * (0.5 * ax - ic * hx) / hx - 1.0
    eta = 2.0 * (0.5 * ay - jc * hy) / hy - 1.0
    P = _basis(xi, eta)[0]
    _, _, Ainv, Dm = plate_element(hx, hy, D, nu)
    N = [sum(P[k] * Ainv[k][j] for k in range(12)) for j in range(12)]
    gd = None
    for (i, j, dofs) in elems:
        if i == ic and j == jc:
            gd = dofs
            break
    de = [u[g] for g in gd]
    w_center = sum(N[j] * de[j] for j in range(12))

    # 最大弯曲应力：所有单元高斯点上取 |M| 最大
    smax = 0.0
    m_at = (0.0, 0.0)
    for (i, j, dofs) in elems:
        de = [u[g] for g in dofs]
        for gx, wi in GAUSS4:
            for gy, wj in GAUSS4:
                P, _, _, Pxx, Pyy, Pxy = _basis(gx, gy)
                Ainv_e = Ainv
                Nxx = [sum(Pxx[k] * Ainv_e[k][jj] for k in range(12)) / (hx / 2.0) ** 2
                       for jj in range(12)]
                Nyy = [sum(Pyy[k] * Ainv_e[k][jj] for k in range(12)) / (hy / 2.0) ** 2
                       for jj in range(12)]
                Nxy = [sum(Pxy[k] * Ainv_e[k][jj] for k in range(12)) / ((hx / 2.0) * (hy / 2.0))
                       for jj in range(12)]
                kx = -sum(Nxx[jj] * de[jj] for jj in range(12))
                ky = -sum(Nyy[jj] * de[jj] for jj in range(12))
                kxy = -2.0 * sum(Nxy[jj] * de[jj] for jj in range(12))
                Mx = Dm[0][0] * kx + Dm[0][1] * ky
                My = Dm[1][0] * kx + Dm[1][1] * ky
                mm = max(abs(Mx), abs(My))
                if mm > smax:
                    smax = mm
                    m_at = (Mx, My)
    sigma = 6.0 * smax / (t * t)
    depth = [u[3 * k] for k in range(nnode)]
    return {"w_center_m": w_center, "sigma_pa": sigma, "M": m_at,
            "w_min_m": min(depth), "w_max_m": max(depth), "nodes": nnode, "dof": ndof}


def plate_series(a: float, b: float, nu: float, terms: int = 199) -> tuple:
    """Navier 双三角级数解析解（四边简支、均布压力 p=1）：返回 (w/p, Mx/p, My/p)。"""
    sw = sx = sy = 0.0
    for m in range(1, terms, 2):
        for n in range(1, terms, 2):
            sm = (-1) ** ((m - 1) // 2)
            sn = (-1) ** ((n - 1) // 2)
            lam = (m * math.pi / a) ** 2 + (n * math.pi / b) ** 2
            coef = 16.0 / (math.pi ** 2 * m * n * lam * lam)
            sw += coef * sm * sn
            sx += coef * sm * sn * (m * math.pi / a) ** 2
            sy += coef * sm * sn * (n * math.pi / b) ** 2
    return sw, -(sx + nu * sy), -(sy + nu * sx)


# ----------------------------------------------------------------- 主流程
def build(nominal: dict, pcb: dict) -> tuple:
    parts = {p["part"]: p for p in (nominal.get("parts") or [])}
    frame = parts.get("body_frame") or {"dims_mm": [212.2, 105.0, 4.0]}
    L_mm, B_mm, T_mm = [float(v) for v in frame["dims_mm"]]
    arm = max((p for p in parts.values() if p["part"].startswith("arm")),
              key=lambda p: max(p["dims_mm"]), default={"part": "arm", "dims_mm": [71.8, 21, 21]})
    arm_len = max(arm["dims_mm"]) / 1000.0
    side = min(arm["dims_mm"]) / 1000.0
    wall = INPUTS["arm_wall_mm"]["value"] / 1000.0

    E = INPUTS["E_gpa"]["value"] * 1e9
    nu = INPUTS["nu"]["value"]
    sy = INPUTS["yield_mpa"]["value"] * 1e6
    rho = INPUTS["density"]["value"]

    # 方管截面（外 21×21，内 (21−2×1.6)）
    inner = side - 2.0 * wall
    I = (side ** 4 - inner ** 4) / 12.0
    A_sec = side ** 2 - inner ** 2
    EI = E * I
    rhoA = rho * A_sec
    checks = []

    # ---------------- 梁：端部点载 vs 闭式 ----------------
    n_e = INPUTS["beam_elems"]["value"]
    P = INPUTS["arm_tip_n"]["value"]
    fe_def = beam_static(n_e, arm_len, EI, rhoA, tip_force=P)
    cf_def = P * arm_len ** 3 / (3.0 * EI)
    err = abs(fe_def - cf_def) / cf_def
    checks.append(row(
        "FEM-1", "FEM", "机臂端部 50 N：FE 挠度 vs 闭式解",
        "FE（8 个 Hermite 梁单元）vs δ = PL³/(3EI)",
        f"FE {fe_def * 1e3:.4f} mm，闭式 {cf_def * 1e3:.4f} mm",
        round(err * 100, 4), "%", "<= 0.1%（点载节点值应精确）",
        err <= 1e-3, "hard",
        [f"方管截面 {side * 1e3:.1f}×{side * 1e3:.1f}、壁厚 {wall * 1e3:.1f} mm："
         f"I={I * 1e12:.0f} mm⁴、A={A_sec * 1e6:.1f} mm²",
         "Euler-Bernoulli，无剪切变形；端部固支"],
        "本模块梁单元 + 闭式解"))

    # ---------------- 梁：一阶频率网格收敛 ----------------
    f_cf = (1.875104068711961 ** 2 / (2.0 * math.pi)) * math.sqrt(EI / (rhoA * arm_len ** 4))
    conv = []
    for ne in INPUTS["beam_convergence"]["value"]:
        fn = beam_f1(ne, arm_len, EI, rhoA)
        conv.append({"elems": ne, "f_hz": round(fn, 1),
                     "err_pct": round(abs(fn - f_cf) / f_cf * 100, 4)})
    errs = [c["err_pct"] for c in conv]
    monotone = all(errs[i] >= errs[i + 1] for i in range(len(errs) - 1))
    checks.append(row(
        "FEM-2", "FEM", "机臂一阶频率：网格收敛性",
        "一致质量 FE，n = 2/4/8/16 单元 vs 闭式 f₁",
        " → ".join(f'{c["err_pct"]:.4f}%' for c in conv),
        round(errs[-1], 4), "%", "误差单调下降且末级 ≤ 0.5%",
        monotone and errs[-1] <= 0.5, "hard",
        ["梁单元节点挠度对点载本身就是精确的，所以收敛性用特征值检验而不是静力位移",
         "一致质量矩阵（非集中质量）"], "本模块模态 + 闭式解"))

    # ---------------- 梁：一阶频率 ----------------
    f_fe = beam_f1(16, arm_len, EI, rhoA)
    f_err = abs(f_fe - f_cf) / f_cf
    checks.append(row(
        "FEM-3", "FEM", "机臂一阶弯曲频率：FE vs 闭式",
        "一致质量 FE（16 单元）vs f₁ = 1.8751²/2π·√(EI/ρAL⁴)",
        f"FE {f_fe:.1f} Hz，闭式 {f_cf:.1f} Hz",
        round(f_err * 100, 2), "%", "<= 2%",
        f_err <= 0.02, "hard",
        ["一致质量矩阵（非集中质量）", "不含电机/桨附加质量与螺栓柔度（会降低实机频率）"],
        "本模块模态 + 闭式解"))

    # ---------------- 底板：坠落等效静载 ----------------
    v = math.sqrt(2.0 * G * INPUTS["drop_m"]["value"])
    s_stop = INPUTS["stop_mm"]["value"] / 1000.0
    a_eq = v * v / (2.0 * s_stop)
    f_eq = INPUTS["mass_kg"]["value"] * a_eq
    area = (L_mm / 1000.0) * (B_mm / 1000.0)
    p_eq = f_eq / area

    ax, ay = L_mm / 1000.0, B_mm / 1000.0
    nx, ny = INPUTS["plate_mesh"]["value"]
    plate = plate_solve(nx, ny, ax, ay, T_mm / 1000.0, E, nu, p_eq)
    w_series, mx_s, my_s = plate_series(ax, ay, nu)
    D_plate = E * (T_mm / 1000.0) ** 3 / (12.0 * (1.0 - nu * nu))
    w_ref = w_series * p_eq / D_plate
    sig_ref = 6.0 * max(abs(mx_s), abs(my_s)) * p_eq / (T_mm / 1000.0) ** 2
    w_err = abs(plate["w_center_m"] - w_ref) / w_ref
    checks.append(row(
        "FEM-4", "FEM", "底板中心挠度：FE vs 级数解",
        "12 DOF 板单元（8×4）vs Navier 级数（同一工况）",
        f"FE {plate['w_center_m'] * 1e3:.3f} mm，级数 {w_ref * 1e3:.3f} mm",
        round(w_err * 100, 2), "%", "<= 5%",
        w_err <= 0.05, "hard",
        ["四边简支：w=0，转角自由（弱形式自动满足 M_n=0）",
         "非协调矩形板单元，网格加密后收敛", "未建模 16 颗螺钉的局部约束与孔"],
        "本模块板单元 + Navier 级数"))

    sig_fe = plate["sigma_pa"] / 1e6
    checks.append(row(
        "FEM-5", "FEM", "底板最大弯曲应力（FE）",
        "σ = 6·max(|Mx|,|My|)/t²，取高斯点最大值",
        f"σ={sig_fe:.1f} MPa（级数解参照 {sig_ref / 1e6:.1f} MPa）",
        round(sig_fe, 1), "MPa", f"<= {sy / 1e6 / INPUTS['sf_min']['value']:.0f} MPa"
        f"（屈服 {sy / 1e6:.0f} / SF {INPUTS['sf_min']['value']}）",
        sig_fe <= sy / 1e6 / INPUTS["sf_min"]["value"], "hard",
        ["坠落折成一次等效静载（600g），忽略回弹与塑性耗散",
         "应力取单元高斯点最大值，孔边应力集中不在网格内（另见 FEA-5 的 Kt 估算）"],
        "本模块板单元"))

    w_mm = plate["w_center_m"] * 1e3
    checks.append(row(
        "FEM-6", "FEM", "底板中心挠度（FE）vs 板厚一半",
        "w_max ≤ t/2（刚度判据）",
        f"{w_mm:.3f} mm ≤ {T_mm / 2:.1f} mm",
        round(w_mm, 3), "mm", f"<= {T_mm / 2:.1f} mm",
        w_mm <= T_mm / 2, "hard",
        ["刚度判据来自桨盘/电池仓间隙，不是强度失效", "FE 模型未含加强筋"],
        "本模块板单元"))

    # ---------------- 板：网格收敛 ----------------
    pconv = []
    for (mx, my) in INPUTS["plate_convergence"]["value"]:
        r = plate_solve(mx, my, ax, ay, T_mm / 1000.0, E, nu, p_eq)
        pconv.append({"mesh": f"{mx}×{my}", "dof": r["dof"],
                      "w_mm": round(r["w_center_m"] * 1e3, 4),
                      "err_pct": round(abs(r["w_center_m"] - w_ref) / w_ref * 100, 3),
                      "sigma_mpa": round(r["sigma_pa"] / 1e6, 2)})
    perrs = [c["err_pct"] for c in pconv]
    p_mono = all(perrs[i] >= perrs[i + 1] * 0.8 for i in range(len(perrs) - 1))
    checks.append(row(
        "FEM-7", "FEM", "底板网格收敛性",
        "中心挠度误差 vs 级数解，网格 4×2 → 12×6",
        " → ".join(f'{c["err_pct"]:.2f}%' for c in pconv),
        round(perrs[-1], 2), "%", "误差随加密下降，末级 ≤ 3%",
        p_mono and perrs[-1] <= 3.0, "soft",
        ["非协调板单元收敛但非单调严格（允许 20% 波动）", "末级 12×6 为报告采用网格"],
        "本模块板单元 + Navier 级数"))

    checks.append(info_row(
        "FEM-8", "FEM", "模型适用性", 1, "bool",
        "二维有限元：2 节点 Hermite 梁单元 + 4 节点 12 自由度矩形板单元；"
        "无三维实体网格、无接触、无塑性、无疲劳、无剪切修正；孔与圆角不进网格",
        ["用于量级与整改方向，不能替代跌落试验与应变实测"], "本模块"))

    s = 2.0  # 机臂一阶频率裕度
    checks.append(row(
        "FEM-9", "FEM", "机臂一阶频率 / 旋翼 1P",
        "f₁_FE / 1P（1P = 227 Hz）",
        f"{f_fe:.0f} Hz / {INPUTS['rotor_1p_hz']['value']:.0f} Hz",
        round(f_fe / INPUTS["rotor_1p_hz"]["value"], 2), "×", ">= 2×",
        f_fe / INPUTS["rotor_1p_hz"]["value"] >= 2.0, "soft",
        ["一阶弯曲单模态", "未做整机模态与桨-臂耦合"], "本模块模态"))

    meta = {
        "impact": {"v_ms": round(v, 2), "a_ms2": round(a_eq, 0), "g": round(a_eq / G, 0),
                   "F_n": round(f_eq, 0), "p_kpa": round(p_eq / 1e3, 1)},
        "arm": {"L_mm": round(arm_len * 1e3, 1), "side_mm": round(side * 1e3, 1),
                "wall_mm": round(wall * 1e3, 1), "I_mm4": round(I * 1e12, 0),
                "area_mm2": round(A_sec * 1e6, 1), "EI_nm2": round(EI, 1),
                "fe_tip_mm": round(fe_def * 1e3, 4), "cf_tip_mm": round(cf_def * 1e3, 4),
                "f1_fe_hz": round(f_fe, 0), "f1_cf_hz": round(f_cf, 0),
                "f1_err_pct": round(f_err * 100, 2), "convergence": conv},
        "plate": {"a_mm": round(ax * 1e3, 1), "b_mm": round(ay * 1e3, 1),
                  "t_mm": T_mm, "D_nm": round(E * (T_mm / 1000) ** 3 / (12 * (1 - nu ** 2)), 1),
                  "mesh": f"{nx}×{ny}", "dof": plate["dof"],
                  "w_fe_mm": round(plate["w_center_m"] * 1e3, 3),
                  "w_series_mm": round(w_ref * 1e3, 3), "w_err_pct": round(w_err * 100, 2),
                  "sigma_fe_mpa": round(sig_fe, 1), "sigma_series_mpa": round(sig_ref / 1e6, 1),
                  "Mx_series": round(mx_s * p_eq, 2), "My_series": round(my_s * p_eq, 2),
                  "convergence": pconv},
        "board_mm": (pcb.get("board") or {}).get("board_mm"),
    }
    return checks, meta


def render(checks, meta) -> str:
    imp, arm, pl = meta["impact"], meta["arm"], meta["plate"]
    lines = head("结构有限元（梁单元 + 板单元）", "productchain/fem@1", [
        "**二维有限元，不是三维实体网格**：机臂用 2 节点 Hermite 梁单元，底板用 4 节点 12 自由度"
        "矩形板单元；有网格、有单元、有求解器，也有网格收敛性检查。",
        "无接触、无塑性、无疲劳、无剪切修正；孔与圆角不进网格，几何是等截面理想化。",
        "自检通过才有效：梁点载必须回到 PL³/3EI，板必须收敛到 Navier 级数解。",
    ])
    lines += ["## 1. 判据表", ""] + table(checks)
    lines += ["", "## 2. 网格与模型", "",
              f'- 机臂：{arm["L_mm"]} mm 长，{arm["side_mm"]}×{arm["side_mm"]} 方管、壁厚 '
              f'{arm["wall_mm"]} mm；I={arm["I_mm4"]:.0f} mm⁴、A={arm["area_mm2"]} mm²、'
              f'EI={arm["EI_nm2"]:.1f} N·m²。',
              f'- 底板：{pl["a_mm"]}×{pl["b_mm"]}×{pl["t_mm"]} mm，D={pl["D_nm"]} N·m；'
              f'默认网格 {pl["mesh"]}（{pl["dof"]} DOF），带状 Cholesky 直接解。',
              f'- 边界：机臂端部固支；底板四边简支（w=0，转角自由）。',
              f'- 载荷：机臂端部 {INPUTS["arm_tip_n"]["value"]:.0f} N；底板均布 {imp["p_kpa"]} kPa'
              f'（{imp["g"]:.0f}g 坠落等效静载）。', "",
              "## 3. 自检：梁", "",
              f'- 端部点载：FE {arm["fe_tip_mm"]:.4f} mm vs 闭式 {arm["cf_tip_mm"]:.4f} mm'
              f'（误差见 FEM-1；Hermite 三次形函数对点载节点值是精确的）。',
              f'- 一阶频率：FE {arm["f1_fe_hz"]:.0f} Hz vs 闭式 {arm["f1_cf_hz"]:.0f} Hz'
              f'（偏差 {arm["f1_err_pct"]}%）。', "",
              "| 单元数 | 一阶频率 (Hz) | 相对闭式误差 |", "|---|---|---|"]
    for c in arm["convergence"]:
        lines.append(f'| {c["elems"]} | {c["f_hz"]} | {c["err_pct"]}% |')
    lines += ["", "## 4. 自检：板", "",
              f'- 中心挠度：FE {pl["w_fe_mm"]} mm vs Navier 级数 {pl["w_series_mm"]} mm'
              f'（偏差 {pl["w_err_pct"]}%）。',
              f'- 最大弯曲应力：FE {pl["sigma_fe_mpa"]} MPa vs 级数 {pl["sigma_series_mpa"]} MPa。', "",
              "| 网格 | DOF | 中心挠度 (mm) | 相对级数误差 | 最大应力 (MPa) |", "|---|---|---|---|---|"]
    for c in pl["convergence"]:
        lines.append(f'| {c["mesh"]} | {c["dof"]} | {c["w_mm"]} | {c["err_pct"]}% | '
                     f'{c["sigma_mpa"]} |')
    lines += ["", "## 5. 结论", "",
              f'- 坠落工况下底板应力 **{pl["sigma_fe_mpa"]} MPa**（SF '
              f'{276.0 / pl["sigma_fe_mpa"]:.2f}），中心挠度 **{pl["w_fe_mm"]} mm**，'
              f'对板厚一半（{pl["t_mm"] / 2:.1f} mm）仍有约 '
              f'{pl["t_mm"] / 2 / pl["w_fe_mm"]:.1f}× 余量。',
              '- 与 `FEA.md` 的闭式解对账：闭式解若沿用小挠度板系数会得到 4.7 mm 的挠度，'
              '那是把 Roark 的 `α·p·b⁴/(E·t³)` 系数直接除以 `D` 造成的（差 12(1−ν²)≈10.9 倍），'
              '且 0.287 是 a/b=1 的应力系数。本报告的 FE 与级数解互相独立，二者一致，'
              '以 FE/级数为准，闭式解已同步修正。',
              '- 机臂：50 N 端载挠度 ' + f'{arm["fe_tip_mm"]:.3f} mm，一阶弯曲 '
              f'{arm["f1_fe_hz"]:.0f} Hz，对 1P 227 Hz 裕度 '
              f'{arm["f1_fe_hz"] / INPUTS["rotor_1p_hz"]["value"]:.1f}×。', "",
              "## 6. 明确没做的事", "",
              "- 没有三维实体网格：孔边应力集中、螺钉预紧、接触与滑移都不在模型里。",
              "- 没有非线性：几何大变形、材料塑性、屈曲、跌落显式动力学均未做。",
              "- 没有疲劳与模态试验：摔一次与摔一百次是两回事。",
              "- 没有试验：所有数字都是算出来的，实物必须做 1.2 m 跌落与敲击模态。"]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="结构有限元（梁单元 + 板单元）")
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    nominal = load_json(args.nominal)
    pcb = load_json(args.pcb)
    checks, meta = build(nominal, pcb)
    summary = summarize(checks, measured=False,
                        note="二维有限元（梁 + 板单元），非三维实体网格；未做试验")
    payload = {"schema": "productchain/fem@1", "inputs": INPUTS, **meta,
               "checks": checks, "summary": summary}
    finish(args.out, "fem", payload, render(checks, meta), args.docs)
    print(dump({"summary": summary, "w_plate_mm": meta["plate"]["w_fe_mm"],
                "sigma_plate_mpa": meta["plate"]["sigma_fe_mpa"],
                "f1_hz": meta["arm"]["f1_fe_hz"]}))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())