"""影响面分析：由 diff 的改动集合推导直接/传递下游与需回归的验收项。"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import (dependents_of, load_json, node_map, now_iso, save_json,
                      utf8_stdout)


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="影响面分析")
    ap.add_argument("--spec", required=True, help="变更前版本（基线）")
    ap.add_argument("--head", default="", help="变更后 spec；缺省用基线自身拓扑")
    ap.add_argument("--diff", required=True)
    ap.add_argument("--out")
    args = ap.parse_args()

    base = load_json(args.spec)
    head = load_json(args.head) if args.head else base
    diff = load_json(args.diff)

    changed = list(diff.get("changed_ids") or [])
    head_ids = set(node_map(head))
    base_ids = set(node_map(base))

    changed_in_head = [c for c in changed if c in head_ids]
    changed_only_base = [c for c in changed if c not in head_ids]

    direct_h, trans_h = dependents_of(head, changed_in_head)
    direct_b, trans_b = dependents_of(base, changed_only_base)

    direct = sorted((direct_h | direct_b) - set(changed))
    transitive = sorted((trans_h | trans_b) - set(direct) - set(changed))
    impacted = sorted(set(changed) | set(direct) | set(transitive))

    nm = node_map(head)
    acceptance = {a.get("id"): a for a in head.get("acceptance") or []}
    regression = []
    for aid in sorted(acceptance):
        item = acceptance[aid]
        owner = item.get("node")
        if owner in changed:
            reason = "改动节点自身"
        elif owner in direct:
            reason = "直接下游"
        elif owner in transitive:
            reason = "传递下游"
        else:
            continue
        regression.append({
            "id": aid,
            "node": owner,
            "criterion": item.get("criterion"),
            "verify": item.get("verify"),
            "reason": reason,
        })

    uncovered = [nid for nid in changed if nid in nm and not (nm[nid].get("acceptance") or [])]
    risks = []
    for nid in changed:
        node = nm.get(nid)
        if not node:
            continue
        if (node.get("confidence") or 0) < 0.5:
            risks.append(f"{nid}: 改动依据置信度偏低（{node.get('confidence')}）")
        if node.get("hypothesis") is True and node.get("status") != "inferred":
            risks.append(f"{nid}: 仍标记为假设，改动后需要补齐证据或降级为 inferred")

    report = {
        "impact_version": "1.0",
        "created_at": now_iso(),
        "from": diff.get("from"),
        "to": diff.get("to"),
        "changed": changed,
        "direct": direct,
        "transitive": transitive,
        "impacted": impacted,
        "acceptance_regression": regression,
        "uncovered": uncovered,
        "risks": risks,
        "counts": {
            "changed": len(changed),
            "direct": len(direct),
            "transitive": len(transitive),
            "regression": len(regression),
            "uncovered": len(uncovered),
        },
    }
    if args.out:
        save_json(args.out, report)

    print(json.dumps({"pass": True, "counts": report["counts"],
                      "out": os.path.abspath(args.out) if args.out else None}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())