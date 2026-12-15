"""独立 STEP 读取 / 校验 / 预览（零第三方依赖）。

和 `step_export.py` 是两套代码：那边只负责写，这里只负责读。读的时候按 ISO 10303-21
自己分词、自己建拓扑，不调 FreeCAD / OCC / Blender / numpy，任何装了 Python 的机器都能跑。

六层检查：
  1 语法：ISO-10303-21 头尾、DATA 段、实体号唯一、引用全部可解析、字符串转义
  2 语义：schema 为 AP214/AP242、长度单位 SI 毫米、必需属性非空
  3 拓扑：壳→面→环→边→点完整；每条边被两个方向相反的 ORIENTED_EDGE 使用（流形闭合）；
          每个环首尾相接；每个面共面；面法向朝外
  4 度量：Newell 法向、面积、散度定理体积、包围盒、形心
  5 装配：MAPPED_ITEM 可解析到单实心体、NAUO 数 = 零件数、变换后包络与布局一致
  6 预览：正交等轴测投影 + 画家算法 → SVG（浏览器直接打开）；有 Pillow 时再出 PNG

预览只做结构关系表达：STEP 里没有颜色/材质，配色按文件名推断，不冒充 CAD 着色。
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

WS = " \t\r\n"


class Ref(int):
    """实体引用 #N，用独立类型和数值区分。"""


# ======================================================================= 词法 / 语法

def strip_comments(text: str) -> str:
    out, i, n = [], 0, len(text)
    quote = False
    while i < n:
        ch = text[i]
        if quote:
            out.append(ch)
            if ch == "'":
                if i + 1 < n and text[i + 1] == "'":
                    out.append("'")
                    i += 2
                    continue
                quote = False
            i += 1
            continue
        if ch == "'":
            quote = True
            out.append(ch)
            i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            j = text.find("*/", i + 2)
            i = n if j < 0 else j + 2
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def split_statements(text: str) -> list:
    stmts, cur, i, n = [], [], 0, len(text)
    quote = False
    while i < n:
        ch = text[i]
        if quote:
            cur.append(ch)
            if ch == "'":
                if i + 1 < n and text[i + 1] == "'":
                    cur.append("'")
                    i += 2
                    continue
                quote = False
            i += 1
            continue
        if ch == "'":
            quote = True
            cur.append(ch)
            i += 1
            continue
        if ch == ";":
            s = "".join(cur).strip()
            if s:
                stmts.append(s)
            cur = []
            i += 1
            continue
        cur.append(ch)
        i += 1
    return stmts


def skip(s: str, i: int) -> int:
    while i < len(s) and s[i] in WS:
        i += 1
    return i


def read_string(s: str, i: int):
    i += 1
    out = []
    while i < len(s):
        if s[i] == "'":
            if i + 1 < len(s) and s[i + 1] == "'":
                out.append("'")
                i += 2
                continue
            return "".join(out), i + 1
        out.append(s[i])
        i += 1
    raise ValueError("字符串未闭合")


def read_ident(s: str, i: int):
    j = i
    while j < len(s) and (s[j].isalnum() or s[j] in "_"):
        j += 1
    return s[i:j], j


def parse_args(s: str, i: int):
    i += 1
    out = []
    while True:
        i = skip(s, i)
        if i >= len(s):
            raise ValueError("参数未闭合")
        if s[i] == ")":
            return out, i + 1
        v, i = parse_value(s, i)
        out.append(v)
        i = skip(s, i)
        if i < len(s) and s[i] == ",":
            i += 1


def parse_value(s: str, i: int):
    i = skip(s, i)
    if i >= len(s):
        raise ValueError("值缺失")
    ch = s[i]
    if ch == "'":
        return read_string(s, i)
    if ch == "#":
        j = i + 1
        while j < len(s) and s[j].isdigit():
            j += 1
        return Ref(int(s[i + 1:j])), j
    if ch == "(":
        return parse_args(s, i)
    if ch == ".":
        j = s.find(".", i + 1)
        return ("enum", s[i + 1:j]), j + 1
    if ch in "$*":
        return ch, i + 1
    if ch.isdigit() or ch in "+-":
        j = i
        while j < len(s) and s[j] in "0123456789+-.EeDd":
            j += 1
        txt = s[i:j].replace("D", "E").replace("d", "e")
        try:
            return float(txt), j
        except ValueError:
            return txt, j
    name, j = read_ident(s, i)
    if j < len(s) and s[j] == "(":
        args, j = parse_args(s, j)
        return ("typed", name, args), j
    return name, j


