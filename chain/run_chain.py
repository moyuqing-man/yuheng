#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""设计资产链路：统一审计 / 门禁 / 数据模型输出。

这个脚本不重做 lineart-output 与 model3d-output 的任何能力，只做三件事：
1. 把两个 skill 的产物按统一 ID 合成一个 project.json；
2. 按固定门禁口径给出 gates/G*.json（可阻断、可返工、可趋势化）；
3. 把真实断点写成 open_items，供演示前逐项清零。

用法：
  python chain/run_chain.py --run runs/drone --deliverable deliverables/drone3d \
      --out deliverables/drone-chain

  python chain/run_chain.py --run runs/person --deliverable deliverables/person3d \
      --out deliverables/person-chain
"""

from __future__ import annotations

import argparse
import csv
import json
import math
import os
import subprocess
import sys
import time
from datetime import datetime
from pathlib import Path
from typing import Any


PROJECT_SCHEMA = "designchain/project@1"
GATE_SCHEMA = "designchain/gate@1"
REPORT_SCHEMA = "designchain/report@1"
ROOT = Path(__file__).resolve().parent.parent


INFERENCE_ENUM = {"symmetric", "anatomy", "mechanism", "continuation", "none"}
VISIBILITY_ENUM = {"visible", "partial", "occluded"}
LEVEL_TAXONOMY = {
    "artifact": {1: "模块", 2: "子模块", 3: "零件"},
    "creature": {1: "器官", 2: "器官内结构", 3: "可建模几何基元"},
}

DELIVERY_EXPECTED = [
    ("BOM.csv", "BOM（含数量/料号/单价/供应商/交期）"),
    ("*.step", "STEP 工程文件"),
    ("user_manual.md", "使用说明"),
    ("assembly_guide.md", "装配说明"),
    ("install_video.mp4", "安装视频/导览"),
    ("delivery_receipt.md", "交付回执"),
]


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def read_json(path: Path | None) -> dict[str, Any] | None:
    if path is None or not path.exists():
        return None
    try:
        with path.open("r", encoding="utf-8") as fh:
            return json.load(fh)
    except Exception:
        return None


def file_info(path: Path) -> dict[str, Any]:
    return {
        "path": str(path),
        "exists": path.exists(),
        "bytes": path.stat().st_size if path.exists() else 0,
    }


def file_list(paths: list[Path]) -> list[dict[str, Any]]:
    return [file_info(p) for p in paths if p.exists()]


def first_existing(paths: list[Path]) -> Path | None:
    for p in paths:
        if p.exists():
            return p
    return None


def gate(
    gate_id: str,
    name: str,
    *,
    passed: bool,
    severity: str,
    rule_set: str,
    stats: dict[str, Any],
    violations: list[dict[str, Any]] | None = None,
    artifacts: list[Path] | None = None,
    status: str | None = None,
) -> dict[str, Any]:
    if status is None:
        status = "pass" if passed else "fail"
    return {
        "schema": GATE_SCHEMA,
        "gate": gate_id,
        "name": name,
        "pass": bool(passed),
        "status": status,
        "severity": severity,
        "rule_set": rule_set,
        "stats": stats,
        "violations": violations or [],
        "artifacts": [str(p) for p in (artifacts or [])],
        "checked_at": now_iso(),
    }


def axis_extent(w: float, h: float, angle_deg: float, primitive: str = "box") -> tuple[float, float]:
    """把旋转图元的 (w,h,angle) 投影成图像轴对齐的 (width,height)。

    box 用旋转矩形外接框；circle/ellipse 的 size 是长短轴直径，用椭圆外接框。
    上游 selfcheck 直接拿原始 size 与轴对齐 bbox 比，会在 90° 旋转件上误报。
    """
    ang = math.radians(float(angle_deg or 0.0))
    if primitive in ("circle", "ellipse"):
        a, b = abs(w) / 2.0, abs(h) / 2.0
        return (
            2.0 * math.sqrt((a * math.cos(ang)) ** 2 + (b * math.sin(ang)) ** 2),
            2.0 * math.sqrt((a * math.sin(ang)) ** 2 + (b * math.cos(ang)) ** 2),
        )
    return (
        abs(w * math.cos(ang)) + abs(h * math.sin(ang)),
        abs(w * math.sin(ang)) + abs(h * math.cos(ang)),
    )


def norm_hex(value: Any) -> str:
    return str(value or "").strip().upper()


# ---------------------------------------------------------------- E1 一条命令
def resolve_interpreter(prefer: str = "") -> str:
    """优先显式配置/项目 .venv，再找能 import cv2 + numpy + scipy 的解释器。"""
    if prefer and prefer != "auto":
        return prefer
    configured = os.environ.get("YUHENG_PYTHON", "").strip()
    if configured:
        return configured
    venv_python = ROOT / ".venv" / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    if venv_python.is_file():
        return str(venv_python)
    candidates: list[str] = []
    try:
        out = subprocess.run(["py", "-0p"], capture_output=True, text=True, timeout=20).stdout
        for line in out.splitlines():
            parts = line.strip().split()
            exe = [p for p in parts if p.lower().endswith(".exe")]
            ver = [p for p in parts if p.startswith("-V:")]
            if exe and ver:
                candidates.append((ver[0][3:], exe[-1]))
    except Exception:
        pass
    # 3.11 优先（本机实测有 cv2），再 3.12 / 3.10
    order = {"3.11": 0, "3.12": 1, "3.10": 2, "3.13": 3}
    candidates.sort(key=lambda c: order.get(c[0], 9))
    probe = "import cv2, numpy, scipy; print('ok')"
    for _ver, exe in candidates:
        try:
            p = subprocess.run([exe, "-c", probe], capture_output=True, text=True, timeout=40)
            if p.returncode == 0 and "ok" in (p.stdout or ""):
                return exe
        except Exception:
            continue
    return sys.executable


def tail(text: str, n: int = 1200) -> str:
    return (text or "").strip()[-n:]


def run_all(args: argparse.Namespace) -> int:
    plan_path = Path(args.plan).resolve()
    plan = json.loads(plan_path.read_text(encoding="utf-8"))
    interp = resolve_interpreter(args.interpreter or plan.get("interpreter", "auto"))
    skip = {s.strip() for s in (args.skip or "").split(",") if s.strip()}
    # plan 级路径：不同产品各写各的 work / gates / 日志，不再写死 atlas4
    paths = plan.get("paths") or {}
    work_dir = ROOT / (paths.get("work") or "work/atlas4")
    gate_dir = ROOT / (paths.get("gates") or "deliverables/drone-product/gates")
    log_dir = work_dir / "onecmd" / "logs"
    log_dir.mkdir(parents=True, exist_ok=True)
    records: list[dict[str, Any]] = []
    overall = True
    print(f"[onecmd] interpreter = {interp}")
    print(f"[onecmd] plan = {plan_path}  steps = {len(plan.get('steps') or [])}")
    for step in plan.get("steps") or []:
        sid = step["id"]
        if sid in skip:
            reused = None
            if args.reuse and sid == "product":
                cr = read_json(ROOT / "deliverables" / "drone-product" / "chain_report.json") or {}
                gi = read_json(ROOT / "deliverables" / "drone-product" / "gates" / "index.json") or {}
                if cr.get("pass") is True and gi.get("pass") is True:
                    reused = {"id": sid, "name": step.get("name", sid), "status": "pass",
                              "reused": True,
                              "reason": "复用上一次全链产物（chain_report.pass=true 且 index.pass=true）",
                              "report": str(ROOT / "deliverables" / "drone-product" / "chain_report.json")}
            if reused:
                records.append(reused)
                print(f"[onecmd] ↺ {sid:18s} reused (上次全链 pass)")
            else:
                records.append({"id": sid, "name": step.get("name", sid), "status": "skipped",
                                "reason": "命令行 --skip"})
                print(f"[onecmd] - {sid:18s} skipped (--skip)")
            continue
        missing_inputs = [p for p in step.get("requires") or [] if not (ROOT / p).exists()]
        if missing_inputs:
            overall = False
            records.append({"id": sid, "name": step.get("name", sid), "status": "blocked",
                            "reason": f"缺少输入：{missing_inputs}"})
            print(f"[onecmd] ! {sid:18s} blocked: 缺 {missing_inputs}")
            continue
        if args.fast and step.get("slow"):
            records.append({"id": sid, "name": step.get("name", sid), "status": "skipped",
                            "reason": "--fast 跳过慢步骤（已有产物仍可被下游读取）"})
            print(f"[onecmd] - {sid:18s} skipped (--fast)")
            continue
        script = ROOT / step["script"]
        cmd = [interp, str(script), *[str(a) for a in step.get("args") or []]]
        # 步骤级环境变量：换产品域靠 PRODUCTCHAIN_* 注入，不必给每步加命令行开关
        step_env = os.environ.copy()
        for k, v in (step.get("env") or {}).items():
            sv = str(v)
            # 相对路径按 ROOT 解析成绝对路径：子进程 cwd 不是 ROOT，相对路径会失效
            if sv.startswith(("work/", "spec/", "chain/", "engine/", "output/")):
                cand = ROOT / sv
                if cand.exists():
                    sv = str(cand.resolve())
            step_env[str(k)] = sv
        t0 = time.time()
        try:
            proc = subprocess.run(cmd, cwd=str(ROOT), env=step_env,
                                  capture_output=True, text=True,
                                  encoding="utf-8", errors="replace",
                                  timeout=args.step_timeout)
            code, out, err = proc.returncode, proc.stdout, proc.stderr
        except subprocess.TimeoutExpired as exc:
            code, out, err = 124, exc.stdout or "", f"超时 > {args.step_timeout}s"
        dt = round(time.time() - t0, 2)
        (log_dir / f"{sid}.log").write_text(
            f"$ {' '.join(cmd)}\n\n[stdout]\n{out}\n\n[stderr]\n{err}\n", encoding="utf-8")
        status = "pass" if code == 0 else "fail"
        records.append({"id": sid, "name": step.get("name", sid), "status": status,
                        "code": code, "seconds": dt,
                        "stdout_tail": tail(out), "stderr_tail": tail(err),
                        "log": str(log_dir / f"{sid}.log")})
        print(f"[onecmd] {'√' if code == 0 else '×'} {sid:18s} {status:4s} {dt:7.2f}s")
        if code != 0 and not step.get("allow_fail"):
            overall = False
            rest = [s["id"] for s in plan["steps"]][[s["id"] for s in plan["steps"]].index(sid) + 1:]
            for rid in rest:
                records.append({"id": rid, "name": rid, "status": "skipped",
                                "reason": f"上游 {sid} 失败，未执行"})
            print(f"[onecmd] 上游 {sid} 失败，后续 {len(rest)} 步未执行")
            break

    # ------------------------------------------------------------ 门禁汇总
    gate_map: dict[str, Any] = {}
    if gate_dir.is_dir():
        for fn in sorted(gate_dir.glob("G*.json")):
            if fn.name == "index.json":
                continue
            try:
                d = json.loads(fn.read_text(encoding="utf-8"))
            except Exception:
                continue
            gate_map[d.get("gate") or fn.stem] = {
                "name": d.get("name"), "status": d.get("status"),
                "pass": bool(d.get("pass")), "severity": d.get("severity"),
                "violations": len(d.get("violations") or []),
            }
    index = read_json(gate_dir / "index.json") or {}
    env = read_json(work_dir / "env_selfcheck.json") or {}
    all_pass = (overall and bool(gate_map)
                and all(g["pass"] for g in gate_map.values())
                and index.get("hard_blocking", []) == [])
    report = {
        "schema": "designchain/onecmd@1",
        "generated_at": now_iso(),
        "plan": str(plan_path),
        "interpreter": interp,
        "fast": bool(args.fast),
        "pass": all_pass,
        "env": {"pass": (env.get("summary") or {}).get("pass"),
                "python": (env.get("python") or {}).get("version"),
                "core_bad": (env.get("summary") or {}).get("core_bad"),
                "tools_missing": (env.get("summary") or {}).get("tools_missing")},
        "steps": records,
        "gates": gate_map,
        "gate_index": {"pass": index.get("pass"),
                       "hard_blocking": index.get("hard_blocking"),
                       "counts": index.get("counts")},
    }
    out_dir = work_dir
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "onecmd_report.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")

    md = ["# 一条命令复跑报告（E1）", "",
          f"> 生成于 {report['generated_at']} · 解释器 `{interp}` · "
          f"plan `{plan_path.name}` · 结论 **{'pass' if all_pass else 'fail'}**", "",
          "## 1. 步骤", "", "| # | 步骤 | 状态 | 退出码 | 用时(s) |", "|---|---|---|---|---|"]
    for i, r in enumerate(records, 1):
        md.append(f'| {i} | {r["id"]} · {r.get("name", "")} | {r["status"]} | '
                  f'{r.get("code", "—")} | {r.get("seconds", "—")} |')
    md += ["", "## 2. 门禁总账", "", "| 门 | 名称 | 状态 | 违规数 |", "|---|---|---|---|"]
    for gid in sorted(gate_map, key=lambda g: int(g.lstrip("G") or 0)):
        g = gate_map[gid]
        md.append(f'| {gid} | {g["name"]} | {g["status"]} | {g["violations"]} |')
    md += ["", f'- hard_blocking：`{index.get("hard_blocking")}`',
           f'- 门禁计数：`{index.get("counts")}`',
           f'- 环境自检：`{report["env"]}`', ""]
    md_text = "\n".join(md) + "\n"
    extra_md = paths.get("onecmd_md") or ["output/drone-full/docs/ONECMD.md",
                                          "docs/atlas4/ONECMD.md"]
    for p in [out_dir / "ONECMD.md"] + [ROOT / m for m in extra_md]:
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(md_text, encoding="utf-8")

    print(json.dumps({"pass": all_pass, "steps": {r["id"]: r["status"] for r in records},
                      "gates": {k: v["status"] for k, v in gate_map.items()},
                      "hard_blocking": index.get("hard_blocking"),
                      "report": str(out_dir / "onecmd_report.json")},
                     ensure_ascii=False, indent=2))
    return 0 if all_pass else 1


def main() -> int:
    parser = argparse.ArgumentParser(description="设计资产链路统一审计 / 门禁")
    parser.add_argument("--run", default="", help="runs/<name> 目录")
    parser.add_argument("--deliverable", default="", help="3D 交付目录，例如 deliverables/drone3d")
    parser.add_argument("--out", default="", help="输出目录，默认 runs/<name>/chain")
    parser.add_argument("--manifest", default="", help="覆盖 output/<name>/manifest.json 路径")
    parser.add_argument("--no-write", action="store_true", help="只打印，不落盘")
    parser.add_argument("--strict", action="store_true", help="有硬门禁失败时返回非 0（默认只看审计结果）")
    parser.add_argument("--all", action="store_true",
                        help="E1 一条命令：按 chain/pipeline.atlas4.json 跑完全链并汇总门禁")
    parser.add_argument("--plan", default=str(ROOT / "chain" / "pipeline.atlas4.json"))
    parser.add_argument("--interpreter", default="", help="覆盖 plan 里的解释器（默认探测有 cv2 的 3.11）")
    parser.add_argument("--skip", default="", help="逗号分隔的步骤 id，跳过不跑")
    parser.add_argument("--fast", action="store_true", help="跳过 slow 步骤（3D 重建），复用已有产物")
    parser.add_argument("--reuse", action="store_true",
                        help="被 --skip 的 product 若上次全链 pass，则记为 reused 而不是 skipped")
    parser.add_argument("--step-timeout", type=int, default=2400)
    args = parser.parse_args()

    if args.all:
        return run_all(args)
    if not args.run:
        parser.error("非 --all 模式必须给 --run runs/<name>")

    run_dir = Path(args.run).resolve()
    subject = run_dir.name
    out_dir = Path(args.out).resolve() if args.out else run_dir / "chain"
    deliverable = Path(args.deliverable).resolve() if args.deliverable else None

    annotations_path = first_existing(
        [run_dir / "annotate" / "annotations.enriched.json", run_dir / "annotations.json"]
    )
    annotations = read_json(annotations_path) or {}
    raw_annotations = read_json(run_dir / "annotations.json") or {}
    color = read_json(run_dir / "color" / "color_report.json") or {}
    geometry = read_json(run_dir / "geometry" / "geometry_params.json") or {}
    abstract = read_json(run_dir / "lineart" / "abstract_report.json") or {}
    mask_stats = read_json(run_dir / "lineart" / "mask_stats.json") or {}
    lineart_stats = read_json(run_dir / "lineart" / "lineart_stats.json") or {}
    annotate_report = read_json(run_dir / "annotate" / "annotate_report.json") or {}
    verification = read_json(run_dir / "verification.json") or {}
    verification_check = read_json(run_dir / "verification_check.json") or {}
    verify_report = read_json(run_dir / "verify_report.json") or {}

    manifest_path = (
        Path(args.manifest).resolve()
        if args.manifest
        else Path("output") / subject / "manifest.json"
    )
    manifest = read_json(manifest_path) or {}

    asset_path = deliverable / "asset.json" if deliverable else None
    assembly_path = deliverable / "assembly.json" if deliverable else None
    selfcheck_path = deliverable / "selfcheck.json" if deliverable else None
    pipeline_path = deliverable / "pipeline_report.json" if deliverable else None
    asset = read_json(asset_path) or {}
    assembly = read_json(assembly_path) or {}
    selfcheck = read_json(selfcheck_path) or {}
    pipeline = read_json(pipeline_path) or {}

    ann_parts = annotations.get("parts", []) if isinstance(annotations, dict) else []
    raw_parts = raw_annotations.get("parts", []) if isinstance(raw_annotations, dict) else []
    color_parts = {
        str(p.get("id")): p for p in color.get("parts", []) if isinstance(p, dict) and p.get("id")
    }
    geom_parts = {
        str(p.get("id")): p for p in geometry.get("parts", []) if isinstance(p, dict) and p.get("id")
    }
    asset_parts = {
        str(p.get("id")): p for p in asset.get("parts", []) if isinstance(p, dict) and p.get("id")
    }

    image_w = (
        mask_stats.get("size", {}).get("width")
        or asset.get("meta", {}).get("image_size", [None, None])[0]
        or 0
    )
    image_h = (
        mask_stats.get("size", {}).get("height")
        or asset.get("meta", {}).get("image_size", [None, None])[1]
        or 0
    )
    subject_type = (annotations.get("subject") or {}).get("type", "artifact")
    subject_name = (annotations.get("subject") or {}).get("name", subject)

    # ---------------------------------------------------------------- 统一零件
    ann_ids = [str(p.get("id")) for p in ann_parts if p.get("id")]
    raw_ids = {str(p.get("id")) for p in raw_parts if p.get("id")}
    geom_contract: list[dict[str, Any]] = []
    parts: list[dict[str, Any]] = []

    for ap in ann_parts:
        pid = str(ap.get("id") or "")
        if not pid:
            continue
        gp = geom_parts.get(pid, {})
        cp = color_parts.get(pid, {})
        mp = asset_parts.get(pid, {})

        bbox = ap.get("bbox") or []
        geom_info: dict[str, Any] = {}
        if len(bbox) == 4 and image_w and image_h:
            ann_cx = (float(bbox[0]) + float(bbox[2]) / 2.0) * image_w
            ann_cy = (float(bbox[1]) + float(bbox[3]) / 2.0) * image_h
            ann_w = float(bbox[2]) * image_w
            ann_h = float(bbox[3]) * image_h
            if gp.get("size") and len(gp["size"]) == 2 and gp.get("center"):
                gw, gh = float(gp["size"][0]), float(gp["size"][1])
                angle = float(gp.get("angle", 0.0) or 0.0)
                ax_w, ax_h = axis_extent(gw, gh, angle, str(gp.get("primitive") or "box"))
                gcx, gcy = float(gp["center"][0]), float(gp["center"][1])
                dx = abs(gcx - ann_cx) / image_w
                dy = abs(gcy - ann_cy) / image_h
                dw = abs(ax_w - ann_w) / image_w
                dh = abs(ax_h - ann_h) / image_h
                tol = 0.02
                aligned = dx <= tol and dy <= tol and dw <= tol and dh <= tol
                raw_swapped = (
                    abs(gw - ann_h) <= 3 and abs(gh - ann_w) <= 3 and abs(angle) % 180 > 45
                )
                geom_info = {
                    "primitive": gp.get("primitive"),
                    "center_px": [round(gcx, 1), round(gcy, 1)],
                    "size_oriented_px": [round(gw, 1), round(gh, 1)],
                    "angle_deg": round(angle, 1),
                    "axis_extent_px": [round(ax_w, 1), round(ax_h, 1)],
                    "delta_norm": [round(dx, 4), round(dy, 4), round(dw, 4), round(dh, 4)],
                    "aligned": aligned,
                    "raw_swapped": bool(raw_swapped and aligned),
                }
                geom_contract.append({"id": pid, **geom_info})
        elif gp.get("size"):
            geom_info = {
                "primitive": gp.get("primitive"),
                "center_px": gp.get("center"),
                "size_oriented_px": gp.get("size"),
                "angle_deg": gp.get("angle"),
                "aligned": None,
            }

        mesh_stats = mp.get("mesh_stats", {}) if isinstance(mp, dict) else {}
        material = mp.get("material", {}) if isinstance(mp, dict) else {}
        parts.append(
            {
                "uid": f"{subject}/{pid}",
                "id": pid,
                "level": ap.get("level"),
                "parent": ap.get("parent"),
                "label": ap.get("label", pid),
                "function": ap.get("function", ""),
                "bbox_norm": bbox,
                "visibility": ap.get("visibility"),
                "inference": ap.get("inference"),
                "confidence": ap.get("confidence", 1.0),
                "hypothesis": bool(ap.get("hypothesis", False)),
                "color": {
                    "report_hex": cp.get("color_hex"),
                    "report_family": cp.get("family"),
                    "asset_material_hex": material.get("base_color"),
                    "asset_material_name": material.get("name"),
                },
                "geometry": geom_info,
                "mesh": {
                    "triangles": mesh_stats.get("triangles"),
                    "manifold_ratio": mesh_stats.get("manifold_ratio"),
                    "sockets": len(mp.get("sockets", [])) if isinstance(mp, dict) else 0,
                    "tags": mp.get("tags", []) if isinstance(mp, dict) else [],
                },
                "status": "declared" if pid in raw_ids else "enriched",
                "derived": False,
            }
        )

    # 3D 阶段会生成一个合成基体 B0；它不是上游标注件，单独标记，避免 ID 空间混用。
    for pid, mp in asset_parts.items():
        if pid in ann_ids:
            continue
        mesh_stats = mp.get("mesh_stats", {})
        material = mp.get("material", {})
        parts.append(
            {
                "uid": f"{subject}/{pid}",
                "id": pid,
                "level": mp.get("level"),
                "parent": mp.get("parent"),
                "label": mp.get("label", pid),
                "function": "3D 阶段合成的基体 / 派生件",
                "bbox_norm": (mp.get("source") or {}).get("bbox_norm"),
                "visibility": mp.get("visibility"),
                "inference": None,
                "confidence": mp.get("confidence", 1.0),
                "hypothesis": False,
                "color": {
                    "report_hex": None,
                    "report_family": None,
                    "asset_material_hex": material.get("base_color"),
                    "asset_material_name": material.get("name"),
                },
                "geometry": {},
                "mesh": {
                    "triangles": mesh_stats.get("triangles"),
                    "manifold_ratio": mesh_stats.get("manifold_ratio"),
                    "sockets": len(mp.get("sockets", [])),
                    "tags": mp.get("tags", []),
                },
                "status": "derived",
                "derived": True,
            }
        )

    # ---------------------------------------------------------------- G0 输入
    selected = run_dir / "00_selected_frame.jpg"
    lineart_files = [
        run_dir / "lineart" / "01_original_subject.png",
        run_dir / "lineart" / "02_lineart.png",
        run_dir / "lineart" / "02c_lineart_abstract.png",
        run_dir / "lineart" / "02_mask.png",
    ]
    g0_violations: list[dict[str, Any]] = []
    if not selected.exists():
        g0_violations.append({"code": "FRAME_MISSING", "detail": "缺少 00_selected_frame.jpg"})
    for p in lineart_files:
        if not p.exists():
            g0_violations.append({"code": "LINEART_OUTPUT_MISSING", "detail": str(p)})
    coverage = mask_stats.get("coverage")
    if mask_stats and (mask_stats.get("valid") is False or not (0.02 <= float(coverage or 0) <= 0.95)):
        g0_violations.append(
            {
                "code": "MASK_INVALID",
                "detail": f"02_mask 覆盖率={coverage}，valid={mask_stats.get('valid')}",
            }
        )
    if abstract and abstract.get("pass") is not True:
        g0_violations.append({"code": "ABSTRACT_GATE_FAIL", "detail": "abstract_report.pass != true"})
    g0 = gate(
        "G0",
        "输入与选帧",
        passed=not g0_violations,
        severity="hard",
        rule_set="lineart-output/env+extract_frames+mask@0.02-0.95",
        stats={
            "selected_frame": file_info(selected),
            "lineart": [file_info(p) for p in lineart_files],
            "mask_coverage": coverage,
            "mask_valid": mask_stats.get("valid"),
            "abstract_pass": abstract.get("pass"),
            "abstract": (abstract.get("checks") or {}),
            "lineart_stats": lineart_stats,
            "env_present": (run_dir / "env.json").exists(),
        },
        violations=g0_violations,
        artifacts=[selected, *lineart_files],
    )

    # ---------------------------------------------------------------- G1 线稿
    g1_violations: list[dict[str, Any]] = []
    if not abstract:
        g1_violations.append({"code": "ABSTRACT_REPORT_MISSING", "detail": "缺少 abstract_report.json"})
    if not mask_stats:
        g1_violations.append({"code": "MASK_STATS_MISSING", "detail": "缺少 mask_stats.json"})
    checks = abstract.get("checks") or {}
    for key in ("silhouette_recall", "ink_density", "long_line_ratio"):
        item = checks.get(key) or {}
        if item and item.get("pass") is not True:
            g1_violations.append(
                {
                    "code": "ABSTRACT_CHECK_FAIL",
                    "detail": f"{key}={item.get('value')} 未达 {item.get('threshold')}",
                }
            )
    g1 = gate(
        "G1",
        "结构线稿与主体掩码",
        passed=not g1_violations,
        severity="hard",
        rule_set="lineart-output/abstract_report@covers>=0.95,long_line>=0.75",
        stats={
            "abstract_pass": abstract.get("pass"),
            "checks": checks,
            "mask": mask_stats,
            "lineart_stats": lineart_stats,
        },
        violations=g1_violations,
        artifacts=lineart_files,
    )

    # ---------------------------------------------------------------- G2 标注
    g2_violations: list[dict[str, Any]] = []
    ids = [p.get("id") for p in ann_parts if p.get("id")]
    dup_ids = sorted({x for x in ids if ids.count(x) > 1})
    if dup_ids:
        g2_violations.append({"code": "ID_DUPLICATE", "detail": ", ".join(dup_ids)})
    id_set = set(ids)
    for p in ann_parts:
        pid = p.get("id")
        parent = p.get("parent")
        if parent and parent not in id_set:
            g2_violations.append({"code": "PARENT_MISSING", "detail": f"{pid} -> {parent}"})
        if p.get("level") not in (1, 2, 3):
            g2_violations.append({"code": "LEVEL_INVALID", "detail": f"{pid} level={p.get('level')}"})
        bbox = p.get("bbox") or []
        if len(bbox) != 4 or any(float(v) < 0 or float(v) > 1 for v in bbox) or bbox[2] <= 0 or bbox[3] <= 0:
            g2_violations.append({"code": "BBOX_INVALID", "detail": f"{pid} bbox={bbox}"})
        if p.get("visibility") not in VISIBILITY_ENUM:
            g2_violations.append(
                {"code": "VISIBILITY_INVALID", "detail": f"{pid} visibility={p.get('visibility')}"}
            )
    unknown_inference = sorted(
        {str(p.get("inference")) for p in ann_parts if p.get("inference") and p.get("inference") not in INFERENCE_ENUM}
    )
    collisions = annotate_report.get("collisions")
    if collisions not in (None, 0):
        g2_violations.append({"code": "LABEL_COLLISION", "detail": f"collisions={collisions}"})
    if not ann_parts:
        g2_violations.append({"code": "ANNOTATIONS_MISSING", "detail": "没有可用的 annotations 部件"})
    g2 = gate(
        "G2",
        "三级拆解标注",
        passed=not g2_violations,
        severity="hard",
        rule_set="lineart-output/annotation-spec@unique,parent,bbox,visibility,collision=0",
        stats={
            "parts": len(ann_parts),
            "levels": {str(level): sum(1 for p in ann_parts if p.get("level") == level) for level in (1, 2, 3)},
            "collisions": collisions,
            "unknown_inference": unknown_inference,
            "taxonomy": LEVEL_TAXONOMY.get(subject_type, {}),
        },
        violations=g2_violations,
        artifacts=[annotations_path] if annotations_path else [],
    )

    # ---------------------------------------------------------------- G3 证据
    g3_violations: list[dict[str, Any]] = []
    if verification_check and verification_check.get("pass") is not True:
        g3_violations.append({"code": "VERIFICATION_CHECK_FAIL", "detail": verification_check.get("fail_reasons")})
    if verify_report and verify_report.get("pass") is not True:
        g3_violations.append({"code": "CONSISTENCY_FAIL", "detail": verify_report.get("checks")})
    if verification.get("self_affirmation") is True:
        g3_violations.append({"code": "SELF_AFFIRMATION", "detail": "出现无来源的自我肯定"})
    claims = verification.get("claims", []) if isinstance(verification, dict) else []
    no_source = [
        c.get("id")
        for c in claims
        if c.get("status") == "verified" and not c.get("sources")
    ]
    if no_source:
        g3_violations.append({"code": "VERIFIED_WITHOUT_SOURCE", "detail": ", ".join(no_source)})
    g3 = gate(
        "G3",
        "联网查证与一致性",
        passed=not g3_violations,
        severity="hard",
        rule_set="lineart-output/verification-spec@source-required",
        stats={
            "verification_check": verification_check,
            "verify_report": verify_report,
            "claims": len(claims),
            "modifications": len(verification.get("modifications", [])),
        },
        violations=g3_violations,
        artifacts=[p for p in [run_dir / "verification.json", run_dir / "verification_check.json", run_dir / "verify_report.json"] if p.exists()],
    )

    # ---------------------------------------------------------------- G4 属性
    g4_violations: list[dict[str, Any]] = []
    color_missing = sorted(set(ann_ids) - set(color_parts))
    geom_missing = sorted(set(ann_ids) - set(geom_parts))
    if color_missing:
        g4_violations.append({"code": "COLOR_MISSING", "detail": ", ".join(color_missing)})
    if geom_missing:
        g4_violations.append({"code": "GEOMETRY_MISSING", "detail": ", ".join(geom_missing)})
    mismatches = [g for g in geom_contract if g.get("aligned") is False]
    raw_swapped = [g for g in geom_contract if g.get("raw_swapped")]
    for item in mismatches:
        g4_violations.append(
            {
                "code": "GEOMETRY_BBOX_MISMATCH",
                "part_id": item["id"],
                "detail": f"旋转投影后仍与标注框不一致: {item.get('delta_norm')}",
            }
        )
    color_diverged = []
    for pid in ann_ids:
        c = norm_hex((color_parts.get(pid) or {}).get("color_hex"))
        a = norm_hex((asset_parts.get(pid) or {}).get("material", {}).get("base_color"))
        if c and a and c != a:
            color_diverged.append(pid)
    g4 = gate(
        "G4",
        "色彩与几何属性",
        passed=not g4_violations,
        severity="hard" if (color_missing or geom_missing) else "soft",
        rule_set="lineart-output/color+geometry@coverage=100%,oriented-bbox",
        stats={
            "annotation_parts": len(ann_ids),
            "color_parts": len(color_parts),
            "geometry_parts": len(geom_parts),
            "geometry_aligned": sum(1 for g in geom_contract if g.get("aligned") is True),
            "geometry_raw_swapped_ok": len(raw_swapped),
            "geometry_mismatch": len(mismatches),
            "geometry_mismatch_ids": [g["id"] for g in mismatches],
            "color_source_divergence": len(color_diverged),
            "color_source_divergence_ids": color_diverged[:10],
            "color_note": "color_report 是分析色；asset.material 是渲染基色，按面主色取值，二者角色不同，不互为替代。",
        },
        violations=g4_violations,
        artifacts=[run_dir / "color" / "color_report.json", run_dir / "geometry" / "geometry_params.json"],
    )

    # ---------------------------------------------------------------- G5 3D
    g5_violations: list[dict[str, Any]] = []
    exports: dict[str, Path] = {}
    medium_defs: list[dict[str, Any]] = []
    if not deliverable:
        g5 = gate(
            "G5",
            "3D 资产",
            passed=False,
            severity="hard",
            rule_set="model3d-output/selfcheck@THRESHOLDS",
            stats={"reason": "未提供 --deliverable，跳过 3D 产物"},
            violations=[{"code": "DELIVERABLE_MISSING", "detail": "没有 3D 交付目录"}],
            status="skipped",
        )
    else:
        high_defs = [d for d in selfcheck.get("deficiencies", []) if d.get("severity") == "high"]
        medium_defs = [d for d in selfcheck.get("deficiencies", []) if d.get("severity") == "medium"]
        if not selfcheck:
            g5_violations.append({"code": "SELFCHECK_MISSING", "detail": "缺少 selfcheck.json"})
        if selfcheck and selfcheck.get("pass") is not True:
            g5_violations.append({"code": "SELFCHECK_FAIL", "detail": "selfcheck.pass != true"})
        for d in high_defs:
            g5_violations.append({"code": d.get("code", "HIGH_DEFICIENCY"), "detail": d.get("detail"), "fix": d.get("fix")})
        exports = {
            "glb": deliverable / "drone_assembled.glb",
            "exploded": deliverable / "drone_assembled_exploded.glb",
            "obj": deliverable / "drone_assembled.obj",
            "stl": deliverable / "drone_assembled.stl",
        }
        # 用实际文件名兜底（person 的前缀不同）
        if not exports["glb"].exists():
            exports["glb"] = next(deliverable.glob("*_assembled.glb"), None)
        if not exports["exploded"].exists():
            exports["exploded"] = next(deliverable.glob("*_assembled_exploded.glb"), None)
        if not exports["obj"].exists():
            exports["obj"] = next(deliverable.glob("*_assembled.obj"), None)
        if not exports["stl"].exists():
            exports["stl"] = next(deliverable.glob("*_assembled.stl"), None)
        missing_exports = [k for k, p in exports.items() if not p or not p.exists()]
        if missing_exports:
            g5_violations.append({"code": "EXPORT_MISSING", "detail": ", ".join(missing_exports)})
        metrics = selfcheck.get("metrics", {})
        g5 = gate(
            "G5",
            "3D 资产与自检",
            passed=not g5_violations,
            severity="hard",
            rule_set="model3d-output/selfcheck@silhouette>=0.75,ink>=0.88,manifold>=0.98,uv_overlap<=0.02",
            stats={
                "selfcheck_pass": selfcheck.get("pass"),
                "metrics": metrics,
                "deficiencies_high": len(high_defs),
                "deficiencies_medium": len(medium_defs),
                "deficiencies": selfcheck.get("deficiencies", []),
                "canonical_geometry_mismatch": len(mismatches),
                "canonical_geometry_mismatch_ids": [g["id"] for g in mismatches],
                "canonical_geometry_note": "上游 SOURCE_INCONSISTENT 直接比较原始 size 与轴对齐 bbox；本表按旋转投影后的 axis_extent 复核。",
                "export_files": {k: file_info(p) for k, p in exports.items() if p},
                "pipeline": {
                    "rounds": pipeline.get("rounds"),
                    "selected_depth_scale": pipeline.get("selected_depth_scale"),
                    "bake": pipeline.get("bake"),
                },
            },
            violations=g5_violations,
            artifacts=[p for p in [selfcheck_path, pipeline_path, asset_path, assembly_path, *exports.values()] if p],
        )

    # ---------------------------------------------------------------- G6 交付
    g6_violations: list[dict[str, Any]] = []
    present_delivery = []
    missing_delivery = []
    for name, label in DELIVERY_EXPECTED:
        if name.endswith(".step"):
            found = list(deliverable.glob("*.step")) if deliverable else []
        else:
            found = [deliverable / name] if deliverable and (deliverable / name).exists() else []
        if found:
            present_delivery.extend(found)
        else:
            missing_delivery.append({"code": "DELIVERY_MISSING", "detail": label, "expected": name})
    if missing_delivery:
        g6_violations.extend(missing_delivery)
    g6 = gate(
        "G6",
        "交付包",
        passed=not g6_violations,
        severity="hard",
        rule_set="designchain/delivery@bom,step,manual,assembly,video,receipt",
        stats={
            "manifest": file_info(manifest_path) if manifest_path else None,
            "manifest_gates": manifest.get("gates", {}),
            "present": [str(p) for p in present_delivery],
            "missing": [v["detail"] for v in missing_delivery],
        },
        violations=g6_violations,
        artifacts=[manifest_path, *present_delivery] if manifest_path else present_delivery,
    )

    # ---------------------------------------------------------------- G7 功能/变更
    g7_violations = [
        {"code": "ELECTRICAL_CHAIN_MISSING", "detail": "没有网表/ERC/DRC/DFM/Gerber 产物，PCB 仅有研究稿"},
        {"code": "FIRMWARE_MISSING", "detail": "没有固件与接口/接线定义"},
        {"code": "FUNCTIONAL_TEST_MISSING", "detail": "没有功能一致性测试记录与判定阈值"},
        {"code": "SPEC_VERSIONING_MISSING", "detail": "spec.json 的 CR→diff→impact→patch→v2 仅有设计稿"},
    ]
    g7 = gate(
        "G7",
        "功能闭环与变更",
        passed=False,
        severity="hard",
        rule_set="designchain/functional+change@not-implemented",
        stats={
            "electrical_artifacts": 0,
            "firmware_artifacts": 0,
            "functional_tests": 0,
            "spec_versions": 0,
            "pcb_research": file_info(Path("deliverables/pcb-research/pcb-research.html")),
        },
        violations=g7_violations,
        status="skipped",
    )

    gates = {g["gate"]: g for g in (g0, g1, g2, g3, g4, g5, g6, g7)}

    # ---------------------------------------------------------------- 交付摘要
    missing_delivery_names = [v["expected"] for v in missing_delivery]
    open_items: list[dict[str, Any]] = []
    if mismatches:
        open_items.append(
            {
                "level": "subject",
                "priority": "P0",
                "code": "L3_BBOX_TIGHTEN",
                "detail": f"收紧 L3 标注框：{', '.join(g['id'] for g in mismatches)}；当前 bbox 与父件相同或未贴合几何。",
                "evidence": str(run_dir / "annotations.json"),
            }
        )
    if raw_swapped:
        open_items.append(
            {
                "level": "subject",
                "priority": "P0",
                "code": "GEOMETRY_BBOX_CONTRACT",
                "detail": f"{len(raw_swapped)} 个部位是旋转矩形口径（size+angle），不是轴对齐框；上游 selfcheck 直接比较原始 size 会误报 SOURCE_INCONSISTENT。统一以 project.json 的 geometry.axis_extent_px 为准。",
                "evidence": str(Path("chain/run_chain.py")),
            }
        )
    if medium_defs:
        for d in medium_defs:
            # SOURCE_INCONSISTENT 是上游用「原始 size vs 轴对齐 bbox」直接比较造成的
            # 旋转件误报；这里以 project.json 的旋转投影结果为准，避免把误报当返工项。
            if d.get("code") == "SOURCE_INCONSISTENT":
                continue
            open_items.append(
                {
                    "level": "subject",
                    "priority": "P1",
                    "code": d.get("code", "MEDIUM_DEFICIENCY"),
                    "detail": d.get("detail", ""),
                    "fix": d.get("fix", ""),
                    "evidence": str(selfcheck_path),
                }
            )
    if unknown_inference:
        open_items.append(
            {
                "level": "contract",
                "priority": "P0",
                "code": "INFERENCE_ENUM",
                "detail": f"实际产物使用 inference={unknown_inference}，规范枚举只定义了 {sorted(INFERENCE_ENUM)}；需在 schema 中正式收录或改为 none+note。",
                "evidence": str(annotations_path),
            }
        )
    open_items.extend(
        [
            {
                "level": "product",
                "priority": "P0",
                "code": "SINGLE_ENTRY",
                "detail": "已提供 chain/run_chain.py 作为统一入口；演示前把 11 步 SKILL 命令收敛为一条可重跑命令。",
                "evidence": "chain/run_chain.py",
            },
            {
                "level": "product",
                "priority": "P0",
                "code": "DEMO_EVIDENCE",
                "detail": "比赛要求 ≥3 张截图 + ≥3 个 Session ID；项目内 .screenshots 为空，需在演示前归档。",
                "evidence": ".screenshots/",
            },
            {
                "level": "product",
                "priority": "P1",
                "code": "TRUE_3D",
                "detail": "当前是正视浮雕（2.5D）：侧视图扁平、部分机臂缺失；需多视角输入/视角归一 + 真实体积建模。",
                "evidence": str(deliverable / "preview" / "3d_sheet.png") if deliverable else "",
            },
            {
                "level": "product",
                "priority": "P1",
                "code": "STEP_EXPORT",
                "detail": "只导出 GLB/OBJ/STL，缺 STEP；机械/装配下游无法直接接收。",
                "evidence": str(deliverable) if deliverable else "",
            },
            {
                "level": "product",
                "priority": "P1",
                "code": "BOM_AND_DOCS",
                "detail": "缺 BOM 采购字段（数量/料号/单价/供应商/交期）、使用说明、装配说明、安装视频、交付回执。",
                "evidence": str(manifest_path),
            },
            {
                "level": "product",
                "priority": "P1",
                "code": "ELECTRICAL_AND_FIRMWARE",
                "detail": "电气仅有 PCB 研究稿；无 KiCad 网表/ERC/DRC/DFM/Gerber，无固件、接口定义、功能测试。",
                "evidence": "deliverables/pcb-research/pcb-research.html",
            },
            {
                "level": "product",
                "priority": "P2",
                "code": "SPEC_CHANGE_CHAIN",
                "detail": "spec.json 方案树、CR→diff→impact→patch→v2、profiles/patterns/指纹缓存仍是设计稿，未落代码。",
                "evidence": "",
            },
            {
                "level": "product",
                "priority": "P2",
                "code": "KNOWLEDGE_INDEX",
                "detail": "知识层已有 SKILL references/查证 JSON/研究报告，但没有检索索引与版本冻结。",
                "evidence": "engine/skills/",
            },
            {
                "level": "product",
                "priority": "P2",
                "code": "TEXT_SKETCH_INPUT",
                "detail": "视频/图片输入已跑通；文字/手稿只作为选帧 query，尚未解析成需求 spec。",
                "evidence": str(run_dir / "frames" / "selection.json"),
            },
        ]
    )

    # ---------------------------------------------------------------- project.json
    deliverables = {
        "manifest": file_info(manifest_path) if manifest_path else None,
        "lineart": [file_info(p) for p in lineart_files],
        "annotations": file_info(annotations_path) if annotations_path else None,
        "color_report": file_info(run_dir / "color" / "color_report.json"),
        "geometry_params": file_info(run_dir / "geometry" / "geometry_params.json"),
        "asset": file_info(asset_path) if asset_path else None,
        "assembly": file_info(assembly_path) if assembly_path else None,
        "selfcheck": file_info(selfcheck_path) if selfcheck_path else None,
        "pipeline_report": file_info(pipeline_path) if pipeline_path else None,
        "previews": [
            file_info(p)
            for p in (
                deliverable.glob("preview/*.png") if deliverable else []
            )
        ],
        "textures": [
            file_info(p)
            for p in (
                deliverable.glob("textures/*.png") if deliverable else []
            )
        ],
        "missing_expected": missing_delivery_names,
    }

    project = {
        "schema": PROJECT_SCHEMA,
        "project_id": subject,
        "generated_at": now_iso(),
        "subject": {
            "id": subject,
            "name": subject_name,
            "type": subject_type,
            "taxonomy": LEVEL_TAXONOMY.get(subject_type, {}),
            "source_run": str(run_dir),
            "source_image": str(selected),
            "lineart_image": str(run_dir / "lineart" / "02c_lineart_abstract.png"),
            "mask_image": str(run_dir / "lineart" / "02_mask.png"),
            "image_size": [image_w, image_h],
        },
        "id_rules": {
            "uid": "{project_id}/{part_id}",
            "artifact_prefix": "M（模块→子模块→零件）",
            "creature_prefix": "O（器官→器官内结构→可建模基元）",
            "derived_prefix": "B（3D 合成的基体，不属于上游标注）",
        },
        "source_priority": [
            "annotations.<field>：声明值（人工/AI 判断），保留原值",
            "geometry.<field>：拟合值（脚本），旋转矩形用 size+angle 表达",
            "asset.<field>：渲染值（脚本），材质基色可能与分析色不同角色",
            "selfcheck.<field>：判定值（脚本），唯一是否通过的依据",
            "冲突不覆盖，写入 parts[].conflicts 与 gates.G4.stats",
        ],
        "parts": parts,
        "geometry_contract": geom_contract,
        "assets": {
            "asset_json": str(asset_path) if asset_path else None,
            "assembly_json": str(assembly_path) if assembly_path else None,
            "glb": str(exports["glb"]) if deliverable and exports.get("glb") else None,
            "glb_exploded": str(exports["exploded"]) if deliverable and exports.get("exploded") else None,
            "obj": str(exports["obj"]) if deliverable and exports.get("obj") else None,
            "stl": str(exports["stl"]) if deliverable and exports.get("stl") else None,
            "textures": [str(p) for p in (deliverable.glob("textures/*.png") if deliverable else [])],
            "previews": [str(p) for p in (deliverable.glob("preview/*.png") if deliverable else [])],
            "units": (assembly.get("assembly") or {}).get("units"),
            "coordinate_system": (assembly.get("assembly") or {}).get("coordinate_system"),
            "explode_axis": (assembly.get("assembly") or {}).get("explode_axis"),
        },
        "gates": {
            gid: {
                "name": g["name"],
                "status": g["status"],
                "pass": g["pass"],
                "severity": g["severity"],
                "violations": len(g["violations"]),
            }
            for gid, g in gates.items()
        },
        "deliverables": deliverables,
        "open_items": open_items,
    }

    # parts.csv：结构件清单（不是完整 BOM；采购字段明确留空）
    csv_rows = []
    for p in parts:
        g = p.get("geometry") or {}
        csv_rows.append(
            {
                "uid": p["uid"],
                "id": p["id"],
                "level": p.get("level"),
                "parent": p.get("parent") or "",
                "label": p.get("label"),
                "function": p.get("function"),
                "visibility": p.get("visibility") or "",
                "inference": p.get("inference") or "",
                "confidence": p.get("confidence"),
                "hypothesis": p.get("hypothesis"),
                "color_report_hex": (p.get("color") or {}).get("report_hex") or "",
                "color_family": (p.get("color") or {}).get("report_family") or "",
                "asset_material_hex": (p.get("color") or {}).get("asset_material_hex") or "",
                "geometry_primitive": g.get("primitive") or "",
                "geometry_center_px": ",".join(str(v) for v in g.get("center_px", [])) if g.get("center_px") else "",
                "geometry_size_oriented_px": ",".join(str(v) for v in g.get("size_oriented_px", [])) if g.get("size_oriented_px") else "",
                "geometry_angle_deg": g.get("angle_deg", ""),
                "geometry_axis_extent_px": ",".join(str(v) for v in g.get("axis_extent_px", [])) if g.get("axis_extent_px") else "",
                "mesh_triangles": (p.get("mesh") or {}).get("triangles") or "",
                "manifold_ratio": (p.get("mesh") or {}).get("manifold_ratio") or "",
                "socket_count": (p.get("mesh") or {}).get("sockets") or 0,
                "derived": p.get("derived"),
                "bom_quantity": "",
                "bom_part_number": "",
                "bom_unit_price": "",
                "bom_supplier": "",
                "bom_lead_time": "",
            }
        )

    # ---------------------------------------------------------------- 汇总
    fail_hard = [gid for gid, g in gates.items() if g["status"] == "fail" and g["severity"] == "hard"]
    fail_soft = [gid for gid, g in gates.items() if g["status"] == "fail" and g["severity"] == "soft"]
    skipped = [gid for gid, g in gates.items() if g["status"] == "skipped"]
    passed = [gid for gid, g in gates.items() if g["status"] == "pass"]
    report = {
        "schema": REPORT_SCHEMA,
        "subject": subject,
        "generated_at": now_iso(),
        "run_dir": str(run_dir),
        "deliverable_dir": str(deliverable) if deliverable else None,
        "out_dir": str(out_dir),
        "summary": {
            "pass": len(passed),
            "fail_hard": len(fail_hard),
            "fail_soft": len(fail_soft),
            "skipped": len(skipped),
            "passed_gates": passed,
            "hard_fail_gates": fail_hard,
            "soft_fail_gates": fail_soft,
            "skipped_gates": skipped,
            "visual_chain_status": (
                "pass_with_issues"
                if all(gates[g]["status"] == "pass" for g in ("G0", "G1", "G2", "G3", "G5"))
                and gates["G4"]["status"] != "pass"
                else ("pass"
                      if all(gates[g]["status"] == "pass" for g in ("G0", "G1", "G2", "G3", "G4", "G5"))
                      else "blocked")
            ),
            "delivery_chain_status": "pass" if gates["G6"]["status"] == "pass" else "blocked",
            "functional_chain_status": "not_implemented",
        },
        "gates": gates,
        "open_items": open_items,
    }

    print(f"[{subject}] gates: pass={len(passed)} hard_fail={len(fail_hard)} soft_fail={len(fail_soft)} skipped={len(skipped)}")
    for gid, g in gates.items():
        print(f"  {gid} {g['name']}: {g['status']} ({g['severity']}) violations={len(g['violations'])}")

    if args.no_write:
        return (1 if (fail_hard and args.strict) else 0)

    out_dir.mkdir(parents=True, exist_ok=True)
    gates_dir = out_dir / "gates"
    gates_dir.mkdir(exist_ok=True)

    with (out_dir / "project.json").open("w", encoding="utf-8") as fh:
        json.dump(project, fh, ensure_ascii=False, indent=2)
    with (out_dir / "chain_report.json").open("w", encoding="utf-8") as fh:
        json.dump(report, fh, ensure_ascii=False, indent=2)
    for gid, g in gates.items():
        with (gates_dir / f"{gid}.json").open("w", encoding="utf-8") as fh:
            json.dump(g, fh, ensure_ascii=False, indent=2)
    with (out_dir / "parts.csv").open("w", encoding="utf-8-sig", newline="") as fh:
        writer = csv.DictWriter(fh, fieldnames=list(csv_rows[0].keys()) if csv_rows else [])
        if csv_rows:
            writer.writeheader()
            writer.writerows(csv_rows)

    print(f"  wrote {out_dir / 'project.json'}")
    print(f"  wrote {out_dir / 'chain_report.json'}")
    print(f"  wrote {out_dir / 'parts.csv'}")
    print(f"  wrote {gates_dir / 'G0.json'} ... {gates_dir / 'G7.json'}")
    return (1 if (fail_hard and args.strict) else 0)


if __name__ == "__main__":
    sys.exit(main())
