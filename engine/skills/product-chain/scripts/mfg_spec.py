"""制造公差模型：每件的尺寸公差、形位公差（GD&T）、基准与表面要求。

一个事实源，三处消费：
  1) cad_fillet_export.py —— 写进 STEP 的产品属性（PROPERTY_DEFINITION）；
  2) drawing_build.py —— 画进 2D 生产图纸（尺寸带上下偏差、形位公差框、基准符号）；
  3) cad_verify.py —— 校验 STEP/图纸里的公差确实存在（不是只在文档里说）。

口径：CNC 铝件按 IT8 + ISO 2768-m；SLS PA12 按 IT13 + ISO 2768-c。
孔径按 ISO 286 H8 上偏差；孔位用位置度 ⌀0.10 / ⌀0.40 挂在 A|B|C 基准系。
这些是**采购可执行**的公差值，不是“仿真结论”；供应商能力表更高时以能力表为准。
"""

from __future__ import annotations

H8_UPPER = [(3.0, 0.014), (6.0, 0.018), (10.0, 0.022), (18.0, 0.027), (30.0, 0.033)]

PROFILES = {
    "cnc_aluminum": {
        "general": "ISO 2768-m（GB/T 1804-m）",
        "grade": "IT8",
        "linear": 0.05,
        "hole_pos": 0.10,
        "flatness": 0.05,
        "parallelism": 0.05,
        "perpendicularity": 0.10,
        "surface": "Ra 1.6 μm（外观面 Ra 0.8 可选）",
        "edge": "锐边去毛刺 R0.3，不允许倒钝影响装配",
        "finish": "阳极氧化 10 μm（导电面遮蔽）",
        "draft": "不适用（铣削无脱模方向）",
        "inspection": "三坐标 / 卡尺 / 塞规",
    },
    "sls": {
        "general": "ISO 2768-c（GB/T 1804-c）",
        "grade": "IT13",
        "linear": 0.30,
        "hole_pos": 0.40,
        "flatness": 0.30,
        "parallelism": 0.30,
        "perpendicularity": 0.40,
        "surface": "Ra 6.3 μm（喷砂后）",
        "edge": "清粉、去支撑，锐边 R0.5",
        "finish": "喷砂（可选染色）",
        "draft": "不适用（粉末床无脱模方向）",
        "inspection": "卡尺 / 塞规 / 平台",
    },
}

DATUMS = {"A": "安装底面（第一基准）", "B": "左侧定位面（第二基准）",
          "C": "前端面（第三基准）"}


def h8_upper(d: float) -> float:
    for limit, dev in H8_UPPER:
        if d <= limit:
            return dev
    return 0.039


def part_number(spec_node: str) -> str:
    tail = str(spec_node).split("-")[-1]
    return f"AT4-{tail}"


