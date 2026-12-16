#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""Model Graph v1 校验器（PC-07）。

只依赖标准库。校验分两层：
1. 结构/枚举：顶层数组、必填字段、枚举值、bbox 形状（与 schemas/model.graph.v1.json 一致）；
2. 跨节点语义：ID 唯一、joint 两端存在、part 归属与 phase 顺序、deliverable_item 覆盖全部 part、
   loadcase/verification 的 target 可解析、C 包必须写原因+替代、多零件装配必须有 joint。

用法：
  python tools/validate_graph.py fixtures/graph/two_plate_stud_pin.model.graph.json
  python tools/validate_graph.py <graph.json> --out work/graph_check.json
  python tools/validate_graph.py <graph.json> --json

退出码：0 = pass；1 = fail；2 = 用法错误。
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any

ID_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_.-]*$")
PHASES = ["whole", "layout", "module", "part"]
PHASE_RANK = {p: i for i, p in enumerate(PHASES)}
TRUTH_LEVELS = {"closed_form", "numerical", "measured"}
DISCIPLINE_CATEGORIES = {
    "aero", "ergo", "thermal", "structural", "stability", "safety", "regulatory",
    "electrical", "manufacturing",
}
PART_ROLES = {"外壳", "结构", "功能", "标准件", "电子件", "其他"}
PART_PROCESSES = {"print", "machined", "plate", "purchased", "pcb"}
JOINT_TYPES = {"bolt", "stud", "pin", "dovetail", "snap", "interference", "adhesive",
               "hinge", "datum", "mounted"}
FIT_KINDS = {"gap", "interference", "sliding"}
LOADCASE_TYPES = {"static", "drop", "vibration", "thermal", "wind", "impact", "other"}
TARGET_KINDS = {"part", "joint", "assembly"}
PACKAGES = {"A_3D打印", "B_采购工程件", "C_其他件", "D_装配教学", "E_PCB"}
ROUTE_PACKAGES = {"A_3D打印", "B_采购工程件", "C_其他件", "E_PCB"}
STATUSES = {"designed", "inferred", "confirmed", "verified", "gap", "removed"}
QUOTE_STATUSES = {"quoted", "listed", "last_paid", "estimated", "unquoted"}

TOP_ARRAYS = ["disciplines", "modules", "parts", "joints", "loadcases",
              "verifications", "deliverable_items"]


def _is_num(x: Any) -> bool:
    return isinstance(x, (int, float)) and not isinstance(x, bool)


def _is_str_list(x: Any) -> bool:
    return isinstance(x, list) and all(isinstance(i, str) for i in x)


