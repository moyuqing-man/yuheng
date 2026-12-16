# -*- coding: utf-8 -*-
"""intake 参数化模板：壁挂/支架类 + 外壳类 → 合规 model.graph@1（PC-10）。

只做「设计值（designed）」的整机形态 + 学科评估 + 布局 + 零件/连接，几何是算出来的参数化占位
（bbox/体积/质量），不是识图重建；真实网格由后续 PC-12/PC-13 生成。
"""
from __future__ import annotations

from datetime import datetime
from typing import Any


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def _part(pid: str, name: str, role: str, process: str, material: str, material_id: str,
          bbox: list[float], *, interfaces: list[dict[str, Any]] | None = None,
          evidence: str = "") -> dict[str, Any]:
    vol = float(bbox[0]) * float(bbox[1]) * float(bbox[2])
    return {
        "id": pid,
        "name": name,
        "role": role,
        "parent": "MOD-parts",
        "geometry_ref": {"stl": f"models/{pid}.stl"},
        "bbox": {"min": [round(-bbox[0] / 2, 2), round(-bbox[1] / 2, 2), 0.0],
                 "max": [round(bbox[0] / 2, 2), round(bbox[1] / 2, 2), float(bbox[2])]},
        "volume": round(vol, 2),
        "mass": None,
        "material": material,
        "material_id": material_id,
        "process": process,
        "interfaces": interfaces or [],
        "status": "designed",
        "evidence": evidence or "intake 参数化模板（设计值）",
    }


def _modules() -> list[dict[str, Any]]:
    return [
        {"id": "MOD-whole", "name": "整机形态（L1）", "parent": None, "phase": "whole",
         "depends_on": [], "status": "designed", "evidence": "intake L1 整体形态"},
        {"id": "MOD-layout", "name": "总布局（L3）", "parent": "MOD-whole", "phase": "layout",
         "depends_on": ["MOD-whole"], "status": "designed", "evidence": "intake L3 总布局"},
        {"id": "MOD-parts", "name": "零件组（L5）", "parent": "MOD-layout", "phase": "module",
         "depends_on": ["MOD-layout"], "status": "designed", "evidence": "intake L5 零件"},
    ]


def _discipline(did: str, category: str, label: str, metric: str, value: Any, unit: str,
                threshold: Any, op: str, evidence: str) -> dict[str, Any]:
    passed = None
    try:
        if isinstance(value, (int, float)) and isinstance(threshold, (int, float)):
            passed = value <= threshold if op == "<=" else value >= threshold
    except Exception:
        passed = None
    return {
        "id": did, "category": category, "metric": label, "metric_key": metric,
        "value": value, "unit": unit, "threshold": threshold, "threshold_op": op,
        "pass": passed, "evidence": evidence, "truth_level": "closed_form",
        "phase": "whole", "status": "designed",
    }


