"""三个专项仿真模块（DFM / EMC / FEA）共用的判据行、汇总与落盘工具。

与 sim_build.py 的 check() 保持同一行 schema，便于把三份报告和 sim_report.json
并排看，也便于 G11 统一汇总 hard/soft 计数。
"""

from __future__ import annotations

import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, now_iso, save_json


def row(cid, group, name, formula, subst, value, unit, limit, ok, severity,
        assumptions, source, extra=None) -> dict:
    r = {"id": cid, "group": group, "name": name, "formula": formula,
         "substitution": subst,
         "value": round(value, 4) if isinstance(value, float) else value,
         "unit": unit, "limit": limit, "status": "pass" if ok else "fail",
         "severity": severity, "assumptions": assumptions, "source": source}
    if extra:
        r.update(extra)
    return r


def info_row(cid, group, name, value, unit, note, assumptions, source) -> dict:
    """没有阈值的信息项：不参与 pass 判定，只把口径写清楚。"""
    return {"id": cid, "group": group, "name": name, "formula": "—", "substitution": note,
            "value": round(value, 4) if isinstance(value, float) else value,
            "unit": unit, "limit": "—", "status": "info", "severity": "info",
            "assumptions": assumptions, "source": source}


def summarize(checks, measured: bool, note: str) -> dict:
    hard = [c for c in checks if c["severity"] == "hard"]
    soft = [c for c in checks if c["severity"] == "soft"]
    info = [c for c in checks if c["severity"] == "info"]
    return {
        "hard_total": len(hard), "hard_pass": sum(1 for c in hard if c["status"] == "pass"),
        "soft_total": len(soft), "soft_pass": sum(1 for c in soft if c["status"] == "pass"),
        "info_total": len(info),
        "pass": all(c["status"] == "pass" for c in hard),
        "measured": measured, "note": note,
    }


def finish(out_dir: str, stem: str, payload: dict, md: str, docs: str) -> dict:
    out = ensure_dir(os.path.abspath(out_dir))
    save_json(os.path.join(out, f"{stem}_report.json"), payload)
    with open(os.path.join(out, f"{stem.upper()}.md"), "w", encoding="utf-8") as f:
        f.write(md)
    if docs:
        d = ensure_dir(os.path.abspath(docs))
        with open(os.path.join(d, f"{stem.upper()}.md"), "w", encoding="utf-8") as f:
            f.write(md)
    return payload


def table(checks) -> list:
    lines = ["| 编号 | 类别 | 项目 | 结果 | 单位 | 阈值 | 判定 |", "|---|---|---|---|---|---|---|"]
    for c in checks:
        lines.append(f'| {c["id"]} | {c["group"]} | {c["name"]} | {c["value"]} | {c["unit"]} | '
                     f'{c["limit"]} | {c["status"]} |')
    return lines


def head(title: str, schema: str, boundary: list) -> list:
    return [f"# {title}", "", f"> schema `{schema}` · 生成于 {now_iso()}", ""] + \
           [f"> {b}" for b in boundary] + [""]


def dump(payload: dict) -> str:
    return json.dumps({k: v for k, v in payload.items() if k != "checks"},
                      ensure_ascii=False, indent=2)