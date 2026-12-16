"""渲染文档：PLAN（方案全文）与 CHANGE（变更方案）。文档永远是 spec 的投影，禁止手改。"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import (children_index, load_json, node_map, path_of, sha256_file,
                      utf8_stdout)

STATUS_BADGE = {"confirmed": "已确认", "inferred": "推断", "gap": "缺口", "removed": "已删除"}


def fmt(value) -> str:
    if value is None or value == "" or value == [] or value == {}:
        return "—"
    if isinstance(value, (dict, list)):
        return json.dumps(value, ensure_ascii=False, separators=(",", ":"))
    return str(value)


def cell(text) -> str:
    return fmt(text).replace("|", "\\|").replace("\n", " ")


def evidence_line(entries) -> str:
    if not entries:
        return "—"
    parts = []
    for e in entries:
        label = e.get("ref") or e.get("path") or ""
        extra = []
        if e.get("t"):
            extra.append(e["t"])
        if e.get("note"):
            extra.append(e["note"])
        parts.append(f"{label}（{'，'.join(extra)}）" if extra else label)
    return "；".join(parts)


def render_plan(spec: dict) -> str:
    nodes = [n for n in spec.get("nodes") or [] if n.get("status") != "removed"]
    nm = node_map(spec)
    idx = children_index(spec)
    product = spec.get("product") or {}
    acceptance = {a.get("id"): a for a in spec.get("acceptance") or []}
    meta = spec.get("meta") or {}
    frozen = meta.get("frozen") or {}
    stats = {
        "confirmed": len([n for n in nodes if n.get("status") == "confirmed"]),
        "inferred": len([n for n in nodes if n.get("status") == "inferred"]),
        "gap": len([n for n in nodes if n.get("status") == "gap"]),
    }
    evidence_src = meta.get("evidence_path") or "—"
    evidence_hash = (meta.get("evidence_sha256") or "")[:12] or "—"

    out = [f"# {product.get('name') or '未命名产品'} 实现方案（{spec.get('spec_version')}）", ""]
    out += ["| 项 | 值 |", "|---|---|",
            f"| 版本 | {spec.get('spec_version')}（{'已冻结 ' + frozen.get('at', '') if frozen else '未冻结'}）|",
            f"| profile | {spec.get('profile')} |",
            f"| 证据源 | {cell(evidence_src)} |",
            f"| 证据指纹 | `{evidence_hash}` |",
            f"| 结构 | {len(nodes)} 节点 · 已确认 {stats['confirmed']} · 推断 {stats['inferred']} · 缺口 {stats['gap']} |",
            f"| 验收项 | {len(acceptance)} |",
            f"| 冲突 | {len(spec.get('conflicts') or [])} |",
            ""]

    out += ["## 1. 产品定义", ""]
    out.append(f"- 目标：{fmt(product.get('goal'))}")
    users = product.get("users") or []
    out.append(f"- 用户：{'、'.join(users) if users else '—'}")
    if product.get("scope"):
        out.append(f"- 范围：{fmt(product.get('scope'))}")
    out.append("")

    out += ["## 2. 结构拆解", ""]

    def emit_node(node: dict, depth: int) -> None:
        level = max(3, min(5, depth + 2))
        badge = STATUS_BADGE.get(node.get("status"), node.get("status"))
        out.append(f"{'#' * level} {node.get('id')} {node.get('title')}  ·  {badge}  ·  置信度 {node.get('confidence')}")
        out.append("")
        out.append(f"- 意图：{fmt(node.get('intent'))}")
        if node.get("phase"):
            out.append(f"- 阶段：{node.get('phase')}")
        disc = node.get("discipline") if isinstance(node.get("discipline"), dict) else None
        if disc or node.get("kind") == "discipline":
            d = disc or node
            out.append(f"- 学科评估：category={fmt(d.get('category'))} · metric={fmt(d.get('metric'))} · "
                       f"value={fmt(d.get('value'))} {fmt(d.get('unit'))} · threshold={fmt(d.get('threshold'))} · "
                       f"truth_level={fmt(d.get('truth_level'))}")
        out.append(f"- 证据：{evidence_line(node.get('evidence'))}")
        out.append(f"- 依赖：{'、'.join(node.get('depends_on') or []) or '—'}")
        acc = node.get("acceptance") or []
        if acc:
            rendered = []
            for aid in acc:
                item = acceptance.get(aid) or {}
                rendered.append(f"{aid} {item.get('criterion', '')}".strip())
            out.append(f"- 验收：{'；'.join(rendered)}")
        else:
            out.append("- 验收：—")
        if node.get("hypothesis"):
            out.append(f"- 推断依据：{fmt(node.get('inference'))}（hypothesis=true）")
        spec_body = node.get("spec") or {}
        steps = spec_body.get("steps") or []
        if steps:
            out.append(f"- 实现步骤：{' → '.join(str(s) for s in steps)}")
        if node.get("note"):
            out.append(f"- 说明：{fmt(node.get('note'))}")
        out.append("")

    def walk(node: dict, depth: int) -> None:
        emit_node(node, depth)
        for child in sorted(idx.get(node.get("id"), []), key=lambda n: n.get("id", "")):
            walk(child, depth + 1)

    # 显式 phase（整体先行 PC-08）：PLAN 按 whole → layout → module → part 输出，不按树顺序
    explicit_phases = any(n.get("phase") for n in nodes)
    if explicit_phases:
        phase_order = [
            ("whole", "L1 整体形态 / 整体评估（whole）"),
            ("layout", "L3 总布局（layout）"),
            ("module", "L4 模块（module）"),
            ("part", "L5 零件（part）"),
        ]
        out += ["### 2.0 整体先行顺序（whole → layout → module → part）", "",
                "> 顺序固定：L1 整体形态 → L2 学科评估（phase=whole）→ L3 总布局 → L4 模块 → L5 零件；",
                "> 每个 phase=part 节点的依赖链必须经过 whole/layout；无整机评估不得先出零件。", ""]
        seen_ids: set = set()
        for ph, label in phase_order:
            grp = sorted(
                [n for n in nodes
                 if ((n.get("phase") or ("whole" if (n.get("kind") == "discipline"
                                                       or isinstance(n.get("discipline"), dict)) else None)) == ph)],
                key=lambda n: (n.get("level") or 0, n.get("id") or ""))
            if not grp:
                continue
            out.append(f"### 阶段 {label}（{len(grp)} 节点）")
            out.append("")
            for node in grp:
                seen_ids.add(node.get("id"))
                emit_node(node, 1)
        rest = [n for n in nodes if n.get("id") not in seen_ids]
        if rest:
            out += ["### 阶段 未标 phase（需补 phase，按原树顺序展示）", ""]
            for node in sorted(rest, key=lambda n: n.get("id") or ""):
                emit_node(node, 1)
    else:
        roots = [n for n in nodes if not n.get("parent")]
        for root in sorted(roots, key=lambda n: n.get("id", "")):
            walk(root, 1)
        if not roots:
            out.append("_（无根节点）_")
            out.append("")

    out += ["## 3. 验收清单", ""]
    if acceptance:
        out += ["| ID | 节点 | 判据 | 方式 |", "|---|---|---|---|"]
        for aid in sorted(acceptance):
            item = acceptance[aid]
            out.append(f"| {aid} | {item.get('node') or '—'} | {cell(item.get('criterion'))} | {fmt(item.get('verify'))} |")
    else:
        out.append("_（无验收项）_")
    out.append("")

    out += ["## 4. 冲突与缺口", ""]
    conflicts = spec.get("conflicts") or []
    if conflicts:
        for c in conflicts:
            state = {"pending": "待判定", "resolved": "已判定"}.get(c.get("resolution"), c.get("resolution"))
            out.append(f"- {c.get('id')}（{state}）：{fmt(c.get('note'))}"
                       f"{' → ' + fmt(c.get('decision')) if c.get('decision') else ''}")
    else:
        out.append("- 无")
    gaps = [n for n in nodes if n.get("status") == "gap"]
    if gaps:
        out.append("")
        out.append("未解决缺口：")
        for n in sorted(gaps, key=lambda x: x.get("id", "")):
            out.append(f"- {n.get('id')} {n.get('title')}：{fmt(n.get('note')) or '缺少证据，需补查'}")
    out.append("")

    out += ["## 5. 版本谱系", ""]
    parents = meta.get("parents") or []
    chain = " → ".join(parents + [spec.get("spec_version")]) if parents else (spec.get("spec_version") or "—")
    out.append(f"- 版本链：{chain}")
    if meta.get("cr"):
        out.append(f"- 来源变更：{meta.get('cr')}")
    out += ["", "---", "", "_本文档由 spec 渲染生成，请勿手改；改方案请改 spec 或提 CR。_", ""]
    return "\n".join(out)


def render_change(cr: dict, diff: dict, impact: dict, spec: dict) -> str:
    nm = node_map(spec)
    summary = diff.get("summary") or {}
    source = cr.get("source") or {}
    out = [f"# 变更方案 {cr.get('cr_id')}：{cr.get('requested') or '未命名变更'}", ""]
    out += ["| 项 | 值 |", "|---|---|",
            f"| 变更编号 | {cr.get('cr_id')} |",
            f"| 版本 | {diff.get('from')} → {diff.get('to')} |",
            f"| 来源 | {source.get('kind') or '—'} · {source.get('ref') or '—'} |",
            f"| 改动 | 修改 {summary.get('modified', 0)} · 新增 {summary.get('added', 0)} · 删除 {summary.get('removed', 0)} |",
            f"| 验收变动 | +{summary.get('acceptance_added', 0)} / -{summary.get('acceptance_removed', 0)} / ~{summary.get('acceptance_modified', 0)} |",
            f"| 影响 | 直接 {impact.get('counts', {}).get('direct', 0)} · 传递 {impact.get('counts', {}).get('transitive', 0)} · 回归 {impact.get('counts', {}).get('regression', 0)} |",
            ""]

    out += ["## 1. 变更摘要", ""]
    out.append(f"- 请求：{fmt(cr.get('requested'))}")
    if cr.get("reason"):
        out.append(f"- 原因：{fmt(cr.get('reason'))}")
    estimate = cr.get("affected_estimate") or []
    if estimate:
        out.append(f"- 预估影响：{'、'.join(estimate)}")
    out.append(f"- 实际改动节点：{len(diff.get('changed_ids') or [])} 个")
    out.append("")

    out += ["## 2. 逐条变更", ""]
    nodes = diff.get("nodes") or {}
    for item in nodes.get("modified") or []:
        node = nm.get(item["id"]) or {}
        out.append(f"### {item['id']} {item.get('title') or node.get('title')}（修改）")
        out.append("")
        out += ["| 字段 | 变更前 | 变更后 |", "|---|---|---|"]
        for field, change in item.get("fields", {}).items():
            out.append(f"| {field} | {cell(change.get('before'))} | {cell(change.get('after'))} |")
        out.append("")
    for nid in nodes.get("added") or []:
        node = nm.get(nid) or {}
        out.append(f"### {nid} {node.get('title')}（新增）")
        out.append("")
        out.append(f"- 意图：{fmt(node.get('intent'))}")
        out.append(f"- 证据：{evidence_line(node.get('evidence'))}")
        out.append("")
    for nid in nodes.get("removed") or []:
        out.append(f"### {nid}（删除，编号保留不复用）")
        out.append("")

    out += ["## 3. 影响面", ""]
    nmap = {n.get("id"): n for n in spec.get("nodes") or []}
    for label, key in (("直接下游", "direct"), ("传递下游", "transitive")):
        ids = impact.get(key) or []
        out.append(f"### {label}")
        out.append("")
        if ids:
            for nid in ids:
                node = nmap.get(nid) or {}
                out.append(f"- {nid} {node.get('title') or ''}".rstrip())
        else:
            out.append("- 无")
        out.append("")

    out += ["## 4. 回归验收", ""]
    regression = impact.get("acceptance_regression") or []
    if regression:
        out += ["| 验收项 | 节点 | 判据 | 方式 | 原因 |", "|---|---|---|---|---|"]
        for item in regression:
            out.append(f"| {item.get('id')} | {item.get('node')} | {cell(item.get('criterion'))} | "
                       f"{fmt(item.get('verify'))} | {item.get('reason')} |")
    else:
        out.append("- 无（本次改动没有可回归的验收项，需人工确认）")
    out.append("")

    out += ["## 5. 风险与未决", ""]
    risks = list(impact.get("risks") or [])
    uncovered = impact.get("uncovered") or []
    for nid in uncovered:
        risks.append(f"{nid}: 改动节点缺少验收项，改完无法验证")
    if risks:
        for risk in risks:
            out.append(f"- {risk}")
    else:
        out.append("- 无")
    out += ["", "---", "", "_本文档由 diff 与影响面渲染生成，请勿手改。_", ""]
    return "\n".join(out)


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="渲染 PLAN / CHANGE 文档")
    ap.add_argument("--spec", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--change", default="", help="CR 路径；给了就渲染变更方案")
    ap.add_argument("--diff", default="")
    ap.add_argument("--impact", default="")
    args = ap.parse_args()

    spec = load_json(args.spec)
    if args.change:
        if not args.diff or not args.impact:
            print(json.dumps({"pass": False, "error": "渲染变更方案需要 --diff 与 --impact"}, ensure_ascii=False))
            return 2
        text = render_change(load_json(args.change), load_json(args.diff), load_json(args.impact), spec)
    else:
        text = render_plan(spec)

    os.makedirs(os.path.dirname(os.path.abspath(args.out)) or ".", exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        f.write(text)

    print(json.dumps({"pass": True, "out": os.path.abspath(args.out),
                      "chars": len(text), "sha256": sha256_file(args.out)[:12]}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())