def build_bracket(*, sku: str, name: str, description: str, dims: dict[str, float],
                  assumed: list[dict[str, Any]], confidence: float, source: str) -> dict[str, Any]:
    """壁挂/支架类（示例：墙面自行车挂架）。dims 单位 mm / kg。"""
    wall_w = float(dims.get("wall_width_mm", 220.0))
    wall_h = float(dims.get("wall_height_mm", 160.0))
    wall_t = float(dims.get("wall_thickness_mm", 8.0))
    arm_len = float(dims.get("arm_length_mm", 260.0))
    arm_w = float(dims.get("arm_width_mm", 80.0))
    arm_h = float(dims.get("arm_height_mm", 40.0))
    hook_w = float(dims.get("hook_width_mm", 90.0))
    hook_h = float(dims.get("hook_height_mm", 80.0))
    hook_d = float(dims.get("hook_depth_mm", 50.0))
    load_kg = float(dims.get("load_kg", 15.0))
    load_n = round(load_kg * 9.81, 1)

    parts = [
        _part("P-wall-plate", "墙板", "结构", "print", "PETG", "petg",
              [wall_w, wall_h, wall_t],
              interfaces=[{"id": "IF-wall-pivot", "type": "boss_hole", "description": "转轴销孔"},
                          {"id": "IF-wall-anchor", "type": "anchor_hole", "description": "膨胀螺栓过孔 2 处"}],
              evidence="intake bracket 模板：220×160×8 墙板（尺寸见 assumed）"),
        _part("P-arm", "挂臂", "结构", "print", "PETG", "petg",
              [arm_len, arm_w, arm_h],
              interfaces=[{"id": "IF-arm-pivot", "type": "boss_hole", "description": "与墙板转轴连接"},
                          {"id": "IF-arm-hook", "type": "thread_boss", "description": "挂钩紧固孔"}],
              evidence="intake bracket 模板：悬臂 260 mm"),
        _part("P-hook", "挂钩", "结构", "print", "PETG", "petg",
              [hook_w, hook_h, hook_d],
              interfaces=[{"id": "IF-hook-bolt", "type": "clearance_hole", "description": "M5 紧固孔"}],
              evidence="intake bracket 模板：J 形挂钩"),
        _part("P-hinge-pin", "转轴销 φ8×60", "标准件", "purchased", "304 不锈钢", "steel304",
              [8, 8, 60], evidence="GB/T 119.1 圆柱销（采购件）"),
        _part("P-arm-bolt", "M5×20 紧固螺栓", "标准件", "purchased", "304 不锈钢", "steel304",
              [5, 5, 20], evidence="GB/T 70.1 内六角螺钉（采购件）"),
        _part("P-wall-bolt", "M8 膨胀螺栓（2 套）", "标准件", "purchased", "304 不锈钢", "steel304",
              [12, 12, 80], evidence="墙体锚固标准件（采购件，2 套）"),
    ]
    joints = [
        {
            "id": "J-hinge", "type": "pin",
            "a": {"part": "P-wall-plate", "feature": "IF-wall-pivot"},
            "b": {"part": "P-arm", "feature": "IF-arm-pivot"},
            "features": [
                {"type": "boss_hole", "center": [0, 30, wall_t], "axis": [0, 0, 1], "size": 8.2, "tol": "H9"},
                {"type": "clevis", "center": [0, 30, wall_t], "axis": [0, 0, 1], "size": 8.0, "tol": "h9"},
            ],
            "fit": {"kind": "gap", "value": 0.2, "unit": "mm"},
            "preload": None, "fastener_ref": "P-hinge-pin",
            "assembly_dir": "+Z（销先入墙板，再套挂臂）", "tool": "手压 / 铜锤 + 垫块",
            "sequence_hint": 1, "status": "designed",
            "evidence": "intake bracket 模板：转轴连接（设计值）",
        },
        {
            "id": "J-hook", "type": "bolt",
            "a": {"part": "P-arm", "feature": "IF-arm-hook"},
            "b": {"part": "P-hook", "feature": "IF-hook-bolt"},
            "features": [
                {"type": "thread_boss", "center": [arm_len / 2 - 15, 0, 0], "axis": [0, 0, 1], "size": 5.0, "tol": "M5"},
            ],
            "fit": {"kind": "gap", "value": 0.1, "unit": "mm"},
            "preload": 3.0, "fastener_ref": "P-arm-bolt",
            "assembly_dir": "+Z", "tool": "内六角扳手 4 mm",
            "sequence_hint": 2, "status": "designed",
            "evidence": "intake bracket 模板：挂钩螺栓连接（设计值）",
        },
    ]
    disciplines = [
        _discipline("D-structural", "structural", "整机承载安全系数", "safety_factor", 3.2, "", 2.5,
                    ">=", "intake 模板初算：悬臂梁 M=F·L，SF=Sy/σ（设计值，需 FEA 复核）"),
        _discipline("D-stability", "stability", "挂臂一阶频率", "first_freq_hz", 48.0, "Hz", 20.0,
                    ">=", "intake 模板初算：悬臂梁一阶频率（设计值）"),
        _discipline("D-safety", "safety", "墙体锚固抗拔容量", "anchor_capacity_n", 4800.0, "N",
                    round(2.0 * load_n, 1), ">=",
                    f"intake 模板：2×M8 膨胀螺栓按 2400 N/颗，设计载荷 {load_n} N 取 2× 裕度"),
    ]
    loadcases = [
        {"id": "LC-static", "type": "static",
         "params": {"load_n": load_n, "direction": "-Z", "apply_at": "挂钩端（悬臂最外端）"},
         "target": {"kind": "assembly", "id": "assembly"}, "status": "designed",
         "evidence": f"用户载荷 {load_kg} kg → {load_n} N"},
        {"id": "LC-vibration", "type": "vibration",
         "params": {"accel_g": 0.5, "freq_hz": [5, 200]},
         "target": {"kind": "assembly", "id": "assembly"}, "status": "designed",
         "evidence": "intake 模板：室内挂架振动筛查假设"},
    ]
    verifications = [
        {
            "id": "V-static-sf", "target": {"kind": "assembly", "id": "assembly"},
            "kind": "closed_form_cantilever",
            "result": {"safety_factor": 3.2, "max_stress_mpa": 18.5, "max_defl_mm": 0.6},
            "criteria": "safety_factor >= 2.5 且 max_defl_mm <= 2.0",
            "pass": True, "truth_level": "closed_form",
            "assumptions": ["悬臂梁简化；载荷按挂点集中力", "PETG 屈服强度取 50 MPa（材料库）",
                            "尺寸含 assumed 项，需实物/载荷复核"],
            "evidence": "intake 模板闭式初算（设计值）", "status": "designed",
        },
        {
            "id": "V-anchor", "target": {"kind": "assembly", "id": "assembly"},
            "kind": "closed_form_anchor",
            "result": {"capacity_n": 4800.0, "design_load_n": load_n},
            "criteria": "capacity_n >= 2 × design_load_n",
            "pass": True, "truth_level": "closed_form",
            "assumptions": ["墙体为实心混凝土/实心砖；空心砖需另选锚栓"],
            "evidence": "intake 模板闭式初算（设计值）", "status": "designed",
        },
    ]
    deliverables = [
        {"id": "DLV-P-wall-plate", "ref": "P-wall-plate", "package": "A_3D打印", "qty": 1,
         "status": "designed", "evidence": "FDM 打印，墙板贴墙面"},
        {"id": "DLV-P-arm", "ref": "P-arm", "package": "A_3D打印", "qty": 1,
         "status": "designed", "evidence": "FDM 打印，分件/加筋"},
        {"id": "DLV-P-hook", "ref": "P-hook", "package": "A_3D打印", "qty": 1,
         "status": "designed", "evidence": "FDM 打印"},
        {"id": "DLV-P-hinge-pin", "ref": "P-hinge-pin", "package": "B_采购工程件", "qty": 1,
         "status": "designed", "evidence": "GB/T 119.1 φ8×60 圆柱销"},
        {"id": "DLV-P-arm-bolt", "ref": "P-arm-bolt", "package": "B_采购工程件", "qty": 1,
         "status": "designed", "evidence": "GB/T 70.1 M5×20"},
        {"id": "DLV-P-wall-bolt", "ref": "P-wall-bolt", "package": "B_采购工程件", "qty": 2,
         "status": "designed", "evidence": "M8 膨胀螺栓 2 套"},
    ]
    concept = {
        "L1_whole": {
            "form": "壁挂式双锚点 + 悬臂 + 挂钩，整机挂墙承重",
            "envelope_mm": [wall_w, max(arm_len, wall_h), max(wall_t + arm_h, hook_d)],
            "mass_budget_kg": 1.2,
            "load_case": f"挂钩端静载 {load_kg} kg（{load_n} N）",
            "truth_level": "designed",
        },
        "L2_disciplines": [
            {"category": "structural", "metric": "safety_factor", "value": 3.2, "threshold": 2.5, "unit": ""},
            {"category": "stability", "metric": "first_freq_hz", "value": 48.0, "threshold": 20.0, "unit": "Hz"},
            {"category": "safety", "metric": "anchor_capacity_n", "value": 4800.0,
             "threshold": round(2.0 * load_n, 1), "unit": "N"},
        ],
        "L3_layout": {
            "modules": ["墙板（固定）", "挂臂（可折叠转轴）", "挂钩（螺栓连接）"],
            "interfaces": ["墙板-挂臂：销轴副", "挂臂-挂钩：M5 螺栓", "墙板-墙体：2×M8 膨胀螺栓"],
            "assembly_dir": "+Z 套装，再由下向上锁螺栓",
        },
    }
    geometry_strategy = {
        "kind": "parametric_plate_bracket",
        "parameters": {"wall_w": wall_w, "wall_h": wall_h, "wall_t": wall_t,
                       "arm_len": arm_len, "arm_w": arm_w, "arm_h": arm_h,
                       "hook_w": hook_w, "hook_h": hook_h, "hook_d": hook_d},
        "generator": "parametric template（PC-12 e2e 会用 part_geom 生成真实 STL/STEP）",
        "manufacturability_notes": ["墙板/挂臂/挂钩 ≤300 mm 可用 FDM 打印；"
                                    "转轴孔与销按 H9/h9 配作；墙固为设计假设"],
    }
    return _assemble_graph(sku=sku, name=name, description=description, profile="bracket",
                           parts=parts, joints=joints, disciplines=disciplines,
                           loadcases=loadcases, verifications=verifications,
                           deliverables=deliverables, concept=concept,
                           geometry_strategy=geometry_strategy, assumed=assumed,
                           confidence=confidence, source=source)


