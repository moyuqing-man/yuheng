"""把「外观拆解件」做成可直接 3D 打印的薄壁实体，并跑 FDM 门禁。

为什么单独一步：
  外观 3D（GLB）是识图重建的浅浮雕，没有壁厚与内腔，切片软件切不出来；
  工程件（G9）是承力板 / 方管，覆盖不到上壳、电池仓、机臂罩、脚垫这些外观件。
  本脚本按标注尺寸生成「开口抽壳 + 盲孔螺柱」的可打印实体，逐件出 STL / STEP，
  再交给 manufacturable-part-gate 用 fdm 工艺档案判 G0–G6，并补一层打印前检查
  （首层接触面积、打印体积、最小孔径、材料用量与时长估算）。

能保证的：几何是参数化实体（水密、流形、壁厚可测），门禁判据可复算。
不能保证的：没切片、没上机、没实测收缩与翘曲；孔位是设计假设，装配前需配作。
"""

from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import pc_core
from pc_core import (ensure_dir, load_json, now_iso, save_json, sha256_file,
                     utf8_stdout, write_stl_binary)

import part_geom
import step_export

SKILL_ROOT = os.path.dirname(os.path.dirname(HERE))
PARTGATE = os.path.join(SKILL_ROOT, "manufacturable-part-gate", "scripts", "partgate.py")
PROFILES = os.path.join(SKILL_ROOT, "manufacturable-part-gate", "assets",
                        "process-profiles.json")

# 打印机与工艺档案（0.4 mm 喷嘴的常见桌面机；换机器只改这里）
PRINTER = {
    "name": "FDM 桌面机（0.4 mm 喷嘴）",
    "build_mm": [220.0, 220.0, 250.0],
    "nozzle_mm": 0.4,
    "layer_mm": 0.2,
    "flow_mm3_s": 8.0,
    "min_wall_mm": 1.2,
    "min_hole_mm": 1.0,
    "max_overhang_deg": 45,
    "bed_margin_mm": 5.0,
}

DENSITY = {"petg": 1.27e-3, "pla": 1.24e-3, "pc": 1.20e-3, "pa12": 1.01e-3}

# 尺寸链 C1：机臂罩是「套在 21×21 方管外」的整流罩，外形不能等于方管外形，
# 否则内腔 = 21 - 2×1.8 = 17.4 mm，直接干涉 3.6 mm。取 21 + 2×1.8 + 2×0.5 = 25.6，
# 内腔 22.0 → 单边名义 0.5；极值法下限 0.13（见 chain/stackup.py 的 C1）。
COVER_SECTION_MM = 25.6
# 尺寸链 C2：φ2.8 底孔对 M3 自攻只留 0.05 单边成形量，牙高不足易滑牙；
# φ2.5 给出 0.20 单边，落在 0.10–0.30 的推荐区间。
PILOT_HOLE_MM = 2.5

# G4 物理校核：外观件不做承载校核，只做装配误差预算（可手算复核）
CALCS = {
    "tray": {"name": "螺柱孔装配误差预算", "type": "error_budget",
             "inputs": {"allowance_um": 500,
                        "items": [{"value_um": 150, "source": "FDM 孔位定位"},
                                  {"value_um": 100, "source": "孔径收缩/圆度"},
                                  {"value_um": 60, "source": "M3 自攻螺钉外径公差"}]}},
    "sleeve": {"name": "套装间隙误差预算", "type": "error_budget",
               "inputs": {"allowance_um": 600,
                          "items": [{"value_um": 200, "source": "FDM 内腔尺寸偏差"},
                                    {"value_um": 120, "source": "打印收缩"},
                                    {"value_um": 80, "source": "被套件外形公差"}]}},
    "plate": {"name": "安装孔位误差预算", "type": "error_budget",
              "inputs": {"allowance_um": 800,
                         "items": [{"value_um": 300, "source": "FDM 孔位定位"},
                                   {"value_um": 150, "source": "孔径收缩"},
                                   {"value_um": 100, "source": "起落架孔位公差"}]}},
}

