"""公开案例实验台：拿公开参数跑模型，和独立公开实测/第三方发布值对账。

与其余 sim_* 的分工：
  - sim_*   = 给本项目自己的产品做估算（输入是本项目的设计假设）；
  - 本模块 = 给「外部已公开的机械」做复算（输入必须是可溯源的公开参数，
             参照值必须是另一份独立发布的实测/表值），用来证明模型本身没跑偏。

判据口径（与 sim_common 同一行 schema）：
  hard = 残差超出容差；soft = 趋势/量级；info = 只记录不判定。

输出：<out>/bench_report.json + <out>/BENCH.md
"""

from __future__ import annotations

import argparse
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import bench_models as bm
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout
from sim_common import info_row, row, summarize, table


def _num(case: dict, key: str) -> float:
    return float(case["params"][key]["value"])


def _src(case: dict, key: str) -> str:
    return case["params"][key]["source"]


def run_prop(case: dict, data_dir: str) -> tuple:
    """桨：BEMT 只吃几何，CT/CP 与风洞实测比。极曲线可切换名义 / 实测两版。"""
    R = _num(case, "diameter_in") * 0.0254 / 2.0
    blades = int(_num(case, "blades"))
    rpm = _num(case, "rpm")
    geom = bm.load_geom(os.path.join(data_dir, case["params"]["geom_file"]["value"]))
    static = bm.load_static(os.path.join(data_dir, case["params"]["static_file"]["value"]))
    polar = None
    if case["params"].get("polar_file"):
        polar = bm.load_polar(os.path.join(data_dir, case["params"]["polar_file"]["value"]))

    variants = {"nominal": bm.bemt_static(rpm, R, blades, geom, polar=None)}
    if polar:
        variants["measured"] = bm.bemt_static(rpm, R, blades, geom, polar=polar)
    return variants, bm.measured_static(rpm, R, static)


def run_spring(case: dict, data_dir: str) -> tuple:
    return bm.spring_rate(_num(case, "d_mm"),
                          case["params"].get("mean_d_mm", {}).get("value"),
                          _num(case, "active_coils"),
                          g_pa=_num(case, "g_gpa") * 1e9,
                          od_mm=_num(case, "od_mm")), {}


def run_leadscrew(case: dict, data_dir: str) -> tuple:
    return bm.leadscrew_torque(_num(case, "load_n"), _num(case, "lead_mm") / 1000.0,
                               _num(case, "d_mean_mm") / 1000.0, _num(case, "mu")), {}


def run_bolt(case: dict, data_dir: str) -> tuple:
    pred = bm.bolt_metrics(_num(case, "d_mm"), _num(case, "pitch_mm"),
                           case["params"]["prop_class"]["value"],
                           _num(case, "nut_factor"))
    return pred, {}


def check_cases(reg: dict, lib: dict, data_dir: str) -> dict:
    """案例库自检：参数齐不齐、来源有没有、参照独不独立、数据文件在不在。"""
    required = {
        "prop": ["rpm", "diameter_in", "blades", "geom_file", "static_file"],
        "bolt": ["d_mm", "pitch_mm", "prop_class", "nut_factor"],
        "spring": ["d_mm", "active_coils", "g_gpa"],
        "leadscrew": ["load_n", "lead_mm", "d_mean_mm", "mu"],
    }
    models = {m["kind"]: m for m in lib.get("models", [])}
    errors, warnings, rows = [], [], []
    for case in reg.get("cases", []):
        cid, kind = case["id"], case["kind"]
        p = case.get("params") or {}
        for k in required.get(kind, []):
            if k not in p:
                errors.append(f"{cid}: 缺必填参数 {k}")
        if kind == "spring" and not (("od_mm" in p) or ("mean_d_mm" in p)):
            errors.append(f"{cid}: 弹簧需要 od_mm 或 mean_d_mm")
        for k, v in p.items():
            if not str(v.get("source", "")).strip():
                errors.append(f"{cid}: 参数 {k} 无 source")
            fv = str(v.get("value", ""))
            if fv.endswith(".txt"):
                if not os.path.exists(os.path.join(data_dir, fv)):
                    errors.append(f"{cid}: 数据文件不存在 {fv}")
        if not case.get("reference"):
            errors.append(f"{cid}: 无参照值")
        for r in case.get("reference") or []:
            if not str(r.get("source", "")).strip():
                errors.append(f"{cid}: 参照 {r.get('key')} 无 source")
            if r.get("source") in {v.get("source") for v in p.values()}:
                errors.append(f"{cid}: 参照 {r.get('key')} 与参数同源")
        m = models.get(kind)
        if not m:
            errors.append(f"{cid}: 案例类型 {kind} 未在案例库登记")
        elif cid not in (m.get("calibrated_by") or []):
            warnings.append(f"{cid}: 模型 {m['model']} 未把该案例记进 calibrated_by")
        rows.append({"id": cid, "kind": kind, "object": case["object"],
                     "tier": case.get("tier"), "refs": len(case.get("reference") or []),
                     "params": len(p)})

    calibrated = [m["kind"] for m in models.values() if m.get("status") == "calibrated"]
    gaps = [{"domain": c["domain"], "missing": c["missing"]} for c in lib.get("coverage", [])]
    return {"errors": errors, "warnings": warnings, "cases": rows,
            "models_total": len(models), "models_calibrated": calibrated,
            "coverage": gaps, "pass": not errors}


