"""结构化 diff：按 ID 对齐两个 spec，输出字段级 added / removed / modified。"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import load_json, now_iso, save_json, utf8_stdout

IGNORE_NODE_KEYS: set = set()


def canon(value) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def diff_node(before: dict, after: dict) -> dict:
    fields = {}
    for key in sorted(set(before) | set(after)):
        if key in IGNORE_NODE_KEYS:
            continue
        old, new = before.get(key), after.get(key)
        if canon(old) != canon(new):
            fields[key] = {"before": old, "after": new}
    return fields


def diff_acceptance(base: dict, head: dict) -> dict:
    b = {a.get("id"): a for a in base.get("acceptance") or []}
    h = {a.get("id"): a for a in head.get("acceptance") or []}
    added = [aid for aid in h if aid not in b]
    removed = [aid for aid in b if aid not in h]
    modified = []
    for aid in h:
        if aid in b and canon(b[aid]) != canon(h[aid]):
            modified.append({"id": aid, "fields": diff_node(b[aid], h[aid])})
    return {"added": added, "removed": removed, "modified": modified}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="两个 spec 的结构化 diff")
    ap.add_argument("--base", required=True)
    ap.add_argument("--head", required=True)
    ap.add_argument("--out")
    args = ap.parse_args()

    base, head = load_json(args.base), load_json(args.head)
    bn = {n.get("id"): n for n in base.get("nodes") or [] if n.get("id")}
    hn = {n.get("id"): n for n in head.get("nodes") or [] if n.get("id")}

    added = [nid for nid in hn if nid not in bn]
    removed = [nid for nid in bn if nid not in hn]
    modified = []
    for nid, node in hn.items():
        if nid in bn:
            fields = diff_node(bn[nid], node)
            if fields:
                modified.append({"id": nid, "title": node.get("title"), "fields": fields})

    product_fields = diff_node(base.get("product") or {}, head.get("product") or {})
    acc = diff_acceptance(base, head)
    changed = sorted(set(added) | set(removed) | {m["id"] for m in modified})

    report = {
        "diff_version": "1.0",
        "created_at": now_iso(),
        "from": base.get("spec_version"),
        "to": head.get("spec_version"),
        "summary": {
            "added": len(added),
            "removed": len(removed),
            "modified": len(modified),
            "acceptance_added": len(acc["added"]),
            "acceptance_removed": len(acc["removed"]),
            "acceptance_modified": len(acc["modified"]),
            "product_changed": len(product_fields),
        },
        "changed_ids": changed,
        "nodes": {"added": added, "removed": removed, "modified": modified},
        "acceptance": acc,
        "product": {"changed_fields": product_fields},
    }

    if args.out:
        save_json(args.out, report)

    print(json.dumps({"pass": True, "changed": len(changed), "summary": report["summary"],
                      "out": os.path.abspath(args.out) if args.out else None}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())