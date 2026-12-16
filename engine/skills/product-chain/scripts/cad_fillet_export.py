"""真曲面圆角生产件：用第三方 CAD 内核（FreeCAD / OpenCASCADE）重出 STEP + STL。

与 step_export.py 的分工：
  step_export.py  —— 零依赖自建 B-rep（平面 + 圆柱面），没装 CAD 时的回退链；
  cad_fillet_export.py —— 装了 FreeCAD 时，用真内核重出生产件：
      * 顶/底周圈圆角 = 圆柱面（直边）+ 圆环面（四角），不再是 4 段折面；
      * 孔 = 真圆柱面；槽四角 = R1.5（CNC 内圆角下限）；
      * 机臂方管 = 外角 R0.6 / 内腔 R1.5 的真圆角，再穿横孔；
      * 每件 STEP 追加产品属性：材料/工艺/未注公差/关键尺寸/形位公差/基准/表面/检验。
  两份文件尺寸口径相同（同一份 feature_spec），体积差写进报告。

跑法：
  python cad_fillet_export.py --split ... --nominal ... --step-report ... --out <parts 目录>
输出：
  step/<part>.step（带公差属性）、stl/<part>.stl、cad_fillet_report.json
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, sha256_file, utf8_stdout

import cad_core
import mfg_spec
import part_geom

FC_BODY = r'''
import json, os, traceback
import FreeCAD as App
import Part

plan = json.load(open(PLAN_JSON, encoding="utf-8"))
res = {"parts": {}, "assembly": {}, "pcb": {}, "errors": []}
out_step = plan["step_dir"]
out_stl = plan["stl_dir"]
os.makedirs(out_step, exist_ok=True)
os.makedirs(out_stl, exist_ok=True)


def census(sh):
    c = {}
    for f in sh.Faces:
        n = f.Surface.__class__.__name__
        c[n] = c.get(n, 0) + 1
    radii = []
    for f in sh.Faces:
        try:
            if f.Surface.__class__.__name__ == "Cylinder":
                radii.append(round(f.Surface.Radius, 4))
        except Exception:
            pass
    return c, sorted(set(radii))


def fillet_try(sh, radius, edges, log, what):
    """按半径依次回退；返回 (新实体, 实际半径)。失败不编造圆角。"""
    if not edges or radius <= 0:
        return sh, 0.0
    for factor in (1.0, 0.7, 0.5):
        r = round(radius * factor, 3)
        if r < 0.2:
            break
        try:
            out = sh.makeFillet(r, edges)
            if out.isValid():
                if factor != 1.0:
                    log.append(what + ": 半径回退 %.2f->%.2f" % (radius, r))
                return out, r
        except Exception as exc:
            log.append(what + ": R%.2f 失败 %s" % (r, str(exc).splitlines()[0][:120]))
    return sh, 0.0


def vertical_edges(sh, height):
    out = []
    for e in sh.Edges:
        a, b = e.Vertexes[0].Point, e.Vertexes[1].Point
        if abs(abs(b.z - a.z) - height) < 1e-6 and abs(a.x - b.x) < 1e-6 and abs(a.y - b.y) < 1e-6:
            out.append(e)
    return out


def build_plate(p, log):
    L, W, T = p["dims"]
    sh = Part.makeBox(L, W, T, App.Vector(-L / 2.0, -W / 2.0, 0.0))
    o = p["outline"]
    if o["shape"] == "chamfer_rect":
        sh = sh.makeChamfer(o["chamfer_mm"], vertical_edges(sh, T))
    elif o["shape"] == "rounded_rect":
        sh, used = fillet_try(sh, o["corner_radius_mm"], vertical_edges(sh, T), log, "竖角")
        p["used"]["corner_radius_mm"] = used
    tb = p["fillet"]["top_bottom_mm"]
    got = []
    for z in (T, 0.0):
        edges = [e for e in sh.Edges
                 if abs(e.Vertexes[0].Point.z - z) < 1e-6 and abs(e.Vertexes[1].Point.z - z) < 1e-6]
        sh, used = fillet_try(sh, tb, edges, log, "顶底圆角 z=%g" % z)
        got.append(used)
    p["used"]["top_bottom_mm"] = min(got) if got else 0.0
    for h in p["holes"]:
        sh = sh.cut(Part.makeCylinder(h["d"] / 2.0, T + 2.0,
                                      App.Vector(h["cx"], h["cy"], -1.0)))
    for s in p["slots"]:
        slot = Part.makeBox(s["w"], s["h"], T + 2.0,
                            App.Vector(s["cx"] - s["w"] / 2.0, s["cy"] - s["h"] / 2.0, -1.0))
        r = float(s.get("r") or 0.0)
        if r > 0:
            slot, used = fillet_try(slot, r, vertical_edges(slot, T + 2.0), log, "槽角")
        sh = sh.cut(slot)
    return sh


def build_tube(p, log):
    L = p["dims"][0]
    t = p["tube"]
    side, wall = t["side_mm"], t["wall_mm"]
    outer = Part.makeBox(L, side, side, App.Vector(-L / 2.0, -side / 2.0, -side / 2.0))
    edges = [e for e in outer.Edges
             if abs(e.Vertexes[0].Point.x - e.Vertexes[1].Point.x) > L - 1e-6
             and abs(abs(e.Vertexes[0].Point.y) - side / 2.0) < 1e-6
             and abs(abs(e.Vertexes[0].Point.z) - side / 2.0) < 1e-6]
    outer, used = fillet_try(outer, t["outer_radius_mm"], edges, log, "外棱")
    p["used"]["outer_radius_mm"] = used
    ci = side - 2.0 * wall
    inner = Part.makeBox(L + 2.0, ci, ci, App.Vector(-L / 2.0 - 1.0, -ci / 2.0, -ci / 2.0))
    iedges = [e for e in inner.Edges
              if abs(e.Vertexes[0].Point.x - e.Vertexes[1].Point.x) > L - 1e-6]
    inner, used2 = fillet_try(inner, t["inner_radius_mm"], iedges, log, "内腔角")
    p["used"]["inner_radius_mm"] = used2
    sh = outer.cut(inner)
    for x in p["cross_holes_x"]:
        sh = sh.cut(Part.makeCylinder(t["cross_hole_d_mm"] / 2.0, side + 2.0,
                                      App.Vector(x, 0.0, -side / 2.0 - 1.0)))
    return sh


def build_pcb(p, log):
    L, W, T = p["dims"]
    sh = Part.makeBox(L, W, T, App.Vector(-L / 2.0, -W / 2.0, 0.0))
    sh, used = fillet_try(sh, 1.0, vertical_edges(sh, T), log, "板角")
    p["used"]["corner_radius_mm"] = used
    return sh


def bbox(sh):
    bb = sh.BoundBox
    return [round(bb.XLength, 3), round(bb.YLength, 3), round(bb.ZLength, 3)]


def center_shape(sh):
    bb = sh.BoundBox
    c = App.Vector((bb.XMin + bb.XMax) / 2.0, (bb.YMin + bb.YMax) / 2.0,
                   (bb.ZMin + bb.ZMax) / 2.0)
    return sh.translate(App.Vector(-c.x, -c.y, -c.z))


shapes = {}
for p in plan["parts"]:
    log = []
    p["used"] = {}
    try:
        if p.get("shell"):
            raise RuntimeError("FreeCAD 后端尚未实现抽壳件（tray/pocket），请用 OCP 后端")
        if p["kind"] == "tube":
            sh = build_tube(p, log)
        elif p["kind"] == "pcb":
            sh = build_pcb(p, log)
        else:
            sh = build_plate(p, log)
        if sh.isNull() or not sh.Faces:
            raise RuntimeError("实体为空")
        chk = sh.check(True)
        ok_check = bool(chk[0]) if isinstance(chk, tuple) else bool(chk)
        centered = center_shape(sh.copy())
        step_path = os.path.join(out_step, p["part"] + ".step")
        stl_path = os.path.join(out_stl, p["part"] + ".stl")
        Part.export([centered], step_path)
        try:
            centered.exportStl(stl_path, 0.05)
        except TypeError:
            centered.exportStl(stl_path)
        surfaces, radii = census(sh)
        shapes[p["part"]] = sh
        res["parts"][p["part"]] = {
            "ok": True, "valid": bool(sh.isValid()), "check_ok": ok_check,
            "check_detail": (chk[1] if isinstance(chk, tuple) else "")[:200],
            "solids": len(sh.Solids), "shells": len(sh.Shells),
            "faces": len(sh.Faces), "edges": len(sh.Edges),
            "volume_mm3": round(sh.Volume, 3), "area_mm2": round(sh.Area, 3),
            "bbox_mm": bbox(sh), "surfaces": surfaces, "cyl_radii_mm": radii,
            "min_edge_mm": round(min([e.Length for e in sh.Edges] or [0]), 4),
            "used": p["used"], "log": log,
            "step": step_path, "stl": stl_path,
        }
    except Exception as exc:
        res["parts"][p["part"]] = {"ok": False, "error": str(exc)[:400],
                                   "trace": traceback.format_exc()[-800:], "log": log}

# 装配：文档对象保住件名，Part.export 写出带产品名的 STEP
try:
    doc = App.newDocument(f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}_assembly')
    for p in plan["parts"]:
        sh = shapes.get(p["part"])
        if sh is None:
            continue
        obj = doc.addObject("Part::Feature", p["part"])
        obj.Label = p["label"]
        obj.Shape = sh
        off = p.get("offset_mm") or [0.0, 0.0, 0.0]
        obj.Placement = App.Placement(App.Vector(off[0], off[1], off[2]), App.Rotation())
    doc.recompute()
    asm = os.path.join(out_step, f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}_assembly.step')
    Part.export(doc.Objects, asm)
    res["assembly"] = {"ok": True, "objects": len(doc.Objects), "path": asm}
    App.closeDocument(doc.Name)
except Exception as exc:
    res["assembly"] = {"ok": False, "error": str(exc)[:400],
                       "trace": traceback.format_exc()[-800:]}

open(RESULT_JSON, "w", encoding="utf-8").write(json.dumps(res, ensure_ascii=False))
'''


# ---------------------------------------------------------------- STEP 属性注入

PROP_ID = re.compile(r"#(\d+)\s*=")


def inject_properties(path: str, props: list, schema_note: str = "") -> dict:
    """把公差等制造属性写成标准 PROPERTY_DEFINITION，附在 PRODUCT_DEFINITION 上。

    这不是 AP242 语义 PMI（那要基准 + 标注 + 关联一整套实体），而是 STEP 通用的
    「产品属性」机制：任何按 ISO 10303-21 解析的 CAD 都能读到键值，不会伪造可视化标注。
    """
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        text = f.read()
    if "PROPERTY_DEFINITION_REPRESENTATION" in text and "part_number" in text:
        return {"injected": False, "reason": "already_present"}
    ids = [int(m.group(1)) for m in PROP_ID.finditer(text)]
    nxt = (max(ids) + 1) if ids else 1
    m = re.search(r"PRODUCT_DEFINITION\s*\(\s*'[^']*'\s*,\s*'[^']*'\s*,\s*#(\d+)\s*,\s*#(\d+)\s*\)", text)
    if not m:
        return {"injected": False, "reason": "no_product_definition"}
    pd = int(m.group(1))
    items = []
    lines = []
    ctx = nxt
    lines.append(f"#{ctx}=REPRESENTATION_CONTEXT('tolerances','3D');")
    nxt += 1
    for key, val in props:
        safe = str(val).replace("'", '"')[:200]
        lines.append(f"#{nxt}=DESCRIPTIVE_REPRESENTATION_ITEM('{key}','{safe}');")
        items.append(nxt)
        nxt += 1
    rep = nxt
    lines.append(f"#{rep}=REPRESENTATION('manufacturing',"
                 f"({','.join('#' + str(i) for i in items)}),#{ctx});")
    nxt += 1
    pd_prop = nxt
    lines.append(f"#{pd_prop}=PROPERTY_DEFINITION('manufacturing','{schema_note}',#{pd});")
    nxt += 1
    lines.append(f"#{nxt}=PROPERTY_DEFINITION_REPRESENTATION(#{pd_prop},#{rep});")
    marker = text.rfind("ENDSEC;")
    text = text[:marker] + "\n".join(lines) + "\n" + text[marker:]
    # 头注释同步：让“有公差”在 FILE_DESCRIPTION 里也看得见
    text = re.sub(r"FILE_DESCRIPTION\(\(.*?\)\s*,\s*'2;1'\);",
                  "FILE_DESCRIPTION(('ATLAS4 production B-rep: true fillets "
                  "(cylindrical/toroidal) + manufacturing tolerances as product properties'),"
                  "'2;1');", text, count=1, flags=re.S)
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    return {"injected": True, "entities": nxt - (max(ids) + 1 if ids else 0),
            "property_count": len(props)}


def step_census(path: str) -> dict:
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        text = f.read()
    census = {}
    for name in ("PLANE", "CYLINDRICAL_SURFACE", "TOROIDAL_SURFACE", "CONICAL_SURFACE",
                 "B_SPLINE_SURFACE", "SPHERICAL_SURFACE"):
        census[name] = len(re.findall(r"(?<![A-Z_])" + name + r"\s*\(", text))
    schema = re.search(r"FILE_SCHEMA\(\('([^']+)'", text)
    return {"surfaces": census,
            "property_definitions": len(re.findall(r"PROPERTY_DEFINITION\s*\(", text)),
            "descriptive_items": len(re.findall(r"DESCRIPTIVE_REPRESENTATION_ITEM\s*\(", text)),
            "schema": schema.group(1) if schema else "",
            "size": os.path.getsize(path)}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="第三方 CAD 重出真圆角 STEP/STL")
    ap.add_argument("--split", required=True)
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--step-report", default="", help="step_report.json，用于装配布局")
    ap.add_argument("--pcb", default="", help="pcb_build.json")
    ap.add_argument("--out", required=True, help="parts 目录（内含 step/ 与 stl/）")
    args = ap.parse_args()

    fc = cad_core.probe()
    ocp = cad_core.find_ocp()
    out = os.path.abspath(args.out)
    fc_ready = fc.get("status") == "ready" and fc.get("probe_ok")
    ocp_ready = ocp.get("status") == "ready"
    if not fc_ready and not ocp_ready:
        payload = {"schema": "productchain/cad-fillet@1", "generated_at": now_iso(),
                   "status": "skipped", "backend": {"freecad": fc, "ocp": ocp},
                   "reason": "未找到 FreeCADCmd 或 OCP（OpenCASCADE）：生产件保持自建 B-rep"
                             "（无曲面圆角），装 FreeCAD 或 pip install cadquery-ocp 后重跑即可",
                   "summary": {"pass": False, "skipped": True}}
        save_json(os.path.join(out, "cad_fillet_report.json"), payload)
        print(json.dumps({"skipped": True, "freecad": fc.get("status"),
                          "ocp": ocp.get("status")}, ensure_ascii=False))
        return 0

    split = load_json(args.split)
    nominal = load_json(args.nominal)
    nom_idx = {p["part"]: p for p in nominal.get("parts", [])}
    layout = []
    if args.step_report and os.path.exists(args.step_report):
        layout = (load_json(args.step_report) or {}).get("layout") or []
    off_idx = {p["part"]: p.get("offset_mm") or [0, 0, 0] for p in layout}

    parts = []
    tol_rows = {}
    for part in split["engineering"]:
        pid = part["part"]
        dims = [float(x) for x in part["dims_mm"]]
        fs = part_geom.feature_spec(pid, dims, part.get("process", ""))
        tol = mfg_spec.tolerance_table(pid, part["process"], dims, fs,
                                       part.get("spec_node", ""), part.get("label", ""))
        fs["threads"] = (nom_idx.get(pid) or {}).get("threads") or []
        tol_rows[pid] = tol
        parts.append({"part": pid, "label": part.get("label", pid),
                      "kind": fs["kind"], "dims": dims,
                      "outline": fs["outline"], "holes": fs["holes"],
                      "slots": fs["slots"], "cross_holes_x": fs["cross_holes_x"],
                      "tube": fs["tube"], "fillet": fs["fillet"],
                      "shell": fs.get("shell"),
                      "offset_mm": off_idx.get(pid, [0.0, 0.0, 0.0]),
                      "props": mfg_spec.step_properties(tol)})

    if args.pcb and os.path.exists(args.pcb):
        board = ((load_json(args.pcb).get("board") or {}).get("board_mm")) or [60.0, 45.0]
        dims = [float(board[0]), float(board[1]), 1.6]
        parts.append({"part": "pcb_board", "label": "飞控板（PCB）", "kind": "pcb",
                      "dims": dims, "outline": {"shape": "rect", "corner_radius_mm": 0.0},
                      "holes": [], "slots": [], "cross_holes_x": [], "tube": None,
                      "fillet": {"top_bottom_mm": 0.0, "corner_radius_mm": 1.0},
                      "offset_mm": [0.0, 0.0, 4.8],
                      "props": [
                          ("part_number", "AT4-PCB"), ("part_name", "飞控板（PCB）"),
                          ("process", "pcb"), ("general_tolerance", "IPC-6012 Class 2"),
                          ("critical_dimensions", "外形 %g×%g×1.6；孔位见钻孔文件"
                           % (dims[0], dims[1])),
                          ("geometric_tolerance", "孔位 ⌀0.10（数控钻孔）"),
                          ("datums", "以板左下角为基准"),
                          ("surface_finish", "沉金 ENIG"), ("edge_condition", "板边去毛刺"),
                          ("inspection", "飞针 + AOI")]})
        tol_rows["pcb_board"] = {
            "part": "pcb_board", "part_number": "AT4-PCB", "label": "飞控板（PCB）",
            "process": "pcb", "general_tolerance": "IPC-6012 Class 2",
            "datums": mfg_spec.DATUMS, "dims": [], "gdt": [],
            "surface": "沉金 ENIG", "finish": "阻焊绿色 / 丝印白色",
            "edge": "板边 V-CUT 去毛刺", "draft": "不适用", "inspection": "飞针 + AOI",
            "notes": ["PCB 制造公差按 IPC-6012 Class 2；外形与孔位见 Gerber/钻孔文件"],
            "hole_count": 0, "fillet": {}, "threads": []}

    plan = {"step_dir": os.path.join(out, "step"), "stl_dir": os.path.join(out, "stl"),
            "parts": parts}
    plan_path = os.path.join(out, "cad_plan.json")
    save_json(plan_path, plan)

    body = "PLAN_JSON = r" + repr(plan_path) + "\n" + FC_BODY
    if fc_ready:
        run = cad_core.run_script(body, timeout=1800, tag="fillet")
        res = run.get("result") or {}
        engine = "FreeCAD %s / OpenCASCADE（第三方内核，非自建写出器）" % (
            fc.get("version") or "?")
    else:
        result_path = os.path.join(out, "cad_ocp_result.json")
        run = cad_core.run_ocp(os.path.join(os.path.dirname(os.path.abspath(__file__)),
                                            "ocp_build.py"),
                               [plan_path, result_path], timeout=2400, tag="fillet")
        res = (load_json(result_path) if os.path.exists(result_path) else {}) or {}
        engine = ("OpenCASCADE %s（OCP 官方绑定，py3.11 子进程；与 FreeCAD/SolidWorks "
                  "同源几何内核）" % (ocp.get("version") or "?"))

    # 公差属性注入 + STEP 曲面普查
    inject_stats = {}
    for p in parts:
        step_path = os.path.join(out, "step", f'{p["part"]}.step')
        if not os.path.exists(step_path) or not p.get("props"):
            continue
        inject_stats[p["part"]] = inject_properties(
            step_path, p["props"],
            schema_note=f'通用公差 {tol_rows[p["part"]]["general_tolerance"]}')

    rows = []
    for p in parts:
        pid = p["part"]
        r = (res.get("parts") or {}).get(pid) or {}
        step_path = os.path.join(out, "step", f"{pid}.step")
        stl_path = os.path.join(out, "stl", f"{pid}.stl")
        census = step_census(step_path) if os.path.exists(step_path) else {}
        row = {
            "part": pid, "label": p.get("label"), "kind": p["kind"],
            "dims_mm": p["dims"],
            "step": os.path.relpath(step_path, out).replace("\\", "/") if os.path.exists(step_path) else None,
            "stl": os.path.relpath(stl_path, out).replace("\\", "/") if os.path.exists(stl_path) else None,
            "step_sha256": sha256_file(step_path) if os.path.exists(step_path) else None,
            "stl_sha256": sha256_file(stl_path) if os.path.exists(stl_path) else None,
            "valid": r.get("valid"), "check_ok": r.get("check_ok"),
            "solids": r.get("solids"), "shells": r.get("shells"),
            "faces": r.get("faces"), "volume_mm3": r.get("volume_mm3"),
            "area_mm2": r.get("area_mm2"), "bbox_mm": r.get("bbox_mm"),
            "surfaces_occ": r.get("surfaces") or {},
            "cyl_radii_mm": r.get("cyl_radii_mm") or [],
            "min_edge_mm": r.get("min_edge_mm"),
            "fillet_used": r.get("used") or {},
            "tolerance": tol_rows.get(pid) or {},
            "step_census": census,
            "inject": inject_stats.get(pid) or {},
            "log": r.get("log") or [],
            "ok": bool(r.get("ok")),
            "error": r.get("error"),
        }
        row["torus_faces"] = int((r.get("surfaces") or {}).get("Torus", 0))
        row["cyl_faces"] = int((r.get("surfaces") or {}).get("Cylinder", 0))
        row["step_torus"] = int((census.get("surfaces") or {}).get("TOROIDAL_SURFACE", 0))
        row["step_cyl"] = int((census.get("surfaces") or {}).get("CYLINDRICAL_SURFACE", 0))
        row["tolerance_in_step"] = bool(
            (census.get("property_definitions") or 0) >= 1
            and (census.get("descriptive_items") or 0) >= 6)
        rows.append(row)

    asm = res.get("assembly") or {}
    asm_path = os.path.join(out, "step", f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}_assembly.step')
    payload = {
        "schema": "productchain/cad-fillet@1",
        "generated_at": now_iso(),
        "status": "ok" if run.get("ok") else "error",
        "backend": {"freecad": fc, "ocp": ocp, "used": "freecad" if fc_ready else "ocp"},
        "engine": engine,
        "fillet_rule": {
            "plate": "顶/底周圈 R1.0（直边=圆柱面，四角=圆环面）；竖角 R1.5–R2.0",
            "tube": "外棱 R0.6（凸）、内腔 R1.5（凹，CNC 内圆角下限）；横孔 φ3.2",
            "slot": "槽四角 R1.5",
        },
        "parts": rows,
        "assembly": {"ok": asm.get("ok"), "path": os.path.relpath(asm_path, out).replace("\\", "/")
                     if os.path.exists(asm_path) else None,
                     "sha256": sha256_file(asm_path) if os.path.exists(asm_path) else None,
                     "objects": asm.get("objects"), "error": asm.get("error")},
        "tolerances": tol_rows,
        "summary": {
            "parts": len(rows),
            "ok": sum(1 for r in rows if r["ok"]),
            "valid": sum(1 for r in rows if r.get("valid")),
            "torus_parts": sum(1 for r in rows if r["torus_faces"] > 0),
            "torus_faces": sum(r["torus_faces"] for r in rows),
            "cyl_faces": sum(r["cyl_faces"] for r in rows),
            "tol_in_step": sum(1 for r in rows if r["tolerance_in_step"]),
            "pass": (all(r["ok"] and r.get("valid") and (r["solids"] or 0) == 1 for r in rows)
                     and bool(asm.get("ok"))),
        },
        "log": (run.get("log") or "")[-3000:],
    }
    save_json(os.path.join(out, "cad_fillet_report.json"), payload)
    print(json.dumps({"pass": payload["summary"]["pass"],
                      "parts": payload["summary"]["parts"],
                      "torus_faces": payload["summary"]["torus_faces"],
                      "torus_parts": payload["summary"]["torus_parts"],
                      "tol_in_step": payload["summary"]["tol_in_step"],
                      "assembly": bool(asm.get("ok")),
                      "engine": engine}, ensure_ascii=False, indent=2))
    return 0 if payload["summary"]["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())