#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""门禁读 Model Graph 的统一入口（PC-09）。

G8/G9/G12/G13 共用：
  python chain/graph_gate.py --mode g8 --graph work/gauss/model.graph.json \
      --spec spec/gauss/spec.v1.json --domain coilgun --out work/gauss/graph_gate_g8.json

规则（与 tools/validate_graph.py 一致并叠加门禁专项）：
- 所有 violation 带 node_id（能定位到具体节点/part/joint/discipline/verification）；
- g8：整图结构 + 整体先行（whole_first_check，含 graph.disciplines）；
- g9：非标件（结构/外壳/功能）必须有 geometry_ref/material/bbox/process；非标准件必须出现在 joint 两端；
- g12：交付路由覆盖所有 part（UNROUTED_PART）、C 包原因+替代（由 validator 判）；
- g13：整图完整复核（全部规则）。
旧数据迁移路径：调用方在 graph 不存在时不调用本脚本（按 legacy 跳过），或由 chain_graph_build 迁移生成。
"""
from __future__ import annotations

import argparse
import json
import sys
from datetime import datetime
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
for p in (str(HERE), str(ROOT / "tools")):
    if p not in sys.path:
        sys.path.insert(0, p)
import validate_graph  # noqa: E402
import whole_first_check as wfc  # noqa: E402

DEFAULT_PROFILE = ROOT / "engine" / "skills" / "spec-infer" / "profiles" / "product-hardware.json"


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def load_json(path: Path | None) -> dict[str, Any]:
    if not path or not path.is_file():
        return {}
    try:
        with path.open("r", encoding="utf-8-sig") as fh:
            data = json.load(fh)
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}


def gate_graph(mode: str, graph: dict[str, Any], *, spec: dict[str, Any] | None = None,
               profile: dict[str, Any] | None = None, domain: str | None = None) -> dict[str, Any]:
    mode = (mode or "").lower()
    errors: list[dict[str, Any]] = []
    seen: set[tuple[str, str]] = set()

    def add(code: str, detail: str, node_id: str | None = None) -> None:
        key = (str(code), str(node_id))
        if key in seen:
            return
        seen.add(key)
        item: dict[str, Any] = {"code": code, "detail": detail}
        if node_id is not None:
            item["node_id"] = node_id
        errors.append(item)

    if not isinstance(graph, dict) or not graph:
        add("GRAPH_MISSING", "model.graph.json 不存在或无法解析", "graph")
        return {"schema": "yuheng/graph_gate@1", "mode": mode, "pass": False,
                "checked_at": now_iso(), "graph": "", "violations": errors,
                "warnings": [], "stats": {}}

    v = validate_graph.validate_graph(graph)
    for e in v.get("errors") or []:
        add(str(e.get("code")), str(e.get("detail")), e.get("node_id"))

    if mode == "g8" and spec is not None:
        wf = wfc.check_whole_first(spec, profile=profile or load_json(DEFAULT_PROFILE),
                                   domain=domain, graph=graph, graph_is_source=True)
        for e in wf.get("violations") or []:
            add(str(e.get("code")), str(e.get("detail")), e.get("node_id"))

    parts = [p for p in (graph.get("parts") or []) if isinstance(p, dict)]
    joints = [j for j in (graph.get("joints") or []) if isinstance(j, dict)]
    endpoints: set[str] = set()
    for j in joints:
        for k in ("a", "b"):
            end = j.get(k) if isinstance(j.get(k), dict) else {}
            if isinstance(end.get("part"), str):
                endpoints.add(end["part"])

    if mode in ("g9", "g13"):
        for p in parts:
            pid = str(p.get("id") or "part")
            if p.get("role") in ("结构", "外壳", "功能"):
                missing = []
                if not p.get("geometry_ref"):
                    missing.append("geometry_ref")
                if not str(p.get("material") or "").strip():
                    missing.append("material")
                if p.get("process") not in ("print", "machined", "plate", "purchased", "pcb"):
                    missing.append("process")
                if p.get("role") in ("结构", "外壳") and not p.get("bbox"):
                    missing.append("bbox")
                if missing:
                    add("GRAPH_PART_INCOMPLETE",
                        f"part {pid} 缺工程信息：{'、'.join(missing)}", pid)
        if len(parts) >= 2:
            for p in parts:
                pid = str(p.get("id") or "part")
                if p.get("role") not in ("标准件", "电子件") and pid not in endpoints:
                    add("JOINT_ORPHAN_PART",
                        f"非标件 {pid} 没有出现在任何 joint 两端（缺连接声明/接头被删）", pid)

    if mode == "g12":
        # 交付路由：validator 已判 UNROUTED_PART / C_REASON_MISSING；这里补一条汇总性检查
        route_refs = {d.get("ref") for d in (graph.get("deliverable_items") or [])
                      if isinstance(d, dict) and d.get("package") in ("A_3D打印", "B_采购工程件", "C_其他件", "E_PCB")}
        for p in parts:
            pid = str(p.get("id") or "part")
            if pid not in route_refs:
                add("UNROUTED_PART", f"part {pid} 没有归属 A/B/C/E 交付包", pid)

    stats = dict(v.get("stats") or {})
    stats["gate_errors"] = len(errors)
    return {
        "schema": "yuheng/graph_gate@1",
        "mode": mode,
        "pass": not errors,
        "checked_at": now_iso(),
        "migrated": bool((graph.get("meta") or {}).get("migrated")),
        "violations": errors,
        "warnings": v.get("warnings") or [],
        "stats": stats,
    }


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="门禁读 Model Graph（PC-09）")
    ap.add_argument("--mode", required=True, choices=["g8", "g9", "g12", "g13"])
    ap.add_argument("--graph", required=True)
    ap.add_argument("--spec", default="")
    ap.add_argument("--profile", default=str(DEFAULT_PROFILE))
    ap.add_argument("--domain", default="")
    ap.add_argument("--out", default="")
    args = ap.parse_args(argv)

    def _abs(p: str) -> Path:
        if not p:
            return Path("")
        path = Path(p)
        return path if path.is_absolute() else (ROOT / path if not path.exists() else path.resolve())

    graph = load_json(_abs(args.graph))
    spec = load_json(_abs(args.spec)) if args.spec else None
    profile = load_json(_abs(args.profile)) if args.profile else None
    result = gate_graph(args.mode, graph, spec=spec, profile=profile, domain=args.domain or None)
    result["graph"] = str(args.graph)
    if args.out:
        out = _abs(args.out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({
        "mode": result["mode"], "pass": result["pass"], "migrated": result.get("migrated"),
        "stats": result.get("stats"), "violations": result["violations"][:10],
        "out": args.out or None,
    }, ensure_ascii=False, indent=2))
    return 0 if result["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