# 外观件 → 打印件：只收「壳体 / 罩 / 垫」；外购总成与已由工程件覆盖的件显式排除
PRINTABLE = [
    {"source": "M1.1", "source_class": "外观整件", "part": "shell_canopy",
     "label": "上壳（抽壳件）", "kind": "tray",
     "material": "petg", "wall": 1.8, "floor": 1.8, "fillet": 6.0, "depth_mm": 105.0,
     "boss_od": 6.5, "pilot_mm": PILOT_HOLE_MM, "boss_h": 10.0, "boss_inset": 9.0,
     "orientation": "翻转 180° 打印：外顶面贴床、开口朝上，免支撑",
     "function": "保护内部电控；4 个盲孔螺柱与底盘用 M3 自攻螺钉连接",
     "note": "深度 105 mm 取机身 M1 名义宽度（单视角测不到第三个方向）"},
    {"source": "M1.2", "source_class": "机身 L3 子件（上壳对配件）", "part": "shell_battery_bay",
     "label": "电池仓（抽壳件）", "kind": "tray",
     "material": "petg", "wall": 1.8, "floor": 1.8, "fillet": 4.0, "depth_mm": 60.0,
     "boss_od": 6.5, "pilot_mm": PILOT_HOLE_MM, "boss_h": 10.0, "boss_inset": 9.0,
     "orientation": "正放打印：底板贴床、开口朝上，免支撑",
     "function": "电池承载与限位；4 个盲孔螺柱与底盘连接",
     "note": "深度 60 mm 与工程件 battery_tray 的深度假设一致"},
    {"source": "M2.1", "source_class": "外观组 M2 的 L3 子件", "part": "cover_arm_fl",
     "label": "左前机臂罩", "kind": "sleeve",
     "material": "petg", "wall": 1.8, "chamfer": 0.8, "section_mm": COVER_SECTION_MM,
     "orientation": "竖放打印：方管轴线沿 Z，首层为方环，免支撑",
     "function": "套在 21×21 机臂外的整流罩",
     "note": f"外形 {COVER_SECTION_MM:.1f} = 机臂 21 + 2×壁厚 1.8 + 2×0.5 装配余量（尺寸链 C1）"},
    {"source": "M2.2", "source_class": "外观组 M2 的 L3 子件", "part": "cover_arm_fr",
     "label": "右前机臂罩", "kind": "sleeve",
     "material": "petg", "wall": 1.8, "chamfer": 0.8, "section_mm": COVER_SECTION_MM,
     "orientation": "竖放打印：方管轴线沿 Z，首层为方环，免支撑",
     "function": "套在 21×21 机臂外的整流罩",
     "note": f"外形 {COVER_SECTION_MM:.1f} = 机臂 21 + 2×壁厚 1.8 + 2×0.5 装配余量（尺寸链 C1）"},
    {"source": "M2.3", "source_class": "外观组 M2 的 L3 子件", "part": "cover_arm_rl",
     "label": "左后机臂罩", "kind": "sleeve",
     "material": "petg", "wall": 1.8, "chamfer": 0.8, "section_mm": COVER_SECTION_MM,
     "orientation": "竖放打印：方管轴线沿 Z，首层为方环，免支撑",
     "function": "套在 21×21 机臂外的整流罩",
     "note": f"外形 {COVER_SECTION_MM:.1f} = 机臂 21 + 2×壁厚 1.8 + 2×0.5 装配余量（尺寸链 C1）"},
    {"source": "M2.4", "source_class": "外观组 M2 的 L3 子件", "part": "cover_arm_rr",
     "label": "右后机臂罩", "kind": "sleeve",
     "material": "petg", "wall": 1.8, "chamfer": 0.8, "section_mm": COVER_SECTION_MM,
     "orientation": "竖放打印：方管轴线沿 Z，首层为方环，免支撑",
     "function": "套在 21×21 机臂外的整流罩",
     "note": f"外形 {COVER_SECTION_MM:.1f} = 机臂 21 + 2×壁厚 1.8 + 2×0.5 装配余量（尺寸链 C1）"},
    {"source": "M5.3", "source_class": "外观整件", "part": "pad_left",
     "label": "左脚垫", "kind": "plate",
     "material": "petg", "thickness": 3.0, "chamfer": 1.2,
     "holes": [{"cx": 0.0, "cy": 0.0, "d": 3.4}],
     "orientation": "平放打印：大面贴床，免支撑",
     "function": "起落架缓冲与防滑垫", "note": "厚度 3 mm 按脚垫弹性与磨损余量取"},
    {"source": "M5.4", "source_class": "外观整件", "part": "pad_right",
     "label": "右脚垫", "kind": "plate",
     "material": "petg", "thickness": 3.0, "chamfer": 1.2,
     "holes": [{"cx": 0.0, "cy": 0.0, "d": 3.4}],
     "orientation": "平放打印：大面贴床，免支撑",
     "function": "起落架缓冲与防滑垫", "note": "厚度 3 mm 按脚垫弹性与磨损余量取"},
]

