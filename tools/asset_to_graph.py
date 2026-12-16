#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""asset.json → model.graph.json 转换器（PC-07）。

把 deliverables/<name>/asset.json（识图/建模产出的部位树）转成 model.graph@1：
- parts：每个 asset part 一个 part 节点（id 保留，层级关系保留到 source_parent）
- modules：整机（whole）→ 总布局（layout）→ 零件组（module）的最小「整体先行」骨架
- joints：按 asset.json 的 parent 层级生成 mounted 连接（status=inferred，evidence=层级来源）
- disciplines / loadcases / verifications：读同目录 lab/{fea,mix,env,conclusion}.json
- deliverable_items：按 role×material×process×尺寸 路由到 A/B/C/E

只依赖标准库。用法：
  python tools/asset_to_graph.py deliverables/bike-hook/asset.json \
      --out fixtures/graph/bike-hook.model.graph.json
  python tools/asset_to_graph.py deliverables/bike-hook/asset.json deliverables/drone3d/asset.json \
      --outdir fixtures/graph
"""
from __future__ import annotations

import argparse
import json
import sys
from datetime import datetime
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]

DENSITY_KG_M3 = {
    "pa12": 1010.0, "abs": 1040.0, "tpu95": 1210.0, "petg": 1270.0, "pc": 1200.0,
    "steel304": 7930.0, "steel": 7850.0, "aluminum6061": 2700.0, "aluminum": 2700.0,
    "titanium_tc4": 4430.0, "cfrp": 1550.0, "fr4": 1850.0, "rubber": 1100.0,
    "epp_foam": 60.0, "foam": 60.0,
}
PRINTABLE_MATS = {"pa12", "abs", "tpu95", "petg", "pc"}
PLATE_MATS = {"cfrp", "fr4"}
SOFT_MATS = {"rubber", "foam", "epp_foam", "tpu95"}
ELECTRONIC_WORDS = ("pcb", "电路", "芯片", "主控", "飞控", "主板", "电路板")
PURCHASED_WORDS = ("螺栓", "螺钉", "螺母", "销", "膨胀", "轴承", "弹簧", "垫片", "密封",
                   "电机", "桨", "螺旋桨", "电池", "镜头", "相机", "屏幕", "显示", "连接器",
                   "线束", "胶", "泡棉", "海绵", "标准件", "bolt", "screw", "nut", "pin",
                   "battery", "motor", "prop", "camera", "lens", "sensor", "bearing", "spring")
SHELL_WORDS = ("壳", "罩", "盖", "面板", "贴片", "门", "护环", "压圈")
STRUCT_WORDS = ("板", "梁", "臂", "架", "框", "底", "槽", "座", "支撑", "支架", "腿")
DISCIPLINE_CATEGORY = {
    "safety_factor": "structural", "max_defl_mm": "structural", "fatigue_life_h": "structural",
    "buckling_margin": "stability", "first_freq_hz": "stability",
    "max_temp_c": "thermal", "mesh_delta_pct": "manufacturing",
}


def _load_json(path: Path) -> dict[str, Any]:
    try:
        with path.open("r", encoding="utf-8-sig") as fh:
            data = json.load(fh)
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}


def _now() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def _has_any(text: str, words: tuple[str, ...]) -> bool:
    return any(w in text for w in words)


def _scale_units_to_m(asset: dict[str, Any], mix: dict[str, Any]) -> float:
    """优先用 lab/mix 的 size_m / asset.stats.size 反推比例；拿不到时用 meta 提示或 0.1。"""
    stats = asset.get("stats") or {}
    mix_sum = mix.get("summary") if isinstance(mix.get("summary"), dict) else mix
    size_m = (mix_sum or {}).get("size_m")
    size_u = stats.get("size")
    if isinstance(size_m, list) and isinstance(size_u, list) and len(size_m) == 3 and len(size_u) == 3:
        ratios = []
        for m, u in zip(size_m, size_u):
            try:
                uf = float(u)
                if uf > 1e-9:
                    ratios.append(float(m) / uf)
            except (TypeError, ValueError):
                pass
        if ratios:
            ratios.sort()
            mid = ratios[len(ratios) // 2]
            if 1e-4 < mid < 10.0:
                return mid
    meta = asset.get("meta") or {}
    hint = meta.get("scale_hint") or meta.get("scale")
    if isinstance(hint, (int, float)) and hint > 0:
        return float(hint)
    return 0.1


def _material_of(part: dict[str, Any], mat_map: dict[str, Any], default_mat: str) -> tuple[str, str]:
    """返回 (material_id, material_label)。"""
    pid = str(part.get("id") or "")
    label = str(part.get("label") or "")
    mat_obj = part.get("material") if isinstance(part.get("material"), dict) else {}
    mat_name = str(mat_obj.get("name") or "")
    mat_id = ""
    parts_map = mat_map.get("parts") if isinstance(mat_map.get("parts"), dict) else {}
    if pid in parts_map:
        mat_id = str(parts_map[pid])
    elif label in parts_map:
        mat_id = str(parts_map[label])
    elif default_mat:
        mat_id = str(default_mat)
    mat_label = str(mat_obj.get("name") or mat_id or "未指定材料")
    return mat_id or mat_name, mat_label


def _infer_route(part: dict[str, Any], mat_id: str, mat_label: str,
                 size_mm: list[float], max_print_mm: float = 300.0) -> dict[str, str]:
    """role × material × process × 尺寸 → A/B/C/E 路由（含 role/process）与 C 包原因/替代。"""
    pid = str(part.get("id") or "")
    label = str(part.get("label") or pid)
    mat_obj = part.get("material") if isinstance(part.get("material"), dict) else {}
    family = str(mat_obj.get("family") or "").lower()
    text = f"{pid} {label} {mat_id} {mat_label} {family}".lower()
    dmax = max(size_mm) if size_mm else 0.0

    # 电子件 / PCB
    if _has_any(text, ELECTRONIC_WORDS):
        is_pcb = ("pcb" in text) or ("电路板" in text)
        return {
            "role": "电子件",
            "process": "pcb" if is_pcb else "purchased",
            "package": "E_PCB" if is_pcb else "B_采购工程件",
            "reason": "", "alternative": "",
        }

    # 软质/橡胶类：不能打印也不建议机加 → C 包（逐件写原因与替代）
    if mat_id in SOFT_MATS or "rubber" in text or "橡胶" in text or family == "rubber":
        return {
            "role": "其他",
            "process": "purchased",
            "package": "C_其他件",
            "reason": f"{label} 为软质弹性体/泡棉类件：FDM 打印不能成型弹性体，机加成本更高",
            "alternative": "按图纸尺寸外购橡胶板/泡棉后裁切或激光切割（见 BOM 备注）",
        }

    # 标准件 / 外购功能件
    if _has_any(text, PURCHASED_WORDS):
        return {
            "role": "标准件", "process": "purchased", "package": "B_采购工程件",
            "reason": "", "alternative": "",
        }

    # 自制件：按材料与尺寸判工艺
    if mat_id in PLATE_MATS or "cfrp" in mat_label.lower() or "碳纤" in mat_label:
        return {"role": "结构", "process": "plate", "package": "B_采购工程件",
                "reason": "", "alternative": ""}
    if mat_id in PRINTABLE_MATS or family in ("neutral", "plastic") or not mat_id:
        if dmax > max_print_mm:
            return {"role": "结构", "process": "machined", "package": "B_采购工程件",
                    "reason": "", "alternative": ""}
        role = "外壳" if _has_any(label, SHELL_WORDS) else (
            "结构" if _has_any(label, STRUCT_WORDS) else "功能")
        return {"role": role, "process": "print", "package": "A_3D打印",
                "reason": "", "alternative": ""}
    # 金属件默认机加（B 包）
    role = "外壳" if _has_any(label, SHELL_WORDS) else (
        "结构" if _has_any(label, STRUCT_WORDS) else "功能")
    return {"role": role, "process": "machined", "package": "B_采购工程件",
            "reason": "", "alternative": ""}


def convert_asset(asset_path: Path, sku: str | None = None) -> dict[str, Any]:
    asset_path = asset_path.resolve()
    asset_dir = asset_path.parent
    asset = _load_json(asset_path)
    if not asset:
        raise SystemExit(f"读不到 asset.json：{asset_path}")
    sku = sku or asset_dir.name or str(asset.get("name") or "asset")
    name = str(asset.get("name") or sku)

    lab_dir = asset_dir / "lab"
    fea = _load_json(lab_dir / "fea.json")
    mix = _load_json(lab_dir / "mix.json")
    env = _load_json(lab_dir / "env.json")
    conclusion = _load_json(lab_dir / "conclusion.json")
    mat_map = _load_json(asset_dir / "materials.json")
    default_mat = str(mat_map.get("default") or "")

    scale_m = _scale_units_to_m(asset, mix)
    scale_mm = scale_m * 1000.0

    raw_parts = asset.get("parts")
    if not isinstance(raw_parts, list):
        # gauss 式 asset.json：nodes[{name, material, bbox_mm}]（每个 node 即一个零件）
        nodes = asset.get("nodes") or []
        raw_parts = []
        for nd in nodes:
            bb = nd.get("bbox_mm") or []
            size = [0.0, 0.0, 0.0]
            if isinstance(bb, list) and len(bb) == 2:
                try:
                    size = [abs(float(bb[1][i]) - float(bb[0][i])) for i in range(3)]
                except Exception:
                    pass
            raw_parts.append({
                "id": nd.get("name"), "label": nd.get("name"), "level": 1, "parent": None,
                "material": {"name": nd.get("material") or ""},
                "_bbox_mm_override": bb, "_size_mm_override": size,
            })
        same_unit = True
    else:
        same_unit = False

    parts_out: list[dict[str, Any]] = []
    part_ids: set[str] = set()
    part_ids = {str(p.get("id")) for p in raw_parts if isinstance(p, dict) and p.get("id")}
    raw_by_id = {str(p.get("id")): p for p in raw_parts if isinstance(p, dict) and p.get("id")}
    deliverables: list[dict[str, Any]] = []
    joints: list[dict[str, Any]] = []
    meta_notes: list[str] = []

    for p in raw_parts:
        if not isinstance(p, dict) or not p.get("id"):
            continue
        pid = str(p["id"])
        label = str(p.get("label") or pid)
        mat_id, mat_label = _material_of(p, mat_map, default_mat)
        ms = p.get("mesh_stats") if isinstance(p.get("mesh_stats"), dict) else {}
        if same_unit:
            size_mm = [round(float(x), 3) for x in (p.get("_size_mm_override") or [0, 0, 0])]
            bb = p.get("_bbox_mm_override")
            bbox = ({"min": [float(x) for x in bb[0]], "max": [float(x) for x in bb[1]]}
                    if isinstance(bb, list) and len(bb) == 2 else [round(x) for x in size_mm])
            vol_units3 = (size_mm[0] * size_mm[1] * size_mm[2]) / (scale_mm ** 3) if scale_mm else 0.0
            surface_area = 0.0
        else:
            size_u = ms.get("size") or [0, 0, 0]
            try:
                size_mm = [round(float(x) * scale_mm, 3) for x in size_u]
            except Exception:
                size_mm = [0.0, 0.0, 0.0]
            bmin, bmax = ms.get("bounds_min"), ms.get("bounds_max")
            if isinstance(bmin, list) and isinstance(bmax, list) and len(bmin) == 3 and len(bmax) == 3:
                bbox = {
                    "min": [round(float(x) * scale_mm, 3) for x in bmin],
                    "max": [round(float(x) * scale_mm, 3) for x in bmax],
                }
            else:
                bbox = {"min": [round(-s / 2.0, 3) for s in size_mm],
                        "max": [round(s / 2.0, 3) for s in size_mm]}
            vol_units3 = float(ms.get("volume") or 0.0)
            surface_area = float(ms.get("surface_area") or 0.0)

        vol_mm3 = vol_units3 * (scale_mm ** 3)
        rho = DENSITY_KG_M3.get(mat_id.lower())
        mass_g = round(vol_mm3 * 1e-9 * rho * 1000.0, 2) if rho else None

        route = _infer_route(p, mat_id, mat_label, size_mm)
        parent = p.get("parent")
        part_obj: dict[str, Any] = {
            "id": pid,
            "name": label,
            "role": route["role"],
            "parent": "MOD-parts",
            "source_parent": str(parent) if parent else None,
            "geometry_ref": {"glb": f"deliverables/{sku}/{sku}_assembled.glb"},
            "bbox": bbox,
            "volume": round(vol_mm3, 3),
            "mass": mass_g,
            "material": mat_label,
            "material_id": mat_id,
            "process": route["process"],
            "interfaces": [],
            "status": "inferred",
            "evidence": f"{asset_path.name}#parts[{pid}]（由 asset.json 转换）",
        }
        parts_out.append(part_obj)

        d_item: dict[str, Any] = {
            "id": f"DLV-{pid}",
            "ref": pid,
            "package": route["package"],
            "qty": 1,
            "status": "inferred",
            "evidence": "由 role×material×process×尺寸 路由规则自动判定（PC-07 转换器）",
        }
        if route["package"] == "C_其他件":
            d_item["reason"] = route["reason"]
            d_item["alternative"] = route["alternative"]
        deliverables.append(d_item)

        # 按 asset.json 的 parent 层级生成 mounted 连接（推断，不是真实接头设计）
        if parent and str(parent) in part_ids and str(parent) != pid:
            joints.append({
                "id": f"J-{pid}",
                "type": "mounted",
                "a": {"part": str(parent), "feature": "parent_surface"},
                "b": {"part": pid, "feature": "mount_surface"},
                "features": [{"type": "surface_contact", "tol": "未从 asset.json 提取"}],
                "fit": {"kind": "gap", "value": 0.0, "unit": "mm"},
                "preload": None,
                "fastener_ref": None,
                "assembly_dir": "由父件到子件",
                "tool": "",
                "sequence_hint": int(p.get("level") or 0),
                "status": "inferred",
                "evidence": f"{asset_path.name}#parts[{pid}].parent={parent}（层级推断，非真实接头）",
                "note": "asset.json 没有接头定义；本连接只表达装配归属，真实接头需在设计中补充",
            })

    disciplines: list[dict[str, Any]] = []
    verifications: list[dict[str, Any]] = []
    for c in (fea.get("criteria") or []):
        if not isinstance(c, dict):
            continue
        key = str(c.get("key") or "")
        cat = DISCIPLINE_CATEGORY.get(key)
        if not cat:
            continue
        unit = str(c.get("unit") or "")
        op = str(c.get("op") or "")
        limit = c.get("limit")
        actual = c.get("actual")
        passed = bool(c.get("pass"))
        ev = f"lab/fea.json#criteria[{key}]"
        disciplines.append({
            "id": f"D-{key}",
            "category": cat,
            "metric": str(c.get("label") or key),
            "metric_key": key,
            "value": actual if isinstance(actual, (int, float)) else None,
            "unit": unit,
            "threshold": limit if isinstance(limit, (int, float, str)) else None,
            "threshold_op": op,
            "pass": passed,
            "evidence": ev,
            "truth_level": "numerical",
            "phase": "whole",
            "status": "confirmed",
            "note": "来自 lab/fea.json 的等效体有限元/解析结果，非实测",
        })
        verifications.append({
            "id": f"V-{key}",
            "target": {"kind": "assembly", "id": "assembly"},
            "kind": "fea_criterion",
            "result": {"value": actual, "unit": unit},
            "criteria": f"{op} {limit} {unit}".strip(),
            "pass": passed,
            "truth_level": "numerical",
            "assumptions": ["来自 lab/fea.json；等效体/体素 or 壳单元近似，未做实物实测"],
            "evidence": ev,
            "status": "confirmed",
        })

    if not disciplines:
        disciplines.append({
            "id": "D-structural-gap",
            "category": "structural",
            "metric": "safety_factor",
            "value": None,
            "unit": "",
            "threshold": None,
            "evidence": f"{asset_path.name}（该资产没有 lab/fea.json）",
            "truth_level": "numerical",
            "phase": "whole",
            "status": "gap",
            "note": "缺少整机学科评估，状态标 gap；需补 lab/fea.json 后重转",
        })
        meta_notes.append("无 lab/fea.json：discipline 以 gap 占位")

    env_vals = env.get("values") if isinstance(env.get("values"), dict) else env
    fea_sum = fea.get("summary") if isinstance(fea.get("summary"), dict) else {}
    loadcases: list[dict[str, Any]] = []

    def _lc(cid: str, kind: str, params: dict[str, Any]) -> None:
        loadcases.append({
            "id": cid, "type": kind, "params": params,
            "target": {"kind": "assembly", "id": "assembly"},
            "status": "inferred",
            "evidence": "lab/env.json + lab/fea.json（由转换器整理）",
        })

    _lc("LC-static", "static", {
        "load_dirs": fea_sum.get("load_dirs"), "load_dir": fea_sum.get("load_dir"),
        "accel_g": fea_sum.get("accel_g"),
    })
    if isinstance(env_vals, dict) and env_vals:
        _lc("LC-thermal", "thermal", {
            "ambient_c": env_vals.get("ambient_c"), "temp_limit_c": env_vals.get("temp_limit_c"),
            "power_w": env_vals.get("power_w"),
        })
        _lc("LC-vibration", "vibration", {
            "vib_g": env_vals.get("vib_g"), "vib_hz": env_vals.get("vib_hz"),
            "vib_limit_g": env_vals.get("vib_limit_g"),
        })
        if (env_vals.get("drop_h") or 0) > 0:
            _lc("LC-drop", "drop", {"drop_h_m": env_vals.get("drop_h")})
        if (env_vals.get("wind_ms") or 0) > 0:
            _lc("LC-wind", "wind", {"wind_ms": env_vals.get("wind_ms"),
                                     "gust": env_vals.get("gust")})

    prof = str(conclusion.get("profile") or (mix.get("env") or {}).get("profile")
               or (mix.get("summary") or {}).get("profile") or "generic")
    modules = [
        {"id": "MOD-whole", "name": f"{name} · 整机形态（L1）", "parent": None,
         "phase": "whole", "depends_on": [], "status": "inferred",
         "evidence": "由 asset.json 转换（整机包围盒与资产名称）"},
        {"id": "MOD-layout", "name": "总布局（L3）", "parent": "MOD-whole",
         "phase": "layout", "depends_on": ["MOD-whole"], "status": "inferred",
         "evidence": "由 asset.json 部位层级转换"},
        {"id": "MOD-parts", "name": "零件组（L5）", "parent": "MOD-layout",
         "phase": "module", "depends_on": ["MOD-layout"], "status": "inferred",
         "evidence": "asset.json 的全部部位"},
    ]
    meta_notes.extend([
        f"scale_units_to_m={scale_m}（asset 单位 → 米；bbox 已换算为 mm）",
        "joints 是由 asset.json parent 层级推断的 mounted 连接，不是真实接头几何",
        "deliverable_items 由启发式路由生成，最终以 pack.rs / 路由表为准",
    ])
    return {
        "schema_version": "model.graph@1",
        "project": {
            "sku": sku,
            "name": name,
            "profile": prof,
            "units": "mm",
            "version": "v1",
            "description": str((asset.get("meta") or {}).get("note") or ""),
        },
        "disciplines": disciplines,
        "modules": modules,
        "parts": parts_out,
        "joints": joints,
        "loadcases": loadcases,
        "verifications": verifications,
        "deliverable_items": deliverables,
        "meta": {
            "converted_from": str(asset_path),
            "converter": "yuheng/asset_to_graph@1",
            "converted_at": _now(),
            "source_asset": str((asset.get("meta") or {}).get("source_run") or ""),
            "notes": meta_notes,
        },
    }


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="asset.json → model.graph.json（PC-07）")
    ap.add_argument("assets", nargs="+", help="一个或多个 asset.json 路径")
    ap.add_argument("--out", default="", help="单个资产输出路径")
    ap.add_argument("--outdir", default="", help="批量输出目录（文件名 <sku>.model.graph.json）")
    ap.add_argument("--sku", default="", help="覆盖 project.sku（仅单资产时有效）")
    args = ap.parse_args(argv)
    if len(args.assets) > 1 and not args.outdir:
        ap.error("多个输入时请用 --outdir")
    if len(args.assets) == 1 and not args.out and not args.outdir:
        ap.error("请给 --out 或 --outdir")

    results = []
    for raw in args.assets:
        p = Path(raw)
        if not p.is_absolute():
            p = (ROOT / p) if not p.exists() else p.resolve()
        graph = convert_asset(p, sku=(args.sku or None) if len(args.assets) == 1 else None)
        if args.out and len(args.assets) == 1:
            out = Path(args.out)
        else:
            outdir = Path(args.outdir)
            out = outdir / f"{graph['project']['sku']}.model.graph.json"
        if not out.is_absolute():
            out = ROOT / out
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(graph, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        results.append({
            "asset": str(p), "out": str(out),
            "parts": len(graph["parts"]), "joints": len(graph["joints"]),
            "disciplines": len(graph["disciplines"]),
            "deliverables": len(graph["deliverable_items"]),
        })
    print(json.dumps(results, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
