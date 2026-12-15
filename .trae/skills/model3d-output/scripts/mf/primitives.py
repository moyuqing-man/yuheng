"""程序化图元库：全部由 numpy 生成封闭网格，带角点 UV。

坐标约定：右手系，+Y 朝上，+Z 朝向观察者（与 glTF 一致）。
每个图元的 UV 都在 0–1 内，多图元拼装时由 uv.py 统一打图集。
"""

from __future__ import annotations

import math

import numpy as np

from . import mathutil as mu
from .mesh import Mesh

# ---------------------------------------------------------------- 立方球方向


def cube_sphere_dirs(res: int = 8) -> np.ndarray:
    """返回覆盖单位球面的方向（立方体 6 面网格，逐面重复角点，便于焊接）。"""
    dirs = []
    lin = np.linspace(-1.0, 1.0, res + 1)
    u, v = np.meshgrid(lin, lin, indexing="xy")
    ones = np.ones_like(u)
    for axis, sign in ((0, 1), (0, -1), (1, 1), (1, -1), (2, 1), (2, -1)):
        if axis == 0:
            p = np.stack([sign * ones, u, v], axis=-1)
        elif axis == 1:
            p = np.stack([u, sign * ones, v], axis=-1)
        else:
            p = np.stack([u, v, sign * ones], axis=-1)
        dirs.append(p.reshape(-1, 3))
    return mu.normalize(np.vstack(dirs))


def _grid_faces(res: int) -> np.ndarray:
    """立方球每面的四边形拆分索引（相对面内网格）。"""
    faces = []
    stride = res + 1
    for i in range(res):
        for j in range(res):
            a = i * stride + j
            b = a + 1
            c = a + stride + 1
            d = a + stride
            faces.append((a, b, c))
            faces.append((a, c, d))
    return np.array(faces)


def _box_project_uv(verts: np.ndarray, faces: np.ndarray, size: np.ndarray) -> np.ndarray:
    """按面法线主轴做立方投影，返回 (M,3,2)。"""
    n = mu.triangle_normals(verts, faces)
    axis = np.argmax(np.abs(n), axis=1)
    s = np.maximum(np.asarray(size, dtype=np.float64), 1e-9)
    uv = np.zeros((len(faces), 3, 2))
    for ax in range(3):
        sel = axis == ax
        if not sel.any():
            continue
        iu, iv = [(1, 2), (0, 2), (0, 1)][ax]
        tri = verts[faces[sel]]
        uv[sel, :, 0] = tri[:, :, iu] / s[iu] + 0.5
        uv[sel, :, 1] = tri[:, :, iv] / s[iv] + 0.5
    return uv


# ---------------------------------------------------------------- 圆角盒


def rounded_box(size=(1, 1, 1), bevel: float = 0.06, res: int = 8) -> Mesh:
    """Minkowski 圆角盒：对立方球每个方向求 SDF=0 的交点，法线解析给出。

    这是"专业级"的外观细节来源：边缘有真实倒角，法线连续，可直接烘焙。
    """
    size = np.asarray(size, dtype=np.float64)
    h = size / 2.0
    b = float(np.clip(bevel, 0.0, float(h.min()) * 0.98))
    c = np.maximum(h - b, 0.0)
    dirs = cube_sphere_dirs(res)
    ad = np.abs(dirs)
    ad = np.where(ad < 1e-9, 1e-9, ad)
    tmax = float(((c + b) / ad).max()) * 1.05 + 1e-6
    lo = np.zeros(len(dirs))
    hi = np.full(len(dirs), tmax)
    for _ in range(48):
        mid = (lo + hi) / 2
        d = np.maximum(mid[:, None] * ad - c[None, :], 0.0)
        sdf = np.linalg.norm(d, axis=1) - b
        inside = sdf < 0
        lo = np.where(inside, mid, lo)
        hi = np.where(inside, hi, mid)
    t = (lo + hi) / 2
    verts = dirs * t[:, None]
    rel = np.maximum(np.abs(verts) - c[None, :], 0.0) * np.sign(verts)
    if b > 1e-9:
        normals = mu.normalize(rel)
    else:
        normals = mu.normalize(verts)
    faces = _grid_faces(res)
    faces = np.vstack([faces + i * (res + 1) ** 2 for i in range(6)])
    uv = _box_project_uv(verts, faces, size)
    mesh = Mesh(verts, faces, uv)
    mesh = mesh.weld(1e-9).orient_outward()
    mesh.meta["primitive"] = "rounded_box"
    mesh.meta["bevel"] = b
    mesh._normals = None
    return mesh


def plate(size=(1, 1, 0.05), bevel: float | None = None) -> Mesh:
    """薄板：圆角盒的薄版本。"""
    bevel = min(size[0], size[1]) * 0.08 if bevel is None else bevel
    bevel = min(bevel, size[2] * 0.49)
    return rounded_box(size, bevel=bevel, res=4)


# ---------------------------------------------------------------- 椭球 / 球


def ellipsoid(size=(1, 1, 1), res: int = 12) -> Mesh:
    size = np.asarray(size, dtype=np.float64)
    dirs = cube_sphere_dirs(res)
    verts = dirs * (size / 2.0)
    faces = np.vstack([_grid_faces(res) + i * (res + 1) ** 2 for i in range(6)])
    uv_v = _sphere_uv(verts, size)
    uv_v = np.zeros_like(verts[:, :2]) if uv_v is None else uv_v
    mesh = Mesh(verts, faces, uv_v[faces])
    mesh = mesh.weld(1e-9).orient_outward()
    mesh.meta["primitive"] = "ellipsoid"
    return mesh


