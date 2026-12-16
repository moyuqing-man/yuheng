"""连接特征几何生成 + Joint↔feature 双向绑定 + 配合校验（PC-13）。

把「装配关系」落到真实可拼接几何上：
  * 特征生成：盲孔螺柱（复用 open_tray）、通孔/沉头孔、定位销孔（带 H7/p6 类公差区间）、
    燕尾榫槽/榫头、卡扣窗、过盈配合孔；
  * 双向绑定：每个特征有 feature_id，写进几何（STL/STEP 可见）并写回 Model Graph
    （feature_id / 坐标 / 尺寸 / 公差 / 所属 joint）；
  * 配合校验：孔径 vs 螺/销径、过盈量、最小壁厚、同轴度、特征在 STL/STEP 中是否真存在。

产出（<out> 为资产根目录）：
  <out>/parts/<part_id>.stl|.step
  <out>/assembly/spec.json          输入规格副本
  <out>/assembly/features.json      仅特征绑定表
  <out>/assembly/graph.json         装配约束图（part 节点 + joint 边 + 特征）
  <out>/model.graph.json            写回 Model Graph（最小兼容结构，PC-07 可扩展）
  <out>/assembly/feature_check.json 配合校验结果（G9 消费）

边界：只负责特征几何 + 配合校验，不做整机装配求解/运动学（PC-14/15/17）。
"""

from __future__ import annotations

import argparse
import copy
import json
import math
import os
import struct
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import part_geom  # noqa: E402
from pc_core import ensure_dir, load_json, now_iso, save_json, write_stl_binary  # noqa: E402
import step_export  # noqa: E402

SCHEMA_CHECK = "yuheng.assembly.feature_check@1"
SCHEMA_GRAPH = "yuheng.assembly.graph@1"
SCHEMA_FEATURES = "yuheng.assembly.features@1"
SCHEMA_MODEL_GRAPH = "yuheng.model.graph@1"

# 公制螺纹常用头部尺寸（mm）：(公称径, 沉头孔径, 沉头深, 头部直径)
SCREW_HEADS = {
    "M2": {"d_mm": 2.0, "head_d_mm": 3.8, "head_h_mm": 1.6},
    "M2.5": {"d_mm": 2.5, "head_d_mm": 4.7, "head_h_mm": 2.0},
    "M3": {"d_mm": 3.0, "head_d_mm": 5.5, "head_h_mm": 2.2},
    "M4": {"d_mm": 4.0, "head_d_mm": 7.0, "head_h_mm": 2.8},
    "M5": {"d_mm": 5.0, "head_d_mm": 8.5, "head_h_mm": 3.5},
    "M6": {"d_mm": 6.0, "head_d_mm": 10.0, "head_h_mm": 4.0},
}

# ISO 286 常用档位（μm）：按基本尺寸段给出 IT6/IT7/IT8 与轴 p6/g6/h6 的基本偏差
# 仅用于标注与区间判定；真实图纸以 spec 里显式给出的上下偏差为准。
_ISO_SIZE = [0.0, 3.0, 6.0, 10.0, 18.0, 30.0, 50.0, 80.0]
_ISO_IT = {  # (IT6, IT7, IT8) µm
    (0.0, 3.0): (6, 10, 14),
    (3.0, 6.0): (8, 12, 18),
    (6.0, 10.0): (9, 15, 22),
    (10.0, 18.0): (11, 18, 27),
    (18.0, 30.0): (13, 21, 33),
    (30.0, 50.0): (16, 25, 39),
    (50.0, 80.0): (19, 30, 46),
}
_SHAFT_ES = {  # 上偏差 es（µm），用于 g6 / h6
    "g6": (0.0, -2, -4, -5, -6, -7, -9, -10),
    "h6": (0.0, 0, 0, 0, 0, 0, 0, 0),
}  # 按 _ISO_SIZE 的 7 个区间排列
_SHAFT_EI = {  # 下偏差 ei（µm），用于 p6
    "p6": (12, 12, 15, 18, 22, 26, 32),
}


def _size_band(d: float):
    for i in range(len(_ISO_SIZE) - 1):
        lo, hi = _ISO_SIZE[i], _ISO_SIZE[i + 1]
        if lo < d <= hi:
            return i, (lo, hi)
    return len(_ISO_SIZE) - 2, (_ISO_SIZE[-2], _ISO_SIZE[-1])


def iso_fit(d_nom: float, hole_band: str = "H7", shaft_band: str = "p6") -> dict:
    """按 ISO 286 常用档位给出孔/轴极限尺寸（mm）与过盈区间（直径方向）。

    例：d=3、H7/p6 → 孔 3.000..3.010、轴 3.012..3.018、过盈 0.002..0.018 mm。
    公差带字母表受限（孔 H7/H8/H9；轴 p6/g6/h6/f7），未知组合退化为 ±0.01。
    """
    idx, (lo, hi) = _size_band(float(d_nom))
    it6, it7, it8 = _ISO_IT[(lo, hi)]
    hole_grade = hole_band.upper()
    shaft_grade = shaft_band.lower()
    if hole_grade == "H7":
        h_lo, h_hi = 0.0, it7 / 1000.0
    elif hole_grade == "H8":
        h_lo, h_hi = 0.0, it8 / 1000.0
    elif hole_grade == "H9":
        h_lo, h_hi = 0.0, (it8 * 1.6) / 1000.0
    elif hole_grade == "H6":
        h_lo, h_hi = 0.0, it6 / 1000.0
    else:
        h_lo, h_hi = -0.01, 0.01
    if shaft_grade == "p6":
        ei = _SHAFT_EI["p6"][idx] / 1000.0
        s_lo, s_hi = ei, ei + it6 / 1000.0
    elif shaft_grade in ("g6", "h6"):
        es = _SHAFT_ES[shaft_grade][idx] / 1000.0
        s_lo, s_hi = es - it6 / 1000.0, es
    elif shaft_grade == "f7":
        es = (-6, -10, -13, -16, -20, -25, -30)[idx] / 1000.0
        s_lo, s_hi = es - it7 / 1000.0, es
    else:
        s_lo, s_hi = 0.0, 0.01
    return {
        "nominal_mm": float(d_nom),
        "hole_band": hole_band,
        "shaft_band": shaft_band,
        "fit": f"{hole_band}/{shaft_band}",
        "hole_min_mm": round(d_nom + h_lo, 4),
        "hole_max_mm": round(d_nom + h_hi, 4),
        "shaft_min_mm": round(d_nom + s_lo, 4),
        "shaft_max_mm": round(d_nom + s_hi, 4),
        # 过盈为正、间隙为负（直径方向）
        "min_interference_mm": round(s_lo - h_hi, 4),
        "max_interference_mm": round(s_hi - h_lo, 4),
    }


def screw_head(thread: str | None, d_mm: float | None = None) -> dict:
    if thread and thread in SCREW_HEADS:
        return dict(SCREW_HEADS[thread], thread=thread)
    d = float(d_mm or 3.0)
    return {"thread": thread or f"M{d:g}", "d_mm": d, "head_d_mm": d * 1.8, "head_h_mm": d * 0.72}


