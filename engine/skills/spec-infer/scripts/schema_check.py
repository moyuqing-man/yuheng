"""schema 校验：结构、ID、层级、证据、验收、假设标记。"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import load_json, load_profile, now_iso, save_json, utf8_stdout, validate_spec


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="spec schema 校验")
    ap.add_argument("--spec", required=True)
    ap.add_argument("--run", default="", help="run 目录，用于校验证据文件是否存在")
    ap.add_argument("--profile", default="")
    ap.add_argument("--out", default="")
    args = ap.parse_args()

    spec = load_json(args.spec)
    profile = load_profile(args.profile) if args.profile else None
    if args.profile and not profile:
        print(json.dumps({"pass": False, "error": f"找不到 profile：{args.profile}"}, ensure_ascii=False))
        return 2

    result = validate_spec(spec, profile=profile, run_dir=args.run or None)
    report = {
        "checked_at": now_iso(),
        "spec": os.path.abspath(args.spec),
        "run": os.path.abspath(args.run) if args.run else None,
        "profile": args.profile or None,
        **result,
    }
    if args.out:
        save_json(args.out, report)

    print(json.dumps({
        "pass": report["pass"],
        "errors": len(report["errors"]),
        "warnings": len(report["warnings"]),
        "stats": report["stats"],
        "first_errors": report["errors"][:8],
        "out": os.path.abspath(args.out) if args.out else None,
    }, ensure_ascii=False))
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())