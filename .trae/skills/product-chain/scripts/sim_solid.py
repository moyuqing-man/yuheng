"""三维实体有限元（8 节点六面体，PHASE 02 · D1·D2）。

与 sim_fem.py 的分工：
  sim_fem.py = 二维（Hermite 梁 + Kirchhoff 板），用来快速判断趋势；
  本模块     = 三维实体：真六面体网格、24 自由度单元、三维应力张量，
               机体板与机臂方管都在三维里离散，并做网格收敛与梁理论对照。

模型：
  - 8 节点三线性六面体（Hex8），2×2×2 Gauss 积分；
  - 各向同性线弹性（6061-T6：E=68.9 GPa、ν=0.33、ρ=2700 kg/m³、σy=276 MPa）；
  - 机臂：20.8×20.8×72 mm 方管，壁厚 1.6 mm（0.8 mm 网格，壁厚 2 层单元），
    根部全约束，桨端 50 N 横向冲击；
  - 机体板：212×105×4 mm，4 mm 面内网格、2 层厚度，四边简支，
    1.2 m 跌落等效静载与悬停推力均布压力；
  - 求解：Jacobi 预处理共轭梯度（COO + bincount 矩阵向量乘，零依赖）。

不是商业 FE：
  - 没有接触、塑性、疲劳、几何非线性；线弹性小变形；
  - 孔、圆角、螺纹不进网格；方管用「外 20.8 / 内 17.6」的规则网格近似 21×21×1.6；
  - 载荷是等效静载（跌落用能量法折算），不是显式动力学；
  - 网格收敛只做两档，不做 p 收敛或误差估计。
"""

from __future__ import annotations

import argparse
import math
import os
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import load_json, utf8_stdout

import sim_common as C

E = 68.9e3          # MPa
NU = 0.33
RHO = 2700.0        # kg/m³
YIELD = 276.0       # MPa
SF_MIN = 1.5
MASS = 1.35         # kg
DROP_H = 1.2        # m
STOP_MM = 2.0
TIP_N = 50.0
G = 9.81

GP = [(-1 / math.sqrt(3), -1 / math.sqrt(3), -1 / math.sqrt(3)),
      (1 / math.sqrt(3), -1 / math.sqrt(3), -1 / math.sqrt(3)),
      (1 / math.sqrt(3), 1 / math.sqrt(3), -1 / math.sqrt(3)),
      (-1 / math.sqrt(3), 1 / math.sqrt(3), -1 / math.sqrt(3)),
      (-1 / math.sqrt(3), -1 / math.sqrt(3), 1 / math.sqrt(3)),
      (1 / math.sqrt(3), -1 / math.sqrt(3), 1 / math.sqrt(3)),
      (1 / math.sqrt(3), 1 / math.sqrt(3), 1 / math.sqrt(3)),
      (-1 / math.sqrt(3), 1 / math.sqrt(3), 1 / math.sqrt(3))]
NODE_LOCAL = [(-1, -1, -1), (1, -1, -1), (1, 1, -1), (-1, 1, -1),
              (-1, -1, 1), (1, -1, 1), (1, 1, 1), (-1, 1, 1)]
NODE_ORDER = [0, 1, 2, 3, 4, 5, 6, 7]


def D_matrix(E: float, nu: float) -> np.ndarray:
    lam = E * nu / ((1 + nu) * (1 - 2 * nu))
    mu = E / (2 * (1 + nu))
    D = np.zeros((6, 6))
    D[0, 0] = D[1, 1] = D[2, 2] = lam + 2 * mu
    D[0, 1] = D[0, 2] = D[1, 0] = D[1, 2] = D[2, 0] = D[2, 1] = lam
    D[3, 3] = D[4, 4] = D[5, 5] = mu
    return D


DMAT = D_matrix(E, NU)


