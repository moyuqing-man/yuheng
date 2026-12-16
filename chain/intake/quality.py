# -*- coding: utf-8 -*-
"""G0 输入质量记录（PC-10）：缺尺寸/缺视角/缺比例尺必须显式记录，不假装精确。"""
from __future__ import annotations

from datetime import datetime
from typing import Any


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def build_g0(mode: str, *, input_ok: bool, checks: list[dict[str, Any]],
             assumed: list[dict[str, Any]], missing: list[str],
             confidence: float, notes: list[str] | None = None) -> dict[str, Any]:
    """status: pass（无假设无缺口）/ degraded（有假设或缺尺寸，但允许继续并标注）/ fail（输入缺失）。"""
    if not input_ok:
        status = "fail"
    elif assumed or missing:
        status = "degraded"
    else:
        status = "pass"
    checks = list(checks) + [
        {"id": "ASSUMED_RECORDED", "pass": (not assumed) or all(
            isinstance(a, dict) and a.get("field") and a.get("why") for a in assumed),
         "detail": f"assumed[{len(assumed)}] 每条含 field + why" if assumed else "无假设项"},
    ]
    return {
        "schema": "yuheng/input_quality@1",
        "gate": "G0",
        "checked_at": now_iso(),
        "mode": mode,
        "status": status,
        "pass": status in ("pass", "degraded"),
        "assumed_count": len(assumed),
        "assumed_fields": [a.get("field") for a in assumed if isinstance(a, dict)],
        "missing": missing,
        "confidence": round(float(confidence), 3),
        "checks": checks,
        "notes": notes or [],
    }
