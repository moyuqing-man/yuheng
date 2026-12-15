"""注塑模具可行性（单件示意）：分型面 / 拔模角 / 收缩率 / 合模力 / 浇口与顶出。

口径（写进报告，别当成模具设计图）：
  - 只做一件：上壳 shell_canopy（M1.1），取自 print_report.json 的抽壳实体
  - 单腔两板模；定模=型腔（外表面），动模=型芯（内表面），分型面在开口法兰
  - 拔模、收缩按 ABS 工艺表算；合模力按平均型腔压力 × 投影面积 × 安全系数
  - 没有模流分析、没有冷却 CAE、没有试模；模具费只给量级值且 unquoted=true

判据分三组：
  MOLD  —— 结构可行性（分型、拔模、收缩、壁厚、倒扣）硬判
  PRESS —— 注塑机匹配（合模力、射胶量、模架、顶出力）
  INFO  —— 口径与未做项（节拍、钢料、费用、模流）
"""

from __future__ import annotations

import argparse
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, utf8_stdout
from sim_common import dump, finish, head, info_row, row, summarize, table

# 材料表：ABS 通用注塑级（数值取常见区间中值，未按具体牌号核对）
MATERIALS = {
    "abs": {"label": "ABS（通用注塑级）", "rho_g_cm3": 1.05,
            "shrink": 0.005, "shrink_min": 0.004, "shrink_max": 0.007,
            "melt_c": 230.0, "mold_c": 60.0, "eject_c": 90.0, "alpha_mm2_s": 0.09,
            "wall_min_mm": 1.0, "wall_max_mm": 3.5, "flow_ratio_max": 200.0},
}

# 注塑机与模具结构参数（100 t 级中小机；数值为选型口径，不是厂商样本）
PRESS = {
    "p_avg_mpa": 35.0, "safety": 1.2, "clamp_budget": 0.80,
    "machine_t": 100.0, "machine_clamp_kn": 981.0,
    "platen_mm": [400.0, 400.0], "tiebar_mm": 360.0,
    "min_mold_h_mm": 150.0, "max_mold_h_mm": 400.0,
    "shot_capacity_g": 150.0, "eject_kn": 40.0, "eject_ratio": 0.03,
}

DRAFT = {"outer_deg": 1.0, "inner_deg": 1.0, "boss_deg": 0.5,
         "min_deg": 0.5, "min_release_mm": 0.05}


def pick_part(pr: dict, part_id: str) -> dict:
    part = next((p for p in (pr.get("parts") or []) if p.get("part") == part_id), None)
    if not part:
        raise SystemExit(f"print_report 里没有 {part_id}")
    return part


def calc(part: dict, material_key: str) -> dict:
    mat = MATERIALS[material_key]
    L, W, H = [float(v) for v in part["dims_mm"]]
    t = float(part.get("wall_mm") or 1.8)
    vol = float(part.get("volume_mm3") or 0.0)

    # 拔模：两侧面同角度内收，壁厚保持不变（不是加料）
    th = math.radians(DRAFT["outer_deg"])
    offset = H * math.tan(th)
    perim = 2.0 * (L + W)
    vol_draft = t * (perim * H - 4.0 * H * H * math.tan(th))
    vol_wall = t * perim * H
    vol_delta_pct = (vol_draft / vol_wall - 1.0) * 100.0 if vol_wall else 0.0
    boss_release = 10.0 * math.tan(math.radians(DRAFT["boss_deg"]))

    # 收缩：型腔 = 制件 / (1 - s)
    s = mat["shrink"]
    cavity = [d / (1.0 - s) for d in (L, W, H)]
    band = L * (mat["shrink_max"] - mat["shrink_min"])
    tol_band = 0.60  # 外观件 ±0.30 mm

    # 合模力：平均型腔压力 × 投影面积 × 安全系数
    a_proj = L * W
    a_runner = a_proj * 1.05
    clamp = PRESS["p_avg_mpa"] * (a_runner / 1e6) * 1000.0 * PRESS["safety"]  # kN
    clamp_budget = PRESS["machine_clamp_kn"] * PRESS["clamp_budget"]
    clamp_use = clamp / PRESS["machine_clamp_kn"] * 100.0

    # 射胶量
    mass = vol / 1000.0 * mat["rho_g_cm3"]
    shot = mass * 1.08
    shot_budget = PRESS["shot_capacity_g"] * PRESS["clamp_budget"]

    # 模架：制件四周各留 45 mm，向上取标准尺寸档（最小 250）
    base_l = max(250.0, math.ceil((L + 90.0) / 50.0) * 50.0)
    base_w = max(250.0, math.ceil((W + 90.0) / 50.0) * 50.0)
    base_h = 30.0 + 90.0 + 70.0 + 60.0 + 25.0 + 20.0 + 30.0

    # 冷却时间（平板近似）与节拍
    cool = (t ** 2 / (math.pi ** 2 * mat["alpha_mm2_s"])) * math.log(
        (4.0 / math.pi) * (mat["melt_c"] - mat["mold_c"]) / (mat["eject_c"] - mat["mold_c"]))
    cycle = cool + 10.0 + 8.0
    per_hour = 3600.0 / cycle

    eject = clamp * PRESS["eject_ratio"]

    return {
        "material": {"key": material_key, **mat},
        "part": {"part": part["part"], "label": part.get("label"), "source": part.get("source"),
                 "dims_mm": [round(L, 2), round(W, 2), round(H, 2)], "wall_mm": t,
                 "volume_mm3": round(vol, 1), "mass_petg_g": part.get("mass_g"),
                 "mass_abs_g": round(mass, 2)},
        "draft": {"outer_deg": DRAFT["outer_deg"], "inner_deg": DRAFT["inner_deg"],
                  "boss_deg": DRAFT["boss_deg"], "offset_mm": round(offset, 3),
                  "across_mm": round(2.0 * offset, 3), "boss_release_mm": round(boss_release, 3),
                  "volume_delta_pct": round(vol_delta_pct, 2)},
        "shrink": {"rate": s, "min": mat["shrink_min"], "max": mat["shrink_max"],
                   "cavity_mm": [round(v, 2) for v in cavity], "band_mm": round(band, 3),
                   "tol_band_mm": tol_band},
        "parting": {"plane": "开口法兰（z=0）", "contour": "最大投影轮廓（法兰外沿）",
                    "undercuts": 0, "gate": "侧浇口 1.0×0.8，落在法兰隐蔽面",
                    "vent": "0.02×5 mm，浇口对侧", "eject": "4 司筒 φ6.5 + 6 顶针 φ3"},
        "press": {"area_mm2": round(a_proj, 1), "area_runner_mm2": round(a_runner, 1),
                  "p_avg_mpa": PRESS["p_avg_mpa"], "safety": PRESS["safety"],
                  "clamp_kn": round(clamp, 1), "clamp_budget_kn": round(clamp_budget, 1),
                  "machine": f'{PRESS["machine_t"]:.0f} t', "clamp_use_pct": round(clamp_use, 1),
                  "shot_g": round(shot, 1), "shot_budget_g": round(shot_budget, 1),
                  "eject_kn": round(eject, 1), "eject_capacity_kn": PRESS["eject_kn"]},
        "mold": {"type": "单腔两板模", "cavities": 1,
                 "base_mm": [base_l, base_w], "height_mm": base_h,
                 "steel": "718H（型腔/型芯），30–34 HRC", "life_shots": 300000,
                 "cost_cny": [35000, 60000], "unquoted": True},
        "cycle": {"cool_s": round(cool, 1), "cycle_s": round(cycle, 1),
                  "per_hour": round(per_hour, 1)},
    }