def sphere(radius: float = 0.5, res: int = 12) -> Mesh:
    return ellipsoid((radius * 2,) * 3, res)


def _sphere_uv(verts: np.ndarray, size: np.ndarray) -> np.ndarray:
    """等距柱状投影。"""
    d = mu.normalize(verts / np.maximum(size / 2.0, 1e-9))
    u = np.arctan2(d[:, 1], d[:, 0]) / (2 * math.pi) + 0.5
    v = np.arcsin(np.clip(d[:, 2], -1, 1)) / np.pi + 0.5
    return None if len(verts) == 0 else np.stack([u, v], axis=1)


def _corner_uv_from_vertex(uv_v: np.ndarray, faces: np.ndarray) -> np.ndarray:
    return uv_v[faces]


# ---------------------------------------------------------------- 圆柱 / 圆锥 / 管


def cylinder(
    radius: float = 0.5,
    height: float = 1.0,
    segments: int = 32,
    caps: bool = True,
    inner_radius: float = 0.0,
    axis: str = "y",
) -> Mesh:
    """圆柱 / 圆管。inner_radius>0 时生成带内壁的管（法兰、护圈）。"""
    seg = max(4, int(segments))
    ang = np.linspace(0, 2 * math.pi, seg, endpoint=False)
    rings = [radius] if inner_radius <= 0 else [radius, max(inner_radius, 1e-6)]
    verts: list[np.ndarray] = []
    faces: list[tuple[int, int, int]] = []
    uv: list[list[tuple[float, float]]] = []

    hz = height / 2.0
    ring_ids = []
    for r in rings:
        ring = np.stack([r * np.cos(ang), np.full(seg, -hz), r * np.sin(ang)], axis=1)
        ring2 = np.stack([r * np.cos(ang), np.full(seg, hz), r * np.sin(ang)], axis=1)
        ring_ids.append((len(verts), len(verts) + seg))
        verts.extend(ring)
        verts.extend(ring2)

    def add_quad(a, b, c, d, u0, u1):
        faces.append((a, b, c))
        uv.append([(u0, 0.0), (u1, 0.0), (u1, 1.0)])
        faces.append((a, c, d))
        uv.append([(u0, 0.0), (u1, 1.0), (u0, 1.0)])

    for ri in range(len(rings)):
        b0, t0 = ring_ids[ri]
        for i in range(seg):
            j = (i + 1) % seg
            u0, u1 = i / seg, (i + 1) / seg
            if ri == 0:
                add_quad(b0 + i, b0 + j, t0 + j, t0 + i, u0, u1)
            else:
                add_quad(b0 + j, b0 + i, t0 + i, t0 + j, u0, u1)

    if caps:
        b0, t0 = ring_ids[0]
        cb = len(verts)
        verts.append([0, -hz, 0])
        ct = len(verts)
        verts.append([0, hz, 0])
        for i in range(seg):
            j = (i + 1) % seg
            faces.append((cb, b0 + j, b0 + i))
            uv.append([(0.5, 0.5), (0.5 + 0.5 * math.cos(ang[j]), 0.5 + 0.5 * math.sin(ang[j])),
                       (0.5 + 0.5 * math.cos(ang[i]), 0.5 + 0.5 * math.sin(ang[i]))])
            faces.append((ct, t0 + i, t0 + j))
            uv.append([(0.5, 0.5), (0.5 + 0.5 * math.cos(ang[i]), 0.5 + 0.5 * math.sin(ang[i])),
                       (0.5 + 0.5 * math.cos(ang[j]), 0.5 + 0.5 * math.sin(ang[j]))])
        if inner_radius > 0:
            ib, it = ring_ids[1]
            for i in range(seg):
                j = (i + 1) % seg
                faces.append((cb, ib + i, ib + j))
                uv.append([(0.5, 0.5), (0.5, 0.75), (0.5, 0.75)])
                faces.append((ct, it + j, it + i))
                uv.append([(0.5, 0.5), (0.5, 0.75), (0.5, 0.75)])

    mesh = Mesh(np.array(verts), np.array(faces), np.array(uv))
    mesh = mesh.weld(1e-9)
    mesh.meta["primitive"] = "cylinder"
    if axis == "z":
        mesh = mesh.rotated((1, 0, 0), 90)
    elif axis == "x":
        mesh = mesh.rotated((0, 0, 1), 90)
    return mesh


def tube(outer_radius: float, inner_radius: float, height: float, segments: int = 32) -> Mesh:
    return cylinder(outer_radius, height, segments, caps=True, inner_radius=inner_radius)