def render_library(fp, chk: dict) -> None:
    fp.write("\n## 案例库\n\n")
    fp.write(f"- 库内模型 {chk['models_total']} 个，已标定 {len(chk['models_calibrated'])} 个："
             f"{', '.join(chk['models_calibrated'])}\n")
    fp.write(f"- 案例 {len(chk['cases'])} 条，全部要求「参数有来源 + 参照不同源」；"
             f"自检 {'PASS' if chk['pass'] else 'FAIL'}\n")
    if chk["warnings"]:
        fp.write("\n**提示**\n\n")
        for w in chk["warnings"]:
            fp.write(f"- {w}\n")
    fp.write("\n**覆盖缺口**（库里没有的，不许在报告里当结论用）\n\n")
    fp.write("| 领域 | 已有 | 缺口 |\n|---|---|---|\n")
    for g in chk["coverage"]:
        fp.write(f'| {g["domain"]} | — | {", ".join(g["missing"])} |\n')


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="公开案例实验台")
    ap.add_argument("--cases", default=os.path.join(HERE, "bench_cases.json"))
    ap.add_argument("--library", default=os.path.join(HERE, "bench_library.json"))
    ap.add_argument("--data-dir", default=HERE)
    ap.add_argument("--out", required=True)
    ap.add_argument("--check", action="store_true", help="只做案例库自检，不跑模型")
    # 与 chain.py 统一调用口径：这两个参数本模块不用，但必须能吃下
    ap.add_argument("--nominal", default="")
    ap.add_argument("--pcb", default="")
    args = ap.parse_args()

    reg = load_json(args.cases)
    lib = load_json(args.library)
    chk = check_cases(reg, lib, args.data_dir)
    if args.check:
        print(json.dumps(chk, ensure_ascii=False, indent=2))
        return 0 if chk["pass"] else 1
    if not chk["pass"]:
        print(json.dumps({"pass": False, "errors": chk["errors"]}, ensure_ascii=False))
        return 1

    out_dir = ensure_dir(os.path.abspath(args.out))
    checks, records = [], []

    for case in reg.get("cases", []):
        cid = case["id"]
        kind = case["kind"]
        variants = {}
        if kind == "prop":
            variants, meas = run_prop(case, args.data_dir)
            formula = "CT=T/(ρn²D⁴)，BEMT 逐站解 a（Prandtl 叶尖损失）；CP=P/(ρn³D⁵)"
            base = (f'rpm={_num(case, "rpm")}, D={_num(case, "diameter_in")} in, '
                    f'B={int(_num(case, "blades"))}')
            assumptions = ("极曲线两版对照：nominal = 解析式（cl_α=5.73, α0=2°, "
                           "Cl_max=1.15, Cd0=0.012, k=0.018）；measured = UIUC LSATs "
                           "SD7037 实测表 @Re≈99700。叶根 r/R<0.15 不计；无压缩性")
            det = {"meas_fm": meas["fm"], "meas_thrust_n": meas["thrust_n"],
                   "meas_p_w": meas["p_shaft_w"],
                   "rpm": _num(case, "rpm"), "blades": int(_num(case, "blades"))}
            for vname, pred in variants.items():
                det[f"ct_{vname}"] = pred["ct"]
                det[f"cp_{vname}"] = pred["cp"]
                det[f"fm_{vname}"] = pred["fm"]
        elif kind == "bolt":
            pred, meas = run_bolt(case, args.data_dir)
            variants = {"single": pred}
            formula = ("As=π/4·(d−0.9382P)²；Fp=As·Sp；Fm=0.85Fp；T=K·Fm·d")
            assumptions = (f'K={_num(case, "nut_factor")}（干态钢件经验值，非标准规定）；'
                           "预紧取 0.85Fp；螺纹摩擦未单独建模")
            det = {"as_mm2": pred["as_mm2"], "fp_kn": pred["fp_kn"],
                   "fm_kn": pred["fm_kn"], "torque_nm": pred["torque_nm"]}
        elif kind == "spring":
            pred, meas = run_spring(case, args.data_dir)
            variants = {"single": pred}
            formula = "k = G·d⁴/(8·D³·Na)，D = OD − d"
            assumptions = (f'中径取 OD−d = {pred["mean_d_mm"]:.2f} mm；'
                           "G 取 ASTM A228 手册值；不计节距角与端部过渡")
            det = {"k_n_per_mm": pred["k_n_per_mm"], "index": pred["index"],
                   "mean_d_mm": pred["mean_d_mm"]}
        elif kind == "leadscrew":
            pred, meas = run_leadscrew(case, args.data_dir)
            variants = {"single": pred}
            formula = "λ=atan(l/(π·d₂))；φ=atan(μ)；η=tanλ/tan(λ+φ)；T=F·l/(2πη)"
            assumptions = (f'中径 d₂={_num(case, "d_mean_mm")} mm（公称 '
                           f'{_num(case, "d_nominal_mm")} mm）；μ={_num(case, "mu")}；'
                           "单头梯形螺纹；未计螺母支承面摩擦")
            det = {"eff": pred["eff"], "torque_nm": pred["torque_nm"],
                   "lead_angle_deg": pred["lead_angle_deg"]}
        else:
            raise SystemExit(f"未知案例类型 {kind}（{cid}）")

        # hard：台账能不能立住（参数有来源、参照与输入不同源）。soft：精度残差。
        # 精度不过不阻断链路，但必须逐条报出来——把模型偏差当结论，不当噪声。
        missing = [k for k, v in case["params"].items() if not str(v.get("source", "")).strip()]
        ref_src = {r["source"] for r in case["reference"]}
        param_src = {v.get("source", "") for v in case["params"].values()}
        checks.append(row(
            f'{cid}-src', case["object"], "台账可溯源且参照独立",
            "逐字段 source 非空；reference.source ∉ params.source",
            f'参数 {len(case["params"])} 项 / 参照 {len(case["reference"])} 项；'
            f'缺来源 {len(missing)} 项；同源参照 {len(ref_src & param_src)} 项',
            len(missing) + len(ref_src & param_src), "项", "0",
            not missing and not (ref_src & param_src), "hard",
            "来源写进 JSON；在线抓取时间与 URL 由 cases 文件承载",
            "bench_cases.json", {"missing": missing}))

        worst_by_variant = {}
        for ref in case["reference"]:
            key = ref["key"]
            exp = float(ref["value"])
            # 每个变体各判一次（变体名 = 极曲线口径；非桨类只有 single）
            for vname in variants:
                got = float(det[f"{key}_{vname}"] if kind == "prop" else det[key])
                res_pct = (got - exp) / exp * 100.0 if exp else 0.0
                worst_by_variant[vname] = max(worst_by_variant.get(vname, 0.0), abs(res_pct))
                subst = (f"{base if kind == 'prop' else case['object']}；"
                         f"变体={vname}；预测 {got:.4f}")
                checks.append(row(
                    f'{cid}-{key}-{vname}', case["object"], f'{key} 对照（{vname}）',
                    formula, subst, round(got, 4), ref["unit"],
                    f'{exp} ±{ref["tol_pct"]}%', abs(res_pct) <= ref["tol_pct"],
                    "soft", assumptions, ref["source"],
                    {"expected": exp, "residual_pct": round(res_pct, 2),
                     "tol_pct": ref["tol_pct"], "model": case["model"],
                     "variant": vname, "tier": case["tier"]}))

        if kind == "prop":
            checks.append(info_row(
                f'{cid}-fm', case["object"], "实测优度 FM（一致性旁证）",
                round(det["meas_fm"], 3), "-",
                f'实测 CT/CP 反推 FM={det["meas_fm"]:.3f}；'
                f'nominal FM={det.get("fm_nominal", 0):.3f}；'
                f'measured FM={det.get("fm_measured", det.get("fm_nominal", 0)):.3f}；'
                f'小桨常规带 0.55–0.80',
                assumptions, case["params"]["static_file"]["source"]))

        records.append({"id": cid, "object": case["object"], "tier": case["tier"],
                        "model": case["model"], "why": case["why"],
                        "predicted": {k: (round(v, 4) if isinstance(v, float) else v)
                                      for k, v in det.items()},
                        "max_abs_residual_pct": round(max(worst_by_variant.values() or [0.0]), 2),
                        "residual_by_variant_pct": {k: round(v, 2)
                                                    for k, v in worst_by_variant.items()}})

    summary = summarize(checks, measured=False,
                        note="模型输入取自公开数据，参照值取自另一份独立公开实测/表值；未做实物复测")
    payload = {"schema": "productchain/bench@1", "generated_at": now_iso(),
               "scope": "外部公开机械的复算与对照；不含本项目产品的实测",
               "cases": records, "checks": checks, "summary": summary,
               "library": {"models_total": chk["models_total"],
                           "models_calibrated": chk["models_calibrated"],
                           "coverage": chk["coverage"],
                           "warnings": chk["warnings"],
                           "add_rule": lib.get("add_rule") or []}}

    save_json(os.path.join(out_dir, "bench_report.json"), payload)
    with open(os.path.join(out_dir, "BENCH.md"), "w", encoding="utf-8") as f:
        render_md(f, payload)

    print(json.dumps({"pass": summary["pass"], "summary": summary,
                      "out": os.path.abspath(os.path.join(out_dir, "bench_report.json"))},
                     ensure_ascii=False))
    return 0 if summary["pass"] else 1