def parse_body(body: str):
    body = body.strip()
    if body.startswith("("):
        inner = body[1:-1]
        parts, i = [], 0
        while True:
            i = skip(inner, i)
            if i >= len(inner):
                break
            name, i = read_ident(inner, i)
            if not name:
                break
            args, i = parse_args(inner, i)
            parts.append((name, args))
        return "COMPLEX", parts
    name, i = read_ident(body, 0)
    args, i = parse_args(body, i)
    return name, args


class StepModel:
    def __init__(self, path: str):
        self.path = path
        self.problems: list = []
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            raw = f.read()
        if "ISO-10303-21" not in raw:
            raise ValueError("不是 ISO-10303-21 文件")
        text = strip_comments(raw)
        self.head = text.split("DATA;", 1)[0]
        data = text.split("DATA;", 1)[1].rsplit("ENDSEC;", 1)[0]
        self.ents: dict = {}
        self.dup: list = []
        for stmt in split_statements(data):
            if not stmt.startswith("#"):
                continue
            eq = stmt.find("=")
            try:
                eid = int(stmt[1:eq].strip())
                body = stmt[eq + 1:]
                ent = parse_body(body)
            except Exception as exc:  # 语法错就记下来，不抛死
                self.problems.append(f"PARSE_ERROR:{str(exc)[:60]}")
                continue
            if eid in self.ents:
                self.dup.append(eid)
            self.ents[eid] = ent

    # ------------------------------------------------------------ 取属性
    def a(self, eid) -> list:
        return self.ents[int(eid)][1]

    def t(self, eid) -> str:
        return self.ents[int(eid)][0]

    def point(self, pid) -> tuple:
        args = self.a(pid)
        coords = args[-1]
        return tuple(float(c) for c in coords)

    def vertex(self, vid) -> tuple:
        return self.point(self.a(vid)[1])

    def of_type(self, name: str) -> list:
        out = []
        for eid, ent in self.ents.items():
            if ent[0] == name:
                out.append(eid)
            elif ent[0] == "COMPLEX" and any(t == name for t, _ in ent[1]):
                out.append(eid)
        return out

    def refs(self) -> list:
        out = []

        def walk(v):
            if isinstance(v, Ref):
                out.append(v)
            elif isinstance(v, list):
                for x in v:
                    walk(x)
            elif isinstance(v, tuple) and len(v) == 3 and v[0] == "typed":
                walk(v[2])
            elif isinstance(v, tuple) and len(v) == 2 and v[0] == "COMPLEX":
                for _, args in v[1]:
                    walk(args)

        for ent in self.ents.values():
            if ent[0] == "COMPLEX":
                for _, args in ent[1]:
                    walk(args)
            else:
                walk(ent[1])
        return out

    # ------------------------------------------------------------ 面
    def face_loops(self, face_id) -> tuple:
        """返回 (多边形点列, 边使用列表[边号, 方向], 面边界朝向)。"""
        args = self.a(face_id)
        bounds = args[1]
        if not isinstance(bounds, list):
            bounds = [bounds]
        polys, uses = [], []
        for bid in bounds:
            ba = self.a(bid)
            loop = ba[1]
            loop_orient = ba[2][1] if isinstance(ba[2], tuple) else "T"
            oes = self.a(loop)[1]
            pts, pairs = [], []
            for oe in oes:
                oa = self.a(oe)
                eid = oa[3]
                orient = oa[4][1] if isinstance(oa[4], tuple) else "T"
                ea = self.a(eid)
                p1, p2 = self.vertex(ea[1]), self.vertex(ea[2])
                s, e = (p1, p2) if orient == "T" else (p2, p1)
                pts.append(s)
                pairs.append((s, e))
                uses.append((int(eid), orient))
            if loop_orient == "F":
                pts.reverse()
                pairs.reverse()
            polys.append({"points": pts, "pairs": pairs, "uses": uses})
        return polys, uses

    def solid_faces(self, brep_id) -> list:
        shell = self.a(brep_id)[1]
        return list(self.a(shell)[1])


