"""网格几何体检（G2）：水密 / 流形 / 朝向 / 体积 / 壁厚 / 悬垂。

设计原则：全部判定都是确定性的，不依赖模型判断；任一指标缺失时返回 ok=False 而不是猜。
"""

from __future__ import annotations

import numpy as np


class GeometryError(RuntimeError):
    """几何无法完成体检（空网格、索引损坏等）。"""


def weld(verts, faces, tol=1e-6):
    """按容差合并重复顶点，消除 STL 逐面重复点。"""
    key = np.round(np.asarray(verts, dtype=np.float64) / tol).astype(np.int64)
    _, index, inverse = np.unique(key, axis=0, return_index=True, return_inverse=True)
    inverse = np.asarray(inverse).reshape(-1)
    return np.asarray(verts, dtype=np.float64)[index], inverse[faces]


def face_geometry(v, f):
    a, b, c = v[f[:, 0]], v[f[:, 1]], v[f[:, 2]]
    cross = np.cross(b - a, c - a)
    norm = np.linalg.norm(cross, axis=1)
    normals = np.zeros_like(cross)
    ok = norm > 1e-15
    normals[ok] = cross[ok] / norm[ok, None]
    return normals, 0.5 * norm


def signed_volume(v, f):
    a, b, c = v[f[:, 0]], v[f[:, 1]], v[f[:, 2]]
    return float(np.einsum("ij,ij->i", a, np.cross(b, c)).sum() / 6.0)


def _edge_tables(f, n_verts):
    und = np.sort(np.vstack([f[:, [0, 1]], f[:, [1, 2]], f[:, [2, 0]]]), axis=1)
    und_keys = und[:, 0].astype(np.int64) * n_verts + und[:, 1]
    _, und_counts = np.unique(und_keys, return_counts=True)

    directed = np.vstack([f[:, [0, 1]], f[:, [1, 2]], f[:, [2, 0]]])
    dir_keys = directed[:, 0].astype(np.int64) * n_verts + directed[:, 1]
    _, dir_counts = np.unique(dir_keys, return_counts=True)
    return und, und_counts, dir_counts


def _count_components(n_verts, edges):
    try:
        from scipy.sparse import coo_matrix
        from scipy.sparse.csgraph import connected_components

        graph = coo_matrix(
            (np.ones(len(edges)), (edges[:, 0], edges[:, 1])),
            shape=(n_verts, n_verts),
        )
        return int(connected_components(graph, directed=False)[0])
    except Exception:
        parent = np.arange(n_verts)

        def find(x):
            root = x
            while parent[root] != root:
                root = parent[root]
            while parent[x] != root:
                parent[x], x = root, parent[x]
            return root

        for a, b in edges:
            ra, rb = find(int(a)), find(int(b))
            if ra != rb:
                parent[rb] = ra
        return len({find(i) for i in range(n_verts)})


def _ray_min_t(origins, dirs, v0, v1, v2, t_min=1e-2, s_chunk=128, f_chunk=6000):
    """沿 dirs 方向求最近命中距离；纯 numpy 实现，用于无 trimesh 环境。"""
    out = np.empty(len(origins), dtype=np.float64)
    eps = 1e-12
    for s0 in range(0, len(origins), s_chunk):
        o = origins[s0 : s0 + s_chunk]
        d = dirs[s0 : s0 + s_chunk]
        best = np.full(len(o), np.inf)
        for f0 in range(0, len(v0), f_chunk):
            a, b, c = v0[f0 : f0 + f_chunk], v1[f0 : f0 + f_chunk], v2[f0 : f0 + f_chunk]
            e1, e2 = b - a, c - a
            h = np.cross(d[:, None, :], e2[None, :, :])
            det = np.einsum("sfj,fj->sf", h, e1)
            ok = np.abs(det) > eps
            inv = np.zeros_like(det)
            inv[ok] = 1.0 / det[ok]
            s = o[:, None, :] - a[None, :, :]
            u = np.einsum("sfj,sfj->sf", s, h) * inv
            q = np.cross(s, e1[None, :, :])
            vp = np.einsum("sfj,sj->sf", q, d) * inv
            t = np.einsum("sfj,fj->sf", q, e2) * inv
            hit = ok & (u >= -1e-9) & (vp >= -1e-9) & (u + vp <= 1 + 1e-9) & (t > t_min)
            best = np.minimum(best, np.where(hit, t, np.inf).min(axis=1))
        out[s0 : s0 + s_chunk] = best
    return out


