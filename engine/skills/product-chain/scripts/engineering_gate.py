"""对每个工程件跑 manufacturable-part-gate（G0–G6），并核对工程图与 STL 尺寸一致。

规格卡与计算输入由本脚本按名义尺寸生成，公式类型全部来自 partgate 的闭式计算库，
不写“看起来合理”的结论；任一 G 门禁 fail，该件 deliverable=false。
"""

from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pc_core
import assembly_features
from pc_core import (ENGINEERING_PARTS, MATERIALS, ensure_dir, load_json, now_iso,
                     save_json, utf8_stdout)

SKILL_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
PARTGATE = os.path.join(SKILL_ROOT, "manufacturable-part-gate", "scripts", "partgate.py")

LOAD_N = {"body_frame": 13.2, "battery_tray": 3.9, "arm_fl": 3.3, "arm_fr": 3.3,
          "arm_rl": 3.3, "arm_rr": 3.3, "leg_left": 13.2, "leg_right": 13.2,
          "gimbal_bracket": 2.45}
LOAD_N = {**LOAD_N, **((pc_core.PROFILE or {}).get("load_n") or {})}


def section(part: dict, dims):
    a, b, t = dims
    if part["section"] == "square":
        side = float(part.get("side_mm") or t)
        span = max(a, b)
        # 截面按名义体积反算：方管/带孔件不能用实心 side⁴/12，否则 I 会被高估约 2 倍
        vol = part.get("volume_mm3")
        area = (vol / span) if vol else side * side
        area = min(max(area, 1e-6), side * side)
        inner = (side * side - area) ** 0.5 if area < side * side else 0.0
        i_val = (side ** 4 - inner ** 4) / 12.0 if inner else side ** 4 / 12.0
        return {"I": i_val, "c": side / 2.0, "span": span,
                "area": area, "width": side, "height": side}
    # 抽壳/口袋件的承力截面按「底板/腹板厚度」取（保守：不计侧壁/筋的附加惯性矩），
    # 否则用包围盒厚度会把应力/挠度算小 2–4 倍；实心板 struct_t == t，数值不变
    t_eff = float(part.get("struct_t_mm") or t)
    return {"I": max(a, b) * t_eff ** 3 / 12.0, "c": t_eff / 2.0, "span": min(a, b),
            "area": max(a, b) * t_eff, "width": max(a, b), "height": t_eff}


def build_calcs(part: dict, dims):
    m = MATERIALS[part["material"]]
    sec = section(part, dims)
    force = LOAD_N.get(part["part"], 5.0)
    calcs = [
        {"name": f'{part["label"]} 截面惯性矩', "type": "rect_i",
         "inputs": {"width_mm": sec["width"], "height_mm": sec["height"]}},
        {"name": f'{part["label"]} 根部弯曲应力', "type": "cantilever_stress",
         "inputs": {"force_N": force, "length_mm": sec["span"],
                    "I_mm4": round(sec["I"], 4), "c_mm": sec["c"]}},
        {"name": f'{part["label"]} 端部挠度', "type": "cantilever_deflection",
         "inputs": {"force_N": force, "length_mm": sec["span"],
                    "E_MPa": m["E"], "I_mm4": round(sec["I"], 4)}},
        {"name": f'{part["label"]} 一阶弯曲频率', "type": "cantilever_freq",
         "inputs": {"E_MPa": m["E"], "I_mm4": round(sec["I"], 4),
                    "rho_kg_m3": m["rho"], "area_mm2": round(sec["area"], 3),
                    "length_mm": sec["span"]}},
        {"name": "M3 螺钉预紧力", "type": "bolt_preload",
         "inputs": {"d_mm": 3.0, "grade": "8.8"}},
    ]
    design_tol = 0.1 if part["process"].startswith("cnc") else 0.4
    process_tol = 0.05 if part["process"].startswith("cnc") else 0.3
    calcs.append({"name": f'{part["label"]} 工艺能力', "type": "tolerance_cpk",
                  "inputs": {"design_tol_mm": design_tol, "process_tol_mm": process_tol}})
    if part["part"] == "gimbal_bracket":
        calcs.append({"name": "相机基线误差预算", "type": "error_budget",
                      "inputs": {"allowance_um": 20.0,
                                 "items": [{"name": "结构变形", "value_um": 12},
                                           {"name": "热漂移", "value_um": 8},
                                           {"name": "装配重复性", "value_um": 5}]}})
        calcs.append({"name": "相机基线热漂移", "type": "thermal_drift",
                      "inputs": {"cte_1e6": m["cte"], "length_mm": sec["span"], "dT_C": 35.0}})
    return calcs


