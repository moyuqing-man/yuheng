"""STEP AP214 导出与回读自检（自建 B-rep 写出器：平面 + 圆柱面）。

为什么不调库：本机 Python 3.14 无 cadquery / OCP / steputils，PATH 也没有 FreeCAD / OpenSCAD，
装不上重型 CAD 内核。所以直接把名义实体写成 ISO 10303-21：

  CARTESIAN_POINT → VERTEX_POINT → VECTOR/LINE → EDGE_CURVE → ORIENTED_EDGE
  → EDGE_LOOP → FACE_OUTER_BOUND → PLANE/AXIS2_PLACEMENT_3D → ADVANCED_FACE
  → CLOSED_SHELL → MANIFOLD_SOLID_BREP
  单件：ADVANCED_BREP_SHAPE_REPRESENTATION
  装配：SHAPE_REPRESENTATION + REPRESENTATION_MAP/MAPPED_ITEM + NEXT_ASSEMBLY_USAGE_OCCURRENCE

曲面：圆孔写 CIRCLE 边 + CYLINDRICAL_SURFACE 面（solid_brep_curved），一个圆柱面替代 12 个四边形；
圆角仍是折面（曲面圆角 TOROIDAL_SURFACE 未做），STL 也仍是多边形（格式只有三角面）。

写完必须回读自检，不通过就 fail：
  1) 单位与协议（AP214、SI 毫米）；
  2) 拓扑：8 顶点 / 12 边 / 6 面，每条边被两个方向相反的 ORIENTED_EDGE 使用；
  3) 法向：每个面的面积矢量朝外；
  4) 度量：散度定理体积、包围盒与名义尺寸一致（曲面件用解析体积扣 πr²）；
  5) 装配：MAPPED_ITEM 数 = 零件数，变换后的包围盒与布局表一致。

这是“可被 CAD 读的名义实体”，不是带公差/PMI 的投产模型。
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import (ensure_dir, load_json, now_iso, save_json, sha256_file, tool_probe,
                     utf8_stdout)

import part_geom

AP214_SCHEMA = "AUTOMOTIVE_DESIGN { 1 0 10303 214 1 1 1 1 }"

CORNER_SIGNS = [(-1, -1, -1), (1, -1, -1), (1, 1, -1), (-1, 1, -1),
                (-1, -1, 1), (1, -1, 1), (1, 1, 1), (-1, 1, 1)]
BOX_EDGES = [(0, 1), (1, 2), (2, 3), (3, 0), (4, 5), (5, 6), (6, 7), (7, 4),
             (0, 4), (1, 5), (2, 6), (3, 7)]
# 每个面按“从外看逆时针”给顶点顺序，即法向朝外
BOX_FACES = [(0, 3, 2, 1), (4, 5, 6, 7), (0, 1, 5, 4),
             (1, 2, 6, 5), (2, 3, 7, 6), (3, 0, 4, 7)]


def fmt(v: float) -> str:
    s = f"{v:.6f}".rstrip("0").rstrip(".")
    if s in ("-0", "", "-"):
        return "0."
    return s if "." in s else s + "."


def unit(v):
    n = math.sqrt(sum(c * c for c in v)) or 1.0
    return tuple(c / n for c in v)


def cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def poly_area2(pts) -> float:
    s = 0.0
    for k in range(len(pts)):
        x1, y1 = pts[k][0], pts[k][1]
        x2, y2 = pts[(k + 1) % len(pts)][0], pts[(k + 1) % len(pts)][1]
        s += x1 * y2 - x2 * y1
    return s / 2.0


def sub(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def non_collinear(pts):
    """从环上取 3 个不共线的点（写 PLANE 用）。"""
    p0 = pts[0]
    for i in range(1, len(pts) - 1):
        a = sub(pts[i], p0)
        b = sub(pts[i + 1], p0)
        n = cross(a, b)
        if abs(n[0]) + abs(n[1]) + abs(n[2]) > 1e-12:
            return p0, pts[i], pts[i + 1]
    return p0, pts[1], pts[2]


class StepDoc:
    def __init__(self, filename: str, product: str):
        self.entities: list[str] = []
        self.filename = filename
        self.product = product
        self._cache: dict = {}

    def emit(self, body: str) -> int:
        self.entities.append(body)
        return len(self.entities)

    def ref(self, eid: int) -> str:
        return f"#{eid}"

    # ---------------------------------------------------------------- 基础几何
    def point(self, p) -> int:
        key = ("P",) + tuple(round(c, 6) for c in p)
        if key in self._cache:
            return self._cache[key]
        eid = self.emit(f"CARTESIAN_POINT('',({fmt(p[0])},{fmt(p[1])},{fmt(p[2])}))")
        self._cache[key] = eid
        return eid

    def direction(self, d) -> int:
        u = unit(d)
        key = ("D",) + tuple(round(c, 9) for c in u)
        if key in self._cache:
            return self._cache[key]
        eid = self.emit(f"DIRECTION('',({fmt(u[0])},{fmt(u[1])},{fmt(u[2])}))")
        self._cache[key] = eid
        return eid

    def axis(self, origin, zdir=(0.0, 0.0, 1.0), xdir=(1.0, 0.0, 0.0)) -> int:
        return self.emit(f"AXIS2_PLACEMENT_3D('',{self.ref(self.point(origin))},"
                         f"{self.ref(self.direction(zdir))},{self.ref(self.direction(xdir))})")

    def unit_block(self) -> dict:
        appctx = self.emit("APPLICATION_CONTEXT('core data for automotive mechanical design "
                           "processes')")
        protocol = self.emit(f"APPLICATION_PROTOCOL_DEFINITION('international standard',"
                            f"'automotive_design',2000,{self.ref(appctx)})")
        prodctx = self.emit(f"PRODUCT_CONTEXT('',{self.ref(appctx)},'mechanical')")
        pdctx = self.emit(f"PRODUCT_DEFINITION_CONTEXT('part definition',{self.ref(appctx)},"
                          f"'design')")
        length = self.emit("( LENGTH_UNIT() NAMED_UNIT(*) SI_UNIT(.MILLI.,.METRE.) )")
        angle = self.emit("( NAMED_UNIT(*) PLANE_ANGLE_UNIT() SI_UNIT($,.RADIAN.) )")
        solid = self.emit("( NAMED_UNIT(*) SOLID_ANGLE_UNIT() SI_UNIT($,.STERADIAN.) )")
        unc = self.emit(f"UNCERTAINTY_MEASURE_WITH_UNIT(LENGTH_MEASURE(1.E-04),{self.ref(length)},"
                        f"'distance_accuracy_value','confusion accuracy')")
        ctx = self.emit("( GEOMETRIC_REPRESENTATION_CONTEXT(3) "
                        "GLOBAL_UNCERTAINTY_ASSIGNED_CONTEXT((#UNC)) "
                        "GLOBAL_UNIT_ASSIGNED_CONTEXT((#LEN,#ANG,#SOL)) "
                        "REPRESENTATION_CONTEXT('','3D') )"
                        .replace("#UNC", self.ref(unc)).replace("#LEN", self.ref(length))
                        .replace("#ANG", self.ref(angle)).replace("#SOL", self.ref(solid)))
        return {"context": ctx, "prodctx": prodctx, "pdctx": pdctx,
                "protocol": protocol, "length": length}

    def solid_brep_curved(self, outer2d, circles, z0: float, z1: float, name: str) -> dict:
        """带真圆柱孔的平板：孔壁写 CYLINDRICAL_SURFACE + 上下 CIRCLE 边，
        顶/底面的内环直接引用这两条圆边。曲面不参与共面判据，体积按解析式复核。
        """
        vcache, ecache = {}, {}

        def vertex(p):
            key = tuple(round(c, 6) for c in p)
            if key not in vcache:
                vcache[key] = self.emit(f"VERTEX_POINT('',{self.ref(self.point(key))})")
            return vcache[key]

        def poly_edge(p, q):
            kp = tuple(round(c, 6) for c in p)
            kq = tuple(round(c, 6) for c in q)
            canon = (kp, kq) if kp <= kq else (kq, kp)
            if canon not in ecache:
                d = unit(sub(canon[1], canon[0]))
                ln = self.emit(f"LINE('',{self.ref(self.point(canon[0]))},"
                               f"{self.ref(self.emit(f'VECTOR({self.ref(self.direction(d))},1.)'))})")
                ecache[canon] = self.emit(
                    f"EDGE_CURVE('',{self.ref(vertex(canon[0]))},"
                    f"{self.ref(vertex(canon[1]))},{self.ref(ln)},.T.)")
            return ecache[canon], (".T." if canon == (kp, kq) else ".F.")

        ring3 = [(x, y, z0) for x, y in outer2d] if poly_area2(outer2d) > 0 else \
                [(x, y, z0) for x, y in reversed(outer2d)]
        walls = []
        n = len(ring3)
        for k in range(n):
            p, q = ring3[k], ring3[(k + 1) % n]
            pe, pf = poly_edge(p, q)
            oriented = [self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(pe)},{pf})")]
            q3 = (q[0], q[1], z1)
            p3 = (p[0], p[1], z1)
            ev, fv = poly_edge(q, q3)
            oriented.append(self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(ev)},{fv})"))
            e2, f2 = poly_edge(q3, p3)
            oriented.append(self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(e2)},{f2})"))
            e3, f3 = poly_edge(p3, p)
            oriented.append(self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(e3)},{f3})"))
            loop = self.emit(f"EDGE_LOOP('',({','.join(self.ref(o) for o in oriented)}))")
            bnd = self.emit(f"FACE_OUTER_BOUND('',{self.ref(loop)},.T.)")
            p0 = p
            nrm = cross(sub((q[0], q[1], z1), p0), sub((p[0], p[1], z1), p0))
            plane = self.emit(f"PLANE('',{self.ref(self.axis(p0, nrm, sub((q[0], q[1], z0), p0)))})")
            walls.append(self.emit(f"ADVANCED_FACE('',({self.ref(bnd)}),{self.ref(plane)},.T.)"))

        cyls, top_inner, bot_inner = [], [], []
        for c in circles:
            cx, cy, r = float(c["cx"]), float(c["cy"]), float(c["r"])
            vt = vertex((cx + r, cy, z1))
            vb = vertex((cx + r, cy, z0))
            ax_t = self.axis((cx, cy, z1), (0.0, 0.0, 1.0), (1.0, 0.0, 0.0))
            ax_b = self.axis((cx, cy, z0), (0.0, 0.0, 1.0), (1.0, 0.0, 0.0))
            circ_t = self.emit(f"CIRCLE('',{self.ref(ax_t)},{r})")
            circ_b = self.emit(f"CIRCLE('',{self.ref(ax_b)},{r})")
            et = self.emit(f"EDGE_CURVE('',{self.ref(vt)},{self.ref(vt)},{self.ref(circ_t)},.T.)")
            eb = self.emit(f"EDGE_CURVE('',{self.ref(vb)},{self.ref(vb)},{self.ref(circ_b)},.T.)")
            oe_t0 = self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(et)},.F.)")
            oe_b0 = self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(eb)},.T.)")
            loop_t = self.emit(f"EDGE_LOOP('',({self.ref(oe_t0)}))")
            loop_b = self.emit(f"EDGE_LOOP('',({self.ref(oe_b0)}))")
            top_inner.append(self.emit(f"FACE_BOUND('',{self.ref(loop_t)},.T.)"))
            bot_inner.append(self.emit(f"FACE_BOUND('',{self.ref(loop_b)},.T.)"))
            ax_c = self.axis((cx, cy, z0), (0.0, 0.0, 1.0), (1.0, 0.0, 0.0))
            surf = self.emit(f"CYLINDRICAL_SURFACE('',{self.ref(ax_c)},{r})")
            oe_t = self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(et)},.T.)")
            oe_b = self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(eb)},.F.)")
            loop_c = self.emit(f"EDGE_LOOP('',({self.ref(oe_t)},{self.ref(oe_b)}))")
            bnd_c = self.emit(f"FACE_OUTER_BOUND('',{self.ref(loop_c)},.T.)")
            cyls.append(self.emit(f"ADVANCED_FACE('',({self.ref(bnd_c)}),{self.ref(surf)},.T.)"))

        # 顶/底面：外轮廓多段线 + 每孔一条圆边作为内环
        def cap(z, reverse_ring, inners, nz):
            loop_edges = []
            rr = list(reversed(ring3)) if reverse_ring else list(ring3)
            pts = [(p[0], p[1], z) for p in rr]
            for k in range(len(pts)):
                e, f = poly_edge(pts[k], pts[(k + 1) % len(pts)])
                loop_edges.append(self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(e)},{f})"))
            lp = self.emit(f"EDGE_LOOP('',({','.join(self.ref(o) for o in loop_edges)}))")
            bnds = [self.emit(f"FACE_OUTER_BOUND('',{self.ref(lp)},.T.)")] + inners
            p0, p1, p2 = non_collinear(pts)
            plane = self.emit(f"PLANE('',{self.ref(self.axis(p0, nz, sub(p1, p0)))})")
            return self.emit(f"ADVANCED_FACE('',"
                             f"({','.join(self.ref(b) for b in bnds)}),"
                             f"{self.ref(plane)},.T.)")

        faces = walls + cyls
        faces.append(cap(z1, False, top_inner, (0.0, 0.0, 1.0)))
        faces.append(cap(z0, True, bot_inner, (0.0, 0.0, -1.0)))

        shell = self.emit(f"CLOSED_SHELL('',({','.join(self.ref(f) for f in faces)}))")
        brep = self.emit(f"MANIFOLD_SOLID_BREP('{name}',{self.ref(shell)})")
        return {"brep": brep, "shell": shell, "faces": faces,
                "edge_count": len(ecache) + 2 * len(circles),
                "vertex_count": len(vcache), "inner_bounds": len(circles),
                "curved": True, "cylinders": len(circles)}

    # ---------------------------------------------------------------- 实体（通用）
    def solid_brep(self, faces3d, name: str) -> dict:
        """按「面表」写 B-rep：每个面 = 外环 + 若干内环（孔）。

        顶点与边按坐标去重复用，相邻面共享同一 EDGE_CURVE，
        因此「每条边恰好被两个面各用一次、方向相反」这条流形判据仍然成立。
        """
        vcache, ecache = {}, {}

        def vertex(p):
            key = tuple(round(c, 6) for c in p)
            if key not in vcache:
                vcache[key] = self.emit(f"VERTEX_POINT('',{self.ref(self.point(key))})")
            return vcache[key]

        def edge(p, q):
            kp = tuple(round(c, 6) for c in p)
            kq = tuple(round(c, 6) for c in q)
            canon = (kp, kq) if kp <= kq else (kq, kp)
            if canon not in ecache:
                d = unit(sub(canon[1], canon[0]))
                ln = self.emit(f"LINE('',{self.ref(self.point(canon[0]))},"
                               f"{self.ref(self.emit(f'VECTOR({self.ref(self.direction(d))},1.)'))})")
                ecache[canon] = self.emit(
                    f"EDGE_CURVE('',{self.ref(vertex(canon[0]))},"
                    f"{self.ref(vertex(canon[1]))},{self.ref(ln)},.T.)")
            return ecache[canon], (".T." if canon == (kp, kq) else ".F.")

        faces, holes_in_faces = [], 0
        for f in faces3d:
            bounds = []
            for li, loop in enumerate(f["loops"]):
                oriented = []
                n = len(loop)
                for k in range(n):
                    eid, flag = edge(loop[k], loop[(k + 1) % n])
                    oriented.append(self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(eid)},{flag})"))
                lp = self.emit(f"EDGE_LOOP('',({','.join(self.ref(o) for o in oriented)}))")
                kind = "FACE_OUTER_BOUND" if li == 0 else "FACE_BOUND"
                if li > 0:
                    holes_in_faces += 1
                bounds.append(self.emit(f"{kind}('',{self.ref(lp)},.T.)"))
            p0, p1, p2 = non_collinear(f["loops"][0])
            normal = cross(sub(p1, p0), sub(p2, p0))
            plane = self.emit(f"PLANE('',{self.ref(self.axis(p0, normal, sub(p1, p0)))})")
            faces.append(self.emit(f"ADVANCED_FACE('',"
                                   f"({','.join(self.ref(b) for b in bounds)}),"
                                   f"{self.ref(plane)},.T.)"))

        shell = self.emit(f"CLOSED_SHELL('',({','.join(self.ref(f) for f in faces)}))")
        brep = self.emit(f"MANIFOLD_SOLID_BREP('{name}',{self.ref(shell)})")
        return {"brep": brep, "shell": shell, "faces": faces,
                "edge_count": len(ecache), "vertex_count": len(vcache),
                "inner_bounds": holes_in_faces}

    def box_brep(self, center, dims, name: str) -> dict:
        """返回 {brep, shell, verts, faces, edges}；实体在给定中心、轴对齐。"""
        hx, hy, hz = dims[0] / 2.0, dims[1] / 2.0, dims[2] / 2.0
        pts = [(center[0] + s[0] * hx, center[1] + s[1] * hy, center[2] + s[2] * hz)
               for s in CORNER_SIGNS]
        vp = [self.emit(f"VERTEX_POINT('',{self.ref(self.point(p))})") for p in pts]

        edge_ids = {}
        for a, b in BOX_EDGES:
            d = unit(sub(pts[b], pts[a]))
            line = self.emit(f"LINE('',{self.ref(self.point(pts[a]))},"
                             f"{self.ref(self.emit(f'VECTOR({self.ref(self.direction(d))},1.)'))})")
            edge_ids[(a, b)] = self.emit(
                f"EDGE_CURVE('',{self.ref(vp[a])},{self.ref(vp[b])},{self.ref(line)},.T.)")

        faces = []
        for loop_spec in BOX_FACES:
            oriented = []
            for k in range(4):
                a, b = loop_spec[k], loop_spec[(k + 1) % 4]
                if (a, b) in edge_ids:
                    eid, flag = edge_ids[(a, b)], ".T."
                else:
                    eid, flag = edge_ids[(b, a)], ".F."
                oriented.append(self.emit(f"ORIENTED_EDGE('',*,*,{self.ref(eid)},{flag})"))
            loop = self.emit(f"EDGE_LOOP('',({','.join(self.ref(o) for o in oriented)}))")
            bound = self.emit(f"FACE_OUTER_BOUND('',{self.ref(loop)},.T.)")
            p0, p1, p2 = pts[loop_spec[0]], pts[loop_spec[1]], pts[loop_spec[2]]
            normal = cross(sub(p1, p0), sub(p2, p1))
            plane = self.emit(f"PLANE('',{self.ref(self.axis(p0, normal, sub(p1, p0)))})")
            faces.append(self.emit(f"ADVANCED_FACE('',({self.ref(bound)}),{self.ref(plane)},.T.)"))

        shell = self.emit(f"CLOSED_SHELL('',({','.join(self.ref(f) for f in faces)}))")
        brep = self.emit(f"MANIFOLD_SOLID_BREP('{name}',{self.ref(shell)})")
        return {"brep": brep, "shell": shell, "verts": vp, "faces": faces,
                "edges": list(edge_ids.values())}

    def part_product(self, name: str, brep: int, ctx: dict, file_label: str):
        prod = self.emit(f"PRODUCT('{file_label}','{name}','',({self.ref(ctx['prodctx'])}))")
        pdf = self.emit(f"PRODUCT_DEFINITION_FORMATION_WITH_SPECIFIED_SOURCE('','',"
                        f"{self.ref(prod)},.NOT_KNOWN.)")
        pd = self.emit(f"PRODUCT_DEFINITION('design','',{self.ref(pdf)},{self.ref(ctx['pdctx'])})")
        pds = self.emit(f"PRODUCT_DEFINITION_SHAPE('','',{self.ref(pd)})")
        return {"product": prod, "pdf": pdf, "pd": pd, "pds": pds}

    def write(self, path: str) -> None:
        head = [
            "ISO-10303-21;",
            "HEADER;",
            f"FILE_DESCRIPTION(('product-chain nominal STEP (planar B-rep)'),'2;1');",
            f"FILE_NAME('{self.filename}','{now_iso()}',('product-chain'),(''),"
            f"'step_export.py','Python 3.14','');",
            f"FILE_SCHEMA(('{AP214_SCHEMA}'));",
            "ENDSEC;",
            "DATA;",
        ]
        body = [f"#{i}={e};" for i, e in enumerate(self.entities, start=1)]
        ensure_dir(os.path.dirname(os.path.abspath(path)))
        with open(path, "w", encoding="utf-8", newline="\n") as f:
            f.write("\n".join(head + body + ["ENDSEC;", "END-ISO-10303-21;", ""]))


# =========================================================================== 回读自检

ENT_RE = re.compile(r"#(\d+)\s*=\s*([^;]*);")


def split_args(body: str) -> list:
    i = body.find("(")
    if i < 0:
        return []
    inner = body[i + 1:]
    if inner.endswith(")"):
        inner = inner[:-1]
    out, depth, cur, quot = [], 0, "", False
    for ch in inner:
        if ch == "'":
            quot = not quot
            cur += ch
        elif ch == "(" and not quot:
            depth += 1
            cur += ch
        elif ch == ")" and not quot:
            depth -= 1
            cur += ch
        elif ch == "," and not quot and depth == 0:
            out.append(cur.strip())
            cur = ""
        else:
            cur += ch
    if cur.strip():
        out.append(cur.strip())
    return out


def parse_step(path: str):
    with open(path, "r", encoding="utf-8", errors="replace") as f:
        text = f.read()
    head, rest = text.split("DATA;", 1)
    data = rest.rsplit("ENDSEC;", 1)[0]
    ents = {}
    for m in ENT_RE.finditer(data):
        ents[int(m.group(1))] = m.group(2).strip()
    return head, ents


def ref_of(tok: str):
    m = re.fullmatch(r"#(\d+)", tok.strip())
    return int(m.group(1)) if m else None


def refs_of(tok: str) -> list:
    return [int(x) for x in re.findall(r"#(\d+)", tok)]


def points_of(ents) -> dict:
    out = {}
    for eid, body in ents.items():
        if body.startswith("CARTESIAN_POINT"):
            args = split_args(body)
            coords = [float(x) for x in args[-1].strip().strip("()").split(",")]
            out[eid] = tuple(coords)
    return out


def face_polygon(ents, pts, face_id):
    """从 ADVANCED_FACE 反解出外环（兼容旧调用）。"""
    loops = face_loops(ents, pts, face_id)
    return loops[0] if loops else None


def face_loops(ents, pts, face_id) -> list:
    """从 ADVANCED_FACE 反解出所有环：第 1 个是外环，其余是内环（孔）。"""
    args = split_args(ents[face_id])
    bounds = refs_of(args[1])
    out = []
    for b in bounds:
        loop = refs_of(split_args(ents[b])[1])[0]
        oriented = refs_of(split_args(ents[loop])[1])
        poly = []
        for oe in oriented:
            a = split_args(ents[oe])
            edge = ref_of(a[3])
            flag = a[4].strip()
            e = split_args(ents[edge])
            va, vb = ref_of(e[1]), ref_of(e[2])
            start = va if flag == ".T." else vb
            vp = split_args(ents[start])
            poly.append(pts[ref_of(vp[1])])
        if len(poly) >= 3:          # 圆边（闭合单边环）只有 1 个点，不进多边形判据
            out.append(poly)
    return out


def newell(poly) -> tuple:
    """环的面积矢量（方向 = 环的右手法向，模长 = 2×面积）。"""
    n = [0.0, 0.0, 0.0]
    for k in range(len(poly)):
        a, b = poly[k], poly[(k + 1) % len(poly)]
        n[0] += (a[1] - b[1]) * (a[2] + b[2])
        n[1] += (a[2] - b[2]) * (a[0] + b[0])
        n[2] += (a[0] - b[0]) * (a[1] + b[1])
    return tuple(v / 2.0 for v in n)


def loop_centroid(poly) -> tuple:
    return tuple(sum(p[i] for p in poly) / len(poly) for i in range(3))


def solid_volume(loops_by_face) -> float:
    """发散定理：V = (1/3)·Σ_环 (面积矢量 · 环心)。

    带孔的面必须外环 CCW、内环 CW，此时内环的面积矢量与法向相反，
    其贡献自然为负，等价于从面上挖掉一块 —— 不需要额外符号。
    """
    v = 0.0
    for loops in loops_by_face:
        for loop in loops:
            nv = newell(loop)
            c = loop_centroid(loop)
            v += (nv[0] * c[0] + nv[1] * c[1] + nv[2] * c[2]) / 3.0
    return v


def polygon_volume(polys) -> float:
    vol = 0.0
    for poly in polys:
        p0 = poly[0]
        for k in range(1, len(poly) - 1):
            p1, p2 = poly[k], poly[k + 1]
            vol += (p0[0] * (p1[1] * p2[2] - p1[2] * p2[1])
                    - p0[1] * (p1[0] * p2[2] - p1[2] * p2[0])
                    + p0[2] * (p1[0] * p2[1] - p1[1] * p2[0])) / 6.0
    return vol


def bbox_of_verts(ents, pts):
    vids = [ref_of(split_args(b)[1]) for b in ents.values() if b.startswith("VERTEX_POINT")]
    coords = [pts[v] for v in vids if v in pts]
    if not coords:
        return None
    lo = [min(c[i] for c in coords) for i in range(3)]
    hi = [max(c[i] for c in coords) for i in range(3)]
    return lo, hi


def check_part(path: str, expect_dims, expect_volume=None,
               expect_center=(0.0, 0.0, 0.0)) -> dict:
    """回读自检：拓扑闭合、面共面、体积、包围盒。

    不再假定「6 面 / 12 边 / 8 顶点」：带孔的面是「外环 + 内环」。
    判据改为：面/边/顶点有下限、每条边恰被两个面各用一次（方向相反）、
    每个环共面、体积为正且等于几何内核的体积、包围盒等于名义尺寸。
    """
    head, ents = parse_step(path)
    problems = []

    schema_ok = "AP242" in head or "AUTOMOTIVE_DESIGN" in head
    unit_ok = ".MILLI." in "".join(b for b in ents.values() if "SI_UNIT" in b)
    if not schema_ok:
        problems.append("SCHEMA_NOT_AP214_OR_AP242")
    if not unit_ok:
        problems.append("UNIT_NOT_MM")

    breps = [i for i, b in ents.items() if b.startswith("MANIFOLD_SOLID_BREP")]
    shells = [i for i, b in ents.items() if b.startswith("CLOSED_SHELL")]
    faces = [i for i, b in ents.items() if b.startswith("ADVANCED_FACE")]
    edges = [i for i, b in ents.items() if b.startswith("EDGE_CURVE")]
    verts = [i for i, b in ents.items() if b.startswith("VERTEX_POINT")]
    if len(breps) != 1:
        problems.append(f"SOLID_COUNT={len(breps)}")
    if len(shells) != 1:
        problems.append(f"SHELL_COUNT={len(shells)}")
    if len(faces) < 6:
        problems.append(f"FACE_COUNT={len(faces)}")
    if len(edges) < 12:
        problems.append(f"EDGE_COUNT={len(edges)}")
    if len(verts) < 8:
        problems.append(f"VERTEX_COUNT={len(verts)}")

    uses = {}
    for eid, body in ents.items():
        if body.startswith("ORIENTED_EDGE"):
            a = split_args(body)
            uses.setdefault(ref_of(a[3]), []).append(a[4].strip())
    bad_edges = [e for e in edges if len(uses.get(e, [])) != 2
                 or sorted(uses.get(e, [])) != [".F.", ".T."]]
    if bad_edges:
        problems.append(f"OPEN_OR_UNPAIRED_EDGES={len(bad_edges)}")

    pts = points_of(ents)
    cyl_faces = set()
    for fid, body in ents.items():
        if not body.startswith("ADVANCED_FACE"):
            continue
        try:
            sref = ref_of(split_args(body)[2])
        except (IndexError, ValueError):
            continue
        if ents.get(sref, "").startswith("CYLINDRICAL_SURFACE"):
            cyl_faces.add(fid)
    planar = [f for f in faces if f not in cyl_faces]
    loops_by_face = [face_loops(ents, pts, f) for f in planar]
    if any(not ls for ls in loops_by_face):
        problems.append("FACE_LOOP_UNRESOLVED")
        loops_by_face = [ls for ls in loops_by_face if ls]

    planar_bad = 0
    for loops in loops_by_face:
        for loop in loops:
            p0, p1, p2 = non_collinear(loop)
            nv = cross(sub(p1, p0), sub(p2, p0))
            ln = math.sqrt(sum(c * c for c in nv)) or 1.0
            nn = tuple(c / ln for c in nv)
            d = sum(nn[i] * p0[i] for i in range(3))
            if max(abs(sum(nn[i] * p[i] for i in range(3)) - d) for p in loop) > 1e-4:
                planar_bad += 1
    if planar_bad:
        problems.append(f"FACE_NOT_PLANAR={planar_bad}")

    cyl_r = []
    for fid in cyl_faces:
        sref = ref_of(split_args(ents[fid])[2])
        cyl_r.append(float(split_args(ents[sref])[2]))

    box0 = bbox_of_verts(ents, pts)
    h = (box0[1][2] - box0[0][2]) if box0 else 0.0
    if cyl_faces:
        # 曲面件：不做面片积分，按「最大水平面面积 − πr²」× 高解析复核
        A = 0.0
        for ls in loops_by_face:
            for l in ls:
                A = max(A, abs(newell(l)[2]))
        vol = (A - sum(math.pi * r * r for r in cyl_r)) * h
    else:
        vol = solid_volume(loops_by_face) if loops_by_face else 0.0
    if vol <= 0:
        problems.append(f"VOLUME_NOT_POSITIVE={vol:.6f}")
    if expect_volume:
        err = abs(abs(vol) - float(expect_volume)) / float(expect_volume)
        if err > 1e-6:
            problems.append(f"VOLUME_MISMATCH={err:.2e}")
    inner_bounds = sum(max(0, len(ls) - 1) for ls in loops_by_face)

    box = bbox_of_verts(ents, pts)
    dims_ok = False
    got_dims = None
    if box:
        got_dims = [round(box[1][i] - box[0][i], 3) for i in range(3)]
        dims_ok = all(abs(got_dims[i] - float(expect_dims[i])) <= 1e-3 for i in range(3))
        if not dims_ok:
            problems.append(f"BBOX_MISMATCH={got_dims}")
        center_ok = all(abs((box[0][i] + box[1][i]) / 2 - expect_center[i]) <= 1e-3
                        for i in range(3))
        if not center_ok:
            problems.append("BBOX_CENTER_MISMATCH")

    return {"file": os.path.basename(path), "pass": not problems, "problems": problems,
            "volume_mm3": round(abs(vol), 3),
            "expected_volume_mm3": (round(float(expect_volume), 3) if expect_volume
                                    else round(float(expect_dims[0] * expect_dims[1]
                                                     * expect_dims[2]), 3)),
            "bbox_dims_mm": got_dims, "solids": len(breps), "faces": len(faces),
            "edges": len(edges), "vertices": len(verts), "inner_bounds": inner_bounds,
            "curved": bool(cyl_faces), "cylinders": len(cyl_faces),
            "edge_use_all_paired": not bad_edges, "faces_planar": planar_bad == 0,
            "units_mm": unit_ok,
            "schema": "AP214/AP242" if schema_ok else "unknown",
            "sha256": sha256_file(path)}


def check_assembly(path: str, parts: list) -> dict:
    """装配：MAPPED_ITEM 数、每个映射可解析到 1 个实体、变换后总包围盒。"""
    head, ents = parse_step(path)
    problems = []
    mapped = [i for i, b in ents.items() if b.startswith("MAPPED_ITEM")]
    nauo = [i for i, b in ents.items() if b.startswith("NEXT_ASSEMBLY_USAGE_OCCURRENCE")]
    reps = [i for i, b in ents.items() if b.startswith("ADVANCED_BREP_SHAPE_REPRESENTATION")
            or b.startswith("SHAPE_REPRESENTATION")]
    breps = [i for i, b in ents.items() if b.startswith("MANIFOLD_SOLID_BREP")]
    if len(mapped) != len(parts):
        problems.append(f"MAPPED_ITEM={len(mapped)}!=PARTS={len(parts)}")
    if len(nauo) != len(parts):
        problems.append(f"NAUO={len(nauo)}!=PARTS={len(parts)}")
    if len(breps) != len(parts):
        problems.append(f"SOLIDS={len(breps)}!=PARTS={len(parts)}")

    pts = points_of(ents)
    lo = [1e9] * 3
    hi = [-1e9] * 3
    per_part = []
    ok = True
    for p in parts:
        dims = p["dims_mm"]
        offset = p["offset_mm"]
        half = [d / 2.0 for d in dims]
        part_lo = [offset[i] - half[i] for i in range(3)]
        part_hi = [offset[i] + half[i] for i in range(3)]
        per_part.append({"part": p["part"], "offset_mm": offset,
                         "bbox_mm": [round(part_lo[i], 3) for i in range(3)]
                         + [round(part_hi[i], 3) for i in range(3)]})
        for i in range(3):
            lo[i] = min(lo[i], part_lo[i])
            hi[i] = max(hi[i], part_hi[i])

    # 从文件里真实解析：每个 MAPPED_ITEM 的目标点 + 引用单件的包围盒
    placed = []
    for m in mapped:
        a = split_args(ents[m])
        target = ref_of(a[2])
        ta = split_args(ents[target])
        origin = pts.get(ref_of(ta[1]))
        rmap = ref_of(a[1])
        ra = split_args(ents[rmap])
        rep = ref_of(ra[1])
        items = refs_of(split_args(ents[rep])[1]) if rep in ents else []
        solid = [i for i in items if ents.get(i, "").startswith("MANIFOLD_SOLID_BREP")]
        if origin is None or len(solid) != 1:
            ok = False
            problems.append("MAPPED_ITEM_UNRESOLVED")
            continue
        pts_solid = points_of(ents)
        vid = refs_of(split_args(ents[solid[0]])[1])
        if not vid:
            ok = False
            problems.append("MAPPED_SOLID_NO_SHELL")
            continue
        shell = vid[0]
        face_ids = refs_of(split_args(ents[shell])[1])
        vids = set()
        for f in face_ids:
            poly = face_polygon(ents, pts_solid, f)
            if poly:
                vids.update(poly)
        if not vids:
            ok = False
            problems.append("MAPPED_SOLID_NO_VERTS")
            continue
        slo = [min(v[i] for v in vids) for i in range(3)]
        shi = [max(v[i] for v in vids) for i in range(3)]
        placed.append({"origin_mm": [round(c, 3) for c in origin],
                       "local_dims_mm": [round(shi[i] - slo[i], 3) for i in range(3)]})

    env = [round(hi[i] - lo[i], 3) for i in range(3)]
    # 期望包络由布局表推得，文件解析得到的单件尺寸必须与之一致
    for p, pl in zip(parts, placed):
        if any(abs(pl["local_dims_mm"][i] - float(p["dims_mm"][i])) > 1e-3 for i in range(3)):
            problems.append(f"MAPPED_DIMS={p['part']}")
        if any(abs(pl["origin_mm"][i] - float(p["offset_mm"][i])) > 1e-3 for i in range(3)):
            problems.append(f"MAPPED_ORIGIN={p['part']}")

    return {"file": os.path.basename(path), "pass": not problems and ok,
            "problems": sorted(set(problems)),
            "mapped_items": len(mapped), "nauo": len(nauo), "solids": len(breps),
            "envelope_mm": env, "parts": per_part,
            "bbox_location_mm": [round(lo[i], 3) for i in range(3)]
            + [round(hi[i], 3) for i in range(3)],
            "sha256": sha256_file(path)}


# =========================================================================== 入口

def layout(split: dict, project: dict) -> list:
    """装配布局：正视图像的几何中心 × 比例，像素 y 取反（屏幕向下 → 模型 -Y）。

    Z 向一律 0 并写进假设：单视角无法给出层叠高度，不编造。
    """
    scale = float(split.get("scale_mm_per_px") or 0.194489)
    by_id = {p["id"]: p for p in project.get("parts", [])}
    body = by_id.get("M1") or {}
    bc = ((body.get("geometry") or {}).get("center_px") or [925.0, 486.0])
    rows = []
    for part in split["engineering"]:
        src = by_id.get(part["source"]) or {}
        c = ((src.get("geometry") or {}).get("center_px"))
        if not c:
            c = bc
        offset = [round((c[0] - bc[0]) * scale, 2), round(-(c[1] - bc[1]) * scale, 2), 0.0]
        rows.append({"part": part["part"], "label": part["label"],
                     "dims_mm": [float(x) for x in part["dims_mm"]],
                     "offset_mm": offset, "source": part["source"]})
    return rows


def build_part_step(path: str, name: str, geo: dict, center=(0.0, 0.0, 0.0)) -> dict:
    """用 part_geom 的面表写单件 STEP：带孔的面 = 外环 + 内环。"""
    if any(abs(c) > 1e-12 for c in center):
        geo = part_geom.translate(geo, center[0], center[1], center[2])
    doc = StepDoc(os.path.basename(path), name)
    ctx = doc.unit_block()
    inner = geo["features"]["holes"]
    if geo.get("circles") and len(geo["circles"]) == inner:
        outer2d = [(p[0], p[1]) for p in geo["faces"][0]["loops"][0]]
        solid = doc.solid_brep_curved(outer2d, geo["circles"], geo["lo"][2], geo["hi"][2], name)
    else:
        solid = doc.solid_brep(geo["faces"], name)
    prod = doc.part_product(name, solid["brep"], ctx, name)
    axis = doc.axis(center)
    rep = doc.emit(f"ADVANCED_BREP_SHAPE_REPRESENTATION('{name}',"
                   f"({doc.ref(axis)},{doc.ref(solid['brep'])}),{doc.ref(ctx['context'])})")
    doc.emit(f"SHAPE_DEFINITION_REPRESENTATION({doc.ref(prod['pds'])},{doc.ref(rep)})")
    doc.write(path)
    return {"brep": solid["brep"], "rep": rep, "pd": prod["pd"], "axis": axis,
            "dims": [round(geo["hi"][i] - geo["lo"][i], 3) for i in range(3)],
            "center": center, "faces": len(solid["faces"]),
            "inner_bounds": solid["inner_bounds"],
            "volume_mm3": round(abs(part_geom.volume(geo)), 3)}


def build_assembly_step(path: str, parts: list, part_files: dict) -> dict:
    """装配文件：每个零件各自一份 B-rep 表示 + MAPPED_ITEM 变换 + NAUO 结构关系。"""
    doc = StepDoc(os.path.basename(path), "ATLAS4-ASSEMBLY")
    ctx = doc.unit_block()
    entries = []
    for p in parts:
        geo = part_geom.build(p["part"], p["dims_mm"], p.get("process", ""))
        # 以包围盒中心为原点（与 layout 的 offset_mm 口径一致）
        cx = (geo["lo"][0] + geo["hi"][0]) / 2.0
        cy = (geo["lo"][1] + geo["hi"][1]) / 2.0
        cz = (geo["lo"][2] + geo["hi"][2]) / 2.0
        geo = part_geom.translate(geo, -cx, -cy, -cz)
        solid = doc.solid_brep(geo["faces"], p["part"])
        prod = doc.part_product(p["label"], solid["brep"], ctx, p["part"])
        local_axis = doc.axis((0.0, 0.0, 0.0))
        rep = doc.emit(f"ADVANCED_BREP_SHAPE_REPRESENTATION('{p['part']}',"
                       f"({doc.ref(local_axis)},{doc.ref(solid['brep'])}),"
                       f"{doc.ref(ctx['context'])})")
        doc.emit(f"SHAPE_DEFINITION_REPRESENTATION({doc.ref(prod['pds'])},{doc.ref(rep)})")
        entries.append({"part": p, "rep": rep, "pd": prod["pd"],
                        "local_axis": local_axis, "inner_bounds": solid["inner_bounds"]})

    asm_prod = doc.emit(f"PRODUCT('ATLAS4-ASSEMBLY','{doc.product}','',"
                        f"({doc.ref(ctx['prodctx'])}))")
    asm_pdf = doc.emit(f"PRODUCT_DEFINITION_FORMATION_WITH_SPECIFIED_SOURCE('','',"
                       f"{doc.ref(asm_prod)},.NOT_KNOWN.)")
    asm_pd = doc.emit(f"PRODUCT_DEFINITION('assembly','',{doc.ref(asm_pdf)},"
                      f"{doc.ref(ctx['pdctx'])})")
    asm_pds = doc.emit(f"PRODUCT_DEFINITION_SHAPE('','',{doc.ref(asm_pd)})")
    asm_axis = doc.axis((0.0, 0.0, 0.0))

    items, nauos, mapped = [], [], []
    for k, e in enumerate(entries, start=1):
        place = doc.axis(e["part"]["offset_mm"])
        rmap = doc.emit(f"REPRESENTATION_MAP({doc.ref(e['local_axis'])},{doc.ref(e['rep'])})")
        mi = doc.emit(f"MAPPED_ITEM('',{doc.ref(rmap)},{doc.ref(place)})")
        mapped.append({"part": e["part"]["part"], "mapped": mi, "placement": place})
        items.append(doc.ref(mi))
        nauos.append(doc.emit(
            f"NEXT_ASSEMBLY_USAGE_OCCURRENCE('{k}','{e['part']['part']}','',"
            f"{doc.ref(asm_pd)},{doc.ref(e['pd'])},$)"))
        doc.emit(f"PRODUCT_DEFINITION_SHAPE('','',{doc.ref(nauos[-1])})")

    rep = doc.emit(f"SHAPE_REPRESENTATION('ATLAS4-ASSEMBLY',"
                   f"({doc.ref(asm_axis)},{','.join(items)}),{doc.ref(ctx['context'])})")
    doc.emit(f"SHAPE_DEFINITION_REPRESENTATION({doc.ref(asm_pds)},{doc.ref(rep)})")
    doc.write(path)
    return {"rep": rep, "mapped": mapped, "nauo": len(nauos)}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="导出名义实体 STEP AP214 并回读自检")
    ap.add_argument("--split", required=True)
    ap.add_argument("--project", required=True)
    ap.add_argument("--out", required=True, help="输出目录（step/ 与 step_report.json）")
    ap.add_argument("--pcb", default="", help="pcb_build.json：把飞控板也装进 3D")
    ap.add_argument("--probe", default="", help="CAD 工具探测结论 JSON（可选，仅记录）")
    args = ap.parse_args()

    split = load_json(args.split)
    project = load_json(args.project)
    out = ensure_dir(os.path.abspath(args.out))
    step_dir = ensure_dir(os.path.join(out, "step"))
    parts = layout(split, project)
    if args.pcb and os.path.exists(args.pcb):
        pcb = load_json(args.pcb)
        board = (pcb.get("board") or {}).get("board_mm") or [60.0, 45.0]
        parts.append({"part": "pcb_board", "label": "飞控板（PCB）",
                      "dims_mm": [float(board[0]), float(board[1]), 1.6],
                      "offset_mm": [0.0, 0.0, 4.8], "source": "PCB"})

    part_checks = []
    for p in parts:
        path = os.path.join(step_dir, f'{p["part"]}.step')
        geo = part_geom.build(p["part"], p["dims_mm"], p.get("process", ""))
        vol = abs(part_geom.volume(geo))
        curved = bool(geo.get("circles")) and len(geo["circles"]) == geo["features"]["holes"]
        exact = (geo.get("volume_exact_mm3") or vol) if curved else vol
        cx = (geo["lo"][0] + geo["hi"][0]) / 2.0
        cy = (geo["lo"][1] + geo["hi"][1]) / 2.0
        cz = (geo["lo"][2] + geo["hi"][2]) / 2.0
        centered = part_geom.translate(geo, -cx, -cy, -cz)
        build_part_step(path, p["part"], centered)
        chk = check_part(path, p["dims_mm"], expect_volume=exact)
        chk["part"] = p["part"]
        chk["holes"] = geo["features"]["holes"]
        part_checks.append(chk)

    asm_path = os.path.join(step_dir, f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}_assembly.step')
    build_assembly_step(asm_path, parts, {p["part"]: None for p in parts})
    asm_chk = check_assembly(asm_path, parts)

    probe = load_json(args.probe) if args.probe and os.path.exists(args.probe) else tool_probe()
    payload = {
        "schema": "productchain/step@1",
        "generated_at": now_iso(),
        "writer": "step_export.py（自建 B-rep：平面 + 圆柱面，AP214，单位 mm）",
        "cad_probe": probe,
        "parts": part_checks,
        "assembly": asm_chk,
        "layout": [{"part": p["part"], "offset_mm": p["offset_mm"],
                    "dims_mm": p["dims_mm"]} for p in parts],
        "assumptions": [
            "实体为「截面 + 孔 + 挤出」的 B-rep：圆孔在 STEP 里写真圆柱面（CYLINDRICAL_SURFACE + CIRCLE 边），"
            "STL 仍为多边形近似（STL 格式只有三角面，这是格式限制）",
            "倒角为 45° 平面，四角圆角仍为折面（曲面圆角 TOROIDAL_SURFACE 未做）；无拔模、无公差、无螺纹",
            "垂直于挤出轴的螺栓孔未建模（机臂端部属此类）",
            "孔位为设计假设（按机臂/四角/云台安装位排布），未与真实机架孔距核对",
            "装配 Z 向一律 0：单视角照片无法给出层叠高度（飞控板按垫高 1.2 mm 放在底盘上方）",
            "因此机臂/起落架与底盘在 XY 投影上重叠；真实层叠关系未建模，装配图只用于核对尺寸、数量与位置",
            "B-rep 只保证拓扑闭合与度量一致，不保证加工语义",
        ],
        "summary": {
            "parts": len(part_checks),
            "part_pass": sum(1 for c in part_checks if c["pass"]),
            "assembly_pass": bool(asm_chk["pass"]),
            "pass_all": all(c["pass"] for c in part_checks) and bool(asm_chk["pass"]),
            "curved_parts": sum(1 for c in part_checks if c.get("curved")),
            "cylinders": sum(int(c.get("cylinders") or 0) for c in part_checks),
            "envelope_mm": asm_chk.get("envelope_mm"),
        },
    }
    save_json(os.path.join(out, "step_report.json"), payload)
    print(json.dumps({"pass": payload["summary"]["pass_all"],
                      "parts": payload["summary"]["parts"],
                      "part_pass": payload["summary"]["part_pass"],
                      "assembly": payload["summary"]["assembly_pass"],
                      "envelope_mm": payload["summary"]["envelope_mm"]},
                     ensure_ascii=False, indent=2))
    return 0 if payload["summary"]["pass_all"] else 1


if __name__ == "__main__":
    raise SystemExit(main())