def _parse_thread(joint: dict) -> dict:
    if joint.get("screw_d_mm") or joint.get("head_d_mm"):
        base = screw_head(joint.get("thread"), joint.get("screw_d_mm"))
        if joint.get("head_d_mm"):
            base["head_d_mm"] = float(joint["head_d_mm"])
        if joint.get("head_h_mm"):
            base["head_h_mm"] = float(joint["head_h_mm"])
        return base
    return screw_head(joint.get("thread"))


# ---------------------------------------------------------------- 几何构建

def _feature_plate_entry(f: dict, dx: float = 0.0, dy: float = 0.0) -> dict:
    ty = f.get("type")
    cx, cy = float(f["cx"]) - dx, float(f["cy"]) - dy
    if ty == "counterbore":
        return {"type": "counterbore", "cx": cx, "cy": cy, "d": float(f["d_mm"]),
                "cb_d": float(f["cb_d_mm"]), "cb_depth": float(f["cb_depth_mm"])}
    if ty == "slot":
        ring = f.get("ring") or part_geom.rect(cx, cy, f["w_mm"], f["h_mm"])
        ring = [(p[0] - dx, p[1] - dy) for p in ring]
        return {"type": "slot", "ring": ring}
    if ty == "dovetail_slot":
        return {"type": "slot", "ring": part_geom.trapezoid(
            cx, cy, float(f["bottom_w_mm"]), float(f["top_w_mm"]), float(f["h_mm"]))}
    return {"type": ty, "cx": cx, "cy": cy, "d": float(f["d_mm"])}


def build_part_geometry(part: dict, drop_features: set | None = None) -> tuple:
    """按 part spec 生成几何 dict；返回 (geo, bbox_local)。drop_features 仅自检用。"""
    drop = drop_features or set()
    geo_spec = part.get("geometry") or {}
    kind = part.get("kind", "plate")
    size = geo_spec.get("size_mm") or part.get("size_mm")
    feats = [f for f in part.get("features", []) if f.get("feature_id") not in drop]

    if kind in ("tray", "shell", "housing"):
        if not size or len(size) < 3:
            raise ValueError(f"{part['part_id']}: tray 需要 geometry.size_mm = [L, W, H]")
        L, W, H = float(size[0]), float(size[1]), float(size[2])
        wall = float(geo_spec.get("wall_mm", part.get("wall_mm", 1.8)))
        floor_t = float(geo_spec.get("floor_mm", part.get("floor_mm", 1.8)))
        fillet = float(geo_spec.get("fillet_mm", part.get("fillet_mm", 0.0)))
        bosses, floor_holes = [], []
        for f in feats:
            if f.get("type") == "boss":
                bosses.append({
                    "cx": float(f["cx"]) - L / 2.0, "cy": float(f["cy"]) - W / 2.0,
                    "od": float(f["od_mm"]), "hole_d": float(f["hole_d_mm"]),
                    "top_z": float(f.get("top_z_mm", H - 1.0)),
                    "through": bool(f.get("through", False)),
                })
            elif f.get("type") in ("through_hole", "pin_hole", "interference_bore"):
                floor_holes.append({"cx": float(f["cx"]) - L / 2.0,
                                    "cy": float(f["cy"]) - W / 2.0,
                                    "d": float(f["d_mm"])})
        geo = part_geom.open_tray(L, W, H, wall=wall, floor_t=floor_t, fillet=fillet,
                                  bosses=bosses or None, floor_holes=floor_holes or None,
                                  name=part["part_id"])
        # 统一到「角点原点」局部坐标系（0..L, 0..W, 0..H），与特征坐标一致
        geo = part_geom.translate(geo, L / 2.0, W / 2.0, 0.0)
        return geo, [L, W, H]

    if kind in ("plate", "cover", "board", "bracket"):
        if not size or len(size) < 3:
            raise ValueError(f"{part['part_id']}: plate 需要 geometry.size_mm = [L, W, T]")
        L, W, T = float(size[0]), float(size[1]), float(size[2])
        chamfer = float(geo_spec.get("chamfer_mm", part.get("chamfer_mm", 0.0)))
        fillet = float(geo_spec.get("fillet_mm", part.get("fillet_mm", 0.0)))
        entries = [_feature_plate_entry(f, L / 2.0, W / 2.0) for f in feats
                   if f.get("type") not in ("boss", "snap_seat")]
        geo = part_geom.counterbore_plate(L, W, T, entries, chamfer=chamfer, fillet=fillet,
                                          name=part["part_id"])
        geo = part_geom.translate(geo, L / 2.0, W / 2.0, 0.0)
        return geo, [L, W, T]

    # 标准件（螺钉/销）不建实体网格：bbox 由 spec 给出
    return None, None


def _circle_xyz(cx, cy, r, n=16):
    return [(cx + r * math.cos(2 * math.pi * k / n), cy + r * math.sin(2 * math.pi * k / n))
            for k in range(n)]


def normalize_features(part: dict) -> list:
    """把 part.features 补全为可绑定、可校验的规范特征（保持 feature_id）。"""
    out = []
    geo_spec = part.get("geometry") or {}
    kind = part.get("kind", "plate")
    size = geo_spec.get("size_mm") or part.get("size_mm") or [0, 0, 0]
    for f in part.get("features", []):
        g = copy.deepcopy(f)
        g.setdefault("part", part["part_id"])
        g.setdefault("geometry_visible", kind not in ("fastener", "pin", "standard"))
        ty = g.get("type")
        if ty == "boss":
            g.setdefault("base_z_mm", float(geo_spec.get("floor_mm", 1.8)))
            g.setdefault("axis", [0, 0, 1])
            g.setdefault("top_z_mm", size[2] - 1.0 if len(size) > 2 else 10.0)
            g["center_mm"] = [float(g["cx"]), float(g["cy"]),
                              round(0.5 * (g["base_z_mm"] + g["top_z_mm"]), 4)]
            g.setdefault("z0_mm", g["base_z_mm"])
            g.setdefault("z1_mm", g["top_z_mm"])
            g.setdefault("tolerance", {"fit": "自攻底孔", "note": f"φ{g['hole_d_mm']:g} 自攻底孔"})
        elif ty in ("through_hole", "pin_hole", "counterbore", "interference_bore", "slot",
                    "dovetail_slot"):
            if kind in ("tray", "shell", "housing") and ty in ("through_hole", "pin_hole",
                                                                "interference_bore"):
                g.setdefault("z0_mm", 0.0)
                g.setdefault("z1_mm", float(geo_spec.get("floor_mm", 1.8)))
                g["in_floor"] = True
            else:
                g.setdefault("z0_mm", 0.0)
                g.setdefault("z1_mm", float(size[2]) if len(size) > 2 else 0.0)
                g["in_floor"] = False
            g.setdefault("axis", [0, 0, 1])
            if "center_mm" not in g:
                if ty == "dovetail_slot":
                    g.setdefault("ring", part_geom.trapezoid(
                        g["cx"], g["cy"], float(g["bottom_w_mm"]),
                        float(g["top_w_mm"]), float(g["h_mm"])))
                g["center_mm"] = [float(g["cx"]), float(g["cy"]),
                                  round(0.5 * (g["z0_mm"] + g["z1_mm"]), 4)]
            if ty == "pin_hole":
                hb = (g.get("tolerance") or {}).get("hole_band", "H7")
                sb = (g.get("tolerance") or {}).get("shaft_band", "p6")
                fit = iso_fit(float(g["d_mm"]), hb, sb)
                tol = dict(g.get("tolerance") or {})
                for k in ("fit", "hole_min_mm", "hole_max_mm", "shaft_min_mm", "shaft_max_mm",
                          "min_interference_mm", "max_interference_mm"):
                    tol.setdefault(k, fit[k])
                g["tolerance"] = tol
        elif ty in ("screw_shaft", "pin_shaft"):
            g.setdefault("axis", [0, 0, 1])
            g.setdefault("center_mm", [0.0, 0.0, 0.0])
            g.setdefault("geometry_visible", False)
        out.append(g)
    return out


