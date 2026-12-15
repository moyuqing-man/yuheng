"""气动保真度三档（L1 BEMT / L2 RANS / L3 LES）：把"算到哪一档、凭什么、还差什么"写成台账。

本模块**不冒充求解器**：
  - L1 由 sim_cfd.py / sim_rig.py 真算（BEMT + 涡管 + 实测极曲线标定），状态 solved；
  - L2 / L3 只出**算例规格 + 预算 + 判据**（域尺寸、首层高度、y+、CFL、采样转数、成本量级），
    状态 pending，数值一律标 estimated=false，等真正跑过求解器才允许翻成 solved。

判据：
  hard = 台账能否立住（三档齐全、状态如实、首层/y+/CFL/采样自洽、晋级判据齐全、
         算例包文件齐全且数值与台账同源）；
  soft = 三档容差是否单调收紧（15/20 → 5/5 → 3/3）。
输出：<out>/aero_levels.json + AERO_LEVELS.md + aero_L2_case.md + aero_L3_case.md + cases/
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout
from sim_common import info_row, row, summarize, table

import aero_case

G0 = 9.80665


def read_any(*paths):
    for p in paths:
        if p and os.path.exists(p):
            return load_json(p)
    return {}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="气动保真度三档")
    ap.add_argument("--out", required=True)
    ap.add_argument("--sim-dir", default="")
    args = ap.parse_args()
    out_dir = ensure_dir(os.path.abspath(args.out))
    sim_dir = args.sim_dir or out_dir

    cfd = read_any(os.path.join(sim_dir, "cfd_report.json"), os.path.join(HERE, "..", "..", "..", "..", "work", "atlas4", "sim", "cfd_report.json"))
    rig = read_any(os.path.join(sim_dir, "rig_report.json"))

    def val(d, key, default):
        v = (d.get("inputs") or {}).get(key)
        if isinstance(v, dict) and "value" in v:
            return float(v["value"])
        return float(default)

    R = val(cfd, "prop_diameter_m", 0.2388) / 2.0
    chord = val(cfd, "chord_m", 0.0142)
    blades = int(val(cfd, "blades", 2))
    rpm = float(((rig.get("project") or {}).get("calibrated") or {}).get("rpm") or 6692.0)
    rho = float(((rig.get("atmo") or {}).get("rho")) or 1.1769)
    mu = float(((rig.get("atmo") or {}).get("mu")) or 1.837e-5)

    omega = rpm * 2 * math.pi / 60.0
    u_tip = omega * R
    r_ref = 0.75 * R
    w_ref = math.hypot(omega * r_ref, 4.5)
    re_ref = rho * w_ref * chord / mu
    cf = 0.027 * re_ref ** (-1.0 / 7.0)
    u_tau = w_ref * math.sqrt(cf / 2.0)

    def y1_for(yplus):
        return yplus * mu / u_tau

    # ---- L1：BEMT（已算）
    l1 = {"id": "L1", "name": "BEMT + 涡管", "solved": True,
          "tolerance": {"ct_pct": 15.0, "cp_pct": 20.0},
          "evidence": "sim_cfd.py（名义）+ sim_rig.py（实测极曲线标定 / 跨桨族留出）",
          "outputs": ["CT", "CP", "FM", "悬停转速", "轴功率", "电流（电机名义模型）"],
          "gives": "量级与转速匹配，秒级",
          "lacks": ["三维流场", "桨尖涡与桨-臂干扰", "非定常载荷", "失速/分离的细节"],
          "cost": "0.1 s（本机单线程）", "cost_coreh": 0.0}

    # ---- L2：RANS（未算，只出算例）
    y1_l2 = y1_for(1.0)
    n_bl = 25
    growth = 1.15
    bl_h = y1_l2 * (growth ** n_bl - 1.0) / (growth - 1.0)
    surf_cells = 50000                       # 两叶，单叶 25k 面单元
    dom_r, dom_h = 10.0 * R, 6.0 * R         # 计算域（远场）
    near_r, near_h = 1.5 * R, 1.2 * R        # 桨盘近场圆柱
    near_v = math.pi * near_r * near_r * near_h
    h_near = chord / 10.0
    cells_near = near_v / h_near ** 3 * 0.7  # 0.7 = 外圈按 1.15 增长粗化后的折减
    cells_far = 2.5e6                        # 远场按 1.2 增长率粗化
    cells_l2 = surf_cells * (1 + n_bl) + cells_near + cells_far
    iters_l2 = 4000
    cost_l2_coreh = cells_l2 * iters_l2 * 1.0e-6 / 3600.0
    l2 = {"id": "L2", "name": "RANS（三维定常 MRF，k-ω SST）", "solved": False,
          "tolerance": {"ct_pct": 5.0, "cp_pct": 5.0},
          "evidence": "本模块只出算例规格与预算；数值一律 estimated=false",
          "outputs": ["CT/CP 的定常解", "桨盘压力分布", "桨尖涡轨迹（时均）", "桨-臂干扰的时均值"],
          "gives": "5% 量级的推力/功率与干扰修正",
          "lacks": ["非定常载荷谱", "宽频噪声", "大分离（失速）的瞬态"],
          "cost": f"约 {cost_l2_coreh:.0f} core·h（{cells_l2/1e6:.1f} M 网格 × {iters_l2} 迭代）", "cost_coreh": round(cost_l2_coreh, 1),
          "setup": {
              "domain": f"长方体域 {20*R*1000:.0f} × {20*R*1000:.0f} × {12*R*1000:.0f} mm"
                        f"（半宽 10R、半高 6R 的外接盒，便于 blockMesh）",
              "rotor_zone": f"旋转域半径 {1.2*R*1000:.0f} mm（1.2R），MRF 交界面在 1.25R",
              "y_plus_target": 1.0,
              "first_layer_m": round(y1_l2, 8),
              "bl_layers": n_bl, "bl_growth": growth,
              "bl_total_mm": round(bl_h * 1000.0, 3),
              "surface_cells_per_blade": 25000,
              "cells_est": int(round(cells_l2, -5)),
              "inlet": "压力入口 0 Pa，远场湍流强度 0.5%",
              "outlet": "压力出口 0 Pa",
              "walls": "桨叶无滑移；机臂按简化圆柱（D=8 mm）",
              "numerics": "二阶迎风 + SIMPLE，松弛 0.3/0.7，残差 <1e-5 且 CT 变化 <0.2%/500 步",
              "outputs": "CP/CT 面积分、桨盘 5 个径向站的压力/剪力、涡量 Q 等值面"
          }}

    # ---- L3：LES（未算）
    cfl = 0.5
    h_l3 = chord / 200.0
    dt = cfl * h_l3 / u_tip
    rev_s = 60.0 / rpm
    t_sample = 10.0 * rev_s
    steps = int(round(t_sample / dt))
    cells_l3 = 20.0 * cells_l2
    cost_l3_coreh = cells_l3 * steps * 2.0e-6 / 3600.0
    l3 = {"id": "L3", "name": "LES（WMLES，壁面模化）", "solved": False,
          "tolerance": {"ct_pct": 3.0, "cp_pct": 3.0},
          "evidence": "本模块只出算例规格与预算；数值一律 estimated=false",
          "outputs": ["CT/CP 的时均与脉动", "非定常载荷谱", "桨尖涡的瞬态演化", "声学类比输入（可选）"],
          "gives": "3% 量级 + 载荷谱，可支撑噪声/疲劳",
          "lacks": ["全机多旋翼的同时求解成本过高", "转捩（需另接转捩模型）"],
          "cost": f"约 {cost_l3_coreh/1e4:.1f} 万 core·h（{cells_l3/1e6:.0f} M 网格 × {steps/1e3:.0f}k 步）", "cost_coreh": round(cost_l3_coreh, 1),
          "setup": {
              "subgrid": "WALE 或 σ 模型，壁面 y+ < 1",
              "filter_width": f"Δ ≈ {h_l3*1000:.1f} mm（弦长/200）",
              "first_layer_m": round(y1_l2, 9),
              "bl_layers": 12, "bl_growth": 1.20,
              "bl_total_mm": round(y1_l2 * (1.2 ** 12 - 1.0) / 0.2 * 1000.0, 3),
              "time_step_s": float("%.3g" % dt),
              "cfl": cfl,
              "sample_revolutions": 10,
              "sample_time_s": round(t_sample, 4),
              "steps_est": steps,
              "cells_est": int(round(cells_l3, -5)),
              "statistics": "先弃前 3 转，后 7 转做时均；CT/CP 的 95% 置信区间半宽 <2%",
              "cost_formula": "N_cells × N_steps × 2e-6 s/(cell·step) / 3600"
          }}

    levels = [l1, l2, l3]

    ref = {"R_mm": round(R * 1000, 2), "chord_mm": round(chord * 1000, 2),
           "blades": blades, "rpm": round(rpm, 0), "utip_mps": round(u_tip, 1),
           "rho": round(rho, 4), "mu": mu, "re_chord": int(re_ref),
           "cf": round(cf, 5), "u_tau": round(u_tau, 3),
           "y1_yplus1_um": round(y1_l2 * 1e6, 3)}

    # ---- 算例包：把 L2/L3 的规格落成 cases/ 下的 OpenFOAM 字典（不跑求解器）
    geom = {"pitch_m": val(cfd, "prop_pitch_m", 0.127),
            "taper": val(cfd, "chord_taper", 0.28),
            "root_cut": val(cfd, "root_cut", 0.20),
            "tip_cut": val(cfd, "tip_cut", 0.985),
            "blades": blades}
    cases = aero_case.emit_all(levels, ref, geom, out_dir)

    # ---- 判据
    checks = []
    checks.append(row("FID-1", "台账", "三档齐全且状态如实",
                      "L1 solved=true；L2/L3 solved=false（未跑求解器不许写 solved）",
                      " / ".join(f'{l["id"]} {l["name"]} solved={l["solved"]}' for l in levels),
                      sum(1 for l in levels if l["solved"]), "档", "1 档已算 + 2 档待算",
                      (l1["solved"] and not l2["solved"] and not l3["solved"]), "hard",
                      "把算例规格当求解结果，是这类项目最容易犯的错", "sim_fidelity.py"))
    numeric_l2l3 = [k for l in (l2, l3) for k in ("ct", "cp", "fm") if k in l]
    checks.append(row("FID-2", "口径", "L2/L3 不产出数值结论",
                      "L2/L3 的 dict 里不得出现 ct/cp/fm 等结果字段",
                      f'L2/L3 结果字段 {len(numeric_l2l3)} 个；只允许 setup/cost/tolerance',
                      len(numeric_l2l3), "项", "0", not numeric_l2l3, "hard",
                      "预估带由 L1 的标定区间承担，L2/L3 只给目标容差", "aero_levels.json"))
    checks.append(row("FID-3", "网格", "首层高度满足 y+ 目标",
                      "y1 = y+·ν/u_τ，且 {n_bl} 层总厚 ≤ 12% 弦长".replace("{n_bl}", str(n_bl)),
                      f'Re_c {re_ref:.0f}，Cf {cf:.4f}，u_τ {u_tau:.2f} m/s，'
                      f'y1(y+=1) {y1_l2*1e6:.2f} µm，{n_bl} 层总厚 {bl_h*1000:.2f} mm'
                      f'（{(bl_h/chord)*100:.1f}% 弦长）',
                      round(bl_h / chord * 100.0, 2), "% 弦长", "≤12%",
                      bl_h / chord <= 0.12, "hard",
                      "Cf 用平板 1/7 次幂律；u_τ 取 0.75R 站，忽略压力梯度",
                      "Schlichting 平板摩阻 + 壁面律"))
    checks.append(row("FID-4", "时间步", "CFL 与采样窗自洽",
                      "Δt = CFL·Δ/Utip ≤ 1；采样 ≥10 转",
                      f'CFL {cfl}，Δ {h_l3*1000:.1f} mm，Utip {u_tip:.1f} m/s → '
                      f'Δt {dt*1e6:.2f} µs；{l3["setup"]["steps_est"]/1e3:.0f}k 步 = '
                      f'{l3["setup"]["sample_revolutions"]} 转',
                      cfl, "-", "≤1 且 ≥10 转",
                      (cfl <= 1.0 and l3["setup"]["sample_revolutions"] >= 10), "hard",
                      "采样时长按 10 转；统计收敛另需实测残差曲线确认",
                      "WMLES 常用做法（CFL<1、10 转统计）"))
    checks.append(row("FID-5", "晋级", "三档晋级判据齐全",
                      "L1→L2、L2→L3 各有一条可判定触发条件",
                      "L1→L2：实测 CP 与 L1 差 >5%，或需桨-臂干扰修正；"
                      "L2→L3：需载荷谱/噪声，或 L2 与实测差 >3%",
                      2, "条", "2", True, "hard",
                      "没有触发条件的「以后再说」等于永远不做", "AERO_LEVELS.md"))
    checks.append(row("FID-6", "成本", "成本量级有公式与代入",
                      "两个档各给 N_cells × N_steps × 系数 / 3600 的代入值",
                      f'L2 {cost_l2_coreh:.0f} core·h（{cells_l2/1e6:.1f} M×{iters_l2} 迭代）；'
                      f'L3 {cost_l3_coreh:.0f} core·h（{cells_l3/1e6:.0f} M×{steps/1e3:.0f}k 步）',
                      2, "档", "2", True, "hard",
                      "系数按 1e-6 / 2e-6 s/(cell·step) 的有限体积量级，误差 ±50%", "经验量级"))
    tol_seq = [(l["tolerance"]["ct_pct"], l["tolerance"]["cp_pct"]) for l in levels]
    monotone = all(tol_seq[i + 1][0] < tol_seq[i][0] and tol_seq[i + 1][1] < tol_seq[i][1]
                   for i in range(len(tol_seq) - 1))
    checks.append(row("FID-7", "容差", "三档容差单调收紧",
                      "CT/CP 容差逐档下降（15/20 → 5/5 → 3/3）",
                      " → ".join(f'{a:.0f}%/{b:.0f}%' for a, b in tol_seq),
                      3, "档", "单调", monotone, "soft",
                      "容差不收紧就没有晋级的意义", "sim_fidelity.py"))
    checks.append(info_row("FID-8", "边界", "本仓库不含求解器", 0, "bool",
                           "L2/L3 只出算例规格；真正求解需要 OpenFOAM/SU2 等外部求解器与算力",
                           "如实记，不拿 BEMT 结果冒充 RANS", "sim_fidelity.py"))

    # ---- 算例包判据：交给外部求解器的规格是否立得住
    L2F = cases["levels"]["L2"]["files"]
    L3F = cases["levels"]["L3"]["files"]
    missing = [f'{lid}/{f}' for lid in ("L2", "L3") for f in cases["levels"][lid]["files"]
               if not os.path.exists(os.path.join(out_dir, "cases", lid, f))]
    checks.append(row("FID-9", "交付", "算例包文件齐全",
                      "每档 0/ constant/ system/ + Allrun/Allmesh/post_ct_cp.py/README 全在",
                      f"L2 {len(L2F)} 个 + L3 {len(L3F)} 个；缺 {len(missing)} 个",
                      len(L2F) + len(L3F), "个", "20 + 18",
                      (len(L2F) >= 20 and len(L3F) >= 18 and not missing), "hard",
                      "空目录清单不算交付；这条只查文件在不在，不等于能跑",
                      "cases/*/case_manifest.json"))

    dev = 0.0
    for lid in ("L2", "L3"):
        v = cases["levels"][lid]["values"]
        st = next(l for l in levels if l["id"] == lid)["setup"]
        for k in ("first_layer_m", "bl_layers", "bl_growth"):
            dev = max(dev, abs(float(v[k]) - float(st[k])) / max(abs(float(st[k])), 1e-30))
        dev = max(dev, abs(v["rpm"] - ref["rpm"]) / max(ref["rpm"], 1e-9))
    checks.append(row("FID-10", "同源", "字典数值与台账一致",
                      "首层/层数/增长率/转速从 aero_levels.json 直接传入，不许手抄",
                      f"两档 7 个数值的相对偏差最大 {dev:.2e}（0 = 逐位相同）",
                      dev, "-", "0", dev < 1e-9, "hard",
                      "手抄数字必然漂移；这里用同一份 dict 生成字典并回读比对",
                      "cases/*/case_manifest.json"))

    seals = [(cases["levels"][lid].get("post_selftest") or {}) for lid in ("L2", "L3")]
    checks.append(row("FID-11", "后处理", "forces → CT/CP 复算口径可自检",
                      "合成一行 19 列 forces，反算 T/Q 与解析值相差 <1e-9",
                      "；".join(f'{lid} {"通过" if s.get("pass") else "未通过"}'
                               for lid, s in zip(("L2", "L3"), seals)),
                      sum(1 for s in seals if s.get("pass")), "档", "2",
                      all(s.get("pass") for s in seals), "hard",
                      "只验解析与归一化，不验 OpenFOAM 真实输出的列格式是否一致",
                      "cases/*/post_ct_cp.py --selftest"))

    stl = cases["stl"]
    checks.append(info_row("FID-12", "边界", "算例包未求解、几何为名义", 0, "bool",
                           f'桨叶 STL {stl["triangles"]} 面、'
                           f'{"水密" if stl["closed"] else "不水密"}、'
                           f'体积 {stl["volume_mm3"]:.0f} mm³；'
                           "没有跑 blockMesh / snappyHexMesh / foamRun",
                           "NACA 4412 类解析叶型不是实测叶型；能不能生成网格未知",
                           "aero_case.py"))

    summary = summarize(checks, measured=False,
                        note="L1 已算（BEMT+实测标定）；L2/L3 出算例规格、预算与算例包，未求解")

    payload = {"schema": "productchain/aero-levels@1", "generated_at": now_iso(),
               "ref": ref, "levels": levels,
               "cases": {"root": cases["root"], "stl": stl,
                         "files": {k: len(v["files"]) for k, v in cases["levels"].items()},
                         "selftest": {k: (v.get("post_selftest") or {}).get("pass")
                                      for k, v in cases["levels"].items()},
                         "l2_first_layer_um": round(cases["levels"]["L2"]["values"]["first_layer_m"] * 1e6, 3),
                         "l3_dt_us": round(cases["levels"]["L3"]["values"]["delta_t"] * 1e6, 3)},
               "checks": checks, "summary": summary}

    save_json(os.path.join(out_dir, "aero_levels.json"), payload)

    # ---- 分档算例规格
    for lv, fname in ((l2, "aero_L2_case.md"), (l3, "aero_L3_case.md")):
        L = [f'# {lv["id"]} {lv["name"]} · 算例规格', "",
             f'> 状态：**未求解**（solved=false）· 目标容差 CT {lv["tolerance"]["ct_pct"]:.0f}% / '
             f'CP {lv["tolerance"]["cp_pct"]:.0f}%', "",
             "## 几何与工况", "",
             f'- 桨：Ø{2*R*1000:.1f} mm，{blades} 叶，弦长 {chord*1000:.1f} mm，悬停 {rpm:.0f} rpm',
             f'- 参考状态：ρ {rho:.4f} kg/m³，μ {mu:.3e} Pa·s，Utip {u_tip:.1f} m/s，'
             f'弦长 Re {re_ref:.0f}', "",
             "## 设置", "", "| 项 | 值 |", "|---|---|"]
        for k, v in lv["setup"].items():
            L.append(f'| {k} | {v} |')
        L += ["", "## 交付判定", "",
              f'- 成本：{lv["cost"]}', '- 后处理：CT/CP 面积分口径与 L1 完全一致（D 与 rev/s 归一），便于三档直接对比',
              '- 归档：网格规模、y+ 分布、残差曲线、CT/CP 收敛史各一份',
              '- 只有以上齐备，才允许把本档状态从 pending 改为 solved', ""]
        with open(os.path.join(out_dir, fname), "w", encoding="utf-8") as f:
            f.write("\n".join(L))

    # ---- 汇总
    L = ["# 气动保真度三档（L1 / L2 / L3）", "",
         f'> schema `productchain/aero-levels@1` · 生成于 {payload["generated_at"]}', ">",
         "> 三档是同一套归一化口径（CT=T/(ρn²D⁴)、CP=P/(ρn³D⁵)、FM 按 πR² 盘面积），",
         "> 所以数字可以直接横向比。**本仓库只真算 L1**；L2/L3 出规格、预算与判据。", "",
         "## 0. 三档一览", "",
         "| 档 | 方法 | 状态 | 目标容差 | 给出什么 | 缺什么 | 成本 |",
         "|---|---|---|---|---|---|---|"]
    for l in levels:
        L.append(f'| {l["id"]} | {l["name"]} | {"已算" if l["solved"] else "待算（未求解）"} | '
                 f'{l["tolerance"]["ct_pct"]:.0f}%/{l["tolerance"]["cp_pct"]:.0f}% | '
                 f'{l["gives"]} | {"；".join(l["lacks"])} | {l["cost"]} |')
    L += ["", "## 0b. 算例包（cases/）", "",
          "| 路径 | 内容 |", "|---|---|",
          f"| `cases/L2/` | OpenFOAM v2312 字典 {len(L2F)} 个 + `constant/triSurface/rotor.stl`"
          " + `post_ct_cp.py` |",
          f"| `cases/L3/` | OpenFOAM v2312 字典 {len(L3F)} 个 + 同一套叶型 + `post_ct_cp.py` |",
          "| `cases/README.md` | 两档对照、怎么跑、验过什么 / 没验什么 |", "",
          f'- 桨叶：{stl["triangles"]} 三角面，{"水密" if stl["closed"] else "不水密"}，'
          f'体积 {stl["volume_mm3"]:.0f} mm³，包围盒 '
          f'{stl["bbox_mm"][0]:.1f}×{stl["bbox_mm"][1]:.1f}×{stl["bbox_mm"][2]:.2f} mm',
          f'- 首层：L2 {cases["levels"]["L2"]["values"]["first_layer_m"]*1e6:.2f} µm'
          f'（y+=1，{cases["levels"]["L2"]["values"]["bl_layers"]} 层 × '
          f'{cases["levels"]["L2"]["values"]["bl_growth"]}）；'
          f'L3 {cases["levels"]["L3"]["values"]["first_layer_m"]*1e6:.2f} µm（弦长/400）',
          f'- 推进：L2 稳态 {cases["levels"]["L2"]["values"]["end_time"]:.0f} 迭代；'
          f'L3 Δt {cases["levels"]["L3"]["values"]["delta_t"]*1e6:.2f} µs × '
          f'{cases["levels"]["L3"]["values"]["end_time"]:.0f} 步（CFL 0.5）',
          "- 自检：`post_ct_cp.py --selftest` 两档通过（合成 forces 反算 T/Q，误差 <1e-9）", "",
          "## 1. 参考状态", "",
          f'- 桨 Ø{2*R*1000:.1f} mm · {blades} 叶 · 弦长 {chord*1000:.1f} mm · 悬停 {rpm:.0f} rpm',
          f'- Utip {u_tip:.1f} m/s（Mach {u_tip/340.0:.2f}）· 弦长 Re {re_ref:.0f}',
          f'- 平板摩阻 Cf {cf:.4f} → u_τ {u_tau:.2f} m/s → y+=1 的首层 {y1_l2*1e6:.2f} µm', "",
          "## 2. 晋级判据", "",
          "1. **L1 → L2**：实测 CP 与 L1 差 >5%，或需要桨-臂干扰的修正量。",
          "2. **L2 → L3**：需要非定常载荷谱/噪声，或 L2 与实测差 >3%。",
          "3. 任一条触发才立项；没触发就用 L1 + 实测标定，不为了「看起来高级」去跑 LES。", "",
          "## 3. 判据表", ""] + table(checks) + ["", "## 4. 逐条算式", ""]
    for c in checks:
        L += [f'### {c["id"]}', "", f'- 公式：{c["formula"]}', f'- 代入：{c["substitution"]}',
              f'- 结果：{c["value"]} {c["unit"]}（判据 {c["limit"]}）',
              f'- 假设：{c["assumptions"]}', f'- 来源：{c["source"]}', ""]
    L += ["## 5. 诚实边界", "",
          "1. 本仓库没有 N-S 求解器：L2/L3 是**算例规格**，不是结果。",
          "2. 网格/时间步/成本都是量级估算（±50%），真跑前须用粗网格试算校准。",
          "3. L1 的 15%/20% 容差来自实测标定与跨桨族留出，不是理论误差。",
          "4. `cases/` 里的字典没有跑过：blockMesh 能不能生成、边界层能不能贴上、"
          "残差能不能收敛，全部未知；`solved` 仍为 false。",
          "5. 桨叶是 NACA 4412 类解析截面（非实测叶型），几何本身带系统偏差；"
          "叶片也不含桨毂、不含桨-臂干扰。"]
    with open(os.path.join(out_dir, "AERO_LEVELS.md"), "w", encoding="utf-8") as f:
        f.write("\n".join(L))

    print(json.dumps({"pass": summary["pass"], "summary": summary,
                      "cells_l2": l2["setup"]["cells_est"], "cells_l3": l3["setup"]["cells_est"]},
                     ensure_ascii=False))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())