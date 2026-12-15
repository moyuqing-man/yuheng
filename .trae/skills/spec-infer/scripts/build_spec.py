"""按 profile 骨架 + 证据生成 spec 草稿（只搭结构，不编语义）。

产出的草稿必然过不了门禁：所有节点标 `gap`，叶子缺验收项。
语义由 AI 填充后再跑 schema_check。
"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import (SCHEMA_VERSION, ensure_dir, load_json, load_profile, now_iso,
                      save_json, sha256_file, utf8_stdout)


def make_node(nid: str, parent: str | None, level: int, title: str, intent: str,
              kind: str = "module") -> dict:
    return {
        "id": nid,
        "parent": parent,
        "level": level,
        "title": title,
        "kind": kind,
        "intent": intent,
        "spec": {"inputs": [], "outputs": [], "steps": []},
        "evidence": [],
        "status": "gap",
        "hypothesis": True,
        "inference": "none",
        "confidence": 0.25,
        "depends_on": [],
        "acceptance": [],
        "note": "骨架占位，待按证据填充",
    }


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="生成 spec 草稿骨架")
    ap.add_argument("--evidence", required=True)
    ap.add_argument("--profile", default="web-app")
    ap.add_argument("--name", required=True)
    ap.add_argument("--goal", default="")
    ap.add_argument("--users", default="")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    profile = load_profile(args.profile)
    if not profile:
        print(json.dumps({"pass": False, "error": f"找不到 profile：{args.profile}"}, ensure_ascii=False))
        return 2

    evidence = load_json(args.evidence)
    nodes: list = []

    for module in profile.get("modules") or []:
        root = make_node(module["id"], None, 1, module["title"], module.get("intent", ""))
        nodes.append(root)
        for i, child in enumerate(module.get("children") or [], 1):
            cid = child.get("id") or f'{module["id"].split("-")[0]}-{module["id"].split("-")[1]}{i:02d}'
            nodes.append(make_node(cid, module["id"], 2, child["title"], child.get("intent", "")))

    clips = evidence.get("clips") or []
    if clips:
        nodes.append(make_node("REQ-00", None, 1, "需求条目", "由文字描述切分出的候选需求",
                               kind="requirement"))
        for i, clip in enumerate(clips, 1):
            node = make_node(f"REQ-{i:02d}", "REQ-00", 2, f"需求候选 {i}", clip.get("text", ""),
                             kind="requirement")
            node.update({
                "evidence": [{"kind": "text", "ref": clip.get("ref"), "note": "文字描述原文"}],
                "status": "inferred",
                "confidence": 0.5,
            })
            nodes.append(node)

    spec = {
        "schema_version": SCHEMA_VERSION,
        "spec_version": "v0-draft",
        "profile": profile.get("profile", args.profile),
        "product": {
            "name": args.name,
            "goal": args.goal,
            "users": [u.strip() for u in args.users.split(",") if u.strip()],
        },
        "nodes": nodes,
        "acceptance": [],
        "conflicts": [],
        "gaps": [n["id"] for n in nodes if n.get("status") == "gap"],
        "meta": {
            "created_at": now_iso(),
            "evidence_path": os.path.abspath(args.evidence),
            "evidence_sha256": sha256_file(args.evidence),
            "parents": [],
            "cr": None,
            "note": "骨架草稿：语义未填充，不得提交版本库",
        },
    }
    ensure_dir(os.path.dirname(os.path.abspath(args.out)) or ".")
    save_json(args.out, spec)
    print(json.dumps({
        "pass": True,
        "out": args.out,
        "nodes": len(nodes),
        "next": "按 evidence 填 evidence/intent/acceptance，把 gap 收紧成 inferred/confirmed，然后跑 schema_check",
    }, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())