def _bbox_world(bbox_local: dict, placement: list) -> dict:
    p = [float(placement[i]) if i < len(placement) else 0.0 for i in range(3)]
    return {"min": [round(bbox_local["min"][i] + p[i], 4) for i in range(3)],
            "max": [round(bbox_local["max"][i] + p[i], 4) for i in range(3)]}


def build(spec: dict, out_dir: str, write_step: bool = True) -> dict:
    """按 spec 生成几何 + 绑定 + 校验；返回 feature_check 结果。"""
    out = ensure_dir(os.path.abspath(out_dir))
    parts_dir = ensure_dir(os.path.join(out, "parts"))
    asm_dir = ensure_dir(os.path.join(out, "assembly"))
    drop = set(spec.get("__drop_geometry_features") or [])

    graph_parts, all_features = [], []
    for part in spec.get("parts", []):
        pid = part["part_id"]
        geo, dims = build_part_geometry(part, drop)
        feats = normalize_features(part)
        if geo is not None:
            stl_path = os.path.join(parts_dir, f"{pid}.stl")
            verts, tris = part_geom.mesh(geo)
            write_stl_binary(stl_path, verts, tris)
            step_rel = None
            if write_step:
                step_path = os.path.join(parts_dir, f"{pid}.step")
                expect_vol = geo.get("volume_exact_mm3") or part_geom.volume(geo)
                step_export.build_part_step(step_path, pid, geo)
                c_ctr = [round((geo["lo"][i] + geo["hi"][i]) / 2.0, 3) for i in range(3)]
                step_check = step_export.check_part(
                    step_path, [round(d, 3) for d in dims],
                    expect_volume=round(expect_vol, 3),
                    expect_center=tuple(c_ctr))
                step_rel = os.path.relpath(step_path, out).replace("\\", "/")
                if not step_check.get("pass"):
                    raise RuntimeError(f"{pid}: STEP 回读失败 {step_check.get('problems')}")
            bbox_local = {"min": [round(v, 4) for v in geo["lo"]],
                          "max": [round(v, 4) for v in geo["hi"]]}
            volume = round(abs(part_geom.volume(geo)), 3)
            geometry = {"stl": os.path.relpath(stl_path, out).replace("\\", "/"),
                        "step": step_rel, "volume_mm3": volume, "dims_mm": dims}
        else:
            bb = part.get("bbox_mm") or {"min": [0, 0, 0],
                                         "max": list(part.get("size_mm") or [1, 1, 1])}
            bbox_local = {"min": [round(float(v), 4) for v in bb["min"]],
                          "max": [round(float(v), 4) for v in bb["max"]]}
            geometry = None
        placement = [float(v) for v in (part.get("placement_mm") or [0, 0, 0])]
        gp = {
            "part_id": pid,
            "name": part.get("name", pid),
            "kind": part.get("kind", "part"),
            "material": part.get("material", "aluminum6061"),
            "fixed": bool(part.get("fixed", False)),
            "placement_mm": placement,
            "bbox_local_mm": bbox_local,
            "bbox_mm": _bbox_world(bbox_local, placement),
            "features": [f["feature_id"] for f in feats],
            "geometry": geometry,
        }
        if part.get("fixed_face"):
            gp["fixed_face"] = part["fixed_face"]
        if part.get("note"):
            gp["note"] = part["note"]
        graph_parts.append(gp)
        for f in feats:
            f["bbox_mm"] = _bbox_world({"min": [f["cx"] if "cx" in f else f["center_mm"][0],
                                               f["cy"] if "cy" in f else f["center_mm"][1],
                                               f.get("z0_mm", f["center_mm"][2])],
                                        "max": [f["cx"] if "cx" in f else f["center_mm"][0],
                                                f["cy"] if "cy" in f else f["center_mm"][1],
                                                f.get("z1_mm", f["center_mm"][2])]}, placement)
            all_features.append(f)

    joints = copy.deepcopy(spec.get("joints") or [])
    for j in joints:
        j.setdefault("feature_refs", [])

    graph = {
        "schema": SCHEMA_GRAPH,
        "asset": spec.get("asset") or os.path.basename(out),
        "units": "mm",
        "generated_at": now_iso(),
        "parts": graph_parts,
        "joints": joints,
        "features": all_features,
    }
    save_json(os.path.join(asm_dir, "spec.json"), {k: v for k, v in spec.items()
                                                   if not k.startswith("__")})
    save_json(os.path.join(asm_dir, "features.json"),
              {"schema": SCHEMA_FEATURES, "asset": graph["asset"], "generated_at": now_iso(),
               "features": [{k: v for k, v in f.items() if k != "ring"} for f in all_features]})
    save_json(os.path.join(asm_dir, "graph.json"), graph)

    # 写回 Model Graph（保留已有字段；features/joints 以本次生成覆盖）
    mg_path = os.path.join(out, "model.graph.json")
    mg = load_json(mg_path) if os.path.exists(mg_path) else {}
    if not isinstance(mg, dict):
        mg = {}
    mg["schema"] = mg.get("schema") or SCHEMA_MODEL_GRAPH
    mg["asset"] = mg.get("asset") or graph["asset"]
    mg["parts"] = graph_parts
    mg["nodes"] = [{"id": f"part:{p['part_id']}", "type": "part", "part_id": p["part_id"],
                    "name": p["name"], "kind": p["kind"]} for p in graph_parts]
    mg["joints"] = joints
    mg["features"] = [{k: v for k, v in f.items() if k != "ring"} for f in all_features]
    mg["updated_at"] = now_iso()
    save_json(mg_path, mg)

    check = check_graph(graph, out)
    check["spec"] = "assembly/spec.json"
    save_json(os.path.join(asm_dir, "feature_check.json"), check)
    return check


# ---------------------------------------------------------------- 几何存在性

def read_stl_vertices(path: str) -> list:
    """读二进制 STL（84 字节头 + 50 字节/三角），返回去重顶点（mm）。"""
    with open(path, "rb") as fh:
        data = fh.read()
    if len(data) < 84:
        return []
    n = struct.unpack("<I", data[80:84])[0]
    verts, seen = [], set()
    off = 84
    for _ in range(n):
        if off + 50 > len(data):
            break
        vals = struct.unpack("<12f", data[off:off + 48])
        for k in range(3):
            p = (round(vals[3 + 3 * k], 4), round(vals[4 + 3 * k], 4), round(vals[5 + 3 * k], 4))
            if p not in seen:
                seen.add(p)
                verts.append(p)
        off += 50
    return verts


