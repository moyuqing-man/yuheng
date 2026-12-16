"""规则判定（G2/G3/G5/G6）：把指标翻译成 fail / warn / na，全部 fail-closed。"""

from __future__ import annotations

import json
from pathlib import Path

SKILL_ROOT = Path(__file__).resolve().parents[2]
ASSETS = SKILL_ROOT / "assets"


def _load(name):
    with open(ASSETS / name, encoding="utf-8") as fh:
        return json.load(fh)


def load_profiles():
    return _load("process-profiles.json")["profiles"]


def load_materials():
    return _load("materials.json")["materials"]


def finding(gate, rule, level, message, value=None, limit=None, unit=None):
    return {
        "gate": gate,
        "rule": rule,
        "level": level,
        "value": value,
        "limit": limit,
        "unit": unit,
        "message": message,
    }


def geometry_findings(metrics, profile):
    """G2 几何有效性 + G3 可打印性。"""
    out = []
    if not metrics["watertight"]:
        out.append(finding("G2", "watertight", "fail", "网格不水密，无法定义实体与切片"))
    if not metrics["manifold"]:
        out.append(finding("G2", "manifold", "fail", "存在非流形边（一条边被 3 个以上面共享）"))
    if not metrics["oriented"]:
        out.append(finding("G2", "orientation", "fail", "三角面朝向不一致，体积与法向不可信"))
    if metrics["degenerate_faces"] > 0:
        out.append(finding("G2", "degenerate", "fail",
                           f"退化三角面 {metrics['degenerate_faces']} 个", metrics["degenerate_faces"], 0, "个"))
    if metrics["duplicate_faces"] > 0:
        out.append(finding("G2", "duplicate_face", "warn",
                           f"重复三角面 {metrics['duplicate_faces']} 个", metrics["duplicate_faces"], 0, "个"))
    if metrics["shells"] > 1:
        out.append(finding("G2", "shells", "warn",
                           f"包含 {metrics['shells']} 个独立壳体，确认是否为装配体", metrics["shells"], 1, "个"))
    if metrics["unit_suspect"]:
        out.append(finding("G2", "unit", "fail",
                           f"包围盒 {metrics['bbox_mm']} mm 不符合常规尺寸，疑为单位错误"))
    if metrics["volume_mm3"] <= 0:
        out.append(finding("G2", "volume", "fail", "体积非正，实体可能未闭合"))

    min_edge = profile.get("min_edge_mm")
    if min_edge and metrics["min_edge_mm"] < min_edge:
        out.append(finding("G3", "min_edge", "fail",
                           f"最短边 {metrics['min_edge_mm']} mm 低于工艺最小特征",
                           metrics["min_edge_mm"], min_edge, "mm"))

    wall_limit = profile.get("min_wall_mm")
    wall = metrics.get("wall_p01_mm")
    if wall_limit and wall is not None:
        if wall < wall_limit:
            out.append(finding("G3", "min_wall", "fail",
                               f"1% 分位壁厚 {wall} mm 低于最小壁厚", wall, wall_limit, "mm"))
        elif wall < profile.get("recommended_wall_mm", wall_limit):
            out.append(finding("G3", "min_wall", "warn",
                               f"1% 分位壁厚 {wall} mm 接近下限，建议加厚",
                               wall, profile.get("recommended_wall_mm"), "mm"))
    elif wall is None:
        out.append(finding("G3", "min_wall", "warn", "射线未采样到对面（可能全开放面），壁厚未判定"))

    if not profile.get("self_support", True):
        limit = profile.get("max_overhang_deg", 45)
        frac = metrics["overhang_area_frac"]
        if frac > 0.05:
            out.append(finding("G3", "overhang", "fail",
                               f"超过 {limit}° 悬垂面积占比 {frac:.1%}", frac, 0.05, "-"))
        elif frac > 0.01:
            out.append(finding("G3", "overhang", "warn",
                               f"悬垂面积占比 {frac:.1%}，需支撑或改朝向", frac, 0.01, "-"))

    if profile.get("draft_deg") is not None:
        out.append(finding("G3", "draft", "na", "拔模角需在 B-rep 上测量，网格模式下不判定"))

    if not any(f["gate"] == "G2" and f["level"] in ("fail", "warn") for f in out):
        out.append(finding("G2", "geometry", "pass", "水密、流形、朝向、单位均通过"))
    if not any(f["gate"] == "G3" and f["level"] in ("fail", "warn") for f in out):
        out.append(finding("G3", "dfm", "pass", "壁厚、最小特征、悬垂均在工艺能力内"))
    return out


def capability_findings(spec, profile, materials):
    out = []
    material = materials.get(spec.get("material"))
    if material is None:
        out.append(finding("G0", "material", "fail", f"未知材料 {spec.get('material')}"))
        return out
    allowed = profile.get("materials", [])
    if allowed and spec.get("material") not in allowed:
        out.append(finding("G5", "material_process", "fail",
                           f"材料 {spec.get('material')} 不在 {profile.get('label')} 的常用范围 {allowed}"))
    env = spec.get("environment", {})
    tmax = env.get("temp_max_C")
    if tmax is not None and material.get("max_temp_C") and tmax > material["max_temp_C"]:
        out.append(finding("G5", "service_temperature", "fail",
                           f"最高环境温度 {tmax}C 超过材料上限 {material['max_temp_C']}C",
                           tmax, material["max_temp_C"], "C"))

    tol = spec.get("accuracy", {}).get("tolerance_mm")
    cap = profile.get("precision_tol_mm") or profile.get("achievable_tol_mm")
    if tol is not None and cap:
        cpk = tol / cap
        level = "fail" if cpk < 1.0 else ("warn" if cpk < 1.33 else "pass")
        out.append(finding("G5", "tolerance_capability", level,
                           f"设计公差 ±{tol} mm 对应工艺能力 Cpk≈{cpk:.2f}", cpk, 1.33, "-"))

    if not any(f["level"] in ("fail", "warn") for f in out):
        out.append(finding("G5", "capability", "pass", "材料/工艺组合、使用温度与公差能力均达标"))
    return out


def sourcing_findings(spec):
    out = []
    for part in spec.get("parts", []):
        pid = part.get("part_id", "?")
        if not part.get("license"):
            out.append(finding("G5", "license", "fail", f"标准件 {pid} 未记录许可，禁止交付"))
        if part.get("stock") is not None and part["stock"] <= 0:
            out.append(finding("G5", "stock", "fail", f"标准件 {pid} 库存为 0，交期不可控"))
        if not part.get("source"):
            out.append(finding("G5", "source", "warn", f"标准件 {pid} 未标注来源（step.parts / cq_warehouse 等）"))
    if spec.get("parts") and not out:
        out.append(finding("G5", "sourcing", "pass", "标准件许可、来源与库存均有记录"))
    return out


def inspect_findings(spec):
    out = []
    if not spec.get("ctq"):
        out.append(finding("G6", "ctq", "fail", "没有关键特性（CTQ）清单，无法验收"))
    if not spec.get("datums"):
        out.append(finding("G6", "datum", "fail", "没有基准定义，图纸不可检验"))
    for item in spec.get("ctq", []):
        if not item.get("inspection"):
            out.append(finding("G6", "inspection", "warn",
                               f"CTQ「{item.get('feature')}」未指定检验方法"))
    if not out:
        out.append(finding("G6", "inspectable", "pass", "CTQ、基准与检验方法齐全"))
    return out