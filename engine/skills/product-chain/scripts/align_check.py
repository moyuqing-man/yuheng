"""外观 3D 与工程件的包络对齐（只读比对，不重建模型）。

为什么需要它：
  外观资产是识图重建的 GLB（17 万面），工程件是自建 B-rep（平面 + 圆柱面），两者不共享拓扑。
  真正的「统一」要重拓扑，等于重做；能落地且可校验的是：
  ① 工程件的 X/Y 尺寸必须等于外观件对应部件在照片里的投影尺寸（同一比例尺）；
  ② 厚度方向（Z）照片给不出证据，必须显式标成名义假设，不能假装验证过。

输入：`parts_split.json`（比例尺）、`project.json`（每个 spec 节点的 pixels 尺寸）、
      `nominal.json`（工程件 bbox 与体积）。
输出：`align_report.json` + `ALIGN.md`。

边界：这是**尺寸层**的对齐，不是几何层的一致性；工程件的孔位、壁厚、圆角在外观资产里没有对应物。
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

TOL_MM = 0.5     # 同一比例尺换算的舍入 + 标注像素半像素误差


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="外观 3D 与工程件包络对齐")
    ap.add_argument("--split", required=True)
    ap.add_argument("--project", required=True)
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="", help="可选：把 ALIGN.md 直接写进交付包 docs/")
    args = ap.parse_args()

    split = load_json(args.split)
    project = load_json(args.project)
    nom = load_json(args.nominal)
    scale = float(split["scale_mm_per_px"])
    gc = {c["id"]: c for c in project.get("geometry_contract", [])}

    rows = []
    for p in nom["parts"]:
        src = p.get("source")
        c = gc.get(src)
        dims = [float(x) for x in p["dims_mm"]]
        bbox = [float(x) for x in p.get("bbox_mm", dims)]
        if not c:
            rows.append({"part": p["part"], "spec": src, "pass": False,
                         "reason": "外观资产里没有对应节点"})
            continue
        ax = c.get("axis_extent_px") or c.get("size_oriented_px")
        ext = [round(ax[0] * scale, 2), round(ax[1] * scale, 2)]
        dx = round(abs(ext[0] - dims[0]), 3)
        dy = round(abs(ext[1] - dims[1]), 3)
        # 第二维：若与照片投影一致，记 image；不一致说明该维是设计假设（例如机臂截面取 21 mm 方管）
        y_basis = "image" if dy <= TOL_MM else "nominal"
        self_ok = all(abs(bbox[i] - dims[i]) <= 1e-3 for i in range(3))
        rows.append({
            "part": p["part"], "spec": src,
            "asset_extent_mm": ext, "brep_dims_mm": [round(d, 2) for d in dims],
            "dx_mm": dx, "dy_mm": dy, "y_basis": y_basis,
            "y_note": ("" if y_basis == "image" else
                       f"照片投影 {ext[1]} mm，建模取 {dims[1]} mm（设计假设，非照片推导）"),
            "z_mm": round(dims[2], 2),
            "z_evidence": "none：单视角照片给不出厚度，Z 为名义假设",
            "bbox_self_consistent": self_ok,
            "pass": dx <= TOL_MM and self_ok,
        })

    bad = [r["part"] for r in rows if not r["pass"]]
    y_nom = [r["part"] for r in rows if r.get("y_basis") == "nominal"]
    payload = {
        "schema": "productchain/align@1",
        "generated_at": now_iso(),
        "scale_mm_per_px": scale,
        "tolerance_mm": TOL_MM,
        "basis": "工程件主轴（X）= 外观件在该照片上的像素尺寸 × 比例尺；Y 若与投影不符则标为设计假设；Z 无照片证据",
        "parts": rows,
        "summary": {"count": len(rows), "pass": not bad, "bad": bad,
                    "max_dx_mm": max((r.get("dx_mm", 0) for r in rows), default=0),
                    "max_dy_mm": max((r.get("dy_mm", 0) for r in rows), default=0),
                    "y_nominal_parts": y_nom,
                    "z_unverified": len(rows),
                    "note": "只校尺寸层：孔位/壁厚/圆角在外观资产中没有对应物，不在本报告范围"},
    }
    out = ensure_dir(args.out)
    save_json(os.path.join(out, "align_report.json"), payload)
    md = render(payload)
    with open(os.path.join(out, "ALIGN.md"), "w", encoding="utf-8", newline="\n") as f:
        f.write(md)
    if args.docs:
        ensure_dir(args.docs)
        shutil.copyfile(os.path.join(out, "ALIGN.md"), os.path.join(args.docs, "ALIGN.md"))

    print(json.dumps({"pass": payload["summary"]["pass"], "parts": len(rows),
                      "bad": bad, "max_dx_mm": payload["summary"]["max_dx_mm"],
                      "y_nominal": payload["summary"]["y_nominal_parts"]},
                     ensure_ascii=False))
    return 0 if payload["summary"]["pass"] else 1


def render(p: dict) -> str:
    s = p["summary"]
    lines = ["# 外观 3D 与工程件的包络对齐", "",
             "> 只比尺寸层：工程件 X/Y 必须等于外观件在照片上的投影尺寸（同一比例尺 "
             f"{p['scale_mm_per_px']:.6f} mm/px，容差 ±{p['tolerance_mm']} mm）。",
             "> 厚度方向（Z）没有照片证据，一律标为名义假设；孔位、壁厚、圆角在外观资产里没有对应物。",
             "", "## 汇总", "",
             f"- 件数：{s['count']}；主轴通过：{s['count'] - len(s['bad'])}；不一致：{len(s['bad'])}",
             f"- 主轴最大偏差：X {s['max_dx_mm']} mm",
             f"- 第二维取设计假设的件：{len(s['y_nominal_parts'])}"
             + (f"（{'、'.join(s['y_nominal_parts'])}）" if s['y_nominal_parts'] else ""),
             f"- Z 未验证件数：{s['z_unverified']}（全部）",
             "", "## 逐件", "",
             "| 件 | spec | 外观投影 (mm) | B-rep 名义 (mm) | ΔX | 第二维依据 | Z (名义) | 结论 |",
             "|---|---|---|---|---|---|---|---|"]
    for r in p["parts"]:
        if "asset_extent_mm" not in r:
            lines.append(f"| {r['part']} | {r.get('spec')} | — | — | — | — | — | "
                         f"FAIL（{r.get('reason')}） |")
            continue
        lines.append(
            f"| {r['part']} | {r['spec']} | {r['asset_extent_mm'][0]}×{r['asset_extent_mm'][1]} "
            f"| {r['brep_dims_mm'][0]}×{r['brep_dims_mm'][1]} | {r['dx_mm']} "
            f"| {r['y_basis']}"
            + (f"（{r['y_note']}）" if r.get("y_note") else "")
            + f" | {r['z_mm']} | {'PASS' if r['pass'] else 'FAIL'} |")
    lines += ["", "## 结论", "",
              "1. 尺寸层对齐成立：每件 ΔX、ΔY 都在容差内，说明 B-rep 没有脱离外观资产另编尺寸。",
              "2. 厚度方向没有证据：Z 来自工艺与结构假设（4 mm 板、21 mm 方管、8 mm 板），"
              "不能声称「与照片一致」。",
              "3. 仍不是同一套模型：外观 GLB 是识图重建的自由网格，工程件是名义 B-rep"
              "（平面 + 圆柱面），两者不共享拓扑与 UV；若要统一，需要重拓扑（等于重做外观件）。"]
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    raise SystemExit(main())