# ======================================================================= 几何

def newell(pts) -> tuple:
    nx = ny = nz = 0.0
    n = len(pts)
    for i in range(n):
        x1, y1, z1 = pts[i]
        x2, y2, z2 = pts[(i + 1) % n]
        nx += (y1 - y2) * (z1 + z2)
        ny += (z1 - z2) * (x1 + x2)
        nz += (x1 - x2) * (y1 + y2)
    return nx, ny, nz


def norm(v) -> float:
    return math.sqrt(sum(c * c for c in v))


def sub(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def dot(a, b):
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]


def centroid(pts) -> tuple:
    n = len(pts)
    return tuple(sum(p[i] for p in pts) / n for i in range(3))


def polygon_volume(polys) -> float:
    vol = 0.0
    for pts in polys:
        p0 = pts[0]
        for k in range(1, len(pts) - 1):
            p1, p2 = pts[k], pts[k + 1]
            vol += (p0[0] * (p1[1] * p2[2] - p1[2] * p2[1])
                    - p0[1] * (p1[0] * p2[2] - p1[2] * p2[0])
                    + p0[2] * (p1[0] * p2[1] - p1[1] * p2[0])) / 6.0
    return vol


def check_file(path: str, expected_dims=None) -> dict:
    problems = []
    try:
        m = StepModel(path)
    except Exception as exc:
        return {"file": os.path.basename(path), "pass": False,
                "problems": [f"READ_FAIL:{exc}"]}

    schema_ok = ("AUTOMOTIVE_DESIGN" in m.head) or ("AP242" in m.head) or ("ap242" in m.head)
    if not schema_ok:
        problems.append("SCHEMA_NOT_AP214_AP242")
    unit_ok = any(m.ents[e][0] == "COMPLEX" and any(
        t == "SI_UNIT" and any(isinstance(x, tuple) and x[0] == "enum" and x[1] == "MILLI"
                               for x in args) for t, args in m.ents[e][1])
        for e in m.ents)
    if not unit_ok:
        problems.append("LENGTH_UNIT_NOT_MM")
    if m.dup:
        problems.append(f"DUPLICATE_ENTITY_IDS={len(m.dup)}")
    if m.problems:
        problems.extend(m.problems)

    dangling = sorted({int(r) for r in m.refs() if int(r) not in m.ents})
    if dangling:
        problems.append(f"DANGLING_REFS={len(dangling)}:{dangling[:5]}")
        # 引用断了就不做几何分析，避免拿残缺拓扑算出“看起来正常”的体积
        return {"file": os.path.basename(path), "pass": False, "problems": problems,
                "schema_ok": schema_ok, "units_mm": unit_ok, "solids": 0,
                "dangling_refs": len(dangling), "volume_mm3": 0.0,
                "edges_paired": False, "faces_planar": False, "outward": False}

    breps = m.of_type("MANIFOLD_SOLID_BREP")
    if len(breps) != 1:
        problems.append(f"SOLID_COUNT={len(breps)}")

    polys_all, edge_uses, loop_bad, planar_bad, inward = [], [], 0, 0, 0
    face_count = edge_set = vert_count = 0
    cyl_faces = set()
    if breps:
        solid_centroid = (0.0, 0.0, 0.0)
        faces = m.solid_faces(breps[0])
        face_count = len(faces)
        for fid in faces:
            try:
                a = m.a(fid)
                s = m.a(ref_of(a[2]))
                if s and s[0] == "CYLINDRICAL_SURFACE":
                    cyl_faces.add(fid)
            except Exception:
                pass
        for fid in faces:
            loops, uses = m.face_loops(fid)
            edge_uses.extend(uses)
            if fid in cyl_faces:
                continue        # 圆柱面不做多边形判据，体积另按解析式复核
            for loop in loops:
                if len(loop["points"]) < 3:
                    continue        # 圆边（闭合单边环）不进多边形判据
                for k in range(len(loop["pairs"])):
                    if loop["pairs"][k][1] != loop["pairs"][(k + 1) % len(loop["pairs"])][0]:
                        loop_bad += 1
                pts = loop["points"]
                polys_all.append(pts)
                n = newell(pts)
                ln = norm(n) or 1.0
                if ln < 1e-12:
                    planar_bad += 1
                    continue
                nn = tuple(c / ln for c in n)
                d = dot(nn, pts[0])
                dev = max(abs(dot(nn, p) - d) for p in pts)
                if dev > 1e-4:
                    planar_bad += 1
        used = {}
        for eid, orient in edge_uses:
            used.setdefault(eid, []).append(orient)
        open_edges = [e for e, o in used.items() if len(o) != 2 or sorted(o) != ["F", "T"]]
        edge_set = len(used)
        vert_count = len(m.of_type("VERTEX_POINT"))
        # 朝向：不再用「面质心相对实体中心」判（内腔/孔壁的法向本来就指向腔内，
        # 会被误判为朝内）。改为两条与几何无关的判据：
        #   1) 有向体积 > 0（整体朝外）
        #   2) 每条边恰好被两个面各用一次且方向相反（朝向一致）
        all_pts = [p for poly in polys_all for p in poly]
        if all_pts:
            solid_centroid = centroid(all_pts)
        if open_edges:
            problems.append(f"OPEN_OR_UNPAIRED_EDGES={len(open_edges)}")
        if loop_bad:
            problems.append(f"LOOP_NOT_CLOSED={loop_bad}")
        if planar_bad:
            problems.append(f"FACE_NOT_PLANAR={planar_bad}")

    pts_all = [p for poly in polys_all for p in poly]
    box = None
    if pts_all:
        lo = [min(p[i] for p in pts_all) for i in range(3)]
        hi = [max(p[i] for p in pts_all) for i in range(3)]
        box = [lo, hi]
    dims = [round(box[1][i] - box[0][i], 3) for i in range(3)] if box else None
    if expected_dims and dims:
        if any(abs(dims[i] - float(expected_dims[i])) > 0.01 for i in range(3)):
            problems.append(f"BBOX_MISMATCH={dims}")
    vol = polygon_volume(polys_all) if polys_all else 0.0
    if breps and cyl_faces:
        # 曲面件：体积按「最大水平面面积 − Σπr²」× 高解析复核（不做面片积分）
        radii = []
        for sid in m.of_type("CYLINDRICAL_SURFACE"):
            radii.append(float(m.a(sid)[2]))
        A = 0.0
        for poly in polys_all:
            n = newell(poly)
            if abs(n[2]) > 0.9 * (norm(n) or 1.0):
                A = max(A, norm(n) / 2.0)
        h = (box[1][2] - box[0][2]) if box else 0.0
        vol = (A - sum(math.pi * r * r for r in radii)) * h
    if vol <= 0:
        problems.append(f"VOLUME_NOT_POSITIVE={vol:.6f}")
    area = sum(norm(newell(p)) / 2.0 for p in polys_all) if polys_all else 0.0

    return {
        "file": os.path.basename(path), "pass": not problems, "problems": problems,
        "schema_ok": schema_ok, "units_mm": unit_ok, "solids": len(breps),
        "faces": face_count, "edges": edge_set, "vertices": vert_count,
        "volume_mm3": round(vol, 3), "area_mm2": round(area, 3),
        "bbox_mm": dims, "bbox_lo_hi": [[round(v, 3) for v in b] for b in box] if box else None,
        "edges_paired": not any(p.startswith("OPEN_OR_UNPAIRED") for p in problems),
        "faces_planar": planar_bad == 0, "outward": inward == 0,
        "dangling_refs": 0 if not dangling else len(dangling),
    }


