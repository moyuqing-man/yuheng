#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""影响面增量重算（PC-37）。

依赖图来自 config/chain_deps.json（inputs: 上游节点）。规则：
1. 快照：记录每个节点 outputs 文件的 sha256（--snapshot / --apply 后更新）；
2. 检测变化：显式 --changed spec,pcb 或自动对比快照（outputs 任一文件 hash 变化即视为该节点变化）；
3. 反向可达：从变化节点沿「上游→下游」边求闭包 = impacted/stale；给出 recompute_order（拓扑序）
   与每条影响的原因链路；未受影响节点列 unaffected（走缓存，不重算）；
4. 无变化 → cached=true、recompute_order=[]，直接返回缓存；
5. 输出 impact.json（可被 UI 读取提示改动影响面）。

用法：
  python chain/impact.py --root . --run work/gauss --spec spec/gauss --package output/gauss-full \
      --asset gauss --snapshot
  python chain/impact.py --root . --run work/gauss --spec spec/gauss --package output/gauss-full \
      --asset gauss --changed spec --out work/gauss/impact.json
  python chain/impact.py --root . ...   # 不带 --changed：自动对比快照，无变化即 cached
"""
from __future__ import annotations

import argparse
import hashlib
import json
import sys
from collections import defaultdict, deque
from datetime import datetime
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_DEPS = ROOT / "config" / "chain_deps.json"


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def _load(path: Path, default: Any = None) -> Any:
    if not path or not path.is_file():
        return default
    try:
        with path.open("r", encoding="utf-8-sig") as fh:
            return json.load(fh)
    except Exception:
        return default


def _dump(path: Path, data: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def _sha_file(path: Path) -> str:
    if not path.exists():
        return "MISSING"
    if path.is_file():
        h = hashlib.sha256()
        with path.open("rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 16), b""):
                h.update(chunk)
        return h.hexdigest()
    # 目录：对文件名+大小做摘要
    items = sorted(p.relative_to(path).as_posix() + ":" + str(p.stat().st_size)
                   for p in path.rglob("*") if p.is_file())
    return hashlib.sha256("\n".join(items).encode("utf-8")).hexdigest()


def _expand(template: str, root: Path, tokens: dict[str, str]) -> Path:
    s = template
    for k, v in tokens.items():
        s = s.replace("{" + k + "}", v)
    p = Path(s)
    return p if p.is_absolute() else (root / p)


def _hashes(node: dict[str, Any], root: Path, tokens: dict[str, str]) -> dict[str, str]:
    out = {}
    for tmpl in node.get("outputs") or []:
        p = _expand(tmpl, root, tokens)
        try:
            rel = p.resolve().relative_to(root.resolve()).as_posix()
        except Exception:
            rel = p.as_posix()
        out[rel] = _sha_file(p)
    return out


def _topo(nodes: dict[str, dict[str, Any]], subset: set[str]) -> list[str]:
    indeg = {n: 0 for n in subset}
    adj: dict[str, list[str]] = defaultdict(list)
    for n in subset:
        for inp in nodes[n].get("inputs") or []:
            if inp in subset:
                adj[inp].append(n)
                indeg[n] += 1
    q = deque(sorted(n for n, d in indeg.items() if d == 0))
    order = []
    while q:
        cur = q.popleft()
        order.append(cur)
        for nxt in sorted(adj.get(cur, [])):
            indeg[nxt] -= 1
            if indeg[nxt] == 0:
                q.append(nxt)
    if len(order) < len(subset):
        # 有环时按 id 补齐（不阻塞）
        order += sorted(subset - set(order))
    return order


def compute_impact(deps: dict[str, Any], *, root: Path, tokens: dict[str, str],
                   changed: list[str] | None = None, state_path: Path | None = None,
                   read_state: bool = True) -> dict[str, Any]:
    nodes = {n["id"]: n for n in deps.get("nodes") or [] if isinstance(n, dict) and n.get("id")}
    prev = _load(state_path, {}) if (state_path and read_state) else {}
    prev_nodes = (prev or {}).get("nodes") or {}
    cur_hashes = {nid: _hashes(n, root, tokens) for nid, n in nodes.items()}

    if changed is not None and len(changed) > 0:
        changed_set = set(changed)
    elif changed is not None and len(changed) == 0:
        # 显式空列表 = 强制视为无变化（缓存命中）
        changed_set = set()
    else:
        changed_set = set()
        if prev_nodes:
            for nid in nodes:
                if cur_hashes[nid] != (prev_nodes.get(nid) or {}).get("hashes"):
                    changed_set.add(nid)

    unknown = sorted(c for c in changed_set if c not in nodes)
    changed_set = {c for c in changed_set if c in nodes}

    # 反向依赖：上游 → 下游
    rev: dict[str, list[str]] = defaultdict(list)
    for nid, n in nodes.items():
        for inp in n.get("inputs") or []:
            if inp in nodes:
                rev[inp].append(nid)

    if changed_set:
        visited: set[str] = set(changed_set)
        origin: dict[str, str] = {c: c for c in changed_set}
        q = deque(sorted(changed_set))
        while q:
            cur = q.popleft()
            for nxt in sorted(rev.get(cur, [])):
                if nxt not in visited:
                    visited.add(nxt)
                    origin[nxt] = origin[cur]
                    q.append(nxt)
        impacted = sorted(visited - changed_set)
        stale = sorted(visited)
        order = _topo(nodes, visited)
        detail = []
        for nid in order:
            if nid in changed_set:
                detail.append({"node": nid, "label": nodes[nid].get("label", nid),
                               "role": "changed", "because": "输入发生变化",
                               "cmd": nodes[nid].get("cmd", "")})
            else:
                detail.append({"node": nid, "label": nodes[nid].get("label", nid),
                               "role": "impacted",
                               "because": f"由 {origin.get(nid, '?')} 传导（反向依赖可达）",
                               "cmd": nodes[nid].get("cmd", "")})
        unaffected = sorted(set(nodes) - visited)
        result = {
            "schema": "yuheng/impact@1",
            "generated_at": now_iso(),
            "cached": False,
            "changed": sorted(changed_set),
            "unknown_changed": unknown,
            "impacted": impacted,
            "stale": stale,
            "recompute_order": order,
            "impacted_detail": detail,
            "unaffected": unaffected,
            "unaffected_policy": "cached：未受影响节点直接复用上次产物，不重算",
            "impact_count": len(impacted),
        }
    else:
        result = {
            "schema": "yuheng/impact@1",
            "generated_at": now_iso(),
            "cached": True,
            "changed": [],
            "unknown_changed": unknown,
            "impacted": [],
            "stale": [],
            "recompute_order": [],
            "impacted_detail": [],
            "unaffected": sorted(nodes),
            "unaffected_policy": "cached：无输入变化，全部复用上次产物，不重算",
            "impact_count": 0,
        }
    result["graph_nodes"] = len(nodes)
    result["hashes_now"] = cur_hashes
    return result


def make_snapshot(deps: dict[str, Any], *, root: Path, tokens: dict[str, str]) -> dict[str, Any]:
    nodes = {n["id"]: n for n in deps.get("nodes") or [] if isinstance(n, dict) and n.get("id")}
    return {
        "schema": "yuheng/impact_state@1",
        "saved_at": now_iso(),
        "tokens": tokens,
        "nodes": {nid: {"label": n.get("label", nid), "hashes": _hashes(n, root, tokens)}
                  for nid, n in nodes.items()},
    }


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="影响面增量重算（PC-37）")
    ap.add_argument("--root", default=str(ROOT))
    ap.add_argument("--deps", default=str(DEFAULT_DEPS))
    ap.add_argument("--run", default="")
    ap.add_argument("--spec", default="")
    ap.add_argument("--package", default="")
    ap.add_argument("--asset", default="")
    ap.add_argument("--changed", default=None,
                    help="逗号分隔的变化节点（如 spec,pcb）；不给则自动对比快照；给空串表示强制无变化")
    ap.add_argument("--snapshot", action="store_true", help="保存当前 outputs 哈希快照并退出")
    ap.add_argument("--apply", action="store_true", help="应用变化：保存新快照（重算后状态）")
    ap.add_argument("--state", default="")
    ap.add_argument("--out", default="")
    args = ap.parse_args(argv)

    root = Path(args.root)
    if not root.is_absolute():
        root = (ROOT / root).resolve() if not root.exists() else root.resolve()
    deps = _load(Path(args.deps) if Path(args.deps).is_absolute() else (root / args.deps), {}) or {}
    if not deps.get("nodes"):
        ap.error(f"依赖图无效/为空：{args.deps}")
    tokens = {
        "run": args.run.replace("\\", "/"),
        "spec": args.spec.replace("\\", "/"),
        "package": args.package.replace("\\", "/"),
        "asset": args.asset,
    }
    state_path = Path(args.state) if args.state else (
        (root / args.run / "impact_state.json") if args.run else (root / ".impact_state.json")
    )
    if not state_path.is_absolute():
        state_path = (root / state_path) if not state_path.exists() else state_path.resolve()
    out_path = Path(args.out) if args.out else (
        (root / args.run / "impact.json") if args.run else (root / "impact.json")
    )
    if not out_path.is_absolute():
        out_path = root / out_path

    if args.snapshot or args.apply:
        snap = make_snapshot(deps, root=root, tokens=tokens)
        _dump(state_path, snap)
        msg = {"snapshot": str(state_path), "nodes": len(snap["nodes"]),
               "saved_at": snap["saved_at"]}
        if args.snapshot and not args.apply:
            print(json.dumps(msg, ensure_ascii=False, indent=2))
            return 0

    changed = None
    if args.changed is not None:
        changed = [x.strip() for x in args.changed.split(",") if x.strip()]
    result = compute_impact(deps, root=root, tokens=tokens, changed=changed,
                            state_path=state_path, read_state=True)
    _dump(out_path, result)
    if args.apply:
        _dump(state_path, make_snapshot(deps, root=root, tokens=tokens))
    print(json.dumps({
        "cached": result["cached"],
        "changed": result["changed"],
        "impacted": result["impacted"],
        "recompute_order": result["recompute_order"],
        "unaffected": result["unaffected"],
        "impact_count": result["impact_count"],
        "out": str(out_path),
        "state": str(state_path),
    }, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