EXCLUDED = {
    "M2": "组级标注（四根机臂的并集），不是单件",
    "M4": "云台相机为外购总成（CAM-G3），不自制",
    "M4.2": "镜头为外购件，不自制",
    "M5": "组级标注（左右起落架的并集）",
    "M5.1": "起落架腿已由工程件 leg_left（SLS/PA12）覆盖，不重复出打印件",
    "M5.2": "起落架腿已由工程件 leg_right（SLS/PA12）覆盖，不重复出打印件",
    "M1": "组级标注（机身），本身不出件；上壳 M1.1 与电池仓 M1.2 分别出件",
}
if (pc_core.PROFILE or {}).get("printable"):
    PRINTABLE = pc_core.PROFILE["printable"]
    EXCLUDED = pc_core.PROFILE.get("print_excluded") or EXCLUDED


def extent_mm(project: dict, part_id: str, scale: float) -> list:
    part = next((p for p in project.get("parts", []) if p.get("id") == part_id), None)
    ext = ((part or {}).get("geometry") or {}).get("axis_extent_px")
    if not ext or len(ext) < 2:
        return []
    return [float(ext[0]) * scale, float(ext[1]) * scale]


def build_geo(spec: dict, ext: list) -> tuple:
    """返回 (geo, dims_mm)。dims 是 XYZ 包围盒口径，与 STL/STEP 回读一致。"""
    kind = spec["kind"]
    wall = float(spec.get("wall", 1.6))
    if kind == "tray":
        L, H = ext[0], ext[1]
        W = float(spec["depth_mm"])
        floor_t = float(spec.get("floor", 1.6))
        inset = float(spec.get("boss_inset", 9.0))
        cx, cy = L / 2.0 - wall - inset, W / 2.0 - wall - inset
        bosses = [{"cx": sx * cx, "cy": sy * cy,
                   "od": float(spec.get("boss_od", 6.5)),
                   "hole_d": float(spec.get("pilot_mm", PILOT_HOLE_MM)),
                   "top_z": min(float(spec.get("boss_h", 10.0)) + floor_t, H - 1.0)}
                  for sx in (-1, 1) for sy in (-1, 1)]
        geo = part_geom.open_tray(L, W, H, wall, floor_t, float(spec.get("fillet", 6.0)),
                                  bosses, name=spec["part"])
        return geo, [L, W, H]
    if kind == "sleeve":
        length = ext[0]
        size = float(spec.get("section_mm", COVER_SECTION_MM))
        chamfer = float(spec.get("chamfer", 0.8))
        geo = part_geom.prism(part_geom.chamfer_rect(size, size, chamfer),
                              [part_geom.chamfer_rect(size - 2.0 * wall, size - 2.0 * wall,
                                                      max(chamfer - wall, 0.0))],
                              length, 0.0, spec["part"])
        return geo, [size, size, length]
    # plate
    L, W = ext[0], ext[1]
    t = float(spec.get("thickness", 3.0))
    holes, circles = [], []
    for h in spec.get("holes", []):
        holes.append(part_geom.hole(float(h["cx"]), float(h["cy"]), float(h["d"])))
        circles.append({"cx": float(h["cx"]), "cy": float(h["cy"]), "r": float(h["d"]) / 2.0})
    geo = part_geom.prism(part_geom.chamfer_rect(L, W, float(spec.get("chamfer", 1.2))),
                          holes, t, 0.0, spec["part"], circles=circles)
    return geo, [L, W, t]