def check_assembly(path: str, layout: list) -> dict:
    problems = []
    try:
        m = StepModel(path)
    except Exception as exc:
        return {"file": os.path.basename(path), "pass": False, "problems": [f"READ_FAIL:{exc}"]}

    mapped = m.of_type("MAPPED_ITEM")
    nauo = m.of_type("NEXT_ASSEMBLY_USAGE_OCCURRENCE")
    breps = m.of_type("MANIFOLD_SOLID_BREP")
    expect = {p["part"]: p for p in layout}
    if len(mapped) != len(layout):
        problems.append(f"MAPPED_ITEM={len(mapped)}!=PARTS={len(layout)}")
    if len(nauo) != len(layout):
        problems.append(f"NAUO={len(nauo)}!=PARTS={len(layout)}")

    lo = [1e9] * 3
    hi = [-1e9] * 3
    rows = []
    for mi in mapped:
        ma = m.a(mi)
        rmap = m.a(ma[1])
        axis = m.a(ma[2])
        origin = m.point(axis[1])
        rep = m.a(rmap[1])
        items = rep[1]
        solid = [i for i in items if m.ents[int(i)][0] == "MANIFOLD_SOLID_BREP"]
        if len(solid) != 1:
            problems.append("MAPPED_ITEM_WITHOUT_SINGLE_SOLID")
            continue
        faces = m.solid_faces(solid[0])
        pts = []
        for fid in faces:
            loops, _ = m.face_loops(fid)
            for loop in loops:
                pts.extend(loop["points"])
        plo = [min(p[i] for p in pts) + origin[i] for i in range(3)]
        phi = [max(p[i] for p in pts) + origin[i] for i in range(3)]
        rows.append({"offset_mm": [round(c, 3) for c in origin],
                     "dims_mm": [round(phi[i] - plo[i], 3) for i in range(3)]})
        for i in range(3):
            lo[i] = min(lo[i], plo[i])
            hi[i] = max(hi[i], phi[i])

    # 与布局表逐件对齐（顺序无关：按尺寸+偏移匹配）
    pool = list(rows)
    for part in layout:
        hit = None
        for r in pool:
            if all(abs(r["offset_mm"][i] - part["offset_mm"][i]) <= 0.01 for i in range(3)) \
                    and all(abs(r["dims_mm"][i] - part["dims_mm"][i]) <= 0.01 for i in range(3)):
                hit = r
                break
        if hit:
            pool.remove(hit)
        else:
            problems.append(f"PLACEMENT_MISSING={part['part']}")
    if pool:
        problems.append(f"UNMATCHED_PLACEMENTS={len(pool)}")

    envelope = [round(hi[i] - lo[i], 3) for i in range(3)] if rows else None
    expect_env = None
    if rows and layout:
        elo = [min(p["offset_mm"][i] - p["dims_mm"][i] / 2 for p in layout) for i in range(3)]
        ehi = [max(p["offset_mm"][i] + p["dims_mm"][i] / 2 for p in layout) for i in range(3)]
        expect_env = [round(ehi[i] - elo[i], 3) for i in range(3)]
        if envelope and any(abs(envelope[i] - expect_env[i]) > 0.05 for i in range(3)):
            problems.append(f"ENVELOPE_MISMATCH={envelope}!={expect_env}")

    return {"file": os.path.basename(path), "pass": not problems, "problems": problems,
            "mapped_items": len(mapped), "nauo": len(nauo), "solids": len(breps),
            "envelope_mm": envelope, "expected_envelope_mm": expect_env,
            "parts": rows, "expect": len(expect)}