def cone(r_bottom: float = 0.5, r_top: float = 0.0, height: float = 1.0, segments: int = 32) -> Mesh:
    seg = max(4, int(segments))
    ang = np.linspace(0, 2 * math.pi, seg, endpoint=False)
    hz = height / 2.0
    verts: list[np.ndarray] = []
    faces: list[tuple[int, int, int]] = []
    uv: list[list[tuple[float, float]]] = []
    base_start = 0
    verts.extend(np.stack([r_bottom * np.cos(ang), np.full(seg, -hz), r_bottom * np.sin(ang)], axis=1))
    if r_top <= 1e-9:
        top_idx = len(verts)
        verts.append([0, hz, 0])
    else:
        top_start = len(verts)
        verts.extend(np.stack([r_top * np.cos(ang), np.full(seg, hz), r_top * np.sin(ang)], axis=1))
    cb = len(verts)
    verts.append([0, -hz, 0])
    ct = None
    if r_top > 1e-9:
        ct = len(verts)
        verts.append([0, hz, 0])

    for i in range(seg):
        j = (i + 1) % seg
        u0, u1 = i / seg, (i + 1) / seg
        if r_top <= 1e-9:
            faces.append((base_start + i, base_start + j, top_idx))
            uv.append([(u0, 0), (u1, 0), ((u0 + u1) / 2, 1)])
        else:
            faces.append((base_start + i, base_start + j, top_start + j))
            uv.append([(u0, 0), (u1, 0), (u1, 1)])
            faces.append((base_start + i, top_start + j, top_start + i))
            uv.append([(u0, 0), (u1, 1), (u0, 1)])
        faces.append((cb, base_start + j, base_start + i))
        uv.append([(0.5, 0.5), (u1, 0.5), (u0, 0.5)])
        if ct is not None:
            faces.append((ct, top_start + i, top_start + j))
            uv.append([(0.5, 0.5), (u0, 0.5), (u1, 0.5)])
    mesh = Mesh(np.array(verts), np.array(faces), np.array(uv)).weld(1e-9)
    mesh.meta["primitive"] = "cone"
    return mesh


# ---------------------------------------------------------------- 胶囊 / 圆环


def capsule(radius: float = 0.3, height: float = 1.0, segments: int = 24, rings: int = 6) -> Mesh:
    """胶囊：用旋转体构造（两段半圆 + 直壁），保证封闭且朝向一致。"""
    r = float(radius)
    hz = max(float(height) / 2.0 - r, 1e-6)
    prof: list[tuple[float, float]] = [(0.0, -hz - r)]
    n = max(3, int(rings))
    for a in np.linspace(-90.0, 0.0, n)[1:]:
        ar = math.radians(a)
        prof.append((r * math.cos(ar), -hz + r * math.sin(ar)))
    prof.append((r, hz))
    for a in np.linspace(0.0, 90.0, n)[1:]:
        ar = math.radians(a)
        prof.append((r * math.cos(ar), hz + r * math.sin(ar)))
    mesh = lathe(prof, segments=segments, cap=False).orient_components()
    mesh.meta["primitive"] = "capsule"
    return mesh


def torus(major: float = 0.5, minor: float = 0.12, seg_major: int = 32, seg_minor: int = 12) -> Mesh:
    u = np.linspace(0, 2 * math.pi, seg_major, endpoint=False)
    v = np.linspace(0, 2 * math.pi, seg_minor, endpoint=False)
    uu, vv = np.meshgrid(u, v, indexing="ij")
    x = (major + minor * np.cos(vv)) * np.cos(uu)
    y = minor * np.sin(vv)
    z = (major + minor * np.cos(vv)) * np.sin(uu)
    verts = np.stack([x, y, z], axis=-1).reshape(-1, 3)
    faces = []
    uv = []
    for i in range(seg_major):
        for j in range(seg_minor):
            a = i * seg_minor + j
            b = ((i + 1) % seg_major) * seg_minor + j
            c = ((i + 1) % seg_major) * seg_minor + (j + 1) % seg_minor
            d = i * seg_minor + (j + 1) % seg_minor
            u0, u1 = i / seg_major, (i + 1) / seg_major
            v0, v1 = j / seg_minor, (j + 1) / seg_minor
            faces.append((a, b, c))
            uv.append([(u0, v0), (u1, v0), (u1, v1)])
            faces.append((a, c, d))
            uv.append([(u0, v0), (u1, v1), (u0, v1)])
    mesh = Mesh(verts, np.array(faces), np.array(uv)).weld(1e-9)
    mesh.meta["primitive"] = "torus"
    return mesh


# ---------------------------------------------------------------- 旋转体


