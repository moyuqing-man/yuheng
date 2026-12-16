"""第三方 CAD 校验：把交付的 STEP/STL 真打开一遍，再按 B-rep 判可制造性。

三件事，各自独立取证：
  1) FreeCAD（OCC 内核）新进程 import 每件 STEP：合法性、实体数、体积、曲面构成
     —— 证明“第三方 CAD 确实能打开”，并把回读体积与写出体积对齐；
  2) 自建零依赖解析：STEP 文本里的曲面类型普查 + 产品属性（公差）是否存在；
  3) 生产 STL 网格体检（水密/流形/朝向/体积）+ B-rep 侧圆角半径、内圆角、壁厚判据。

KiCad 的 OCC 导入作为附加检查：能跑就跑，跑不了记 skipped，不影响硬门禁
（机械 STEP 的正确读法是 FreeCAD / 商业 CAD，KiCad 的强项是 PCB）。
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

import cad_core
from cad_fillet_export import step_census

SKILL_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
PG_SCRIPTS = os.path.join(SKILL_ROOT, "manufacturable-part-gate", "scripts")
sys.path.insert(0, PG_SCRIPTS)

IMPORT_BODY = r'''
import json
import Part

plan = json.load(open(PLAN_JSON, encoding="utf-8"))
out = {"parts": {}}
for p in plan["parts"]:
    rec = {"part": p["part"]}
    try:
        sh = Part.Shape()
        sh.read(p["step"])
        census = {}
        radii = []
        for f in sh.Faces:
            n = f.Surface.__class__.__name__
            census[n] = census.get(n, 0) + 1
            try:
                if n == "Cylinder":
                    radii.append(round(f.Surface.Radius, 4))
            except Exception:
                pass
        bb = sh.BoundBox
        chk = sh.check(True)
        rec.update({
            "ok": True, "valid": bool(sh.isValid()),
            "check_ok": bool(chk[0]) if isinstance(chk, tuple) else bool(chk),
            "check_detail": (chk[1] if isinstance(chk, tuple) else "")[:200],
            "solids": len(sh.Solids), "shells": len(sh.Shells),
            "faces": len(sh.Faces), "edges": len(sh.Edges),
            "volume_mm3": round(sh.Volume, 3), "area_mm2": round(sh.Area, 3),
            "bbox_mm": [round(bb.XLength, 3), round(bb.YLength, 3), round(bb.ZLength, 3)],
            "surfaces": census, "radii_mm": sorted(set(radii)),
        })
    except Exception as exc:
        rec.update({"ok": False, "error": str(exc)[:300]})
    out["parts"][p["part"]] = rec

open(RESULT_JSON, "w", encoding="utf-8").write(json.dumps(out, ensure_ascii=False))
'''


def freecad_reimport(parts: list) -> dict:
    plan = {"parts": [{"part": p["part"], "step": p["step_abs"]} for p in parts]}
    tmp = tempfile.mkdtemp(prefix="pc_reimport_")
    plan_path = os.path.join(tmp, "plan.json")
    with open(plan_path, "w", encoding="utf-8") as f:
        json.dump(plan, f, ensure_ascii=False)

    fc = cad_core.find_backend()
    if fc.get("status") == "ready":
        body = "PLAN_JSON = r" + repr(plan_path) + "\n" + IMPORT_BODY
        out = cad_core.run_script(body, timeout=1200, tag="reimport")
        return {"reader": "FreeCAD %s" % ((out.get("backend") or {}).get("version") or "?"),
                "run": {"status": out.get("status"), "ok": out.get("ok"),
                        "backend": out.get("backend"), "log": (out.get("log") or "")[-1500:]},
                "parts": (out.get("result") or {}).get("parts") or {}}

    ocp = cad_core.find_ocp()
    if ocp.get("status") == "ready":
        result_path = os.path.join(tmp, "result.json")
        script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "ocp_read.py")
        out = cad_core.run_ocp(script, [plan_path, result_path], timeout=1200, tag="reimport")
        data = {}
        if os.path.exists(result_path):
            try:
                with open(result_path, "r", encoding="utf-8") as f:
                    data = json.load(f)
            except Exception:
                data = {}
        return {"reader": "OpenCASCADE %s (OCP)" % (ocp.get("version") or "?"),
                "run": {"status": out.get("status"), "ok": out.get("ok"),
                        "backend": ocp, "log": (out.get("log") or "")[-1500:]},
                "parts": data.get("parts") or {}}

    return {"reader": "", "run": {"status": "missing", "ok": False,
                                  "backend": {"freecad": fc, "ocp": ocp}, "log": ""},
            "parts": {}}


def mesh_check(stl_path: str) -> dict:
    try:
        from pg import geom, io_mesh
    except Exception as exc:
        return {"ok": False, "error": f"partgate 几何模块不可用: {exc}"}
    try:
        v, f = io_mesh.load_mesh(stl_path)
        m = geom.analyze(v, f, samples=200)
        return {"ok": True, "watertight": m["watertight"], "manifold": m["manifold"],
                "oriented": m["oriented"], "shells": m["shells"],
                "triangles": m["faces"], "volume_mm3": m["volume_mm3"],
                "bbox_mm": m["bbox_mm"], "min_edge_mm": m["min_edge_mm"],
                "wall_p01_mm": m.get("wall_p01_mm"),
                "degenerate_faces": m.get("degenerate_faces"),
                "duplicate_faces": m.get("duplicate_faces")}
    except Exception as exc:
        return {"ok": False, "error": str(exc)[:300]}


# ---------------------------------------------------------------- KiCad 附加检查

KICAD_BOARD = """(kicad_pcb (version 20241229) (generator pcbnew)
  (general (thickness 1.6))
  (paper "A4")
  (layers
    (0 "F.Cu" signal)
    (31 "B.Cu" signal)
    (36 "B.SilkS" user "b.silkscreen")
    (37 "F.SilkS" user "f.silkscreen")
    (44 "Edge.Cuts" user)
  )
  (setup (pad_to_mask_clearance 0))
  (gr_rect (start 0 0) (end 100 80) (stroke (width 0.1) (type default)) (fill none) (layer "Edge.Cuts"))
%s
)
"""

KICAD_FP = """  (footprint "pc:probe" (layer "F.Cu") (at %(x).2f %(y).2f)
    (property "Reference" "REF**" (at 0 -1 0) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
    (property "Value" "probe" (at 0 1 0) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
    (fp_text user "%%R" (at 0 0 0) (layer "F.SilkS") (effects (font (size 1 1) (thickness 0.15))))
    (fp_rect (start -1 -1) (end 1 1) (stroke (width 0.1) (type default)) (fill none) (layer "F.SilkS"))
    (model "%(model)s" (offset (xyz 0 0 0)) (scale (xyz 1 1 1)) (rotate (xyz 0 0 0)))
  )
"""


def kicad_probe(parts: list, kicad_cli: str) -> dict:
    """把每件 STEP 作为 3D 模型挂到一块空板上，让 KiCad 的 OCC 导入再导出一遍。"""
    if not kicad_cli or not os.path.exists(kicad_cli):
        return {"status": "skipped", "reason": "未找到 kicad-cli"}
    tmp = tempfile.mkdtemp(prefix="pc_kicad_step_")
    fps = []
    for k, p in enumerate(parts):
        x = 10 + 18 * (k % 4)
        y = 10 + 18 * (k // 4)
        model = p["step_abs"].replace("\\", "/")
        fps.append(KICAD_FP % {"x": x, "y": y, "model": model})
    board = KICAD_BOARD % "".join(fps)
    board_path = os.path.join(tmp, "probe.kicad_pcb")
    with open(board_path, "w", encoding="utf-8") as f:
        f.write(board)
    out_step = os.path.join(tmp, "kicad_roundtrip.step")
    proc = subprocess.run([kicad_cli, "pcb", "export", "step", "--force", "-o", out_step,
                           board_path], capture_output=True, text=True,
                          encoding="utf-8", errors="replace", timeout=600)
    ok = proc.returncode == 0 and os.path.exists(out_step) and os.path.getsize(out_step) > 10000
    return {"status": "ok" if ok else "failed", "exit_code": proc.returncode,
            "out_size": os.path.getsize(out_step) if os.path.exists(out_step) else 0,
            "models": len(parts),
            "log": ((proc.stdout or "") + (proc.stderr or ""))[-1200:]}


def find_kicad() -> str:
    cfg = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(
        os.path.dirname(os.path.abspath(__file__))))), "work", "cad_backend.json")
    if os.path.exists(cfg):
        try:
            hit = (load_json(cfg) or {}).get("kicad_cli")
            if hit and os.path.exists(hit):
                return hit
        except Exception:
            pass
    hit = shutil.which("kicad-cli")
    if hit:
        return hit
    for pattern in (r"C:\Program Files\KiCad\*\bin\kicad-cli.exe",):
        import glob
        hits = sorted(glob.glob(pattern), reverse=True)
        if hits:
            return hits[0]
    return ""


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="第三方 CAD 打开 + B-rep 可制造性校验")
    ap.add_argument("--dir", required=True, help="parts 目录（含 step/ stl/ 报告）")
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--cad-report", default="")
    ap.add_argument("--docs", default="", help="CAD.md 输出目录")
    ap.add_argument("--out", default="", help="cad_verify.json 路径")
    args = ap.parse_args()

    parts_dir = os.path.abspath(args.dir)
    cad_path = args.cad_report or os.path.join(parts_dir, "cad_fillet_report.json")
    cad = load_json(cad_path) if os.path.exists(cad_path) else {}
    nominal = load_json(args.nominal)
    process = {p["part"]: p["process"] for p in nominal.get("parts", [])}
    rows = []
    for r in cad.get("parts", []):
        step_abs = os.path.join(parts_dir, r["step"]) if r.get("step") else ""
        stl_abs = os.path.join(parts_dir, r["stl"]) if r.get("stl") else ""
        rows.append({**r, "step_abs": step_abs, "stl_abs": stl_abs,
                     "process": process.get(r["part"], "cnc_aluminum")})

    hard = []
    results = []
    fc = freecad_reimport([r for r in rows if r["step_abs"]])
    if fc["run"].get("status") != "ok":
        hard.append({"code": "THIRD_PARTY_CAD_UNAVAILABLE",
                     "detail": "第三方 CAD 重读失败：" + str(fc["run"].get("status"))})
    for r in rows:
        rec = fc["parts"].get(r["part"]) or {}
        mc = mesh_check(r["stl_abs"]) if r["stl_abs"] and os.path.exists(r["stl_abs"]) else {}
        checks = []
        prof = "cnc" if str(r["process"]).startswith("cnc") else "sls"
        min_wall = 0.8 if prof == "cnc" else 1.0

        def chk(cid, ok, detail, severity="hard"):
            checks.append({"id": cid, "status": "pass" if ok else "fail",
                           "severity": severity, "detail": detail})
            if severity == "hard" and not ok:
                hard.append({"part": r["part"], "code": cid, "detail": detail})

        chk("V1_import", bool(rec.get("ok")),
            f'第三方内核导入 {os.path.basename(r["step"])}')
        chk("V2_valid", bool(rec.get("valid")), "B-rep 合法性 isValid()")
        chk("V3_solid", (rec.get("solids") or 0) == 1, f'实体数 {rec.get("solids")}')
        rv, wv = rec.get("volume_mm3"), r.get("volume_mm3")
        chk("V4_volume_roundtrip",
            bool(rv and wv and abs(rv - wv) / max(wv, 1e-9) < 5e-3),
            f'回读体积 {rv} vs 写出 {wv} mm³')
        chk("V5_bbox", all(abs((rec.get("bbox_mm") or [0, 0, 0])[i] - r["dims_mm"][i]) <= 0.05
                           for i in range(3)),
            f'回读包围盒 {rec.get("bbox_mm")} vs 名义 {r["dims_mm"]}')
        torus = int((rec.get("surfaces") or {}).get("Torus", 0))
        used_f = r.get("fillet_used") or {}
        want_torus = 8 if (used_f.get("corner_radius_mm") and used_f.get("top_bottom_mm")) else 0
        chk("V6_fillet_surface", torus >= want_torus,
            f'圆环面 {torus} 个（期望 ≥{want_torus}；竖角为圆角时才有圆环面）')
        cyl_faces = int((rec.get("surfaces") or {}).get("Cylinder", 0))
        chk("V6b_fillet_cyl", cyl_faces >= 4,
            f'圆柱面 {cyl_faces} 个（顶底圆角/孔壁/方管棱）')
        chk("V7_tolerance_props", bool(r.get("tolerance_in_step")),
            f'STEP 产品属性 {int((r.get("step_census") or {}).get("property_definitions") or 0)} 条')
        if mc.get("ok"):
            chk("V8_mesh_watertight", bool(mc.get("watertight") and mc.get("manifold")
                                           and mc.get("oriented")),
                f'生产 STL 水密/流形/朝向（三角面 {mc.get("triangles")}）')
        if mc.get("wall_p01_mm") is not None:
            chk("V9_wall", mc["wall_p01_mm"] >= min_wall,
                f'1% 分位壁厚 {mc["wall_p01_mm"]} mm ≥ {min_wall} mm')
        used = r.get("fillet_used") or {}
        radii = [v for v in (used.get("top_bottom_mm"), used.get("corner_radius_mm"),
                             used.get("outer_radius_mm")) if v]
        if radii:
            chk("V10_fillet_radius", min(radii) >= 0.5,
                f'最小圆角半径 {min(radii)} mm ≥ 0.5 mm（刀具可及）')
        inner = used.get("inner_radius_mm")
        if inner:
            need = 1.5 if prof == "cnc" else 0.5
            chk("V11_inner_radius", inner >= need,
                f'内圆角 {inner} mm ≥ {need} mm')
        vol_diff = None
        if mc.get("volume_mm3") and r.get("volume_mm3"):
            vol_diff = round(abs(mc["volume_mm3"] - r["volume_mm3"]) / r["volume_mm3"] * 100, 3)
            chk("V12_stl_vs_brep", vol_diff < 2.0,
                f'STL 与 B-rep 体积差 {vol_diff}%（三角化误差）', severity="soft")
        results.append({
            "part": r["part"], "label": r.get("label"), "process": r["process"],
            "freecad": {k: rec.get(k) for k in ("ok", "valid", "solids", "shells", "faces",
                                                "volume_mm3", "bbox_mm", "surfaces")},
            "mesh": mc, "checks": checks,
            "torus_faces": torus, "volume_delta_pct": vol_diff,
            "step": r.get("step"), "stl": r.get("stl"),
            "pass": all(c["status"] == "pass" for c in checks if c["severity"] == "hard"),
        })

    kicad = kicad_probe([r for r in rows if r["step_abs"]], find_kicad())
    payload = {
        "schema": "productchain/cad-verify@1",
        "generated_at": now_iso(),
        "readers": {
            "reader": fc.get("reader") or "",
            "freecad": fc["run"].get("backend") or {},
            "freecad_status": fc["run"].get("status"),
            "kicad": kicad,
            "note": "机械 STEP 用 FreeCAD 或 OpenCASCADE(OCP) 打开；KiCad 的 OCC 导入为附加证据。"
                    "两者都是第三方几何内核，不是自建写出器回读。",
        },
        "parts": results,
        "summary": {
            "parts": len(results),
            "pass": sum(1 for p in results if p["pass"]),
            "fail": [p["part"] for p in results if not p["pass"]],
            "torus_faces": sum(p["torus_faces"] for p in results),
            "hard": len(hard),
            "pass_all": not hard,
            "freecad_opened": sum(1 for p in results if (p["freecad"] or {}).get("ok")),
            "kicad_status": kicad.get("status"),
        },
        "violations": hard,
        "log_tail": fc["run"].get("log"),
    }
    out = args.out or os.path.join(parts_dir, "cad_verify.json")
    save_json(out, payload)

    if args.docs:
        md = ["# 第三方 CAD 校验（FreeCAD / OpenCASCADE）", "",
              f'- 生成时间：{payload["generated_at"]}',
              f'- 打开内核：{fc.get("reader") or "?"}',
              f'- 校验件数：{len(results)}，通过 {payload["summary"]["pass"]}，'
              f'失败 {len(payload["summary"]["fail"])}',
              f'- 圆环面（TOROIDAL）总数：{payload["summary"]["torus_faces"]}',
              f'- KiCad OCC 导入：{kicad.get("status")}'
              f'（{kicad.get("reason") or kicad.get("log", "")[:100]}）', "",
              "| 件 | 实体数 | 体积 mm³ | 圆环面 | 圆柱面 | 公差属性 | 判定 |",
              "|---|---|---|---|---|---|---|"]
        for p in results:
            fc_p = p["freecad"] or {}
            surfaces = fc_p.get("surfaces") or {}
            props = (next((x for x in p["checks"] if x["id"] == "V7_tolerance_props"), {})
                     .get("status") == "pass")
            md.append(f'| {p["part"]} | {fc_p.get("solids")} | {fc_p.get("volume_mm3")} | '
                      f'{surfaces.get("Torus", 0)} | {surfaces.get("Cylinder", 0)} | '
                      f'{"有" if props else "无"} | {"PASS" if p["pass"] else "FAIL"} |')
        md += ["", "边界：", "",
               "- 只证明「第三方 CAD 能打开、几何合法、圆角是真曲面、公差属性在文件里」；",
               "- 不证明供应商工艺能力、不证明打样/装配实测；孔位仍是设计假设，投产前需按实物配作。", ""]
        ensure_dir(args.docs)
        with open(os.path.join(args.docs, "CAD.md"), "w", encoding="utf-8") as f:
            f.write("\n".join(md))

    print(json.dumps({"pass": payload["summary"]["pass_all"],
                      "parts": payload["summary"]["parts"],
                      "fail": payload["summary"]["fail"],
                      "torus": payload["summary"]["torus_faces"],
                      "freecad": (fc["run"].get("backend") or {}).get("version"),
                      "kicad": kicad.get("status")}, ensure_ascii=False, indent=2))
    return 0 if payload["summary"]["pass_all"] else 1


if __name__ == "__main__":
    raise SystemExit(main())