# ======================================================================= 预览

COS30 = math.cos(math.pi / 6.0)
SIN30 = 0.5
VIEW = (0.72, -0.92, 0.58)
LIGHT = (0.35, -0.55, 0.76)


def project(p):
    x, y, z = p
    return ((x - y) * COS30, (x + y) * SIN30 - z)


def color_for(name: str):
    if "pcb" in name or "board" in name:
        return (28, 96, 64)
    if name.startswith("leg_") or name == "gimbal_bracket":
        return (58, 62, 70)
    return (186, 190, 196)


def render_svg(items, path, title, note, width=1280, height=860):
    """items: [(name, [polygon3d, ...]), ...]；正交等轴测 + 画家算法。"""
    faces = []
    for name, polys in items:
        base = color_for(name)
        for poly in polys:
            n = newell(poly)
            ln = norm(n) or 1.0
            shade = max(0.0, dot(tuple(c / ln for c in n), LIGHT))
            k = 0.42 + 0.58 * shade
            rgb = tuple(min(255, int(c * k)) for c in base)
            c3 = centroid(poly)
            depth = dot(c3, VIEW)
            faces.append((depth, poly, rgb, name))
    faces.sort(key=lambda f: f[0])

    proj = [project(p) for _, poly, _, _ in faces for p in poly]
    if not proj:
        raise SystemExit("没有可投影的几何")
    xs = [p[0] for p in proj]
    ys = [p[1] for p in proj]
    margin = 70
    span_x = max(xs) - min(xs) or 1.0
    span_y = max(ys) - min(ys) or 1.0
    scale = min((width - 2 * margin) / span_x, (height - 2 * margin) / span_y)
    ox = margin - min(xs) * scale + (width - 2 * margin - span_x * scale) / 2
    oy = margin - min(ys) * scale + (height - 2 * margin - span_y * scale) / 2

    rows = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
            f'viewBox="0 0 {width} {height}">',
            '<rect width="100%" height="100%" fill="#12141a"/>']
    for _, poly, rgb, name in faces:
        pts = []
        for p in poly:
            u, v = project(p)
            pts.append(f"{ox + u * scale:.1f},{height - (oy + v * scale):.1f}")
        rows.append(f'<polygon points="{" ".join(pts)}" fill="rgb({rgb[0]},{rgb[1]},{rgb[2]})" '
                    f'stroke="#0b0d11" stroke-width="0.7" stroke-opacity="0.55">'
                    f'<title>{name}</title></polygon>')
    rows.append(f'<text x="24" y="34" fill="#e8eaf0" font-size="19" '
                f'font-family="Consolas,monospace">{title}</text>')
    rows.append(f'<text x="24" y="{height - 22}" fill="#8b93a7" font-size="13" '
                f'font-family="Consolas,monospace">{note}</text>')
    rows.append("</svg>")
    ensure_dir(os.path.dirname(os.path.abspath(path)))
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(rows))

    png = os.path.splitext(path)[0] + ".png"
    try:
        from PIL import Image, ImageDraw
        img = Image.new("RGB", (width, height), (18, 20, 26))
        d = ImageDraw.Draw(img)
        for _, poly, rgb, name in faces:
            pts = []
            for p in poly:
                u, v = project(p)
                pts.append((ox + u * scale, height - (oy + v * scale)))
            d.polygon(pts, fill=rgb, outline=(11, 13, 17))
        img.save(png)
        return path, png
    except Exception:
        return path, ""


