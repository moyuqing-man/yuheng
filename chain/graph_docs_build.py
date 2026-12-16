#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""从 model.graph.json 生成工程总览文档（PC-09「文档从图生成」，不复制模板）。

用法：python chain/graph_docs_build.py --graph work/gauss/model.graph.json --out output/gauss-full/docs/MODEL_GRAPH.md
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

PHASE_LABEL = {"whole": "L1/L2 整体形态与学科评估", "layout": "L3 总布局",
               "module": "L4 模块", "part": "L5 零件"}


def _cell(x: Any) -> str:
    if x is None:
        return "—"
    if isinstance(x, (dict, list)):
        s = json.dumps(x, ensure_ascii=False, separators=(",", ":"))
    else:
        s = str(x)
    return s.replace("|", "\\|").replace("\n", " ")[:240]


def _fmt_bbox(bb: Any) -> str:
    if isinstance(bb, list) and len(bb) == 3:
        return "×".join(f"{float(x):.1f}" for x in bb)
    if isinstance(bb, dict) and isinstance(bb.get("min"), list) and isinstance(bb.get("max"), list):
        try:
            d = [float(bb["max"][i]) - float(bb["min"][i]) for i in range(3)]
            return "×".join(f"{x:.1f}" for x in d)
        except Exception:
            return _cell(bb)
    return "—"


