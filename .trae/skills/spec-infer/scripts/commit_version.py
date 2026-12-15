"""冻结版本：写 spec.<tag>.json、登记 spec.lock、更新 head。已存在的 tag 永不覆盖。"""

from __future__ import annotations

import argparse
import json
import sys
import os

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import freeze_spec, load_json, utf8_stdout


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="冻结 spec 版本")
    ap.add_argument("--spec", required=True)
    ap.add_argument("--repo", default="spec")
    ap.add_argument("--tag", required=True)
    ap.add_argument("--cr", default="")
    ap.add_argument("--note", default="")
    ap.add_argument("--allow-invalid", action="store_true", help="仅用于抢救历史数据，正常流程禁用")
    args = ap.parse_args()

    spec = load_json(args.spec)
    result = freeze_spec(spec, args.repo, args.tag, cr=args.cr, note=args.note,
                         validate=not args.allow_invalid)
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())