def read_step_points(path: str) -> list:
    try:
        _, ents = step_export.parse(path)
        pts = step_export.points_of(ents)
        return [tuple(v) for v in pts.values()]
    except Exception:
        return []


def _ring_points_present(points: list, cx: float, cy: float, r: float,
                         z0: float, z1: float) -> bool:
    """环存在性：在半径 r（±容差）处找到至少 2 个不同角度、z 落在 [z0,z1] 的顶点。"""
    tol = max(0.07, 0.05 * r)
    found = set()
    for p in points:
        if len(p) < 3:
            continue
        if p[2] < z0 - 0.05 or p[2] > z1 + 0.05:
            continue
        d = math.hypot(p[0] - cx, p[1] - cy)
        if abs(d - r) <= tol:
            ang = round(math.degrees(math.atan2(p[1] - cy, p[0] - cx)) / 30.0)
            found.add(ang % 12)
    return len(found) >= 2


def geometry_has_feature(points: list, feature: dict) -> bool:
    """用网格/STEP 顶点判断特征是否真落在几何里（删孔/删销柱即可检出）。"""
    if not points:
        return False
    ty = feature.get("type")
    cx, cy = float(feature.get("cx", feature.get("center_mm", [0, 0])[0])), \
        float(feature.get("cy", feature.get("center_mm", [0, 0])[1]))
    if ty in ("through_hole", "pin_hole", "interference_bore"):
        r = float(feature["d_mm"]) / 2.0
        z0 = float(feature.get("z0_mm", 0.0))
        z1 = float(feature.get("z1_mm", z0 + 1.0))
        return _ring_points_present(points, cx, cy, r, z0, z1)
    if ty == "counterbore":
        rs = float(feature["d_mm"]) / 2.0
        rb = float(feature["cb_d_mm"]) / 2.0
        z1 = float(feature.get("z1_mm", 1.0))
        z0 = float(feature.get("z0_mm", 0.0))
        z_step = z1 - float(feature["cb_depth_mm"])
        return (_ring_points_present(points, cx, cy, rs, z0, z_step) and
                _ring_points_present(points, cx, cy, rb, z_step, z1))
    if ty == "boss":
        ro = float(feature["od_mm"]) / 2.0
        rh = float(feature["hole_d_mm"]) / 2.0
        z0 = float(feature.get("z0_mm", 0.0))
        z1 = float(feature.get("z1_mm", 1.0))
        return (_ring_points_present(points, cx, cy, ro, z0, z1) and
                _ring_points_present(points, cx, cy, rh, z0, z1))
    if ty in ("slot", "dovetail_slot"):
        ring = feature.get("ring")
        if not ring:
            if ty == "dovetail_slot":
                ring = part_geom.trapezoid(cx, cy, float(feature["bottom_w_mm"]),
                                           float(feature["top_w_mm"]), float(feature["h_mm"]))
            else:
                ring = part_geom.rect(cx, cy, float(feature["w_mm"]), float(feature["h_mm"]))
        hit = 0
        for (px, py) in ring:
            if any(math.hypot(p[0] - px, p[1] - py) <= 0.25 for p in points):
                hit += 1
        return hit >= min(3, len(ring))
    # 标准件轴/销：不以网格判定
    return True


# ---------------------------------------------------------------- 配合校验

def _feat_index(graph: dict) -> dict:
    out = {}
    for f in graph.get("features", []):
        out[f["feature_id"]] = f
    for p in graph.get("parts", []):
        for f in p.get("features_list", []) or []:
            out.setdefault(f["feature_id"], f)
    return out


def _point_list_for_part(part: dict, root: str | None, cache: dict) -> list:
    pid = part["part_id"]
    if pid in cache:
        return cache[pid]
    pts = []
    geo = part.get("geometry") or {}
    if root and geo.get("stl"):
        p = os.path.join(root, geo["stl"])
        if os.path.exists(p):
            pts = read_stl_vertices(p)
    if root and not pts and geo.get("step"):
        p = os.path.join(root, geo["step"])
        if os.path.exists(p):
            pts = read_step_points(p)
    cache[pid] = pts
    return pts


def _part_geom_files(part: dict, root: str | None) -> tuple:
    geo = part.get("geometry") or {}
    if not root:
        return False, False
    stl = bool(geo.get("stl")) and os.path.exists(os.path.join(root, geo["stl"]))
    step = bool(geo.get("step")) and os.path.exists(os.path.join(root, geo["step"]))
    return stl, step


def _dist_to_rect_edge(x: float, y: float, L: float, W: float, chamfer: float = 0.0) -> float:
    """点到板外轮廓（矩形，含倒角折减）的最小距离（保守）。"""
    d = min(x, L - x, y, W - y) - chamfer
    return d


