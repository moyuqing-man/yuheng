# -*- coding: utf-8 -*-
"""文字许愿 adapter（PC-10）：文字 → brief + Concept(L1–L3) + geometry_strategy + assumed[] + confidence + model.graph。

只做两个品类模板：壁挂/支架类（bracket）与外壳类（enclosure）。
用户没给的尺寸一律进 assumed[]（并进 G0 记录），不假装精确。
"""
from __future__ import annotations

import re
from typing import Any

from . import templates
from .quality import build_g0

BRACKET_WORDS = ("壁挂", "挂架", "支架", "挂钩", "托架", "挂墙", "挂臂", "自行车挂架", "置物架")
ENCLOSURE_WORDS = ("外壳", "壳体", "盒", "面壳", "保护壳", "机箱", "罩壳", "外壳类", "机盒")


def _detect_category(text: str, explicit: str | None) -> tuple[str, bool]:
    if explicit:
        c = explicit.strip().lower()
        if c in ("bracket", "enclosure"):
            return c, False
    if any(w in text for w in ENCLOSURE_WORDS):
        return "enclosure", False
    if any(w in text for w in BRACKET_WORDS):
        return "bracket", False
    return "bracket", True  # 没命中关键词：按 bracket 模板但把「品类推断」记为假设


def _num(pattern: str, text: str) -> float | None:
    m = re.search(pattern, text, flags=re.IGNORECASE)
    if not m:
        return None
    try:
        return float(m.group(1))
    except (TypeError, ValueError):
        return None


def parse_wish(text: str, category: str) -> dict[str, Any]:
    """从文字里抽取明确给出的尺寸/载荷；抽不到的返回 None，由调用方记 assumed。"""
    out: dict[str, Any] = {}
    # 90×60×25 mm / 90x60x25mm
    m = re.search(r"(\d+(?:\.\d+)?)\s*[×xX*]\s*(\d+(?:\.\d+)?)\s*[×xX*]\s*(\d+(?:\.\d+)?)\s*mm",
                  text, flags=re.IGNORECASE)
    if m:
        a, b, c = (float(x) for x in m.groups())
        if category == "enclosure":
            out.update({"length_mm": a, "width_mm": b, "height_mm": c})
        else:
            out.update({"wall_width_mm": a, "wall_height_mm": b, "wall_thickness_mm": c})
    for key, pat in (
        ("length_mm", r"(?:长|长度)\s*[:：]?\s*(\d+(?:\.\d+)?)\s*mm"),
        ("width_mm", r"(?:宽|宽度)\s*[:：]?\s*(\d+(?:\.\d+)?)\s*mm"),
        ("height_mm", r"(?:高|高度|厚|厚度)\s*[:：]?\s*(\d+(?:\.\d+)?)\s*mm"),
    ):
        val = _num(pat, text)
        if val is not None:
            out.setdefault(key, val)
    load = _num(r"(?:承重|载荷|负载|载重)\s*[:：]?\s*(\d+(?:\.\d+)?)\s*(?:kg|公斤|千克)", text)
    if load is not None:
        out["load_kg"] = load
    wall = _num(r"(?:壁厚|壳壁)\s*[:：]?\s*(\d+(?:\.\d+)?)\s*mm", text)
    if wall is not None:
        out["wall_thickness_mm"] = wall
    return out


