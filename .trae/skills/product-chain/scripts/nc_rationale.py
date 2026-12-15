"""C12 · 逐脚 NC 理由：把 unplaced[] 的“引脚组”展开成每一脚。

背景：网表里 8 个 NC 焊盘已有理由，但 `unplaced[]` 还是 "25-64" / "8-14" / "7,8"
这种引脚组；改版或打样时没人知道某个具体脚为什么没接。本脚本把每组展开成逐脚，
每脚给且只给三类理由之一：
  - 悬空       ：不接，固件不配置
  - 接固定电平 ：上拉/下拉/接电源或地
  - 内部复用   ：与已建模引脚同域，或并入某个功能组

**不伪造 datasheet**：U1 的 25–64 是模型编号（不是 LQFP-64 物理脚位），
逐脚映射仍属 A2 gap；本表保证“每一脚都有理由”，不保证“脚名与厂商 datasheet 一致”。

用法（chain.py 在 pcb 之后调用）：
  python nc_rationale.py --netlist work/atlas4/pcb/netlist.json \
      --out work/atlas4/pcb/nc --docs output/drone-full/docs
"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

CLASS_ENUM = ("悬空", "接固定电平", "内部复用")

# 逐脚表：只对 unplaced 的组展开；脚名是“模型编号 + 功能组”，不是 datasheet 脚位
PIN_TABLE = {
    "U1": {
        "package": "LQFP-64(简化/引脚组合并)",
        "pins": {str(i): {"name": "GPIO/ADC/备用（模型编号）", "class": "悬空",
                          "reason": "未引出；固件不配置，双层板避免大量空焊盘"}
                 for i in range(25, 65)},
        "note": "模型编号 25–64 与真实 LQFP-64 物理脚位未逐脚映射（A2 gap）；"
                "真实脚名/复位态需按 datasheet 另行核对。",
    },
    "U2": {
        "package": "LGA-14(简化)",
        "pins": {
            "8": {"name": "VDDIO", "class": "内部复用",
                  "reason": "本模型与 VDD 同域（VDD33）；真实板必须单独供电并单独去耦"},
            "9": {"name": "INT2", "class": "悬空", "reason": "未使用中断 2；固件只读 INT1"},
            "10": {"name": "FSYNC", "class": "悬空", "reason": "未使用帧同步；I2C/SPI 模式下不需要"},
            **{str(i): {"name": "保留", "class": "悬空", "reason": "器件保留脚，按 datasheet 不接"}
               for i in range(11, 15)},
        },
        "note": "简化封装只引出 7 个功能脚；VDDIO 同域是建模假设。",
    },
    "U3": {
        "package": "LGA-8(简化)",
        "pins": {
            "7": {"name": "VDDIO", "class": "内部复用",
                  "reason": "本模型与 VDD 同域（VDD33）；真实板需单独去耦"},
            "8": {"name": "INT", "class": "悬空", "reason": "未使用气压计中断；固件轮询"},
        },
        "note": "简化封装只引出 6 脚；VDDIO 同域是建模假设。",
    },
    "U4": {
        "package": "SOIC-8-1EP（EP 焊盘未落铜）",
        "pins": {
            "9": {"name": "EP（暴露热焊盘）", "class": "接固定电平",
                  "reason": "EP 应接功率地 GND；本版 EP 铜不落（居中会封死 8 个脚的逃逸通道），"
                            "只保留钢网开窗，热焊盘与 GND 过孔阵列留待 4 层版"},
        },
        "note": "EP 是封装焊盘不是引脚，与 8 个功能脚同属 SOIC-8-1EP。",
    },
}


def parse_pins(spec: str) -> list:
    out = []
    for part in str(spec).replace("，", ",").split(","):
        part = part.strip()
        if not part:
            continue
        if "-" in part:
            a, b = part.split("-", 1)
            out.extend(str(i) for i in range(int(a), int(b) + 1))
        else:
            out.append(part)
    return out


def build(nl: dict) -> tuple:
    entries = []
    errors = []
    nc = nl.get("nc") or []
    for p in nc:
        entries.append({"ref": p.get("ref"), "pin": str(p.get("pin")), "name": p.get("name"),
                        "kind": "nc_pad", "class": "悬空",
                        "reason": p.get("reason") or "未给理由",
                        "x": p.get("x"), "y": p.get("y")})
        if not p.get("reason"):
            errors.append(f'{p.get("ref")}.{p.get("pin")} 缺理由')

    for u in nl.get("unplaced") or []:
        ref = u.get("ref")
        table = (PIN_TABLE.get(ref) or {}).get("pins") or {}
        pins = parse_pins(u.get("pins"))
        if not pins:
            errors.append(f"{ref} unplaced 引脚组无法解析：{u.get('pins')}")
            continue
        for pin in pins:
            info = table.get(pin)
            if not info:
                errors.append(f"{ref}.{pin} 未登记逐脚理由")
                entries.append({"ref": ref, "pin": pin, "name": u.get("name"),
                                "kind": "unplaced", "class": "", "reason": ""})
                continue
            entries.append({"ref": ref, "pin": pin, "name": info["name"], "kind": "unplaced",
                            "class": info["class"], "reason": info["reason"]})
        if len(pins) != len(table):
            errors.append(f"{ref} 展开 {len(pins)} 脚，但逐脚表有 {len(table)} 条")

    for e in entries:
        if e["class"] not in CLASS_ENUM:
            errors.append(f'{e["ref"]}.{e["pin"]} 分类非法：{e["class"]!r}')

    by = {c: sum(1 for e in entries if e["class"] == c) for c in CLASS_ENUM}
    return entries, errors, by


def render_md(rep: dict) -> str:
    s = rep["summary"]
    lines = ["# 逐脚 NC 理由（C12）", "",
             f'> 生成于 {rep["generated_at"]} · 结论 **{"pass" if s["pass"] else "fail"}**', "",
             f'- NC 焊盘：{s["nc_pads"]} 脚 · 未落焊盘：{s["unplaced_pins"]} 脚 · 合计 {s["total"]} 脚',
             f'- 分类：' + " / ".join(f"{k} {v}" for k, v in s["by_class"].items()), "",
             "> 口径：**每一脚都有理由 ≠ 每一脚都核对过 datasheet**。U1 的 25–64 是模型编号，"
             "真实 LQFP-64 物理脚位仍属 A2 gap。", "",
             "## 1. NC 焊盘（有铜、不接网络）", "",
             "| 位号 | 脚 | 名称 | 类别 | 理由 |", "|---|---|---|---|---|"]
    for e in rep["items"]:
        if e["kind"] != "nc_pad":
            continue
        lines.append(f'| {e["ref"]} | {e["pin"]} | {e["name"]} | {e["class"]} | {e["reason"]} |')
    lines += ["", "## 2. 未落焊盘的脚（逐脚）", "",
              "| 位号 | 脚 | 名称 | 类别 | 理由 |", "|---|---|---|---|---|"]
    for e in rep["items"]:
        if e["kind"] != "unplaced":
            continue
        lines.append(f'| {e["ref"]} | {e["pin"]} | {e["name"]} | {e["class"]} | {e["reason"]} |')
    if s["errors"]:
        lines += ["", "## 3. 未通过项", ""] + [f"- {x}" for x in s["errors"]]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="逐脚 NC 理由")
    ap.add_argument("--netlist", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    nl = load_json(os.path.abspath(args.netlist))
    entries, errors, by = build(nl)
    nc_pads = sum(1 for e in entries if e["kind"] == "nc_pad")
    unplaced = sum(1 for e in entries if e["kind"] == "unplaced")
    summary = {"total": len(entries), "nc_pads": nc_pads, "unplaced_pins": unplaced,
               "by_class": by, "errors": errors,
               "pass": bool(entries) and not errors and nc_pads == len(nl.get("nc") or [])}
    rep = {"schema": "productchain/nc@1", "generated_at": now_iso(),
           "netlist": os.path.abspath(args.netlist), "items": entries,
           "summary": summary,
           "classes": {"悬空": "不接，固件不配置", "接固定电平": "上拉/下拉/接电源或地",
                       "内部复用": "与已建模引脚同域或并入功能组"},
           "notes": ["U1 25–64 为模型编号，非 datasheet 物理脚位（A2 gap）",
                     "“接固定电平”当前没有 NC/未落焊盘脚使用：BOOT0/NRST 已落焊盘并接网络"]}
    out = ensure_dir(os.path.abspath(args.out))
    save_json(os.path.join(out, "nc_rationale.json"), rep)
    md = render_md(rep)
    open(os.path.join(out, "NC.md"), "w", encoding="utf-8").write(md)
    if args.docs:
        docs = ensure_dir(os.path.abspath(args.docs))
        open(os.path.join(docs, "NC.md"), "w", encoding="utf-8").write(md)
    print(json.dumps({"pass": summary["pass"], "total": summary["total"],
                      "nc_pads": nc_pads, "unplaced_pins": unplaced,
                      "by_class": by, "errors": errors}, ensure_ascii=False, indent=2))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