def shape(xi, eta, zeta):
    N = np.zeros(8)
    dN = np.zeros((8, 3))
    for i, (a, b, c) in enumerate(NODE_LOCAL):
        N[i] = 0.125 * (1 + a * xi) * (1 + b * eta) * (1 + c * zeta)
        dN[i, 0] = 0.125 * a * (1 + b * eta) * (1 + c * zeta)
        dN[i, 1] = 0.125 * b * (1 + a * xi) * (1 + c * zeta)
        dN[i, 2] = 0.125 * c * (1 + a * xi) * (1 + b * eta)
    return N, dN


def B_at(coords, xi, eta, zeta):
    _, dN = shape(xi, eta, zeta)
    J = dN.T @ coords
    detJ = np.linalg.det(J)
    dNx = dN @ np.linalg.inv(J)
    B = np.zeros((6, 24))
    for i in range(8):
        B[0, 3 * i] = dNx[i, 0]
        B[1, 3 * i + 1] = dNx[i, 1]
        B[2, 3 * i + 2] = dNx[i, 2]
        B[3, 3 * i] = dNx[i, 1]
        B[3, 3 * i + 1] = dNx[i, 0]
        B[4, 3 * i + 1] = dNx[i, 2]
        B[4, 3 * i + 2] = dNx[i, 1]
        B[5, 3 * i] = dNx[i, 2]
        B[5, 3 * i + 2] = dNx[i, 0]
    return B, detJ


def kel(coords):
    Ke = np.zeros((24, 24))
    for xi, eta, zeta in GP:
        B, detJ = B_at(coords, xi, eta, zeta)
        Ke += B.T @ DMAT @ B * detJ
    return Ke


def mesh_tube(a=20.8, t=1.6, L=72.0, h=0.8, nz=16):
    """方管规则网格：外 a×a，壁厚 t；中心挖空，壁厚 2 层单元。"""
    n = int(round(a / h))
    inner = int(round((a - 2 * t) / h))
    xs = [(-a / 2 + i * h) for i in range(n + 1)]
    zs = [i * L / nz for i in range(nz + 1)]
    keep = []
    for j in range(n):
        for i in range(n):
            xc = -a / 2 + (i + 0.5) * h
            yc = -a / 2 + (j + 0.5) * h
            if abs(xc) < (a - 2 * t) / 2 and abs(yc) < (a - 2 * t) / 2:
                continue
            keep.append((i, j))
    nodes = {}
    node_list = []

    def nid(i, j, k):
        key = (i, j, k)
        if key not in nodes:
            nodes[key] = len(node_list)
            node_list.append((xs[i], xs[j], zs[k]))
        return nodes[key]

    elems = []
    for k in range(nz):
        for (i, j) in keep:
            elems.append([nid(i, j, k), nid(i + 1, j, k), nid(i + 1, j + 1, k), nid(i, j + 1, k),
                          nid(i, j, k + 1), nid(i + 1, j, k + 1), nid(i + 1, j + 1, k + 1),
                          nid(i, j + 1, k + 1)])
    return np.array(node_list), np.array(elems, dtype=int), {"n": n, "nz": nz, "L": L, "a": a, "t": t}


def mesh_plate(Lx=212.0, Ly=105.0, tz=4.0, hxy=4.0, nz=2):
    nx = int(round(Lx / hxy))
    ny = int(round(Ly / hxy))
    xs = [i * Lx / nx for i in range(nx + 1)]
    ys = [j * Ly / ny for j in range(ny + 1)]
    zs = [k * tz / nz for k in range(nz + 1)]
    nodes = []
    idx = {}
    for k in range(nz + 1):
        for j in range(ny + 1):
            for i in range(nx + 1):
                idx[(i, j, k)] = len(nodes)
                nodes.append((xs[i], ys[j], zs[k]))
    elems = []
    for k in range(nz):
        for j in range(ny):
            for i in range(nx):
                elems.append([idx[(i, j, k)], idx[(i + 1, j, k)], idx[(i + 1, j + 1, k)], idx[(i, j + 1, k)],
                              idx[(i, j, k + 1)], idx[(i + 1, j, k + 1)], idx[(i + 1, j + 1, k + 1)],
                              idx[(i, j + 1, k + 1)]])
    return np.array(nodes), np.array(elems, dtype=int), {"nx": nx, "ny": ny, "nz": nz,
                                                         "Lx": Lx, "Ly": Ly, "tz": tz}


