#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""G8 硬门禁：「整体先行」顺序与必做学科检查（PC-08）。

规则（L1 整体形态 → L2 学科评估 → L3 总布局 → L4 模块 → L5 零件 → L6 工艺）：
1. 必须存在 phase=whole 的整机节点（L1/L2）与 phase=layout 的总布局节点（L3）；
2. 必做学科（按品类 domain 查 profiles/product-hardware.json 的 whole_first.required_disciplines）：
   每个学科都要有「指标 metric + 阈值 threshold + 证据 evidence + truth_level」；
3. 每个 phase=part 节点的依赖链（parent + depends_on）必须经过 whole/layout；
   不允许 layout 依赖 part 的倒序；
4. 兼容旧 spec（从未写过 phase/discipline 字段）：自动迁移——按层级推 phase
   （level1=whole / level2=layout / level>=3=part），学科覆盖按关键词+验收/证据推断，
   结果标记 migrated=true。显式写了 phase/discipline 的 spec 按显式规则严格判定。

用法：
  python chain/whole_first_check.py --spec spec/gauss/spec.v1.json \
      --profile engine/skills/spec-infer/profiles/product-hardware.json \
      --domain coilgun --out work/gauss/whole_first_check.json
退出码：0 pass / 1 fail。
"""
from __future__ import annotations

import argparse
import json
import sys
from datetime import datetime
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_PROFILE = ROOT / "engine" / "skills" / "spec-infer" / "profiles" / "product-hardware.json"
PHASES = ["whole", "layout", "module", "part"]
PHASE_RANK = {p: i for i, p in enumerate(PHASES)}
DISCIPLINE_CATEGORIES = ["aero", "ergo", "thermal", "structural", "stability", "safety",
                         "regulatory", "electrical", "manufacturing"]
TRUTH_LEVELS = {"closed_form", "numerical", "measured"}

# 旧 spec 兼容：按关键词推断学科覆盖（仅 migrated=true 时使用）
KEYWORDS = {
    "structural": ["结构", "强度", "安全系数", "刚度", "承载", "弯曲", "应力", "safety_factor",
                   "stress", "静力", "有限元", "fea"],
    "thermal": ["热", "温度", "温升", "散热", "thermal", "冷却"],
    "ergo": ["人机", "握持", "手感", "操作", "舒适", "ergo", "握把", "重量分配", "携带"],
    "aero": ["气动", "升力", "阻力", "风阻", "旋翼", "桨", "aero", "推重比", "悬停"],
    "stability": ["稳定", "模态", "频率", "屈曲", "stability", "振动", "共振"],
    "safety": ["安全", "互锁", "防护", "泄放", "绝缘", "保护", "跌落", "失控", "低电", "过流",
               "短路", "safety"],
    "regulatory": ["合规", "认证", "法规", "CE", "FCC", "UN38.3", "regulatory", "认定"],
    "electrical": ["电气", "电源", "纹波", "PCB", "电压", "电流", "electrical", "静电"],
    "manufacturing": ["工艺", "制造", "DFM", "打印", "公差", "manufacturing", "模具", "装配"],
}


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


def required_disciplines(profile: dict[str, Any], domain: str | None) -> list[str]:
    wf = profile.get("whole_first") if isinstance(profile.get("whole_first"), dict) else {}
    req_map = wf.get("required_disciplines") if isinstance(wf.get("required_disciplines"), dict) else {}
    key = (domain or "").strip().lower()
    if key and isinstance(req_map.get(key), list):
        return [str(x) for x in req_map[key]]
    if isinstance(req_map.get("default"), list):
        return [str(x) for x in req_map["default"]]
    return ["structural"]


def _node_text(n: dict[str, Any]) -> str:
    parts = [str(n.get(k) or "") for k in ("title", "intent", "note")]
    parts.extend(str(x) for x in (n.get("acceptance") or []))
    disc = n.get("discipline") if isinstance(n.get("discipline"), dict) else {}
    parts.append(str(disc.get("metric") or ""))
    return " ".join(parts).lower()


def _has_evidence(n: dict[str, Any]) -> bool:
    ev = n.get("evidence")
    return bool(ev) and (isinstance(ev, list) and len(ev) > 0 or isinstance(ev, str) and ev.strip())


def check_whole_first(
    spec: dict[str, Any],
    *,
    profile: dict[str, Any] | None = None,
    domain: str | None = None,
    graph: dict[str, Any] | None = None,
    required_override: list[str] | None = None,
    graph_is_source: bool = False,
) -> dict[str, Any]:
    profile = profile or load_json(DEFAULT_PROFILE)
    violations: list[dict[str, Any]] = []
    warnings: list[dict[str, Any]] = []

    def viol(code: str, detail: str, node_id: str | None = None) -> None:
        item = {"code": code, "detail": detail}
        if node_id is not None:
            item["node_id"] = node_id
        violations.append(item)

    nodes = [n for n in (spec.get("nodes") or [])
             if isinstance(n, dict) and n.get("status") != "removed" and n.get("id")]
    by_id = {str(n["id"]): n for n in nodes}

    explicit_any = any(
        ("phase" in n) or (n.get("kind") == "discipline") or isinstance(n.get("discipline"), dict)
        for n in nodes
    )
    migrated = not explicit_any

    # ---------------- phase 推断 ----------------
    phases: dict[str, str | None] = {}
    for n in nodes:
        nid = str(n["id"])
        ph = n.get("phase")
        if ph in PHASES:
            phases[nid] = ph
        elif (n.get("kind") == "discipline") or isinstance(n.get("discipline"), dict):
            phases[nid] = "whole"
        elif migrated:
            lvl = int(n.get("level") or 1)
            phases[nid] = "whole" if lvl <= 1 else ("layout" if lvl == 2 else "part")
        else:
            phases[nid] = None

    if not nodes:
        viol("WHOLE_NODES_EMPTY", "spec.nodes 为空，无法判定整体先行", "spec")

    # ---------------- L1 whole / L3 layout 存在性 ----------------
    whole_nodes = [nid for nid, ph in phases.items() if ph == "whole"]
    layout_nodes = [nid for nid, ph in phases.items() if ph == "layout"]
    if nodes and not whole_nodes:
        viol("WHOLE_MISSING", "缺少 phase=whole 的 L1 整机形态节点（必须先做整机定义/整体评估）", "spec")
    if nodes and not layout_nodes:
        viol("WHOLE_LAYOUT_MISSING", "缺少 phase=layout 的 L3 总布局节点（整体→布局先于零件）", "spec")

    # ---------------- 顺序：part 依赖链必须经过 whole/layout ----------------
    def reachable(nid: str) -> set[str]:
        seen: set[str] = set()
        stack = [nid]
        out: set[str] = set()
        while stack:
            cur = stack.pop()
            node = by_id.get(cur) or {}
            nbs = []
            if isinstance(node.get("parent"), str):
                nbs.append(node["parent"])
            for dep in (node.get("depends_on") or []):
                if isinstance(dep, str):
                    nbs.append(dep)
            for nb in nbs:
                if nb in by_id and nb not in seen:
                    seen.add(nb)
                    if phases.get(nb) in PHASES:
                        out.add(phases[nb])
                    stack.append(nb)
        return out

    part_nodes = [nid for nid, ph in phases.items() if ph == "part"]
    bad_parts: list[str] = []
    for nid in part_nodes:
        anc = reachable(nid)
        if not ({"whole", "layout"} & anc):
            bad_parts.append(nid)
            viol("WHOLE_ORDER_VIOLATION",
                 f"part 节点 {nid} 的依赖链没有经过 phase=whole/layout（缺 L1 整体 / L3 总布局前置）",
                 nid)
    for n in nodes:
        ph = phases.get(str(n["id"]))
        if not ph:
            continue
        for dep in (n.get("depends_on") or []):
            dph = phases.get(str(dep))
            if dph in PHASE_RANK and PHASE_RANK[dph] > PHASE_RANK[ph]:
                viol("WHOLE_ORDER_REVERSED",
                     f"{n['id']}（{ph}）依赖了更后阶段的 {dep}（{dph}），顺序倒置", str(n["id"]))

    # ---------------- 学科评估覆盖 ----------------
    req = list(required_override) if required_override is not None else required_disciplines(profile, domain)
    covered: dict[str, dict[str, Any]] = {}
    disc_items: list[dict[str, Any]] = []

    # (a) spec 显式 discipline 节点（graph_is_source=True 时以 graph.disciplines 为唯一来源）
    all_explicit: dict[str, dict[str, Any]] = {}
    for n in ([] if graph_is_source else nodes):
        disc = n.get("discipline") if isinstance(n.get("discipline"), dict) else None
        if n.get("kind") != "discipline" and disc is None:
            continue
        d = disc or n
        nid = str(n["id"])
        cat = d.get("category") or n.get("category")
        metric = d.get("metric") or n.get("metric")
        threshold = d.get("threshold") if "threshold" in d else n.get("threshold")
        truth = d.get("truth_level") or n.get("truth_level")
        evidence = d.get("evidence") or n.get("evidence")
        phase = phases.get(nid) or n.get("phase")
        missing = []
        if cat not in DISCIPLINE_CATEGORIES:
            missing.append(f"category非法({cat!r})")
        if not str(metric or "").strip():
            missing.append("缺 metric")
        if threshold is None:
            missing.append("缺 threshold")
        if not evidence:
            missing.append("缺 evidence")
        if truth not in TRUTH_LEVELS:
            missing.append(f"truth_level非法({truth!r})")
        if phase not in ("whole", "layout"):
            missing.append(f"phase必须为whole/layout(实际{phase!r})")
        item = {"category": cat, "node_id": nid, "source": "spec_explicit",
                "metric": metric, "threshold": threshold, "truth_level": truth,
                "ok": not missing, "missing": missing}
        disc_items.append(item)
        if missing:
            viol("WHOLE_DISCIPLINE_INCOMPLETE",
                 f"学科评估节点 {nid} 不完整：{'、'.join(missing)}", nid)
        elif cat in DISCIPLINE_CATEGORIES:
            all_explicit[cat] = item

    # (b) model.graph.json 的 disciplines（PC-09 起门禁可改读图）
    for d in ((graph or {}).get("disciplines") or []):
        if not isinstance(d, dict):
            continue
        nid = str(d.get("id") or "graph:discipline")
        cat = d.get("category")
        phase = d.get("phase")
        missing = []
        if cat not in DISCIPLINE_CATEGORIES:
            missing.append(f"category非法({cat!r})")
        if not str(d.get("metric") or "").strip():
            missing.append("缺 metric")
        if d.get("threshold") is None and d.get("status") != "gap":
            missing.append("缺 threshold")
        if not d.get("evidence"):
            missing.append("缺 evidence")
        if d.get("truth_level") not in TRUTH_LEVELS:
            missing.append(f"truth_level非法({d.get('truth_level')!r})")
        if phase not in ("whole", "layout"):
            missing.append(f"phase必须为whole/layout(实际{phase!r})")
        item = {"category": cat, "node_id": nid, "source": "model_graph",
                "metric": d.get("metric"), "threshold": d.get("threshold"),
                "truth_level": d.get("truth_level"), "ok": not missing, "missing": missing}
        disc_items.append(item)
        if missing:
            viol("WHOLE_DISCIPLINE_INCOMPLETE",
                 f"图中学科节点 {nid} 不完整：{'、'.join(missing)}", nid)
        elif cat in DISCIPLINE_CATEGORIES:
            all_explicit[cat] = item

    # (c) 旧 spec 兼容：关键词 + 验收/证据 推断（graph_is_source 时不启用，避免掩盖图中被删的学科）
    legacy_hits: dict[str, str] = {}
    if migrated and not graph_is_source:
        candidates = [n for n in nodes if (n.get("acceptance") or _has_evidence(n))]
        for cat in DISCIPLINE_CATEGORIES:
            words = KEYWORDS.get(cat) or []
            for n in candidates:
                text = _node_text(n)
                if any(w.lower() in text for w in words):
                    legacy_hits[cat] = str(n["id"])
                    break

    coverage: list[dict[str, Any]] = []
    missing_disc: list[str] = []
    for cat in req:
        if cat in all_explicit:
            item = dict(all_explicit[cat])
            item.update({"required": True, "status": "explicit"})
            coverage.append(item)
        elif migrated and cat in legacy_hits:
            coverage.append({
                "category": cat, "required": True, "status": "legacy_keyword",
                "node_id": legacy_hits[cat], "ok": True,
                "note": "旧 spec 没有显式 discipline 节点：按关键词+验收/证据迁移识别",
            })
        else:
            missing_disc.append(cat)
            coverage.append({"category": cat, "required": True, "status": "missing",
                             "node_id": f"discipline:{cat}", "ok": False})
            viol("WHOLE_DISCIPLINE_MISSING",
                 f"缺少必做学科评估 {cat}：需要「指标 metric + 阈值 threshold + 证据 evidence + truth_level」"
                 f"（domain={domain or 'default'}）",
                 f"discipline:{cat}")

    # ---------------- 汇总 ----------------
    phase_counts = {ph: sum(1 for x in phases.values() if x == ph) for ph in PHASES}
    result = {
        "schema": "yuheng/whole_first@1",
        "checked_at": now_iso(),
        "domain": domain or "",
        "required_disciplines": req,
        "migrated": migrated,
        "pass": not violations,
        "missing_disciplines": missing_disc,
        "phases": phase_counts,
        "order": {
            "whole_nodes": whole_nodes[:20],
            "layout_nodes": layout_nodes[:20],
            "part_nodes": len(part_nodes),
            "part_without_chain": bad_parts,
        },
        "disciplines": coverage,
        "discipline_nodes": disc_items,
        "violations": violations,
        "warnings": warnings,
        "stats": {
            "nodes": len(nodes),
            "required": len(req),
            "covered": len(req) - len(missing_disc),
            "migrated": migrated,
            "violations": len(violations),
        },
    }
    return result


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="G8 整体先行门禁（PC-08）")
    ap.add_argument("--spec", required=True, help="spec.json（当前版本）")
    ap.add_argument("--profile", default=str(DEFAULT_PROFILE),
                    help="产品 profile（含 whole_first.required_disciplines）")
    ap.add_argument("--domain", default="", help="品类 domain，如 handheld / coilgun / bracket / vehicle")
    ap.add_argument("--graph", default="", help="可选 model.graph.json（PC-09 改读图）")
    ap.add_argument("--graph-is-source", action="store_true",
                    help="学科覆盖只认 model.graph.json（门禁读图模式：图中删掉学科必 fail）")
    ap.add_argument("--required", default="", help="逗号分隔，覆盖必做学科清单（测试用）")
    ap.add_argument("--out", default="")
    args = ap.parse_args(argv)

    def _abs(p: str) -> Path:
        if not p:
            return Path("")
        path = Path(p)
        return path if path.is_absolute() else (ROOT / path if not path.exists() else path.resolve())

    spec = load_json(_abs(args.spec))
    if not spec:
        result = {"schema": "yuheng/whole_first@1", "pass": False, "checked_at": now_iso(),
                  "violations": [{"code": "SPEC_UNREADABLE", "node_id": "spec",
                                  "detail": f"读不到 spec：{args.spec}"}],
                  "required_disciplines": [], "missing_disciplines": [], "stats": {}}
    else:
        profile = load_json(_abs(args.profile)) if args.profile else load_json(DEFAULT_PROFILE)
        graph = load_json(_abs(args.graph)) if args.graph else None
        req_override = ([x.strip() for x in args.required.split(",") if x.strip()]
                        if args.required else None)
        result = check_whole_first(spec, profile=profile, domain=args.domain or None,
                                   graph=graph, required_override=req_override,
                                   graph_is_source=bool(args.graph_is_source and graph))
    if args.out:
        out = _abs(args.out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({
        "pass": result.get("pass"),
        "domain": result.get("domain"),
        "migrated": result.get("migrated"),
        "required": result.get("required_disciplines"),
        "missing": result.get("missing_disciplines"),
        "stats": result.get("stats"),
        "violations": (result.get("violations") or [])[:8],
        "out": args.out or None,
    }, ensure_ascii=False, indent=2))
    return 0 if result.get("pass") else 1


if __name__ == "__main__":
    raise SystemExit(main())
