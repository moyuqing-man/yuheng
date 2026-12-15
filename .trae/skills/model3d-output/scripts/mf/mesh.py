"""网格数据结构与通用操作。

面片级漫反射材质索引 + 角点 UV（每面 3 个 uv），导出时按 (顶点, uv) 拆分。
"""

from __future__ import annotations

import numpy as np

from . import mathutil as mu


class Mesh:
    __slots__ = ("verts", "faces", "fmat", "uv", "_normals", "meta")

    def __init__(self, verts, faces, uv=None, fmat=None, meta: dict | None = None):
        self.verts = np.asarray(verts, dtype=np.float64).reshape(-1, 3)
        self.faces = np.asarray(faces, dtype=np.int64).reshape(-1, 3)
        if len(self.faces) and self.faces.max(initial=-1) >= len(self.verts):
            raise ValueError("面索引越界")
        nf = len(self.faces)
        self.uv = (
            np.asarray(uv, dtype=np.float64).reshape(nf, 3, 2)
            if uv is not None
            else np.zeros((nf, 3, 2), dtype=np.float64)
        )
        self.fmat = (
            np.asarray(fmat, dtype=np.int64).reshape(nf)
            if fmat is not None
            else np.zeros(nf, dtype=np.int64)
        )
        self.meta = dict(meta or {})
        self._normals = None

    # ------------------------------------------------------------ 基础属性

    def __len__(self) -> int:
        return len(self.faces)

    @property
    def normals(self) -> np.ndarray:
        if self._normals is None:
            self._normals = mu.vertex_normals(self.verts, self.faces)
        return self._normals

    def invalidate(self):
        self._normals = None

    def copy(self) -> "Mesh":
        m = Mesh(self.verts.copy(), self.faces.copy(), self.uv.copy(), self.fmat.copy(), dict(self.meta))
        m._normals = None if self._normals is None else self._normals.copy()
        return m

    def bounds(self):
        if len(self.verts) == 0:
            z = np.zeros(3)
            return z, z
        return mu.bounds(self.verts)

    def center(self) -> np.ndarray:
        lo, hi = self.bounds()
        return (lo + hi) / 2.0

    def size(self) -> np.ndarray:
        lo, hi = self.bounds()
        return hi - lo

    def area(self) -> float:
        return float(mu.face_areas(self.verts, self.faces).sum()) if len(self.faces) else 0.0

    def volume(self) -> float:
        return abs(mu.mesh_volume(self.verts, self.faces)) if len(self.faces) else 0.0

    # ------------------------------------------------------------ 变换

    def apply(self, m4: np.ndarray) -> "Mesh":
        """返回变换后的**新**网格（不修改自身，避免共享网格被就地改写）。"""
        out = self.copy()
        out.verts = mu.apply_matrix(out.verts, m4)
        if out._normals is not None:
            out._normals = mu.normalize(mu.transform_direction(out._normals, m4))
        out.meta["det_sign"] = float(np.sign(np.linalg.det(m4[:3, :3])))
        if out.meta["det_sign"] < 0:
            out.faces = out.faces[:, ::-1].copy()
            out.uv = out.uv[:, ::-1, :].copy()
            out.meta["det_sign"] = 1.0
        return out

    def translated(self, offset) -> "Mesh":
        out = self.copy()
        return out.apply(mu.make_transform(translate=offset))

    def scaled(self, factor, pivot=None) -> "Mesh":
        out = self.copy()
        if np.isscalar(factor):
            factor = (factor, factor, factor)
        if pivot is not None:
            out.verts = (out.verts - np.asarray(pivot)) * np.asarray(factor) + np.asarray(pivot)
            out.invalidate()
            return out
        return out.apply(mu.make_transform(scale=factor))

    def rotated(self, axis, angle_deg: float, pivot=None) -> "Mesh":
        out = self.copy()
        r = mu.rotation_axis_angle(axis, np.radians(angle_deg))
        if pivot is None:
            return out.apply(mu.make_transform(rotate=r))
        p = np.asarray(pivot, dtype=np.float64)
        out.verts = (out.verts - p) @ r.T + p
        out.invalidate()
        return out

    # ------------------------------------------------------------ 装配

    def merge(self, other: "Mesh", offset=(0, 0, 0), mat_offset: int = 0) -> "Mesh":
        base = len(self.verts)
        verts = np.vstack([self.verts, np.asarray(other.verts) + np.asarray(offset)])
        faces = np.vstack([self.faces, other.faces + base]) if len(other.faces) else self.faces
        uv = np.concatenate([self.uv, other.uv], axis=0) if len(other.faces) else self.uv
        fmat = (
            np.concatenate([self.fmat, other.fmat + mat_offset])
            if len(other.faces)
            else self.fmat
        )
        out = Mesh(verts, faces, uv, fmat, {**self.meta, **other.meta})
        return out

    @staticmethod
    def merge_all(meshes: list["Mesh"]) -> "Mesh":
        if not meshes:
            return Mesh(np.zeros((0, 3)), np.zeros((0, 3), int))
        out = meshes[0].copy()
        for m in meshes[1:]:
            out = out.merge(m)
        return out

    def weld(self, eps: float = 1e-6) -> "Mesh":
        """按位置焊接顶点（UV 保留角点值）。"""
        if len(self.verts) == 0:
            return self.copy()
        keys = np.round(self.verts / max(eps, 1e-12)).astype(np.int64)
        _, first, inverse = np.unique(keys, axis=0, return_index=True, return_inverse=True)
        inverse = inverse.reshape(-1)
        new_verts = self.verts[first]
        out = Mesh(new_verts, inverse[self.faces], self.uv.copy(), self.fmat.copy(), dict(self.meta))
        return out

    def flip(self) -> "Mesh":
        out = self.copy()
        out.faces = out.faces[:, ::-1].copy()
        out.uv = out.uv[:, ::-1, :].copy()
        out.invalidate()
        return out

    def orient_components(self) -> "Mesh":
        """按连通块用有符号体积判断朝向，负体积整体翻面。凹体也安全。"""
        n = len(self.verts)
        if n == 0 or len(self.faces) == 0:
            return self
        parent = np.arange(n)

        def find(a: int) -> int:
            while parent[a] != a:
                parent[a] = parent[parent[a]]
                a = parent[a]
            return a

        for tri in self.faces:
            r0 = find(int(tri[0]))
            for v in tri[1:]:
                r1 = find(int(v))
                if r0 != r1:
                    parent[r1] = r0
        roots = np.array([find(i) for i in range(n)], dtype=np.int64)
        face_root = roots[self.faces[:, 0]]
        vol = mu.mesh_volume(self.verts, self.faces)  # 全局仅作快速通道
        if abs(vol) < 1e-18:
            return self
        # 逐连通块判断
        p0 = self.verts[self.faces[:, 0]]
        p1 = self.verts[self.faces[:, 1]]
        p2 = self.verts[self.faces[:, 2]]
        tri_vol = np.einsum("ij,ij->i", p0, np.cross(p1, p2)) / 6.0
        for root in np.unique(face_root):
            sel = face_root == root
            if float(tri_vol[sel].sum()) < 0:
                idx = np.nonzero(sel)[0]
                self.faces[idx] = self.faces[idx][:, ::-1]
                self.uv[idx] = self.uv[idx][:, ::-1, :]
        self.invalidate()
        return self

    def orient_outward(self, center=None) -> "Mesh":
        """把朝内的三角面翻正（用于立方球等参数化曲面）。"""
        if len(self.faces) == 0:
            return self
        c = self.center() if center is None else np.asarray(center, dtype=np.float64)
        fn = mu.triangle_normals(self.verts, self.faces)
        fc = self.verts[self.faces].mean(axis=1)
        outward = np.einsum("ij,ij->i", fn, fc - c) >= 0
        bad = np.nonzero(~outward)[0]
        if len(bad):
            self.faces[bad] = self.faces[bad][:, ::-1]
            self.uv[bad] = self.uv[bad][:, ::-1, :]
            self.invalidate()
        return self

    # ------------------------------------------------------------ 拓扑统计

    def edge_report(self) -> dict:
        if len(self.faces) == 0:
            return {"edges": 0, "boundary": 0, "non_manifold": 0, "manifold_ratio": 0.0}
        e = np.vstack(
            [self.faces[:, [0, 1]], self.faces[:, [1, 2]], self.faces[:, [2, 0]]]
        )
        e = np.sort(e, axis=1)
        uniq, counts = np.unique(e, axis=0, return_counts=True)
        boundary = int((counts == 1).sum())
        nonman = int((counts > 2).sum())
        ratio = 1.0 - (boundary + nonman) / max(1, len(uniq))
        return {
            "edges": int(len(uniq)),
            "boundary": boundary,
            "non_manifold": nonman,
            "manifold_ratio": round(float(ratio), 4),
        }

    def degenerate_faces(self, eps: float = 1e-12) -> int:
        if len(self.faces) == 0:
            return 0
        return int((mu.face_areas(self.verts, self.faces) <= eps).sum())

    def stats(self) -> dict:
        lo, hi = self.bounds()
        rep = self.edge_report()
        return {
            "vertices": int(len(self.verts)),
            "triangles": int(len(self.faces)),
            "materials": int(self.fmat.max() + 1) if len(self.fmat) else 0,
            "bounds_min": [round(float(v), 4) for v in lo],
            "bounds_max": [round(float(v), 4) for v in hi],
            "size": [round(float(v), 4) for v in (hi - lo)],
            "surface_area": round(self.area(), 4),
            "volume": round(self.volume(), 4),
            **rep,
            "degenerate": self.degenerate_faces(),
        }

    # ------------------------------------------------------------ 细分 / 简化

    def subdivide(self) -> "Mesh":
        """1→4 线性细分（用于生成高模烘焙源）。"""
        v, f, uv = self.verts, self.faces, self.uv
        cache: dict[tuple[int, int], int] = {}
        new_verts = list(v)
        new_faces = []
        new_uv = []
        new_mat = []

        def mid(a: int, b: int, ua, ub) -> int:
            key = (a, b) if a < b else (b, a)
            if key not in cache:
                cache[key] = len(new_verts)
                new_verts.append((v[a] + v[b]) / 2.0)
            return cache[key]

        for i, tri in enumerate(f):
            a, b, c = tri
            ua, ub, uc = uv[i]
            ab = mid(a, b, ua, ub)
            bc = mid(b, c, ub, uc)
            ca = mid(c, a, uc, ua)
            quv = (ua + ub) / 2, (ub + uc) / 2, (uc + ua) / 2
            for t in (
                ((a, ab, ca), (ua, quv[0], quv[2])),
                ((ab, b, bc), (quv[0], ub, quv[1])),
                ((ca, bc, c), (quv[2], quv[1], uc)),
                ((ab, bc, ca), quv),
            ):
                new_faces.append(t[0])
                new_uv.append(t[1])
                new_mat.append(self.fmat[i])
        return Mesh(np.array(new_verts), np.array(new_faces), np.array(new_uv), np.array(new_mat), dict(self.meta))

    def decimate(self, cell: float) -> "Mesh":
        """顶点聚类简化：按 grid cell 合并顶点（保留材质与角点 UV）。"""
        if len(self.verts) == 0 or cell <= 0:
            return self.copy()
        keys = np.floor(self.verts / cell).astype(np.int64)
        _, inverse = np.unique(keys, axis=0, return_inverse=True)
        inverse = inverse.reshape(-1)
        n = int(inverse.max()) + 1
        acc = np.zeros((n, 3))
        cnt = np.zeros(n)
        np.add.at(acc, inverse, self.verts)
        np.add.at(cnt, inverse, 1)
        new_verts = acc / np.maximum(cnt, 1)[:, None]
        faces = inverse[self.faces]
        keep = (
            (faces[:, 0] != faces[:, 1])
            & (faces[:, 1] != faces[:, 2])
            & (faces[:, 2] != faces[:, 0])
        )
        out = Mesh(new_verts, faces[keep], self.uv[keep], self.fmat[keep], dict(self.meta))
        return out.weld(1e-9)

    # ------------------------------------------------------------ 切线

    def tangents(self) -> tuple[np.ndarray, np.ndarray]:
        """按面角点返回切线/副切线（M,3,3）。"""
        p0 = self.verts[self.faces[:, 0]]
        p1 = self.verts[self.faces[:, 1]]
        p2 = self.verts[self.faces[:, 2]]
        uv0, uv1, uv2 = self.uv[:, 0], self.uv[:, 1], self.uv[:, 2]
        e1, e2 = p1 - p0, p2 - p0
        d1, d2 = uv1 - uv0, uv2 - uv0
        det = d1[:, 0] * d2[:, 1] - d2[:, 0] * d1[:, 1]
        det = np.where(np.abs(det) < 1e-12, 1e-12, det)
        r = 1.0 / det
        t = (e1 * d2[:, 1:2] - e2 * d1[:, 1:2]) * r[:, None]
        b = (e2 * d1[:, 0:1] - e1 * d2[:, 0:1]) * r[:, None]
        n = mu.triangle_normals(self.verts, self.faces)
        t = mu.normalize(t - n * np.einsum("ij,ij->i", t, n)[:, None])
        b = mu.normalize(np.cross(n, t))
        return t, b

    def has_uv(self) -> bool:
        return bool(np.isfinite(self.uv).all() and np.abs(self.uv).max() > 1e-9)


def make_quad_mesh(quads_verts: list[np.ndarray]) -> Mesh:
    """辅助：由四边形列表构造网格（每个四边形 4 顶点）。"""
    verts: list[np.ndarray] = []
    faces: list[tuple[int, int, int]] = []
    uv: list[list[tuple[float, float]]] = []
    for q in quads_verts:
        q = np.asarray(q, dtype=np.float64)
        if len(q) != 4:
            continue
        base = len(verts)
        verts.extend(q)
        faces.append((base, base + 1, base + 2))
        faces.append((base, base + 2, base + 3))
        uv.append([(0, 0), (1, 0), (1, 1)])
        uv.append([(0, 0), (1, 1), (0, 1)])
    return Mesh(verts=np.array(verts), faces=np.array(faces), uv=np.array(uv))