def assemble(nodes, elems):
    """结构化网格：所有单元 J 相同，Ke 只算一次，再按 DOF 广播。"""
    Ke = kel(nodes[elems[0]])
    m = len(elems)
    dofs = (3 * elems[:, :, None] + np.array([0, 1, 2])).reshape(m, 24)
    rows = np.repeat(dofs, 24, axis=1).ravel()
    cols = np.tile(dofs, (1, 24)).ravel()
    data = np.tile(Ke.ravel(), m)
    return rows, cols, data


def solve(rows, cols, data, f, fixed, N, iters=6000, tol=1e-9):
    """消去固定 DOF 后做 Jacobi 预处理 CG（不用罚函数，避免条件数爆炸）。"""
    fixed = np.asarray(sorted(set(int(x) for x in fixed)), dtype=int)
    mask_fixed = np.zeros(N, dtype=bool)
    mask_fixed[fixed] = True
    free = np.where(~mask_fixed)[0]
    remap = -np.ones(N, dtype=int)
    remap[free] = np.arange(len(free))
    keep = (~mask_fixed[rows]) & (~mask_fixed[cols])
    rf = remap[rows[keep]]
    cf = remap[cols[keep]]
    df = data[keep]
    ff = f[free]
    same_f = rf == cf
    diag = np.bincount(rf[same_f], weights=df[same_f], minlength=len(free))

    def mv(x):
        return np.bincount(rf, weights=df * x[cf], minlength=len(free))

    x = np.zeros(len(free))
    r = ff.copy()
    z = r / diag
    p = z.copy()
    rz = float(r @ z)
    nrm0 = float(np.linalg.norm(ff)) or 1.0
    it = 0
    for it in range(iters):
        Ap = mv(p)
        denom = float(p @ Ap)
        if abs(denom) < 1e-30:
            break
        alpha = rz / denom
        x += alpha * p
        r -= alpha * Ap
        if np.linalg.norm(r) / nrm0 < tol:
            break
        z = r / diag
        rz_new = float(r @ z)
        p = z + (rz_new / rz) * p
        rz = rz_new
    u = np.zeros(N)
    u[free] = x
    return u, it + 1, float(np.linalg.norm(r) / nrm0)


def stress_max(nodes, elems, u):
    B, _ = B_at(nodes[elems[0]], 0.0, 0.0, 0.0)
    dofs = (3 * elems[:, :, None] + np.array([0, 1, 2])).reshape(len(elems), 24)
    ue = u[dofs]
    strain = ue @ B.T
    stress = strain @ DMAT.T
    sx, sy, sz, txy, tyz, tzx = [stress[:, i] for i in range(6)]
    vm = np.sqrt(0.5 * ((sx - sy) ** 2 + (sy - sz) ** 2 + (sz - sx) ** 2)
                 + 3 * (txy ** 2 + tyz ** 2 + tzx ** 2))
    return float(vm.max())


