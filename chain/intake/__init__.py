# -*- coding: utf-8 -*-
"""输入适配层统一入口（PC-10）：四种输入 → 统一产物。

接口：`intake.run(mode, **kwargs)` → 结果 dict
  - mode = "text" | "image" | "multiview" | "video"（别名 text_wish / reference_image）
输出契约（统一字段）：
  brief + concept（L1/L2/L3）+ geometry_strategy + assumed[] + confidence + g0（G0 输入质量记录）
  + graph（text/image 产出合规 model.graph@1；multiview/video 只出 views.json 契约）
写盘：`write_result(result, out_dir)` 写 brief.md / concept.json / model.graph.json /
  input_quality.json / views.json / intake.json。
"""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any


def _dump(path: Path, data: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def run(mode: str, **kwargs: Any) -> dict[str, Any]:
    m = (mode or "").strip().lower()
    if m in ("text", "text_wish", "wish", "文字"):
        from .text_adapter import run_text
        return run_text(**kwargs)
    if m in ("image", "reference_image", "ref_image", "参考图"):
        from .image_adapter import run_image
        return run_image(**kwargs)
    if m in ("multiview", "multi_view", "views", "多视图"):
        from .views_adapter import run_multiview
        return run_multiview(**kwargs)
    if m in ("video", "视频"):
        from .views_adapter import run_video
        return run_video(**kwargs)
    raise ValueError(f"未知输入模式：{mode!r}（支持 text / image / multiview / video）")


def write_result(result: dict[str, Any], out_dir: str) -> list[str]:
    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    written: list[str] = []
    if result.get("brief"):
        (out / "brief.md").write_text(result["brief"], encoding="utf-8")
        written.append("brief.md")
    if result.get("concept") is not None:
        _dump(out / "concept.json", {
            "L1_whole": (result.get("concept") or {}).get("L1_whole"),
            "L2_disciplines": (result.get("concept") or {}).get("L2_disciplines"),
            "L3_layout": (result.get("concept") or {}).get("L3_layout"),
        })
        written.append("concept.json")
    if result.get("graph"):
        _dump(out / "model.graph.json", result["graph"])
        written.append("model.graph.json")
    if result.get("g0"):
        _dump(out / "input_quality.json", result["g0"])
        written.append("input_quality.json")
    if result.get("views"):
        _dump(out / "views.json", result["views"])
        written.append("views.json")
    _dump(out / "intake.json", {
        k: v for k, v in result.items() if k not in ("graph", "views")
    })
    written.append("intake.json")
    return written


def run_to_dir(mode: str, out_dir: str, **kwargs: Any) -> dict[str, Any]:
    res = run(mode, out_dir=out_dir, **kwargs)
    res["written"] = write_result(res, out_dir)
    return res