def sample_wall_thickness(v, f, normals, areas, count=400, seed=0):
    """在面上按面积采样，沿内法向打射线，返回穿出距离样本（mm）。"""
    total = float(areas.sum())
    if total <= 0 or count <= 0:
        return np.empty(0)
    count = min(count, max(64, len(f) // 4))
    rng = np.random.default_rng(seed)
    idx = rng.choice(len(f), size=count, p=areas / total)
    r1 = np.sqrt(rng.random(count))
    r2 = rng.random(count)
    w0, w1, w2 = 1 - r1, r1 * (1 - r2), r1 * r2
    a, b, c = v[f[:, 0]], v[f[:, 1]], v[f[:, 2]]
    p = w0[:, None] * a[idx] + w1[:, None] * b[idx] + w2[:, None] * c[idx]
    n = normals[idx]
    origin = p - n * 1e-2
    t = _ray_min_t(origin, -n, a, b, c)
    return t[np.isfinite(t) & (t > 0)]


def analyze(verts, faces, samples=400, seed=0, weld_tol=1e-6, overhang_deg=45.0):
    """返回几何体检指标字典。"""
    v = np.asarray(verts, dtype=np.float64)
    f = np.asarray(faces, dtype=np.int64)
    if len(f) == 0:
        raise GeometryError("网格没有三角面")

    f = f[(f >= 0).all(axis=1)]
    v, f = weld(v, f, weld_tol)
    f = f[(f >= 0).all(axis=1) & (f < len(v)).all(axis=1)]
    if len(f) == 0:
        raise GeometryError("焊接后没有有效三角面")

    normals, areas = face_geometry(v, f)
    volume = signed_volume(v, f)
    if volume < 0:
        f = f[:, ::-1].copy()
        normals = -normals
        volume = -volume

    und_edges, und_counts, dir_counts = _edge_tables(f, len(v))
    watertight = bool(np.all(und_counts == 2))
    manifold = bool(np.all(und_counts <= 2))
    oriented = bool(np.all(dir_counts == 1))

    edge_len = np.linalg.norm(v[und_edges[:, 0]] - v[und_edges[:, 1]], axis=1)
    bbox = v.max(axis=0) - v.min(axis=0)

    thickness = sample_wall_thickness(v, f, normals, areas, count=samples, seed=seed)

    up = np.abs(normals[:, 2])
    overhang_limit = np.cos(np.radians(90.0 - overhang_deg))
    # 贴床首层不算悬垂：法向朝下的底面本来就该在打印平台上，不能当支撑需求
    zmin = float(v[:, 2].min())
    base_mask = (normals[:, 2] < -0.5) & (np.abs(v[f][:, :, 2] - zmin) < 1e-6).all(axis=1)
    overhang_mask = (normals[:, 2] < -max(overhang_limit, 1e-9)) & ~base_mask
    overhang_frac = float(areas[overhang_mask].sum() / areas.sum()) if areas.sum() > 0 else 0.0

    sorted_faces = np.sort(f, axis=1)
    _, unique_faces = np.unique(sorted_faces, axis=0, return_counts=True)

    metrics = {
        "faces": int(len(f)),
        "vertices": int(len(v)),
        "bbox_mm": [round(float(x), 4) for x in bbox],
        "volume_mm3": round(float(volume), 3),
        "area_mm2": round(float(areas.sum()), 3),
        "watertight": watertight,
        "manifold": manifold,
        "oriented": oriented,
        "shells": _count_components(len(v), und_edges),
        "degenerate_faces": int((areas < 1e-12).sum()),
        "duplicate_faces": int((unique_faces > 1).sum()),
        "min_edge_mm": round(float(edge_len.min()) if len(edge_len) else 0.0, 4),
        "min_face_area_mm2": round(float(areas.min()), 8) if len(areas) else 0.0,
        "thickness_samples": int(len(thickness)),
        "wall_min_mm": round(float(thickness.min()), 4) if len(thickness) else None,
        "wall_p01_mm": round(float(np.percentile(thickness, 1)), 4) if len(thickness) else None,
        "wall_p50_mm": round(float(np.percentile(thickness, 50)), 4) if len(thickness) else None,
        "overhang_area_frac": round(overhang_frac, 4),
        "base_area_mm2": round(float(areas[base_mask].sum()), 3),
        "build_direction": "+Z",
    }
    metrics["unit_suspect"] = bool(bbox.max() < 0.05 or bbox.max() > 10000)
    metrics["up_axis_faces"] = int(len(up))
    return metrics