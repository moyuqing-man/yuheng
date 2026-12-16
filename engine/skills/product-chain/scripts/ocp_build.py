"""OpenCASCADE（OCP）构建脚本：在 py -3.11 里跑，产出带真曲面圆角的 STEP/STL。

为什么单独一个进程：
  主链跑在 Python 3.14，OCP 轮子只到 3.12；而且 CAD 内核崩了不能带崩整条链。
  本脚本只认 plan.json 里的特征（来自 part_geom.feature_spec），不自己编尺寸。

与 FreeCAD 后端输出同一份 result schema；cad_fillet_export.py 负责选后端、
注入公差属性、汇总报告。
"""

from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
import traceback

from OCP.BRep import BRep_Tool
from OCP.BRepAdaptor import BRepAdaptor_Curve, BRepAdaptor_Surface
from OCP.BRepAlgoAPI import BRepAlgoAPI_Cut, BRepAlgoAPI_Fuse
from OCP.BRepBndLib import BRepBndLib
from OCP.BRepBuilderAPI import BRepBuilderAPI_Transform
from OCP.BRepCheck import BRepCheck_Analyzer
from OCP.BRepFilletAPI import BRepFilletAPI_MakeChamfer, BRepFilletAPI_MakeFillet
from OCP.BRepGProp import BRepGProp
from OCP.BRepMesh import BRepMesh_IncrementalMesh
from OCP.BRepPrimAPI import BRepPrimAPI_MakeBox, BRepPrimAPI_MakeCylinder
from OCP.Bnd import Bnd_Box
from OCP.GCPnts import GCPnts_AbscissaPoint
from OCP.GeomAbs import GeomAbs_Cylinder, GeomAbs_Plane, GeomAbs_Torus
from OCP.GProp import GProp_GProps
from OCP.IFSelect import IFSelect_ReturnStatus
from OCP.Interface import Interface_Static
from OCP.STEPCAFControl import STEPCAFControl_Writer
from OCP.STEPControl import STEPControl_AsIs, STEPControl_Writer
from OCP.StlAPI import StlAPI_Writer
from OCP.TCollection import TCollection_ExtendedString
from OCP.TDataStd import TDataStd_Name
from OCP.TDocStd import TDocStd_Document
from OCP.TopAbs import TopAbs_EDGE, TopAbs_FACE, TopAbs_SOLID, TopAbs_VERTEX
from OCP.TopExp import TopExp_Explorer
from OCP.TopoDS import TopoDS
from OCP.XCAFApp import XCAFApp_Application
from OCP.XCAFDoc import XCAFDoc_DocumentTool
from OCP.gp import gp_Ax2, gp_Dir, gp_Pnt, gp_Trsf, gp_Vec

TOL = 1e-6


def edges_of(shape):
    out = []
    ex = TopExp_Explorer(shape, TopAbs_EDGE)
    while ex.More():
        out.append(TopoDS.Edge(ex.Current()))
        ex.Next()
    return out


def faces_of(shape):
    out = []
    ex = TopExp_Explorer(shape, TopAbs_FACE)
    while ex.More():
        out.append(TopoDS.Face(ex.Current()))
        ex.Next()
    return out


def edge_pts(edge):
    pts = []
    ex = TopExp_Explorer(edge, TopAbs_VERTEX)
    while ex.More():
        p = BRep_Tool.Pnt_s(TopoDS.Vertex(ex.Current()))
        pts.append((p.X(), p.Y(), p.Z()))
        ex.Next()
    return pts


def is_vertical(edge):
    pts = edge_pts(edge)
    if len(pts) < 2:
        return False
    dx = max(p[0] for p in pts) - min(p[0] for p in pts)
    dy = max(p[1] for p in pts) - min(p[1] for p in pts)
    dz = max(p[2] for p in pts) - min(p[2] for p in pts)
    return dx < TOL and dy < TOL and dz > TOL


def at_z(edge, z):
    pts = edge_pts(edge)
    return bool(pts) and all(abs(p[2] - z) < TOL for p in pts)


def along_x(edge):
    pts = edge_pts(edge)
    if len(pts) < 2:
        return False
    return (max(p[0] for p in pts) - min(p[0] for p in pts)) > TOL