def build(part: dict, material_key: str) -> tuple:
    c = calc(part, material_key)
    d, s, pr, mold, cyc = c["draft"], c["shrink"], c["press"], c["mold"], c["cycle"]
    checks = []

    checks.append(row(
        "MOLD-1", "MOLD", "分型面与倒扣", "分型面 = 最大投影轮廓；倒扣数 = 0",
        f'{c["parting"]["plane"]}；倒扣 {c["parting"]["undercuts"]} 处',
        c["parting"]["undercuts"], "处",
        "分型面沿最大投影轮廓，倒扣 = 0（否则必须画侧抽）",
        c["parting"]["undercuts"] == 0, "hard",
        ["按当前抽壳模型（侧壁无开孔）判；若开散热窗/机臂插口，倒扣数不再是 0",
         "4 个 φ2.8 盲孔由型芯镶针成形，不是侧向抽芯"],
        "print_report.json shell_canopy + spec AC-040"))

    checks.append(row(
        "MOLD-2", "MOLD", "外/内壁拔模角", "θ ≥ 0.5°；脱模间隙 Δ = H·tanθ ≥ 0.05 mm",
        f'θ={d["outer_deg"]:.1f}°；Δ={d["offset_mm"]:.3f} mm',
        d["outer_deg"], "°",
        f'≥ {DRAFT["min_deg"]:.1f}°，且 Δ ≥ {DRAFT["min_release_mm"]:.2f} mm',
        d["outer_deg"] >= DRAFT["min_deg"] and d["offset_mm"] >= DRAFT["min_release_mm"],
        "hard",
        ["内外壁同角度内收、壁厚保持 1.8 mm；顶部轮廓双面内缩 %.2f mm" % d["across_mm"],
         "纹理面还要按纹理深度另加拔模（本件未定义纹理）"],
        "sim_mold.py 工艺表 + print_report.json"))

    checks.append(row(
        "MOLD-3", "MOLD", "螺柱拔模与脱模", "θ_boss = 0.5°；Δ_boss = 10·tanθ_boss",
        f'θ={d["boss_deg"]:.1f}°；Δ={d["boss_release_mm"]:.3f} mm',
        d["boss_deg"], "°",
        f'≥ {DRAFT["min_deg"]:.1f}°，且 Δ ≥ {DRAFT["min_release_mm"]:.2f} mm',
        d["boss_deg"] >= DRAFT["min_deg"]
        and d["boss_release_mm"] >= DRAFT["min_release_mm"], "hard",
        ["螺柱 φ6.5 / 盲孔 φ2.8 / 深 10 mm，按深 10 mm 的拔模量算",
         "型芯镶针 φ2.8 与司筒 φ6.5 同轴，顶出时司筒推螺柱端面"],
        "print_shell.py boss 参数（od 6.5 / pilot 2.8 / h 10）"))

    checks.append(row(
        "MOLD-4", "MOLD", "收缩率补偿", "型腔 = 制件 / (1 - s)",
        f's={s["rate"] * 100:.1f}%（{s["min"] * 100:.1f}–{s["max"] * 100:.1f}%）；'
        f'型腔 {s["cavity_mm"][0]}×{s["cavity_mm"][1]}×{s["cavity_mm"][2]} mm',
        s["rate"] * 100.0, "%", "0.4–0.7%（ABS 通用级）",
        s["min"] <= s["rate"] <= s["max"], "hard",
        ["收缩率取中值 0.5%，不是实测值；首件试模后按实测修正，预留 3 轮修模余量"],
        "ABS 工艺表 + 制件名义尺寸"))

    checks.append(row(
        "MOLD-5", "MOLD", "收缩带宽 vs 外观公差", "Δs = L·(s_max - s_min)",
        f'{s["band_mm"]:.3f} mm ≤ {s["tol_band_mm"]:.2f} mm（±0.30）',
        s["band_mm"], "mm", f'≤ {s["tol_band_mm"]:.2f} mm',
        s["band_mm"] <= s["tol_band_mm"], "hard",
        ["只算长度方向；宽度方向更小，不另列",
         "外观公差 ±0.30 mm 是设计假设，不是图纸实测要求"],
        "ABS 收缩区间 + 外观公差假设"))

    checks.append(row(
        "MOLD-6", "MOLD", "壁厚与流程比", "t ∈ [1.0, 3.5]；L/t ≤ 200",
        f't={c["part"]["wall_mm"]:.1f} mm；L/t={max(c["part"]["dims_mm"]) / c["part"]["wall_mm"]:.1f}',
        c["part"]["wall_mm"], "mm", "1.0–3.5 mm；L/t ≤ 200",
        MATERIALS[material_key]["wall_min_mm"] <= c["part"]["wall_mm"]
        <= MATERIALS[material_key]["wall_max_mm"]
        and max(c["part"]["dims_mm"]) / c["part"]["wall_mm"]
        <= MATERIALS[material_key]["flow_ratio_max"], "hard",
        ["流程比按最长边/壁厚估算，未扣除圆角与螺柱局部增厚",
         "螺柱壁厚 (6.5-2.8)/2 = 1.85 mm，与主壁 1.8 mm 接近，缩痕风险低"],
        "print_report.json 壁厚 + ABS 工艺表"))

    checks.append(info_row(
        "MOLD-7", "MOLD", "当前模型拔模（重出前）", 0.0, "°",
        "当前 STEP 是直壁（FDM 口径），不能直接注塑；量产版必须按 +1° 重出，"
        f"重出后体积变化 {d['volume_delta_pct']:+.1f}%（壁厚保持 1.8 mm）",
        ["本页其余判据均按 +1° 重出后的几何计算", "重出模型后需复核顶部轮廓内缩 1.79 mm 是否影响装配"],
        "print_report.json shell_canopy（FDM 口径）"))

    checks.append(row(
        "PRESS-1", "PRESS", "合模力", "F = p_avg·A_proj·k",
        f'{pr["p_avg_mpa"]:.0f} MPa × {pr["area_runner_mm2"] / 100:.1f} cm² × {pr["safety"]:.1f}'
        f' = {pr["clamp_kn"]:.0f} kN',
        pr["clamp_kn"], "kN",
        f'≤ 80% × {PRESS["machine_clamp_kn"]:.0f} kN（100 t）= {pr["clamp_budget_kn"]:.0f} kN',
        pr["clamp_kn"] <= pr["clamp_budget_kn"], "hard",
        ["投影面积取制件 + 5% 流道；平均型腔压力 35 MPa 是 ABS 薄壁常用量级",
         f'选 100 t 时占额定 {pr["clamp_use_pct"]:.1f}%；80 t 会到 '
         f'{pr["clamp_kn"] / 784.0 * 100:.0f}%，不推荐'],
        "制件包围盒 + ABS 工艺表"))

    checks.append(row(
        "PRESS-2", "PRESS", "射胶量", "m_shot = V·ρ·1.08",
        f'{pr["shot_g"]:.1f} g ≤ {pr["shot_budget_g"]:.0f} g（80% × 150 g）',
        pr["shot_g"], "g", f'≤ {pr["shot_budget_g"]:.0f} g',
        pr["shot_g"] <= pr["shot_budget_g"], "hard",
        ["流道按 8% 估；未含冷料井与料头",
         "100 t 机射胶能力 150 g 为 PS 口径，ABS 密度接近，可直用"],
        "制件体积 × ABS 密度"))

    checks.append(row(
        "PRESS-3", "PRESS", "模架与装机尺寸", "模架 ≥ 制件 + 2×45 mm；装机三向校核",
        f'{mold["base_mm"][0]:.0f}×{mold["base_mm"][1]:.0f}×{mold["height_mm"]:.0f} mm',
        mold["height_mm"], "mm",
        f'≤ {PRESS["platen_mm"][0]:.0f}×{PRESS["platen_mm"][1]:.0f}；'
        f'高 {PRESS["min_mold_h_mm"]:.0f}–{PRESS["max_mold_h_mm"]:.0f}；'
        f'导柱内距 {PRESS["tiebar_mm"]:.0f}',
        mold["base_mm"][0] <= PRESS["tiebar_mm"] and mold["base_mm"][1] <= PRESS["tiebar_mm"]
        and PRESS["min_mold_h_mm"] <= mold["height_mm"] <= PRESS["max_mold_h_mm"],
        "hard",
        ["模架取 250×250 标准档（制件四周各留 45 mm 以上）；板厚为选型假设，不是模具厂回图",
         "导柱内距 360 mm，模架 250 mm 两侧各余 55 mm 装压板"],
        "PRESS 表 + 制件尺寸"))

    checks.append(row(
        "PRESS-4", "PRESS", "顶出力", "F_e = 3%·F_clamp",
        f'{pr["eject_kn"]:.1f} kN ≤ {pr["eject_capacity_kn"]:.0f} kN',
        pr["eject_kn"], "kN", f'≤ {pr["eject_capacity_kn"]:.0f} kN',
        pr["eject_kn"] <= pr["eject_capacity_kn"], "soft",
        ["顶出力按合模力 3% 估，未做脱模力试验；司筒+顶针面积足够",
         "深腔件实际顶出力受真空吸附影响，量产前需试模确认"],
        "PRESS 表"))

    checks.append(info_row(
        "INFO-1", "INFO", "冷却与节拍",
        round(cyc["cycle_s"], 1), "s",
        f'冷却 {cyc["cool_s"]} s（t²/π²α 平板近似）；节拍 {cyc["cycle_s"]} s；'
        f'单腔 {cyc["per_hour"]:.0f} 件/h',
        ["未做冷却 CAE 与热平衡；水道按 2 组 φ8 布置，间距为经验值"],
        "ABS 热扩散系数 + 壁厚"))

    checks.append(info_row(
        "INFO-2", "INFO", "模具材料与寿命", mold["life_shots"], "模次",
        f'{mold["steel"]}；寿命 {mold["life_shots"] // 10000} 万模（经验值）',
        ["718H 适合中小批量；未做钢料强度与热处理校核"],
        "模具钢选用经验表"))

    checks.append(info_row(
        "INFO-3", "INFO", "模具费量级", 45000, "CNY",
        f'{mold["cost_cny"][0] / 10000:.1f}–{mold["cost_cny"][1] / 10000:.1f} 万元；'
        f'unquoted=true（未询价）',
        ["单腔两板模、无滑块；含型腔/型芯/模架/标准件，不含试模与改模",
         "正式报价需拿 3D 与 2D 模具图向模具厂询"],
        "模具费经验区间"))

    checks.append(info_row(
        "INFO-4", "INFO", "明确没做的事", 5, "项",
        "模流分析（填充/保压/翘曲/熔接线/气穴）、冷却 CAE、钢料强度、模具 2D 装配图、试模",
        ["本页是可行性示意：判据 + 剖面图，不是可开模的模具设计",
         "顶针/司筒位置按 4 螺柱 + 法兰均布假设，未做顶出力分布计算"],
        "本模块边界"))

    return checks, c


