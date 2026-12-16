# -*- coding: utf-8 -*-
"""参考图 adapter（PC-10）：单张参考图 → Concept(L1–L3) + geometry_strategy + assumed[] + G0 + model.graph。

诚实边界：单张图只能给「引导参数化建模」的轮廓先验，不能精确测深；缺尺寸/缺视角/缺比例尺
全部写入 assumed[] 并由 G0 标 degraded；单图 3D 是 2.5D 浅浮雕，真实体积需多视图（PC-23）。
"""
from __future__ import annotations

import os
from pathlib import Path
from typing import Any

from . import templates
from .quality import build_g0

BRACKET_WORDS = ("支架", "挂架", "壁挂", "挂钩", "托架", "bracket", "hook")
ENCLOSURE_WORDS = ("外壳", "壳体", "盒", "保护壳", "enclosure", "case", "shell")


def _image_size(path: Path) -> tuple[int | None, int | None]:
    try:
        from PIL import Image  # type: ignore
        with Image.open(path) as im:
            return int(im.width), int(im.height)
    except Exception:
        return None, None


def _detect_category(hint: str, path: Path) -> tuple[str, bool]:
    text = f"{hint} {path.name}".lower()
    if any(w in text for w in ENCLOSURE_WORDS):
        return "enclosure", False
    if any(w in text for w in BRACKET_WORDS):
        return "bracket", False
    return "bracket", True