def first_layer_area(geo: dict) -> float:
    """首层接触面积：z 最小且法向朝下的三角面面积（贴床面）。"""
    verts, zmin = geo["verts"], geo["lo"][2]
    total = 0.0
    for a, b, c in geo["tris"]:
        p, q, r = verts[a], verts[b], verts[c]
        if max(abs(p[2] - zmin), abs(q[2] - zmin), abs(r[2] - zmin)) > 1e-6:
            continue
        u = [q[i] - p[i] for i in range(3)]
        v = [r[i] - p[i] for i in range(3)]
        n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]]
        ln = math.sqrt(sum(x * x for x in n))
        if ln < 1e-12 or n[2] / ln > -0.5:
            continue
        total += 0.5 * ln
    return total


def spec_card(spec: dict, model_rel: str, ext_dims: list) -> dict:
    wall = float(spec.get("wall", 3.0))
    return {
        "part_id": spec["part"],
        "function": spec["function"],
        "model": model_rel,
        "material": spec["material"],
        "process": "fdm",
        "loads": {"static_N": 5.0, "torque_Nm": 0.0, "cycles": 0},
        "accuracy": {"tolerance_mm": 0.4, "repeatability_um": 100.0,
                     "allowable_drift_um": 200.0},
        "environment": {"temp_min_C": -10, "temp_max_C": 45, "ingress": "IP43",
                        "vibration": "3 g RMS"},
        "batch": 1,
        "cost_ceiling_cny": 40,
        "interfaces": [
            {"id": "IF1", "type": "plane", "constraints": ["Tz"], "mate": "贴床/装配基准面"},
            {"id": "IF2", "type": "pin", "constraints": ["Tx", "Ty"], "mate": "外形轮廓定位"},
            {"id": "IF3", "type": "screw", "constraints": ["Rx", "Ry", "Rz"], "mate": "M3 自攻/通孔"},
        ],
        "ctq": [
            {"feature": "壁厚", "spec": f"≥ {float(spec.get('wall', 1.6)):.1f} mm",
             "inspection": "卡尺 / 切片预览"},
            {"feature": "外形尺寸", "spec": "±0.4 mm",
             "inspection": "卡尺"},
            {"feature": "首层贴合", "spec": "无翘边、底面平整",
             "inspection": "首件目视"},
        ],
        "datums": ["A: 打印底面（贴床面）", "B: 左侧轮廓", "C: 前端轮廓"],
        "parts": [],
        "safety_factor_min": 2.0,
        "calcs": [CALCS[spec["kind"]]],
        "note": f"外观件，非主要承力件；模型包围盒 {ext_dims} mm。承载校核在 G11 与工程件 G9 里做。",
    }


def run_partgate(card_path: str, out_dir: str) -> dict:
    subprocess.run([sys.executable, PARTGATE, "check", card_path, "--out", out_dir,
                    "--samples", "700"],
                   cwd=out_dir, capture_output=True, text=True)
    p = os.path.join(out_dir, "gate-report.json")
    return load_json(p) if os.path.exists(p) else {}