def lathe(profile: list[tuple[float, float]], segments: int = 32, cap: bool = True) -> Mesh:
    """profile: [(r, y)] 自下而上；r≈0 处自动收成极点。"""
    seg = max(4, int(segments))
    ang = np.linspace(0, 2 * math.pi, seg, endpoint=False)
    pts = [(max(0.0, float(r)), float(y)) for r, y in profile]
    verts: list[np.ndarray] = []
    faces: list[tuple[int, int, int]] = []
    uv: list[list[tuple[float, float]]] = []
    rings: list[tuple[int, bool]] = []
    ymin, ymax = min(p[1] for p in pts), max(p[1] for p in pts)
    span = max(ymax - ymin, 1e-9)
    for r, y in pts:
        if r <= 1e-9:
            idx = len(verts)
            verts.append([0, y, 0])
            rings.append((idx, True))
        else:
            idx = len(verts)
            verts.extend(np.stack([r * np.cos(ang), np.full(seg, y), r * np.sin(ang)], axis=1))
            rings.append((idx, False))

    for k in range(len(rings) - 1):
        a0, pole_a = rings[k]
        b0, pole_b = rings[k + 1]
        va = (pts[k][1] - ymin) / span
        vb = (pts[k + 1][1] - ymin) / span
        for i in range(seg):
            j = (i + 1) % seg
            u0, u1 = i / seg, (i + 1) / seg
            if pole_a and not pole_b:
                faces.append((a0, b0 + j, b0 + i))
                uv.append([((u0 + u1) / 2, va), (u1, vb), (u0, vb)])
            elif pole_b and not pole_a:
                faces.append((a0 + i, a0 + j, b0))
                uv.append([(u0, va), (u1, va), ((u0 + u1) / 2, vb)])
            elif not pole_a and not pole_b:
                faces.append((a0 + i, a0 + j, b0 + j))
                uv.append([(u0, va), (u1, va), (u1, vb)])
                faces.append((a0 + i, b0 + j, b0 + i))
                uv.append([(u0, va), (u1, vb), (u0, vb)])

    if cap:
        for k in (0, len(rings) - 1):
            idx, pole = rings[k]
            if pole:
                continue
            y = pts[k][1]
            c = len(verts)
            verts.append([0, y, 0])
            for i in range(seg):
                j = (i + 1) % seg
                u0, u1 = i / seg, (i + 1) / seg
                if k == 0:
                    faces.append((c, idx + j, idx + i))
                else:
                    faces.append((c, idx + i, idx + j))
                uv.append([(0.5, 0.5), (u0, 0.5), (u1, 0.5)])
    mesh = Mesh(np.array(verts), np.array(faces), np.array(uv)).weld(1e-9).orient_components()
    mesh.meta["primitive"] = "lathe"
    return mesh


# ---------------------------------------------------------------- 多边形挤出


def triangulate_polygon(points: np.ndarray) -> list[tuple[int, int, int]]:
    """耳切法三角化简单多边形（逆时针）。输入 (N,2)。"""
    pts = np.asarray(points, dtype=np.float64)
    area = 0.5 * np.sum(pts[:, 0] * np.roll(pts[:, 1], -1) - np.roll(pts[:, 0], -1) * pts[:, 1])
    idx = list(range(len(pts)))
    if area < 0:
        idx.reverse()
    out: list[tuple[int, int, int]] = []

    def cross(o, a, b):
        return (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])

    def inside(p, a, b, c):
        d1 = cross(a, b, p)
        d2 = cross(b, c, p)
        d3 = cross(c, a, p)
        return (d1 >= -1e-12) and (d2 >= -1e-12) and (d3 >= -1e-12)

    guard = 0
    while len(idx) > 3 and guard < 10000:
        guard += 1
        ear_found = False
        for k in range(len(idx)):
            i0, i1, i2 = idx[k - 1], idx[k], idx[(k + 1) % len(idx)]
            a, b, c = pts[i0], pts[i1], pts[i2]
            if cross(a, b, c) <= 1e-12:
                continue
            if any(inside(pts[m], a, b, c) for m in idx if m not in (i0, i1, i2)):
                continue
            out.append((i0, i1, i2))
            idx.pop(k)
            ear_found = True
            break
        if not ear_found:
            break
    if len(idx) == 3:
        out.append(tuple(idx))
    return out


def extrude(
    polygon: np.ndarray,
    height: float = 0.2,
    bevel: float = 0.0,
    plane: str = "xy",
) -> Mesh:
    """多边形沿 +Z 挤出（plane=xy 时），bevel>0 做单段倒角。"""
    poly = np.asarray(polygon, dtype=np.float64)[:, :2]
    lo, hi = poly.min(axis=0), poly.max(axis=0)
    center = (lo + hi) / 2
    poly = poly - center
    hz = height / 2.0
    b = float(np.clip(bevel, 0, min(height / 2 * 0.9, (hi - lo).min() * 0.3)))
    tris = triangulate_polygon(poly)
    if not tris:
        return rounded_box((hi[0] - lo[0], hi[1] - lo[1], height), bevel=0.02, res=3)

    # 内缩轮廓
    def inset(points: np.ndarray, d: float) -> np.ndarray:
        if d <= 1e-9:
            return points
        c = points.mean(axis=0)
        out = points.copy()
        for i in range(len(points)):
            p = points[i] - c
            n = np.linalg.norm(p)
            out[i] = points[i] - (p / max(n, 1e-9)) * d
        return out

    layers = (
        [(poly, -hz), (poly, hz)]
        if b <= 1e-9
        else [(inset(poly, b), -hz), (poly, -hz + b), (poly, hz - b), (inset(poly, b), hz)]
    )
    verts: list[np.ndarray] = []
    for pts, z in layers:
        verts.extend(np.stack([pts[:, 0], pts[:, 1], np.full(len(pts), z)], axis=1))
    n = len(poly)
    faces: list[tuple[int, int, int]] = []
    uv: list[list[tuple[float, float]]] = []

    def poly_uv(p: np.ndarray) -> tuple[float, float]:
        return ((p[0] - lo[0] + center[0]) / max(hi[0] - lo[0], 1e-9),
                (p[1] - lo[1] + center[1]) / max(hi[1] - lo[1], 1e-9))

    # 侧壁
    for L in range(len(layers) - 1):
        a0 = L * n
        b0 = (L + 1) * n
        for i in range(n):
            j = (i + 1) % n
            faces.append((a0 + i, a0 + j, b0 + j))
            uv.append([(i / n, 0), ((i + 1) / n, 0), ((i + 1) / n, 1)])
            faces.append((a0 + i, b0 + j, b0 + i))
            uv.append([(i / n, 0), ((i + 1) / n, 1), (i / n, 1)])
    # 上下面
    top_b = (len(layers) - 1) * n
    bot_b = 0
    for (i0, i1, i2) in tris:
        faces.append((top_b + i0, top_b + i1, top_b + i2))
        uv.append([poly_uv(layers[-1][0][i0]), poly_uv(layers[-1][0][i1]), poly_uv(layers[-1][0][i2])])
        faces.append((bot_b + i2, bot_b + i1, bot_b + i0))
        uv.append([poly_uv(layers[0][0][i2]), poly_uv(layers[0][0][i1]), poly_uv(layers[0][0][i0])])
    mesh = Mesh(np.array(verts), np.array(faces), np.array(uv)).weld(1e-9)
    mesh.meta["primitive"] = "extrude"
    if plane == "xz":
        mesh = mesh.rotated((1, 0, 0), -90)
    elif plane == "yz":
        mesh = mesh.rotated((0, 1, 0), 90)
    return mesh


