"""生成工程件实体（STL）与三视图工程图（SVG）。

几何不再是一根根方块：每个件按「截面 + 孔 + 倒角 / 壁厚」建模，由 `part_geom` 统一出面表，
STL 与 STEP 共用同一份几何（体积、包围盒必须一致）。
孔按 16 边形近似、倒角为 45° 平面；圆角、拔模、螺纹与垂直于挤出轴的螺栓孔仍未建模，
逐件写进 assumptions，不假装是可投产模型。
"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import (ensure_dir, load_json, now_iso, save_json, sha256_file,
                     utf8_stdout, view_svg, write_stl_binary)

import part_geom

# 未注公差与表面处理：按工艺给默认档，投产前由工艺员确认
NOTES = {
    "cnc_aluminum": {"tolerance": "ISO 2768-m", "surface": "阳极氧化 10 μm（外观面）",
                     "edge": "锐边去毛刺 R0.3",
                     "draft": "不适用（铣削无脱模要求）",
                     "tolerances": {"关键孔距": "±0.10", "板厚": "±0.10", "孔径": "H8（通孔 +0.15）",
                                    "形位": "平面度 0.10 / 平行度 0.10"}},
    "sls": {"tolerance": "ISO 2768-c", "surface": "喷砂（可选）", "edge": "清粉、去支撑",
            "draft": "不适用（SLS 粉床无脱模方向）",
            "tolerances": {"关键孔距": "±0.25", "壁厚": "±0.30", "孔径": "±0.20（需铰孔）"}},
}

# 逐件的螺纹 / 孔位依据：孔位是设计假设，必须「可调」或「现场配作」，否则 G9 fail
DEFAULT_FEATURE = {"hole_basis": "assumed", "hole_adjustable": False,
                   "hole_note": "现场配作（按实物机架配钻）", "threads": []}

FEATURES = {
    "body_frame": {
        "hole_basis": "assumed", "hole_adjustable": False,
        "hole_note": "8 个 φ3.4 为机架固定通孔，现场按机臂配作；4 个 φ2.5 为 M3 螺纹底孔",
        "threads": [{"spec": "M3×0.5", "count": 4, "tap_drill_mm": 2.5, "depth_note": "通扣（板厚 4）"}],
        "tolerances": {"关键孔距": "±0.10", "安装面平面度": "0.10"},
    },
    "battery_tray": {
        "hole_basis": "adjustable", "hole_adjustable": True,
        "hole_note": "2 条 16×6 长槽为电池绑带可调位；4 个 φ3.4 现场配作",
        "threads": [],
    },
    "arm_fl": {"hole_basis": "not_applicable", "hole_adjustable": False,
               "hole_note": "", "threads": []},
    "arm_fr": {"hole_basis": "not_applicable", "hole_adjustable": False,
               "hole_note": "", "threads": []},
    "arm_rl": {"hole_basis": "not_applicable", "hole_adjustable": False,
               "hole_note": "", "threads": []},
    "arm_rr": {"hole_basis": "not_applicable", "hole_adjustable": False,
               "hole_note": "", "threads": []},
    "leg_left": {"hole_basis": "assumed", "hole_adjustable": False,
                 "hole_note": "现场配作（起落架与机臂贴合后配钻）", "threads": []},
    "leg_right": {"hole_basis": "assumed", "hole_adjustable": False,
                  "hole_note": "现场配作（起落架与机臂贴合后配钻）", "threads": []},
    "gimbal_bracket": {
        "hole_basis": "assumed", "hole_adjustable": False,
        "hole_note": "4 个 φ3.2 按云台减振球实际孔距配作",
        "threads": [{"spec": "M2.5×0.45", "count": 0, "tap_drill_mm": 2.05, "depth_note": "预留"}],
    },
}

DENSITY = {"6061-t6": 2.70e-3, "pa12": 1.01e-3}   # g/mm³

# 产品档案可覆盖逐件孔位依据（洞见：档案里给的 hole_basis 必须与实物配作策略一致）
import pc_core  # noqa: E402
FEATURES = {**FEATURES, **((pc_core.PROFILE or {}).get("features") or {})}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="生成工程件 STL 与名义工程图")
    ap.add_argument("--split", required=True)
    ap.add_argument("--out", required=True, help="输出目录（stl/ 与 drawings/）")
    args = ap.parse_args()

    split = load_json(args.split)
    out = os.path.abspath(args.out)
    stl_dir = ensure_dir(os.path.join(out, "stl"))
    # 名义工程图放 drawings/nominal/：drawings/ 根目录归生产图（drawing_build.py）独占，
    # 两个写出器不得共用一个文件名，否则谁后跑谁覆盖（G12 按根目录计数）。
    drw_dir = ensure_dir(os.path.join(out, "drawings", "nominal"))

    rows = []
    for part in split["engineering"]:
        dims = [float(x) for x in part["dims_mm"]]
        geo = part_geom.build(part["part"], dims, part["process"])
        verts, tris = part_geom.mesh(geo)
        stl_path = os.path.join(stl_dir, f'{part["part"]}.stl')
        write_stl_binary(stl_path, verts, tris)

        vol = round(part_geom.volume(geo), 3)
        rho = DENSITY.get(str(part["material"]).lower(), 2.70e-3)
        mass = round(abs(vol) * rho, 2)

        feats = part_geom.describe(geo)
        spec = NOTES.get(part["process"], NOTES["cnc_aluminum"])
        meta = FEATURES.get(part["part"], DEFAULT_FEATURE)
        tol = dict(spec["tolerances"], **(meta.get("tolerances") or {}))
        notes = [f'未注公差 {spec["tolerance"]}（GB/T 1804 同级）',
                 f'表面处理 {spec["surface"]}',
                 f'锐边 {spec["edge"]}',
                 "特征：" + "；".join(feats),
                 "公差：" + "；".join(f"{k} {v}" for k, v in tol.items()),
                 f'拔模：{spec["draft"]}',
                 f'孔位依据：{meta["hole_basis"]}'
                 + (f'（{meta["hole_note"]}）' if meta.get("hole_note") else "")]
        if meta.get("threads"):
            notes.append("螺纹：" + "；".join(
                f'{t["spec"]} 底孔 φ{t["tap_drill_mm"]}×{t["count"]}' for t in meta["threads"]))
        notes.append("STEP 中圆孔为真圆柱面（CYLINDRICAL_SURFACE），STL 仍为多边形近似；"
                     "四角圆角按折面近似（不是曲面圆角）；垂直于挤出轴的孔未建模"
                     if geo.get("circles") else
                     "本件为抽壳/口袋件（多腔体面表），STEP 走通用平面面写出："
                     "孔壁为多边形平面、不是圆柱面；壁厚/底厚按名义等壁厚")
        view_svg(part, dims, os.path.join(drw_dir, f'{part["part"]}_drawing.svg'), notes)

        rows.append({
            "part": part["part"], "label": part["label"], "spec_node": part["spec_node"],
            "source": part["source"], "process": part["process"],
            "material": part["material"], "dims_mm": dims,
            "tolerance": spec["tolerance"], "surface": spec["surface"],
            "tolerances": tol, "draft": spec["draft"],
            "threads": meta.get("threads", []),
            "hole_basis": meta["hole_basis"], "hole_adjustable": meta["hole_adjustable"],
            "hole_note": meta.get("hole_note", ""),
            "volume_mm3": vol, "mass_g": mass,
            "volume_exact_mm3": (round(geo["volume_exact_mm3"], 3)
                                 if geo.get("volume_exact_mm3") else None),
            "step_curved": bool(geo.get("circles")) and
            len(geo["circles"]) == geo["features"]["holes"],
            "bbox_mm": [round(geo["hi"][i] - geo["lo"][i], 3) for i in range(3)],
            "features": feats,
            "hole_count": geo["features"]["holes"],
            "struct_t_mm": geo["features"].get("struct_t_mm", dims[2]),
            "shell": geo["features"].get("shell"),
            "floor_mm": geo["features"].get("floor_mm"),
            "wall_mm": geo["features"].get("wall_mm"),
            "pocket_count": geo["features"].get("pocket_count"),
            "boss_count": geo["features"].get("boss_count"),
            "triangles": len(tris),
            "stl": os.path.relpath(stl_path, out).replace("\\", "/"),
            "stl_sha256": sha256_file(stl_path),
            "drawing": os.path.relpath(os.path.join(drw_dir, f'{part["part"]}_drawing.svg'), out)
            .replace("\\", "/"),
            "assumptions": list(part.get("assumptions", [])) + [
                "孔位为设计假设（按机臂/四角/云台安装位排布），未与真实机架孔距核对；已按可调/配作声明",
                "圆孔按 12/16/20 边形近似（内接），实际通流面积略小",
                "四角圆角用 4 段折面近似（半径 1.5–2 mm），不是真圆柱面",
            ] + ([
                f'抽壳/口袋：底板 {geo["features"]["floor_mm"]} mm'
                + (f'、侧壁 {geo["features"]["wall_mm"]} mm' if geo["features"].get("wall_mm") else '')
                + "（等壁厚假设，未做拔模、未加 R 角过渡）",
                "抽壳件按「开口朝 +Z 的打印/装夹姿态」建模；装配时按原坐标摆放，翻转姿态未单独出图",
            ] if geo["features"].get("shell") else []),
        })

    # 孔位依据审计：凡 basis=assumed 的件，必须「可调（长圆槽）」或「现场配作」，
    # 否则 G9 直接 fail —— 把「没核对孔距」变成机器可判的状态，而不是一句免责。
    audit = []
    for r in rows:
        basis = r["hole_basis"]
        ok = basis == "not_applicable" or r["hole_adjustable"] or bool(r["hole_note"])
        audit.append({"part": r["part"], "basis": basis,
                      "adjustable": r["hole_adjustable"], "note": r["hole_note"], "pass": ok})
    audit_pass = all(a["pass"] for a in audit)

    payload = {
        "schema": "productchain/nominal@2",
        "generated_at": now_iso(),
        "scale_mm_per_px": split.get("scale_mm_per_px"),
        "geometry_engine": "part_geom.py（截面多边形 + 孔 + 挤出；STL 用多边形，STEP 圆孔用 circles 写真圆柱面）",
        "parts": rows,
        "hole_audit": audit,
        "summary": {
            "count": len(rows),
            "total_mass_g": round(sum(r["mass_g"] for r in rows), 1),
            "total_holes": sum(r["hole_count"] for r in rows),
            "triangles": sum(r["triangles"] for r in rows),
            "tapped_holes": sum(sum(t["count"] for t in r["threads"]) for r in rows),
            "step_curved_parts": sum(1 for r in rows if r.get("step_curved")),
            "hole_audit_pass": audit_pass,
            "hole_basis_counts": {b: sum(1 for r in rows if r["hole_basis"] == b)
                                  for b in ("assumed", "adjustable", "not_applicable")},
            "note": "STEP 里圆孔为真圆柱面（CYLINDRICAL_SURFACE），STL 仍按 12/16/20 边形近似"
                    "（STL 格式只有三角面）；volume_mm3 为网格体积、volume_exact_mm3 为解析体积（扣 πr²）；"
                    "四角圆角仍为折面；螺纹按底孔建模并标注；公差在图纸注记（不做 AP242 PMI）；"
                    "拔模对 CNC/SLS 不适用；垂直于挤出轴的孔未建模",
        },
    }
    save_json(os.path.join(out, "nominal.json"), payload)
    print(json.dumps({"pass": True, "parts": len(rows),
                      "holes": payload["summary"]["total_holes"],
                      "tapped": payload["summary"]["tapped_holes"],
                      "hole_audit": audit_pass,
                      "triangles": payload["summary"]["triangles"],
                      "mass_g": payload["summary"]["total_mass_g"], "out": out},
                     ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
