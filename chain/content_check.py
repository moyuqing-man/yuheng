#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""G12/G13 内容一致性检查（多品类可配置，不绑定任何产品名）。

做三件事（对应 PC-05）：
1. 白名单命中：产品名与核心实体词必须在 docs 里出现（教程文件必须含产品名与教学要素）；
2. 跨产品禁词 0 命中：按 sku 读 config/content_rules.json 的 banned 列表逐行扫描；
3. 关键数字与 spec/BOM/sim 交叉核对：总储能、初速、质量、续航、BOM 合计等按规则取权威值，
   扫描 docs 里的同类声明；对不上记 NUMBER_MISMATCH，缺失记 NUMBER_MISSING。

用法：
  python chain/content_check.py --sku gauss --docs output/gauss-full/docs ^
      --spec spec/gauss/spec.v1.json --bom output/gauss-full/docs/BOM.csv ^
      --sim work/gauss/sim/sim_gauss_report.json --out deliverables/gauss-product/gates/content_check.json

退出码：0 = pass；1 = fail（有违规）；2 = 用法/配置错误。
"""
from __future__ import annotations

import argparse
import csv
import json
import os
import re
import sys
from datetime import datetime
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
DEFAULT_RULES = ROOT / "config" / "content_rules.json"


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def load_json(path: Path) -> dict[str, Any]:
    with path.open("r", encoding="utf-8-sig") as fh:
        return json.load(fh)


def dump_json(path: Path, data: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as fh:
        json.dump(data, fh, ensure_ascii=False, indent=2)
        fh.write("\n")


def _dotted(data: Any, dotted_path: str) -> Any:
    cur = data
    for key in dotted_path.split("."):
        if isinstance(cur, dict):
            cur = cur.get(key)
        elif isinstance(cur, list):
            try:
                cur = cur[int(key)]
            except (ValueError, IndexError):
                return None
        else:
            return None
        if cur is None:
            return None
    return cur


def _bom_subtotal_sum(path: Path) -> float | None:
    """BOM 小计列求和：兼容中文表头；非数字（— / 空）跳过。"""
    try:
        with path.open("r", encoding="utf-8-sig", newline="") as fh:
            rows = list(csv.DictReader(fh))
    except Exception:
        return None
    if not rows:
        return None
    header = list(rows[0].keys())
    col = None
    for cand in ("参考小计(CNY)", "参考小计", "小计(CNY)", "小计"):
        if cand in header:
            col = cand
            break
    if col is None:
        for h in header:
            if h and "小计" in h:
                col = h
                break
    if col is None:
        return None
    total = 0.0
    found = False
    for r in rows:
        raw = (r.get(col) or "").strip().replace(",", "")
        if not raw:
            continue
        try:
            total += float(raw)
            found = True
        except ValueError:
            continue
    return round(total, 4) if found else None


def _scan_docs(docs: Path) -> list[dict[str, Any]]:
    out = []
    for p in sorted(docs.rglob("*.md")):
        try:
            out.append({
                "path": p,
                "rel": p.relative_to(docs).as_posix(),
                "text": p.read_text(encoding="utf-8", errors="replace"),
            })
        except OSError:
            continue
    return out


def _fmt_number(value: float, fmt: str | None) -> str:
    if fmt:
        try:
            return fmt.format(value)
        except Exception:
            pass
    text = f"{value:.4f}".rstrip("0").rstrip(".")
    return text or "0"


def _number_hit_regex(rule: dict[str, Any], formatted: str, unit: str) -> re.Pattern[str]:
    if rule.get("hit_pattern"):
        return re.compile(rule["hit_pattern"])
    num = re.escape(formatted)
    if unit:
        return re.compile(rf"(?<![0-9.]){num}(?![0-9])\s*{re.escape(unit)}")
    return re.compile(rf"(?<![0-9.]){num}(?![0-9])")


def check_content(
    *,
    sku: str,
    docs: Path,
    rules_path: Path = DEFAULT_RULES,
    spec_path: Path | None = None,
    bom_path: Path | None = None,
    sim_path: Path | None = None,
) -> dict[str, Any]:
    violations: list[dict[str, Any]] = []
    docs = docs.resolve()
    if not docs.is_dir():
        return {
            "schema": "yuheng/content_check@1",
            "sku": sku,
            "generated_at": now_iso(),
            "docs_dir": str(docs),
            "pass": False,
            "summary": {"files": 0, "violations": 1},
            "violations": [{"code": "DOCS_DIR_MISSING", "detail": f"docs 目录不存在：{docs}"}],
            "checks": [],
        }

    rules_all: dict[str, Any] = {}
    if rules_path and rules_path.is_file():
        rules_all = load_json(rules_path)
    product_rules = dict(rules_all.get("default") or {})
    product_rules.update((rules_all.get("products") or {}).get(sku) or {})

    spec = load_json(spec_path) if (spec_path and spec_path.is_file()) else {}
    sim = load_json(sim_path) if (sim_path and sim_path.is_file()) else {}
    bom_sum = _bom_subtotal_sum(bom_path) if (bom_path and bom_path.is_file()) else None

    # 未在规则里登记产品名时，从 spec 取产品名兜底（保证多品类通用）
    product_name = str((spec.get("product") or {}).get("name") or "").strip()
    display_name = str(product_rules.get("display_name") or "").strip()
    product_patterns = [str(x) for x in (product_rules.get("product_patterns") or []) if str(x).strip()]
    if not product_patterns:
        if display_name:
            product_patterns = [display_name]
        elif product_name:
            product_patterns = [product_name]

    files = _scan_docs(docs)
    all_text = "\n".join(f["text"] for f in files)

    # ---------------- 1. 白名单命中 ----------------
    wl_viol: list[dict[str, Any]] = []
    prod_hits = {pat: 0 for pat in product_patterns}
    for f in files:
        for pat in product_patterns:
            prod_hits[pat] += f["text"].count(pat)
    if product_patterns and sum(prod_hits.values()) == 0:
        wl_viol.append({
            "code": "CONTENT_PRODUCT_MISSING",
            "detail": f"全部 docs 都未出现产品名/标识：{product_patterns}",
        })
    tutorial_file = str(product_rules.get("tutorial_file") or "TUTORIAL.md")
    tutorial = next((f for f in files if f["rel"] == tutorial_file or f["path"].name == tutorial_file), None)
    if tutorial is None:
        wl_viol.append({"code": "CONTENT_TUTORIAL_MISSING", "detail": f"缺少教程文件 {tutorial_file}"})
    else:
        for needle in [str(x) for x in (product_rules.get("tutorial_must_contain") or []) if str(x).strip()]:
            if needle not in tutorial["text"]:
                wl_viol.append({
                    "code": "CONTENT_TUTORIAL_FIELD_MISSING",
                    "file": tutorial["rel"],
                    "detail": f"教程缺少必需内容：{needle}",
                })
    core_entities = [str(x) for x in (product_rules.get("core_entities") or []) if str(x).strip()]
    entity_hits = {e: all_text.count(e) for e in core_entities}
    entities_hit = [e for e, n in entity_hits.items() if n > 0]
    min_core = int(product_rules.get("min_core_entities") or 0)
    if len(entities_hit) < min_core:
        wl_viol.append({
            "code": "CONTENT_WHITELIST_MISSING",
            "detail": f"核心实体命中 {len(entities_hit)}/{len(core_entities)}，低于要求 {min_core}；"
                      f"缺：{[e for e in core_entities if e not in entities_hit]}",
        })
    violations.extend(wl_viol)

    # ---------------- 2. 跨产品禁词 ----------------
    banned_raw = product_rules.get("banned") or []
    banned: list[dict[str, str]] = []
    for b in banned_raw:
        if isinstance(b, str):
            banned.append({"word": b, "reason": ""})
        elif isinstance(b, dict) and str(b.get("word") or "").strip():
            banned.append({"word": str(b["word"]), "reason": str(b.get("reason") or "")})
    banned_hits: list[dict[str, Any]] = []
    for b in banned:
        word = b["word"]
        pat = re.compile(re.escape(word), re.IGNORECASE if any(c.isascii() and c.isalpha() for c in word) else 0)
        for f in files:
            for ln, line in enumerate(f["text"].splitlines(), start=1):
                m = pat.search(line)
                if m:
                    hit = {
                        "word": word,
                        "text": m.group(0),
                        "file": f["rel"],
                        "line": ln,
                        "excerpt": line.strip()[:160],
                    }
                    banned_hits.append(hit)
                    violations.append({
                        "code": "CONTENT_BANNED_WORD",
                        "detail": f"禁词「{word}」命中 {f['rel']}:{ln}（{b.get('reason') or '跨产品词'}）",
                        **{k: hit[k] for k in ("word", "file", "line", "excerpt")},
                    })

    # ---------------- 3. 关键数字交叉核对 ----------------
    number_items: list[dict[str, Any]] = []
    for rule in product_rules.get("numbers") or []:
        rid = str(rule.get("id") or rule.get("label") or "number")
        label = str(rule.get("label") or rid)
        unit = str(rule.get("unit") or "")
        expected: float | None = None
        source = "rule.expect"
        frm = rule.get("from")
        if isinstance(frm, dict):
            if "sim" in frm:
                val = _dotted(sim, str(frm["sim"])) if sim else None
                if isinstance(val, (int, float)):
                    expected = float(val) * float(rule.get("scale") or 1.0)
                    source = f"sim:{frm['sim']}"
            elif "bom" in frm:
                if str(frm["bom"]) == "sum_subtotal" and bom_sum is not None:
                    expected = float(bom_sum) * float(rule.get("scale") or 1.0)
                    source = "bom:sum_subtotal"
            elif "spec" in frm:
                val = _dotted(spec, str(frm["spec"])) if spec else None
                if isinstance(val, (int, float)):
                    expected = float(val) * float(rule.get("scale") or 1.0)
                    source = f"spec:{frm['spec']}"
        if expected is None and rule.get("expect") is not None:
            expected = float(rule["expect"])
            source = "rule.expect"
        if expected is None:
            number_items.append({"id": rid, "label": label, "pass": False,
                                 "violations": [{"code": "NUMBER_SOURCE_MISSING",
                                                 "detail": f"{label} 没有可用的权威值来源（{frm}）"}]})
            violations.append({"code": "CONTENT_NUMBER_SOURCE_MISSING",
                               "detail": f"{label}（{rid}）缺权威值来源"})
            continue

        formatted = _fmt_number(expected, rule.get("fmt"))
        tol_abs = float(rule.get("tol_abs") or 0.0)
        tol_rel = float(rule.get("tol_rel") or 0.0)

        def close(actual: float) -> bool:
            return abs(actual - expected) <= max(tol_abs, abs(expected) * tol_rel)

        item_viol: list[dict[str, Any]] = []
        hit_re = _number_hit_regex(rule, formatted, unit)
        hits = 0
        for f in files:
            hits += len(hit_re.findall(f["text"]))
        min_hits = int(rule.get("min_hits") or 1)
        if hits < min_hits:
            item_viol.append({
                "code": "NUMBER_MISSING",
                "expected": expected,
                "formatted": formatted,
                "unit": unit,
                "detail": f"「{label}」权威值 {formatted} {unit} 只在 docs 命中 {hits} 处，低于要求 {min_hits}",
            })

        claim_pattern = rule.get("claim_pattern")
        pattern_matches: list[dict[str, Any]] = []
        if claim_pattern:
            try:
                cre = re.compile(str(claim_pattern))
            except re.error as exc:
                cre = None
                item_viol.append({"code": "NUMBER_RULE_REGEX_INVALID", "detail": str(exc)})
            if cre is not None:
                for f in files:
                    for ln, line in enumerate(f["text"].splitlines(), start=1):
                        for m in cre.finditer(line):
                            raw = m.group(1) if m.groups() else m.group(0)
                            try:
                                actual = float(str(raw).replace(",", ""))
                            except ValueError:
                                continue
                            ok = close(actual)
                            pattern_matches.append({
                                "file": f["rel"], "line": ln, "actual": actual, "ok": ok,
                                "excerpt": line.strip()[:160],
                            })
                            if not ok:
                                item_viol.append({
                                    "code": "NUMBER_MISMATCH",
                                    "file": f["rel"],
                                    "line": ln,
                                    "actual": actual,
                                    "expected": expected,
                                    "detail": f"「{label}」声明 {actual} {unit} 与权威值 {formatted} {unit} 不一致"
                                              f"（{f['rel']}:{ln}）",
                                })
                if rule.get("pattern_required") and not pattern_matches:
                    item_viol.append({
                        "code": "NUMBER_CLAIM_MISSING",
                        "detail": f"「{label}」的声明句式在 docs 中一处也未出现（pattern={claim_pattern}）",
                    })

        for v in item_viol:
            v.setdefault("id", rid)
            v.setdefault("label", label)
            violations.append({"code": f"CONTENT_{v['code']}", **{k: v[k] for k in v if k != "code"}})

        number_items.append({
            "id": rid, "label": label, "expected": expected, "formatted": formatted,
            "unit": unit, "source": source, "hits": hits, "min_hits": min_hits,
            "pattern_matches": len(pattern_matches), "pass": not item_viol,
            "violations": item_viol,
        })

    checks = [
        {
            "id": "whitelist", "pass": not wl_viol,
            "product_patterns": product_patterns, "product_hits": prod_hits,
            "core_entities_hit": entities_hit,
            "core_entities_missing": [e for e in core_entities if e not in entities_hit],
            "min_core_entities": min_core,
            "tutorial_file": tutorial_file,
            "tutorial_present": tutorial is not None,
        },
        {
            "id": "banned", "pass": not banned_hits,
            "words": [b["word"] for b in banned],
            "hit_count": len(banned_hits),
            "hits": banned_hits[:50],
        },
        {
            "id": "numbers", "pass": all(i.get("pass") for i in number_items),
            "items": number_items,
        },
    ]
    passed = not violations
    result = {
        "schema": "yuheng/content_check@1",
        "sku": sku,
        "generated_at": now_iso(),
        "docs_dir": str(docs),
        "rules_path": str(rules_path) if rules_path else "",
        "sources": {
            "spec": str(spec_path) if spec_path else "",
            "bom": str(bom_path) if bom_path else "",
            "bom_sum_subtotal": bom_sum,
            "sim": str(sim_path) if sim_path else "",
        },
        "files_scanned": len(files),
        "files": [f["rel"] for f in files],
        "pass": passed,
        "summary": {
            "files": len(files),
            "product_hits": prod_hits,
            "core_entities_hit": len(entities_hit),
            "banned_hits": len(banned_hits),
            "numbers_checked": len(number_items),
            "numbers_pass": sum(1 for i in number_items if i.get("pass")),
            "violations": len(violations),
        },
        "violations": violations,
        "checks": checks,
    }
    return result


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="G12/G13 内容一致性检查（多品类可配置）")
    ap.add_argument("--sku", required=True)
    ap.add_argument("--docs", required=True)
    ap.add_argument("--rules", default=str(DEFAULT_RULES))
    ap.add_argument("--spec", default="")
    ap.add_argument("--bom", default="")
    ap.add_argument("--sim", default="")
    ap.add_argument("--out", default="")
    args = ap.parse_args(argv)

    docs = Path(args.docs)
    if not docs.is_absolute():
        docs = (ROOT / docs) if not docs.exists() else docs.resolve()

    def _opt(p: str) -> Path | None:
        if not p:
            return None
        path = Path(p)
        return path if path.is_absolute() else (ROOT / path if not path.exists() else path.resolve())

    result = check_content(
        sku=args.sku,
        docs=docs,
        rules_path=Path(args.rules) if args.rules else DEFAULT_RULES,
        spec_path=_opt(args.spec),
        bom_path=_opt(args.bom),
        sim_path=_opt(args.sim),
    )
    if args.out:
        out_path = Path(args.out)
        if not out_path.is_absolute():
            out_path = ROOT / out_path
        dump_json(out_path, result)
    print(json.dumps({
        "sku": result.get("sku"),
        "pass": result.get("pass"),
        "files": result.get("files_scanned"),
        "summary": result.get("summary"),
        "violations": (result.get("violations") or [])[:8],
        "out": args.out or None,
    }, ensure_ascii=False, indent=2))
    return 0 if result.get("pass") else 1


if __name__ == "__main__":
    raise SystemExit(main())