def dome(polygon: np.ndarray, depth: float = 0.3, rings: int = 7, base: float = 0.02) -> Mesh:
    """沿多边形轮廓做"鼓包"：外圈 z=0，向中心平滑升起到 depth。

    用途：把原稿剪影变成有体积的浅浮雕/胸像面，而不是一块平板。
    轮廓按中心等比收缩成同心环，顶面用环带连接，底面封平，四周补侧壁。
    """
    poly = np.asarray(polygon, dtype=np.float64)[:, :2]
    if len(poly) < 4:
        return plate((float(np.ptp(poly[:, 0]) or 1.0), float(np.ptp(poly[:, 1]) or 1.0), depth))
    # 统一为逆时针
    area = 0.5 * float(np.sum(poly[:, 0] * np.roll(poly[:, 1], -1) - np.roll(poly[:, 0], -1) * poly[:, 1]))
    if area < 0:
        poly = poly[::-1]
    c = poly.mean(axis=0)
    n = len(poly)
    K = max(2, int(rings))
    lo, hi = poly.min(axis=0), poly.max(axis=0)
    span = np.maximum(hi - lo, 1e-9)

    def uv_of(p):
        return (float((p[0] - lo[0]) / span[0]), float((p[1] - lo[1]) / span[1]))

    verts: list[list[float]] = []
    face_uv: list[list[tuple[float, float]]] = []
    faces: list[tuple[int, int, int]] = []
    ring0 = []
    for k in range(K):
        s = 1.0 - k / K
        pts = c + (poly - c) * s
        z = depth * (math.sin(math.pi / 2 * (k / K)) ** 1.15)
        start = len(verts)
        for p in pts:
            verts.append([float(p[0]), float(p[1]), float(z)])
        ring0.append(start)
    center_i = len(verts)
    verts.append([float(c[0]), float(c[1]), float(depth)])
    # 顶面环带
    for k in range(K - 1):
        a0, b0 = ring0[k], ring0[k + 1]
        for i in range(n):
            j = (i + 1) % n
            faces.append((a0 + i, a0 + j, b0 + j))
            face_uv.append([uv_of(poly[i]), uv_of(poly[j]), uv_of(poly[j] * 0.85 + c * 0.15)])
            faces.append((a0 + i, b0 + j, b0 + i))
            face_uv.append([uv_of(poly[i]), uv_of(poly[j] * 0.85 + c * 0.15), uv_of(poly[i] * 0.85 + c * 0.15)])
    # 顶点扇面
    top = ring0[-1]
    for i in range(n):
        j = (i + 1) % n
        faces.append((top + i, top + j, center_i))
        face_uv.append([(0.5, 0.5), (0.5, 0.5), (0.5, 0.5)])
    # 底面（z=-base）
    back = len(verts)
    for p in poly:
        verts.append([float(p[0]), float(p[1]), -float(base)])
    tris = triangulate_polygon(poly - c)
    for (i0, i1, i2) in tris:
        faces.append((back + i2, back + i1, back + i0))
        face_uv.append([uv_of(poly[i2]), uv_of(poly[i1]), uv_of(poly[i0])])
    # 侧壁
    r0 = ring0[0]
    for i in range(n):
        j = (i + 1) % n
        faces.append((r0 + i, back + i, back + j))
        face_uv.append([(0, 0), (0, 1), (1, 1)])
        faces.append((r0 + i, back + j, r0 + j))
        face_uv.append([(0, 0), (1, 1), (1, 0)])
    mesh = Mesh(np.array(verts, dtype=np.float64), np.array(faces, dtype=np.int64),
                np.array(face_uv, dtype=np.float64)).weld(1e-9)
    mesh.meta["primitive"] = "dome"
    return mesh


# ---------------------------------------------------------------- 多截面放样（面过渡）