def fmt(v, n=1) -> str:
    return "—" if v is None else f"{float(v):.{n}f}"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="外观件 → 可 3D 打印薄壁实体 + FDM 门禁")
    ap.add_argument("--project", required=True)
    ap.add_argument("--split", required=True)
    ap.add_argument("--out", required=True, help="输出目录（stl/ step/ gates/ 报表）")
    ap.add_argument("--scale", type=float, default=0.0, help="覆盖 mm/px 比例")
    args = ap.parse_args()

    project = load_json(args.project)
    split = load_json(args.split)
    scale = float(args.scale or split.get("scale_mm_per_px") or 0.194489)
    out = ensure_dir(os.path.abspath(args.out))
    stl_dir = ensure_dir(os.path.join(out, "stl"))
    step_dir = ensure_dir(os.path.join(out, "step"))
    gate_dir = ensure_dir(os.path.join(out, "gates"))

    rows, open_items = [], []
    for spec in PRINTABLE:
        ext = extent_mm(project, spec["source"], scale)
        if not ext:
            open_items.append(f'{spec["part"]}: 上游缺少 {spec["source"]} 的几何尺寸，跳过')
            continue
        geo, dims = build_geo(spec, ext)
        verts, tris = part_geom.mesh(geo)
        stl_path = os.path.join(stl_dir, f'{spec["part"]}.stl')
        write_stl_binary(stl_path, verts, tris)

        step_path = os.path.join(step_dir, f'{spec["part"]}.step')
        expect_vol = geo.get("volume_exact_mm3") or part_geom.volume(geo)
        step_export.build_part_step(step_path, spec["part"], geo)
        cz = (geo["lo"][2] + geo["hi"][2]) / 2.0
        step_check = step_export.check_part(step_path, [round(d, 3) for d in dims],
                                           expect_volume=round(expect_vol, 3),
                                           expect_center=(0.0, 0.0, round(cz, 3)))

        pdir = ensure_dir(os.path.join(gate_dir, spec["part"]))
        model_rel = os.path.join("models", f'{spec["part"]}.stl')
        os.makedirs(os.path.join(pdir, "models"), exist_ok=True)
        shutil.copyfile(stl_path, os.path.join(pdir, model_rel))
        card_path = os.path.join(pdir, "spec.json")
        save_json(card_path, spec_card(spec, model_rel, [round(d, 2) for d in dims]))
        gate = run_partgate(card_path, pdir)
        metrics = gate.get("geometry") or {}

        vol = abs(part_geom.volume(geo))
        rho = DENSITY.get(spec["material"], 1.27e-3)
        mass = vol * rho
        area_first = first_layer_area(geo)
        bbox = [round(geo["hi"][i] - geo["lo"][i], 3) for i in range(3)]
        fit = all(bbox[i] <= PRINTER["build_mm"][i] - 2 * PRINTER["bed_margin_mm"]
                  for i in range(3))
        pilot = float(spec.get("pilot_mm", 0.0)) or None
        hole_ok = pilot is None or pilot >= PRINTER["min_hole_mm"]
        wall_ok = (metrics.get("wall_p01_mm") or 0.0) >= PRINTER["min_wall_mm"]
        over_ok = (metrics.get("overhang_area_frac") or 0.0) <= 0.05
        layer_n = int(math.ceil(bbox[2] / PRINTER["layer_mm"]))
        time_min = vol / PRINTER["flow_mm3_s"] / 60.0 + layer_n * 0.35 / 60.0

        checks = {
            "partgate_deliverable": bool(gate.get("deliverable")),
            "watertight": bool(metrics.get("watertight")),
            "manifold": bool(metrics.get("manifold")),
            "oriented": bool(metrics.get("oriented")),
            "single_shell": (metrics.get("shells") == 1),
            "wall_p01_ok": bool(wall_ok),
            "overhang_ok": bool(over_ok),
            "build_volume_ok": bool(fit),
            "first_layer_ok": area_first >= 100.0,
            "min_hole_ok": bool(hole_ok),
            "step_roundtrip_ok": bool(step_check.get("pass")),
        }
        printable = all(checks.values())

        rows.append({
            "part": spec["part"], "label": spec["label"], "source": spec["source"],
            "source_class": spec.get("source_class", ""),
            "kind": spec["kind"], "material": spec["material"],
            "dims_mm": bbox, "wall_mm": float(spec.get("wall", 3.0)),
            "volume_mm3": round(vol, 1), "mass_g": round(mass, 2),
            "first_layer_mm2": round(area_first, 1),
            "layer_count": layer_n, "print_time_min": round(time_min, 1),
            "filament_m": round(vol / (math.pi * 0.875 ** 2) / 1000.0, 2),
            "triangles": len(tris),
            "min_edge_mm": metrics.get("min_edge_mm"),
            "wall_p01_mm": metrics.get("wall_p01_mm"),
            "wall_p50_mm": metrics.get("wall_p50_mm"),
            "overhang_area_frac": metrics.get("overhang_area_frac"),
            "bbox_center_mm": [round((geo["lo"][i] + geo["hi"][i]) / 2.0, 3) for i in range(3)],
            "orientation": spec["orientation"], "note": spec.get("note", ""),
            "checks": checks, "printable": printable,
            "gate": {"verdict": gate.get("verdict"), "deliverable": gate.get("deliverable"),
                     "failed_gates": gate.get("failed_gates", []),
                     "warned_gates": gate.get("warned_gates", [])},
            "stl": os.path.relpath(stl_path, out).replace("\\", "/"),
            "stl_sha256": sha256_file(stl_path),
            "step": os.path.relpath(step_path, out).replace("\\", "/"),
            "step_check": {k: step_check.get(k) for k in
                           ("pass", "problems", "faces", "edges", "inner_bounds",
                            "volume_mm3", "bbox_dims_mm", "curved")},
        })

    failed = [r["part"] for r in rows if not r["printable"]]
    total_mass = sum(r["mass_g"] for r in rows)
    _prof = pc_core.PROFILE or {}
    _selection_rule = _prof.get("print_selection_rule") or (
        "外观件取 profile.printable 列出的件（整件 + 子件）；外购总成与已由工程件覆盖的件"
        "显式排除（逐条见 excluded）")
    payload = {
        "schema": "productchain/print@1",
        "generated_at": now_iso(),
        "printer": PRINTER,
        "profile": "fdm",
        "profile_source": PROFILES,
        "selection_rule": _selection_rule,
        "excluded": EXCLUDED,
        "parts": rows,
        "summary": {
            "count": len(rows), "pass": len(rows) - len(failed), "fail": failed,
            "pass_all": not failed,
            "total_mass_g": round(total_mass, 1),
            "total_filament_m": round(sum(r["filament_m"] for r in rows), 1),
            "total_time_min": round(sum(r["print_time_min"] for r in rows), 1),
            "build_volume_mm": PRINTER["build_mm"],
            "build_volume_fit": all(r["checks"]["build_volume_ok"] for r in rows),
            "min_wall_mm": PRINTER["min_wall_mm"],
            "step_roundtrip": sum(1 for r in rows if r["checks"]["step_roundtrip_ok"]),
            "note": "体积/质量/时长按体积与固定流量估算（未切片）；质量按材料密度，不含支撑与裙边",
        },
        "open_items": open_items + list(_prof.get("print_open_items") or []) + [
            "未切片（Cura / PrusaSlicer）：层高 0.2、喷嘴 0.4、流量 8 mm³/s 是估算假设",
            "未上机打印、未做首件实测：翘曲、收缩、孔位偏差均未验证",
            "螺柱孔位是设计假设，装配前需按对配件实物配作",
            "打印件的厚度/壁厚为工艺初值，未做跌落与振动试验",
        ],
    }
    save_json(os.path.join(out, "print_report.json"), payload)

    # ---------------- PRINT.md
    md = ["# 外观件 3D 打印说明（FDM）", "",
          f"- 生成时间：{payload['generated_at']}",
          f"- 工艺档案：`fdm`（{PRINTER['name']}；喷嘴 {PRINTER['nozzle_mm']} mm，"
          f"层高 {PRINTER['layer_mm']} mm）",
          f"- 打印体积：{PRINTER['build_mm'][0]:.0f} × {PRINTER['build_mm'][1]:.0f} × "
          f"{PRINTER['build_mm'][2]:.0f} mm",
          f"- 结论：**{'全部可打印' if payload['summary']['pass_all'] else '存在不可打印件'}**"
          f"（{payload['summary']['pass']}/{payload['summary']['count']} 件通过；"
          f"合计 {payload['summary']['total_mass_g']} g / "
          f"{payload['summary']['total_filament_m']} m 线材，约 "
          f"{payload['summary']['total_time_min']} min）", "",
          "## 1. 逐件清单", "",
          "| 件 | 来源（分类） | 外形 L×W×H (mm) | 壁厚 | 首层面积 | 体积 | 质量 | 层数 | 时长 |",
          "|---|---|---|---|---|---|---|---|---|"]
    for r in rows:
        d = r["dims_mm"]
        md.append(f'| {r["label"]}<br>`{r["part"]}` | {r["source"]}<br>{r["source_class"]} | '
                  f'{fmt(d[0])}×{fmt(d[1])}×{fmt(d[2])} | {fmt(r["wall_mm"])} '
                  f'| {fmt(r["first_layer_mm2"], 0)} mm² | {fmt(r["volume_mm3"], 0)} mm³ '
                  f'| {fmt(r["mass_g"], 1)} g | {r["layer_count"]} | '
                  f'{fmt(r["print_time_min"], 0)} min |')
    md += ["", "## 2. 摆放与支撑", "",
           "| 件 | 建议摆放 | 支撑 | 说明 |", "|---|---|---|---|"]
    for r in rows:
        support = "免支撑" if (r["overhang_area_frac"] or 0) <= 0.05 else "需支撑/改朝向"
        md.append(f'| {r["label"]} | {r["orientation"]} | {support} | {r["note"]} |')

    md += ["", "## 3. 打印前检查（逐件，全部 pass 才算可打印）", "",
           "| 件 | 水密 | 流形 | 朝向 | 单壳 | 壁厚≥1.2 | 悬垂≤5% | 体积适配 | 首层≥100mm² | 最小孔≥1.0 | STEP 回读 | partgate |",
           "|---|---|---|---|---|---|---|---|---|---|---|---|"]
    for r in rows:
        c = r["checks"]
        mark = lambda x: "✓" if x else "✗"
        md.append(f'| {r["part"]} | {mark(c["watertight"])} | {mark(c["manifold"])} | '
                  f'{mark(c["oriented"])} | {mark(c["single_shell"])} | '
                  f'{mark(c["wall_p01_ok"])}（{fmt(r["wall_p01_mm"], 2)}） | '
                  f'{mark(c["overhang_ok"])} | {mark(c["build_volume_ok"])} | '
                  f'{mark(c["first_layer_ok"])} | {mark(c["min_hole_ok"])} | '
                  f'{mark(c["step_roundtrip_ok"])} | {r["gate"]["verdict"]} |')

    # 第 4/6/7 节由 profile 与本次实际数据生成，不写死任何产品名/部件名
    notes = _prof.get("print_notes") if isinstance(_prof.get("print_notes"), list) else []
    tray_rows = [r for r in rows if r.get("kind") == "tray"]
    plate_rows = [r for r in rows if r.get("kind") == "plate"]
    sleeve_rows = [r for r in rows if r.get("kind") == "sleeve"]
    md += ["", "## 4. 参数与假设", ""]
    if notes:
        md += [f"- {x}" for x in notes]
    else:
        md.append(f"- 壁厚下限 {PRINTER['min_wall_mm']} mm（FDM）；逐件壁厚与首层面积见表 1。")
        if tray_rows:
            walls = "/".join(sorted({fmt(r.get("wall_mm")) for r in tray_rows}))
            md.append(f"- 抽壳件 {len(tray_rows)} 件：开口朝上建模，壁厚 {walls} mm，"
                      "盲孔螺柱底孔打印后钻/铰至 H9。")
        if sleeve_rows:
            md.append(f"- 套装件 {len(sleeve_rows)} 件：按被套件外形 + 2×壁厚 + 装配余量生成内腔。")
        if plate_rows:
            md.append(f"- 板/垫类 {len(plate_rows)} 件：大面贴床平放，厚度与孔位见表 1。")
        md.append("- 尺寸来自标注件轴向像素 × 比例尺；深度/厚度是显式假设，已在表内注明。")
    md += ["", "## 5. 复现", "", "```bash"]
    _script = os.path.relpath(os.path.abspath(__file__), os.path.dirname(os.path.dirname(
        os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))).replace("\\", "/")
    md += [f"python {_script} \\",
           f"  --project {args.project} \\",
           f"  --split {args.split} \\",
           f"  --out {args.out}", "```", "",
           "## 6. 边界（不能说的话）", "",
           "- 没有切片、没有上机打印、没有首件实测：本页是「可打印文件 + 判据」，不是「已打印验证」。",
           "- 孔位、深度、壁厚均为设计假设；装配前需按实物配作，未做跌落/振动实测。",
           "- 质量与线材按体积与材料密度估算，未计入支撑、裙边与失败废料。"]
    md += ["", "## 7. 显式排除", ""]
    if _prof.get("print_excluded"):
        md.append("排除口径来自 `profile.print_excluded`（组级标注 / 外购总成 / 已由工程件覆盖的件）。")
    md.append("")
    for k, v in EXCLUDED.items():
        md.append(f"- `{k}`：{v}")
    with open(os.path.join(out, "PRINT.md"), "w", encoding="utf-8") as fh:
        fh.write("\n".join(md) + "\n")

    print(json.dumps({"pass": payload["summary"]["pass_all"],
                      "parts": payload["summary"]["count"],
                      "fail": failed,
                      "mass_g": payload["summary"]["total_mass_g"],
                      "step": payload["summary"]["step_roundtrip"],
                      "out": out}, ensure_ascii=False, indent=2))
    return 0 if not failed else 1


if __name__ == "__main__":
    raise SystemExit(main())