def validate_graph(graph: dict[str, Any]) -> dict[str, Any]:
    errors: list[dict[str, Any]] = []
    warnings: list[dict[str, Any]] = []

    def err(code: str, detail: str, node_id: str | None = None, **extra: Any) -> None:
        item = {"code": code, "detail": detail}
        if node_id is not None:
            item["node_id"] = node_id
        item.update(extra)
        errors.append(item)

    def warn(code: str, detail: str, node_id: str | None = None, **extra: Any) -> None:
        item = {"code": code, "detail": detail}
        if node_id is not None:
            item["node_id"] = node_id
        item.update(extra)
        warnings.append(item)

    if not isinstance(graph, dict):
        return {"schema": "yuheng/graph_validation@1", "pass": False,
                "errors": [{"code": "GRAPH_NOT_OBJECT", "detail": "graph 不是 JSON 对象"}],
                "warnings": [], "stats": {}}

    if graph.get("schema_version") != "model.graph@1":
        err("SCHEMA_VERSION_INVALID",
            f"schema_version 必须为 model.graph@1，实际 {graph.get('schema_version')!r}",
            node_id="project")

    project = graph.get("project")
    if not isinstance(project, dict):
        err("PROJECT_MISSING", "缺少 project 对象", node_id="project")
        project = {}
    else:
        for key in ("sku", "name", "units", "version"):
            if not str(project.get(key) or "").strip():
                err("PROJECT_FIELD_MISSING", f"project 缺少必填字段 {key}", node_id="project")

    for key in TOP_ARRAYS:
        if key not in graph:
            err("TOP_FIELD_MISSING", f"缺少顶层数组 {key}", node_id=key)
        elif not isinstance(graph.get(key), list):
            err("TOP_FIELD_TYPE_INVALID", f"{key} 必须是数组", node_id=key)

    disciplines = [d for d in (graph.get("disciplines") or []) if isinstance(d, dict)] \
        if isinstance(graph.get("disciplines"), list) else []
    modules = [m for m in (graph.get("modules") or []) if isinstance(m, dict)] \
        if isinstance(graph.get("modules"), list) else []
    parts = [p for p in (graph.get("parts") or []) if isinstance(p, dict)] \
        if isinstance(graph.get("parts"), list) else []
    joints = [j for j in (graph.get("joints") or []) if isinstance(j, dict)] \
        if isinstance(graph.get("joints"), list) else []
    loadcases = [l for l in (graph.get("loadcases") or []) if isinstance(l, dict)] \
        if isinstance(graph.get("loadcases"), list) else []
    verifications = [v for v in (graph.get("verifications") or []) if isinstance(v, dict)] \
        if isinstance(graph.get("verifications"), list) else []
    deliverables = [d for d in (graph.get("deliverable_items") or []) if isinstance(d, dict)] \
        if isinstance(graph.get("deliverable_items"), list) else []

    # ---------------- ID 唯一性 ----------------
    seen_ids: dict[str, str] = {}

    def collect(kind: str, items: list[dict[str, Any]]) -> set[str]:
        ids: set[str] = set()
        for it in items:
            nid = it.get("id")
            if not isinstance(nid, str) or not nid.strip():
                err("ID_MISSING", f"{kind} 节点缺少 id", node_id=None, kind=kind)
                continue
            if not ID_RE.match(nid):
                err("ID_INVALID", f"{kind} 节点 id 非法：{nid!r}", node_id=nid)
            if nid in seen_ids:
                err("DUPLICATE_ID", f"id {nid} 重复（{kind} 与 {seen_ids[nid]}）", node_id=nid)
            else:
                seen_ids[nid] = kind
            ids.add(nid)
        return ids

    discipline_ids = collect("discipline", disciplines)
    module_ids = collect("module", modules)
    part_ids = collect("part", parts)
    joint_ids = collect("joint", joints)
    loadcase_ids = collect("loadcase", loadcases)
    verification_ids = collect("verification", verifications)
    deliverable_ids = collect("deliverable_item", deliverables)

    def check_status(item: dict[str, Any], nid: str | None) -> None:
        st = item.get("status")
        if st is not None and st not in STATUSES:
            err("STATUS_INVALID", f"status 非法：{st!r}", node_id=nid)

    def check_evidence(item: dict[str, Any], nid: str | None, *, required: bool = False,
                       code: str = "EVIDENCE_MISSING") -> None:
        ev = item.get("evidence")
        ok = bool(ev) and (isinstance(ev, str) and ev.strip() != "" or
                           isinstance(ev, list) and len(ev) > 0)
        if required and not ok:
            err(code, "缺少 evidence（结论不可追溯）", node_id=nid)
        elif not ok and not item.get("hypothesis") and item.get("status") not in ("designed", None):
            warn("EVIDENCE_ABSENT", "节点没有 evidence", node_id=nid)

    # ---------------- discipline ----------------
    if not disciplines:
        err("DISCIPLINE_MISSING", "disciplines 为空：至少需要一条学科评估（L2 整体评估）",
            node_id="disciplines")
    whole_disciplines = 0
    for d in disciplines:
        nid = d.get("id")
        nid_s = nid if isinstance(nid, str) else None
        for key in ("id", "category", "metric", "value", "unit", "threshold",
                    "evidence", "truth_level", "phase"):
            if key not in d:
                err("DISCIPLINE_FIELD_MISSING", f"discipline 缺字段 {key}", node_id=nid_s)
        if d.get("category") not in DISCIPLINE_CATEGORIES:
            err("DISCIPLINE_CATEGORY_INVALID", f"category 非法：{d.get('category')!r}",
                node_id=nid_s)
        if d.get("truth_level") not in TRUTH_LEVELS:
            err("TRUTH_LEVEL_INVALID", f"truth_level 非法：{d.get('truth_level')!r}",
                node_id=nid_s)
        if d.get("phase") not in PHASES:
            err("PHASE_INVALID", f"phase 非法：{d.get('phase')!r}", node_id=nid_s)
        if d.get("phase") == "whole":
            whole_disciplines += 1
        val = d.get("value")
        if val is not None and not _is_num(val):
            err("DISCIPLINE_VALUE_INVALID", f"value 必须是数字或 null，实际 {val!r}",
                node_id=nid_s)
        if val is None and d.get("status") != "gap":
            err("DISCIPLINE_VALUE_MISSING", "value 为空但 status 不是 gap", node_id=nid_s)
        if not str(d.get("metric") or "").strip():
            err("DISCIPLINE_METRIC_MISSING", "metric 为空", node_id=nid_s)
        if d.get("threshold") is None and d.get("status") != "gap":
            err("DISCIPLINE_THRESHOLD_MISSING", "threshold 为空（必须有判据阈值）", node_id=nid_s)
        check_evidence(d, nid_s, required=True, code="DISCIPLINE_EVIDENCE_MISSING")
        check_status(d, nid_s)
    if disciplines and whole_disciplines == 0:
        err("WHOLE_DISCIPLINE_MISSING",
            "没有任何 phase=whole 的学科评估（整体先行要求 L2 整机学科评估先于零件）",
            node_id="disciplines")

    # ---------------- module（含 phase 顺序） ----------------
    mod_by_id = {m.get("id"): m for m in modules if isinstance(m.get("id"), str)}
    for m in modules:
        nid = m.get("id")
        nid_s = nid if isinstance(nid, str) else None
        for key in ("id", "name", "parent", "phase"):
            if key not in m:
                err("MODULE_FIELD_MISSING", f"module 缺字段 {key}", node_id=nid_s)
        if m.get("phase") not in PHASES:
            err("PHASE_INVALID", f"module phase 非法：{m.get('phase')!r}", node_id=nid_s)
        parent = m.get("parent")
        if parent is not None and parent not in module_ids:
            err("MODULE_PARENT_MISSING", f"parent 不存在：{parent!r}", node_id=nid_s)
        deps = m.get("depends_on") or []
        if not isinstance(deps, list):
            err("MODULE_DEPENDS_INVALID", "depends_on 必须是数组", node_id=nid_s)
            deps = []
        for dep in deps:
            if dep not in module_ids:
                err("DEPENDENCY_MISSING", f"depends_on 引用了不存在的 module：{dep!r}",
                    node_id=nid_s)
            elif dep == nid:
                err("DEPENDENCY_SELF", "depends_on 不能指向自己", node_id=nid_s)
        check_status(m, nid_s)

    if modules and not any(m.get("phase") == "whole" for m in modules):
        err("WHOLE_MODULE_MISSING", "没有任何 phase=whole 的顶层模块（L1 整体形态缺失）",
            node_id="modules")

    # 环检测（parent + depends_on）
    def _neighbors(mid: str) -> list[str]:
        out: list[str] = []
        m = mod_by_id.get(mid) or {}
        if isinstance(m.get("parent"), str) and m["parent"] in mod_by_id:
            out.append(m["parent"])
        for dep in (m.get("depends_on") or []):
            if isinstance(dep, str) and dep in mod_by_id:
                out.append(dep)
        return out

    color: dict[str, int] = {}

    def _dfs(mid: str, stack: list[str]) -> None:
        color[mid] = 1
        stack.append(mid)
        for nb in _neighbors(mid):
            if color.get(nb) == 1:
                err("MODULE_CYCLE", f"module 依赖成环：{' → '.join(stack + [nb])}", node_id=mid)
            elif color.get(nb, 0) == 0:
                _dfs(nb, stack)
        stack.pop()
        color[mid] = 2

    for mid in mod_by_id:
        if color.get(mid, 0) == 0:
            _dfs(mid, [])

    # phase 顺序：除 whole 外的模块，其 parent/depends_on 传递闭包必须能到达 whole；
    # 且 layout/module/part 不能依赖更高（更后）阶段的模块（如 layout 依赖 part 视为逆序）。
    def _reachable_phases(mid: str) -> set[str]:
        seen: set[str] = set()
        stack = [mid]
        phases: set[str] = set()
        while stack:
            cur = stack.pop()
            if cur in seen:
                continue
            seen.add(cur)
            m = mod_by_id.get(cur) or {}
            ph = m.get("phase")
            if ph in PHASE_RANK:
                phases.add(ph)
            for nb in _neighbors(cur):
                stack.append(nb)
        return phases

    for m in modules:
        nid = m.get("id")
        if not isinstance(nid, str) or nid not in mod_by_id:
            continue
        ph = m.get("phase")
        if ph in PHASE_RANK and ph != "whole":
            if "whole" not in _reachable_phases(nid):
                err("PHASE_ORDER",
                    f"module {nid}（phase={ph}）没有依赖链回到 phase=whole 的整机模块（顺序违规）",
                    node_id=nid)
        if ph in PHASE_RANK:
            for dep in (m.get("depends_on") or []):
                dm = mod_by_id.get(dep)
                if dm and dm.get("phase") in PHASE_RANK:
                    if PHASE_RANK[dm["phase"]] > PHASE_RANK[ph]:
                        err("PHASE_ORDER",
                            f"module {nid}（{ph}）依赖了更后阶段的 {dep}（{dm['phase']}），顺序倒置",
                            node_id=nid)

    # ---------------- part ----------------
    for p in parts:
        nid = p.get("id")
        nid_s = nid if isinstance(nid, str) else None
        for key in ("id", "name", "role", "process"):
            if key not in p:
                err("PART_FIELD_MISSING", f"part 缺字段 {key}", node_id=nid_s)
        if p.get("role") not in PART_ROLES:
            err("PART_ROLE_INVALID", f"role 非法：{p.get('role')!r}", node_id=nid_s)
        if p.get("process") not in PART_PROCESSES:
            err("PART_PROCESS_INVALID", f"process 非法：{p.get('process')!r}", node_id=nid_s)
        parent = p.get("parent")
        if parent is not None and parent not in module_ids and parent not in part_ids:
            err("PART_PARENT_MISSING", f"parent 不存在（既非 module 也非 part）：{parent!r}",
                node_id=nid_s)
        if "geometry_ref" not in p or p.get("geometry_ref") in (None, "", {}):
            warn("GEOMETRY_REF_MISSING", "part 没有 geometry_ref（GLB/STEP/STL 引用）",
                 node_id=nid_s)
        if "bbox" in p and p.get("bbox") is not None:
            bb = p["bbox"]
            ok_bb = False
            if isinstance(bb, list) and len(bb) == 3 and all(_is_num(x) for x in bb):
                ok_bb = True
            elif isinstance(bb, dict):
                mn, mx = bb.get("min"), bb.get("max")
                ok_bb = (isinstance(mn, list) and len(mn) == 3 and all(_is_num(x) for x in mn)
                         and isinstance(mx, list) and len(mx) == 3 and all(_is_num(x) for x in mx))
            if not ok_bb:
                err("BBOX_INVALID", f"bbox 非法：{bb!r}", node_id=nid_s)
        pp = p.get("interfaces") if "interfaces" in p else None
        if pp:
            if not isinstance(pp, list):
                err("INTERFACES_INVALID", "interfaces 必须是数组", node_id=nid_s)
            else:
                for itf in pp:
                    if isinstance(itf, dict):
                        if not itf.get("id") or not itf.get("type"):
                            err("INTERFACE_FIELD_MISSING", "interface 需要 id 与 type", node_id=nid_s)
        check_status(p, nid_s)

    # ---------------- joint ----------------
    if len(parts) >= 2 and not joints:
        err("JOINT_MISSING",
            f"有 {len(parts)} 个 part 但 joints 为空：装配必须声明连接关系（joint）",
            node_id="joints")
    joint_end_parts: set[str] = set()
    for j in joints:
        nid = j.get("id")
        nid_s = nid if isinstance(nid, str) else None
        for key in ("id", "type", "a", "b", "features"):
            if key not in j:
                err("JOINT_FIELD_MISSING", f"joint 缺字段 {key}", node_id=nid_s)
        if j.get("type") not in JOINT_TYPES:
            err("JOINT_TYPE_INVALID", f"joint type 非法：{j.get('type')!r}", node_id=nid_s)
        for end_key in ("a", "b"):
            end = j.get(end_key)
            if not isinstance(end, dict):
                err("JOINT_ENDPOINT_MALFORMED", f"{end_key} 端必须是对象 {{part, feature}}",
                    node_id=nid_s)
                continue
            pid = end.get("part")
            if pid not in part_ids:
                err("JOINT_ENDPOINT_MISSING", f"{end_key} 端 part 不存在：{pid!r}", node_id=nid_s)
            else:
                joint_end_parts.add(pid)
            if not str(end.get("feature") or "").strip():
                err("JOINT_FEATURE_MISSING", f"{end_key} 端缺 feature", node_id=nid_s)
        if isinstance(j.get("a"), dict) and isinstance(j.get("b"), dict):
            if j["a"].get("part") == j["b"].get("part"):
                err("JOINT_SELF", "joint 两端不能是同一个 part", node_id=nid_s)
        feats = j.get("features")
        if not isinstance(feats, list) or not feats:
            err("JOINT_FEATURES_MISSING", "features 不能为空（至少描述一个连接特征）",
                node_id=nid_s)
        if "fastener_ref" in j and j.get("fastener_ref") is not None:
            if j["fastener_ref"] not in part_ids:
                err("FASTENER_MISSING", f"fastener_ref 指向不存在的 part：{j['fastener_ref']!r}",
                    node_id=nid_s)
        fit = j.get("fit")
        if isinstance(fit, dict) and fit.get("kind") is not None and fit["kind"] not in FIT_KINDS:
            err("JOINT_FIT_INVALID", f"fit.kind 非法：{fit['kind']!r}", node_id=nid_s)
        check_status(j, nid_s)

    if len(parts) >= 2 and joints:
        for p in parts:
            pid = p.get("id")
            if pid in part_ids and pid not in joint_end_parts:
                warn("FLOATING_PART", "part 没有出现在任何 joint 两端（可能悬空）", node_id=pid)

    # ---------------- target 解析（loadcase / verification） ----------------
    def check_target(t: Any, owner_id: str | None, owner_kind: str) -> None:
        if not isinstance(t, dict):
            err("TARGET_MALFORMED", f"{owner_kind} target 必须是对象 {{kind, id}}", node_id=owner_id)
            return
        kind = t.get("kind")
        tid = t.get("id")
        if kind not in TARGET_KINDS:
            err("TARGET_KIND_INVALID", f"target.kind 非法：{kind!r}", node_id=owner_id)
            return
        if kind == "part" and tid not in part_ids:
            err("TARGET_MISSING", f"target 指向不存在的 part：{tid!r}", node_id=owner_id)
        elif kind == "joint" and tid not in joint_ids:
            err("TARGET_MISSING", f"target 指向不存在的 joint：{tid!r}", node_id=owner_id)
        elif kind == "assembly" and tid not in (None, "", "assembly", project.get("sku")):
            # assembly 允许用 null / "assembly" / 项目 sku；其它值给 warning 不拦
            warn("TARGET_ASSEMBLY_ID", f"assembly target id 使用非约定值 {tid!r}", node_id=owner_id)

    for lc in loadcases:
        nid = lc.get("id")
        nid_s = nid if isinstance(nid, str) else None
        for key in ("id", "type", "params", "target"):
            if key not in lc:
                err("LOADCASE_FIELD_MISSING", f"loadcase 缺字段 {key}", node_id=nid_s)
        if lc.get("type") not in LOADCASE_TYPES:
            err("LOADCASE_TYPE_INVALID", f"loadcase type 非法：{lc.get('type')!r}", node_id=nid_s)
        if not isinstance(lc.get("params"), dict):
            err("LOADCASE_PARAMS_INVALID", "params 必须是对象", node_id=nid_s)
        check_target(lc.get("target"), nid_s, "loadcase")
        check_status(lc, nid_s)

    for v in verifications:
        nid = v.get("id")
        nid_s = nid if isinstance(nid, str) else None
        for key in ("id", "target", "kind", "result", "criteria", "pass",
                    "truth_level", "assumptions"):
            if key not in v:
                err("VERIFICATION_FIELD_MISSING", f"verification 缺字段 {key}", node_id=nid_s)
        check_target(v.get("target"), nid_s, "verification")
        if v.get("truth_level") not in TRUTH_LEVELS:
            err("TRUTH_LEVEL_INVALID", f"truth_level 非法：{v.get('truth_level')!r}", node_id=nid_s)
        if not isinstance(v.get("assumptions"), list):
            err("ASSUMPTIONS_INVALID", "assumptions 必须是数组", node_id=nid_s)
        if not str(v.get("criteria") or "").strip():
            err("CRITERIA_MISSING", "criteria 不能为空", node_id=nid_s)
        if not isinstance(v.get("pass"), bool):
            err("VERIFICATION_PASS_INVALID", "pass 必须是布尔值", node_id=nid_s)
        check_status(v, nid_s)

    # ---------------- deliverable_item：覆盖与 C 包原因 ----------------
    route_by_part: dict[str, list[str]] = {}
    for d in deliverables:
        nid = d.get("id")
        nid_s = nid if isinstance(nid, str) else None
        for key in ("id", "ref", "package"):
            if key not in d:
                err("DELIVERABLE_FIELD_MISSING", f"deliverable_item 缺字段 {key}", node_id=nid_s)
        ref = d.get("ref")
        pkg = d.get("package")
        if pkg not in PACKAGES:
            err("DELIVERABLE_PACKAGE_INVALID", f"package 非法：{pkg!r}", node_id=nid_s)
        if ref not in part_ids and ref not in joint_ids:
            err("DELIVERABLE_REF_MISSING", f"ref 指向不存在的节点：{ref!r}", node_id=nid_s)
        if ref in part_ids and pkg in ROUTE_PACKAGES:
            route_by_part.setdefault(ref, []).append(pkg)
        if pkg == "C_其他件" and ref in part_ids:
            if not str(d.get("reason") or "").strip():
                err("C_REASON_MISSING", "C 包必须写「不能打印/不建议机加」的 reason", node_id=nid_s)
            if not str(d.get("alternative") or "").strip():
                err("C_ALTERNATIVE_MISSING", "C 包必须写替代方案 alternative", node_id=nid_s)
        check_status(d, nid_s)

    for p in parts:
        pid = p.get("id")
        if pid not in part_ids:
            continue
        routes = route_by_part.get(pid) or []
        if not routes:
            err("UNROUTED_PART", "part 没有归属到 A/B/C/E 任一交付包（deliverable_item 覆盖缺失）",
                node_id=pid)
        elif len(routes) > 1:
            warn("DUPLICATE_ROUTE", f"part 被路由到多个包：{routes}", node_id=pid)

    # ---------------- bom_lines（PC-45 预留校验） ----------------
    bom_lines = graph.get("bom_lines")
    if isinstance(bom_lines, list):
        for idx, bl in enumerate(bom_lines):
            if not isinstance(bl, dict):
                err("BOM_LINE_MALFORMED", f"bom_lines[{idx}] 不是对象")
                continue
            bref = bl.get("ref") or f"bom_lines[{idx}]"
            for key in ("ref", "qty", "quote_status", "price_source", "price_updated_at"):
                if key not in bl or (key in ("ref", "price_source") and not str(bl.get(key) or "").strip()) \
                        or (key == "price_updated_at" and bl.get(key) in (None, "")
                            and bl.get("quote_status") != "unquoted"):
                    err("BOM_LINE_FIELD_MISSING", f"bom_line 缺字段 {key}", node_id=str(bref))
            qs = bl.get("quote_status")
            if qs not in QUOTE_STATUSES:
                err("BOM_LINE_QUOTE_STATUS_INVALID", f"quote_status 非法：{qs!r}", node_id=str(bref))
            if qs == "quoted" and bl.get("unit_price") is None:
                err("BOM_LINE_QUOTED_PRICE_MISSING", "quote_status=quoted 必须有 unit_price",
                    node_id=str(bref))
            if qs == "quoted" and not str(bl.get("supplier") or "").strip():
                err("BOM_LINE_QUOTED_SUPPLIER_MISSING", "quote_status=quoted 必须有 supplier",
                    node_id=str(bref))
            if qs == "estimated" and any(w in str(bl.get("price_source") or "")
                                         for w in ("已询价", "正式报价", "供应商报价")):
                err("BOM_LINE_ESTIMATED_MISLABELED",
                    "estimated 行的 price_source 不得写成已询价/正式报价", node_id=str(bref))

    stats = {
        "disciplines": len(disciplines),
        "whole_disciplines": whole_disciplines,
        "modules": len(modules),
        "parts": len(parts),
        "joints": len(joints),
        "loadcases": len(loadcases),
        "verifications": len(verifications),
        "deliverable_items": len(deliverables),
        "bom_lines": len(bom_lines) if isinstance(bom_lines, list) else 0,
        "errors": len(errors),
        "warnings": len(warnings),
    }
    return {
        "schema": "yuheng/graph_validation@1",
        "pass": not errors,
        "errors": errors,
        "warnings": warnings,
        "stats": stats,
    }