def fillet_try(shape, radius, edges, log, what):
    if not edges or radius <= 0:
        return shape, 0.0
    for factor in (1.0, 0.7, 0.5):
        r = round(radius * factor, 3)
        if r < 0.2:
            break
        try:
            mk = BRepFilletAPI_MakeFillet(shape)
            for e in edges:
                mk.Add(r, e)
            mk.Build()
            if mk.IsDone():
                cand = mk.Shape()
                if BRepCheck_Analyzer(cand).IsValid():
                    if factor != 1.0:
                        log.append(f"{what}: 半径回退 {radius}->{r}")
                    return cand, r
            else:
                log.append(f"{what}: R{r} 未完成")
        except Exception as exc:
            log.append(f"{what}: R{r} 失败 {str(exc).splitlines()[0][:110]}")
    return shape, 0.0


def chamfer_try(shape, dist, edges, log, what):
    if not edges or dist <= 0:
        return shape
    try:
        mk = BRepFilletAPI_MakeChamfer(shape)
        for e in edges:
            mk.Add(dist, e)
        mk.Build()
        if mk.IsDone():
            return mk.Shape()
        log.append(f"{what}: 倒角未完成")
    except Exception as exc:
        log.append(f"{what}: 倒角失败 {str(exc).splitlines()[0][:110]}")
    return shape


def cut(shape, tool):
    op = BRepAlgoAPI_Cut(shape, tool)
    op.Build()
    if not op.IsDone():
        raise RuntimeError("布尔减失败")
    return op.Shape()


def fuse(shape, tool):
    op = BRepAlgoAPI_Fuse(shape, tool)
    op.Build()
    if not op.IsDone():
        raise RuntimeError("布尔并失败")
    return op.Shape()


def build_plate(p, log):
    L, W, T = p["dims"]
    sh = BRepPrimAPI_MakeBox(gp_Pnt(-L / 2.0, -W / 2.0, 0.0), L, W, T).Shape()
    vert = [e for e in edges_of(sh) if is_vertical(e)]
    o = p["outline"]
    if o["shape"] == "chamfer_rect":
        sh = chamfer_try(sh, o["chamfer_mm"], vert, log, "竖边倒角")
    elif o["shape"] == "rounded_rect":
        sh, used = fillet_try(sh, o["corner_radius_mm"], vert, log, "竖角")
        p["used"]["corner_radius_mm"] = used
    tb = p["fillet"]["top_bottom_mm"]
    got = []
    for z in (T, 0.0):
        sh, used = fillet_try(sh, tb, [e for e in edges_of(sh) if at_z(e, z)], log,
                              f"顶底圆角 z={z:g}")
        got.append(used)
    p["used"]["top_bottom_mm"] = min(got) if got else 0.0
    for h in p["holes"]:
        tool = BRepPrimAPI_MakeCylinder(gp_Ax2(gp_Pnt(h["cx"], h["cy"], -1.0),
                                               gp_Dir(0, 0, 1)),
                                        h["d"] / 2.0, T + 2.0).Shape()
        sh = cut(sh, tool)
    for s in p["slots"]:
        slot = BRepPrimAPI_MakeBox(gp_Pnt(s["cx"] - s["w"] / 2.0, s["cy"] - s["h"] / 2.0, -1.0),
                                   s["w"], s["h"], T + 2.0).Shape()
        r = float(s.get("r") or 0.0)
        if r > 0:
            slot, _ = fillet_try(slot, r, [e for e in edges_of(slot) if is_vertical(e)],
                                 log, "槽角")
        sh = cut(sh, slot)
    return sh


def build_tube(p, log):
    L = p["dims"][0]
    t = p["tube"]
    side, wall = t["side_mm"], t["wall_mm"]
    outer = BRepPrimAPI_MakeBox(gp_Pnt(-L / 2.0, -side / 2.0, -side / 2.0),
                                L, side, side).Shape()
    long_edges = [e for e in edges_of(outer) if along_x(e)
                  and all(abs(abs(pt[1]) - side / 2.0) < TOL and abs(abs(pt[2]) - side / 2.0) < TOL
                          for pt in edge_pts(e))]
    outer, used = fillet_try(outer, t["outer_radius_mm"], long_edges, log, "外棱")
    p["used"]["outer_radius_mm"] = used
    ci = side - 2.0 * wall
    inner = BRepPrimAPI_MakeBox(gp_Pnt(-L / 2.0 - 1.0, -ci / 2.0, -ci / 2.0),
                                L + 2.0, ci, ci).Shape()
    iedges = [e for e in edges_of(inner) if along_x(e)]
    inner, used2 = fillet_try(inner, t["inner_radius_mm"], iedges, log, "内腔角")
    p["used"]["inner_radius_mm"] = used2
    sh = cut(outer, inner)
    for x in p["cross_holes_x"]:
        tool = BRepPrimAPI_MakeCylinder(gp_Ax2(gp_Pnt(x, 0.0, -side / 2.0 - 1.0),
                                               gp_Dir(0, 0, 1)),
                                        t["cross_hole_d_mm"] / 2.0, side + 2.0).Shape()
        sh = cut(sh, tool)
    return sh


