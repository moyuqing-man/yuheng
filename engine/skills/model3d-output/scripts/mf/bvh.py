"""光线求交：KD-tree 候选三角形 + 精确 Möller–Trumbore（纯 numpy/scipy）。

做法：对三角形重心建 cKDTree，按 k 近邻取候选（半径 = 射线长度 + 三角形半径，
保证不漏命中），再向量化精确求交，最后取每束光线最近命中。
相比层次 BVH，实现更短、结果可复现，适合烘焙这种大量短射线场景。
"""

from __future__ import annotations

import numpy as np
from scipy.spatial import cKDTree


class BVH:
    def __init__(self, verts: np.ndarray, faces: np.ndarray, max_leaf: int = 4, neighbors: int = 128):
        self.verts = np.asarray(verts, dtype=np.float64)
        self.faces = np.asarray(faces, dtype=np.int64)
        p0 = self.verts[self.faces[:, 0]]
        p1 = self.verts[self.faces[:, 1]]
        p2 = self.verts[self.faces[:, 2]]
        self.tri_verts = np.stack([p0, p1, p2], axis=1)
        self.centroid = (p0 + p1 + p2) / 3.0
        r = np.max(
            np.linalg.norm(self.tri_verts - self.centroid[:, None, :], axis=2), axis=1
        )
        self.tri_radius = float(r.max()) if len(r) else 0.0
        self.tree = cKDTree(self.centroid) if len(self.centroid) else None
        self.neighbors = int(neighbors)

    # ------------------------------------------------------------ 求交

    def cast(self, origins: np.ndarray, dirs: np.ndarray, max_dist: float = np.inf, chunk: int = 20000):
        origins = np.asarray(origins, dtype=np.float64)
        dirs = np.asarray(dirs, dtype=np.float64)
        n = len(origins)
        hit = np.zeros(n, dtype=bool)
        t_out = np.full(n, np.inf)
        tri_out = np.full(n, -1, dtype=np.int64)
        bary_out = np.zeros((n, 3))
        if n == 0 or self.tree is None:
            return hit, t_out, tri_out, bary_out
        k = min(self.neighbors, len(self.centroid))
        for s in range(0, n, chunk):
            e = min(n, s + chunk)
            o = origins[s:e]
            d = dirs[s:e]
            dist, idx = self.tree.query(o, k=k)
            if k == 1:
                dist = dist[:, None]
                idx = idx[:, None]
            nr = e - s
            ray_ids = np.repeat(np.arange(nr), k)
            tri_ids = idx.reshape(-1)
            cand = dist.reshape(-1) <= (max_dist + self.tri_radius)
            ray_ids = ray_ids[cand]
            tri_ids = tri_ids[cand]
            if len(ray_ids) == 0:
                continue
            v = self.tri_verts[tri_ids]
            oo = o[ray_ids]
            dd = d[ray_ids]
            v0, v1, v2 = v[:, 0], v[:, 1], v[:, 2]
            e1 = v1 - v0
            e2 = v2 - v0
            pvec = np.cross(dd, e2)
            det = np.einsum("ij,ij->i", e1, pvec)
            ok = np.abs(det) > 1e-12
            if not ok.any():
                continue
            inv = np.zeros_like(det)
            inv[ok] = 1.0 / det[ok]
            tvec = oo - v0
            u = np.einsum("ij,ij->i", tvec, pvec) * inv
            q = np.cross(tvec, e1)
            vv = np.einsum("ij,ij->i", dd, q) * inv
            t = np.einsum("ij,ij->i", e2, q) * inv
            valid = ok & (u >= -1e-9) & (vv >= -1e-9) & (u + vv <= 1 + 1e-9) & (t > 1e-9) & (t < max_dist)
            if not valid.any():
                continue
            rr, tt, uu, vvv = ray_ids[valid], t[valid], u[valid], vv[valid]
            trii = tri_ids[valid]
            order = np.lexsort((tt, rr))
            rr, tt, uu, vvv, trii = rr[order], tt[order], uu[order], vvv[order], trii[order]
            first = np.ones(len(rr), dtype=bool)
            first[1:] = rr[1:] != rr[:-1]
            rr, tt, uu, vvv, trii = rr[first], tt[first], uu[first], vvv[first], trii[first]
            hit[s + rr] = True
            t_out[s + rr] = tt
            tri_out[s + rr] = trii
            bary_out[s + rr] = np.stack([1 - uu - vvv, uu, vvv], axis=1)
        return hit, t_out, tri_out, bary_out


def interpolate(attr: np.ndarray, tri: np.ndarray, faces: np.ndarray, bary: np.ndarray) -> np.ndarray:
    idx = faces[tri]
    return np.einsum("ij,ijk->ik", bary, attr[idx])