"""门禁汇总与报告输出。只有全部 pass/warn 且无 fail 才允许交付。"""

from __future__ import annotations

import json
from pathlib import Path

from .rules import finding

GATES = [
    ("G0", "规格卡"),
    ("G1", "接口与约束"),
    ("G2", "几何有效性"),
    ("G3", "工艺规则"),
    ("G4", "物理校核"),
    ("G5", "工艺能力与供应链"),
    ("G6", "可检验性"),
]

LEVEL_MARK = {"pass": "PASS", "warn": "WARN", "fail": "FAIL", "na": "N/A"}


def _gate_status(items):
    levels = [i["level"] for i in items]
    if "fail" in levels:
        return "fail"
    if "warn" in levels:
        return "warn"
    if "pass" in levels:
        return "pass"
    return "na"


def physics_findings(calcs, spec, materials):
    out = []
    if not calcs:
        out.append(finding("G4", "no_calc", "warn", "未提供物理校核输入，关键承载/精度结论未验证"))
        return out

    material = materials.get(spec.get("material"), {})
    sf = spec.get("safety_factor_min", 2.0)
    for item in calcs:
        name = item.get("name") or item.get("type")
        ctype = item.get("type")
        if ctype == "error_budget":
            level = "pass" if item.get("pass") else "fail"
            out.append(finding("G4", "error_budget", level,
                               f"{name}：RSS {item['rss_um']} um / 允许 {item['allowance_um']} um",
                               item.get("usage_ratio"), 1.0, "-"))
        elif ctype == "cantilever_stress" and material.get("Sy"):
            allowable = material["Sy"] / max(sf, 1e-9)
            level = "fail" if item["result"] > allowable else "pass"
            out.append(finding("G4", "static_strength", level,
                               f"{name}：应力 {item['result']} MPa / 许用 {allowable:.1f} MPa (SF={sf})",
                               item["result"], round(allowable, 2), "MPa"))
        elif ctype == "tolerance_cpk":
            level = "fail" if item["result"] < 1.0 else ("warn" if item["result"] < 1.33 else "pass")
            out.append(finding("G4", "cpk", level, f"{name}：Cpk={item['result']}", item["result"], 1.33, "-"))
        elif ctype in ("cantilever_freq",):
            out.append(finding("G4", "modal", "pass",
                               f"{name}：一阶 {item['result']:.1f} Hz（需人工确认避开激励 ±20%）",
                               item["result"], None, "Hz"))
        else:
            out.append(finding("G4", ctype, "pass",
                               f"{name}：{item['result']} {item.get('unit', '')}",
                               item["result"], None, item.get("unit")))
    return out


def build(spec, metrics, findings, calcs):
    gates = []
    for gid, label in GATES:
        items = [f for f in findings if f["gate"] == gid]
        gates.append({"id": gid, "label": label, "status": _gate_status(items), "findings": items})

    failed = [g["id"] for g in gates if g["status"] == "fail"]
    warned = [g["id"] for g in gates if g["status"] == "warn"]
    return {
        "part_id": spec.get("part_id"),
        "process": spec.get("process"),
        "material": spec.get("material"),
        "model": spec.get("model"),
        "verdict": "FAIL" if failed else ("PASS_WITH_WARN" if warned else "PASS"),
        "deliverable": not failed,
        "failed_gates": failed,
        "warned_gates": warned,
        "gates": gates,
        "geometry": metrics,
        "calculations": calcs,
        "rule": "任一门禁 fail 则 deliverable=false；warn 必须逐条给出接受理由",
    }


def write(report, out_dir):
    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    (out / "gate-report.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")

    lines = [
        f"# 门禁报告 · {report.get('part_id')}",
        "",
        f"- 结论：**{report['verdict']}**（可交付：{'是' if report['deliverable'] else '否'}）",
        f"- 工艺：{report.get('process')}　材料：{report.get('material')}",
        f"- 失败门禁：{', '.join(report['failed_gates']) or '无'}",
        f"- 告警门禁：{', '.join(report['warned_gates']) or '无'}",
        "",
        "| 门禁 | 名称 | 状态 | 说明 |",
        "|---|---|---|---|",
    ]
    for gate in report["gates"]:
        notes = [f["message"] for f in gate["findings"] if f["level"] in ("fail", "warn")][:2]
        lines.append(f"| {gate['id']} | {gate['label']} | {LEVEL_MARK[gate['status']]} | "
                     f"{'；'.join(notes) or '—'} |")

    geo = report.get("geometry") or {}
    if geo:
        lines += ["", "## 几何指标", "```json",
                  json.dumps({k: geo[k] for k in
                              ("faces", "bbox_mm", "volume_mm3", "watertight", "manifold",
                               "oriented", "shells", "wall_p01_mm", "wall_p50_mm",
                               "min_edge_mm", "overhang_area_frac") if k in geo},
                             ensure_ascii=False, indent=2), "```"]

    if report.get("calculations"):
        lines += ["", "## 物理校核", "| 项目 | 类型 | 结果 | 公式 |", "|---|---|---|---|"]
        for c in report["calculations"]:
            lines.append(f"| {c['name']} | {c['type']} | {c['result']} {c.get('unit', '')} "
                         f"| {c.get('formula', '')} |")

    lines += ["", "> 本报告由 manufacturable-part-gate 生成，所有判据可复算；"
                  "关键尺寸仍需图纸/CMM 首件检验闭环。"]
    (out / "gate-report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return [str(out / "gate-report.json"), str(out / "gate-report.md")]