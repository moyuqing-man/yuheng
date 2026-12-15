"""布尔运算：默认自建 BSP-CSG（csg.js 算法同构），有 manifold3d 时自动升级为
保证流形的布尔内核（Apache-2.0，可选加速，不安装也能用）。

注意：布尔会破坏原 UV，结果需要重新 unwrap（pipeline 已自动处理）。
"""

from __future__ import annotations

import numpy as np

from . import mathutil as mu
from .mesh import Mesh

EPS = 1e-7


# ---------------------------------------------------------------- 可选后端


def _manifold_boolean(a: Mesh, b: Mesh, op: str) -> Mesh | None:
    try:
        import manifold3d  # 可选（Apache-2.0）
    except Exception:
        return None
    try:
        ma = manifold3d.Manifold(
            manifold3d.Mesh(
                vert_properties=np.asarray(a.verts, dtype=np.float32),
                tri_verts=np.asarray(a.faces, dtype=np.uint32),
            )
        )
        mb = manifold3d.Manifold(
            manifold3d.Mesh(
                vert_properties=np.asarray(b.verts, dtype=np.float32),
                tri_verts=np.asarray(b.faces, dtype=np.uint32),
            )
        )
        if op == "union":
            out = ma + mb
        elif op == "subtract":
            out = ma - mb
        else:
            out = ma ^ mb
        m = out.to_mesh()
        mesh = Mesh(
            np.asarray(m.vert_properties, dtype=np.float64)[:, :3],
            np.asarray(m.tri_verts, dtype=np.int64).reshape(-1, 3),
        )
        mesh.meta["primitive"] = f"boolean_{op}"
        mesh.meta["backend"] = "manifold3d"
        return mesh
    except Exception:
        return None


# ---------------------------------------------------------------- BSP


class _Plane:
    __slots__ = ("normal", "w")

    def __init__(self, normal, w):
        self.normal = np.asarray(normal, dtype=np.float64)
        self.w = float(w)

    @staticmethod
    def from_points(a, b, c):
        n = np.cross(b - a, c - a)
        ln = np.linalg.norm(n)
        if ln < EPS:
            return None
        n = n / ln
        return _Plane(n, float(np.dot(n, a)))


class _Poly:
    __slots__ = ("verts", "plane")

    def __init__(self, verts, plane=None):
        self.verts = [np.asarray(v, dtype=np.float64) for v in verts]
        if plane is None and len(self.verts) >= 3:
            plane = _Plane.from_points(self.verts[0], self.verts[1], self.verts[2])
        self.plane = plane

    def flipped(self):
        return _Poly(self.verts[::-1], _Plane(-self.plane.normal, -self.plane.w) if self.plane else None)


def _split_poly(poly: _Poly, plane: _Plane, coplanar_front, coplanar_back, front, back):
    if not poly.verts or poly.plane is None:
        return
    types = []
    for v in poly.verts:
        t = float(np.dot(plane.normal, v)) - plane.w
        types.append(0 if -EPS <= t <= EPS else (1 if t > 0 else 2))
    has_front = 1 in types
    has_back = 2 in types
    if not has_front and not has_back:
        (coplanar_front if float(np.dot(plane.normal, poly.plane.normal)) > 0 else coplanar_back).append(poly)
        return
    if not has_front:
        back.append(poly)
        return
    if not has_back:
        front.append(poly)
        return
    fv, bv = [], []
    n = len(poly.verts)
    for i in range(n):
        j = (i + 1) % n
        ti, tj = types[i], types[j]
        vi, vj = poly.verts[i], poly.verts[j]
        if ti != 2:
            fv.append(vi)
        if ti != 1:
            bv.append(vi)
        if (ti | tj) == 3:
            d = float(np.dot(plane.normal, vj - vi))
            if abs(d) > EPS:
                t = (plane.w - float(np.dot(plane.normal, vi))) / d
                v = vi + (vj - vi) * t
                fv.append(v)
                bv.append(v)
    if len(fv) >= 3:
        front.append(_Poly(fv, poly.plane))
    if len(bv) >= 3:
        back.append(_Poly(bv, poly.plane))