def run_image(*, image: str, sku: str | None = None, hint: str = "",
              category: str | None = None, known_length_mm: float | None = None,
              out_dir: str = "") -> dict[str, Any]:
    img = Path(image) if image else Path("")
    img_exists = bool(image) and img.is_file()
    w_px, h_px = _image_size(img) if img_exists else (None, None)
    cat = (category.strip().lower() if category and category.strip().lower() in ("bracket", "enclosure")
           else None)
    inferred_cat = False
    if cat is None:
        cat, inferred_cat = _detect_category(hint, img)
    sku = sku or f"image-{cat}"
    aspect = round(w_px / h_px, 3) if w_px and h_px else 1.4

    assumed: list[dict[str, Any]] = []
    missing: list[str] = ["scale_calibration", "depth_mm"]
    if not img_exists:
        missing.append("image_file")
    if inferred_cat:
        assumed.append({"field": "category", "value": cat,
                        "why": "文件名/提示未明确品类，按 bracket 模板生成；需用户确认"})
    if known_length_mm:
        base_w = float(known_length_mm)
    else:
        base_w = 160.0
        assumed.append({"field": "scale_mm", "value": base_w,
                        "why": "参考图无比例尺/参照物：按常见尺寸假设长边基准 160 mm，需实测标定"})

    dims: dict[str, float] = {}
    if cat == "enclosure":
        dims = {"length_mm": base_w, "width_mm": round(base_w / max(aspect, 0.4), 1),
                "height_mm": round(base_w * 0.22, 1), "wall_thickness_mm": 2.0}
        labels = {"width_mm": "外宽（按图像宽高比推算）", "height_mm": "总高（单图无侧视，假设）",
                  "wall_thickness_mm": "壁厚（工艺下限假设）"}
    else:
        dims = {"wall_width_mm": round(base_w * 0.75, 1), "wall_height_mm": round(base_w * 0.55, 1),
                "wall_thickness_mm": 8.0, "arm_length_mm": base_w,
                "arm_width_mm": 80.0, "arm_height_mm": 40.0,
                "hook_width_mm": 90.0, "hook_height_mm": 80.0, "hook_depth_mm": 50.0,
                "load_kg": 15.0}
        labels = {"wall_width_mm": "墙板宽（按图像轮廓比例推算）",
                  "wall_height_mm": "墙板高（按图像轮廓比例推算）",
                  "wall_thickness_mm": "板厚（单图无法判厚度，工艺假设）",
                  "arm_length_mm": "挂臂长（缩放自图像长边）",
                  "arm_width_mm": "挂臂宽（假设）", "arm_height_mm": "挂臂高（假设）",
                  "hook_width_mm": "挂钩宽（假设）", "hook_height_mm": "挂钩高（假设）",
                  "hook_depth_mm": "挂钩深（单图不可测，假设）", "load_kg": "设计载荷（假设）"}
    for k, v in dims.items():
        assumed.append({"field": k, "value": v, "why": labels.get(k, "图像无法直接测量，按模板假设")})
        missing.append(k)

    confidence = 0.42 if known_length_mm else 0.36
    name = f"{'外壳' if cat == 'enclosure' else '壁挂支架'}（参考图引导）"
    desc = f"参考图：{img.name or image}；提示：{hint or '无'}；单图引导参数化建模"
    if cat == "enclosure":
        graph = templates.build_enclosure(sku=sku, name=name, description=desc, dims=dims,
                                          assumed=assumed, confidence=confidence,
                                          source=f"image:{img.name}")
    else:
        graph = templates.build_bracket(sku=sku, name=name, description=desc, dims=dims,
                                        assumed=assumed, confidence=confidence,
                                        source=f"image:{img.name}")

    # 几何策略标注单图限制
    gs = graph["meta"]["geometry_strategy"]
    gs["input_limitation"] = "单张参考图只提供轮廓/比例先验：3D 为 2.5D 浅浮雕，不可直接打印；真实体积需多视图（PC-23）"
    gs["image_meta"] = {"path": str(image), "exists": img_exists,
                        "width_px": w_px, "height_px": h_px, "aspect_w_over_h": aspect,
                        "scale_known": bool(known_length_mm)}

    checks = [
        {"id": "INPUT_PRESENT", "pass": bool(image),
         "detail": "收到参考图路径" if image else "缺少参考图路径"},
        {"id": "IMAGE_FILE_EXISTS", "pass": img_exists,
         "detail": "图像文件存在" if img_exists else "图像文件不存在（按假设继续，需补图）"},
        {"id": "SCALE_CALIBRATED", "pass": bool(known_length_mm),
         "detail": "已给已知长度" if known_length_mm else "缺比例尺/参照物：尺寸全部假设"},
        {"id": "VIEW_COVERAGE", "pass": False,
         "detail": "单视角（1 张）：缺侧视/后视，深度与背面结构只能假设"},
    ]
    g0 = build_g0("image", input_ok=bool(image), checks=checks, assumed=assumed,
                  missing=missing, confidence=confidence,
                  notes=["参考图适配器只做参数化整体引导；不把单图 3D 当真体积"])
    brief_lines = [f"# 需求简报 · {name}", "", "## 输入", "",
                   f"- 参考图：`{image}`（存在：{img_exists}；像素：{w_px}×{h_px}）",
                   f"- 提示：{hint or '（无）'}", f"- 品类模板：`{cat}`",
                   f"- 置信度：{g0['confidence']}（G0 状态：**{g0['status']}**）", "",
                   "## assumed[]（全部尺寸均为假设，需标定）", "",
                   "| 字段 | 假设值 | 原因 |", "|---|---|---|"]
    for a in assumed:
        brief_lines.append(f"| {a['field']} | {a['value']} | {a['why']} |")
    brief_lines += ["", "## 边界", "",
                    "- 单图只能引导参数化整体；缺尺寸/比例尺/视角已记入 assumed[] 与 G0，不假装精确；",
                    "- 真实可制造几何需多视图或实测尺寸（PC-23）。", ""]
    return {
        "mode": "image",
        "schema": "yuheng/intake.result@1",
        "sku": sku,
        "category": cat,
        "brief": "\n".join(brief_lines),
        "concept": graph["meta"]["concept"],
        "geometry_strategy": gs,
        "assumed": assumed,
        "confidence": confidence,
        "g0": g0,
        "graph": graph,
        "warnings": ["单张参考图没有深度/背面信息，零件连接为模板假设"],
    }
