#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""成本一致性校验（PC-45）：采购清单 ↔ 成本汇总，估算不得写成 quoted。

用法：
  python chain/bom_cost_check.py --asset bike-hook
  python chain/bom_cost_check.py --b-zip deliverables/bike-hook/bike-hook-B_采购工程件-v1.zip

检查：
1. B 包 zip 里 采购清单.csv 逐行小计之和 == 成本汇总.md 的「B 行小计」；
2. 成本汇总合计 == A+B+C+E（从汇总表读取）；
3. 每行 quote_status 合法；quoted 行必须有 supplier 与 unit_price；
4. 估算行（estimated）不得在 price_source 中写成「已询价/正式报价」；
5. 采购清单.bom.json 的 lines 与 CSV 行数一致且字段齐全（bom.line@1）。
退出码 0 pass / 1 fail。
"""
from __future__ import annotations

import argparse
import csv
import io
import json
import re
import sys
import zipfile
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
VALID_QUOTE = {"quoted", "listed", "last_paid", "estimated", "unquoted"}
BOM_FIELDS = ("ref", "qty", "unit_price", "subtotal", "currency", "price_source",
              "quote_status", "price_updated_at")


def _num(s: Any) -> float | None:
    if s is None:
        return None
    t = str(s).strip().replace(",", "")
    if t in ("", "—", "-", "None", "null"):
        return None
    try:
        return float(t)
    except ValueError:
        return None


def check_b_zip(b_zip: Path) -> dict[str, Any]:
    errors: list[str] = []
    warnings: list[str] = []
    info: dict[str, Any] = {"zip": str(b_zip), "pass": False}
    if not b_zip.is_file():
        return {**info, "errors": [f"B 包 zip 不存在：{b_zip}"], "warnings": []}
    with zipfile.ZipFile(b_zip) as z:
        names = set(z.namelist())
        for need in ("采购清单.csv", "成本汇总.md", "采购清单.bom.json"):
            if need not in names:
                errors.append(f"B 包缺文件：{need}")
        csv_text = z.read("采购清单.csv").decode("utf-8-sig") if "采购清单.csv" in names else ""
        md_text = z.read("成本汇总.md").decode("utf-8-sig") if "成本汇总.md" in names else ""
        bom_json = {}
        if "采购清单.bom.json" in names:
            try:
                bom_json = json.loads(z.read("采购清单.bom.json").decode("utf-8-sig"))
            except Exception as exc:
                errors.append(f"采购清单.bom.json 解析失败：{exc}")

    rows = list(csv.DictReader(io.StringIO(csv_text))) if csv_text else []
    if not rows:
        warnings.append("采购清单.csv 没有数据行（该资产无 B 类件）")
    subtotal_sum = 0.0
    quoted = 0
    estimated = 0
    for i, r in enumerate(rows, start=2):
        st = (r.get("报价状态") or "").strip().lower()
        if st not in VALID_QUOTE:
            errors.append(f"采购清单.csv:{i} 报价状态非法：{st!r}")
        unit = _num(r.get("单价(CNY)"))
        sub = _num(r.get("小计(CNY)"))
        if sub is None:
            errors.append(f"采购清单.csv:{i} 小计为空/非法：{r.get('小计(CNY)')!r}")
        else:
            subtotal_sum += sub
        if unit is not None and sub is not None and abs(unit - sub) > 0.01:
            # 数量 > 1 时允许 sub = unit*qty
            try:
                qty = float(r.get("数量") or 1)
            except ValueError:
                qty = 1.0
            if abs(unit * qty - sub) > 0.01:
                errors.append(f"采购清单.csv:{i} 小计 {sub} ≠ 单价×数量 {unit}×{qty}")
        src = (r.get("价格来源") or "")
        if st == "estimated":
            estimated += 1
            if any(w in src for w in ("已询价", "正式报价", "供应商报价")):
                errors.append(f"采购清单.csv:{i} 估算行却把价格来源写成询价：{src!r}")
        if st == "quoted":
            quoted += 1
            if unit is None:
                errors.append(f"采购清单.csv:{i} quote_status=quoted 但缺单价")
            sup = (r.get("供应商") or "").strip()
            if sup in ("", "—", "待询价"):
                errors.append(f"采购清单.csv:{i} quote_status=quoted 但缺供应商")
            if not (r.get("更新时间") or "").strip():
                errors.append(f"采购清单.csv:{i} quote_status=quoted 但缺更新时间")
        if not (r.get("价格来源") or "").strip():
            errors.append(f"采购清单.csv:{i} 缺价格来源")
        if not (r.get("更新时间") or "").strip():
            errors.append(f"采购清单.csv:{i} 缺更新时间")

    # 成本汇总解析
    b_m = re.search(r"`B_采购工程件`[^|]*\|[^|]*\|\s*([0-9]+(?:\.[0-9]+)?)\s*\|", md_text)
    total_m = re.search(r"\*\*合计\*\*\s*\|[^|]*\|\s*\*\*?([0-9]+(?:\.[0-9]+)?)\*\*?", md_text)
    a_m = re.search(r"`A_3D打印`[^|]*\|[^|]*\|\s*([0-9]+(?:\.[0-9]+)?)\s*\|", md_text)
    c_m = re.search(r"`C_其他件`[^|]*\|[^|]*\|\s*([0-9]+(?:\.[0-9]+)?)\s*\|", md_text)
    e_m = re.search(r"`E_PCB打样`[^|]*\|[^|]*\|\s*([0-9]+(?:\.[0-9]+)?)\s*\|", md_text)
    md_b = float(b_m.group(1)) if b_m else None
    md_total = float(total_m.group(1)) if total_m else None
    md_a = float(a_m.group(1)) if a_m else None
    md_c = float(c_m.group(1)) if c_m else None
    md_e = float(e_m.group(1)) if e_m else None
    if md_b is None or md_total is None:
        errors.append("成本汇总.md 缺少可解析的 B 行小计或合计行")
    else:
        if abs(round(subtotal_sum, 2) - md_b) > 0.01:
            errors.append(f"采购清单小计 {round(subtotal_sum, 2)} ≠ 成本汇总 B 行小计 {md_b}")
        parts_sum = sum(x for x in (md_a, md_c, md_e) if x is not None)
        if md_a is not None and abs(round(parts_sum + md_b, 2) - md_total) > 0.01:
            errors.append(f"汇总合计 {md_total} ≠ A+B+C+E {round(parts_sum + md_b, 2)}")
        if "pass" not in md_text:
            errors.append("成本汇总.md 缺一致性校验 pass 记录")
    if "免责声明" not in md_text or "未向供应商询价" not in md_text:
        errors.append("成本汇总.md 缺免责声明（参考估价/未询价）")

    lines = bom_json.get("lines") if isinstance(bom_json, dict) else None
    if not isinstance(lines, list):
        errors.append("采购清单.bom.json 缺 lines 数组")
        lines = []
    if len(lines) != len(rows):
        errors.append(f"bom.json 行数 {len(lines)} ≠ CSV 行数 {len(rows)}")
    for i, ln in enumerate(lines):
        for k in BOM_FIELDS:
            if k not in ln:
                errors.append(f"bom.json[{i}] 缺字段 {k}")
        if ln.get("quote_status") == "quoted" and (ln.get("unit_price") is None or not ln.get("supplier")):
            errors.append(f"bom.json[{i}] quoted 但缺 unit_price/supplier")

    info.update({
        "pass": not errors,
        "rows": len(rows),
        "csv_subtotal_sum": round(subtotal_sum, 2),
        "cost_summary_b": md_b,
        "cost_summary_total": md_total,
        "quoted": quoted,
        "estimated": estimated,
        "errors": errors,
        "warnings": warnings,
    })
    return info


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="成本一致性校验（PC-45）")
    ap.add_argument("--asset", default="", help="deliverables/<asset>，自动找 *-B_采购工程件-*.zip")
    ap.add_argument("--b-zip", default="", help="直接指定 B 包 zip")
    args = ap.parse_args(argv)
    zpath = Path(args.b_zip) if args.b_zip else None
    if zpath is None:
        if not args.asset:
            ap.error("请给 --asset 或 --b-zip")
        adir = ROOT / "deliverables" / args.asset
        cands = sorted(adir.glob(f"{args.asset}-B_采购工程件-*.zip")) if adir.is_dir() else []
        if not cands:
            print(json.dumps({"pass": False, "error": f"找不到 B 包 zip：{adir}"}, ensure_ascii=False, indent=2))
            return 1
        zpath = cands[-1]
    res = check_b_zip(zpath)
    print(json.dumps(res, ensure_ascii=False, indent=2))
    return 0 if res["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
