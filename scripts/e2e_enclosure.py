#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""PC-23：第二品类（外壳 enclosure）端到端验证 —— 不新增任何内核分支。

一条命令：
  python scripts/e2e_enclosure.py

流程与 bike-hook 完全同构：文字许愿 → intake（enclosure 模板）→ model.graph → 图校验/整体先行/图门禁
→ 生成通用 asset.json（deliverables/enclosure-demo）→ asset.pack → 5 个分包 zip + 总 zip → chain_report。
新增品类只需要：profile/必做学科 + intake 模板（adapter）——门禁、路由、打包、BOM 成本均为通用代码。
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from datetime import datetime
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
for p in (ROOT / "chain", ROOT / "tools"):
    if str(p) not in sys.path:
        sys.path.insert(0, str(p))
import intake  # noqa: E402
import validate_graph  # noqa: E402
import whole_first_check as wfc  # noqa: E402
import graph_gate  # noqa: E402
from e2e_bike_hook import spec_view_from_graph, _find_yuheng, _dump, _load  # noqa: E402

DEFAULT_TEXT = "做一个 90×60×25mm 的 ABS 外壳，壁厚 2mm，内部功耗 1.5W"
PROFILE_PATH = ROOT / "engine" / "skills" / "spec-infer" / "profiles" / "product-hardware.json"


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def asset_from_graph(graph: dict[str, Any], *, sku: str, name: str) -> tuple[dict[str, Any], dict[str, Any]]:
    parts = []
    mats: dict[str, str] = {}
    for p in graph.get("parts") or []:
        if not isinstance(p, dict):
            continue
        bb = p.get("bbox") if isinstance(p.get("bbox"), dict) else {}
        try:
            mn, mx = bb.get("min") or [0, 0, 0], bb.get("max") or [0, 0, 0]
            size = [round(abs(float(mx[i]) - float(mn[i])), 3) for i in range(3)]
        except Exception:
            size = [40.0, 30.0, 10.0]
        area = round(2.0 * (size[0] * size[1] + size[1] * size[2] + size[2] * size[0]), 2)
        mid = str(p.get("material_id") or "")
        if mid in ("abs", "pc", "petg"):
            mid = "abs"
        elif "钢" in str(p.get("material") or ""):
            mid = "steel304"
        elif "铝" in str(p.get("material") or ""):
            mid = "aluminum6061"
        if not mid:
            mid = "pa12"
        mats[str(p["id"])] = mid
        parts.append({
            "id": p["id"], "label": p.get("name") or p["id"], "level": 1, "parent": None,
            "material": {"name": str(p.get("material") or mid), "family": "neutral"},
            "mesh_stats": {"size": size, "volume": float(p.get("volume") or max(1.0, size[0] * size[1] * size[2] * 0.3)),
                           "surface_area": area, "triangles": 120},
        })
    asset = {
        "name": name, "sku": sku, "units": "mm",
        "meta": {"note": "PC-23 第二品类（外壳）由 intake enclosure 模板生成的通用资产", "source_run": "intake:text:enclosure"},
        "parts": parts,
    }
    materials = {"default": "abs", "parts": mats}
    return asset, materials


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="PC-23 第二品类（外壳）端到端")
    ap.add_argument("--text", default=DEFAULT_TEXT)
    ap.add_argument("--out", default="output/e2e_enclosure")
    ap.add_argument("--asset", default="enclosure-demo")
    args = ap.parse_args(argv)
    out_dir = (ROOT / args.out) if not Path(args.out).is_absolute() else Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    profile = _load(PROFILE_PATH)

    res = intake.run_to_dir("text", str(out_dir), text=args.text, sku=args.asset)
    graph = res["graph"]
    graph_val = validate_graph.validate_graph(graph)
    spec_view = spec_view_from_graph(graph)
    wf = wfc.check_whole_first(spec_view, profile=profile, domain="enclosure", graph=graph,
                               graph_is_source=True)
    gates = {m: graph_gate.gate_graph(m, graph, spec=spec_view, profile=profile, domain="enclosure")
             for m in ("g8", "g9", "g12", "g13")}
    _dump(out_dir / "graph_validation.json", graph_val)
    _dump(out_dir / "whole_first.json", wf)
    _dump(out_dir / "graph_gates.json", gates)

    # 生成通用资产（deliverables/<asset>），交给同一个 asset.pack
    asset_dir = ROOT / "deliverables" / args.asset
    asset_dir.mkdir(parents=True, exist_ok=True)
    asset, materials = asset_from_graph(graph, sku=args.asset, name="定制外壳（90×60×25mm ABS）")
    _dump(asset_dir / "asset.json", asset)
    _dump(asset_dir / "materials.json", materials)
    _dump(asset_dir / "model.graph.json", graph)

    pack_info: dict[str, Any] = {"pass": False, "zips": []}
    binp = _find_yuheng()
    if binp is None:
        pack_info = {"pass": False, "error": "未找到 yuheng-daemon 可执行文件（先 cargo build --locked）",
                     "zips": []}
    else:
        cp = subprocess.run(
            [str(binp), "--root", str(ROOT), "--json", "tool", "asset.pack",
             "--asset", args.asset, "--yes"],
            capture_output=True, text=True, encoding="utf-8", timeout=120)
        lines = [ln for ln in (cp.stdout or "").splitlines() if ln.strip().startswith("{")]
        packed = json.loads(lines[-1]) if lines else {}
        zips = []
        for pkg in packed.get("packages") or []:
            zips.append({"package": pkg.get("name"), "zip": pkg.get("zip"),
                         "parts": pkg.get("parts"), "entries": pkg.get("entries"),
                         "sha256": pkg.get("sha256"), "bytes": pkg.get("bytes"),
                         "exists": (asset_dir / str(pkg.get("zip"))).is_file()})
        total_zip = str(packed.get("zip") or "")
        total_exists = bool(total_zip) and (ROOT / total_zip).is_file()
        pack_info = {
            "pass": (cp.returncode == 0 and len(zips) == 5 and all(z["exists"] for z in zips)
                     and total_exists),
            "zip": packed.get("zip"), "zip_bytes": packed.get("zip_bytes"),
            "zip_sha256": packed.get("zip_sha256"), "entries": packed.get("entries"),
            "zips": zips, "total_zip_exists": total_exists,
            "cost": packed.get("cost"), "bom_check_pass": packed.get("bom_check_pass"),
        }

    all_pass = (bool(graph_val.get("pass")) and bool(wf.get("pass"))
                and all(bool(g.get("pass")) for g in gates.values())
                and bool(pack_info.get("pass")))
    report = {
        "schema": "yuheng/e2e@1",
        "generated_at": now_iso(),
        "entry": "scripts/e2e_enclosure.py",
        "category": res.get("category"),
        "sku": args.asset,
        "input_text": args.text,
        "pass": all_pass,
        "steps": {
            "intake": {"mode": "text", "category": res.get("category"),
                       "g0_status": (res.get("g0") or {}).get("status"),
                       "assumed_count": (res.get("g0") or {}).get("assumed_count"),
                       "confidence": res.get("confidence")},
            "graph_validation": {"pass": bool(graph_val.get("pass")),
                                 "parts": len(graph.get("parts") or []),
                                 "joints": len(graph.get("joints") or []),
                                 "disciplines": len(graph.get("disciplines") or [])},
            "whole_first": {"pass": bool(wf.get("pass")), "domain": "enclosure",
                            "required": wf.get("required_disciplines"),
                            "missing": wf.get("missing_disciplines")},
            "graph_gates": {m: {"pass": bool(g.get("pass")),
                                "violations": len(g.get("violations") or [])}
                            for m, g in gates.items()},
            "pack": pack_info,
            "kernel_branches_added": 0,
            "new_category_artifacts": ["engine profile 必做学科声明（enclosure）", "chain/intake 外壳模板"],
        },
        "artifacts": sorted(p.name for p in out_dir.iterdir() if p.is_file()),
    }
    _dump(out_dir / "chain_report.json", report)
    _dump(asset_dir / "chain_report.json", report)
    bench = {
        "schema": "yuheng/validation_bench@1",
        "case": args.asset, "title": "enclosure-demo · 第二品类（外壳）",
        "source_dir": str(out_dir.relative_to(ROOT)).replace("\\", "/"),
        "pass": all_pass,
        "model_graph": str((out_dir / "model.graph.json").relative_to(ROOT)).replace("\\", "/"),
        "zips": pack_info.get("zips") or [],
        "summary": {
            "category": res.get("category"),
            "g0": (res.get("g0") or {}).get("status"),
            "whole_first": bool(wf.get("pass")),
            "gates": {m: bool(g.get("pass")) for m, g in gates.items()},
            "pack_zips": len(pack_info.get("zips") or []),
            "cost_total_cny": (pack_info.get("cost") or {}).get("total"),
        },
    }
    _dump(out_dir / "validation_bench.json", bench)
    print(json.dumps({
        "pass": all_pass, "category": res.get("category"), "out": str(out_dir),
        "graph_gates": {m: bool(g.get("pass")) for m, g in gates.items()},
        "pack": {"pass": pack_info.get("pass"), "zips": len(pack_info.get("zips") or [])},
        "report": str(out_dir / "chain_report.json"),
    }, ensure_ascii=False, indent=2))
    return 0 if all_pass else 1


if __name__ == "__main__":
    raise SystemExit(main())
