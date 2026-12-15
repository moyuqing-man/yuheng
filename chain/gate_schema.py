#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""E4 · 门禁 JSON schema 校验。

给 G0–G13 单门与总账各定义一份 JSON Schema，并在总检前逐份校验：
字段缺失、状态枚举写错、pass/status 自相矛盾、总账 hard_blocking 与 entries 对不上，
都算 fail。以前这些只能靠人看，现在由 G13 调。

用法：
  python chain/gate_schema.py --gates deliverables/drone-product/gates \
      --out work/atlas4/gate_schema_check.json --strict
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE_SCHEMA = os.path.join(ROOT, "chain", "gate.schema.json")
INDEX_SCHEMA = os.path.join(ROOT, "chain", "gate_index.schema.json")


def load(p: str):
    with open(p, "r", encoding="utf-8-sig") as f:
        return json.load(f)


def mini_check(doc: dict, schema: dict) -> list:
    """没有 jsonschema 时的最小校验：required / type / enum / pattern。"""
    import re
    errs = []
    for key in schema.get("required") or []:
        if key not in doc:
            errs.append(f"缺字段 {key}")
    props = schema.get("properties") or {}
    pytype = {"object": dict, "array": list, "string": str, "boolean": bool,
              "integer": int, "number": (int, float)}
    for key, spec in props.items():
        if key not in doc:
            continue
        v = doc[key]
        t = spec.get("type")
        if t and not isinstance(v, pytype.get(t, object)):
            errs.append(f"{key} 类型应为 {t}")
            continue
        if "enum" in spec and v not in spec["enum"]:
            errs.append(f"{key}={v!r} 不在 {spec['enum']}")
        if "pattern" in spec and isinstance(v, str) and not re.search(spec["pattern"], v):
            errs.append(f"{key}={v!r} 不匹配 {spec['pattern']}")
        if "minItems" in spec and isinstance(v, list) and len(v) < spec["minItems"]:
            errs.append(f"{key} 至少 {spec['minItems']} 项")
    return errs


def validate(doc: dict, schema: dict) -> tuple:
    try:
        import jsonschema
        v = jsonschema.Draft202012Validator(schema)
        errs = [f'{"/".join(str(x) for x in e.path)}: {e.message}' for e in v.iter_errors(doc)]
        return errs, "jsonschema"
    except Exception:
        return mini_check(doc, schema), "mini"


def main() -> int:
    ap = argparse.ArgumentParser(description="门禁 JSON schema 校验")
    ap.add_argument("--gates", default=os.path.join(ROOT, "deliverables", "drone-product",
                                                    "gates"))
    ap.add_argument("--out", default=os.path.join(ROOT, "work", "atlas4",
                                                  "gate_schema_check.json"))
    ap.add_argument("--strict", action="store_true")
    args = ap.parse_args()

    gate_schema = load(GATE_SCHEMA)
    index_schema = load(INDEX_SCHEMA)
    results = []
    errors = []
    files = sorted(glob.glob(os.path.join(args.gates, "G*.json")))
    index_path = os.path.join(args.gates, "index.json")
    validator = "jsonschema"

    for p in files:
        if os.path.basename(p) == "index.json":
            continue
        try:
            doc = load(p)
        except Exception as exc:
            errors.append(f"{os.path.basename(p)}: 解析失败 {exc}")
            results.append({"file": os.path.basename(p), "pass": False,
                            "errors": [str(exc)]})
            continue
        errs, validator = validate(doc, gate_schema)
        # 语义一致性
        status, passed = doc.get("status"), doc.get("pass")
        if status == "pass" and passed is not True:
            errs.append("status=pass 但 pass!=true")
        if status == "fail" and passed is not False:
            errs.append("status=fail 但 pass!=false")
        if status == "skipped" and passed is not False:
            errs.append("status=skipped 但 pass!=false")
        fname = os.path.basename(p)[:-5]
        if doc.get("gate") != fname:
            errs.append(f'gate={doc.get("gate")} 与文件名 {fname} 不一致')
        results.append({"file": os.path.basename(p), "pass": not errs, "errors": errs})
        errors += [f"{os.path.basename(p)}: {e}" for e in errs]

    index = {}
    if os.path.exists(index_path):
        try:
            index = load(index_path)
            errs, validator = validate(index, index_schema)
            ids = {e.get("id") for e in index.get("entries") or []}
            for gid in index.get("hard_blocking") or []:
                if gid not in ids:
                    errs.append(f"hard_blocking={gid} 不在 entries")
                    continue
                ent = next(e for e in index["entries"] if e.get("id") == gid)
                if (ent.get("effective") or {}).get("pass") is True:
                    errs.append(f"hard_blocking={gid} 但 effective.pass=true")
            counts = index.get("counts") or {}
            if counts.get("gates") != len(index.get("entries") or []):
                errs.append("counts.gates 与 entries 数量不一致")
            if (counts.get("pass", 0) + counts.get("fail", 0)) != counts.get("gates"):
                errs.append("counts.pass + counts.fail != counts.gates")
            if bool(index.get("pass")) == bool(index.get("hard_blocking")):
                errs.append("index.pass 与 hard_blocking 空/非空不自洽")
            results.append({"file": "index.json", "pass": not errs, "errors": errs})
            errors += [f"index.json: {e}" for e in errs]
        except Exception as exc:
            errors.append(f"index.json: 解析失败 {exc}")
            results.append({"file": "index.json", "pass": False, "errors": [str(exc)]})
    else:
        errors.append("index.json 缺失")

    report = {
        "schema": "designchain/gate-schema-check@1",
        "gate_schema": GATE_SCHEMA, "index_schema": INDEX_SCHEMA,
        "validator": validator, "gates_dir": os.path.abspath(args.gates),
        "files": results, "errors": errors,
        "summary": {"total": len(results), "pass": sum(1 for r in results if r["pass"]),
                    "fail": sum(1 for r in results if not r["pass"]),
                    "pass_all": bool(results) and not errors},
    }
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(report, f, ensure_ascii=False, indent=2)
    print(json.dumps({"pass": report["summary"]["pass_all"],
                      "checked": report["summary"]["total"],
                      "errors": errors[:6]}, ensure_ascii=False, indent=2))
    return 0 if report["summary"]["pass_all"] or not args.strict else 1


if __name__ == "__main__":
    raise SystemExit(main())
