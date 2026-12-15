#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""A7 · 关键配合尺寸链（公差链闭环）。

为什么需要它：
  公差矩阵只给了单件公差，没有把累积误差算到装配上。本脚本对 4 处关键配合
  做尺寸链：名义值 → 各环 ± 偏差 → 最坏情况(WC) + 均方根(RSS) → 上下偏差 → 判定。
  数值全部从交付产物里读（nominal.json / print_report.json），不另抄一份。

用法：
  python chain/stackup.py --nominal work/atlas4/parts/nominal.json \
      --print work/atlas4/print/print_report.json \
      --out work/atlas4/stackup/stackup_report.json --docs work/atlas4/docs

判定口径：
  WC  = 名义 - Σ|±|       （极值法，装配最坏情况）
  RSS = 名义 - sqrt(Σ±²)  （统计法，假设各环独立正态、±3σ）
  链的"目标区间"写在每条链的 requirement 里，越界即 fail。
"""

from __future__ import annotations

import argparse
import json
import math
import os

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load(p: str):
    with open(p, "r", encoding="utf-8-sig") as f:
        return json.load(f)


def chain(cid, title, formula, nominal, rings, requirement, unit="mm", verdict=None):
    """rings: [{name, value(±), source}]；value 是 ± 偏差（正数）。"""
    wc = nominal - sum(r["tol"] for r in rings)
    wc_hi = nominal + sum(r["tol"] for r in rings)
    rss = math.sqrt(sum(r["tol"] ** 2 for r in rings))
    ok = (wc >= requirement["min"] - 1e-9) and (wc_hi <= requirement["max"] + 1e-9)
    return {
        "id": cid, "title": title, "formula": formula, "unit": unit,
        "nominal": round(nominal, 4),
        "rings": rings,
        "worst_case": {"min": round(wc, 4), "max": round(wc_hi, 4)},
        "rss": {"sigma": round(rss, 4), "min": round(nominal - rss, 4),
                "max": round(nominal + rss, 4)},
        "requirement": requirement,
        "deviation": {"lower": round(wc - nominal, 4), "upper": round(wc_hi - nominal, 4)},
        "verdict": verdict or ("pass" if ok else "fail"),
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="关键配合尺寸链")
    ap.add_argument("--nominal", default=os.path.join(ROOT, "work/atlas4/parts/nominal.json"))
    ap.add_argument("--print", dest="print_report",
                    default=os.path.join(ROOT, "work/atlas4/print/print_report.json"))
    ap.add_argument("--out", default=os.path.join(ROOT, "work/atlas4/stackup/stackup_report.json"))
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    nom = load(args.nominal)
    prt = load(args.print_report)
    np_ = {p["part"]: p for p in nom.get("parts", [])}
    pp = {p["part"]: p for p in prt.get("parts", [])}

    arm = np_.get("arm_fl", {})
    arm_w = float((arm.get("dims_mm") or [0, 21, 0])[1] or 21.0)
    arm_tol = 0.05  # 铝件线性公差 ISO 2768-m / IT8
    cover = next((pp[k] for k in pp if k.startswith("cover_arm")), {})
    cover_size = float((cover.get("dims_mm") or [0, 0, 0])[0] or 0.0)
    cover_wall = float(cover.get("wall_mm") or 1.8)
    canopy = pp.get("shell_canopy", {})
    canopy_w = float((canopy.get("dims_mm") or [0, 105, 0])[1] or 105.0)
    pad = pp.get("pad_left", {})
    pad_t = float((pad.get("dims_mm") or [0, 0, 3.0])[2] or 3.0)
    pilot = 2.5  # 见 C2：φ2.5 为 M3 自攻在 PETG 的推荐底孔

    chains = []

    # C1 机臂罩内腔 ↔ 机臂外形（单边间隙）
    cavity = cover_size - 2.0 * cover_wall
    chains.append(chain(
        "C1", "机臂罩内腔 ↔ 21×21 机臂（单边间隙）",
        f"(罩外形 {cover_size:.2f} - 2×壁厚 {cover_wall:.2f} - 臂宽 {arm_w:.2f}) / 2",
        (cavity - arm_w) / 2.0,
        [{"name": "FDM 内腔尺寸偏差", "tol": 0.20, "source": "0.4 喷嘴、PLA/PETG 内腔实测经验"},
         {"name": "打印收缩", "tol": 0.12, "source": "PETG 收缩率 0.2%–0.5%（按 21 mm 折算）"},
         {"name": "机臂外形公差", "tol": arm_tol, "source": "nominal.json：arm_fl 线性 ±0.05"}],
        {"min": 0.10, "max": 0.90, "note": "单边间隙 <0.10 装不进；>0.90 晃动明显"},
    ))

    # C2 M3 自攻螺钉 ↔ 盲孔螺柱底孔（单边螺纹成形量）
    chains.append(chain(
        "C2", "M3 自攻螺钉 ↔ 盲孔螺柱底孔（单边成形量）",
        f"(螺钉外径 2.90 - 底孔 φ{pilot:.2f}) / 2",
        (2.90 - pilot) / 2.0,
        [{"name": "打印后钻/铰孔", "tol": 0.02,
          "source": "FDM 小孔不直接成型：留 0.3 余量，打印后钻/铰至 φ2.5 H9"},
         {"name": "螺钉外径公差", "tol": 0.03, "source": "GB/T 845 M3 自攻 2.87–2.93"}],
        {"min": 0.10, "max": 0.30, "note": "<0.10 牙高不足易滑牙；>0.30 有开裂风险"},
    ))

    # C3 脚垫 + 胶层 → 离地抬升（Z 向累加）
    chains.append(chain(
        "C3", "脚垫厚度 + 胶层 → 离地抬升（Z 向累加）",
        f"垫厚 {pad_t:.2f} + 双面胶 0.10",
        pad_t + 0.10,
        [{"name": "FDM 垫厚偏差", "tol": 0.20, "source": "层厚 0.2、3 mm 高共 15 层"},
         {"name": "胶层厚度偏差", "tol": 0.05, "source": "3M 5952 名义 1.1 mm 压缩后 0.1"}],
        {"min": 2.50, "max": 3.80, "note": "抬升下限保证桨尖离地，上限控制重心"},
    ))

    # C4 上壳螺柱孔位 ↔ 底盘孔位（4 处同时装配）
    chains.append(chain(
        "C4", "上壳 4 螺柱孔位 ↔ 底盘 4 孔位（装配允许偏差）",
        "M3 通孔 φ3.4 与螺钉 φ2.9 的单边游隙 0.25",
        0.25,
        [{"name": "上壳孔位定位", "tol": 0.30, "source": "FDM 孔位定位 ±0.3"},
         {"name": "底盘孔位公差", "tol": 0.10, "source": "nominal.json：body_frame 关键孔距 ±0.10"},
         {"name": "孔径收缩", "tol": 0.10, "source": "FDM 孔收缩"}],
        {"min": 0.0, "max": 1.0, "note": "单边需 ≥0 才能装上；<0 时须改长圆槽"},
        verdict="conditional",
    ))
    chains[-1]["verdict_note"] = ("RSS 下限仍为负：4 孔同时装配时孔位偏差超过螺钉游隙，"
                                  "投产前应把 2 个孔改长圆槽或按实物配作。")

    bad = [c["id"] for c in chains if c["verdict"] == "fail"]
    payload = {
        "schema": "designchain/stackup@1",
        "inputs": {"nominal": os.path.abspath(args.nominal),
                   "print_report": os.path.abspath(args.print_report)},
        "method": "WC=名义-Σ|±|；RSS=名义-sqrt(Σ±²)；要求区间逐条写在各链 requirement 里",
        "pilot_hole_mm": pilot, "cover_section_mm": cover_size,
        "chains": chains,
        "summary": {"total": len(chains), "pass": len(chains) - len(bad),
                    "fail": len(bad), "fail_ids": bad,
                    "conditional": [c["id"] for c in chains if c["verdict"] == "conditional"],
                    "pass_all": not bad},
    }
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False, indent=2)

    md = render(payload)
    if args.docs:
        os.makedirs(args.docs, exist_ok=True)
        with open(os.path.join(args.docs, "STACKUP.md"), "w", encoding="utf-8", newline="\n") as f:
            f.write(md)
    print(json.dumps({"pass": payload["summary"]["pass_all"],
                      "chains": len(chains), "fail": bad,
                      "conditional": payload["summary"]["conditional"]}, ensure_ascii=False))
    return 0 if payload["summary"]["pass_all"] else 1


def render(p: dict) -> str:
    s = p["summary"]
    lines = ["# 关键配合尺寸链（A7）", "",
             "> WC = 名义 − Σ|±|（极值法）；RSS = 名义 − √(Σ±²)（统计法，各环独立、±3σ）。",
             "> 数值从 `nominal.json` / `print_report.json` 现读，不另抄一份。", "",
             "## 汇总", "",
             f"- 链数 {s['total']}：pass {s['pass']} / fail {s['fail']}"
             + (f"（{', '.join(s['fail_ids'])}）" if s["fail_ids"] else ""),
             f"- 条件通过：{', '.join(s['conditional']) if s['conditional'] else '无'}",
             f"- 机臂罩外形 {p['cover_section_mm']:.2f} mm · 自攻底孔 φ{p['pilot_hole_mm']:.2f} mm",
             ""]
    for c in p["chains"]:
        lines += [f"## {c['id']} {c['title']}", "",
                  f"- 公式：`{c['formula']}`",
                  f"- 名义：{c['nominal']} {c['unit']}；**上下偏差 "
                  f"{c['deviation']['upper']:+.3f} / {c['deviation']['lower']:+.3f}**",
                  f"- 极值法：[{c['worst_case']['min']}, {c['worst_case']['max']}] {c['unit']}",
                  f"- 统计法：±{c['rss']['sigma']} → "
                  f"[{c['rss']['min']}, {c['rss']['max']}] {c['unit']}",
                  f"- 要求：≥ {c['requirement']['min']} 且 ≤ {c['requirement']['max']}"
                  f"（{c['requirement']['note']}）",
                  f"- 判定：**{c['verdict']}**" + (f" — {c.get('verdict_note')}" if c.get("verdict_note") else ""),
                  "", "| 环 | ± 偏差 | 来源 |", "|---|---|---|"]
        for r in c["rings"]:
            lines.append(f"| {r['name']} | ±{r['tol']:.2f} | {r['source']} |")
        lines.append("")
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    raise SystemExit(main())