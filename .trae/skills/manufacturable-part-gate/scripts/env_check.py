#!/usr/bin/env python3
"""环境自检：python / numpy / 可选工具链，写入 env.json。"""

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from pg import env  # noqa: E402


def main():
    ap = argparse.ArgumentParser(description="manufacturable-part-gate 依赖自检")
    ap.add_argument("--out", default=None, help="env.json 输出路径")
    args = ap.parse_args()

    result = env.probe()
    text = json.dumps(result, ensure_ascii=False, indent=2)
    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(text, encoding="utf-8")
    print(text)

    if result["blocking"]:
        print("\n[BLOCKING] " + "；".join(result["blocking"]), file=sys.stderr)
        print("修复: pip install -r requirements.txt", file=sys.stderr)
        return 2
    if result["degraded"]:
        print(f"\n[降级] 缺失可选模块: {', '.join(result['degraded'])}，相关能力将跳过或受限")
    return 0


if __name__ == "__main__":
    sys.exit(main())