def load_drop_pressure():
    v = math.sqrt(2 * G * DROP_H)
    a = v * v / (2 * STOP_MM * 1e-3)
    F = MASS * a
    p = F / (212.0 * 105.0)
    return {"v_m_s": v, "a_m_s2": a, "g": a / G, "F_n": F, "p_mpa": p}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="三维实体有限元（Hex8）")
    ap.add_argument("--pcb", required=True, help="占位：与其它 sim_* 同签名")
    ap.add_argument("--nominal", default="")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    # ---- 1. 求解器自检：实体悬臂梁 vs 梁理论
    nodes, elems, meta = mesh_plate(Lx=72.0, Ly=20.8, tz=20.8, hxy=3.0, nz=6)  # 72×20.8×20.8
    # 重新排列：x 长度、y/z 截面；固定 x=0 面，端部 y 向力
    fixed = np.where(np.isclose(nodes[:, 0], 0.0))[0]
    fixed = np.array([[3 * n, 3 * n + 1, 3 * n + 2] for n in fixed]).ravel()
    tip = np.where(np.isclose(nodes[:, 0], 72.0))[0]
    f = np.zeros(3 * len(nodes))
    for n in tip:
        f[3 * n + 1] += -TIP_N / len(tip)
    rows, cols, data = assemble(nodes, elems)
    u, it1, res1 = solve(rows, cols, data, f, fixed, 3 * len(nodes))
    tip_def = max(abs(u[3 * n + 1]) for n in tip)
    I = 20.8 ** 4 / 12
    beam = TIP_N * 72.0 ** 3 / (3 * E * I)
    shear = TIP_N * 72.0 / (E / (2 * (1 + NU)) * 20.8 ** 2 / 1.2)
    check_beam = abs(tip_def - (beam + shear)) / (beam + shear)

    # ---- 2. 机臂方管：三维实体，桨端 50 N
    arm_nodes, arm_elems, arm_meta = mesh_tube(a=20.8, t=1.6, L=72.0, h=0.8, nz=24)
    root = np.where(np.isclose(arm_nodes[:, 2], 0.0))[0]
    root_fix = np.array([[3 * n, 3 * n + 1, 3 * n + 2] for n in root]).ravel()
    arm_tip = np.where(np.isclose(arm_nodes[:, 2], 72.0))[0]
    fa = np.zeros(3 * len(arm_nodes))
    for n in arm_tip:
        fa[3 * n + 1] += -TIP_N / len(arm_tip)
    ra, ca, da = assemble(arm_nodes, arm_elems)
    ua, it2, res2 = solve(ra, ca, da, fa, root_fix, 3 * len(arm_nodes))
    arm_def = max(abs(ua[3 * n + 1]) for n in arm_tip)
    I_tube = (21.0 ** 4 - 17.8 ** 4) / 12
    G_MOD = E / (2 * (1 + NU))
    A_shear = 2 * 1.6 * 21.0          # 薄壁方管腹板剪切面积量级
    arm_beam = TIP_N * 72.0 ** 3 / (3 * E * I_tube)
    arm_shear = TIP_N * 72.0 / (G_MOD * A_shear)
    arm_stress = stress_max(arm_nodes, arm_elems, ua)
    sf_arm = YIELD / arm_stress if arm_stress > 0 else 99

    # 网格收敛：长度方向 16 段 vs 24 段
    an2, ae2, _ = mesh_tube(a=20.8, t=1.6, L=72.0, h=0.8, nz=16)
    r2 = np.where(np.isclose(an2[:, 2], 0.0))[0]
    r2f = np.array([[3 * n, 3 * n + 1, 3 * n + 2] for n in r2]).ravel()
    t2 = np.where(np.isclose(an2[:, 2], 72.0))[0]
    f2 = np.zeros(3 * len(an2))
    for n in t2:
        f2[3 * n + 1] += -TIP_N / len(t2)
    rr, cc, dd = assemble(an2, ae2)
    u2, _, _ = solve(rr, cc, dd, f2, r2f, 3 * len(an2))
    d2 = max(abs(u2[3 * n + 1]) for n in t2)
    conv = abs(d2 - arm_def) / arm_def if arm_def else 0

    # ---- 3. 机体板：四边简支，跌落/悬停压力
    drop = load_drop_pressure()
    pl_nodes, pl_elems, pl_meta = mesh_plate(212.0, 105.0, 4.0, hxy=4.0, nz=2)
    nx, ny, nz = pl_meta["nx"], pl_meta["ny"], pl_meta["nz"]
    edge = np.where((np.isclose(pl_nodes[:, 0], 0.0)) | np.isclose(pl_nodes[:, 0], 212.0)
                    | np.isclose(pl_nodes[:, 1], 0.0) | np.isclose(pl_nodes[:, 1], 105.0))[0]
    fixed_p = np.array([[3 * n + 2] for n in edge]).ravel()
    corners = [0, nx, ny * (nx + 1), (nx + 1) * (ny + 1) - 1]
    extra = []
    for c in corners[:2]:
        extra += [3 * c, 3 * c + 1]
    fixed_p = np.concatenate([fixed_p, extra])

    rp, cp, dp = assemble(pl_nodes, pl_elems)

    def plate_case(p_mpa):
        f = np.zeros(3 * len(pl_nodes))
        dx, dy = 212.0 / nx, 105.0 / ny
        # 顶面单元：k = nz-1；对每个单元顶面 4 节点加 p·dx·dy/4
        for k in range(nz - 1, nz):
            for j in range(ny):
                for i in range(nx):
                    base = k * (nx + 1) * (ny + 1) + j * (nx + 1) + i
                    top = [base + (nx + 1) * (ny + 1) + 0, base + (nx + 1) * (ny + 1) + 1,
                           base + (nx + 1) * (ny + 1) + (nx + 1) + 1,
                           base + (nx + 1) * (ny + 1) + (nx + 1)]
                    for n in top:
                        f[3 * n + 2] += -p_mpa * dx * dy / 4
        u, it, res = solve(rp, cp, dp, f, fixed_p, 3 * len(pl_nodes))
        w = max(abs(u[3 * n + 2]) for n in range(len(pl_nodes)))
        sig = stress_max(pl_nodes, pl_elems, u)
        return w, sig, it

    w_drop, sig_drop, it3 = plate_case(drop["p_mpa"])
    p_hover = (2 * MASS * G) / (212.0 * 105.0)
    w_hover, sig_hover, it4 = plate_case(p_hover)

    checks = [
        C.row("SOLID-1", "自检", "实体悬臂梁 vs 梁理论", "δ = PL³/3EI + PL/(GA/1.2)",
              f"FE {tip_def:.4f} mm vs 理论 {(beam + shear):.4f} mm", round(check_beam * 100, 2),
              "%", "≤ 5%", check_beam <= 0.05, "hard",
              ["六面体线弹性，无剪切锁死处理", "网格 72/3=24 段"], "sim_solid 自检"),
        C.row("SOLID-2", "机臂", "三维实体挠度 vs Timoshenko 梁", "δ = FL³/3EI + FL/(GA_s)",
              f"FE {arm_def:.5f} mm vs 梁 {arm_beam + arm_shear:.5f} mm"
              f"（Euler {arm_beam:.5f} + 剪切 {arm_shear:.5f}）",
              round(abs(arm_def - (arm_beam + arm_shear)) / (arm_beam + arm_shear) * 100, 2),
              "%", "≤ 30%",
              abs(arm_def - (arm_beam + arm_shear)) / (arm_beam + arm_shear) <= 0.30, "hard",
              ["L/h≈3.4，Euler-Bernoulli 会低估剪切变形",
               "FE 外 20.8/内 17.6 近似 21×21×1.6；A_s=2·t·a"],
              "sim_solid 机臂"),
        C.row("SOLID-3", "机臂", "网格收敛（16 段 vs 24 段）", "|δ16 − δ24|/δ24",
              f"{d2:.5f} vs {arm_def:.5f} mm", round(conv * 100, 2), "%", "≤ 5%",
              conv <= 0.05, "hard", ["只做长度方向两档", "截面网格不变"], "sim_solid 收敛"),
        C.row("SOLID-4", "机臂", "桨端 50 N 冲击强度", "σ_vm,max vs σy/SF",
              f"σ={arm_stress:.1f} MPa, SF={sf_arm:.2f}", round(sf_arm, 2), "—",
              f"≥ {SF_MIN}", sf_arm >= SF_MIN, "hard",
              ["线弹性，未计应力集中与缺口", "载荷是静力等效"], "sim_solid 机臂"),
        C.row("SOLID-5", "机体板", "1.2 m 跌落等效静载应力", "p = m·a/A，a = gh/s",
              f"a={drop['a_m_s2']:.0f} m/s² ({drop['g']:.0f}g), p={drop['p_mpa']:.3f} MPa, "
              f"σ={sig_drop:.1f} MPa",
              round(YIELD / sig_drop if sig_drop else 99, 2), "—", f"≥ {SF_MIN}",
              (YIELD / sig_drop if sig_drop else 99) >= SF_MIN, "hard",
              ["四边简支理想化，实际是四角与机臂连接", "无接触/塑性"],
              "sim_solid 机体板"),
        C.row("SOLID-6", "机体板", "跌落最大挠度", "w_max（FE）",
              f"{w_drop:.3f} mm（二维 FEM 参考 1.084 mm）", round(w_drop, 3), "mm", "≤ 2.0 mm",
              w_drop <= 2.0, "hard",
              ["四边简支", "厚度方向 2 层单元"], "sim_solid 机体板"),
        C.row("SOLID-7", "机体板", "悬停推力（T/W=2）强度", "p = 2mg/A",
              f"p={p_hover * 1e3:.3f} kPa, σ={sig_hover:.1f} MPa",
              round(YIELD / sig_hover if sig_hover else 99, 2), "—", f"≥ {SF_MIN}",
              (YIELD / sig_hover if sig_hover else 99) >= SF_MIN, "hard",
              ["推力均布到板面，实际经 4 个机臂集中", "T/W=2"], "sim_solid 机体板"),
        C.row("SOLID-8", "机体板", "三维 FE vs 二维 FEM 挠度", "|w3D − w2D|/w2D",
              f"{w_drop:.3f} mm vs 1.084 mm",
              round(abs(w_drop - 1.084) / 1.084 * 100, 2), "%", "≤ 25%",
              abs(w_drop - 1.084) / 1.084 <= 0.25, "soft",
              ["二维 Kirchhoff 板与三维实体不是同一模型", "网格/边界不同"], "sim_fem 对照"),
        C.info_row("SOLID-9", "网格", "规模与求解",
                       int(len(pl_elems) + len(arm_elems)), "单元",
                       f"板 {len(pl_elems)} 单元/{3 * len(pl_nodes)} DOF（CG {it3} 步）；"
                       f"机臂 {len(arm_elems)} 单元/{3 * len(arm_nodes)} DOF（CG {it2} 步）；"
                       f"自检 {len(elems)} 单元（CG {it1} 步）",
                       ["Jacobi 预处理 CG", "COO + bincount 矩阵向量乘，零依赖"],
                       "sim_solid 求解器"),
    ]
    summary = C.summarize(checks, measured=False,
                          note="三维实体线弹性 FE（Hex8）；非商业 FE，无接触/塑性/疲劳")
    payload = {
        "schema": "productchain/solid@1",
        "material": {"name": "6061-T6", "E_mpa": E, "nu": NU, "rho": RHO, "yield_mpa": YIELD},
        "self_check": {"tip_def_mm": round(tip_def, 5), "beam_mm": round(beam + shear, 5),
                       "error_pct": round(check_beam * 100, 3), "cg_iters": it1},
        "arm": {"def_mm": round(arm_def, 5), "beam_mm": round(arm_beam + arm_shear, 5),
                "euler_mm": round(arm_beam, 5), "shear_mm": round(arm_shear, 5),
                "sigma_mpa": round(arm_stress, 2), "sf": round(sf_arm, 2),
                "convergence_pct": round(conv * 100, 2), "elements": len(arm_elems),
                "dofs": 3 * len(arm_nodes), "cg_iters": it2},
        "plate": {"drop": drop, "w_drop_mm": round(w_drop, 4),
                  "sigma_drop_mpa": round(sig_drop, 2), "sf_drop": round(YIELD / sig_drop, 2),
                  "w_hover_mm": round(w_hover, 5), "sigma_hover_mpa": round(sig_hover, 2),
                  "sf_hover": round(YIELD / sig_hover, 2),
                  "elements": len(pl_elems), "dofs": 3 * len(pl_nodes), "cg_iters": it3},
        "checks": checks,
        "summary": summary,
        "open_items": [
            "线弹性小变形，无接触、塑性、疲劳与几何非线性",
            "孔/圆角/螺纹不进网格；方管用 20.8/17.6 规则网格近似 21/17.8",
            "跌落是能量法等效静载，不是显式动力学；未做跌落试验",
            "边界是四边简支/根部全约束的理想化，实际连接刚度未测",
        ],
    }
    C.finish(args.out, "solid", payload, render(payload), args.out)
    print(f'{{"pass": {"true" if summary["pass"] else "false"}, '
          f'"hard": "{summary["hard_pass"]}/{summary["hard_total"]}", '
          f'"arm_sf": {payload["arm"]["sf"]}, "plate_sf": {payload["plate"]["sf_drop"]}, '
          f'"w_plate": {payload["plate"]["w_drop_mm"]}}}')
    return 0 if summary["pass"] else 1