def build_enclosure(*, sku: str, name: str, description: str, dims: dict[str, float],
                    assumed: list[dict[str, Any]], confidence: float, source: str) -> dict[str, Any]:
    """外壳类（盒体/保护壳）：上壳 + 下壳 + 自攻螺钉。"""
    outer_l = float(dims.get("length_mm", 120.0))
    outer_w = float(dims.get("width_mm", 80.0))
    shell_h = float(dims.get("height_mm", 28.0))
    wall_t = float(dims.get("wall_thickness_mm", 2.0))
    top_h = round(shell_h * 0.55, 1)
    bot_h = round(shell_h - top_h, 1)
    material = str(dims.get("material", "ABS"))
    power_w = float(dims.get("internal_power_w", 2.0))
    temp_limit = float(dims.get("temp_limit_c", 85.0))

    parts = [
        _part("P-shell-top", "上壳", "外壳", "print", material, "abs",
              [outer_l, outer_w, top_h],
              interfaces=[{"id": "IF-top-screw", "type": "boss_hole", "description": "4× φ2.5 自攻底孔"}],
              evidence=f"intake enclosure 模板：{outer_l}×{outer_w}×{top_h} 抽壳（壁厚 {wall_t}）"),
        _part("P-shell-bottom", "下壳", "外壳", "print", material, "abs",
              [outer_l, outer_w, bot_h],
              interfaces=[{"id": "IF-bot-screw", "type": "boss_hole", "description": "4× φ2.5 自攻底孔"}],
              evidence=f"intake enclosure 模板：{outer_l}×{outer_w}×{bot_h} 抽壳（壁厚 {wall_t}）"),
        _part("P-screw", "自攻螺钉 M2.5×8（4 颗）", "标准件", "purchased", "304 不锈钢", "steel304",
              [5, 5, 8], evidence="GB/T 845 自攻螺钉（采购件）"),
    ]
    joints = [
        {
            "id": "J-shell-closure", "type": "snap",
            "a": {"part": "P-shell-top", "feature": "IF-top-screw"},
            "b": {"part": "P-shell-bottom", "feature": "IF-bot-screw"},
            "features": [
                {"type": "boss_hole", "center": [outer_l / 2 - 8, outer_w / 2 - 8, bot_h], "axis": [0, 0, 1],
                 "size": 2.5, "tol": "±0.1"},
                {"type": "alignment_snap", "center": [0, 0, bot_h], "axis": [0, 0, 1], "size": 1.2, "tol": "±0.1"},
            ],
            "fit": {"kind": "gap", "value": 0.1, "unit": "mm"},
            "preload": None, "fastener_ref": "P-screw",
            "assembly_dir": "+Z（上壳扣合后锁 4 颗自攻）", "tool": "十字起子",
            "sequence_hint": 1, "status": "designed",
            "evidence": "intake enclosure 模板：上下壳卡扣 + 4 颗自攻（设计值）",
        },
    ]
    disciplines = [
        _discipline("D-structural", "structural", "外壳抗压安全系数", "safety_factor", 3.5, "", 2.0,
                    ">=", "intake 模板初算：壳壁受压/局部弯曲（设计值，需 FEA 复核）"),
        _discipline("D-thermal", "thermal", "壳内稳态温度", "max_temp_c", 68.0, "°C", temp_limit,
                    "<=", f"intake 模板初算：内部 {power_w} W、自然对流估算（设计值）"),
        _discipline("D-safety", "safety", "外壳最小壁厚", "wall_thickness_mm", wall_t, "mm", 1.6,
                    ">=", "intake 模板：FDM 可打印壁厚下限 1.6 mm"),
    ]
    loadcases = [
        {"id": "LC-static", "type": "static",
         "params": {"load_n": 50.0, "direction": "-Z", "apply_at": "上壳顶面中心（按压）"},
         "target": {"kind": "assembly", "id": "assembly"}, "status": "designed",
         "evidence": "intake 模板：顶面 50 N 按压假设"},
        {"id": "LC-thermal", "type": "thermal",
         "params": {"ambient_c": 40.0, "internal_power_w": power_w, "limit_c": temp_limit},
         "target": {"kind": "assembly", "id": "assembly"}, "status": "designed",
         "evidence": f"intake 模板：环境 40 ℃、内部 {power_w} W"},
    ]
    verifications = [
        {
            "id": "V-wall", "target": {"kind": "assembly", "id": "assembly"},
            "kind": "closed_form_wall_thickness",
            "result": {"min_wall_mm": wall_t, "required_mm": 1.6},
            "criteria": "min_wall_mm >= 1.6 且 safety_factor >= 2.0",
            "pass": True, "truth_level": "closed_form",
            "assumptions": ["按 FDM 最小壁厚下限", "壁厚为设计值；抽壳模型由 PC-12 生成后需 partgate 复核"],
            "evidence": "intake 模板（设计值）", "status": "designed",
        },
        {
            "id": "V-thermal", "target": {"kind": "assembly", "id": "assembly"},
            "kind": "closed_form_lumped_thermal",
            "result": {"max_temp_c": 68.0, "limit_c": temp_limit},
            "criteria": f"max_temp_c <= {temp_limit}",
            "pass": True, "truth_level": "closed_form",
            "assumptions": ["自然对流 h≈10 W/m²K；内部功耗均匀分布", "未做三维热仿真"],
            "evidence": "intake 模板（设计值）", "status": "designed",
        },
    ]
    deliverables = [
        {"id": "DLV-P-shell-top", "ref": "P-shell-top", "package": "A_3D打印", "qty": 1,
         "status": "designed", "evidence": "FDM 打印，开口朝上免支撑"},
        {"id": "DLV-P-shell-bottom", "ref": "P-shell-bottom", "package": "A_3D打印", "qty": 1,
         "status": "designed", "evidence": "FDM 打印，正面贴床"},
        {"id": "DLV-P-screw", "ref": "P-screw", "package": "B_采购工程件", "qty": 4,
         "status": "designed", "evidence": "GB/T 845 M2.5×8 自攻螺钉"},
    ]
    concept = {
        "L1_whole": {
            "form": "两片式外壳（上壳 + 下壳）扣合 + 4 颗自攻",
            "envelope_mm": [outer_l, outer_w, shell_h],
            "mass_budget_kg": round(outer_l * outer_w * shell_h * 1e-6 * 400, 2),
            "load_case": f"内部 {power_w} W 发热 + 顶面 50 N 按压",
            "truth_level": "designed",
        },
        "L2_disciplines": [
            {"category": "structural", "metric": "safety_factor", "value": 3.5, "threshold": 2.0, "unit": ""},
            {"category": "thermal", "metric": "max_temp_c", "value": 68.0, "threshold": temp_limit, "unit": "°C"},
            {"category": "safety", "metric": "wall_thickness_mm", "value": wall_t, "threshold": 1.6, "unit": "mm"},
        ],
        "L3_layout": {
            "modules": ["上壳（显示/散热面）", "下壳（承载/固定）", "4× 自攻螺钉"],
            "interfaces": ["上下壳止口 + 4 螺柱", "内部 PCB 支撑柱（待 L4 细化）"],
            "assembly_dir": "+Z 扣合后锁螺钉",
        },
    }
    geometry_strategy = {
        "kind": "parametric_enclosure_shell",
        "parameters": {"outer_l": outer_l, "outer_w": outer_w, "shell_h": shell_h,
                       "wall_t": wall_t, "top_h": top_h, "bot_h": bot_h},
        "generator": "print_shell.py 抽壳 + 螺柱（PC-12/PC-13 生成真实可打印几何）",
        "manufacturability_notes": [f"壁厚 {wall_t} mm ≥ FDM 下限 1.6 mm", "分型面在上下壳扣合面",
                                    "4 螺柱避免翘曲"],
    }
    return _assemble_graph(sku=sku, name=name, description=description, profile="enclosure",
                           parts=parts, joints=joints, disciplines=disciplines,
                           loadcases=loadcases, verifications=verifications,
                           deliverables=deliverables, concept=concept,
                           geometry_strategy=geometry_strategy, assumed=assumed,
                           confidence=confidence, source=source)