def loft(sections, cap_ends: bool = True) -> Mesh:
    """多截面放样：把 K 个等点数闭合截面环连成一张连续曲面（CAD 的 loft / 面过渡）。

    sections: list[np.ndarray]，每项 (N,3)，沿放样方向排列（本库统一沿 +Z），
              N 相同、点序与绕向一致。
    相邻两环之间用三角带连接；cap_ends=True 时首尾环封口成闭合实体。
    这是"多面做弧度"的底座：截面尺寸/位置随高度平滑变化，侧面即为连续弧面，
    不再用若干平面基元拼接近似。
    """
    secs = [np.asarray(s, dtype=np.float64).reshape(-1, 3) for s in sections]
    if len(secs) < 2:
        raise ValueError("loft 至少需要 2 个截面")
    N = len(secs[0])
    if any(len(s) != N for s in secs):
        raise ValueError("所有截面点数必须一致")
    K = len(secs)

    faces: list[tuple[int, int, int]] = []
    uvs: list[list[tuple[float, float]]] = []
    for k in range(K - 1):
        a0, b0 = k * N, (k + 1) * N
        v0, v1 = k / (K - 1), (k + 1) / (K - 1)
        for i in range(N):
            j = (i + 1) % N
            u0, u1 = i / N, (i + 1) / N
            faces.append((a0 + i, a0 + j, b0 + j))
            uvs.append([(u0, v0), (u1, v0), (u1, v1)])
            faces.append((a0 + i, b0 + j, b0 + i))
            uvs.append([(u0, v0), (u1, v1), (u0, v1)])

    all_v = np.vstack(secs)
    if cap_ends:
        for k, flip in ((0, True), (K - 1, False)):
            base = k * N
            ring = all_v[base:base + N]
            ci = len(all_v)
            all_v = np.vstack([all_v, ring.mean(axis=0)])
            for i in range(N):
                j = (i + 1) % N
                if flip:
                    faces.append((ci, base + j, base + i))
                else:
                    faces.append((ci, base + i, base + j))
                uvs.append([(0.5, 0.5), (i / N, 0.0), ((i + 1) / N, 0.0)])

    mesh = Mesh(all_v, np.array(faces, dtype=np.int64), np.array(uvs, dtype=np.float64))
    mesh = mesh.weld(1e-9).orient_components()
    mesh.meta["primitive"] = "loft"
    return mesh


def loft_blend(polygon, height: float = 0.2, blend: float = 0.14, sections: int = 7,
               cap_ends: bool = True) -> Mesh:
    """弧面件补放样：对二维轮廓沿 +Z 生成多截面，平滑过渡成连续侧壁（面过渡）。

    截面按 s(t)=1-blend*(1-sin(pi t)) 缩放：上下端内缩、中部保持原轮廓，
    于是侧壁成为一条连续弧面；正投影轮廓仍等于原轮廓（前视剪影不变）。
    用于替代 constant-section 的 extrude —— 把"弧形过渡靠拼接"改为真实放样。
    """
    poly = np.asarray(polygon, dtype=np.float64)[:, :2]
    if len(poly) < 3:
        w = float(np.ptp(poly[:, 0])) if len(poly) else 1.0
        h = float(np.ptp(poly[:, 1])) if len(poly) else 1.0
        return rounded_box((w or 1.0, h or 1.0, height), bevel=min(w or 1.0, h or 1.0) * 0.1, res=8)
    lo, hi = poly.min(axis=0), poly.max(axis=0)
    c = (lo + hi) / 2.0
    poly = poly - c
    area = 0.5 * float(np.sum(poly[:, 0] * np.roll(poly[:, 1], -1) - np.roll(poly[:, 0], -1) * poly[:, 1]))
    if area < 0:
        poly = poly[::-1]
    K = max(3, int(sections))
    hz = float(height) / 2.0
    b = float(np.clip(blend, 0.0, 0.6))
    secs = []
    for k in range(K):
        t = k / (K - 1)
        z = -hz + float(height) * t
        s = 1.0 - b * (1.0 - math.sin(math.pi * t))
        pts = poly * s
        secs.append(np.column_stack([pts, np.full(len(pts), z)]))
    mesh = loft(secs, cap_ends=cap_ends)
    mesh.meta["primitive"] = "loft_blend"
    mesh.meta["blend"] = b
    mesh.meta["sections"] = K
    return mesh