def render(p: dict) -> str:
    a, pl, sc = p["arm"], p["plate"], p["self_check"]
    lines = C.head("三维实体有限元（Hex8）", "productchain/solid@1", [
        "8 节点六面体、2×2×2 Gauss、三维应力张量；Jacobi 预处理 CG，零依赖。",
        f"材料 6061-T6：E={E / 1e3:g} GPa、ν={NU}、σy={YIELD} MPa、ρ={RHO} kg/m³。",
        f"自检：实体悬臂梁 FE {sc['tip_def_mm']:.4f} mm vs 理论 {sc['beam_mm']:.4f} mm"
        f"（{sc['error_pct']:.2f}%）。",
    ])
    lines += ["## 1. 判据", ""] + C.table(p["checks"])
    lines += ["", "## 2. 机臂（21×21×1.6 方管）", "",
              f"- 桨端 50 N：FE δ={a['def_mm']:.5f} mm；Timoshenko 梁 {a['beam_mm']:.5f} mm"
              f"（Euler {a['euler_mm']:.5f} + 剪切 {a['shear_mm']:.5f}）",
              f"- 最大 von Mises σ={a['sigma_mpa']:.1f} MPa，SF={a['sf']:.2f}",
              f"- 网格收敛（16→24 段）：{a['convergence_pct']:.2f}%",
              "", "## 3. 机体板（212×105×4）", "",
              f"- 1.2 m 跌落：v={pl['drop']['v_m_s']:.2f} m/s，a={pl['drop']['a_m_s2']:.0f} m/s²"
              f"（{pl['drop']['g']:.0f}g），p={pl['drop']['p_mpa']:.3f} MPa",
              f"- 跌落：w={pl['w_drop_mm']:.3f} mm，σ={pl['sigma_drop_mpa']:.1f} MPa，"
              f"SF={pl['sf_drop']:.2f}",
              f"- 悬停（T/W=2）：w={pl['w_hover_mm']:.4f} mm，σ={pl['sigma_hover_mpa']:.1f} MPa，"
              f"SF={pl['sf_hover']:.2f}",
              "", "## 4. 边界", ""]
    for k, item in enumerate(p["open_items"], 1):
        lines.append(f"{k}. {item}")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    raise SystemExit(main())
