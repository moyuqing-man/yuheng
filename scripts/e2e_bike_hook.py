#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""PC-12：文字许愿 → 端到端跑通 bike-hook（不依赖 output/drone-full）。

一条命令：
  python scripts/e2e_bike_hook.py

流程：
1. 文字许愿 "墙面挂一辆自行车" → chain/intake 文字适配器（G0 输入质量 + 假设清单 + model.graph）；
2. Model Graph 校验 + 整体先行（G8 图门禁）+ G8/G9/G12/G13 图门禁；
3. 最小装配静力学：从图中 joints/fastener_ref 实算销/螺栓/锚固承载力（闭式解，带假设；非实测）；
4. 5+1 交付包（调 yuheng-daemon asset.pack → bike-hook 5 个分包 zip + 总 zip）；
5. 输出 output/e2e_bike-hook/（brief/concept/graph/gates/assembly_static/validation_bench/chain_report）。
"""
from __future__ import annotations

import argparse
import json
import math
import subprocess
import sys
from datetime import datetime
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
CHAIN = ROOT / "chain"
TOOLS = ROOT / "tools"
for p in (CHAIN, TOOLS):
    if str(p) not in sys.path:
        sys.path.insert(0, str(p))

import intake  # noqa: E402
import validate_graph  # noqa: E402
import whole_first_check as wfc  # noqa: E402
import graph_gate  # noqa: E402

DEFAULT_TEXT = "墙面挂一辆自行车：壁挂自行车挂架，承重 15kg"
PROFILE_PATH = ROOT / "engine" / "skills" / "spec-infer" / "profiles" / "product-hardware.json"


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def _dump(path: Path, data: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def _load(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8-sig")) if path.is_file() else {}


def spec_view_from_graph(graph: dict[str, Any]) -> dict[str, Any]:
    """把图投影成 spec 视图，供整体先行检查（phase 顺序 + 学科学科）使用。"""
    nodes: list[dict[str, Any]] = []
    rank = {"whole": 1, "layout": 2, "module": 2, "part": 3}
    for m in graph.get("modules") or []:
        nodes.append({
            "id": m["id"], "parent": m.get("parent"), "level": rank.get(m.get("phase"), 2),
            "title": m.get("name") or m["id"], "kind": "module", "intent": "", "spec": {},
            "evidence": [{"kind": "text", "ref": "model.graph.json"}],
            "status": "confirmed", "hypothesis": False, "inference": "none", "confidence": 0.9,
            "depends_on": m.get("depends_on") or [], "acceptance": [], "note": "",
            "phase": m.get("phase") or "whole",
        })
    for d in graph.get("disciplines") or []:
        nodes.append({
            "id": d["id"], "parent": "MOD-whole", "level": 2,
            "title": f"{d.get('category')} · {d.get('metric')}", "kind": "discipline",
            "phase": d.get("phase") or "whole",
            "discipline": {k: d.get(k) for k in ("category", "metric", "value", "unit",
                                                  "threshold", "truth_level")},
            "intent": "", "spec": {}, "evidence": d.get("evidence") or "model.graph.json",
            "status": "confirmed", "hypothesis": False, "inference": "none", "confidence": 0.9,
            "depends_on": ["MOD-whole"], "acceptance": [], "note": "",
        })
    for p in graph.get("parts") or []:
        nodes.append({
            "id": p["id"], "parent": "MOD-parts", "level": 3,
            "title": p.get("name") or p["id"], "kind": "task", "phase": "part", "intent": "",
            "spec": {}, "evidence": p.get("evidence") or "model.graph.json",
            "status": "confirmed", "hypothesis": False, "inference": "none", "confidence": 0.9,
            "depends_on": ["MOD-parts"], "acceptance": [], "note": "",
        })
    return {"nodes": nodes}


def assembly_static_check(graph: dict[str, Any]) -> dict[str, Any]:
    """最小装配静力学：从 joints / fastener_ref / loadcase 实算（闭式解 + 显式假设）。"""
    parts = {p["id"]: p for p in graph.get("parts") or [] if isinstance(p, dict)}
    joints = [j for j in graph.get("joints") or [] if isinstance(j, dict)]
    lcs = [l for l in graph.get("loadcases") or [] if isinstance(l, dict)]
    static = next((l for l in lcs if l.get("type") == "static"), None)
    if static is None:
        return {"schema": "yuheng/assembly_static@1", "pass": False,
                "violations": [{"code": "LOADCASE_STATIC_MISSING", "node_id": "loadcases",
                                "detail": "图中没有 static 工况，无法做装配静力学检查"}]}
    try:
        design_load_n = float((static.get("params") or {}).get("load_n"))
    except (TypeError, ValueError):
        design_load_n = 0.0
    if design_load_n <= 0:
        return {"schema": "yuheng/assembly_static@1", "pass": False,
                "violations": [{"code": "LOADCASE_LOAD_INVALID", "node_id": static.get("id"),
                                "detail": "static 工况缺有效 load_n"}]}
    daf = 2.0  # 动载系数（假设）
    demand_n = round(design_load_n * daf, 1)
    # 304 不锈钢保守许用剪应力：0.4 × Sy(205 MPa) = 82 MPa；M8 膨胀螺栓抗拔 2400 N/颗（假设）
    tau_allow_mpa = 82.0
    anchor_cap_each_n = 2400.0
    checks: list[dict[str, Any]] = []
    violations: list[dict[str, Any]] = []

    for j in joints:
        jid = str(j.get("id"))
        fref = j.get("fastener_ref")
        if not fref:
            continue
        fp = parts.get(fref)
        if fp is None:
            violations.append({"code": "FASTENER_MISSING", "node_id": jid,
                               "detail": f"joint {jid} fastener_ref={fref} 不在 parts 中"})
            continue
        feats = [f for f in (j.get("features") or []) if isinstance(f, dict)]
        sizes = [float(f["size"]) for f in feats if isinstance(f.get("size"), (int, float))]
        # 以 features 中的最小配合尺寸作为紧固件公称直径（保守）
        d_mm = min(sizes) if sizes else 0.0
        if d_mm <= 0:
            violations.append({"code": "JOINT_FEATURE_MISSING", "node_id": jid,
                               "detail": f"joint {jid} 缺尺寸特征，无法算承载"})
            continue
        text = f"{fref} {fp.get('name', '')}".lower()
        jtype = str(j.get("type") or "")
        if jtype == "pin":
            area = math.pi / 4.0 * d_mm * d_mm
            capacity = 2.0 * area * tau_allow_mpa  # 双剪
            formula = f"2 × π/4·d²·τ_allow（d={d_mm} mm，τ_allow=0.4·Sy=82 MPa，双剪）"
            check_name = "转轴销双剪承载力"
        elif "膨胀" in text or "anchor" in text:
            capacity = 2.0 * anchor_cap_each_n
            formula = "2 颗 M8 膨胀螺栓 × 2400 N/颗（抗拔假设）"
            check_name = "墙体锚固抗拔承载力"
        else:
            area = math.pi / 4.0 * d_mm * d_mm
            capacity = area * tau_allow_mpa
            formula = f"π/4·d²·τ_allow（d={d_mm} mm，τ_allow=82 MPa，单剪保守）"
            check_name = "紧固螺栓剪切承载力"
        sf = capacity / demand_n if demand_n > 0 else 0.0
        ok = sf >= 2.0
        rec = {
            "joint_id": jid, "check": check_name, "fastener_ref": fref,
            "node_ids": [jid, fref],
            "formula": formula, "d_mm": d_mm,
            "capacity_n": round(capacity, 1), "demand_n": demand_n,
            "safety_factor": round(sf, 2), "threshold_sf": 2.0, "pass": ok,
            "truth_level": "closed_form",
            "assumptions": [f"设计载荷 {design_load_n} N × 动载系数 {daf} = {demand_n} N",
                            "304 不锈钢 Sy 取 205 MPa，τ_allow=0.4·Sy=82 MPa（材料库假设）",
                            "紧固件公称直径取 joint.features 最小配合尺寸（保守）",
                            "未计预紧/疲劳/振动松动，未实测"],
        }
        checks.append(rec)
        if not ok:
            violations.append({"code": "ASSEMBLY_STATIC_FAIL", "node_id": jid,
                               "detail": f"{jid} {check_name} 安全系数 {sf:.2f} < 2.0"})
    # 墙固件（可能未作为 joint.fastener_ref 出现）：补一条锚固检查，挂在 P-wall-bolt 上
    if not any("锚固" in c["check"] for c in checks):
        anchor_parts = [p for p in graph.get("parts") or []
                        if isinstance(p, dict) and ("膨胀" in str(p.get("name", "")) or
                                                    "anchor" in str(p.get("id", "")).lower())]
        if anchor_parts:
            ap = anchor_parts[0]
            capacity = 2.0 * anchor_cap_each_n
            sf = capacity / demand_n
            ok = sf >= 2.0
            checks.append({
                "joint_id": None, "check": "墙体锚固抗拔承载力", "fastener_ref": ap["id"],
                "node_ids": [ap["id"]],
                "formula": "2 颗 M8 膨胀螺栓 × 2400 N/颗（抗拔假设）",
                "d_mm": 8.0, "capacity_n": round(capacity, 1), "demand_n": demand_n,
                "safety_factor": round(sf, 2), "threshold_sf": 2.0, "pass": ok,
                "truth_level": "closed_form",
                "assumptions": [f"设计载荷 {design_load_n} N × 动载系数 {daf} = {demand_n} N",
                                "墙体为实心混凝土/实心砖；空心砖需另选锚栓（假设）"],
            })
            if not ok:
                violations.append({"code": "ASSEMBLY_STATIC_FAIL", "node_id": ap["id"],
                                   "detail": f"锚固安全系数 {sf:.2f} < 2.0"})
    if not checks:
        violations.append({"code": "NO_JOINT_TO_CHECK", "node_id": "joints",
                           "detail": "图中没有带紧固件的 joint，无法做装配静力学检查"})
    return {
        "schema": "yuheng/assembly_static@1",
        "generated_at": now_iso(),
        "pass": (not violations) and bool(checks),
        "design_load_n": design_load_n,
        "daf": daf,
        "demand_n": demand_n,
        "truth_level": "closed_form",
        "note": "分析初算（闭式解），不是实测；判据为最小安全系数 ≥ 2.0；假设逐条写在 checks[].assumptions。",
        "checks": checks,
        "violations": violations,
    }


def _find_yuheng() -> Path | None:
    for rel in ("yuheng-daemon/target/debug/yuheng.exe",
                "yuheng-daemon/target/release/yuheng.exe"):
        p = ROOT / rel
        if p.is_file():
            return p
    return None


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="PC-12 文字许愿 bike-hook 端到端")
    ap.add_argument("--text", default=DEFAULT_TEXT)
    ap.add_argument("--out", default="output/e2e_bike-hook")
    ap.add_argument("--asset", default="bike-hook")
    ap.add_argument("--no-pack", action="store_true")
    args = ap.parse_args(argv)
    out_dir = (ROOT / args.out) if not Path(args.out).is_absolute() else Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    profile = _load(PROFILE_PATH)

    # 1) 文字许愿 → intake（G0 + assumed + model.graph）
    res = intake.run_to_dir("text", str(out_dir), text=args.text, sku=args.asset)
    graph = res["graph"]
    g0 = res["g0"]

    # 2) 图校验 + 整体先行 + G8/G9/G12/G13 图门禁
    graph_val = validate_graph.validate_graph(graph)
    spec_view = spec_view_from_graph(graph)
    wf = wfc.check_whole_first(spec_view, profile=profile, domain="bracket", graph=graph,
                               graph_is_source=True)
    gates = {}
    for mode in ("g8", "g9", "g12", "g13"):
        gates[mode] = graph_gate.gate_graph(mode, graph, spec=spec_view, profile=profile,
                                            domain="bracket")
    _dump(out_dir / "graph_validation.json", graph_val)
    _dump(out_dir / "whole_first.json", wf)
    _dump(out_dir / "graph_gates.json", gates)

    # 3) 最小装配静力学（从 joints → fastener → 承载）
    static = assembly_static_check(graph)
    _dump(out_dir / "assembly_static.json", static)

    # 4) 5+1 交付包（asset.pack；bike-hook 已具备 deliverables 资产）
    pack_info: dict[str, Any] = {"skipped": bool(args.no_pack), "pass": True, "zips": []}
    if not args.no_pack:
        binp = _find_yuheng()
        if binp is None:
            pack_info = {"skipped": True, "pass": False,
                         "error": "未找到 yuheng-daemon 可执行文件（先 cargo build --locked）"}
        else:
            cp = subprocess.run(
                [str(binp), "--root", str(ROOT), "--json", "tool", "asset.pack",
                 "--asset", args.asset, "--yes"],
                capture_output=True, text=True, encoding="utf-8", timeout=120)
            lines = [ln for ln in (cp.stdout or "").splitlines() if ln.strip().startswith("{")]
            try:
                packed = json.loads(lines[-1]) if lines else {}
            except Exception:
                packed = {}
            zips = []
            for pkg in packed.get("packages") or []:
                zips.append({
                    "package": pkg.get("name"), "zip": pkg.get("zip"),
                    "parts": pkg.get("parts"), "entries": pkg.get("entries"),
                    "sha256": pkg.get("sha256"), "bytes": pkg.get("bytes"),
                    "exists": (ROOT / "deliverables" / args.asset / str(pkg.get("zip"))).is_file(),
                })
            total_zip = Path(str(packed.get("zip") or ""))
            total_exists = (ROOT / total_zip).is_file() if str(total_zip) else False
            pack_info = {
                "skipped": False,
                "pass": (cp.returncode == 0 and len(zips) == 5 and all(z["exists"] for z in zips)
                         and total_exists),
                "zip": packed.get("zip"), "zip_bytes": packed.get("zip_bytes"),
                "zip_sha256": packed.get("zip_sha256"), "entries": packed.get("entries"),
                "zips": zips, "total_zip_exists": total_exists,
                "cost": packed.get("cost"), "bom_check_pass": packed.get("bom_check_pass"),
            }

    all_pass = (bool(graph_val.get("pass")) and bool(wf.get("pass"))
                and all(bool(g.get("pass")) for g in gates.values())
                and bool(static.get("pass")) and bool(pack_info.get("pass")))
    report = {
        "schema": "yuheng/e2e@1",
        "generated_at": now_iso(),
        "entry": "scripts/e2e_bike_hook.py",
        "input_text": args.text,
        "sku": args.asset,
        "pass": all_pass,
        "steps": {
            "intake": {"mode": "text", "category": res.get("category"),
                       "g0_status": g0.get("status"), "assumed_count": g0.get("assumed_count"),
                       "confidence": res.get("confidence")},
            "graph_validation": {"pass": bool(graph_val.get("pass")),
                                 "parts": len(graph.get("parts") or []),
                                 "joints": len(graph.get("joints") or []),
                                 "disciplines": len(graph.get("disciplines") or [])},
            "whole_first": {"pass": bool(wf.get("pass")),
                            "required": wf.get("required_disciplines"),
                            "missing": wf.get("missing_disciplines")},
            "graph_gates": {m: {"pass": bool(g.get("pass")),
                                "violations": len(g.get("violations") or [])}
                            for m, g in gates.items()},
            "assembly_static": {"pass": bool(static.get("pass")),
                                "checks": len(static.get("checks") or []),
                                "violations": static.get("violations")},
            "pack": pack_info,
        },
        "artifacts": sorted(p.name for p in out_dir.iterdir() if p.is_file()),
    }
    _dump(out_dir / "chain_report.json", report)
    # 验证台可见数据（UI bench 由 S5/S6 提供；本文件给验证台/前端读取）
    bench = {
        "schema": "yuheng/validation_bench@1",
        "case": args.asset, "title": "bike-hook · 文字许愿端到端",
        "source_dir": str(out_dir.relative_to(ROOT)).replace("\\", "/"),
        "pass": all_pass,
        "model_graph": str((out_dir / "model.graph.json").relative_to(ROOT)).replace("\\", "/"),
        "zips": pack_info.get("zips") or [],
        "assembly_static": {"pass": bool(static.get("pass")),
                            "checks": len(static.get("checks") or [])},
        "summary": {
            "g0": g0.get("status"), "assumed": g0.get("assumed_count"),
            "whole_first": bool(wf.get("pass")),
            "gates": {m: bool(g.get("pass")) for m, g in gates.items()},
            "pack_zips": len(pack_info.get("zips") or []),
            "cost_total_cny": (pack_info.get("cost") or {}).get("total"),
        },
    }
    _dump(out_dir / "validation_bench.json", bench)
    # 交付目录也放一份 chain_report 便于按资产查找
    _dump(ROOT / "deliverables" / args.asset / "chain_report.json", report)

    print(json.dumps({
        "pass": all_pass,
        "out": str(out_dir),
        "g0": g0.get("status"),
        "whole_first": bool(wf.get("pass")),
        "graph_gates": {m: bool(g.get("pass")) for m, g in gates.items()},
        "assembly_static": bool(static.get("pass")),
        "pack": {"pass": pack_info.get("pass"), "zips": len(pack_info.get("zips") or [])},
        "report": str(out_dir / "chain_report.json"),
    }, ensure_ascii=False, indent=2))
    return 0 if all_pass else 1


if __name__ == "__main__":
    raise SystemExit(main())
