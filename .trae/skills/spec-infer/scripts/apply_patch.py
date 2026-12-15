"""把变更补丁应用到基线，产出新版本并冻结。补丁只含被改节点，可重放。"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import ensure_dir, freeze_spec, load_json, node_map, now_iso, save_json, utf8_stdout


def set_path(obj: dict, dotted: str, value) -> None:
    parts = dotted.split(".")
    cur = obj
    for part in parts[:-1]:
        if part not in cur or not isinstance(cur[part], dict):
            cur[part] = {}
        cur = cur[part]
    cur[parts[-1]] = value


def apply_patch(spec: dict, patch: dict) -> tuple:
    errors, applied = [], 0
    nm = node_map(spec)
    for idx, op in enumerate(patch.get("ops") or []):
        kind = op.get("op")
        if kind == "update":
            node = nm.get(op.get("id"))
            if not node:
                errors.append(f"ops[{idx}]: update 目标 {op.get('id')} 不存在")
                continue
            for path, value in (op.get("set") or {}).items():
                set_path(node, path, value)
            applied += 1
        elif kind == "add":
            node = op.get("node") or {}
            if not node.get("id"):
                errors.append(f"ops[{idx}]: add 缺少 node.id")
                continue
            if node["id"] in nm:
                errors.append(f"ops[{idx}]: add 的 id {node['id']} 已存在（ID 不可复用）")
                continue
            spec.setdefault("nodes", []).append(node)
            nm[node["id"]] = node
            applied += 1
        elif kind == "remove":
            node = nm.get(op.get("id"))
            if not node:
                errors.append(f"ops[{idx}]: remove 目标 {op.get('id')} 不存在")
                continue
            node["status"] = "removed"
            applied += 1
        elif kind == "acceptance.add":
            item = op.get("item") or {}
            if not item.get("id"):
                errors.append(f"ops[{idx}]: acceptance.add 缺少 id")
                continue
            spec.setdefault("acceptance", []).append(item)
            applied += 1
        elif kind == "acceptance.update":
            target = next((a for a in spec.get("acceptance") or [] if a.get("id") == op.get("id")), None)
            if not target:
                errors.append(f"ops[{idx}]: acceptance.update 目标 {op.get('id')} 不存在")
                continue
            for path, value in (op.get("set") or {}).items():
                set_path(target, path, value)
            applied += 1
        elif kind == "product.update":
            for path, value in (op.get("set") or {}).items():
                set_path(spec.setdefault("product", {}), path, value)
            applied += 1
        elif kind == "conflict.add":
            spec.setdefault("conflicts", []).append(op.get("item") or {})
            applied += 1
        else:
            errors.append(f"ops[{idx}]: 未知操作 {kind!r}")
    return applied, errors


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="应用变更补丁")
    ap.add_argument("--base", required=True)
    ap.add_argument("--patch", required=True)
    ap.add_argument("--repo", default="spec")
    ap.add_argument("--tag", required=True)
    ap.add_argument("--cr", default="")
    ap.add_argument("--note", default="")
    ap.add_argument("--out", default="", help="额外保存应用后的完整 spec 草稿")
    ap.add_argument("--allow-invalid", action="store_true")
    args = ap.parse_args()

    spec = load_json(args.base)
    patch = load_json(args.patch)
    applied, errors = apply_patch(spec, patch)
    if errors:
        print(json.dumps({"pass": False, "applied": applied, "errors": errors}, ensure_ascii=False))
        return 1

    base_tag = (spec.get("meta") or {}).get("frozen", {}).get("tag") or spec.get("spec_version")
    spec["spec_version"] = args.tag
    spec.setdefault("meta", {})
    parents = spec["meta"].get("parents") or []
    if base_tag and base_tag not in parents:
        parents.append(base_tag)
    spec["meta"]["parents"] = parents
    spec["meta"]["cr"] = args.cr or patch.get("cr_id")
    spec["meta"]["applied_at"] = now_iso()
    spec["meta"]["prev_frozen"] = None  # 防止把旧冻结信息带进新版本

    if args.out:
        ensure_dir(os.path.dirname(os.path.abspath(args.out)) or ".")
        save_json(args.out, spec)

    result = freeze_spec(spec, args.repo, args.tag, cr=args.cr or patch.get("cr_id", ""),
                         note=args.note, validate=not args.allow_invalid)
    if not result["pass"]:
        print(json.dumps({**result, "applied": applied}, ensure_ascii=False))
        return 1

    base_slug = base_tag or "base"
    archive = os.path.join(args.repo, "patches", f"{base_slug}-{args.tag}.patch.json")
    save_json(archive, patch)
    history = os.path.join(args.repo, "history", f"{base_slug}-{args.tag}.json")
    save_json(history, {"from": base_slug, "to": args.tag, "cr": args.cr, "ops": patch.get("ops") or [],
                        "applied_at": now_iso()})

    print(json.dumps({**result, "applied": applied, "patch_archive": os.path.abspath(archive)},
                     ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())