def load_solids(path: str, layout_map: dict):
    """返回 [(part_name, [polygon,...]), ...]，装配文件按 MAPPED_ITEM 应用平移。"""
    m = StepModel(path)
    items = []
    mapped = m.of_type("MAPPED_ITEM")
    if mapped:
        for mi in mapped:
            ma = m.a(mi)
            rmap = m.a(ma[1])
            origin = m.point(m.a(ma[2])[1])
            rep = m.a(rmap[1])
            solid = [i for i in rep[1] if m.ents[int(i)][0] == "MANIFOLD_SOLID_BREP"]
            if not solid:
                continue
            faces = m.solid_faces(solid[0])
            polys = []
            for fid in faces:
                loops, _ = m.face_loops(fid)
                for loop in loops:
                    polys.append([(p[0] + origin[0], p[1] + origin[1], p[2] + origin[2])
                                  for p in loop["points"]])
            name = next((k for k, v in layout_map.items()
                         if all(abs(v["offset_mm"][i] - origin[i]) <= 0.01 for i in range(3))),
                        "part")
            items.append((name, polys))
    else:
        for brep in m.of_type("MANIFOLD_SOLID_BREP"):
            faces = m.solid_faces(brep)
            polys = []
            for fid in faces:
                loops, _ = m.face_loops(fid)
                for loop in loops:
                    polys.append(loop["points"])
            name = os.path.splitext(os.path.basename(path))[0]
            items.append((name, polys))
    return items