def check_graph(graph: dict, root: str | None = None) -> dict:
    """配合校验器：特征存在性 + 孔径/过盈/壁厚/同轴度。"""
    min_wall = float(graph.get("min_wall_mm", 1.2))
    features = _feat_index(graph)
    parts = {p["part_id"]: p for p in graph.get("parts", [])}
    violations, notes = [], []
    cache = {}
    checked_features = set()

    def viol(code, msg, feature_id=None, joint_id=None, part_id=None, **extra):
        v = {"code": code, "message": msg}
        if feature_id:
            v["feature_id"] = feature_id
        if joint_id:
            v["joint_id"] = joint_id
        if part_id:
            v["part_id"] = part_id
        v.update(extra)
        violations.append(v)

    # 1) 特征几何存在性（STL 顶点 + STEP 点；两边都要有才能算可见）
    geometry_checked_parts = set()
    for p in graph.get("parts", []):
        pid = p["part_id"]
        geo = p.get("geometry")
        if not geo:
            continue  # 标准件
        stl_ok, step_ok = _part_geom_files(p, root)
        if root:
            if not stl_ok:
                viol("geometry_missing", f"{pid} 缺 STL 文件", part_id=pid)
            if geo.get("step") and not step_ok:
                viol("geometry_missing", f"{pid} 缺 STEP 文件", part_id=pid)
        pts = _point_list_for_part(p, root, cache)
        geometry_checked_parts.add(pid)
        for f in graph.get("features", []):
            if f.get("part") != pid:
                continue
            checked_features.add(f["feature_id"])
            if not geometry_has_feature(pts, f):
                viol("feature_not_in_geometry",
                     f"特征 {f['feature_id']}（{f.get('type')}）在 {pid} 的几何里找不到："
                     f"孔/螺柱可能被删掉或与特征表不一致",
                     feature_id=f["feature_id"], part_id=pid)
            elif root and geo.get("step"):
                spts = read_step_points(os.path.join(root, geo["step"])) if step_ok else []
                if spts and not geometry_has_feature(spts, f):
                    viol("feature_not_in_step",
                         f"特征 {f['feature_id']}（{f.get('type')}）在 {pid} 的 STEP 里找不到",
                         feature_id=f["feature_id"], part_id=pid)

    # 2) 逐 joint 配合校验
    for j in graph.get("joints", []):
        jid = j.get("joint_id", "?")
        jty = (j.get("type") or "").lower()
        refs = j.get("feature_refs") or []
        tol = j.get("tolerance") or {}
        jf = []
        for ref in refs:
            f = features.get(ref)
            if not f:
                viol("feature_missing",
                     f"joint {jid} 引用的特征 {ref} 不在特征表/几何里（特征丢失）",
                     feature_id=ref, joint_id=jid)
                continue
            checked_features.add(ref)
            jf.append(f)
            pf = parts.get(f.get("part"))
            # 引用到的特征，若所属件有几何，必须真存在于几何
            if pf and pf.get("geometry") and f.get("geometry_visible", True):
                if f.get("part") in geometry_checked_parts and not geometry_has_feature(
                        cache.get(f["part"], []), f):
                    # 避免与 1) 重复报（1 已按 part 扫描过）；这里只在 1) 没扫到时补
                    if not any(v.get("code") == "feature_not_in_geometry"
                               and v.get("feature_id") == ref for v in violations):
                        viol("feature_not_in_geometry",
                             f"特征 {ref} 在 {f.get('part')} 几何里不存在",
                             feature_id=ref, joint_id=jid, part_id=f.get("part"))

        # 同轴度：同一 joint 在不同件上的特征中心投影距离
        coaxial_lim = float(tol.get("coaxiality_mm", j.get("coaxiality_mm", 0.05)))
        for a in range(len(jf)):
            for b in range(a + 1, len(jf)):
                fa, fb = jf[a], jf[b]
                if fa.get("part") == fb.get("part"):
                    continue
                ca = fa.get("center_mm") or [fa.get("cx", 0), fa.get("cy", 0)]
                cb = fb.get("center_mm") or [fb.get("cx", 0), fb.get("cy", 0)]
                # 若两件有 placement，则比较世界坐标
                pa = parts.get(fa.get("part"), {}).get("placement_mm", [0, 0, 0])
                pb = parts.get(fb.get("part"), {}).get("placement_mm", [0, 0, 0])
                off = math.hypot((ca[0] + pa[0]) - (cb[0] + pb[0]),
                                 (ca[1] + pa[1]) - (cb[1] + pb[1]))
                if off > coaxial_lim + 1e-9:
                    viol("coaxiality_exceeded",
                         f"joint {jid}: {fa['feature_id']} 与 {fb['feature_id']} 同轴度偏差 "
                         f"{off:.3f} mm > {coaxial_lim:.3f} mm",
                         feature_id=fb["feature_id"], joint_id=jid,
                         actual_mm=round(off, 4), limit_mm=coaxial_lim)

        if jty == "screw":
            head = _parse_thread(j)
            d_s = float(j.get("screw_d_mm", head["d_mm"]))
            clr_min = float(tol.get("clearance_min_mm", 0.1))
            clr_max = float(tol.get("clearance_max_mm", 0.6))
            pilot_lo = float(tol.get("pilot_min_factor", 0.75))
            pilot_hi = float(tol.get("pilot_max_factor", 0.88))
            has_clearance = False
            for f in jf:
                ty = f.get("type")
                pid = f.get("part")
                if ty == "boss":
                    pilot = float(f["hole_d_mm"])
                    od = float(f["od_mm"])
                    if f.get("through"):
                        clr = pilot - d_s
                        if not (clr_min - 1e-9 <= clr <= clr_max + 1e-9):
                            viol("clearance_out_of_range",
                                 f"{f['feature_id']}: 过孔径 {pilot:g} 与螺钉 M{d_s:g} 间隙 {clr:.2f} mm"
                                 f"（要求 {clr_min:g}–{clr_max:g}）",
                                 feature_id=f["feature_id"], joint_id=jid, part_id=pid,
                                 actual_mm=round(clr, 4), limit_mm=[clr_min, clr_max])
                        else:
                            has_clearance = True
                    else:
                        if not (pilot_lo * d_s - 1e-9 <= pilot <= pilot_hi * d_s + 1e-9):
                            viol("pilot_hole_out_of_range",
                                 f"{f['feature_id']}: 自攻底孔 φ{pilot:g} 不在 M{d_s:g} 推荐区间 "
                                 f"[{pilot_lo * d_s:.2f}, {pilot_hi * d_s:.2f}] mm（易滑牙/胀裂）",
                                 feature_id=f["feature_id"], joint_id=jid, part_id=pid,
                                 actual_mm=pilot, limit_mm=[round(pilot_lo * d_s, 3),
                                                            round(pilot_hi * d_s, 3)])
                    boss_wall = (od - pilot) / 2.0
                    if boss_wall < min_wall - 1e-9:
                        viol("wall_thickness_below_min",
                             f"{f['feature_id']}: 螺柱壁厚 ({od:g}-{pilot:g})/2 = {boss_wall:.2f} mm"
                             f" < {min_wall:g} mm",
                             feature_id=f["feature_id"], joint_id=jid, part_id=pid,
                             actual_mm=round(boss_wall, 4), limit_mm=min_wall)
                elif ty in ("through_hole", "counterbore", "pin_hole"):
                    d_h = float(f["d_mm"])
                    clr = d_h - d_s
                    if not (clr_min - 1e-9 <= clr <= clr_max + 1e-9):
                        viol("clearance_out_of_range",
                             f"{f['feature_id']}: 过孔径 φ{d_h:g} 与螺钉 φ{d_s:g} 间隙 {clr:.2f} mm"
                             f"（要求 {clr_min:g}–{clr_max:g}）",
                             feature_id=f["feature_id"], joint_id=jid, part_id=pid,
                             actual_mm=round(clr, 4), limit_mm=[clr_min, clr_max])
                    else:
                        has_clearance = True
                    if ty == "counterbore":
                        cb_d = float(f["cb_d_mm"])
                        cb_depth = float(f["cb_depth_mm"])
                        if cb_d - head["head_d_mm"] < 0.2 - 1e-9:
                            viol("counterbore_head_clearance",
                                 f"{f['feature_id']}: 沉头孔 φ{cb_d:g} 比 M{d_s:g} 螺钉头 "
                                 f"φ{head['head_d_mm']:g} 余量不足 0.2 mm",
                                 feature_id=f["feature_id"], joint_id=jid, part_id=pid)
                        if cb_depth < head["head_h_mm"] - 1e-9:
                            viol("counterbore_depth_insufficient",
                                 f"{f['feature_id']}: 沉头深 {cb_depth:g} < 头高 {head['head_h_mm']:g}",
                                 feature_id=f["feature_id"], joint_id=jid, part_id=pid)
                        # 沉头下剩余壁厚
                        t_plate = float(f.get("z1_mm", 0.0)) - float(f.get("z0_mm", 0.0))
                        remain = t_plate - cb_depth
                        if remain < 0.8 - 1e-9:
                            viol("wall_thickness_below_min",
                                 f"{f['feature_id']}: 沉头下剩余壁厚 {remain:.2f} mm < 0.8 mm",
                                 feature_id=f["feature_id"], joint_id=jid, part_id=pid)
                # 板件孔到边界的最小壁厚
                if ty in ("through_hole", "pin_hole", "counterbore", "interference_bore"):
                    pf = parts.get(pid)
                    if pf and pf.get("kind") in ("plate", "cover", "board", "bracket"):
                        geo_s = pf.get("geometry") or {}
                        dims = geo_s.get("dims_mm") or []
                        if len(dims) >= 3:
                            L, W = float(dims[0]), float(dims[1])
                            # 特征坐标为局部坐标（几何建在 0..L / 0..W 上）
                            x, y = float(f.get("cx")), float(f.get("cy"))
                            ch = float(geo_s.get("chamfer_mm", 0.0))
                            edge = _dist_to_rect_edge(x, y, L, W, ch) - float(f["d_mm"]) / 2.0
                            if edge < min_wall - 1e-9:
                                viol("wall_thickness_below_min",
                                     f"{f['feature_id']}: 孔边到外轮廓只剩 {edge:.2f} mm < {min_wall:g} mm",
                                     feature_id=f["feature_id"], joint_id=jid, part_id=pid,
                                     actual_mm=round(edge, 4), limit_mm=min_wall)
            if not has_clearance and jf:
                notes.append(f"{jid}: 未找到过孔特征（仅自攻底孔），跳过间隙判定")

        elif jty == "pin":
            d_p = float(j.get("pin_d_mm", tol.get("nominal_mm", 3.0)))
            max_int = float(tol.get("max_interference_mm", 0.05))
            min_int = float(tol.get("min_interference_mm", 0.0))
            declared = j.get("interference_mm")
            for f in jf:
                ty = f.get("type")
                if ty not in ("pin_hole", "through_hole", "boss", "interference_bore"):
                    continue
                ftol = f.get("tolerance") or {}
                hb = ftol.get("hole_band", tol.get("hole_band", "H7"))
                sb = ftol.get("shaft_band", tol.get("shaft_band", "p6"))
                fit = iso_fit(d_p, hb, sb)
                lo = fit["min_interference_mm"]
                hi = fit["max_interference_mm"]
                if lo < min_int - 1e-9:
                    viol("min_interference_below_required",
                         f"{f['feature_id']}: {hb}/{sb} 最小过盈 {lo:.4f} mm < 要求 {min_int:.4f} mm"
                         f"（会松/可转动）",
                         feature_id=f["feature_id"], joint_id=jid, part_id=f.get("part"),
                         actual_mm=lo, limit_mm=min_int, fit=fit)
                if hi > max_int + 1e-9:
                    viol("max_interference_exceeded",
                         f"{f['feature_id']}: {hb}/{sb} 最大过盈 {hi:.4f} mm > 上限 {max_int:.4f} mm"
                         f"（压装应力/拉伤风险）",
                         feature_id=f["feature_id"], joint_id=jid, part_id=f.get("part"),
                         actual_mm=hi, limit_mm=max_int, fit=fit)
                # 实际几何孔径也要落在公差带内（名义 + H7）
                d_h = float(f.get("d_mm", d_p))
                if d_h < fit["hole_min_mm"] - 1e-9 or d_h > fit["hole_max_mm"] + 1e-9:
                    viol("hole_outside_tolerance_band",
                         f"{f['feature_id']}: 孔径 φ{d_h:g} 不在 {hb} 公差带 "
                         f"[{fit['hole_min_mm']:.3f}, {fit['hole_max_mm']:.3f}] mm",
                         feature_id=f["feature_id"], joint_id=jid, part_id=f.get("part"))
                if declared is not None and not (lo - 1e-9 <= abs(float(declared)) <= hi + 1e-9):
                    # 声明过盈量按名义配合过盈区间核对；允许声明的就是区间内某值
                    if abs(float(declared)) > hi + 1e-9:
                        viol("interference_exceeds_fit",
                             f"{f['feature_id']}: 声明过盈 {declared} mm 超过 {hb}/{sb} 上限 {hi:.4f} mm",
                             feature_id=f["feature_id"], joint_id=jid, part_id=f.get("part"))

        elif jty in ("press_fit", "interference"):
            lo = float(tol.get("min_interference_mm", 0.0))
            hi = float(tol.get("max_interference_mm", 0.1))
            bore = next((f for f in jf if f.get("type") in ("interference_bore", "pin_hole",
                                                             "through_hole", "boss")), None)
            shaft = next((f for f in jf if f.get("type") in ("pin_shaft", "screw_shaft")), None)
            if bore is None:
                viol("feature_missing", f"joint {jid}: 过盈配合缺少孔特征", joint_id=jid)
            else:
                d_bore = float(bore.get("d_mm", bore.get("hole_d_mm", 0.0)))
                d_shaft = float(j.get("shaft_d_mm", (shaft or {}).get("d_mm", d_bore)))
                inter = d_shaft - d_bore
                if inter < lo - 1e-9 or inter > hi + 1e-9:
                    viol("interference_out_of_range",
                         f"{bore['feature_id']}: 实际过盈 {inter:.4f} mm 不在 [{lo:.4f}, {hi:.4f}] mm",
                         feature_id=bore["feature_id"], joint_id=jid, part_id=bore.get("part"),
                         actual_mm=round(inter, 4), limit_mm=[lo, hi])
                pf = parts.get(bore.get("part"))
                if pf and pf.get("kind") in ("plate", "cover", "board", "bracket"):
                    dims = (pf.get("geometry") or {}).get("dims_mm") or []
                    if len(dims) >= 3:
                        edge = _dist_to_rect_edge(float(bore.get("cx")), float(bore.get("cy")),
                                                  float(dims[0]), float(dims[1]),
                                                  float((pf.get("geometry") or {}).get("chamfer_mm", 0.0)))
                        edge -= d_bore / 2.0
                        if edge < min_wall - 1e-9:
                            viol("wall_thickness_below_min",
                                 f"{bore['feature_id']}: 过盈孔边到外轮廓 {edge:.2f} mm < {min_wall:g} mm",
                                 feature_id=bore["feature_id"], joint_id=jid,
                                 part_id=bore.get("part"), actual_mm=round(edge, 4), limit_mm=min_wall)
                if shaft is not None and shaft.get("d_mm") is not None:
                    if abs(float(shaft["d_mm"]) - d_shaft) > 0.01:
                        viol("shaft_diameter_mismatch",
                             f"{shaft['feature_id']}: 轴径 {shaft['d_mm']} 与 joint 声明 {d_shaft} 不一致",
                             feature_id=shaft["feature_id"], joint_id=jid)

        elif jty == "dovetail":
            slot = next((f for f in jf if f.get("type") in ("dovetail_slot", "slot")), None)
            tab = next((f for f in jf if f.get("type") in ("dovetail_tab", "tab")), None)
            if slot is None or tab is None:
                viol("feature_missing", f"joint {jid}: 榫卯需要槽+榫两个特征", joint_id=jid)
            else:
                clr = float(j.get("clearance_mm", 0.1))
                sw, tw = float(slot.get("bottom_w_mm", 0)), float(tab.get("bottom_w_mm", 0))
                if tw > sw - clr + 1e-9:
                    viol("dovetail_interference",
                         f"{jid}: 榫头底宽 {tw:g} 与榫槽 {sw:g} 配合间隙不足 {clr:g} mm",
                         feature_id=tab["feature_id"], joint_id=jid)

        elif jty in ("snap",):
            for f in jf:
                if f.get("type") == "snap_seat" and not f.get("w_mm"):
                    viol("snap_seat_incomplete", f"{f['feature_id']}: 卡扣座缺少槽宽 w_mm",
                         feature_id=f["feature_id"], joint_id=jid)

        elif jty not in ("fixed", "revolute", "prismatic", "cylindrical", ""):
            notes.append(f"{jid}: 未知 joint 类型 {jty}，未做配合校验")

    # 3) 未被任何 joint 引用的特征（孤立特征提示，不算失败）
    orphan = [f["feature_id"] for f in graph.get("features", [])
              if f.get("joint_id") is None and f["feature_id"] not in checked_features]
    if orphan:
        notes.append(f"未绑定 joint 的特征 {len(orphan)} 个：{', '.join(orphan[:6])}")

    passed = not violations
    return {
        "schema": SCHEMA_CHECK,
        "asset": graph.get("asset", ""),
        "generated_at": now_iso(),
        "pass": passed,
        "min_wall_mm": min_wall,
        "checked_parts": len(graph.get("parts", [])),
        "checked_joints": len(graph.get("joints", [])),
        "checked_features": len(checked_features),
        "violations": violations,
        "notes": notes,
        "conclusion": (
            f"配合校验通过：{len(graph.get('joints', []))} 个 joint、{len(checked_features)} 个特征"
            f"（孔径/过盈/壁厚/同轴度/STL+STEP 可见性）全部合格"
            if passed else
            f"配合校验失败：{len(violations)} 条违规（{', '.join(sorted({v['code'] for v in violations}))}）"
        ),
    }