def run_text(*, text: str, sku: str | None = None, category: str | None = None,
             out_dir: str = "") -> dict[str, Any]:
    wish = (text or "").strip()
    input_ok = bool(wish)
    cat, inferred_cat = _detect_category(wish, category)
    sku = sku or (f"text-{cat}")
    given = parse_wish(wish, cat)
    assumed: list[dict[str, Any]] = []
    missing: list[str] = []
    warnings: list[str] = []

    if inferred_cat:
        assumed.append({
            "field": "category", "value": cat,
            "why": "文字未命中明确品类关键词，先按 bracket 模板生成；需用户确认品类",
        })

    dims: dict[str, float] = {}
    if cat == "enclosure":
        defaults = {"length_mm": (120.0, "外长"), "width_mm": (80.0, "外宽"),
                    "height_mm": (28.0, "总高"), "wall_thickness_mm": (2.0, "壁厚")}
        for k, (dv, label) in defaults.items():
            if k in given:
                dims[k] = given[k]
            else:
                dims[k] = dv
                assumed.append({"field": k, "value": dv,
                                "why": f"用户未给{label}，按外壳类模板默认 {dv} mm（设计假设，需按实物/接口确认）"})
                missing.append(k)
        # 外壳热评估还需要内部功耗（用户未给时必须显式假设）
        power = _num(r"(?:功耗|发热|功率)\s*[:：]?\s*(\d+(?:\.\d+)?)\s*W", wish)
        dims["internal_power_w"] = power if power is not None else 2.0
        if power is None:
            assumed.append({"field": "internal_power_w", "value": 2.0,
                            "why": "用户未给内部功耗，按 2 W 假设（决定壳内温升评估）"})
            missing.append("internal_power_w")
        name = "定制外壳（文字许愿）"
        confidence = max(0.35, 0.64 - 0.03 * len(assumed))
        graph = templates.build_enclosure(
            sku=sku, name=name, description=wish or "（空文字）", dims=dims,
            assumed=assumed, confidence=confidence, source="text")
    else:
        defaults = {"wall_width_mm": (220.0, "墙板宽"), "wall_height_mm": (160.0, "墙板高"),
                    "wall_thickness_mm": (8.0, "墙板厚"), "arm_length_mm": (260.0, "挂臂长"),
                    "arm_width_mm": (80.0, "挂臂宽"), "arm_height_mm": (40.0, "挂臂高"),
                    "hook_width_mm": (90.0, "挂钩宽"), "hook_height_mm": (80.0, "挂钩高"),
                    "hook_depth_mm": (50.0, "挂钩深"), "load_kg": (15.0, "设计载荷")}
        for k, (dv, label) in defaults.items():
            if k in given:
                dims[k] = given[k]
            else:
                dims[k] = dv
                assumed.append({"field": k, "value": dv,
                                "why": f"用户未给{label}，按壁挂/支架类模板默认 {dv}"
                                       f"{'kg' if k == 'load_kg' else 'mm'}（设计假设，需按实物/载荷确认）"})
                missing.append(k)
        name = "壁挂支架（文字许愿）"
        confidence = max(0.32, 0.62 - 0.02 * len(assumed))
        graph = templates.build_bracket(
            sku=sku, name=name, description=wish or "（空文字）", dims=dims,
            assumed=assumed, confidence=confidence, source="text")

    checks = [
        {"id": "INPUT_PRESENT", "pass": input_ok,
         "detail": "收到文字许愿" if input_ok else "缺少文字输入"},
        {"id": "DIMENSIONS_COMPLETE", "pass": not missing,
         "detail": "关键尺寸齐全" if not missing else f"缺 {len(missing)} 项尺寸 → 已记入 assumed[]"},
        {"id": "CATEGORY_TEMPLATE", "pass": cat in ("bracket", "enclosure"),
         "detail": f"命中模板：{cat}"},
    ]
    g0 = build_g0("text", input_ok=input_ok, checks=checks, assumed=assumed,
                  missing=missing, confidence=confidence,
                  notes=["文字许愿可信度 = designed（设计值）：几何是模板算出来的，不是识图测量"])
    concept = graph["meta"]["concept"]
    geometry_strategy = graph["meta"]["geometry_strategy"]
    brief = _render_brief(name, wish, cat, dims, assumed, g0)
    return {
        "mode": "text",
        "schema": "yuheng/intake.result@1",
        "sku": sku,
        "category": cat,
        "brief": brief,
        "concept": concept,
        "geometry_strategy": geometry_strategy,
        "assumed": assumed,
        "confidence": confidence,
        "g0": g0,
        "graph": graph,
        "warnings": warnings,
    }


def _render_brief(name: str, wish: str, cat: str, dims: dict[str, float],
                  assumed: list[dict[str, Any]], g0: dict[str, Any]) -> str:
    lines = [f"# 需求简报 · {name}", "", "## 原始许愿", "", f"> {wish or '（空）'}", "",
             "## 解析结果", "", f"- 品类模板：`{cat}`",
             f"- 置信度：{g0['confidence']}（G0 状态：**{g0['status']}**）", ""]
    if dims:
        lines += ["| 参数 | 值 |", "|---|---|"]
        for k, v in dims.items():
            lines.append(f"| {k} | {v} |")
        lines.append("")
    if assumed:
        lines += ["## assumed[]（未给尺寸的显式假设）", "", "| 字段 | 假设值 | 原因 |", "|---|---|---|"]
        for a in assumed:
            lines.append(f"| {a['field']} | {a['value']} | {a['why']} |")
        lines.append("")
    lines += ["## 边界", "", "- 本简报与生成的 model.graph 是设计值（designed），不是实物测量；",
              "- 缺失尺寸全部列入 assumed[] 并由 G0 记录，需按实物/接口复核后冻结。", ""]
    return "\n".join(lines)
