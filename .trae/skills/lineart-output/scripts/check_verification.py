"""步骤 8 门禁：联网查证记录校验，拦截自我肯定与无来源结论。"""

from __future__ import annotations

import argparse
import json
import sys

from lib_common import load_json, save_json

BANNED = [
    "我觉得没问题", "应该没问题", "无需查证", "不必查证", "一眼正确",
    "肯定没问题", "确信没问题", "看着就对", "不用查",
]
VALID_STATUS = {"verified", "refuted", "no_data"}


def check(data: dict) -> dict:
    reasons = []
    queries = data.get("queries") or []
    claims = data.get("claims") or []
    mods = data.get("modifications") or []

    if len(queries) < 2:
        reasons.append(f"查证查询不足：{len(queries)} 条，至少 2 条")
    if not any(str(q.get("tool", "")).lower() in ("websearch", "webfetch") for q in queries):
        reasons.append("没有 WebSearch/WebFetch 记录")
    if not claims:
        reasons.append("claims 为空：必须记录查证结论")

    for c in claims:
        cid = c.get("id", "?")
        status = c.get("status")
        if status not in VALID_STATUS:
            reasons.append(f"{cid} status 非法: {status}")
            continue
        if status in ("verified", "refuted") and not [s for s in (c.get("sources") or []) if str(s).strip()]:
            reasons.append(f"{cid} 为 {status} 但没有来源 URL")
        if status == "no_data" and not str(c.get("note", "")).strip():
            reasons.append(f"{cid} 为 no_data 但没有写明原因")
        if status == "refuted" and not mods:
            reasons.append(f"{cid} 被推翻，但 modifications 为空：必须回改并记录")

    if data.get("self_affirmation") is not False:
        reasons.append("self_affirmation 必须显式写 false")

    text = json.dumps(data, ensure_ascii=False)
    for word in BANNED:
        if word in text:
            reasons.append(f"出现自我肯定表述：{word}")

    return {
        "pass": not reasons,
        "fail_reasons": reasons,
        "stats": {
            "queries": len(queries),
            "claims": len(claims),
            "verified": sum(1 for c in claims if c.get("status") == "verified"),
            "refuted": sum(1 for c in claims if c.get("status") == "refuted"),
            "no_data": sum(1 for c in claims if c.get("status") == "no_data"),
            "modifications": len(mods),
        },
        "advice": [] if not reasons else [
            "补齐查询与来源 URL",
            "被推翻的结论必须回改线稿/标注并写 modifications",
            "查不到就写 no_data + note，不要用自我肯定代替证据",
        ],
    }


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--file", required=True, help="verification.json")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    data = load_json(args.file)
    report = check(data)
    save_json(args.out, report)
    print(f"[{'PASS' if report['pass'] else 'FAIL'}] 查证校验")
    for r in report["fail_reasons"]:
        print(f"  - {r}")
    sys.exit(0 if report["pass"] else 1)


if __name__ == "__main__":
    main()