def check_graph_file(graph_path: str, root: str | None = None) -> dict:
    graph = load_json(graph_path)
    if root is None:
        gdir = os.path.dirname(os.path.abspath(graph_path))
        root = os.path.dirname(gdir) if os.path.basename(gdir) == "assembly" else gdir
    return check_graph(graph, root)


# ---------------------------------------------------------------- 验收样例

def shell_cover_spec() -> dict:
    """「外壳 + 底盖」两件：4 螺柱 + 2 定位销（H7/p6）。"""
    L, W, H = 120.0, 80.0, 40.0
    wall, floor_t = 1.8, 1.8
    screw_xy = [(12.0, 12.0), (108.0, 12.0), (12.0, 68.0), (108.0, 68.0)]
    pin_xy = [(40.0, 60.0), (80.0, 60.0)]
    shell_feats, cover_feats, joints = [], [], []
    for i, (x, y) in enumerate(screw_xy, 1):
        shell_feats.append({"feature_id": f"F-shell-boss-{i}", "joint_id": f"J{i}",
                            "type": "boss", "cx": x, "cy": y, "od_mm": 6.5,
                            "hole_d_mm": 2.5, "top_z_mm": 11.8, "through": False,
                            "tolerance": {"fit": "自攻底孔", "note": "M3 自攻底孔 φ2.5"}})
        cover_feats.append({"feature_id": f"F-cover-hole-{i}", "joint_id": f"J{i}",
                            "type": "through_hole", "cx": x, "cy": y, "d_mm": 3.4,
                            "tolerance": {"fit": "H12/g6", "note": "M3 过孔 φ3.4（单边 0.2）"}})
        joints.append({"joint_id": f"J{i}", "type": "screw", "parts": ["shell", "cover"],
                       "feature_refs": [f"F-shell-boss-{i}", f"F-cover-hole-{i}"],
                       "thread": "M3", "screw_d_mm": 3.0, "tool": "phillips_ph1",
                       "torque_nm": 0.6, "preload_n": 500.0, "direction": [0, 0, -1],
                       "axis": [0, 0, 1], "tolerance": {"coaxiality_mm": 0.05}})
    for i, (x, y) in enumerate(pin_xy, 1):
        shell_feats.append({"feature_id": f"F-shell-pin-{i}", "joint_id": f"J{4 + i}",
                            "type": "pin_hole", "cx": x, "cy": y, "d_mm": 3.0,
                            "tolerance": {"hole_band": "H7", "shaft_band": "p6"}})
        cover_feats.append({"feature_id": f"F-cover-pin-{i}", "joint_id": f"J{4 + i}",
                            "type": "pin_hole", "cx": x, "cy": y, "d_mm": 3.0,
                            "tolerance": {"hole_band": "H7", "shaft_band": "p6"}})
        joints.append({"joint_id": f"J{4 + i}", "type": "pin", "parts": ["shell", "cover"],
                       "feature_refs": [f"F-shell-pin-{i}", f"F-cover-pin-{i}"],
                       "pin_d_mm": 3.0, "tool": "press_fixture", "direction": [0, 0, -1],
                       "axis": [0, 0, 1],
                       "tolerance": {"hole_band": "H7", "shaft_band": "p6",
                                     "min_interference_mm": 0.0, "max_interference_mm": 0.05,
                                     "coaxiality_mm": 0.05}})
    return {
        "schema": "yuheng.assembly.spec@1", "asset": "s5-shell-cover", "units": "mm",
        "min_wall_mm": 1.2,
        "parts": [
            {"part_id": "shell", "name": "外壳", "kind": "tray", "material": "petg",
             "process": "fdm", "fixed": True, "placement_mm": [0, 0, 0],
             "geometry": {"size_mm": [L, W, H], "wall_mm": wall, "floor_mm": floor_t,
                          "fillet_mm": 6.0},
             "features": shell_feats},
            {"part_id": "cover", "name": "底盖", "kind": "plate", "material": "petg",
             "process": "fdm", "placement_mm": [0, 0, H],
             "geometry": {"size_mm": [L, W, 3.0], "chamfer_mm": 1.0},
             "features": cover_feats},
        ],
        "joints": joints,
    }