def rounded_prism(cx, cy, w, h, z0, hz, radius, log, label):
    """圆角矩形棱柱（竖边圆角），用于内腔与减重口袋。"""
    sh = BRepPrimAPI_MakeBox(gp_Pnt(cx - w / 2.0, cy - h / 2.0, z0), w, h, hz).Shape()
    if radius > 0:
        sh, _ = fillet_try(sh, radius, [e for e in edges_of(sh) if is_vertical(e)], log, label)
    return sh


def build_tray(p, log):
    """开口朝上的浅盘：外框 + 内腔 + 螺柱 + 底板通孔/绑带槽。

    特征来自 feature_spec 的 shell 段（壁厚/底厚/内圆角/螺柱/底板孔），
    与名义网格 open_tray 同一组数字；这里把它们变成真曲面 B-rep。
    """
    L, W, T = p["dims"]
    shell = p.get("shell") or {}
    wall = float(shell.get("wall_mm") or 1.6)
    floor = float(shell.get("floor_mm") or 1.6)
    sh = BRepPrimAPI_MakeBox(gp_Pnt(-L / 2.0, -W / 2.0, 0.0), L, W, T).Shape()
    rc = float(p["outline"].get("corner_radius_mm") or 0.0)
    if rc > 0:
        sh, used = fillet_try(sh, rc, [e for e in edges_of(sh) if is_vertical(e)], log, "竖角")
        p["used"]["corner_radius_mm"] = used
    tb = float((p.get("fillet") or {}).get("top_bottom_mm") or 0.0)
    got = []
    for z in (T, 0.0):
        sh, used = fillet_try(sh, tb, [e for e in edges_of(sh) if at_z(e, z)], log,
                              f"顶底圆角 z={z:g}")
        got.append(used)
    p["used"]["top_bottom_mm"] = min(got) if got else 0.0

    inner_r = float(shell.get("inner_radius_mm") or max(rc - wall, 0.0))
    cavity = rounded_prism(0.0, 0.0, L - 2.0 * wall, W - 2.0 * wall, floor,
                           T - floor + 2.0, inner_r, log, "内腔角")
    sh = cut(sh, cavity)
    p["used"]["inner_radius_mm"] = inner_r
    p["used"]["wall_mm"] = wall
    p["used"]["floor_mm"] = floor

    for boss in shell.get("bosses") or []:
        top_z = min(float(boss.get("top_z") or T), T)
        post = BRepPrimAPI_MakeCylinder(
            gp_Ax2(gp_Pnt(boss["cx"], boss["cy"], floor), gp_Dir(0, 0, 1)),
            boss["od"] / 2.0, top_z - floor).Shape()
        sh = fuse(sh, post)
        if boss.get("through"):
            tool = BRepPrimAPI_MakeCylinder(
                gp_Ax2(gp_Pnt(boss["cx"], boss["cy"], -1.0), gp_Dir(0, 0, 1)),
                boss["hole_d"] / 2.0, T + 2.0).Shape()
            sh = cut(sh, tool)
    for fh in shell.get("floor_holes") or []:
        tool = BRepPrimAPI_MakeCylinder(
            gp_Ax2(gp_Pnt(fh["cx"], fh["cy"], -1.0), gp_Dir(0, 0, 1)),
            fh["d"] / 2.0, T + 2.0).Shape()
        sh = cut(sh, tool)
    for s in shell.get("slots") or []:
        slot = rounded_prism(s["cx"], s["cy"], s["w"], s["h"], -1.0, T + 2.0,
                             float(s.get("r") or 1.5), log, "绑带槽角")
        sh = cut(sh, slot)
    return sh


