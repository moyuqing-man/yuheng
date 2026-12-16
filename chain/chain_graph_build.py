#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""product-chain：spec + split（+ print_report/profile）→ model.graph@1（PC-09）。

用途：让 G8/G9/G12/G13 的判定输入统一为 model.graph.json。
- 显式 discipline 节点（PC-08）直接进图；
- 旧 spec 没有手写 phase/discipline 时走迁移：按 domain 查 profile 的必做学科，用关键词
  + 验收/证据命中生成 status=gap 的迁移学科节点（evidence 指向 spec 节点；不伪造指标数值）；
- parts 来自 split（工程件 / 外观可打印件 / 采购件），joints 由「挂到主承力件（anchor）」迁移
  生成（mounted，status=inferred），不冒充真实接头设计；
- deliverable_items 按 role×material×process×尺寸 路由到 A/B/C/E，并在 D 包引用首个 joint。
"""
from __future__ import annotations

import argparse
import json
import sys
from datetime import datetime
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
import whole_first_check as wfc  # noqa: E402


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def load_json(path: Path | None) -> dict[str, Any]:
    if not path or not path.exists():
        return {}
    try:
        with path.open("r", encoding="utf-8-sig") as fh:
            data = json.load(fh)
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}


def _bbox(dims: list[float]) -> dict[str, list[float]] | None:
    if not dims or len(dims) < 3:
        return None
    try:
        dx, dy, dz = (float(dims[0]), float(dims[1]), float(dims[2]))
    except (TypeError, ValueError):
        return None
    if dx <= 0 or dy <= 0 or dz <= 0:
        return None
    return {"min": [round(-dx / 2, 2), round(-dy / 2, 2), 0.0],
            "max": [round(dx / 2, 2), round(dy / 2, 2), round(dz, 2)]}


OUTSOURCED_FUNC = ("瞄具", "电池", "屏幕", "显示", "屏", "相机", "镜头", "电机", "舵机", "桨",
                   "igbt", "电容", "模块", "传感器", "风扇", "泵", "阀", "外购")


def _route(part: dict[str, Any]) -> dict[str, str]:
    proc = str(part.get("process") or "")
    text = f"{part.get('id','')} {part.get('name','')} {part.get('material','')}".lower()
    if proc == "print":
        return {"package": "A_3D打印", "reason": "", "alternative": ""}
    if proc in ("machined", "plate", "pcb"):
        return {"package": "E_PCB" if proc == "pcb" else "B_采购工程件",
                "reason": "", "alternative": ""}
    # purchased
    if any(w in text for w in OUTSOURCED_FUNC):
        return {
            "package": "C_其他件",
            "reason": f"{part.get('name','')} 为外购功能件/总成：不能打印、不建议机加，自制不经济且难保证功能",
            "alternative": "按规格书型号采购并做来料检验；缺货选同规格替代件并复校安装接口",
        }
    return {"package": "B_采购工程件", "reason": "", "alternative": ""}


def build_graph(*, spec: dict[str, Any], split: dict[str, Any], profile: dict[str, Any],
                domain: str, sku: str, name: str, print_report: dict[str, Any] | None = None,
                spec_label: str = "", split_label: str = "") -> dict[str, Any]:
    parts: list[dict[str, Any]] = []
    seen: set[str] = set()

    def add_part(p: dict[str, Any]) -> None:
        pid = str(p.get("id") or "").strip()
        if not pid or pid in seen:
            return
        seen.add(pid)
        parts.append(p)

    # 1) 工程件
    for e in split.get("engineering") or []:
        if not isinstance(e, dict) or not e.get("part"):
            continue
        proc_raw = str(e.get("process") or "").lower()
        process = "print" if proc_raw in ("sls", "sla", "fdm", "print", "3dp") else "machined"
        dims = e.get("dims_mm") or []
        add_part({
            "id": e["part"], "name": str(e.get("label") or e["part"]), "role": "结构",
            "parent": "MOD-parts",
            "geometry_ref": {"stl": f"parts/stl/{e['part']}.stl",
                             "step": f"parts/step/{e['part']}.step"},
            "bbox": _bbox(dims),
            "volume": e.get("volume_mm3"),
            "mass": e.get("mass_g"),
            "material": str(e.get("material_label") or e.get("material") or "未指定材料"),
            "material_id": str(e.get("material") or ""),
            "process": process,
            "interfaces": [],
            "status": "designed",
            "evidence": f"split.engineering[{e['part']}] spec_node={e.get('spec_node','')}",
        })

    # 2) 外观件：优先 profile.printable（实际出件），否则 split.appearance 的 L3 子件
    pr_parts = {p.get("part"): p for p in (print_report or {}).get("parts") or [] if isinstance(p, dict)}
    printable = profile.get("printable") if isinstance(profile.get("printable"), list) else []
    if printable:
        for it in printable:
            if not isinstance(it, dict) or not it.get("part"):
                continue
            pid = it["part"]
            pr = pr_parts.get(pid) or {}
            dims = pr.get("dims_mm") or []
            add_part({
                "id": pid, "name": str(it.get("label") or pid), "role": "外壳",
                "parent": "MOD-parts",
                "geometry_ref": {"stl": f"print/stl/{pid}.stl", "step": f"print/step/{pid}.step"},
                "bbox": _bbox(dims),
                "volume": pr.get("volume_mm3"),
                "mass": pr.get("mass_g"),
                "material": str(it.get("material") or "未指定材料"),
                "material_id": str(it.get("material") or ""),
                "process": "print",
                "interfaces": [],
                "status": "designed",
                "evidence": f"profile.printable[{pid}] + print_report",
            })
    else:
        for a in split.get("appearance") or []:
            if not isinstance(a, dict):
                continue
            if a.get("level") != 3 and not str(a.get("part_id", "")).count("."):
                continue
            pid = str(a.get("part_id") or "")
            if not pid:
                continue
            add_part({
                "id": pid, "name": str(a.get("label") or pid), "role": "外壳",
                "parent": "MOD-parts",
                "geometry_ref": {"stl": f"appearance/{pid}.stl"},
                "bbox": _bbox([(a.get("bbox_norm") or [0, 0, 0, 0])[2] * 100.0,
                               (a.get("bbox_norm") or [0, 0, 0, 0])[3] * 100.0, 10.0]),
                "material": "未指定（外观件）", "material_id": "",
                "process": "print",
                "interfaces": [],
                "status": "inferred",
                "evidence": f"split.appearance[{pid}]（迁移：尺寸未换算，仅占位）",
            })

    # 3) 采购件（标准件 / 电子件 / 外购功能件）
    for it in split.get("purchased") or []:
        if not isinstance(it, dict) or not it.get("ref"):
            continue
        ref = str(it["ref"])
        nm = str(it.get("name") or ref)
        txt = f"{ref} {nm} {it.get('spec','')} {it.get('source','')}".lower()
        is_pcb = ("pcb" in ref.lower() or "pcb" in nm.lower() or "主控板" in nm
                  or "pcb_build" in str(it.get("source", "")))
        func_like = any(w in txt for w in ("瞄具", "电池", "屏", "显示", "相机", "镜头", "电机",
                                           "舵机", "桨", "igbt", "电容", "模块", "传感器", "风扇"))
        role = "电子件" if (is_pcb or func_like) else "标准件"
        process = "pcb" if is_pcb else "purchased"
        add_part({
            "id": ref, "name": nm, "role": role, "parent": "MOD-parts",
            "geometry_ref": None,
            "material": str(it.get("spec") or it.get("license") or "外购件"),
            "material_id": "",
            "process": process,
            "interfaces": [],
            "qty": it.get("qty", 1),
            "status": "designed",
            "evidence": f"split.purchased[{ref}] {it.get('license','')}",
        })
    for p in parts:
        if p.get("geometry_ref") is None:
            p.pop("geometry_ref", None)

    # ---------------- modules（整体先行骨架） ----------------
    modules = [
        {"id": "MOD-whole", "name": f"{name} · 整机形态（L1）", "parent": None, "phase": "whole",
         "depends_on": [], "status": "designed", "evidence": "spec.product + 整机迁移"},
        {"id": "MOD-layout", "name": "总布局（L3）", "parent": "MOD-whole", "phase": "layout",
         "depends_on": ["MOD-whole"], "status": "designed", "evidence": "按 domain 迁移总布局"},
        {"id": "MOD-parts", "name": "零件/采购件组（L5）", "parent": "MOD-layout", "phase": "module",
         "depends_on": ["MOD-layout"], "status": "designed", "evidence": "split 工程件/外观件/采购件"},
    ]

    # ---------------- disciplines ----------------
    nodes = [n for n in (spec.get("nodes") or [])
             if isinstance(n, dict) and n.get("status") != "removed" and n.get("id")]
    disciplines: list[dict[str, Any]] = []
    explicit_count = 0
    for n in nodes:
        disc = n.get("discipline") if isinstance(n.get("discipline"), dict) else None
        if n.get("kind") != "discipline" and disc is None:
            continue
        explicit_count += 1
        d = disc or n
        disciplines.append({
            "id": str(n["id"]),
            "category": d.get("category") or n.get("category"),
            "metric": str(d.get("metric") or n.get("metric") or n.get("title") or ""),
            "value": d.get("value") if "value" in d else n.get("value"),
            "unit": str(d.get("unit") or n.get("unit") or ""),
            "threshold": d.get("threshold") if "threshold" in d else n.get("threshold"),
            "threshold_op": d.get("threshold_op") or n.get("threshold_op"),
            "pass": d.get("pass") if "pass" in d else n.get("pass"),
            "evidence": d.get("evidence") or n.get("evidence") or "",
            "truth_level": d.get("truth_level") or n.get("truth_level"),
            "phase": n.get("phase") or "whole",
            "status": n.get("status") or "designed",
        })
    migrated = explicit_count == 0
    if migrated:
        req = wfc.required_disciplines(profile, domain)
        cand = [n for n in nodes if (n.get("acceptance") or wfc._has_evidence(n))]
        for cat in req:
            words = wfc.KEYWORDS.get(cat) or []
            hit = None
            for n in cand:
                text = wfc._node_text(n)
                if any(w.lower() in text for w in words):
                    hit = n
                    break
            if hit is None:
                continue  # 不伪造学科：缺就是缺，由 whole_first_check 报 WHOLE_DISCIPLINE_MISSING
            disciplines.append({
                "id": f"D-MIG-{cat}",
                "category": cat,
                "metric": f"{cat}_assessment",
                "value": None,
                "unit": "",
                "threshold": None,
                "evidence": f"spec:{hit.get('id')} {hit.get('title', '')}（旧 spec 迁移识别，待补显式指标/阈值）",
                "truth_level": "closed_form",
                "phase": "whole",
                "status": "gap",
                "note": "旧 spec 没有显式 discipline 节点：迁移节点只证明学科有覆盖依据，不冒充定量结论",
            })

    # ---------------- joints：挂到主承力件（anchor）的迁移连接 ----------------
    eng = [p for p in parts if p.get("process") in ("machined", "print") and p.get("role") == "结构"]
    anchor = (eng[0]["id"] if eng else (parts[0]["id"] if parts else ""))
    joints: list[dict[str, Any]] = []
    for p in parts:
        if p["id"] == anchor:
            continue
        jtype = "bolt" if p.get("role") in ("标准件", "电子件") and p.get("process") == "purchased" else "mounted"
        joints.append({
            "id": f"J-{p['id']}",
            "type": jtype,
            "a": {"part": anchor, "feature": "anchor_mount_face"},
            "b": {"part": p["id"], "feature": "mount_face"},
            "features": [{"type": "surface_contact", "tol": "迁移占位（非真实接头设计）"}],
            "fit": {"kind": "gap", "value": 0.0, "unit": "mm"},
            "preload": None,
            "fastener_ref": p["id"] if jtype == "bolt" else None,
            "assembly_dir": "+Z",
            "tool": "",
            "sequence_hint": 1,
            "status": "inferred",
            "evidence": f"由 split 迁移：挂到主承力件 {anchor}（mounted；真实接头需在设计/PC-13 中给出）",
        })

    # ---------------- loadcases / verifications ----------------
    loadcases = [{
        "id": "LC-static-01", "type": "static",
        "params": {"source": "spec+split 迁移", "note": "详细工况/载荷见 spec 验收与 G11 仿真报告"},
        "target": {"kind": "assembly", "id": "assembly"},
        "status": "designed",
        "evidence": "spec 迁移（载荷数值待 G11/PC-13 接头补齐）",
    }]
    verifications: list[dict[str, Any]] = []
    for a in (spec.get("acceptance") or [])[:16]:
        if not isinstance(a, dict) or not a.get("id"):
            continue
        aid = str(a["id"])
        crit = str(a.get("criterion") or "").strip()
        if not crit:
            continue
        verifications.append({
            "id": f"V-{aid}",
            "target": {"kind": "assembly", "id": "assembly"},
            "kind": "acceptance_pending",
            "result": {"criterion": crit, "verify": a.get("verify") or ""},
            "criteria": crit,
            "pass": False,
            "truth_level": "closed_form",
            "assumptions": ["spec 验收项尚未执行：pass=false 表示未验证，不代表已失败"],
            "evidence": f"spec.acceptance[{aid}] node={a.get('node','')}",
            "status": "gap",
        })
    if not verifications:
        verifications.append({
            "id": "V-spec-frozen", "target": {"kind": "assembly", "id": "assembly"},
            "kind": "spec_review", "result": {"frozen": True},
            "criteria": "spec 已冻结且版本锁一致",
            "pass": True, "truth_level": "closed_form",
            "assumptions": ["由 G8 方案门禁判定"],
            "evidence": "spec 迁移", "status": "confirmed",
        })

    # ---------------- deliverable_items ----------------
    deliverables: list[dict[str, Any]] = []
    for p in parts:
        r = _route(p)
        item: dict[str, Any] = {
            "id": f"DLV-{p['id']}", "ref": p["id"], "package": r["package"],
            "qty": p.get("qty", 1), "status": "designed",
            "evidence": "由 role×material×process×尺寸 路由规则生成（chain_graph_build）",
        }
        if r["package"] == "C_其他件":
            item["reason"] = r["reason"]
            item["alternative"] = r["alternative"]
        deliverables.append(item)
    if joints:
        deliverables.append({
            "id": "DLV-D-order", "ref": joints[0]["id"], "package": "D_装配教学", "qty": 1,
            "status": "designed", "evidence": "装配教学引用首个连接（迁移占位，D 包由 joints 生成）",
        })

    return {
        "schema_version": "model.graph@1",
        "project": {
            "sku": sku, "name": name, "profile": domain or "generic", "units": "mm",
            "version": "v1",
            "description": str((spec.get("product") or {}).get("goal") or ""),
            "truth_level": "closed_form",
        },
        "disciplines": disciplines,
        "modules": modules,
        "parts": parts,
        "joints": joints,
        "loadcases": loadcases,
        "verifications": verifications,
        "deliverable_items": deliverables,
        "meta": {
            "schema": "yuheng/chain_graph@1",
            "generated_at": now_iso(),
            "source_spec": spec_label,
            "source_split": split_label,
            "domain": domain,
            "migrated": migrated,
            "notes": [
                "parts 来自 split（工程件 / 外观可打印件 / 采购件）",
                "joints 是挂到主承力件的迁移连接（mounted/inferred），不代表真实接头设计",
                "旧 spec 的学科为迁移节点（status=gap）：只证明覆盖依据，定量指标/阈值需按 PC-08 显式 discipline 补齐",
            ],
        },
    }


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="spec+split → model.graph@1（PC-09）")
    ap.add_argument("--spec", required=True)
    ap.add_argument("--split", required=True)
    ap.add_argument("--profile", default=str(ROOT / "engine" / "skills" / "spec-infer" / "profiles" / "product-hardware.json"))
    ap.add_argument("--domain", default="")
    ap.add_argument("--sku", default="")
    ap.add_argument("--name", default="")
    ap.add_argument("--print-report", default="")
    ap.add_argument("--out", required=True)
    args = ap.parse_args(argv)

    def _abs(p: str) -> Path:
        if not p:
            return Path("")
        path = Path(p)
        return path if path.is_absolute() else (ROOT / path if not path.exists() else path.resolve())

    spec_p = _abs(args.spec)
    split_p = _abs(args.split)
    spec = load_json(spec_p)
    split = load_json(split_p)
    profile = load_json(_abs(args.profile)) if args.profile else {}
    pr = load_json(_abs(args.print_report)) if args.print_report else {}
    sku = args.sku or str((spec.get("product") or {}).get("name") or split.get("project") or "chain")
    name = args.name or str((spec.get("product") or {}).get("name") or sku)
    graph = build_graph(spec=spec, split=split, profile=profile, domain=args.domain,
                        sku=sku, name=name, print_report=pr,
                        spec_label=str(args.spec), split_label=str(args.split))
    out = _abs(args.out) if args.out else (ROOT / "work" / "model.graph.json")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(graph, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({
        "pass": True, "out": str(out), "parts": len(graph["parts"]),
        "joints": len(graph["joints"]), "disciplines": len(graph["disciplines"]),
        "migrated": graph["meta"]["migrated"],
        "deliverables": len(graph["deliverable_items"]),
    }, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