def render_md(fp, payload: dict) -> None:
    s = payload["summary"]
    fp.write("# 公开案例实验台（BENCH）\n\n")
    fp.write(f"> 生成于 {payload['generated_at']}  \n")
    fp.write(f"> 范围：{payload['scope']}  \n")
    fp.write(f"> 结论：hard {s['hard_pass']}/{s['hard_total']}，"
             f"soft {s['soft_pass']}/{s['soft_total']}，"
             f"总体 {'PASS' if s['pass'] else 'FAIL'}\n\n")

    fp.write("## 1. 案例与残差\n\n")
    fp.write("| ID | 对象 | 模型 | 名义极曲线 | 实测极曲线 | 说明 |\n|---|---|---|---|---|---|\n")
    for c in payload["cases"]:
        by = c.get("residual_by_variant_pct") or {}
        nom = f'{by["nominal"]}%' if "nominal" in by else "—"
        mea = f'{by["measured"]}%' if "measured" in by else "—"
        fp.write(f'| {c["id"]} | {c["object"]} | {c["model"]} | {nom} | {mea} | {c["why"]} |\n')

    prop_rows = [c for c in payload["cases"] if "measured" in (c.get("residual_by_variant_pct") or {})]
    if prop_rows:
        fp.write("\n### 极曲线口径对照（同一几何、同一算法，只换叶素极曲线）\n\n")
        fp.write("| ID | 名义最大残差 | 实测最大残差 | 变化 |\n|---|---|---|---|\n")
        for c in prop_rows:
            by = c["residual_by_variant_pct"]
            delta = by["measured"] - by["nominal"]
            fp.write(f'| {c["id"]} | {by["nominal"]}% | {by["measured"]}% | '
                     f'{delta:+.2f} 个百分点 |\n')

    fp.write("\n## 2. 逐项判据\n\n")
    for line in table(payload["checks"]):
        fp.write(line + "\n")

    fp.write("\n## 3. 逐条算式\n\n")
    for c in payload["checks"]:
        fp.write(f'### {c["id"]}\n\n')
        fp.write(f'- 公式：{c["formula"]}\n- 代入：{c["substitution"]}\n')
        fp.write(f'- 结果：{c["value"]} {c["unit"]}（参照 {c["limit"]}）\n')
        fp.write(f'- 假设：{c["assumptions"]}\n- 来源：{c["source"]}\n\n')

    fp.write("## 4. 诚实边界\n\n")
    fp.write("- 参照值是别的机构用别的设备测的，不是本项目的实测；两地差异仍属未解释项。\n")
    fp.write("- 极曲线表只有单一 Re≈99700；桨叶各站实际 Re 约 3–8×10⁴，跨 Re 效应未建模，"
             "这是 CP 残差仍偏大的首要嫌疑，需补低 Re 端实测表才能定论。\n")
    fp.write("- 换极曲线是「换数据源」不是「调参到过关」：两版结果都报，且不按实测值回填系数。\n")
    fp.write("- 螺栓案例是跨文档口径复核（ISO 898-1 载荷 + K 法扭矩），不是精度验证。\n")
    fp.write("- 丝杠案例的 7% 残差来自中径口径差（厂商用公称直径算螺旋角，本模型用梯形螺纹中径）。\n")

    lib = payload.get("library") or {}
    if lib:
        fp.write("\n## 5. 案例库\n\n")
        fp.write(f'- 库内模型 {lib["models_total"]} 个，已标定 {len(lib["models_calibrated"])} 个：'
                 f'{", ".join(lib["models_calibrated"])}\n')
        fp.write('- 标定口径：模型输入来自 A 文档，参照值来自 B 文档；同一文档既给参数又给结果的'
                 '只能算 formula_check。\n')
        fp.write("\n**覆盖缺口**（库里没有的领域，报告里只许给量级，不许当结论）\n\n")
        fp.write("| 领域 | 缺口 |\n|---|---|\n")
        for g in lib["coverage"]:
            fp.write(f'| {g["domain"]} | {", ".join(g["missing"])} |\n')
        if lib.get("add_rule"):
            fp.write("\n**新案例入库规则**\n\n")
            for r in lib["add_rule"]:
                fp.write(f'- {r}\n')


if __name__ == "__main__":
    raise SystemExit(main())