def render(graph: dict[str, Any]) -> str:
    pj = graph.get("project") or {}
    out: list[str] = []
    out.append(f"# 整机与零件图（Model Graph · {pj.get('name') or pj.get('sku') or '—'}）")
    out.append("")
    out.append(f"- 项目：`{pj.get('sku','—')}` · 品类：`{pj.get('profile','—')}` · 单位：{pj.get('units','mm')} · 版本：{pj.get('version','v1')}")
    meta = graph.get("meta") or {}
    out.append(f"- 来源：spec `{meta.get('source_spec','—')}` + split `{meta.get('source_split','—')}`；迁移模式：**{'是' if meta.get('migrated') else '否'}**")
    out.append("- 本文档由 `model.graph.json` 自动生成（不手改）；门禁 G8/G9/G12/G13 均以该图为判定输入。")
    out.append("")

    # 1 学科评估（L2）
    out += ["## 1 学科评估（L2 · 整体先行 whole）", ""]
    discs = [d for d in graph.get("disciplines") or [] if isinstance(d, dict)]
    if discs:
        out += ["| 编号 | 学科 | 指标 | 值 | 单位 | 阈值 | 真值等级 | 阶段 | 状态 | 证据 |",
                "|---|---|---|---|---|---|---|---|---|---|"]
        for d in discs:
            out.append(f"| `{d.get('id')}` | {_cell(d.get('category'))} | {_cell(d.get('metric'))} | "
                       f"{_cell(d.get('value'))} | {_cell(d.get('unit'))} | {_cell(d.get('threshold'))} | "
                       f"{_cell(d.get('truth_level'))} | {_cell(d.get('phase'))} | {_cell(d.get('status'))} | "
                       f"{_cell(d.get('evidence'))} |")
    else:
        out.append("_（图中没有 discipline 节点：G8 整体先行门禁会报 WHOLE_DISCIPLINE_MISSING）_")
    out.append("")

    # 2 模块顺序（L1 → L4）
    out += ["## 2 模块与阶段顺序（L1 → L3 → L4）", ""]
    mods = [m for m in graph.get("modules") or [] if isinstance(m, dict)]
    rank = {"whole": 0, "layout": 1, "module": 2, "part": 3}
    mods.sort(key=lambda m: (rank.get(str(m.get("phase")), 9), str(m.get("id") or "")))
    if mods:
        out += ["| 编号 | 名称 | 阶段 | 父节点 | 依赖 | 状态 |", "|---|---|---|---|---|---|"]
        for m in mods:
            out.append(f"| `{m.get('id')}` | {_cell(m.get('name'))} | {_cell(m.get('phase'))} | "
                       f"{_cell(m.get('parent'))} | {_cell('、'.join(m.get('depends_on') or []))} | "
                       f"{_cell(m.get('status'))} |")
    else:
        out.append("_（无模块）_")
    out.append("")

    # 3 零件清单（L5）
    out += ["## 3 零件清单（L5）", ""]
    parts = [p for p in graph.get("parts") or [] if isinstance(p, dict)]
    if parts:
        out += ["| 编号 | 名称 | 角色 | 工艺 | 材料 | 包围盒 mm | 体积 mm³ | 质量 g | 父节点 | 几何引用 |",
                "|---|---|---|---|---|---|---|---|---|---|"]
        for p in parts:
            g = p.get("geometry_ref")
            if isinstance(g, dict):
                g = "、".join(f"{k}:{v}" for k, v in g.items())
            out.append(f"| `{p.get('id')}` | {_cell(p.get('name'))} | {_cell(p.get('role'))} | "
                       f"{_cell(p.get('process'))} | {_cell(p.get('material'))} | {_fmt_bbox(p.get('bbox'))} | "
                       f"{_cell(p.get('volume'))} | {_cell(p.get('mass'))} | {_cell(p.get('parent'))} | {_cell(g)} |")
    else:
        out.append("_（无零件）_")
    out.append("")

    # 4 连接与接口
    out += ["## 4 连接与接口（joints）", ""]
    joints = [j for j in graph.get("joints") or [] if isinstance(j, dict)]
    if joints:
        out += ["| 编号 | 类型 | A 端（件/特征） | B 端（件/特征） | 特征 | 配合 | 预紧 | 紧固件 | 工具 | 顺序 |",
                "|---|---|---|---|---|---|---|---|---|---|"]
        for j in joints:
            a = j.get("a") if isinstance(j.get("a"), dict) else {}
            b = j.get("b") if isinstance(j.get("b"), dict) else {}
            feats = "；".join(str(f.get("type")) for f in (j.get("features") or []) if isinstance(f, dict))
            fit = j.get("fit") if isinstance(j.get("fit"), dict) else {}
            fit_s = f"{fit.get('kind','—')} {fit.get('value','')}{fit.get('unit','')}".strip()
            out.append(f"| `{j.get('id')}` | {_cell(j.get('type'))} | {_cell(a.get('part'))}/{_cell(a.get('feature'))} | "
                       f"{_cell(b.get('part'))}/{_cell(b.get('feature'))} | {_cell(feats)} | {_cell(fit_s)} | "
                       f"{_cell(j.get('preload'))} | {_cell(j.get('fastener_ref'))} | {_cell(j.get('tool'))} | "
                       f"{_cell(j.get('sequence_hint'))} |")
    else:
        out.append("_（无 joint：多零件装配必须在图中声明连接；G9/G12 会报 JOINT_MISSING 或 JOINT_ORPHAN_PART）_")
    out.append("")

    # 5 工况与验证
    out += ["## 5 工况与验证", ""]
    lcs = [l for l in graph.get("loadcases") or [] if isinstance(l, dict)]
    vers = [v for v in graph.get("verifications") or [] if isinstance(v, dict)]
    out += ["### 5.1 工况（loadcases）", ""]
    if lcs:
        out += ["| 编号 | 类型 | 目标 | 参数 |", "|---|---|---|---|"]
        for l in lcs:
            t = l.get("target") if isinstance(l.get("target"), dict) else {}
            out.append(f"| `{l.get('id')}` | {_cell(l.get('type'))} | {_cell(t.get('kind'))}:{_cell(t.get('id'))} | {_cell(l.get('params'))} |")
    else:
        out.append("_（无工况）_")
    out += ["", "### 5.2 验证（verifications）", ""]
    if vers:
        out += ["| 编号 | 目标 | 类型 | 判据 | 结果 | pass | 真值等级 | 假设 |", "|---|---|---|---|---|---|---|---|"]
        for v in vers:
            t = v.get("target") if isinstance(v.get("target"), dict) else {}
            out.append(f"| `{v.get('id')}` | {_cell(t.get('kind'))}:{_cell(t.get('id'))} | {_cell(v.get('kind'))} | "
                       f"{_cell(v.get('criteria'))} | {_cell(v.get('result'))} | {_cell(v.get('pass'))} | "
                       f"{_cell(v.get('truth_level'))} | {_cell('；'.join(v.get('assumptions') or []))} |")
    else:
        out.append("_（无验证项）_")
    out.append("")

    # 6 交付路由
    out += ["## 6 交付路由（deliverable_items）", ""]
    dlv = [d for d in graph.get("deliverable_items") or [] if isinstance(d, dict)]
    if dlv:
        out += ["| 编号 | 归属节点 | 交付包 | 数量 | 原因/替代（C 包） | 证据 |", "|---|---|---|---|---|---|"]
        for d in dlv:
            c_note = ""
            if d.get("package") == "C_其他件":
                c_note = f"原因：{d.get('reason','')}；替代：{d.get('alternative','')}"
            out.append(f"| `{d.get('id')}` | `{d.get('ref')}` | {_cell(d.get('package'))} | {_cell(d.get('qty'))} | "
                       f"{_cell(c_note)} | {_cell(d.get('evidence'))} |")
    else:
        out.append("_（无交付路由：G12 会报 UNROUTED_PART）_")
    out.append("")

    out += ["## 7 追溯说明", "",
            "- 任何 G8/G9/G12/G13 违规都带 `node_id`，可在本图中按编号回溯到节点；",
            "- 删除/缺失的 joint 或 discipline 会导致对应门禁失败并指出缺失类别/引用节点；",
            "- 迁移来源的连接/学科在 `status`/`evidence` 中标注为 inferred/gap，不冒充真实设计或实测。", ""]
    return "\n".join(out)


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="从 model.graph.json 生成工程总览文档（PC-09）")
    ap.add_argument("--graph", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args(argv)
    gp = Path(args.graph)
    if not gp.is_file():
        print(json.dumps({"pass": False, "error": f"graph 不存在：{args.graph}"}, ensure_ascii=False))
        return 1
    graph = json.loads(gp.read_text(encoding="utf-8-sig"))
    md = render(graph)
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(md, encoding="utf-8")
    print(json.dumps({"pass": True, "out": str(out), "chars": len(md)}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
