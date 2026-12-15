"""交付打包：门禁通过才打包，同时输出初始方案、修改方案与当前方案。"""

from __future__ import annotations

import argparse
import glob
import json
import os
import shutil
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import ensure_dir, load_json, now_iso, save_json, sha256_file, utf8_stdout


def copy_tree_patterns(patterns, dst_root: str, strip_prefix: str, files: list) -> None:
    for pattern in patterns:
        for path in sorted(glob.glob(pattern)):
            if os.path.isdir(path):
                continue
            rel = os.path.relpath(path, strip_prefix)
            dst = os.path.join(dst_root, rel)
            ensure_dir(os.path.dirname(dst))
            shutil.copyfile(path, dst)
            files.append({"path": rel.replace("\\", "/"), "bytes": os.path.getsize(dst),
                          "sha256": sha256_file(dst)})


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="spec-infer 交付打包")
    ap.add_argument("--repo", default="spec")
    ap.add_argument("--docs", default="docs")
    ap.add_argument("--runs", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--gate", required=True)
    args = ap.parse_args()

    gate = load_json(args.gate)
    if not gate.get("pass"):
        print(json.dumps({"pass": False, "error": "门禁未通过，拒绝打包",
                          "blockers": gate.get("blockers")}, ensure_ascii=False))
        return 1

    out = ensure_dir(args.out)
    files: list = []

    copy_tree_patterns([os.path.join(args.repo, "*.json")], out, args.repo, files)
    copy_tree_patterns(
        [os.path.join(args.repo, sub, "*.json") for sub in ("changes", "diffs", "impact", "patches", "history")],
        out, args.repo, files)
    copy_tree_patterns([os.path.join(args.docs, "*.md")], out, args.docs, files)
    copy_tree_patterns([os.path.join(args.runs, "*.json")], out, args.runs, files)
    copy_tree_patterns([os.path.join(args.runs, "evidence", "*.json")], out, args.runs, files)
    copy_tree_patterns([os.path.join(args.runs, "evidence", "frames", "*.jpg")], out, args.runs, files)
    copy_tree_patterns([os.path.join(args.runs, "evidence", "frames", "*.png")], out, args.runs, files)

    gate_dst = os.path.join(out, "gate.json")
    shutil.copyfile(args.gate, gate_dst)
    files.append({"path": "gate.json", "bytes": os.path.getsize(gate_dst),
                  "sha256": sha256_file(gate_dst)})

    plans = sorted(glob.glob(os.path.join(out, "PLAN_*.md")))
    changes = sorted(glob.glob(os.path.join(out, "CHANGE_*.md")))
    versions = sorted(glob.glob(os.path.join(out, "spec.v*.json")))
    if not plans:
        print(json.dumps({"pass": False, "error": "缺少 PLAN_*.md，先跑 render_plan"}, ensure_ascii=False))
        return 1
    if not versions:
        print(json.dumps({"pass": False, "error": "缺少版本文件 spec.v*.json"}, ensure_ascii=False))
        return 1

    manifest = {
        "tool": "spec-infer",
        "packed_at": now_iso(),
        "gate": {"tag": gate.get("tag"), "from": gate.get("from"), "pass": gate.get("pass")},
        "deliverables": {
            "initial_plans": [os.path.basename(p) for p in plans],
            "change_plans": [os.path.basename(p) for p in changes],
            "versions": [os.path.basename(p) for p in versions],
            "lock": os.path.exists(os.path.join(out, "spec.lock")),
        },
        "counts": {"files": len(files),
                   "plans": len(plans), "changes": len(changes), "versions": len(versions)},
        "files": files,
    }
    save_json(os.path.join(out, "manifest.json"), manifest)

    print(json.dumps({"pass": True, "out": os.path.abspath(out), "files": len(files),
                      "plans": len(plans), "changes": len(changes), "versions": len(versions)},
                     ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())