"""步骤 3：元件四向一致性审计（符号 / 封装 / 3D / 料号）。

零件的错误往往不是"画错"，而是"对不上"：符号 8 脚、封装 8 焊盘，但编号映射错位，
或者料号已停产。本步骤把 parts.json 当作唯一主键，逐项核对。
"""

from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

from pcb_common import load_json, save_json

ACTIVE_STATES = {"active", "preferred", "nrnd", "not recommended"}


def find_block(text: str, start: int):
    """从 start 处的 '(' 开始做括号配对，返回块文本（跳过字符串内的括号）。"""
    depth = 0
    in_str = False
    i = start
    while i < len(text):
        ch = text[i]
        if in_str:
            if ch == '"' and text[i - 1] != "\\":
                in_str = False
        elif ch == '"':
            in_str = True
        elif ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0:
                return text[start:i + 1]
        i += 1
    return text[start:]


def symbol_pin_count(path: Path, name: str | None):
    text = path.read_text(encoding="utf-8", errors="replace")
    block = text
    matched = False
    if name:
        m = re.search(r'\(symbol\s+"' + re.escape(name) + r'"', text)
        if m:
            block = find_block(text, m.start())
            matched = True
    return len(re.findall(r"\(pin\s", block)), matched


def footprint_pad_count(path: Path):
    """铜焊盘编号去重计数。

    KiCad 官方封装里同一个焊盘可能出现多条 (pad ...) 记录（钢网窗口、掩膜、EP 的多块
    钢网），按原始 (pad 计数会把 1 个 EP 算成 5 个；这里只数「有铜层且非 np_thru_hole」
    的唯一编号，与符号引脚数才是同一口径。
    """
    text = path.read_text(encoding="utf-8", errors="replace")
    nums: list[str] = []
    for m in re.finditer(r"\(pad\s", text):
        block = find_block(text, m.start())
        head = re.match(r'\(pad\s+"?([^\s")]*)', block)
        if not head:
            continue
        num = head.group(1)
        if "np_thru_hole" in block[:80]:
            continue
        if "F.Cu" not in block and "B.Cu" not in block and "*.Cu" not in block \
                and "F&B.Cu" not in block:
            continue
        nums.append(num)
    return len(sorted(set(nums))), sorted(set(nums))


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--parts", required=True, help="parts.json：料号 + 符号/封装/3D 路径")
    ap.add_argument("--base", default=None, help="相对路径基准，默认取 parts.json 所在目录")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    parts_path = Path(args.parts).resolve()
    base = Path(args.base).resolve() if args.base else parts_path.parent
    data = load_json(parts_path)
    items = data.get("parts", data if isinstance(data, list) else [])

    violations = []
    checked = []

    for item in items:
        ref = item.get("ref", "?")
        row = {"ref": ref, "ok": True, "issues": []}

        def bad(rule_id, actual, required, hint):
            row["ok"] = False
            row["issues"].append(rule_id)
            violations.append({
                "id": rule_id, "ref": ref, "actual": actual,
                "required": required, "hint": hint, "severity": "hard",
            })

        for field in ("mpn", "footprint"):
            if not item.get(field):
                bad("lib.missing_field", "null", field, f"{ref} 缺少 {field}，无法追溯到具体料号")

        fp_path = base / item["footprint"] if item.get("footprint") else None
        if fp_path and not fp_path.exists():
            bad("lib.footprint_missing", str(item["footprint"]), "exists",
                "封装文件不存在：先 vendor 进仓库，别引用个人库路径")

        sym_info = None
        if item.get("symbol"):
            sym_path = base / item["symbol"]
            if not sym_path.exists():
                bad("lib.symbol_missing", str(item["symbol"]), "exists", "符号文件不存在")
            else:
                pins, matched = symbol_pin_count(sym_path, item.get("symbol_name"))
                if item.get("symbol_name") and not matched:
                    bad("lib.symbol_name_missing", item["symbol_name"], "defined",
                        "符号名在库文件中找不到，可能改名但未同步")
                sym_info = pins

        fp_info = None
        if fp_path and fp_path.exists():
            pads, numbers = footprint_pad_count(fp_path)
            fp_info = pads
            if pads == 0:
                bad("lib.footprint_empty", 0, "> 0", "封装没有任何焊盘")

        declared = item.get("pins")
        if declared is not None:
            if sym_info is not None and declared != sym_info:
                bad("lib.pin_mismatch", f"symbol={sym_info} declared={declared}",
                    "equal", "符号引脚数与声明不一致")
            if fp_info is not None and declared != fp_info:
                bad("lib.pad_mismatch", f"footprint={fp_info} declared={declared}",
                    "equal", "封装焊盘数与声明不一致")
        elif sym_info is not None and fp_info is not None and sym_info != fp_info:
            bad("lib.pin_pad_mismatch", f"symbol={sym_info} footprint={fp_info}",
                "equal", "符号与封装数量不一致，贴片会错位")

        if item.get("model"):
            model_path = base / item["model"]
            if not model_path.exists():
                row["issues"].append("lib.model_missing")
                violations.append({
                    "id": "lib.model_missing", "ref": ref,
                    "actual": item["model"], "required": "exists",
                    "hint": "3D 模型缺失：装配干涉检查会被跳过", "severity": "soft",
                })

        stock, moq = item.get("stock"), item.get("moq", 1)
        if stock is not None and moq is not None and stock < moq:
            severity = "hard" if not item.get("alternates") else "soft"
            violations.append({
                "id": "sourcing.insufficient_stock", "ref": ref,
                "actual": f"{stock} < {moq}", "required": f"stock >= {moq}",
                "hint": "库存不足；补替代料或换料号", "severity": severity,
            })
            if severity == "hard":
                row["ok"] = False

        lifecycle = (item.get("lifecycle") or "active").lower()
        if lifecycle in ("eol", "obsolete", "discontinued"):
            bad("sourcing.eol", lifecycle, "active/nrnd", "料号已停产，量产前必须换料")
        elif lifecycle not in ACTIVE_STATES:
            violations.append({
                "id": "sourcing.unknown_lifecycle", "ref": ref,
                "actual": lifecycle, "required": "active/nrnd",
                "hint": "生命周期状态未知，按 active 处理会掩盖风险", "severity": "soft",
            })

        row["symbol_pins"] = sym_info
        row["footprint_pads"] = fp_info
        checked.append(row)

    hard = [v for v in violations if v.get("severity") == "hard"]
    report = {
        "stage": "lib_audit",
        "parts": len(items),
        "checked": checked,
        "violations": violations,
        "counts": {"hard": len(hard), "soft": len(violations) - len(hard)},
        "pass": not hard,
    }
    save_json(args.out, report)
    print(json.dumps({"stage": "lib_audit", "pass": report["pass"], "counts": report["counts"]},
                     ensure_ascii=False, indent=2))
    raise SystemExit(0 if report["pass"] else 1)


if __name__ == "__main__":
    main()