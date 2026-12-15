"""交付门禁：六类检查全过才允许打包。任何一项失败都给出阻断原因。"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import (dependents_of, load_json, load_profile, node_map, now_iso,
                      save_json, utf8_stdout, validate_spec, verify_lock)


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="spec-infer 交付门禁")
    ap.add_argument("--repo", default="spec")
    ap.add_argument("--tag", required=True)
    ap.add_argument("--diff", required=True)
    ap.add_argument("--impact", required=True)
    ap.add_argument("--cr", required=True)
    ap.add_argument("--run", default="", help="run 目录，用于校验证据文件")
    ap.add_argument("--profile", default="")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    checks = []

    def add(name: str, ok: bool, detail, blocking: bool = True):
        checks.append({"name": name, "pass": bool(ok), "blocking": blocking, "detail": detail})

    # 1. 版本锁
    lock = verify_lock(args.repo)
    add("lock_integrity", lock["pass"], {"checked": lock.get("checked"), "errors": lock.get("errors")})

    spec_path = os.path.join(args.repo, f"spec.{args.tag}.json")
    if not os.path.exists(spec_path):
        add("version_exists", False, f"缺少 {spec_path}")
        report = {"pass": False, "checked_at": now_iso(), "tag": args.tag, "checks": checks,
                  "blockers": [c["name"] for c in checks if not c["pass"]]}
        save_json(args.out, report)
        print(json.dumps(report, ensure_ascii=False))
        return 1

    spec = load_json(spec_path)
    diff = load_json(args.diff)
    impact = load_json(args.impact)
    cr = load_json(args.cr)
    profile = load_profile(args.profile) if args.profile else None

    # 2. schema
    result = validate_spec(spec, profile=profile, run_dir=args.run or None)
    add("schema", result["pass"], {"errors": result["errors"][:10], "stats": result["stats"]})

    # 3. diff 与版本谱系对齐
    base_tag = diff.get("from")
    base_path = os.path.join(args.repo, f"spec.{base_tag}.json") if base_tag else ""
    lineage_ok = bool(base_tag) and os.path.exists(base_path) and diff.get("to") == args.tag
    add("diff_lineage", lineage_ok,
        {"diff_from": base_tag, "diff_to": diff.get("to"), "expect_to": args.tag,
         "base_exists": os.path.exists(base_path) if base_path else False})

    # 4. 影响面与 diff 一致
    changed = list(diff.get("changed_ids") or [])
    reported_changed = list(impact.get("changed") or [])
    same_set = set(changed) == set(reported_changed)
    add("impact_matches_diff", same_set,
        {"diff_changed": len(changed), "impact_changed": len(reported_changed),
         "missing": sorted(set(changed) - set(reported_changed)),
         "extra": sorted(set(reported_changed) - set(changed))})

    # 5. 影响面覆盖全部下游（独立重算，防止 impact.json 过期）
    if lineage_ok:
        base = load_json(base_path)
        head_ids = set(node_map(spec))
        in_head = [c for c in changed if c in head_ids]
        out_base = [c for c in changed if c not in head_ids]
        direct_h, trans_h = dependents_of(spec, in_head)
        direct_b, trans_b = dependents_of(base, out_base)
        expected = (direct_h | trans_h | direct_b | trans_b) - set(changed)
        reported = set(impact.get("direct") or []) | set(impact.get("transitive") or [])
        missing = sorted(expected - reported)
        add("impact_coverage", not missing,
            {"expected_downstream": len(expected), "reported": len(reported), "missing": missing[:10]})
    else:
        add("impact_coverage", False, "基线版本缺失，无法重算影响面")

    # 6. 改动节点必须可验证
    nm = node_map(spec)
    no_acc = [nid for nid in changed if nid in nm and nm[nid].get("status") != "removed"
              and not (nm[nid].get("acceptance") or [])]
    add("changed_has_acceptance", not no_acc, {"without_acceptance": no_acc})

    # 7. CR 有来源
    source = cr.get("source") or {}
    cr_ok = bool(cr.get("cr_id")) and bool(source.get("kind")) and bool(source.get("ref")) \
        and bool(cr.get("requested")) and cr.get("base") == base_tag
    add("cr_traceable", cr_ok,
        {"cr_id": cr.get("cr_id"), "source": source, "base": cr.get("base"), "expect_base": base_tag})

    # 8. 图完整（独立复查一次，便于定位）
    problems = []
    seen = set()
    for n in spec.get("nodes") or []:
        nid = n.get("id")
        if nid in seen:
            problems.append(f"{nid}: id 重复")
        seen.add(nid)
        parent = n.get("parent")
        if parent and parent not in nm:
            problems.append(f"{nid}: parent {parent} 缺失")
        for dep in n.get("depends_on") or []:
            if dep not in nm:
                problems.append(f"{nid}: 依赖 {dep} 缺失")
    add("graph_integrity", not problems, {"problems": problems[:10]})

    blockers = [c["name"] for c in checks if c["blocking"] and not c["pass"]]
    report = {
        "gate_version": "1.0",
        "checked_at": now_iso(),
        "tag": args.tag,
        "from": base_tag,
        "pass": not blockers,
        "checks": checks,
        "blockers": blockers,
        "summary": {
            "changed": len(changed),
            "downstream": len(impact.get("direct") or []) + len(impact.get("transitive") or []),
            "regression": len(impact.get("acceptance_regression") or []),
            "nodes": result["stats"].get("live"),
        },
    }
    save_json(args.out, report)
    print(json.dumps({"pass": report["pass"], "blockers": blockers, "summary": report["summary"],
                      "out": os.path.abspath(args.out)}, ensure_ascii=False))
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())