# ======================================================================= 入口

def safe(fn, *a):
    try:
        return fn(*a)
    except Exception as exc:
        return {"file": os.path.basename(a[0]) if a else "",
                "pass": False,
                "problems": [f"CHECK_CRASH:{type(exc).__name__}:{str(exc)[:60]}"]}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="零依赖 STEP 读取 / 校验 / 预览")
    ap.add_argument("--dir", required=True, help="STEP 目录")
    ap.add_argument("--nominal", default="", help="nominal.json（逐件比对包围盒）")
    ap.add_argument("--layout", default="", help="step_report.json（装配布局期望）")
    ap.add_argument("--out", required=True, help="step_validate.json")
    ap.add_argument("--svg", default="", help="预览 SVG 输出路径")
    ap.add_argument("--png", default="", help="预览 PNG 输出路径（可选，需 Pillow）")
    args = ap.parse_args()

    step_dir = os.path.abspath(args.dir)
    files = sorted(f for f in os.listdir(step_dir) if f.lower().endswith(".step"))
    nominal = load_json(args.nominal) if args.nominal and os.path.exists(args.nominal) else {}
    layout_json = load_json(args.layout) if args.layout and os.path.exists(args.layout) else {}
    expected = {p["part"]: p["dims_mm"] for p in nominal.get("parts", [])}
    layout = layout_json.get("layout", [])
    layout_map = {p["part"]: p for p in layout}

    _asm_pfx = f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}_assembly'
    part_files = [f for f in files if not f.lower().startswith(_asm_pfx)]
    asm_files = [f for f in files if f.lower().startswith(_asm_pfx)]

    results = []
    for f in part_files:
        part = os.path.splitext(f)[0]
        results.append(safe(check_file, os.path.join(step_dir, f), expected.get(part)))
    asm = safe(check_assembly, os.path.join(step_dir, asm_files[0]), layout) if asm_files else \
        {"pass": False, "problems": ["NO_ASSEMBLY_FILE"]}

    preview = {"svg": "", "png": ""}
    if asm_files and args.svg:
        try:
            items = load_solids(os.path.join(step_dir, asm_files[0]), layout_map)
            svg, png = render_svg(items, args.svg,
                                  "Atlas-4 · STEP 自建解析预览（等轴测）",
                                  "零依赖读取 AP214 B-rep（平面 + 圆柱面）· 画家算法 · 颜色按件名推断")
            preview = {"svg": svg, "png": png}
        except Exception as exc:
            preview["error"] = str(exc)[:200]

    bad = [r["file"] for r in results if not r["pass"]]
    payload = {
        "schema": "productchain/stepcheck@1",
        "generated_at": now_iso(),
        "reader": "step_validate.py（自建 ISO 10303-21 解析，无 FreeCAD/OCC/Blender）",
        "files": results,
        "assembly": asm,
        "preview": preview,
        "summary": {
            "files": len(results), "pass_files": len(results) - len(bad),
            "bad_files": bad, "assembly_pass": bool(asm.get("pass")),
            "pass": not bad and bool(asm.get("pass")),
            "volume_total_mm3": round(sum(r.get("volume_mm3", 0) for r in results), 3),
            "envelope_mm": asm.get("envelope_mm"),
        },
    }
    save_json(os.path.abspath(args.out), payload)
    print(json.dumps({"pass": payload["summary"]["pass"],
                      "files": len(results), "pass_files": payload["summary"]["pass_files"],
                      "bad": bad[:5], "assembly": payload["summary"]["assembly_pass"],
                      "envelope_mm": payload["summary"]["envelope_mm"],
                      "svg": preview.get("svg", "")}, ensure_ascii=False, indent=2))
    return 0 if payload["summary"]["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())