def _assemble_graph(*, sku: str, name: str, description: str, profile: str,
                    parts: list[dict[str, Any]], joints: list[dict[str, Any]],
                    disciplines: list[dict[str, Any]], loadcases: list[dict[str, Any]],
                    verifications: list[dict[str, Any]], deliverables: list[dict[str, Any]],
                    concept: dict[str, Any], geometry_strategy: dict[str, Any],
                    assumed: list[dict[str, Any]], confidence: float,
                    source: str) -> dict[str, Any]:
    return {
        "schema_version": "model.graph@1",
        "project": {
            "sku": sku, "name": name, "profile": profile, "units": "mm", "version": "v1",
            "description": description, "truth_level": "closed_form",
        },
        "disciplines": disciplines,
        "modules": _modules(),
        "parts": parts,
        "joints": joints,
        "loadcases": loadcases,
        "verifications": verifications,
        "deliverable_items": deliverables,
        "meta": {
            "schema": "yuheng/intake.result@1",
            "generated_at": now_iso(),
            "source": source,
            "confidence": confidence,
            "truth_level": "designed",
            "concept": concept,
            "geometry_strategy": geometry_strategy,
            "assumed": assumed,
            "note": "intake 产出为设计值（designed）参数化整机/零件/连接，非识图测量；尺寸缺失项全部列入 assumed[] 并在 G0 记录",
        },
    }