class _Node:
    __slots__ = ("plane", "front", "back", "polys")

    def __init__(self, polys: list[_Poly] | None = None):
        self.plane = None
        self.front = None
        self.back = None
        self.polys = []
        if polys:
            self.build(polys)

    def build(self, polys: list[_Poly]):
        if not polys:
            return
        if self.plane is None:
            for p in polys:
                if p.plane is not None:
                    self.plane = p.plane
                    break
        if self.plane is None:
            return
        front, back = [], []
        for p in polys:
            _split_poly(p, self.plane, self.polys, self.polys, front, back)
        if front:
            if self.front is None:
                self.front = _Node()
            self.front.build(front)
        if back:
            if self.back is None:
                self.back = _Node()
            self.back.build(back)

    def all_polys(self) -> list[_Poly]:
        out = list(self.polys)
        if self.front:
            out.extend(self.front.all_polys())
        if self.back:
            out.extend(self.back.all_polys())
        return out

    def invert(self):
        for p in self.polys:
            p.verts.reverse()
            p.plane = _Plane(-p.plane.normal, -p.plane.w)
        if self.plane:
            self.plane = _Plane(-self.plane.normal, -self.plane.w)
        if self.front:
            self.front.invert()
        if self.back:
            self.back.invert()
        self.front, self.back = self.back, self.front

    def clip_polys(self, polys: list[_Poly]) -> list[_Poly]:
        if self.plane is None:
            return polys
        front, back = [], []
        for p in polys:
            _split_poly(p, self.plane, front, back, front, back)
        out = self.front.clip_polys(front) if self.front else front
        if self.back:
            out.extend(self.back.clip_polys(back))
        return out

    def clip_to(self, other: "_Node"):
        self.polys = other.clip_polys(self.polys)
        if self.front:
            self.front.clip_to(other)
        if self.back:
            self.back.clip_to(other)


def _mesh_to_polys(mesh: Mesh) -> list[_Poly]:
    polys = []
    for tri in mesh.faces:
        p = _Poly(mesh.verts[tri])
        if p.plane is not None:
            polys.append(p)
    return polys


def _polys_to_mesh(polys: list[_Poly]) -> Mesh:
    verts: list[np.ndarray] = []
    faces: list[tuple[int, int, int]] = []
    uv: list[list[tuple[float, float]]] = []
    for p in polys:
        base = len(verts)
        verts.extend(p.verts)
        for k in range(1, len(p.verts) - 1):
            faces.append((base, base + k, base + k + 1))
            uv.append([(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)])
    if not verts:
        return Mesh(np.zeros((0, 3)), np.zeros((0, 3), int))
    out = Mesh(np.array(verts), np.array(faces), np.array(uv))
    return out.weld(1e-7).orient_components()


def boolean(a: Mesh, b: Mesh, op: str = "union") -> Mesh:
    if op not in ("union", "subtract", "intersect"):
        raise ValueError(f"不支持的布尔操作: {op}")
    fast = _manifold_boolean(a, b, op)
    if fast is not None:
        return fast
    na = _Node(_mesh_to_polys(a))
    nb = _Node(_mesh_to_polys(b))
    if op == "union":
        na.clip_to(nb)
        nb.clip_to(na)
        nb.invert()
        nb.clip_to(na)
        nb.invert()
        na.build(nb.all_polys())
        out = na
    elif op == "subtract":
        na.invert()
        na.clip_to(nb)
        nb.clip_to(na)
        nb.invert()
        nb.clip_to(na)
        nb.invert()
        na.build(nb.all_polys())
        na.invert()
        out = na
    else:
        na.invert()
        nb.clip_to(na)
        nb.invert()
        na.clip_to(nb)
        nb.clip_to(na)
        na.build(nb.all_polys())
        na.invert()
        out = na
    mesh = _polys_to_mesh(out.all_polys())
    mesh.meta["primitive"] = f"boolean_{op}"
    mesh.meta["backend"] = "meshforge.bsp"
    return mesh