def build_pocket(p, log):
    """单面减重口袋板：外轮廓（圆角/倒角）+ 上表面盲口袋 + 贯穿全厚孔。"""
    L, W, T = p["dims"]
    shell = p.get("shell") or {}
    floor = float(shell.get("floor_mm") or 3.0)
    sh = BRepPrimAPI_MakeBox(gp_Pnt(-L / 2.0, -W / 2.0, 0.0), L, W, T).Shape()
    o = p["outline"]
    if o["shape"] == "chamfer_rect":
        sh = chamfer_try(sh, o["chamfer_mm"], [e for e in edges_of(sh) if is_vertical(e)],
                         log, "竖边倒角")
    elif o["shape"] == "rounded_rect":
        sh, used = fillet_try(sh, o["corner_radius_mm"],
                              [e for e in edges_of(sh) if is_vertical(e)], log, "竖角")
        p["used"]["corner_radius_mm"] = used
    tb = float((p.get("fillet") or {}).get("top_bottom_mm") or 0.0)
    got = []
    for z in (T, 0.0):
        sh, used = fillet_try(sh, tb, [e for e in edges_of(sh) if at_z(e, z)], log,
                              f"顶底圆角 z={z:g}")
        got.append(used)
    p["used"]["top_bottom_mm"] = min(got) if got else 0.0
    for pk in shell.get("pockets") or []:
        tool = rounded_prism(pk["cx"], pk["cy"], pk["w"], pk["h"], T - floor, floor + 2.0,
                             float(pk.get("r") or 2.0), log, "口袋角")
        sh = cut(sh, tool)
    p["used"]["floor_mm"] = floor
    for h in p["holes"]:
        tool = BRepPrimAPI_MakeCylinder(
            gp_Ax2(gp_Pnt(h["cx"], h["cy"], -1.0), gp_Dir(0, 0, 1)),
            h["d"] / 2.0, T + 2.0).Shape()
        sh = cut(sh, tool)
    return sh


def build_pcb(p, log):
    L, W, T = p["dims"]
    sh = BRepPrimAPI_MakeBox(gp_Pnt(-L / 2.0, -W / 2.0, 0.0), L, W, T).Shape()
    sh, used = fillet_try(sh, p["fillet"].get("corner_radius_mm") or 1.0,
                          [e for e in edges_of(sh) if is_vertical(e)], log, "板角")
    p["used"]["corner_radius_mm"] = used
    return sh


def bbox_of(shape):
    bb = Bnd_Box()
    BRepBndLib.AddOptimal_s(shape, bb, False, False)
    bb.SetGap(0.0)
    mn, mx = bb.CornerMin(), bb.CornerMax()
    return [round(mx.X() - mn.X(), 3), round(mx.Y() - mn.Y(), 3), round(mx.Z() - mn.Z(), 3)], \
           [(mn.X() + mx.X()) / 2.0, (mn.Y() + mx.Y()) / 2.0, (mn.Z() + mx.Z()) / 2.0]


def census(shape):
    counts, radii = {}, []
    for f in faces_of(shape):
        try:
            ad = BRepAdaptor_Surface(f, True)
            t = ad.GetType()
            if t == GeomAbs_Plane:
                name = "Plane"
            elif t == GeomAbs_Cylinder:
                name = "Cylinder"
                radii.append(round(ad.Cylinder().Radius(), 4))
            elif t == GeomAbs_Torus:
                name = "Torus"
            else:
                name = "Other"
        except Exception:
            name = "Other"
        counts[name] = counts.get(name, 0) + 1
    return counts, sorted(set(radii))


def metrics(shape):
    vp, ap = GProp_GProps(), GProp_GProps()
    BRepGProp.VolumeProperties_s(shape, vp)
    BRepGProp.SurfaceProperties_s(shape, ap)
    solids = 0
    ex = TopExp_Explorer(shape, TopAbs_SOLID)
    while ex.More():
        solids += 1
        ex.Next()
    bb, center = bbox_of(shape)
    min_edge = 0.0
    try:
        lens = [GCPnts_AbscissaPoint.Length_s(BRepAdaptor_Curve(e)) for e in edges_of(shape)]
        min_edge = round(min(lens), 4) if lens else 0.0
    except Exception:
        pass
    chk = BRepCheck_Analyzer(shape)
    return {"valid": bool(chk.IsValid()), "solids": solids,
            "faces": len(faces_of(shape)), "edges": len(edges_of(shape)),
            "volume_mm3": round(vp.Mass(), 3), "area_mm2": round(ap.Mass(), 3),
            "bbox_mm": bb, "center": center, "min_edge_mm": min_edge}


def translated(shape, offset):
    trsf = gp_Trsf()
    trsf.SetTranslation(gp_Vec(offset[0], offset[1], offset[2]))
    return BRepBuilderAPI_Transform(shape, trsf, True).Shape()


def write_step(shape, path):
    Interface_Static.SetCVal_s("write.step.schema", "AP214IS")
    Interface_Static.SetCVal_s("write.step.unit", "MM")
    writer = STEPControl_Writer()
    writer.Transfer(shape, STEPControl_AsIs)
    return writer.Write(path) == IFSelect_ReturnStatus.IFSelect_RetDone


