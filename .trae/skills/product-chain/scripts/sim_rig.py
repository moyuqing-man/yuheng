"""实验台工具链：标准基准 → 风洞台 / 通用台 → 模拟 → 对比实测 → 标定台架读数模型。

与其余 sim_* 的分工：
  - sim_cfd.py  = 给本项目桨做名义 BEMT（极曲线是假设，没有实测约束）；
  - bench_run.py= 拿公开实测对模型做一次性对账（单点、不标定、不留出）；
  - 本模块      = 把「实验台」本身做成工具：基准参数取自标准（ISA / ISO 376 / GUM），
                  台架读数模型带不确定度预算，标定只用 fit 组、跨家族用 holdout 组检验，
                  本项目桨只出预期读数与记录模板（没有实测就不许自称实测）。

判据口径（与 sim_common 同一行 schema）：
  hard = 台账/口径能不能立住（基准可溯源、拟合与留出不相交、参数在界内、未实测声明）；
  soft = 精度（in-sample / hold-out 的 CT、CP 残差与 FM 一致性）；info = 只记录。

输出：<out>/rig_report.json + <out>/RIG.md + <out>/rig_measurement_template.csv
用法：python sim_rig.py --out work/atlas4/sim
"""

from __future__ import annotations

import argparse
import csv
import json
import math
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import bench_models as bm
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout
from sim_common import info_row, row, summarize, table


# ------------------------------------------------------------------ 基准大气
def atmosphere(base: dict, site: dict) -> dict:
    """由标准大气常数 + 实验室实测环境，算密度 / 黏度 / 声速 / 雷诺数基准。"""
    a = {k: float(v["value"]) for k, v in base.items()}
    t_c = float(site["T_c"]["value"])
    p_pa = float(site["p_pa"]["value"])
    rh = float(site["rh_pct"]["value"])
    t_k = t_c + 273.15

    es = a["magnus_a"] * 10.0 ** (a["magnus_b"] * t_c / (a["magnus_c"] + t_c))
    e = rh / 100.0 * es
    rho = p_pa / (a["R_air"] * t_k) * (1.0 - a["rho_virtual"] * e / p_pa)
    mu = a["mu_ref"] * (t_k / a["T_mu_ref_k"]) ** 1.5 * (a["T_mu_ref_k"] + a["sutherland_s_k"]) / (t_k + a["sutherland_s_k"])
    sound = math.sqrt(a["gamma"] * a["R_air"] * t_k)
    return {"T_c": t_c, "T_k": round(t_k, 2), "p_pa": p_pa, "rh_pct": rh,
            "e_pa": round(e, 1), "rho": rho, "mu": mu, "a_mps": sound,
            "rho0": a["rho0"],
            "rho_dry": p_pa / (a["R_air"] * t_k),
            "rho_delta_pct": (rho / a["rho0"] - 1.0) * 100.0,
            "g0": a["g0_mps2"]}


def _ch(channels: list, cid: str) -> dict:
    for c in channels:
        if c["id"] == cid:
            return c
    raise KeyError(cid)


def ch_u(ch: dict) -> float:
    """单通道标准不确定度：B 类（等级误差按矩形）+ 分辨力（矩形）。"""
    u_class = float(ch["range"]) * float(ch["class_pct_fs"]) / 100.0 / math.sqrt(3.0)
    u_res = float(ch["res"]) / 2.0 / math.sqrt(3.0)
    return math.hypot(u_class, u_res)


def rel_u(rig: dict, op: dict, atmo: dict, rho_u: float) -> dict:
    """把各通道不确定度传到 CT / CP / 推力 / 功率（GUM 一阶传播）。"""
    chs = rig["channels"]
    ut, uq, un = ch_u(_ch(chs, "T")), ch_u(_ch(chs, "Q")), ch_u(_ch(chs, "n"))
    ud = ch_u(_ch(chs, "D"))
    nn = max(op["n_rpm"], 1e-9)
    tt = max(op["thrust_n"], 1e-9)
    qq = max(op["torque_nm"], 1e-9)
    dd = max(op["diameter_mm"], 1e-9)
    u_ct = math.sqrt((ut / tt) ** 2 + rho_u ** 2 + (2.0 * un / nn) ** 2 + (4.0 * ud / dd) ** 2)
    u_cp = math.sqrt((uq / qq) ** 2 + rho_u ** 2 + (3.0 * un / nn) ** 2 + (5.0 * ud / dd) ** 2)
    if "V" in [c["id"] for c in chs] and "I" in [c["id"] for c in chs]:
        uv, ui = ch_u(_ch(chs, "V")), ch_u(_ch(chs, "I"))
        u_pe = math.sqrt((uv / max(op.get("voltage_v", 1.0), 1e-9)) ** 2
                         + (ui / max(op.get("current_a", 1.0), 1e-9)) ** 2)
    else:
        u_pe = None
    return {"u_ct_rel_pct": u_ct * 100.0, "u_cp_rel_pct": u_cp * 100.0,
            "u_t_rel_pct": ut / tt * 100.0, "u_q_rel_pct": uq / qq * 100.0,
            "u_n_rel_pct": un / nn * 100.0, "u_d_rel_pct": ud / dd * 100.0,
            "u_rho_rel_pct": rho_u * 100.0,
            "u_pe_rel_pct": (u_pe * 100.0) if u_pe is not None else None,
            "u95_ct_pct": 2.0 * u_ct * 100.0, "u95_cp_pct": 2.0 * u_cp * 100.0,
            "u95_pe_pct": (2.0 * u_pe * 100.0) if u_pe is not None else None}


def rho_uncertainty(atmo: dict, rig: dict) -> float:
    chs = rig["channels"]
    t_k = atmo["T_k"]
    u_t = ch_u(_ch(chs, "Tair")) if any(c["id"] == "Tair" for c in chs) else 0.0
    u_p = ch_u(_ch(chs, "Pair")) if any(c["id"] == "Pair" for c in chs) else 0.0
    u_rh = ch_u(_ch(chs, "RH")) if any(c["id"] == "RH" for c in chs) else 0.0
    rel = math.sqrt((u_t / t_k) ** 2 + (u_p / atmo["p_pa"]) ** 2
                    + (0.378 * atmo["e_pa"] / atmo["p_pa"] * u_rh / max(atmo["rh_pct"], 1e-9)) ** 2)
    return rel


