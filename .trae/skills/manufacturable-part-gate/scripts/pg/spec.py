"""规格卡（G0）与接口约束（G1）校验。"""

from __future__ import annotations

import json
from pathlib import Path

from .rules import finding, load_materials, load_profiles

DOF = ["Tx", "Ty", "Tz", "Rx", "Ry", "Rz"]
REQUIRED = ["part_id", "function", "model", "material", "process", "batch", "accuracy", "environment"]


def load_spec(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def validate_spec(spec):
    out = []
    for key in REQUIRED:
        if key not in spec or spec[key] in (None, "", {}, []):
            out.append(finding("G0", "required_field", "fail", f"规格卡缺少字段 {key}"))

    materials = load_materials()
    profiles = load_profiles()
    if spec.get("material") and spec["material"] not in materials:
        out.append(finding("G0", "material", "fail", f"材料 {spec['material']} 不在材料库"))
    if spec.get("process") and spec["process"] not in profiles:
        out.append(finding("G0", "process", "fail", f"工艺 {spec['process']} 不在工艺库"))

    acc = spec.get("accuracy", {}) or {}
    tol = acc.get("tolerance_mm")
    if not isinstance(tol, (int, float)) or tol <= 0:
        out.append(finding("G0", "tolerance", "fail", "accuracy.tolerance_mm 必须为正数"))

    env = spec.get("environment", {}) or {}
    tmin, tmax = env.get("temp_min_C"), env.get("temp_max_C")
    if isinstance(tmin, (int, float)) and isinstance(tmax, (int, float)) and tmin >= tmax:
        out.append(finding("G0", "temperature_range", "fail", "环境温度区间上下限颠倒"))

    sf = spec.get("safety_factor_min", 2.0)
    if not isinstance(sf, (int, float)) or sf < 1.0:
        out.append(finding("G0", "safety_factor", "fail", "safety_factor_min 应 >= 1.0"))

    batch = spec.get("batch")
    if not isinstance(batch, int) or batch < 1:
        out.append(finding("G0", "batch", "fail", "batch 必须为正整数"))
    if not out:
        out.append(finding("G0", "spec", "pass", "规格卡字段完整，材料与工艺可解析"))
    return out


def interface_findings(spec):
    """G1：自由度是否被独立、完整地约束。"""
    out = []
    interfaces = spec.get("interfaces", [])
    if not interfaces:
        out.append(finding("G1", "interfaces", "fail", "没有定义任何接口/配合，装配关系不可验证"))
        return out

    seen = {}
    for itf in interfaces:
        iid = itf.get("id", "?")
        for dof in itf.get("constraints", []):
            if dof not in DOF:
                out.append(finding("G1", "dof_name", "fail", f"接口 {iid} 的约束 {dof} 不是六自由度之一"))
                continue
            if dof in seen:
                out.append(finding("G1", "over_constraint", "fail",
                                   f"自由度 {dof} 同时被 {seen[dof]} 和 {iid} 约束，过约束"))
            else:
                seen[dof] = iid

    missing = [d for d in DOF if d not in seen]
    if missing:
        out.append(finding("G1", "under_constraint", "warn",
                           f"自由度为 {missing} 未被约束，确认是否为可动件"))
    out.append(finding("G1", "dof_count", "pass",
                       f"已约束 {len(seen)}/6 自由度（{', '.join(sorted(seen)) or '无'}）"))
    return out