def spec_card(part: dict, dims, model_rel: str, calcs):
    return {
        "part_id": part["part"],
        "function": part["label"] + "：按名义尺寸承接上游标注件 " + part["source"],
        "model": model_rel,
        "material": part["material"],
        "process": part["process"],
        "loads": {"static_N": LOAD_N.get(part["part"], 5.0), "torque_Nm": 0.9, "cycles": 0},
        "accuracy": {"tolerance_mm": 0.1 if part["process"].startswith("cnc") else 0.4,
                     "repeatability_um": 20.0, "allowable_drift_um": 20.0},
        "environment": {"temp_min_C": -10, "temp_max_C": 45, "ingress": "IP43",
                        "vibration": "3 g RMS"},
        "batch": 10,
        "cost_ceiling_cny": 800 if part["process"].startswith("cnc") else 300,
        "interfaces": [
            {"id": "IF1", "type": "plane", "constraints": ["Tz"], "mate": "机身安装面"},
            {"id": "IF2", "type": "pin", "constraints": ["Tx", "Ty"], "mate": "定位销"},
            {"id": "IF3", "type": "screw", "constraints": ["Rx", "Ry", "Rz"], "mate": "M3×10"},
        ],
        "ctq": [
            {"feature": "安装面平面度", "spec": "0.1 mm",
             "inspection": "平板 + 塞尺" if part["process"].startswith("cnc") else "目视 + 卡尺"},
            {"feature": "关键外形尺寸", "spec": "±%.1f mm" % (0.1 if part["process"].startswith("cnc") else 0.4),
             "inspection": "卡尺"},
        ],
        "datums": ["A: 安装底面", "B: 左侧定位面", "C: 前端面"],
        "parts": [
            {"name": "M3×10 内六角沉头螺钉", "source": "step.parts",
             "part_id": "iso10642_m3x10", "license": "MIT", "stock": 300},
        ],
        "safety_factor_min": 2.0,
        "calcs": calcs,
    }


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="工程件可制造性门禁")
    ap.add_argument("--split", required=True)
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--work", required=True, help="每个件一个子目录")
    ap.add_argument("--out", required=True)
    ap.add_argument("--graph", default="",
                    help="可选：model.graph.json / assembly/graph.json；给了就加跑 PC-13 连接特征配合校验")
    args = ap.parse_args()

    split = load_json(args.split)
    nominal = load_json(args.nominal)
    nominal_idx = {p["part"]: p for p in nominal["parts"]}
    work = ensure_dir(os.path.abspath(args.work))

    results, open_items = [], []
    for part in split["engineering"]:
        pid = part["part"]
        nom = nominal_idx.get(pid)
        if not nom:
            open_items.append(f"{pid}: 缺名义模型，跳过门禁")
            continue
        dims = [float(x) for x in nom["dims_mm"]]
        pdir = ensure_dir(os.path.join(work, pid))
        models = ensure_dir(os.path.join(pdir, "models"))
        stl_src = os.path.join(os.path.dirname(os.path.abspath(args.nominal)), nom["stl"])
        model_rel = os.path.join("models", f"{pid}.stl")
        shutil.copyfile(stl_src, os.path.join(pdir, model_rel))

        calcs = build_calcs(part, dims)
        card = spec_card(part, dims, model_rel, calcs)
        card_path = os.path.join(pdir, "spec.json")
        save_json(card_path, card)
        save_json(os.path.join(pdir, "calc.json"), {"calcs": calcs})

        proc = subprocess.run([sys.executable, PARTGATE, "check", card_path,
                               "--out", pdir], cwd=pdir, capture_output=True, text=True)
        report_path = os.path.join(pdir, "gate-report.json")
        report = load_json(report_path) if os.path.exists(report_path) else {}
        if not report:
            open_items.append(f"{pid}: partgate 未产出报告（exit {proc.returncode}）")

        bbox = (report.get("geometry") or {}).get("bbox_mm") or []
        dims_match = (len(bbox) == 3 and
                      all(abs(bbox[i] - dims[i]) <= 0.05 for i in range(3)))
        if not dims_match:
            open_items.append(f"{pid}: 工程图尺寸 {dims} 与 STL 包围盒 {bbox} 不一致")

        results.append({
            "part": pid, "label": part["label"], "spec_node": part["spec_node"],
            "process": part["process"], "material": part["material"],
            "dims_mm": dims, "mass_g": part["mass_g"],
            "stl": os.path.relpath(os.path.join(pdir, model_rel), work).replace("\\", "/"),
            "verdict": report.get("verdict", "FAIL"),
            "deliverable": bool(report.get("deliverable", False)),
            "failed_gates": report.get("failed_gates", []),
            "warned_gates": report.get("warned_gates", []),
            "gates": [{"id": g["id"], "status": g["status"]} for g in report.get("gates", [])],
            "dims_match": dims_match,
            "report": os.path.relpath(report_path, work).replace("\\", "/"),
            "exit_code": proc.returncode,
        })

    passed = [r for r in results if r["deliverable"]]
    failed = [r for r in results if not r["deliverable"]]

    # PC-13：连接特征配合校验（有 Model Graph/装配图时进 G9；缺 feature 直接报 feature_id）
    feature_check = None
    feature_pass = True
    if args.graph:
        gp = os.path.abspath(args.graph)
        if os.path.exists(gp):
            feature_check = assembly_features.check_graph_file(gp, os.path.dirname(gp))
            feature_pass = bool(feature_check.get("pass"))
            for v in feature_check.get("violations", []):
                fid = v.get("feature_id") or "-"
                jid = v.get("joint_id") or "-"
                open_items.append(
                    f"G9-FEATURE[{v.get('code')}] feature_id={fid} joint={jid}: {v.get('message')}")
        else:
            feature_pass = False
            open_items.append(f"G9-FEATURE: 指定了 --graph 但文件不存在：{args.graph}")

    payload = {
        "schema": "productchain/engineering-gate@1",
        "generated_at": now_iso(),
        "tool": "manufacturable-part-gate/partgate.py check",
        "parts": results,
        "feature_check": feature_check,
        "summary": {
            "count": len(results),
            "pass": len(passed),
            "fail": len(failed),
            "warn": len([r for r in results if r["warned_gates"]]),
            "feature_pass": feature_pass,
            "feature_violations": len((feature_check or {}).get("violations", [])),
            "pass_all": (not failed) and feature_pass,
        },
        "open_items": open_items,
    }
    save_json(args.out, payload)
    print(json.dumps({"pass": (not failed) and feature_pass, "count": len(results),
                      "fail": [r["part"] for r in failed],
                      "warn": [r["part"] for r in results if r["warned_gates"]],
                      "feature_pass": feature_pass,
                      "feature_violations": [
                          {"feature_id": v.get("feature_id"), "code": v.get("code")}
                          for v in (feature_check or {}).get("violations", [])]},
                     ensure_ascii=False, indent=2))
    return 0 if (not failed and feature_pass) else 1


if __name__ == "__main__":
    raise SystemExit(main())