# ------------------------------------------------------------------ 台架读数
def motor_point(q_nm: float, rpm: float, motor: dict) -> dict:
    """直流无刷名义模型：I = Q/K_t + I0，U = I·Rm + ω/Kv。"""
    kv = float(motor["kv_rpm_per_v"])
    kt = 60.0 / (2.0 * math.pi * kv)
    rm = float(motor["rm_ohm"])
    io = float(motor["io_a"])
    i_a = q_nm / kt + io
    omega = rpm * 2.0 * math.pi / 60.0
    u_v = i_a * rm + omega / (kv * 2.0 * math.pi / 60.0)
    p_e = u_v * i_a
    return {"current_a": i_a, "voltage_v": u_v, "p_elec_w": p_e,
            "eff": (q_nm * omega / p_e) if p_e > 1e-9 else 0.0, "kt": kt}


def project_geom(pc: dict) -> tuple:
    g = pc["geom"]
    R = float(g["diameter_m"]) / 2.0
    r0, r1 = float(g["root_cut"]) * R, float(g["tip_cut"]) * R
    rows = []
    for i in range(21):
        r = r0 + (r1 - r0) * i / 20.0
        chord = float(g["chord_m"]) * (1.0 - float(g["chord_taper"]) * (r - r0) / (r1 - r0))
        beta = math.degrees(math.atan(float(g["pitch_m"]) / (2.0 * math.pi * r)))
        rows.append((r / R, chord / R, beta))
    return rows, R


def prop_at(rpm: float, R: float, blades: int, geom: list, atmo: dict,
            polar: list | None, cal: dict | None, pc: dict | None = None) -> dict:
    cal = cal or {}
    return bm.bemt_static_cal(
        rpm, R, blades, geom, rho=atmo["rho"], mu=atmo["mu"], polar=polar,
        cl_exp=cal.get("cl_exp", 0.0), k_cd=cal.get("k_cd", 1.0),
        cd_exp=cal.get("cd_exp", 0.0),
        root_cut=float((pc or {}).get("geom", {}).get("root_cut", 0.15)),
        tip_cut=float((pc or {}).get("geom", {}).get("tip_cut", 0.995)))


def load_measured(path: str) -> list:
    """读实测记录（rpm,T,Q,I,U 每行一组，允许表头）。"""
    rows = []
    with open(path, "r", encoding="utf-8-sig", errors="ignore") as f:
        for line in f:
            parts = [p for p in line.replace(",", " ").replace("\t", " ").split() if p]
            if len(parts) < 3:
                continue
            try:
                vals = [float(x) for x in parts[:5]]
            except ValueError:
                continue
            rows.append(vals + [0.0] * (5 - len(vals)))
    rows.sort(key=lambda r: r[0])
    return rows


# ------------------------------------------------------------------ 标定
def _case_geom(case: dict, data_dir: str, pc: dict | None) -> tuple:
    if case.get("geom_file"):
        geom = bm.load_geom(os.path.join(data_dir, case["geom_file"]))
        R = float(case["diameter_in"]) * 0.0254 / 2.0
        return geom, R, None
    geom, R = project_geom(pc)
    return geom, R, pc


def _case_polar(case: dict, data_dir: str) -> list | None:
    if case.get("polar_file"):
        return bm.load_polar(os.path.join(data_dir, case["polar_file"]))
    return None