def fmt(v, nd=2):
    return f"{v:.{nd}f}"


def draw_svg(c: dict, checks: list) -> str:
    """1800×1140 竖版三联图：A 合模剖面 / B 拔模详图 / C 数值与判据。"""
    part, d, s, pr, mold, cyc = (c["part"], c["draft"], c["shrink"], c["press"],
                                 c["mold"], c["cycle"])
    L, W, H = part["dims_mm"]
    k = 4.6                      # px per mm
    cx = 570.0
    y_top = 320.0                # 制件外顶面
    y_rim = y_top + H * k        # 分型面（开口法兰）
    wall_px = part["wall_mm"] * k
    half = W * k / 2.0
    half_top = half - d["offset_mm"] * k
    left, right = 210.0, 930.0
    plates = {
        "top": (120.0, 180.0), "cavity": (180.0, y_rim),
        "core": (y_rim, 700.0), "support": (700.0, 760.0),
        "eject_fix": (760.0, 785.0), "eject": (785.0, 810.0), "bottom": (810.0, 850.0),
    }
    out = []
    a = out.append
    a('<svg xmlns="http://www.w3.org/2000/svg" width="1800" height="1140" '
      'viewBox="0 0 1800 1140" font-family="Microsoft YaHei, Noto Sans SC, sans-serif">')
    a('<defs>')
    a('<pattern id="steel" width="8" height="8" patternUnits="userSpaceOnUse" '
      'patternTransform="rotate(45)"><line x1="0" y1="0" x2="0" y2="8" '
      'stroke="#39424f" stroke-width="1"/></pattern>')
    a('<marker id="ar" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" '
      'orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="#f5a623"/></marker>')
    a('<marker id="arc" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" '
      'orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="#8b93a7"/></marker>')
    a('</defs>')
    a('<rect width="100%" height="100%" fill="#0f1115"/>')

    # ---------------- 标题 ----------------
    a(f'<text x="60" y="46" fill="#e8eaf0" font-size="23" font-weight="700">'
      f'{part["label"]} · 注塑模具可行性示意（单腔两板模）</text>')
    a(f'<text x="60" y="74" fill="#8b93a7" font-size="13">'
      f'{part["part"]} · {part["dims_mm"][0]}×{part["dims_mm"][1]}×{part["dims_mm"][2]} mm · '
      f'壁厚 {part["wall_mm"]} mm · ABS · 分型面在开口法兰 · 示意图不是模流分析</text>')
    a('<text x="1740" y="46" fill="#5ad1ff" font-size="13" text-anchor="end">A 合模剖面'
      '　B 拔模/收缩　C 选型与判据</text>')

    # ---------------- A 合模剖面 ----------------
    a('<rect x="60" y="96" width="1050" height="812" rx="10" fill="none" stroke="#232a36"/>')
    a('<text x="84" y="126" fill="#e8eaf0" font-size="15" font-weight="700">A · 合模剖面</text>')

    # 模板
    a(f'<rect x="{left}" y="{plates["top"][0]}" width="{right - left}" '
      f'height="{plates["top"][1] - plates["top"][0]}" fill="#232a36" stroke="#4a5464"/>')
    a(f'<rect x="{left}" y="{plates["cavity"][0]}" width="{right - left}" '
      f'height="{plates["cavity"][1] - plates["cavity"][0]}" fill="#1b202b" stroke="#4a5464"/>')
    a(f'<rect x="{left}" y="{plates["core"][0]}" width="{right - left}" '
      f'height="{plates["core"][1] - plates["core"][0]}" fill="#1b202b" stroke="#4a5464"/>')
    for key, col in (("support", "#232a36"), ("eject_fix", "#2b3343"),
                     ("eject", "#232a36"), ("bottom", "#232a36")):
        y0, y1 = plates[key]
        a(f'<rect x="{left}" y="{y0}" width="{right - left}" height="{y1 - y0}" '
          f'fill="{col}" stroke="#4a5464"/>')
    a(f'<rect x="{left}" y="{plates["cavity"][0]}" width="{right - left}" '
      f'height="{plates["cavity"][1] - plates["cavity"][0]}" fill="url(#steel)" '
      f'opacity="0.35"/>')

    # 型腔空腔 + 制件 + 型芯
    a(f'<polygon points="{cx - half},{y_rim} {cx - half_top},{y_top} '
      f'{cx + half_top},{y_top} {cx + half},{y_rim}" fill="#0d1117"/>')
    a(f'<polygon points="{cx - half},{y_rim} {cx - half_top},{y_top} '
      f'{cx + half_top},{y_top} {cx + half},{y_rim}" fill="#173542" fill-opacity="0.9" '
      f'stroke="#5ad1ff" stroke-width="2.2"/>')
    inner_half = half - wall_px
    inner_top = half_top - wall_px
    a(f'<polygon points="{cx - inner_half},{y_rim} {cx - inner_top},{y_top + wall_px} '
      f'{cx + inner_top},{y_top + wall_px} {cx + inner_half},{y_rim}" fill="#2a313d" '
      f'stroke="#6c7789" stroke-width="1.4"/>')
    a(f'<rect x="{cx - inner_half}" y="{y_rim}" width="{2 * inner_half}" '
      f'height="{plates["core"][1] - y_rim}" fill="#2a313d" stroke="#6c7789" '
      f'stroke-width="1.4"/>')

    # 螺柱 + 镶针 + 司筒（左右各一，剖面可见）
    boss_dx = W / 2.0 - part["wall_mm"] - 9.0
    for sgn in (-1, 1):
        bx = cx + sgn * boss_dx * k
        by0, by1 = y_top + wall_px, y_top + wall_px + 10.0 * k
        a(f'<rect x="{bx - 3.25 * k}" y="{by0}" width="{6.5 * k}" height="{by1 - by0}" '
          f'fill="#173542" stroke="#5ad1ff" stroke-width="1.6"/>')
        a(f'<rect x="{bx - 1.4 * k}" y="{by0}" width="{2.8 * k}" height="{by1 - by0}" '
          f'fill="#8b93a7" stroke="#c3cad8" stroke-width="1.1"/>')
        a(f'<line x1="{bx - 3.25 * k}" y1="{by1}" x2="{bx - 3.25 * k}" y2="785" '
          f'stroke="#f5a623" stroke-width="1.5" stroke-dasharray="5 4"/>')
        a(f'<line x1="{bx + 3.25 * k}" y1="{by1}" x2="{bx + 3.25 * k}" y2="785" '
          f'stroke="#f5a623" stroke-width="1.5" stroke-dasharray="5 4"/>')
    # 顶针
    for sgn in (-1, 1):
        px = cx + sgn * 60.0
        a(f'<line x1="{px}" y1="{y_rim}" x2="{px}" y2="785" stroke="#c3cad8" '
          f'stroke-width="4"/>')

    # 导柱 / 导套
    a(f'<rect x="872" y="120" width="12" height="730" fill="#6c7789"/>')
    for y0, y1 in ((140, 200), (680, 730)):
        a(f'<rect x="866" y="{y0}" width="24" height="{y1 - y0}" fill="none" '
          f'stroke="#c3cad8" stroke-width="1.4"/>')

    # 主流道 + 分流道 + 侧浇口
    sprue_x = 300.0
    a(f'<rect x="{sprue_x - 14}" y="{plates["top"][0]}" width="28" '
      f'height="{plates["top"][1] - plates["top"][0]}" fill="#232a36" '
      f'stroke="#c3cad8" stroke-width="1.2"/>')
    a(f'<line x1="{sprue_x}" y1="{plates["top"][0] + 6}" x2="{sprue_x}" y2="{y_rim - 8}" '
      f'stroke="#f5a623" stroke-width="3"/>')
    a(f'<line x1="{sprue_x}" y1="{y_rim - 8}" x2="{cx - half}" y2="{y_rim - 8}" '
      f'stroke="#f5a623" stroke-width="3"/>')
    a(f'<polygon points="{cx - half},{y_rim - 8} {cx - half + 16},{y_rim - 12} '
      f'{cx - half + 16},{y_rim - 4}" fill="#f5a623"/>')

    # 冷却水道
    for y in (240.0, 640.0):
        for x in (380.0, 470.0, 660.0, 750.0):
            a(f'<circle cx="{x}" cy="{y}" r="7" fill="none" stroke="#4a9fd8" '
              f'stroke-width="1.6" stroke-dasharray="3 2"/>')

    # 分型面
    a(f'<line x1="90" y1="{y_rim}" x2="1000" y2="{y_rim}" stroke="#f5a623" '
      f'stroke-width="2" stroke-dasharray="10 6"/>')
    a(f'<text x="1000" y="{y_rim + 19}" fill="#f5a623" font-size="12" text-anchor="end">'
      f'分型面 PL · 开口法兰（最大投影轮廓）</text>')

    # 合模力箭头
    a(f'<line x1="{cx}" y1="100" x2="{cx}" y2="116" stroke="#f5a623" stroke-width="2" '
      f'marker-end="url(#ar)"/>')
    a(f'<line x1="{cx}" y1="870" x2="{cx}" y2="854" stroke="#f5a623" stroke-width="2" '
      f'marker-end="url(#ar)"/>')
    a(f'<text x="{cx + 12}" y="112" fill="#f5a623" font-size="12">F = {pr["clamp_kn"]:.0f} kN'
      f'（{pr["machine"]} 机）</text>')

    # 标注引线
    def callout(x0, y0, x1, y1, tx, ty, text, anchor="start", color="#c3cad8"):
        a(f'<line x1="{x0}" y1="{y0}" x2="{x1}" y2="{y1}" stroke="#7d8798" '
          f'stroke-width="1"/>')
        a(f'<circle cx="{x0}" cy="{y0}" r="2.6" fill="#7d8798"/>')
        a(f'<text x="{tx}" y="{ty}" fill="{color}" font-size="11.5" '
          f'text-anchor="{anchor}">{text}</text>')

    callout(250, 172, 180, 172, 76, 176, "定模座板")
    callout(250, 214, 180, 214, 76, 218, "定模板（型腔）")
    callout(660, 240, 716, 240, 722, 244, "冷却水道 φ8")
    callout(300, 140, 300, 110, 306, 106, "主流道衬套")
    callout(cx - half + 10, y_rim - 8, 190, 544, 76, 540, "侧浇口 1.0×0.8")
    callout(cx + 300, 620, 950, 620, 956, 624, "型芯（动模）")
    callout(cx + boss_dx * k + 34, y_top + 40, 950, 380, 956, 384,
            "螺柱：镶针+司筒")
    callout(872, 300, 950, 300, 956, 304, "导柱 / 导套")
    callout(cx - 60, 700, 950, 700, 956, 704, "顶针 φ3 ×6")
    callout(250, 772, 180, 772, 76, 776, "顶针固定板")
    callout(250, 798, 180, 798, 76, 802, "顶针板")
    callout(250, 830, 180, 830, 76, 834, "动模座板")
    a(f'<text x="90" y="872" fill="#8b93a7" font-size="11.5">'
      f'定模在上（型腔/外表面）· 动模在下（型芯/内表面）· 分型面在开口法兰</text>')
    a(f'<text x="{cx}" y="900" fill="#8b93a7" font-size="12" text-anchor="middle">'
      f'W = {part["dims_mm"][1]:.1f} mm（开口）× L = {part["dims_mm"][0]:.1f} mm（纵深）'
      f'　·　H = {part["dims_mm"][2]:.1f} mm</text>')

    # ---------------- B 拔模 / 收缩 ----------------
    a('<rect x="1140" y="96" width="600" height="350" rx="10" fill="none" stroke="#232a36"/>')
    a('<text x="1164" y="126" fill="#e8eaf0" font-size="15" font-weight="700">'
      'B · 拔模与收缩（角度放大示意）</text>')
    bx0, by0 = 1270.0, 312.0
    bh = 150.0
    a(f'<line x1="{bx0}" y1="{by0}" x2="{bx0}" y2="{by0 - bh}" stroke="#7d8798" '
      f'stroke-width="1.4" stroke-dasharray="6 4"/>')
    a(f'<line x1="{bx0}" y1="{by0}" x2="{bx0 - 20}" y2="{by0 - bh}" stroke="#5ad1ff" '
      f'stroke-width="2.4"/>')
    a(f'<line x1="{bx0 + 30}" y1="{by0}" x2="{bx0 + 10}" y2="{by0 - bh}" stroke="#5ad1ff" '
      f'stroke-width="2.4"/>')
    a(f'<line x1="{bx0 - 20}" y1="{by0 - bh}" x2="{bx0 + 10}" y2="{by0 - bh}" '
      f'stroke="#5ad1ff" stroke-width="2.4"/>')
    a(f'<path d="M {bx0} {by0 - 46} A 46 46 0 0 1 {bx0 - 8.5} {by0 - 45.6}" fill="none" '
      f'stroke="#f5a623" stroke-width="1.4" marker-end="url(#arc)"/>')
    a(f'<text x="{bx0 - 4}" y="{by0 - 54}" fill="#f5a623" font-size="12">θ = 1.0°</text>')
    a(f'<line x1="{bx0 - 20}" y1="{by0 - bh - 12}" x2="{bx0}" y2="{by0 - bh - 12}" '
      f'stroke="#f5a623" stroke-width="1.2" marker-start="url(#ar)" marker-end="url(#ar)"/>')
    a(f'<text x="{bx0 - 6}" y="{by0 - bh - 16}" fill="#f5a623" font-size="11.5">'
      f'Δ={d["offset_mm"]:.2f} mm</text>')
    a(f'<line x1="{bx0 + 52}" y1="{by0}" x2="{bx0 + 52}" y2="{by0 - bh}" stroke="#f5a623" '
      f'stroke-width="1.2" marker-start="url(#ar)" marker-end="url(#ar)"/>')
    a(f'<text x="{bx0 + 58}" y="{by0 - 70}" fill="#f5a623" font-size="11.5">H=51.3</text>')
    a(f'<text x="{bx0 + 16}" y="{by0 - bh + 16}" fill="#c3cad8" font-size="11.5">'
      f't={part["wall_mm"]}</text>')
    a(f'<text x="1164" y="346" fill="#c3cad8" font-size="11.5">内外壁同角度内收、壁厚不变；'
      f'顶部轮廓双面内缩 {d["across_mm"]:.2f} mm，体积 {d["volume_delta_pct"]:+.1f}%</text>')
    a(f'<text x="1164" y="368" fill="#c3cad8" font-size="11.5">脱模单边间隙 Δ = H·tanθ = '
      f'{d["offset_mm"]:.3f} mm ≥ 0.05；螺柱 10·tan0.5° = {d["boss_release_mm"]:.3f} mm</text>')
    a(f'<text x="1164" y="390" fill="#c3cad8" font-size="11.5">型腔 = 制件/(1−s)，s=0.5% → '
      f'{s["cavity_mm"][0]}×{s["cavity_mm"][1]}×{s["cavity_mm"][2]} mm</text>')
    a(f'<text x="1164" y="412" fill="#c3cad8" font-size="11.5">收缩带宽 {s["band_mm"]:.2f} mm ≤ '
      f'外观公差带 {s["tol_band_mm"]:.2f} mm；首件试模后修模</text>')
    a(f'<text x="1164" y="434" fill="#ff8a80" font-size="11.5">当前 STEP 是直壁 0°：'
      f'量产版必须按 +1° 重出（本图按重出后判）</text>')

    # ---------------- C 数值与判据 ----------------
    a('<rect x="1140" y="466" width="600" height="442" rx="10" fill="none" stroke="#232a36"/>')
    a('<text x="1164" y="496" fill="#e8eaf0" font-size="15" font-weight="700">'
      'C · 选型与判据</text>')
    rows = [
        ("材料 / 收缩", f'ABS · s={s["rate"] * 100:.1f}%（{s["min"] * 100:.1f}–'
                        f'{s["max"] * 100:.1f}%）', "#c3cad8"),
        ("拔模", f'外/内 {d["outer_deg"]:.1f}° · 螺柱 {d["boss_deg"]:.1f}°', "#c3cad8"),
        ("型腔", f'{s["cavity_mm"][0]}×{s["cavity_mm"][1]}×{s["cavity_mm"][2]} mm', "#c3cad8"),
        ("投影面积", f'{pr["area_mm2"] / 100:.1f} cm²（含流道 {pr["area_runner_mm2"] / 100:.1f}）',
         "#c3cad8"),
        ("合模力", f'{pr["clamp_kn"]:.0f} kN（35 MPa×1.2）→ {pr["machine"]} 机，占额定 '
                   f'{pr["clamp_use_pct"]:.0f}%', "#c3cad8"),
        ("射胶量", f'{pr["shot_g"]:.1f} g / 上限 {pr["shot_budget_g"]:.0f} g', "#c3cad8"),
        ("模架", f'{mold["base_mm"][0]:.0f}×{mold["base_mm"][1]:.0f}×'
                 f'{mold["height_mm"]:.0f} mm · {mold["type"]}', "#c3cad8"),
        ("冷却 / 节拍", f'{cyc["cool_s"]} s / {cyc["cycle_s"]} s · '
                        f'{cyc["per_hour"]:.0f} 件/h', "#c3cad8"),
        ("顶出", f'{c["parting"]["eject"]} · 估算 {pr["eject_kn"]:.0f} kN', "#c3cad8"),
        ("模具费", f'{mold["cost_cny"][0] / 10000:.1f}–{mold["cost_cny"][1] / 10000:.1f} 万元'
                   f'（unquoted）', "#c3cad8"),
    ]
    y = 522
    for k1, v1, col in rows:
        a(f'<text x="1164" y="{y}" fill="#8b93a7" font-size="11.5">{k1}</text>')
        a(f'<text x="1276" y="{y}" fill="{col}" font-size="11.5">{v1}</text>')
        y += 20
    y += 4
    a(f'<text x="1164" y="{y}" fill="#8b93a7" font-size="10.5" letter-spacing="1">'
      f'判据（hard）</text>')
    y += 18
    for ck in checks:
        if ck["severity"] != "hard":
            continue
        ok = ck["status"] == "pass"
        a(f'<text x="1164" y="{y}" fill="{"#c9ff2e" if ok else "#ff8a80"}" font-size="11">'
          f'{"✓" if ok else "✗"} {ck["id"]} {ck["name"]}</text>')
        a(f'<text x="1360" y="{y}" fill="#8b93a7" font-size="11">{ck["limit"]}</text>')
        y += 16

    # ---------------- 页脚 ----------------
    a('<line x1="60" y1="940" x2="1740" y2="940" stroke="#232a36"/>')
    a(f'<text x="60" y="966" fill="#c9ff2e" font-size="12" font-family="Consolas,monospace">'
      f'注 1：本图是可行性示意，不是模具设计图；没有模流分析（填充/保压/翘曲/熔接线）、'
      f'没有冷却 CAE、没有试模。</text>')
    a(f'<text x="60" y="988" fill="#c9ff2e" font-size="12" font-family="Consolas,monospace">'
      f'注 2：分型面沿最大投影轮廓、倒扣 0；4 个 φ2.8 盲孔用型芯镶针，不是侧抽；'
      f'开散热窗/机臂插口后需加滑块或斜顶。</text>')
    a(f'<text x="60" y="1010" fill="#c9ff2e" font-size="12" font-family="Consolas,monospace">'
      f'注 3：模具费与注塑机参数是选型量级值，unquoted=true；正式报价要拿 3D 与 2D 模具图询价。</text>')
    a(f'<text x="60" y="1038" fill="#8b93a7" font-size="11.5">来源：print_report.json '
      f'shell_canopy + ABS 工艺表 · 生成 sim_mold.py · 复跑命令见 MOLD.md</text>')
    a(f'<text x="1740" y="1038" fill="#8b93a7" font-size="11.5" text-anchor="end">'
      f'schema productchain/mold@1</text>')
    a('</svg>')
    return "\n".join(out) + "\n"