def two_plates_spec() -> dict:
    """「两板 + 4 螺钉 + 2 销」：给 PC-14 装配图门禁用的 8 件样例。"""
    L, W, T = 100.0, 60.0, 4.0
    screw_xy = [(12.0, 12.0), (88.0, 12.0), (12.0, 48.0), (88.0, 48.0)]
    pin_xy = [(36.0, 30.0), (64.0, 30.0)]
    top_feats, bot_feats, parts, joints = [], [], [], []
    for i, (x, y) in enumerate(screw_xy, 1):
        bot_feats.append({"feature_id": f"F-bot-hole-{i}", "joint_id": f"J{i}",
                          "type": "through_hole", "cx": x, "cy": y, "d_mm": 3.4})
        top_feats.append({"feature_id": f"F-top-hole-{i}", "joint_id": f"J{i}",
                          "type": "through_hole", "cx": x, "cy": y, "d_mm": 3.4})
        parts.append({"part_id": f"screw_{i}", "name": f"M3×12 内六角螺钉 {i}",
                      "kind": "fastener", "material": "steel304",
                      "placement_mm": [x - 1.5, y - 1.5, -2.0],
                      "bbox_mm": {"min": [0, 0, 0], "max": [3.0, 3.0, 12.0]},
                      "features": [{"feature_id": f"F-screw-shaft-{i}", "joint_id": f"J{i}",
                                    "type": "screw_shaft", "d_mm": 3.0, "length_mm": 12.0}]})
        joints.append({"joint_id": f"J{i}", "type": "screw",
                       "parts": ["plate_bottom", "plate_top", f"screw_{i}"],
                       "feature_refs": [f"F-bot-hole-{i}", f"F-top-hole-{i}"],
                       "thread": "M3", "screw_d_mm": 3.0, "tool": "hex_key_2.5",
                       "torque_nm": 1.2, "preload_n": 1800.0,
                       "direction": [0, 0, 1], "axis": [0, 0, -1],
                       "tolerance": {"coaxiality_mm": 0.05}})
    for i, (x, y) in enumerate(pin_xy, 1):
        bot_feats.append({"feature_id": f"F-bot-pin-{i}", "joint_id": f"J{4 + i}",
                          "type": "pin_hole", "cx": x, "cy": y, "d_mm": 3.0})
        top_feats.append({"feature_id": f"F-top-pin-{i}", "joint_id": f"J{4 + i}",
                          "type": "pin_hole", "cx": x, "cy": y, "d_mm": 3.0})
        parts.append({"part_id": f"pin_{i}", "name": f"定位销 φ3×14 {i}", "kind": "pin",
                      "material": "steel304", "placement_mm": [x - 1.5, y - 1.5, -2.0],
                      "bbox_mm": {"min": [0, 0, 0], "max": [3.0, 3.0, 14.0]},
                      "features": [{"feature_id": f"F-pin-shaft-{i}", "joint_id": f"J{4 + i}",
                                    "type": "pin_shaft", "d_mm": 3.0, "length_mm": 14.0}]})
        joints.append({"joint_id": f"J{4 + i}", "type": "pin",
                       "parts": ["plate_bottom", "plate_top", f"pin_{i}"],
                       "feature_refs": [f"F-bot-pin-{i}", f"F-top-pin-{i}"],
                       "pin_d_mm": 3.0, "tool": "press_fixture",
                       "direction": [0, 0, 1], "axis": [0, 0, -1],
                       "tolerance": {"hole_band": "H7", "shaft_band": "p6",
                                     "min_interference_mm": 0.0, "max_interference_mm": 0.05,
                                     "coaxiality_mm": 0.05}})
    parts.insert(0, {"part_id": "plate_top", "name": "上板", "kind": "plate",
                     "material": "aluminum6061", "placement_mm": [0, 0, T],
                     "geometry": {"size_mm": [L, W, T], "chamfer_mm": 1.0},
                     "features": top_feats})
    parts.insert(0, {"part_id": "plate_bottom", "name": "底板", "kind": "plate",
                     "material": "aluminum6061", "fixed": True, "placement_mm": [0, 0, 0],
                     "geometry": {"size_mm": [L, W, T], "chamfer_mm": 1.0},
                     "features": bot_feats})
    return {"schema": "yuheng.assembly.spec@1", "asset": "s5-two-plates", "units": "mm",
            "min_wall_mm": 1.2, "parts": parts, "joints": joints}