def grid_relief(mask: np.ndarray, height_px: np.ndarray, step: int = 6, scale: float = 1.0,
                pad_x_px: int = 0, pad_y_px: int = 0,
                thickness: float | None = None) -> Mesh:
    """把一块区域掩码 + 高度场做成封闭浅浮雕网格（顶面 / 底平面 / 必要处侧壁）。

    mask/height_px 都是"该区域自己的 bbox 裁剪"；高度单位是像素，scale 换算到世界单位。
    只有相邻网格块不存在时才补侧壁，保证生成的是闭合实体（否则会出现开放边、流形率下降）。
    """
    m = np.asarray(mask).astype(bool)
    hp = np.asarray(height_px, dtype=np.float64)
    H, W = m.shape
    step = max(1, int(step))
    gh, gw = max(1, H // step), max(1, W // step)
    m_c = m[:gh * step, :gw * step].reshape(gh, step, gw, step).mean(axis=(1, 3)) >= 0.5
    h_c = np.where(m[:gh * step, :gw * step] > 0, hp[:gh * step, :gw * step], 0.0)
    h_block = h_c.reshape(gh, step, gw, step).mean(axis=(1, 3))
    h_c = np.where(m_c, h_block, 0.0)

    node_h = np.zeros((gh + 1, gw + 1))
    cnt = np.zeros((gh + 1, gw + 1))
    for di in (0, 1):
        for dj in (0, 1):
            node_h[di:di + gh, dj:dj + gw] += h_c
            cnt[di:di + gh, dj:dj + gw] += m_c
    node_h = np.where(cnt > 0, node_h / np.maximum(cnt, 1), 0.0)

    xmax = (gw * step - pad_x_px) * scale
    ymax = (gh * step - pad_y_px) * scale
    verts: list[list[float]] = []
    faces: list[tuple[int, int, int]] = []
    uvs: list[list[tuple[float, float]]] = []

    def uv(x, y):
        return (float(x / max(xmax, 1e-9)), float(y / max(ymax, 1e-9)))

    idx = np.full((gh, gw), -1, dtype=np.int64)
    for i in range(gh):
        for j in range(gw):
            if not m_c[i, j]:
                continue
            zs = [node_h[i, j] * scale, node_h[i, j + 1] * scale,
                  node_h[i + 1, j + 1] * scale, node_h[i + 1, j] * scale]
            xs = [(j * step - pad_x_px) * scale, ((j + 1) * step - pad_x_px) * scale,
                  ((j + 1) * step - pad_x_px) * scale, (j * step - pad_x_px) * scale]
            ys = [-i * step * scale + pad_y_px * scale, -i * step * scale + pad_y_px * scale,
                  -((i + 1) * step - pad_y_px) * scale, -((i + 1) * step - pad_y_px) * scale]
            base = len(verts)
            for k in range(4):
                verts.append([xs[k], ys[k], float(zs[k])])
            back_z = 0.0 if thickness is None else max(0.0, thickness)
            for k in range(4):
                verts.append([xs[k], ys[k], float(zs[k] - back_z) if thickness is not None else 0.0])
            idx[i, j] = base
            for tri in ((0, 3, 2), (0, 2, 1)):
                faces.append((base + tri[0], base + tri[1], base + tri[2]))
                uvs.append([uv(xs[t], ys[t]) for t in tri])
            for tri in ((4, 6, 7), (4, 5, 6)):
                faces.append((base + tri[0], base + tri[1], base + tri[2]))
                uvs.append([uv(xs[t - 4], ys[t - 4]) for t in tri])
            # 边界侧壁
            snaps = ((0, 1), (1, 2), (2, 3), (3, 0))
            for (a, b) in snaps:
                if a == 0:
                    ni, nj = i - 1, j
                elif a == 1:
                    ni, nj = i, j + 1
                elif a == 2:
                    ni, nj = i + 1, j
                else:
                    ni, nj = i, j - 1
                inside = 0 <= ni < gh and 0 <= nj < gw and bool(m_c[ni, nj])
                if inside:
                    continue
                ta, tb = base + a, base + b
                ba, bb = base + 4 + a, base + 4 + b
                faces.append((ta, ba, bb))
                uvs.append([uv(xs[a], ys[a]), uv(xs[a], ys[a]), uv(xs[b], ys[b])])
                faces.append((ta, bb, tb))
                uvs.append([uv(xs[a], ys[a]), uv(xs[b], ys[b]), uv(xs[b], ys[b])])
    if not faces:
        return plate((1e-4, 1e-4, 1e-4))
    mesh = Mesh(np.array(verts), np.array(faces, dtype=np.int64), np.array(uvs)).weld(1e-7)
    mesh.meta["primitive"] = "relief"
    return mesh


def polygon_from_bbox(w: float, h: float, taper: float = 0.0, round_ratio: float = 0.15, n: int = 24) -> np.ndarray:
    """由外接尺寸生成近似轮廓（带圆角，可选锥度），用于标注框 → 截面。"""
    r = min(w, h) * max(0.0, min(round_ratio, 0.49))
    pts = []
    corners = [
        (w / 2 - r, h / 2 - r, 0),
        (-(w / 2 - r), h / 2 - r, np.pi / 2),
        (-(w / 2 - r), -(h / 2 - r), np.pi),
        (w / 2 - r, -(h / 2 - r), 1.5 * np.pi),
    ]
    for cx, cy, a0 in corners:
        for k in range(max(2, n // 4)):
            a = a0 + (np.pi / 2) * k / max(1, n // 4 - 1)
            pts.append([cx + r * math.cos(a), cy + r * math.sin(a)])
    poly = np.array(pts)
    if taper > 0:
        poly[:, 1] *= 1.0 - taper
    return poly


# ---------------------------------------------------------------- 叶型 / 螺旋


def naca_thickness(x: np.ndarray, t: float = 0.12) -> np.ndarray:
    """NACA 四位数翼型厚度分布（权威公式，x∈[0,1]）。"""
    return 5 * t * (
        0.2969 * np.sqrt(np.clip(x, 1e-9, 1))
        - 0.1260 * x
        - 0.3516 * x**2
        + 0.2843 * x**3
        - 0.1015 * x**4
    )


def blade(
    length: float = 2.0,
    chord_root: float = 0.4,
    chord_tip: float = 0.18,
    thickness: float = 0.06,
    twist_deg: float = 28.0,
    sections: int = 9,
    chord_pts: int = 9,
) -> Mesh:
    """桨叶：沿 +X 展向的翼型放样，带弦长渐变与扭转。"""
    xs = np.linspace(0.0, 1.0, chord_pts)
    yt = naca_thickness(xs, 0.14)
    yt = yt / max(float(yt.max()), 1e-9) * 0.5  # 归一化为半厚度系数
    profile = np.concatenate(
        [np.stack([xs, yt], axis=1), np.stack([xs[::-1], -yt[::-1]], axis=1)]
    )
    m = len(profile)
    verts: list[np.ndarray] = []
    faces: list[tuple[int, int, int]] = []
    uv: list[list[tuple[float, float]]] = []
    for s_i in range(sections):
        s = s_i / (sections - 1)
        span = s * length
        chord = chord_root * (1 - s) + chord_tip * s
        tw = math.radians(twist_deg * (1 - s))
        th = thickness * (1 - 0.35 * s)
        sec = profile * np.array([chord, th])
        # 弦向沿 +Y，厚度沿 +Z，展向 +X，绕展向扭转
        y = sec[:, 0] - chord / 2
        z = sec[:, 1]
        yy = y * math.cos(tw) - z * math.sin(tw)
        zz = y * math.sin(tw) + z * math.cos(tw)
        verts.extend(np.stack([np.full(m, span), yy, zz], axis=1))
    for s_i in range(sections - 1):
        a0 = s_i * m
        b0 = (s_i + 1) * m
        for i in range(m):
            j = (i + 1) % m
            faces.append((a0 + i, a0 + j, b0 + j))
            uv.append([(i / m, s_i / (sections - 1)), ((i + 1) / m, s_i / (sections - 1)),
                       ((i + 1) / m, (s_i + 1) / (sections - 1))])
            faces.append((a0 + i, b0 + j, b0 + i))
            uv.append([(i / m, s_i / (sections - 1)), ((i + 1) / m, (s_i + 1) / (sections - 1)),
                       (i / m, (s_i + 1) / (sections - 1))])
    # 两端封口
    for s_i, flip in ((0, True), (sections - 1, False)):
        b0 = s_i * m
        c = len(verts)
        verts.append([s_i / (sections - 1) * length, 0, 0])
        for i in range(m):
            j = (i + 1) % m
            if flip:
                faces.append((c, b0 + j, b0 + i))
            else:
                faces.append((c, b0 + i, b0 + j))
            uv.append([(0.5, 0.5), (i / m, 0.0), ((i + 1) / m, 0.0)])
    mesh = Mesh(np.array(verts), np.array(faces), np.array(uv)).weld(1e-9).orient_components()
    mesh.meta["primitive"] = "blade"
    return mesh


def screw(radius: float = 0.08, length: float = 0.5, pitch: float = 0.12, head_radius: float = 0.16, head_height: float = 0.1) -> Mesh:
    """螺丝：光杆 + 螺旋螺纹 + 圆柱头（L3 零件常用）。"""
    shaft = cylinder(radius * 0.78, length, segments=16)
    shaft = shaft.rotated((1, 0, 0), -90).translated((0, 0, length / 2))
    thread = _helix(radius * 0.95, length * 0.92, pitch, 12)
    head = cylinder(head_radius, head_height, segments=24)
    head = head.rotated((1, 0, 0), -90).translated((0, 0, -head_height / 2))
    out = shaft.merge(thread).merge(head)
    out.meta["primitive"] = "screw"
    return out


def _helix(radius: float, length: float, pitch: float, tube_seg: int = 10) -> Mesh:
    turns = max(1.0, length / max(pitch, 1e-6))
    steps = int(max(24, turns * 24))
    t = np.linspace(0, turns * 2 * math.pi, steps)
    centers = np.stack([radius * np.cos(t), radius * np.sin(t), np.linspace(0, length, steps)], axis=1)
    tangent = mu.normalize(np.gradient(centers, axis=0))
    up = np.array([0.0, 0.0, 1.0])
    normals = mu.normalize(np.cross(tangent, up))
    binorm = mu.normalize(np.cross(tangent, normals))
    ang = np.linspace(0, 2 * math.pi, tube_seg, endpoint=False)
    verts = []
    for k in range(steps):
        ring = (
            centers[k]
            + pitch * 0.22 * np.cos(ang)[:, None] * normals[k]
            + pitch * 0.22 * np.sin(ang)[:, None] * binorm[k]
        )
        verts.extend(ring)
    faces, uv = [], []
    for k in range(steps - 1):
        a0, b0 = k * tube_seg, (k + 1) * tube_seg
        for i in range(tube_seg):
            j = (i + 1) % tube_seg
            faces.append((a0 + i, a0 + j, b0 + j))
            uv.append([(i / tube_seg, k / steps), ((i + 1) / tube_seg, k / steps),
                       ((i + 1) / tube_seg, (k + 1) / steps)])
            faces.append((a0 + i, b0 + j, b0 + i))
            uv.append([(i / tube_seg, k / steps), ((i + 1) / tube_seg, (k + 1) / steps),
                       (i / tube_seg, (k + 1) / steps)])
    for k, flip in ((0, True), (steps - 1, False)):
        c = len(verts)
        verts.append(centers[k])
        base = k * tube_seg
        for i in range(tube_seg):
            j = (i + 1) % tube_seg
            faces.append((c, base + j, base + i) if flip else (c, base + i, base + j))
            uv.append([(0.5, 0.5), (i / tube_seg, 0.0), ((i + 1) / tube_seg, 0.0)])
    return Mesh(np.array(verts), np.array(faces), np.array(uv)).orient_components()


PRIMITIVES = {
    "box": rounded_box,
    "rounded_box": rounded_box,
    "plate": plate,
    "ellipsoid": ellipsoid,
    "sphere": sphere,
    "cylinder": cylinder,
    "tube": tube,
    "cone": cone,
    "capsule": capsule,
    "torus": torus,
    "lathe": lathe,
    "extrude": extrude,
    "loft": loft,
    "loft_blend": loft_blend,
    "blade": blade,
    "screw": screw,
}