def write_stl(shape, path):
    mesh = BRepMesh_IncrementalMesh(shape, 0.05, False, 0.3, True)
    if not mesh.IsDone():
        raise RuntimeError("网格化失败")
    stl = StlAPI_Writer()
    stl.ASCIIMode = False
    # OCC 的 StlAPI_Writer 用窄字符开文件，中文路径（参赛作品/…）会静默返回 False；
    # 先写到 ASCII 临时路径再搬回去，避免「STL 写出失败」误判为几何问题
    import shutil
    import tempfile
    fd, tmp = tempfile.mkstemp(suffix=".stl", prefix="ocp_stl_")
    os.close(fd)
    os.remove(tmp)
    try:
        ok = bool(stl.Write(shape, tmp))
        if not ok or not os.path.exists(tmp):
            raise RuntimeError("STL 写出失败（StlAPI_Writer 返回 False，可能是路径或网格问题）")
        shutil.copyfile(tmp, path)
    finally:
        try:
            os.remove(tmp)
        except OSError:
            pass
    return True


def write_assembly(parts, shapes, path):
    app = XCAFApp_Application.GetApplication_s()
    doc = TDocStd_Document(TCollection_ExtendedString("MDTV-XCAF"))
    app.NewDocument(TCollection_ExtendedString("MDTV-XCAF"), doc)
    tool = XCAFDoc_DocumentTool.ShapeTool_s(doc.Main())
    n = 0
    for p in parts:
        sh = shapes.get(p["part"])
        if sh is None:
            continue
        off = p.get("offset_mm") or [0.0, 0.0, 0.0]
        lab = tool.AddShape(translated(sh, off), False)
        TDataStd_Name.Set_s(lab, TCollection_ExtendedString(p["part"]))
        n += 1
    tool.UpdateAssemblies()
    writer = STEPCAFControl_Writer()
    writer.SetNameMode(True)
    if not writer.Transfer(doc, STEPControl_AsIs):
        raise RuntimeError("装配 Transfer 失败")
    ok = writer.Write(path) == IFSelect_ReturnStatus.IFSelect_RetDone
    return ok, n


def main():
    plan_path, out_path = sys.argv[1], sys.argv[2]
    plan = json.load(open(plan_path, encoding="utf-8"))
    step_dir, stl_dir = plan["step_dir"], plan["stl_dir"]
    os.makedirs(step_dir, exist_ok=True)
    os.makedirs(stl_dir, exist_ok=True)
    res = {"parts": {}, "assembly": {}}
    shapes = {}
    for p in plan["parts"]:
        log = []
        p["used"] = {}
        try:
            shell_kind = (p.get("shell") or {}).get("kind")
            if p["kind"] == "tube":
                sh = build_tube(p, log)
            elif p["kind"] == "pcb":
                sh = build_pcb(p, log)
            elif shell_kind == "tray":
                sh = build_tray(p, log)
            elif shell_kind == "pocket":
                sh = build_pocket(p, log)
            else:
                sh = build_plate(p, log)
            m = metrics(sh)
            centered = translated(sh, [-m["center"][0], -m["center"][1], -m["center"][2]])
            step_path = os.path.join(step_dir, p["part"] + ".step")
            stl_path = os.path.join(stl_dir, p["part"] + ".stl")
            if not write_step(centered, step_path):
                raise RuntimeError("STEP 写出失败")
            if p["kind"] == "pcb":
                # PCB 的生产文件是 Gerber/钻孔，不交 STL；避免用网格假装板子可打印
                stl_path = None
            elif not write_stl(centered, stl_path):
                raise RuntimeError("STL 写出失败")
            counts, radii = census(sh)
            shapes[p["part"]] = sh
            res["parts"][p["part"]] = {
                "ok": True, **m, "check_ok": m["valid"],
                "surfaces": counts, "cyl_radii_mm": radii,
                "used": p["used"], "log": log,
                "step": step_path, "stl": stl_path,
            }
        except Exception as exc:
            res["parts"][p["part"]] = {"ok": False, "error": str(exc)[:400],
                                       "trace": traceback.format_exc()[-900:], "log": log}
    asm_path = os.path.join(step_dir, f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}_assembly.step')
    try:
        ok, n = write_assembly(plan["parts"], shapes, asm_path)
        res["assembly"] = {"ok": ok, "objects": n, "path": asm_path}
    except Exception as exc:
        res["assembly"] = {"ok": False, "error": str(exc)[:400],
                           "trace": traceback.format_exc()[-900:]}
    with open(out_path, "w", encoding="utf-8") as f:
        json.dump(res, f, ensure_ascii=False)


if __name__ == "__main__":
    main()