def selftest(out_root: str) -> dict:
    """验收自检：正常件 pass → 删销孔 fail 且报 feature_id → 两板样例 pass。"""
    ensure_dir(out_root)
    checks = {}
    # 1) 外壳+底盖：4 螺柱 + 2 销，应 pass
    a = os.path.join(out_root, "shell_cover")
    r = build(shell_cover_spec(), a)
    checks["shell_cover_pass"] = {"ok": bool(r["pass"]), "violations": r["violations"]}

    # 2) 删掉底盖和外壳的销孔几何 → 特征丢失 → fail 且报 feature_id
    b = os.path.join(out_root, "shell_cover_tampered")
    tampered = shell_cover_spec()
    tampered["__drop_geometry_features"] = ["F-shell-pin-1", "F-cover-pin-1"]
    r2 = build(tampered, b)
    ids = sorted({v.get("feature_id") for v in r2["violations"] if v.get("feature_id")})
    checks["tamper_reports_feature_id"] = {
        "ok": (not r2["pass"]) and ("F-cover-pin-1" in ids) and ("F-shell-pin-1" in ids),
        "violations": r2["violations"], "feature_ids": ids,
    }

    # 3) 两板 + 4 螺钉 + 2 销：pass
    c = os.path.join(out_root, "two_plates")
    r3 = build(two_plates_spec(), c)
    checks["two_plates_pass"] = {"ok": bool(r3["pass"]), "violations": r3["violations"]}

    # 4) 过盈超限（人为改 max_interference=0.001 → H7/p6 0.002..0.018 超限）→ fail
    d = os.path.join(out_root, "over_interference")
    over = shell_cover_spec()
    over["joints"][4]["tolerance"]["max_interference_mm"] = 0.001
    r4 = build(over, d)
    checks["over_interference_fails"] = {
        "ok": (not r4["pass"]) and any(v["code"] == "max_interference_exceeded"
                                       for v in r4["violations"]),
        "violations": r4["violations"],
    }
    ok = all(v["ok"] for v in checks.values())
    return {"ok": ok, "checks": checks, "out": os.path.abspath(out_root)}


# ---------------------------------------------------------------- CLI

def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description="连接特征几何 + Joint↔feature 绑定 + 配合校验（PC-13）")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_build = sub.add_parser("build", help="按 spec 生成几何/绑定/校验")
    p_build.add_argument("--spec", required=True)
    p_build.add_argument("--out", required=True)
    p_build.add_argument("--no-step", action="store_true")

    p_check = sub.add_parser("check", help="只跑配合校验（G9 调用）")
    p_check.add_argument("--graph", required=True)
    p_check.add_argument("--root", default="")
    p_check.add_argument("--out", default="")

    p_demo = sub.add_parser("demo", help="生成内置验收样例（shell_cover / two_plates）")
    p_demo.add_argument("--case", choices=["shell_cover", "two_plates"], required=True)
    p_demo.add_argument("--out", required=True)

    p_self = sub.add_parser("selftest", help="跑 PC-13 验收自检")
    p_self.add_argument("--out", default="")

    p_fit = sub.add_parser("fit", help="查 ISO 配合区间")
    p_fit.add_argument("--d", type=float, required=True)
    p_fit.add_argument("--hole", default="H7")
    p_fit.add_argument("--shaft", default="p6")

    args = ap.parse_args(argv)
    if args.cmd == "build":
        spec = load_json(args.spec)
        res = build(spec, args.out, write_step=not args.no_step)
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return 0 if res["pass"] else 1
    if args.cmd == "check":
        res = check_graph_file(args.graph, args.root or None)
        if args.out:
            save_json(args.out, res)
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return 0 if res["pass"] else 1
    if args.cmd == "demo":
        spec = shell_cover_spec() if args.case == "shell_cover" else two_plates_spec()
        res = build(spec, args.out)
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return 0 if res["pass"] else 1
    if args.cmd == "selftest":
        out = args.out or os.path.join(HERE, "..", "..", "..", "..", "runs", "s5", "pc13_selftest")
        res = selftest(out)
        print(json.dumps(res, ensure_ascii=False, indent=2))
        return 0 if res["ok"] else 1
    if args.cmd == "fit":
        print(json.dumps(iso_fit(args.d, args.hole, args.shaft), ensure_ascii=False, indent=2))
        return 0
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