def tolerance_table(part: str, process: str, dims, feature_spec: dict,
                    spec_node: str = "", label: str = "") -> dict:
    """生成一件的完整公差表（尺寸 + 形位 + 基准 + 表面 + 附注）。"""
    prof = PROFILES.get(process, PROFILES["cnc_aluminum"])
    L, W, T = [float(x) for x in dims]
    lin = prof["linear"]
    dims_rows = [
        {"id": "D1", "feature": "外形长度 L", "nominal": round(L, 2),
         "plus": lin, "minus": -lin, "grade": prof["grade"]},
        {"id": "D2", "feature": "外形宽度 W", "nominal": round(W, 2),
         "plus": lin, "minus": -lin, "grade": prof["grade"]},
        {"id": "D3", "feature": "厚度 T", "nominal": round(T, 2),
         "plus": lin, "minus": -lin, "grade": prof["grade"]},
    ]
    shell = feature_spec.get("shell") or {}
    if shell.get("kind") == "tray":
        dims_rows.append({"id": "D4", "feature": "壁厚", "nominal": shell.get("wall_mm"),
                          "plus": lin, "minus": -lin, "grade": prof["grade"]})
        dims_rows.append({"id": "D5", "feature": "底厚", "nominal": shell.get("floor_mm"),
                          "plus": lin, "minus": -lin, "grade": prof["grade"]})
    if shell.get("kind") == "pocket":
        dims_rows.append({"id": "D4", "feature": "口袋底厚", "nominal": shell.get("floor_mm"),
                          "plus": lin, "minus": -lin, "grade": prof["grade"]})
        dims_rows.append({"id": "D5", "feature": "口袋深度",
                          "nominal": round(T - float(shell.get("floor_mm") or 0), 2),
                          "plus": lin, "minus": -lin, "grade": prof["grade"]})
    for k, h in enumerate(feature_spec.get("holes") or [], start=1):
        up = h8_upper(float(h["d"])) if process.startswith("cnc") else 0.20
        dims_rows.append({"id": f"H{k}", "feature": f'孔径 φ{h["d"]:g} ×1',
                          "nominal": round(float(h["d"]), 2), "plus": up, "minus": 0.0,
                          "grade": "H8" if process.startswith("cnc") else "IT13"})
    for k, s in enumerate(feature_spec.get("slots") or [], start=1):
        dims_rows.append({"id": f"S{k}", "feature": f'槽宽 {s["w"]:g}',
                          "nominal": float(s["w"]), "plus": lin, "minus": -lin,
                          "grade": prof["grade"]})

    hole_count = len(feature_spec.get("holes") or [])
    gdt = [
        {"id": "G1", "type": "平面度", "symbol": "⏥", "value": prof["flatness"],
         "datum": "", "applies": "基准 A 面"},
        {"id": "G2", "type": "平行度", "symbol": "∥", "value": prof["parallelism"],
         "datum": "A", "applies": "上表面相对 A"},
        {"id": "G3", "type": "垂直度", "symbol": "⊥", "value": prof["perpendicularity"],
         "datum": "A", "applies": "孔轴相对 A" if hole_count else "侧面相对 A"},
    ]
    if hole_count:
        gdt.append({"id": "G4", "type": "位置度", "symbol": "⌖", "value": prof["hole_pos"],
                    "datum": "A|B|C", "applies": f"{hole_count} 个孔（最大实体）"})

    notes = [
        f'未注公差 {prof["general"]}',
        f'表面 {prof["surface"]}；{prof["finish"]}',
        f'{prof["edge"]}',
        f'基准 A={DATUMS["A"]}；B={DATUMS["B"]}；C={DATUMS["C"]}',
        f'检验 {prof["inspection"]}',
        "曲面圆角为真实圆柱面/圆环面（STEP 内 CYLINDRICAL_SURFACE / TOROIDAL_SURFACE），"
        "不是折面近似",
    ]
    return {
        "part": part, "part_number": part_number(spec_node) if spec_node else part,
        "label": label, "process": process,
        "general_tolerance": prof["general"], "grade": prof["grade"],
        "datums": DATUMS, "dims": dims_rows, "gdt": gdt,
        "surface": prof["surface"], "finish": prof["finish"], "edge": prof["edge"],
        "draft": prof["draft"], "inspection": prof["inspection"], "notes": notes,
        "hole_count": hole_count,
        "fillet": feature_spec.get("fillet") or {},
        "threads": feature_spec.get("threads") or [],
    }


def step_properties(row: dict) -> list:
    """STEP 产品属性的键值对（PROPERTY_DEFINITION，通用 STEP 机制，不是伪造 PMI）。"""
    dims_txt = "; ".join(
        f'{d["feature"]} {d["nominal"]:g}{d["plus"]:+.3f}/{d["minus"]:+.3f}'
        for d in row["dims"][:4])
    gdt_txt = "; ".join(
        f'{g["type"]} {g["value"]}{(" 基准 " + g["datum"]) if g["datum"] else ""}'
        for g in row["gdt"])
    return [
        ("part_number", row["part_number"]),
        ("part_name", row.get("label") or row["part"]),
        ("process", row["process"]),
        ("general_tolerance", row["general_tolerance"]),
        ("critical_dimensions", dims_txt),
        ("geometric_tolerance", gdt_txt),
        ("datums", "A/B/C：" + "; ".join(f'{k}={v}' for k, v in row["datums"].items())),
        ("surface_finish", row["surface"]),
        ("edge_condition", row["edge"]),
        ("inspection", row["inspection"]),
    ]