def render(c: dict, checks: list) -> str:
    part, d, s, pr, mold, cyc = (c["part"], c["draft"], c["shrink"], c["press"],
                                 c["mold"], c["cycle"])
    lines = head("注塑模具可行性（单件示意）", "productchain/mold@1", [
        "本页是**可行性示意**：分型面 + 拔模 + 收缩 + 合模力，不是模具设计图、不是模流分析、不是报价。",
        "只做一件：上壳 shell_canopy（M1.1）。其余外观件仍只到方案层。",
        "所有判据可复算；注塑机与模具费是选型量级值，`unquoted=true`。",
    ])
    lines += ["## 1. 制件与模具形式", "",
              "| 项 | 值 |", "|---|---|",
              f'| 制件 | {part["label"]}（{part["part"]}，来自 {part["source"]}） |',
              f'| 外形 L×W×H | {part["dims_mm"][0]} × {part["dims_mm"][1]} × '
              f'{part["dims_mm"][2]} mm |',
              f'| 壁厚 / 体积 / 质量 | {part["wall_mm"]} mm / {part["volume_mm3"]:.0f} mm³ / '
              f'{part["mass_abs_g"]} g（ABS） |',
              f'| 模具形式 | {mold["type"]}，1 腔；定模=型腔（外表面），动模=型芯（内表面） |',
              f'| 分型面 | {c["parting"]["plane"]}，{c["parting"]["contour"]} |',
              f'| 浇口 / 排气 | {c["parting"]["gate"]}；排气 {c["parting"]["vent"]} |',
              f'| 顶出 | {c["parting"]["eject"]} |',
              "", "## 2. 分型面与倒扣", "",
              f'- 分型面取开口法兰（z=0），是制件最大投影轮廓；合模后飞边落在法兰边缘，'
              f'装配后被电池仓遮住。',
              f'- 倒扣 **{c["parting"]["undercuts"]} 处**：4 个 φ2.8 盲孔由型芯镶针成形，'
              f'不是侧向抽芯；当前抽壳模型侧壁无开孔。',
              f'- 若后续开散热窗、机臂插口或卡扣，倒扣数不再是 0，必须补滑块/斜顶并重判。',
              "", "## 3. 拔模", "",
              f'- 外壁/内壁 {d["outer_deg"]:.1f}°、螺柱 {d["boss_deg"]:.1f}°（下限 0.5°）。',
              f'- 脱模单边间隙 Δ = H·tanθ = {part["dims_mm"][2]} × tan {d["outer_deg"]:.1f}° = '
              f'**{d["offset_mm"]:.3f} mm** ≥ 0.05 mm；螺柱 10 × tan 0.5° = '
              f'{d["boss_release_mm"]:.3f} mm ≥ 0.05 mm。',
              f'- 内外壁同角度内收、壁厚保持 {part["wall_mm"]} mm：顶部轮廓双面内缩 '
              f'{d["across_mm"]:.2f} mm，体积 {d["volume_delta_pct"]:+.1f}%。',
              f'- **当前 STEP 是直壁（0°）**，是打印口径；量产版必须按 +1° 重出，本图按重出后判。',
              f'- 纹理面还要按纹理深度另加拔模（1°/0.025 mm），本件未定义纹理。',
              "", "## 4. 收缩与型腔", "",
              f'- ABS 收缩率 s = {s["rate"] * 100:.1f}%（区间 {s["min"] * 100:.1f}–'
              f'{s["max"] * 100:.1f}%）；型腔 = 制件/(1−s) = **{s["cavity_mm"][0]} × '
              f'{s["cavity_mm"][1]} × {s["cavity_mm"][2]} mm**。',
              f'- 收缩带宽 Δs = L·(s_max−s_min) = {s["band_mm"]:.3f} mm ≤ 外观公差带 '
              f'{s["tol_band_mm"]:.2f} mm（±0.30）；首件试模后按实测修正，预留 3 轮修模余量。',
              "", "## 5. 合模力与注塑机", "",
              f'- 投影面积 {pr["area_mm2"] / 100:.1f} cm²（制件）+ 5% 流道 = '
              f'{pr["area_runner_mm2"] / 100:.1f} cm²。',
              f'- 合模力 F = p_avg·A·k = {pr["p_avg_mpa"]:.0f} MPa × '
              f'{pr["area_runner_mm2"] / 1e6:.5f} m² × {pr["safety"]:.1f} = '
              f'**{pr["clamp_kn"]:.0f} kN**。',
              f'- 选 {pr["machine"]} 机（{PRESS["machine_clamp_kn"]:.0f} kN）：占额定 '
              f'{pr["clamp_use_pct"]:.0f}%，≤ 80% 预算；80 t 会到 '
              f'{pr["clamp_kn"] / 784.0 * 100:.0f}%，不推荐。',
              f'- 射胶量 {pr["shot_g"]:.1f} g（含 8% 流道）≤ 80% × 150 g = '
              f'{pr["shot_budget_g"]:.0f} g。',
              f'- 模架 {mold["base_mm"][0]:.0f}×{mold["base_mm"][1]:.0f}×'
              f'{mold["height_mm"]:.0f} mm，导柱内距 360 mm；冷却 {cyc["cool_s"]} s，'
              f'节拍 {cyc["cycle_s"]} s，单腔 {cyc["per_hour"]:.0f} 件/h。',
              "", "## 6. 判据表", ""] + table(checks)
    lines += ["", "## 7. 明确没做的事（红线）", "",
              "- 没有模流分析：填充、保压、翘曲、熔接线、气穴都没算；本页不能替代 Moldflow/Moldex3D。",
              "- 没有冷却 CAE、没有钢料强度与热平衡；冷却时间只是平板近似。",
              "- 没有模具 2D 装配图：顶针/司筒只给数量与位置假设，未做顶出力分布。",
              "- 没有试模：收缩率、拔模、顶出都要首件验证；在此之前不能写“可开模/已试模”。",
              "- 模具费 3.5–6 万元是量级值（unquoted=true），不含试模与改模。",
              "", "## 8. 复现", "",
              "```bash",
              "python .trae/skills/product-chain/scripts/sim_mold.py \\",
              "  --print work/atlas4/print/print_report.json \\",
              "  --out work/atlas4/sim --docs output/drone-full/docs",
              "```"]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="注塑模具可行性（单件示意）")
    ap.add_argument("--print", required=True, help="print_report.json")
    ap.add_argument("--part", default="shell_canopy")
    ap.add_argument("--material", default="abs")
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    pr = load_json(args.print)
    part = pick_part(pr, args.part)
    checks, c = build(part, args.material)
    summary = summarize(checks, measured=False, note="可行性示意；未询价、未试模、未做模流分析")
    svg = draw_svg(c, checks)
    out = ensure_dir(os.path.abspath(args.out))
    svg_path = os.path.join(out, "mold_feasibility.svg")
    with open(svg_path, "w", encoding="utf-8") as f:
        f.write(svg)
    payload = {"schema": "productchain/mold@1", "inputs": {"print": args.print,
               "part": args.part, "material": args.material},
               **c, "illustration": svg_path, "checks": checks, "summary": summary}
    finish(args.out, "mold", payload, render(c, checks), args.docs)
    print(dump({"summary": summary, "clamp_kn": c["press"]["clamp_kn"],
                "cavity_mm": c["shrink"]["cavity_mm"], "svg": svg_path}))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())