def validate_file(path: str | Path) -> dict[str, Any]:
    p = Path(path)
    if not p.is_file():
        return {"schema": "yuheng/graph_validation@1", "pass": False,
                "errors": [{"code": "FILE_NOT_FOUND", "detail": f"文件不存在：{p}"}],
                "warnings": [], "stats": {}}
    try:
        with p.open("r", encoding="utf-8-sig") as fh:
            graph = json.load(fh)
    except Exception as exc:
        return {"schema": "yuheng/graph_validation@1", "pass": False,
                "errors": [{"code": "JSON_PARSE_ERROR", "detail": str(exc)}],
                "warnings": [], "stats": {}}
    result = validate_graph(graph)
    result["graph"] = str(p)
    return result


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="Model Graph v1 校验器（PC-07）")
    ap.add_argument("graph", help="model.graph.json 路径")
    ap.add_argument("--out", default="", help="把校验结果写到 JSON 文件")
    ap.add_argument("--json", action="store_true", help="打印完整 JSON 结果")
    args = ap.parse_args(argv)

    result = validate_file(args.graph)
    if args.out:
        out = Path(args.out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    if args.json:
        print(json.dumps(result, ensure_ascii=False, indent=2))
    else:
        print(json.dumps({
            "graph": result.get("graph"),
            "pass": result["pass"],
            "stats": result.get("stats"),
            "errors": result.get("errors", [])[:12],
            "warnings": result.get("warnings", [])[:8],
        }, ensure_ascii=False, indent=2))
    return 0 if result.get("pass") else 1


if __name__ == "__main__":
    raise SystemExit(main())