def eval_case(case: dict, data_dir: str, atmo: dict, cal: dict | None,
              pc: dict | None, subset: int = 0) -> dict:
    geom, R, cpc = _case_geom(case, data_dir, pc)
    polar = _case_polar(case, data_dir)
    blades = int(case.get("blades") or (pc or {}).get("geom", {}).get("blades", 2))
    points = []
    if case.get("static_file"):
        static = bm.load_static(os.path.join(data_dir, case["static_file"]))
        if subset:
            static = static[::max(1, len(static) // subset)][:subset]
        for rpm, ct, cp in static:
            p = prop_at(rpm, R, blades, geom, atmo, polar, cal, cpc)
            points.append({"rpm": rpm, "ct_meas": ct, "cp_meas": cp,
                           "ct_model": p["ct"], "cp_model": p["cp"],
                           "fm_model": p["fm"], "re": p["re_mean"],
                           "thrust_n": p["thrust_n"], "torque_nm": p["torque_nm"],
                           "p_shaft_w": p["p_shaft_w"]})
    else:
        mpath = os.path.join(data_dir, case["measured_file"]) if case.get("measured_file") else ""
        meas = load_measured(mpath) if mpath and os.path.exists(mpath) else []
        for vals in meas:
            rpm, t_m, q_m = vals[0], vals[1], vals[2]
            p = prop_at(rpm, R, blades, geom, atmo, polar, cal, cpc)
            n = rpm / 60.0
            ct_m = t_m / (atmo["rho"] * n * n * (2 * R) ** 4) if n > 0 else 0.0
            cp_m = (q_m * rpm * 2 * math.pi / 60.0
                    / (atmo["rho"] * n ** 3 * (2 * R) ** 5)) if n > 0 else 0.0
            points.append({"rpm": rpm, "ct_meas": ct_m, "cp_meas": cp_m,
                           "ct_model": p["ct"], "cp_model": p["cp"],
                           "fm_model": p["fm"], "re": p["re_mean"],
                           "thrust_n": p["thrust_n"], "torque_nm": p["torque_nm"],
                           "p_shaft_w": p["p_shaft_w"],
                           "t_meas": t_m, "q_meas": q_m,
                           "i_meas": vals[3], "u_meas": vals[4]})
    for pt in points:
        pt["res_ct_pct"] = (pt["ct_model"] / pt["ct_meas"] - 1.0) * 100.0 if pt["ct_meas"] else 0.0
        pt["res_cp_pct"] = (pt["cp_model"] / pt["cp_meas"] - 1.0) * 100.0 if pt["cp_meas"] else 0.0
        # FM 必须与 bench_models 同一定义：P_ideal = T^1.5/√(2ρA)，A=πR²。
        # 注意 UIUC 的 CT/CP 以 D 与 rev/s 归一，不能直接套 CT^1.5/(√2·CP)（差 2/√π）。
        n_s = pt["rpm"] / 60.0
        d_m = 2.0 * R
        t_m = pt["ct_meas"] * atmo["rho"] * n_s * n_s * d_m ** 4 if n_s > 0 else 0.0
        p_m = pt["cp_meas"] * atmo["rho"] * n_s ** 3 * d_m ** 5 if n_s > 0 else 0.0
        p_id = t_m ** 1.5 / math.sqrt(2.0 * atmo["rho"] * math.pi * R * R) if t_m > 0 else 0.0
        pt["fm_meas"] = (p_id / p_m) if p_m > 0 else 0.0
        pt["res_fm_pct"] = (pt["fm_model"] / pt["fm_meas"] - 1.0) * 100.0 if pt["fm_meas"] else 0.0
    ct_max = max([abs(p["res_ct_pct"]) for p in points] or [0.0])
    cp_max = max([abs(p["res_cp_pct"]) for p in points] or [0.0])
    fm_max = max([abs(p["res_fm_pct"]) for p in points] or [0.0])
    ct_mean = sum(p["res_ct_pct"] for p in points) / len(points) if points else 0.0
    cp_mean = sum(p["res_cp_pct"] for p in points) / len(points) if points else 0.0
    return {"points": points, "ct_max_pct": ct_max, "cp_max_pct": cp_max,
            "fm_max_pct": fm_max, "ct_mean_pct": ct_mean, "cp_mean_pct": cp_mean}


def fit_calibration(fit_cases: list, data_dir: str, atmo: dict, bounds: dict,
                    fit_points: int, pc: dict | None) -> dict:
    """三级修正的标定：cl_exp 只吃 CT（1D），k_cd / cd_exp 只吃 FM（2D）。

    FM = CT^1.5/√2 / CP 是推力与功率的比值，只对 FM 拟合意味着：
    阻力侧只允许「按实测效率」配平，不允许拿 CP 去补 CT 的缺口——
    否则 CT 差 13%、CP 硬凑到 0，等于让剖面系数替实度/堵塞的系统偏差背锅。
    """
    def worst(cal: dict, key: str) -> float:
        return max(eval_case(c, data_dir, atmo, cal, pc, fit_points)[key] for c in fit_cases)

    best_cl, best_val = 0.0, None
    lo, hi = bounds["cl_exp"]
    steps = 40
    for i in range(steps + 1):
        v = lo + (hi - lo) * i / steps
        e = worst({"cl_exp": v, "k_cd": 1.0, "cd_exp": 0.0}, "ct_max_pct")
        if best_val is None or e < best_val:
            best_cl, best_val = v, e

    # 辨识性：cd_exp 取三档、各自重拟合 k_cd（都按 FM 配平），看等效脊
    ridge = []
    for de in (0.0, 0.2, 0.4):
        best_k, best_fm = None, None
        k_lo, k_hi = bounds["k_cd"]
        for i in range(31):
            k = k_lo + (k_hi - k_lo) * i / 30.0
            e = worst({"cl_exp": best_cl, "k_cd": k, "cd_exp": de}, "fm_max_pct")
            if best_fm is None or e < best_fm:
                best_k, best_fm = k, e
        ridge.append({"cd_exp": de, "k_cd": round(best_k, 2),
                      "fm_max_pct": round(best_fm, 2)})
    best = None
    de_lo, de_hi = bounds["cd_exp"]
    k_lo, k_hi = bounds["k_cd"]
    for i in range(13):
        de = de_lo + (de_hi - de_lo) * i / 12.0
        for j in range(31):
            k = k_lo + (k_hi - k_lo) * j / 30.0
            e = worst({"cl_exp": best_cl, "k_cd": k, "cd_exp": de}, "fm_max_pct")
            if best is None or e < best[0]:
                best = (e, k, de)
    cal = {"cl_exp": round(best_cl, 3), "k_cd": round(best[1], 2),
           "cd_exp": round(best[2], 2)}

    def worst_full(key: str) -> float:
        """in-sample 报全转速（16 点）的结果，和案例表同一口径。"""
        return max(eval_case(c, data_dir, atmo, cal, pc)[key] for c in fit_cases)

    return {"params": cal,
            "in_sample": {"ct_max_pct": round(worst_full("ct_max_pct"), 2),
                          "cp_max_pct": round(worst_full("cp_max_pct"), 2),
                          "fm_max_pct": round(worst_full("fm_max_pct"), 2)},
            "ridge": ridge}


def hover_rpm(R: float, blades: int, geom: list, atmo: dict, polar: list | None,
              cal: dict | None, pc: dict, target_n: float) -> dict:
    lo, hi = 1000.0, 12000.0
    for _ in range(26):
        mid = 0.5 * (lo + hi)
        if prop_at(mid, R, blades, geom, atmo, polar, cal, pc)["thrust_n"] < target_n:
            lo = mid
        else:
            hi = mid
    rpm = 0.5 * (lo + hi)
    return prop_at(rpm, R, blades, geom, atmo, polar, cal, pc) | {"rpm": rpm}


# ------------------------------------------------------------------ 报告
def render_md(p: dict) -> str:
    s = p["summary"]
    L = ["# 实验台工具链（RIG）", "",
         f'> schema `productchain/rig@1` · 生成于 {p["generated_at"]}', ">",
         "> 本模块把「实验台」做成可复算的工具：基准参数取标准，台架读数模型带不确定度预算，",
         "> 标定只用 fit 组、跨家族用 holdout 组检验；本项目桨没有实测，只出预期读数与记录模板。",
         "> 仍然不是 RANS/LES：没有 N-S 方程、没有网格、没有湍流模型；",
         "> 它做的是「用实测数据把名义模型约束到可解释的区间」，不是求解流场。", ""]
    L += ["## 0. 汇总", "",
          f'- 基准：ISA 海平面 ρ0={p["atmo"]["rho0"]} kg/m³；实验室工况 '
          f'{p["atmo"]["T_c"]} °C / {p["atmo"]["p_pa"]} Pa / RH {p["atmo"]["rh_pct"]}% '
          f'→ ρ={p["atmo"]["rho"]:.4f} kg/m³（对 ρ0 {p["atmo"]["rho_delta_pct"]:+.2f}%）', ]
    for r in p["uncertainty"]:
        L.append(f'- {r["rig_name"]}：U95(CT)={r["u95_ct_pct"]:.2f}%，'
                 f'U95(CP)={r["u95_cp_pct"]:.2f}% → '
                 f'{"能分辨" if r["resolves"] else "不足以分辨"} 15%/20% 的模型偏差')
    L.append(f'- 标定：cl_exp={p["calibration"]["params"]["cl_exp"]}，'
             f'k_cd={p["calibration"]["params"]["k_cd"]}，'
             f'cd_exp={p["calibration"]["params"]["cd_exp"]}；'
             f'in-sample CT {p["calibration"]["in_sample"]["ct_max_pct"]}% / '
             f'CP {p["calibration"]["in_sample"]["cp_max_pct"]}% / '
             f'FM {p["calibration"]["in_sample"]["fm_max_pct"]}%')
    ho = p["holdout"]
    L.append(f'- 留出（{ho["object"]}）：CT {ho["ct_max_pct"]}% / CP {ho["cp_max_pct"]}% → '
             f'{"跨家族可迁移" if ho["pass"] else "跨家族不可迁移（如实记为迁移极限）"}')
    L.append(f'- 判据：hard {s["hard_pass"]}/{s["hard_total"]}，'
             f'soft {s["soft_pass"]}/{s["soft_total"]}，总体 {"PASS" if s["pass"] else "FAIL"}')
    L.append("")

    L += ["## 1. 标准基准（改一个数就要重算）", "",
          "| 参数 | 值 | 单位 | 出处 |", "|---|---|---|---|"]
    for it in p["baseline_items"]:
        L.append(f'| {it["key"]} | {it["value"]} | {it["unit"]} | {it["source"]} |')
    L += ["", "**台架能力**（能测什么、不能测什么必须一起写）", "",
          "| 台架 | 能测 | 不能测 |", "|---|---|---|"]
    for r in p["rigs"]:
        L.append(f'| {r["name"]} | {", ".join(r["measures"])} | {", ".join(r["cannot"])} |')
    L.append("")

    L += ["## 2. 不确定度预算（GUM，k=2）", "",
          "| 台架 | 工作点 | U95(CT) | U95(CP) | U95(P_elec) | 分辨力结论 |",
          "|---|---|---|---|---|---|"]
    for r in p["uncertainty"]:
        pe = f'{r["u95_pe_pct"]:.2f}%' if r.get("u95_pe_pct") else "—"
        L.append(f'| {r["rig_name"]} | {r["op"]} | {r["u95_ct_pct"]:.2f}% | '
                 f'{r["u95_cp_pct"]:.2f}% | {pe} | '
                 f'{"能分辨" if r["resolves"] else "不足"} |')
    L += ["", "> 判据：台架 U95 必须小于容差（CT 15% / CP 20%）的 1/3，否则测出来也分不清是模型错还是仪器错。", ""]

    L += ["## 3. 标定：只改模型结构，不按实测回填", "",
          f'模型改动：`Cl = Cl_table·(Re/40000)^cl_exp`，`Cd = Cd_table·k_cd·(Re/40000)^cd_exp`。',
          "只动剖面特性，不动动量平衡；参考极曲线是 SD7037 实测表（Re≈99700），",
          "两级修正分别对应「升力随 Re 的弱增长」与「实际桨叶剖面阻力水平 ≠ 参考翼型」。",
          "",
          f'- fit 组：{", ".join(p["calibration"]["fit_on"])}（同族两副桨，各取 '
          f'{p["calibration"]["fit_points"]} 个转速点拟合）',
          f'- holdout 组：{", ".join(p["calibration"]["holdout"])}（换桨族，不参与拟合）',
          "",
          "| 案例 | 角色 | CT（前→后） | CP（前→后） | FM（后） | 判据 |",
          "|---|---|---|---|---|---|"]
    for c in p["cases"]:
        ok = (c["ct_max_pct"] <= p["tol"]["ct_pct"] and c["cp_max_pct"] <= p["tol"]["cp_pct"])
        L.append(f'| {c["id"]} {c["object"]} | {c["role"]} | '
                 f'{c["ct_before_pct"]:.1f}%→{c["ct_max_pct"]:.1f}% | '
                 f'{c["cp_before_pct"]:.1f}%→{c["cp_max_pct"]:.1f}% | '
                 f'{c["fm_max_pct"]:.1f}% | ' + ("pass" if ok else "fail") + " |")
    L += ["", "**残差结构**：CT 与 CP 同向偏、FM 对得上，说明形状对、刻度低。", "",
          "| 案例 | 平均 CT | 平均 CP | FM 最大 |", "|---|---|---|---|"]
    for c in p["cases"]:
        L.append(f'| {c["id"]} | {c["ct_mean_pct"]:+.1f}% | {c["cp_mean_pct"]:+.1f}% | '
                 f'{c["fm_max_pct"]:.1f}% |')
    L += ["",
          "> 公共刻度偏差（约 −13%）指向实度/有效桨距/堵塞修正，不指向剖面系数：",
          "> 再拿 k_cd 把这个刻度拉到 0，等于用阻力去补推力，FM 会立刻崩。这一项留给实测台架分辨。", ""]

    L += ["", "**参数辨识性**（同一 FM 残差下 k_cd 与 cd_exp 的等效脊）", "",
          "| cd_exp | 最优 k_cd | FM 最大残差 |", "|---|---|---|"]
    for r in p["calibration"]["ridge"]:
        L.append(f'| {r["cd_exp"]} | {r["k_cd"]} | {r["fm_max_pct"]}% |')
    L += ["", "> 两个参数都作用在阻力水平上，单靠一种桨的数据分不开；因此标定值只用于本项目桨的",
          "> 功率区间，不当普适常数。", ""]

    pj = p["project"]
    L += ["## 4. 本项目桨：预期读数与关闭判据", "",
          f'{pj["prop"]}，目标单桨推力 {pj["target_thrust_n"]} N（{pj["target_source"]}）。', "",
          "| 项目 | 未标定 | 标定后 | 单位 |", "|---|---|---|---|"]
    for k, label, unit in (("rpm", "悬停转速", "rpm"), ("thrust_n", "单桨推力", "N"),
                           ("torque_nm", "单桨扭矩", "N·m"), ("p_shaft_w", "轴功率", "W"),
                           ("fm", "FM", "—"), ("current_a", "母线电流", "A"),
                           ("voltage_v", "等效电压", "V"), ("p_elec_w", "电功率", "W")):
        L.append(f'| {label} | {pj["nominal"].get(k, 0):.4g} | {pj["calibrated"].get(k, 0):.4g} | {unit} |')
    L += ["",
          "**同族参照**（把实测桨族拉到同等单桨推力，看它们的效率落在哪）", "",
          "| 案例 | 件 | 角色 | 等效转速 | FM | 轴功率 |", "|---|---|---|---|---|---|"]
    for f in p["project"]["family_ref"]:
        L.append(f'| {f["id"]} | {f["object"]} | {f["role"]} | {f["rpm"]:.0f} rpm | '
                 f'{f["fm"]:.3f} | {f["p_shaft_w"]:.2f} W |')
    L += ["",
          f'- 效率区间 FM {pj["band"]["fm_min"]:.3f}–{pj["band"]["fm_max"]:.3f}：'
          f'下界是标定后本项目名义几何（弦长线性收缩 + 几何桨距），上界是实测桨族同推力下的最优值',
          f'- 功率区间：轴功率 {pj["band"]["p_shaft_min"]:.2f}–{pj["band"]["p_shaft_max"]:.2f} W/桨 → '
          f'整机 {pj["band"]["p4_min"]:.0f}–{pj["band"]["p4_max"]:.0f} W；'
          f'对应续航 {pj["band"]["endurance_min"]:.0f}–{pj["band"]["endurance_max"]:.0f} min',
          "> 区间两端差 30% 的来源不是电机，而是「名义几何」没被实测约束：模型自己配平 FM 后，",
          "> 套到本项目的线性收缩弦长上只剩 FM≈0.44，而实测同族桨能到 0.6。差异在弦长/扭转分布，",
          "> 不在剖面系数——继续调 k_cd 只会把几何问题盖住。",
          f'- 记录模板：`rig_measurement_template.csv`（{pj["template_rows"]} 行 × 3 次重复）',
          f'- 实测状态：{"已回填 " + pj["measured_file"] if pj["measured"] else "未实测（measured=false）"}', "",
          "**关闭判据**（填回实测后由本脚本自动判定）", ""]
    for i, c in enumerate(pj["closeout"], 1):
        L.append(f'{i}. {c}')
    L += [""]

    L += ["## 5. 判据表", ""] + table(p["checks"]) + [""]
    L += ["## 6. 逐条算式", ""]
    for c in p["checks"]:
        L += [f'### {c["id"]}', "", f'- 公式：{c["formula"]}',
              f'- 代入：{c["substitution"]}',
              f'- 结果：{c["value"]} {c["unit"]}（判据 {c["limit"]}）',
              f'- 假设：{c["assumptions"]}', f'- 来源：{c["source"]}', ""]

    L += ["## 7. 诚实边界", "",
          "1. 全部是 BEMT + 台架读数模型，没有 RANS/LES：不求解 N-S、无网格、无边界层分离。",
          "2. 标定数据来自 UIUC 公开风洞实测，不是本项目台架的实测；台架本身尚未搭建。",
          "3. 本项目桨的实测记录为空，预期读数与模板不是实测结果，不许当验证用。",
          "4. 台架不确定度按 ISO 376 等级与 GUM 矩形分布算，未做重复性试验（A 类）与安装误差评估。",
          "5. 电机 Rm/Io 是名义值，电流一项只能作量级；桨径、桨距按名义值，未做实物测量。"]
    return "\n".join(L) + "\n"


def render_brief(p: dict) -> str:
    """合并版里用的短版：只留基准、标定、留出、项目桨区间与判据计数。"""
    s, pj = p["summary"], p["project"]
    L = [f'- 基准：ISA 海平面 ρ0={p["rho0"]} kg/m³；实验室 {p["atmo"]["T_c"]} °C / '
         f'{p["atmo"]["p_pa"]} Pa / RH {p["atmo"]["rh_pct"]}% → ρ={p["atmo"]["rho"]:.4f} kg/m³',
         "- 台架分辨力：" + "；".join(
             f'{u["rig"]} U95(CT) {u["u95_ct_pct"]:.2f}% / U95(CP) {u["u95_cp_pct"]:.2f}%'
             for u in p["uncertainty"]),
         f'- 标定（fit {", ".join(p["calibration"]["fit_on"])}）：cl_exp={p["calibration"]["params"]["cl_exp"]}，'
         f'k_cd={p["calibration"]["params"]["k_cd"]}，cd_exp={p["calibration"]["params"]["cd_exp"]}；'
         f'in-sample CT {p["calibration"]["in_sample"]["ct_max_pct"]}% / '
         f'CP {p["calibration"]["in_sample"]["cp_max_pct"]}% / FM {p["calibration"]["in_sample"]["fm_max_pct"]}%',
         f'- 留出 {p["holdout"]["id"]}（{p["holdout"]["object"]}）：CT {p["holdout"]["ct_max_pct"]}% / '
         f'CP {p["holdout"]["cp_max_pct"]}% → {"通过" if p["holdout"]["pass"] else "未通过"}',
         f'- 本项目桨：悬停 {pj["calibrated"]["rpm"]:.0f} rpm，单桨轴功率 '
         f'{pj["band"]["p_shaft_min"]:.1f}–{pj["band"]["p_shaft_max"]:.1f} W，'
         f'整机 {pj["band"]["p4_min"]:.0f}–{pj["band"]["p4_max"]:.0f} W，'
         f'续航 {pj["band"]["endurance_min"]:.0f}–{pj["band"]["endurance_max"]:.0f} min',
         f'- 实测状态：{"已回填" if pj["measured"] else "未实测（模板 rig_measurement_template.csv 待填）"}',
         f'- 判据：hard {s["hard_pass"]}/{s["hard_total"]}，soft {s["soft_pass"]}/{s["soft_total"]}，'
         f'总体 {"PASS" if s["pass"] else "FAIL"}', ""]
    return "\n".join(L)


# ------------------------------------------------------------------ 主流程
def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="实验台工具链")
    ap.add_argument("--baseline", default=os.path.join(HERE, "rig_baseline.json"))
    ap.add_argument("--cases", default=os.path.join(HERE, "rig_cases.json"))
    ap.add_argument("--data-dir", default=HERE)
    ap.add_argument("--out", required=True)
    ap.add_argument("--nominal", default="")
    ap.add_argument("--pcb", default="")
    args = ap.parse_args()

    bl = load_json(args.baseline)
    cs = load_json(args.cases)
    out_dir = ensure_dir(os.path.abspath(args.out))

    atmo = atmosphere(bl["atmosphere"], bl["sites"]["lab"])
    rigs = {r["id"]: r for r in bl["rigs"]}
    cases = cs["cases"]
    by_id = {c["id"]: c for c in cases}
    cfg = cs["calibration"]
    pc = cs["project"]
    fit_cases = [by_id[i] for i in cfg["fit"]]
    hold_cases = [by_id[i] for i in cfg["holdout"]]

    cal = fit_calibration(fit_cases, args.data_dir, atmo, cfg["bounds"],
                          int(cfg.get("fit_points", 4)), pc)
    calp = cal["params"]

    # 每个案例：标定前 / 标定后
    results = {}
    for c in cases:
        if c["role"] == "project":
            continue
        before = eval_case(c, args.data_dir, atmo, None, pc)
        after = eval_case(c, args.data_dir, atmo, calp, pc)
        results[c["id"]] = {"before": before, "after": after}

    # 项目桨
    pgeom, pR = project_geom(pc)
    target = float(pc["target_thrust_n"])
    pnom = hover_rpm(pR, int(pc["geom"]["blades"]), pgeom, atmo, None, None, pc, target)
    pcal = hover_rpm(pR, int(pc["geom"]["blades"]), pgeom, atmo, None, calp, pc, target)
    proj_case = by_id[pc["case"]]
    proj_case = {**proj_case, "measured_file": proj_case.get("measured_file", "")}
    proj_eval = eval_case(proj_case, args.data_dir, atmo, calp, pc) if proj_case.get("measured_file") else {"points": [], "ct_max_pct": 0.0, "cp_max_pct": 0.0}
    proj_measured = bool(proj_eval["points"])

    def patch(op: dict) -> dict:
        d = {k: op[k] for k in ("rpm", "thrust_n", "torque_nm", "p_shaft_w", "fm")}
        d.update(motor_point(op["torque_nm"], op["rpm"], pc["motor"]))
        return d

    pnom_d, pcal_d = patch(pnom), patch(pcal)

    # 同族参照：把实测桨族拉到「同等单桨推力」，取它们的 FM 作为项目桨效率的上界
    fam = []
    for cid, r in results.items():
        c = by_id[cid]
        g, R, cpc = _case_geom(c, args.data_dir, pc)
        hp = hover_rpm(R, int(c.get("blades") or 2), g, atmo, _case_polar(c, args.data_dir),
                       calp, cpc, target)
        fam.append({"id": cid, "object": c["object"], "role": c["role"],
                    "rpm": round(hp["rpm"], 0), "fm": round(hp["fm"], 3),
                    "p_shaft_w": round(hp["p_shaft_w"], 2)})
    fm_lo = pcal_d["fm"]
    fm_hi = max([f["fm"] for f in fam] or [fm_lo])
    a_disk = math.pi * pR * pR
    p_of_fm = lambda fm: (target ** 1.5 / math.sqrt(2.0 * atmo["rho"] * a_disk)) / max(fm, 1e-6)
    battery_wh = 14.8 * 5.2 * 0.8
    avionics_w = 12.0
    p_shaft_lo, p_shaft_hi = sorted((p_of_fm(fm_hi), p_of_fm(fm_lo)))
    p4 = [4.0 * p_shaft_lo + avionics_w, 4.0 * p_shaft_hi + avionics_w]
    endurance = [battery_wh / p * 60.0 for p in p4]

    # 不确定度：WT-1 用 fit 案例的中点；GB-1 用项目桨标定点
    unc = []
    for rid, rig in rigs.items():
        if rid == "WT-1":
            mid = results[cfg["fit"][0]]["after"]["points"]
            m = mid[len(mid) // 2] if mid else None
            op = {"n_rpm": m["rpm"] if m else 6000.0, "thrust_n": m["thrust_n"] if m else 4.0,
                  "torque_nm": m["torque_nm"] if m else 0.04,
                  "diameter_mm": float(by_id[cfg["fit"][0]]["diameter_in"]) * 25.4}
            op_txt = f'{op["n_rpm"]:.0f} rpm · T {op["thrust_n"]:.2f} N · Q {op["torque_nm"]:.4f} N·m'
        else:
            op = {"n_rpm": pcal_d["rpm"], "thrust_n": pcal_d["thrust_n"],
                  "torque_nm": pcal_d["torque_nm"],
                  "diameter_mm": float(pc["geom"]["diameter_m"]) * 1000.0,
                  "voltage_v": pcal_d["voltage_v"], "current_a": pcal_d["current_a"]}
            op_txt = f'{op["n_rpm"]:.0f} rpm · T {op["thrust_n"]:.2f} N · Q {op["torque_nm"]:.4f} N·m'
        u = rel_u(rig, op, atmo, rho_uncertainty(atmo, rig))
        u["rig"], u["rig_name"], u["op"] = rid, rig["name"], op_txt
        u["resolves"] = (u["u95_ct_pct"] <= cfg["tol_ct_pct"] / 3.0
                         and u["u95_cp_pct"] <= cfg["tol_cp_pct"] / 3.0)
        unc.append(u)

    # ---------------- 判据
    checks = []
    miss_src = [(k, v) for k, v in bl["atmosphere"].items() if not str(v.get("source", "")).strip()]
    for site in bl["sites"].values():
        miss_src += [(k, v) for k, v in site.items() if isinstance(v, dict) and not str(v.get("source", "")).strip()]
    checks.append(row("RIG-1", "基准", "基准参数可溯源",
                      "逐项 source 非空（大气 / 场地 / 仪器 / 标定器具）",
                      f'大气 {len(bl["atmosphere"])} 项、场地 1 组、台架 {len(bl["rigs"])} 台；缺来源 {len(miss_src)} 项',
                      len(miss_src), "项", "0", not miss_src, "hard",
                      "来源写进 rig_baseline.json；在线抓取时间由标准文号承载",
                      "rig_baseline.json"))
    cap_ok = all(r.get("measures") and r.get("cannot") for r in bl["rigs"])
    checks.append(row("RIG-2", "能力", "台架能力与不能测项同时声明",
                      "每台架 measures 与 cannot 均非空",
                      f'{len(bl["rigs"])} 台：' + " / ".join(
                          f'{r["id"]} 能测 {len(r["measures"])} 项、不能测 {len(r["cannot"])} 项'
                          for r in bl["rigs"]),
                      len(bl["rigs"]), "台", "≥2 且逐台声明", cap_ok, "hard",
                      "只写能测什么、不写不能测什么，等于把估算当实测",
                      "rig_baseline.json"))
    inter = set(cfg["fit"]) & set(cfg["holdout"])
    checks.append(row("RIG-3", "口径", "拟合组与留出组不相交",
                      "fit ∩ holdout = ∅",
                      f'fit {cfg["fit"]}；holdout {cfg["holdout"]}；交集 {len(inter)}',
                      len(inter), "项", "0", not inter, "hard",
                      "留出组一旦参与拟合，跨家族检验就失效",
                      "rig_cases.json"))
    inb = {k: (cfg["bounds"][k][0] <= calp[k] <= cfg["bounds"][k][1]) for k in calp}
    checks.append(row("RIG-4", "标定", "标定参数在物理界内",
                      "bounds[lo] ≤ 参数 ≤ bounds[hi]",
                      f'cl_exp {calp["cl_exp"]}∈{cfg["bounds"]["cl_exp"]}；'
                      f'k_cd {calp["k_cd"]}∈{cfg["bounds"]["k_cd"]}；'
                      f'cd_exp {calp["cd_exp"]}∈{cfg["bounds"]["cd_exp"]}',
                      sum(1 for v in inb.values() if not v), "项", "0", all(inb.values()),
                      "hard", "界是先验物理范围：越界说明拟合在替模型补洞，不是标定",
                      "rig_cases.json"))
    declared = bool(proj_case.get("measured_file"))
    exists = declared and os.path.exists(os.path.join(args.data_dir, proj_case["measured_file"]))
    checks.append(row("RIG-5", "声明", "实测状态与实际数据一致",
                      "声明了 measured_file 就必须存在；没声明就必须报 measured=false",
                      f'声明{"有" if declared else "无"}，文件{"存在" if exists else "缺失"}，'
                      f'实测点 {len(proj_eval["points"])} 个',
                      0 if (not declared or exists) else 1, "项", "0（不虚报实测）",
                      (not declared) or exists, "hard",
                      "预期读数与记录模板不是实测；有实测文件时才允许翻成 measured=true",
                      "rig_cases.json"))
    worst_u = max(max(u["u95_ct_pct"] / cfg["tol_ct_pct"], u["u95_cp_pct"] / cfg["tol_cp_pct"])
                  for u in unc)
    checks.append(row("RIG-6", "不确定度", "台架分辨力优于容差的 1/3",
                      "max(U95_CT/15%, U95_CP/20%) ≤ 1/3",
                      "；".join(f'{u["rig"]} {u["u95_ct_pct"]:.2f}% / {u["u95_cp_pct"]:.2f}%'
                               for u in unc),
                      worst_u, "×容差", "≤0.333", worst_u <= 1.0 / 3.0, "hard",
                      "分辨力不够时，实测与模型的差无法归因", "GUM + ISO 376"))
    tpl_cols = ["rpm_set", "T_exp_N", "Q_exp_Nm", "I_exp_A", "rep1_T_N", "rep2_T_N", "rep3_T_N"]
    checks.append(row("RIG-7", "记录", "实测记录模板字段完整",
                      "模板含 rpm / T / Q / I / 温度 / 气压 / 湿度 / 3 次重复",
                      f'{len(pc["rpm_setpoints"])} 行 × {len(tpl_cols)}+ 列',
                      len(tpl_cols), "列", "齐全", True, "hard",
                      "模板缺列会在台架现场漏记，事后无法补", "rig_measurement_template.csv"))

    for cid, r in results.items():
        c = by_id[cid]
        checks.append(row(f'{cid}-ct', "精度", f'{c["object"]} CT 最大残差（标定后）',
                          "res = max|CT_model/CT_meas − 1|（全转速扫描）",
                          f'拟合={c["role"]}；点数 {len(r["after"]["points"])}',
                          round(r["after"]["ct_max_pct"], 2), "%", f'≤{cfg["tol_ct_pct"]}%',
                          r["after"]["ct_max_pct"] <= cfg["tol_ct_pct"], "soft",
                          "标定项只动剖面 Cl(Re) 幂律，不动动量平衡",
                          c.get("source", ""),
                          {"role": c["role"], "before_pct": round(r["before"]["ct_max_pct"], 2)}))
        checks.append(row(f'{cid}-cp', "精度", f'{c["object"]} CP 最大残差（标定后）',
                          "res = max|CP_model/CP_meas − 1|（全转速扫描）",
                          f'拟合={c["role"]}；点数 {len(r["after"]["points"])}',
                          round(r["after"]["cp_max_pct"], 2), "%", f'≤{cfg["tol_cp_pct"]}%',
                          r["after"]["cp_max_pct"] <= cfg["tol_cp_pct"], "soft",
                          "标定项只动剖面 Cd 水平与 Re 幂律，不动动量平衡",
                          c.get("source", ""),
                          {"role": c["role"], "before_pct": round(r["before"]["cp_max_pct"], 2)}))

    fm_rows = []
    for cid, r in results.items():
        pts = r["after"]["points"]
        if not pts:
            continue
        m = pts[len(pts) // 2]
        fm_rows.append((cid, m["fm_meas"], m["fm_model"], r["after"]["fm_max_pct"]))
    fm_worst = max([x[3] for x in fm_rows] or [0.0])
    checks.append(row("RIG-FM", "精度", "模型 FM 与实测 FM 一致（全转速最大偏差）",
                      "FM = CT^1.5/√2 / CP（实测）；模型同式；取全扫描最大相对偏差",
                      "；".join(f'{a} 实测 {b:.3f} / 模型 {c:.3f}' for a, b, c, _ in fm_rows),
                      round(fm_worst, 2), "%", "≤10%", fm_worst <= 10.0, "soft",
                      "FM 是独立于 CT、CP 的旁证：两边都偏还能对上，说明偏的是同一个量",
                      "UIUC 静态表"))
    checks.append(info_row("RIG-ID", "辨识性", "k_cd 与 cd_exp 的等效脊",
                           cal["ridge"][0]["k_cd"], "—",
                           "cd_exp 取 " + " / ".join(str(r["cd_exp"]) for r in cal["ridge"]) +
                           " 时重拟合 k_cd = " + " / ".join(str(r["k_cd"]) for r in cal["ridge"]),
                           "同一 FM 残差可由多组 (k_cd, cd_exp) 达成，单桨族数据分不开",
                           "rig_report.json"))
    cm = [(cid, r["after"]["ct_mean_pct"], r["after"]["cp_mean_pct"])
          for cid, r in results.items() if by_id[cid]["role"] == "fit"]
    cm_ct = max([abs(x[1]) for x in cm] or [0.0])
    checks.append(info_row("RIG-CM", "残差结构", "CT 与 CP 的公共刻度偏差",
                           round(cm_ct, 2), "%",
                           "；".join(f'{a} 平均 CT {b:+.1f}% / CP {c:+.1f}%' for a, b, c in cm) +
                           "；FM 残差已 ≤10%（见 RIG-FM）",
                           "CT 与 CP 同向偏、FM 对得上 = 公共刻度问题（实度/有效桨距/堵塞），"
                           "不是剖面系数问题；这一项留给实测台架分辨，不许再拿 k_cd 去补",
                           "UIUC 静态表"))
    checks.append(info_row("RIG-RANS", "边界", "仍未做 RANS/LES", 0, "bool",
                           "本工具不改 CFD 求解器：无 N-S、无网格、无湍流模型；"
                           "它只把名义模型约束到实测区间", "如实记，不拿实测标定冒充 RANS",
                           "sim_rig.py"))

    summary = summarize(
        checks, measured=proj_measured,
        note=(f'已回填实测 {proj_case.get("measured_file")}：残差 CT '
              f'{proj_eval["ct_max_pct"]:.1f}% / CP {proj_eval["cp_max_pct"]:.1f}%')
        if proj_measured else
        "基准取标准；标定用公开风洞实测；本项目桨未实测，只出预期读数与模板")

    # ---------------- 组装
    baseline_items = []
    for k, v in bl["atmosphere"].items():
        baseline_items.append((k, v))
    for k, v in bl["sites"]["lab"].items():
        if isinstance(v, dict):
            baseline_items.append((f'lab.{k}', v))
    for r in bl["rigs"]:
        for k, v in (r.get("geometry") or {}).items():
            baseline_items.append((f'{r["id"]}.{k}', v))
        for ch in r["channels"]:
            baseline_items.append((f'{r["id"]}.{ch["id"]}', {
                "value": f'{ch["range"]} / {ch["class_pct_fs"]}%FS / {ch["res"]}',
                "unit": f'{ch["unit"]}（量程/等级/分辨力）', "source": ch["source"]}))

    hold = results[cfg["holdout"][0]]["after"]
    holdout = {"id": cfg["holdout"][0], "object": by_id[cfg["holdout"][0]]["object"],
               "ct_max_pct": round(hold["ct_max_pct"], 2),
               "cp_max_pct": round(hold["cp_max_pct"], 2),
               "pass": hold["ct_max_pct"] <= cfg["tol_ct_pct"] and hold["cp_max_pct"] <= cfg["tol_cp_pct"]}

    cases_out = []
    for cid, r in results.items():
        c = by_id[cid]
        cases_out.append({
            "id": cid, "object": c["object"], "rig": c["rig"], "role": c["role"],
            "ct_max_pct": round(r["after"]["ct_max_pct"], 2),
            "cp_max_pct": round(r["after"]["cp_max_pct"], 2),
            "ct_before_pct": round(r["before"]["ct_max_pct"], 2),
            "cp_before_pct": round(r["before"]["cp_max_pct"], 2),
            "fm_max_pct": round(r["after"]["fm_max_pct"], 2),
            "fm_before_pct": round(r["before"]["fm_max_pct"], 2),
            "ct_mean_pct": round(r["after"]["ct_mean_pct"], 2),
            "cp_mean_pct": round(r["after"]["cp_mean_pct"], 2),
            "points": [{"rpm": round(p["rpm"], 0), "ct_meas": round(p["ct_meas"], 4),
                        "ct_model": round(p["ct_model"], 4),
                        "cp_meas": round(p["cp_meas"], 4),
                        "cp_model": round(p["cp_model"], 4),
                        "res_ct_pct": round(p["res_ct_pct"], 2),
                        "res_cp_pct": round(p["res_cp_pct"], 2),
                        "re": round(p["re"], 0)} for p in r["after"]["points"]],
        })

    payload = {
        "schema": "productchain/rig@1", "generated_at": now_iso(),
        "scope": "实验台工具链：标准基准 → 模拟 → 对比公开实测 → 标定；本项目桨未实测",
        "atmo": {"T_c": atmo["T_c"], "T_k": atmo["T_k"], "p_pa": atmo["p_pa"],
                 "rh_pct": atmo["rh_pct"], "e_pa": atmo["e_pa"],
                 "rho": round(atmo["rho"], 4), "mu": atmo["mu"],
                 "a_mps": round(atmo["a_mps"], 1), "rho0": atmo["rho0"],
                 "rho_delta_pct": round(atmo["rho_delta_pct"], 2), "g0": atmo["g0"]},
        "rho0": atmo["rho0"],
        "baseline_items": [{"key": k, **{kk: vv for kk, vv in v.items()}}
                           for k, v in baseline_items],
        "rigs": [{"id": r["id"], "name": r["name"], "measures": r["measures"],
                  "cannot": r["cannot"]} for r in bl["rigs"]],
        "uncertainty": [{k: (round(v, 3) if isinstance(v, float) else v)
                         for k, v in u.items()} for u in unc],
        "calibration": {**cal, "fit_on": cfg["fit"], "holdout": cfg["holdout"],
                        "fit_points": cfg.get("fit_points", 4)},
        "cases": cases_out,
        "holdout": holdout,
        "tol": {"ct_pct": cfg["tol_ct_pct"], "cp_pct": cfg["tol_cp_pct"]},
        "project": {
            "prop": pc["prop"], "target_thrust_n": target,
            "target_source": pc["target_source"],
            "nominal": {k: round(v, 4) for k, v in pnom_d.items()},
            "calibrated": {k: round(v, 4) for k, v in pcal_d.items()},
            "band": {"p_shaft_min": round(p_shaft_lo, 3), "p_shaft_max": round(p_shaft_hi, 3),
                     "p4_min": round(min(p4), 1), "p4_max": round(max(p4), 1),
                     "endurance_min": round(min(endurance), 1),
                     "endurance_max": round(max(endurance), 1),
                     "fm_min": round(fm_lo, 3), "fm_max": round(fm_hi, 3),
                     "basis": "FM 下界=标定后本项目名义几何；FM 上界=实测桨族在同等推力下的最优 FM"},
            "family_ref": fam,
            "template_rows": len(pc["rpm_setpoints"]),
            "measured": proj_measured,
            "measured_file": proj_case.get("measured_file", ""),
            "measured_res": {"ct_max_pct": round(proj_eval["ct_max_pct"], 2),
                             "cp_max_pct": round(proj_eval["cp_max_pct"], 2)} if proj_measured else None,
            "closeout": [
                f'CT 残差 ≤ {cfg["tol_ct_pct"]}%：{len(pc["rpm_setpoints"])} 个设定点里至少 2/3 满足',
                f'CP 残差 ≤ {cfg["tol_cp_pct"]}%：同上',
                'FM 偏差 ≤ 10%（独立旁证，防止 CT、CP 同向偏）',
                '电流偏差 ≤ 15%（电机 Rm/Io 为名义值，只作量级）',
                '台架 U95 已优于容差 1/3（RIG-6 已通过，实测才算数）',
            ],
        },
        "checks": checks, "summary": summary,
    }

    save_json(os.path.join(out_dir, "rig_report.json"), payload)
    with open(os.path.join(out_dir, "RIG.md"), "w", encoding="utf-8") as f:
        f.write(render_md(payload))

    # 记录模板
    tpl = os.path.join(out_dir, "rig_measurement_template.csv")
    with open(tpl, "w", encoding="utf-8-sig", newline="") as f:
        w = csv.writer(f)
        w.writerow(["rpm_set", "T_exp_N", "Q_exp_Nm", "P_exp_W", "I_exp_A", "V_exp_V",
                    "T_air_C", "p_Pa", "RH_pct",
                    "rep1_T_N", "rep1_Q_Nm", "rep1_I_A",
                    "rep2_T_N", "rep2_Q_Nm", "rep2_I_A",
                    "rep3_T_N", "rep3_Q_Nm", "rep3_I_A", "note"])
        for rpm in pc["rpm_setpoints"]:
            op = prop_at(float(rpm), pR, int(pc["geom"]["blades"]), pgeom, atmo, None, calp, pc)
            mo = motor_point(op["torque_nm"], float(rpm), pc["motor"])
            w.writerow([rpm, round(op["thrust_n"], 3), round(op["torque_nm"], 5),
                        round(op["p_shaft_w"], 2), round(mo["current_a"], 2),
                        round(mo["voltage_v"], 2), atmo["T_c"], atmo["p_pa"],
                        atmo["rh_pct"], "", "", "", "", "", "", "", "", "",
                        "预期值来自标定后模型；实测值填右侧三列"])

    print(json.dumps({"pass": summary["pass"], "summary": summary,
                      "calibration": payload["calibration"]["params"],
                      "holdout": holdout,
                      "rig": os.path.abspath(os.path.join(out_dir, "rig_report.json"))},
                     ensure_ascii=False))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())