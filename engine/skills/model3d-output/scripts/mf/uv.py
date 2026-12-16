"""UV：解析投影、智能分岛、图集打包与质量评估。"""

from __future__ import annotations

import numpy as np

from . import mathutil as mu
from .mesh import Mesh


def transform_uv(mesh: Mesh, scale: tuple[float, float], offset: tuple[float, float]) -> Mesh:
    out = mesh.copy()
    out.uv = out.uv * np.asarray(scale, dtype=np.float64) + np.asarray(offset, dtype=np.float64)
    return out


def project_box(mesh: Mesh) -> Mesh:
    """按面法线主轴做立方投影（每面独立，天然产生 UV 切缝）。

    正/反面（+Z 与 -Z 等）会投到同一块区域，因此按"轴 + 朝向"分成 6 个类，
    每类加一个类偏移量，随后由 pack_islands 各自归一化打包 →
    不会出现"正面与背面 UV 重叠"。单独使用本函数时 UV 不在 0–1，请配合打包。
    """
    out = mesh.copy()
    n = mu.triangle_normals(out.verts, out.faces)
    axis = np.argmax(np.abs(n), axis=1)
    cls = axis * 2 + (n[np.arange(len(n)), axis] < 0).astype(np.int64)
    lo, hi = out.bounds()
    size = np.maximum(hi - lo, 1e-9)
    for i in range(len(out.faces)):
        ax = int(axis[i])
        iu, iv = [(1, 2), (0, 2), (0, 1)][ax]
        tri = out.verts[out.faces[i]]
        out.uv[i, :, 0] = (tri[:, iu] - lo[iu]) / size[iu]
        out.uv[i, :, 1] = (tri[:, iv] - lo[iv]) / size[iv]
        if n[i, ax] < 0:
            out.uv[i, :, 0] = 1.0 - out.uv[i, :, 0]
        out.uv[i, :, 0] += float(cls[i]) * 4.0
    return out


def project_cylindrical(mesh: Mesh, axis: int = 1) -> Mesh:
    out = mesh.copy()
    lo, hi = out.bounds()
    size = np.maximum(hi - lo, 1e-9)
    others = [a for a in range(3) if a != axis]
    h = size[axis]
    for i in range(len(out.faces)):
        tri = out.verts[out.faces[i]]
        ang = np.arctan2(tri[:, others[1]], tri[:, others[0]])
        out.uv[i, :, 0] = (ang / (2 * np.pi) + 0.5) % 1.0
        out.uv[i, :, 1] = (tri[:, axis] - lo[axis]) / h
    return out


def project_spherical(mesh: Mesh) -> Mesh:
    out = mesh.copy()
    c = out.center()
    lo, hi = out.bounds()
    size = np.maximum(hi - lo, 1e-9)
    for i in range(len(out.faces)):
        d = mu.normalize((out.verts[out.faces[i]] - c) / size)
        u = np.arctan2(d[:, 0], d[:, 2]) / (2 * np.pi) + 0.5
        v = np.arcsin(np.clip(d[:, 1], -1, 1)) / np.pi + 0.5
        out.uv[i, :, 0] = u
        out.uv[i, :, 1] = v
    return out


def _islands(faces: np.ndarray, verts: np.ndarray, uv: np.ndarray) -> list[np.ndarray]:
    """按 UV 连接性分岛。"""
    nv = len(verts)
    parent = np.arange(nv)

    def find(a):
        while parent[a] != a:
            parent[a] = parent[parent[a]]
            a = parent[a]
        return a

    def union(a, b):
        ra, rb = find(a), find(b)
        if ra != rb:
            parent[rb] = ra

    uv_key: dict[tuple, int] = {}
    corner_key = np.zeros((len(faces), 3), dtype=np.int64)
    for i in range(len(faces)):
        for k in range(3):
            key = (int(faces[i, k]), round(float(uv[i, k, 0]), 6), round(float(uv[i, k, 1]), 6))
            idx = uv_key.get(key)
            if idx is None:
                idx = len(uv_key)
                uv_key[key] = idx
            corner_key[i, k] = idx
    parent = np.arange(len(uv_key))
    for i in range(len(faces)):
        union(int(corner_key[i, 0]), int(corner_key[i, 1]))
        union(int(corner_key[i, 1]), int(corner_key[i, 2]))
    roots = {}
    groups: list[list[int]] = []
    for i in range(len(faces)):
        r = find(int(corner_key[i, 0]))
        if r not in roots:
            roots[r] = len(groups)
            groups.append([])
        groups[roots[r]].append(i)
    return [np.array(g) for g in groups]


def _shelf_pack(sizes: np.ndarray, scales: float, padding: float):
    """货架打包：返回每个岛的 (u,v) 与是否全部放下。"""
    usable = 1.0 - 2 * padding
    x = padding
    y = padding
    row_h = 0.0
    pos = np.zeros((len(sizes), 2))
    placed = 0
    for i, (w0, h0) in enumerate(sizes):
        w, h = float(w0) * scales, float(h0) * scales
        if w > usable or h > usable:
            break
        if x + w + padding > 1.0:
            x = padding
            y += row_h + padding
            row_h = 0.0
        if y + h + padding > 1.0:
            break
        pos[i] = (x, y)
        x += w + padding
        row_h = max(row_h, h)
        placed += 1
    return pos, placed


def pack_islands(mesh: Mesh, padding: float = 0.01) -> tuple[Mesh, dict]:
    """把已分好的 UV 岛按高度排序后货架打包进 0–1 图集。

    缩放系数由"面积预算 + 迭代回退"确定：先保证最大的岛放得下，
    再逐步缩小直到全部岛放置成功（旧实现按面积开方一步到位，会留下未放置岛 → UV 重叠）。
    """
    faces = _islands(mesh.faces, mesh.verts, mesh.uv)
    infos = []
    for fi in faces:
        uvs = mesh.uv[fi].reshape(-1, 2)
        lo, hi = uvs.min(axis=0), uvs.max(axis=0)
        size = np.maximum(hi - lo, 1e-6)
        infos.append((fi, lo, hi, size))
    infos.sort(key=lambda t: -float(t[3][1]))

    sizes = np.array([[float(t[3][0]), float(t[3][1])] for t in infos]) if infos else np.zeros((0, 2))
    usable = 1.0 - 2 * padding
    if len(sizes) == 0:
        return mesh.copy(), {"islands": 0, "placed": 0, "packing_scale": 1.0, "unplaced": 0}
    scale = usable / max(float(sizes.max()), 1e-9)
    total = float((sizes[:, 0] * sizes[:, 1]).sum())
    if total > 0:
        scale = min(scale, float(np.sqrt(usable * usable * 0.88 / total)))

    pos, placed = _shelf_pack(sizes, scale, padding)
    tries = 0
    while placed < len(sizes) and tries < 24:
        scale *= 0.85
        pos, placed = _shelf_pack(sizes, scale, padding)
        tries += 1

    out = mesh.copy()
    for i, (fi, lo, hi, size) in enumerate(infos):
        if i >= placed:
            break
        w, h = size * scale
        norm = (mesh.uv[fi] - lo) / np.maximum(size, 1e-9)
        out.uv[fi] = norm * np.array([w, h]) + pos[i]
    report = {
        "islands": len(faces),
        "placed": int(placed),
        "packing_scale": round(float(scale), 4),
        "unplaced": int(len(faces) - placed),
    }
    return out, report


def pack_multi(meshes: list[Mesh], padding: float = 0.004) -> dict:
    """把多个网格的全部 UV 岛一次性打包进同一张 0–1 图集（就地改写各网格 UV）。

    比"每件分一个 sqrt 网格 tile"利用率高得多：小件不再独占格子，
    大件也不会被格子限制尺寸。返回打包报告。
    """
    entries = []
    for k, m in enumerate(meshes):
        for fi in _islands(m.faces, m.verts, m.uv):
            uvs = m.uv[fi].reshape(-1, 2)
            lo, hi = uvs.min(axis=0), uvs.max(axis=0)
            size = np.maximum(hi - lo, 1e-6)
            entries.append((k, fi, lo, size))
    if not entries:
        return {"islands": 0, "placed": 0, "packing_scale": 1.0, "unplaced": 0}
    entries.sort(key=lambda t: -float(t[3][1]))
    sizes = np.array([[float(e[3][0]), float(e[3][1])] for e in entries])
    usable = 1.0 - 2 * padding
    scale = usable / max(float(sizes.max()), 1e-9)
    total = float((sizes[:, 0] * sizes[:, 1]).sum())
    if total > 0:
        scale = min(scale, float(np.sqrt(usable * usable * 0.95 / total)))
    pos, placed = _shelf_pack(sizes, scale, padding)
    tries = 0
    while placed < len(entries) and tries < 24:
        scale *= 0.85
        pos, placed = _shelf_pack(sizes, scale, padding)
        tries += 1
    for i, (k, fi, lo, size) in enumerate(entries):
        if i >= placed:
            break
        m = meshes[k]
        m.uv[fi] = (m.uv[fi] - lo) / size * (size * scale) + pos[i]
    return {
        "islands": len(entries),
        "placed": int(placed),
        "packing_scale": round(float(scale), 4),
        "unplaced": int(len(entries) - placed),
        "backend": "meshforge.pack_multi",
    }


def smart_unwrap(mesh: Mesh, padding: float = 0.01) -> tuple[Mesh, dict]:
    """智能 UV：按法线轴分组投影 → 分岛 → 打包。也可选 xatlas（若已安装）。"""
    try:
        import xatlas  # 可选加速后端（MIT）

        vmapping, indices, uvs = xatlas.parametrize(
            np.asarray(mesh.verts, dtype=np.float32), np.asarray(mesh.faces, dtype=np.uint32).ravel()
        )
        vmapping = np.asarray(vmapping, dtype=np.int64)
        new_faces = np.asarray(indices, dtype=np.int64).reshape(-1, 3)
        new_uv = np.asarray(uvs, dtype=np.float64)[vmapping]
        out = Mesh(mesh.verts[vmapping], new_faces, new_uv[new_faces], mesh.fmat, dict(mesh.meta))
        return out.weld(1e-9), {"backend": "xatlas", "islands": -1}
    except Exception:
        pass
    proj = project_box(mesh)
    packed, report = pack_islands(proj, padding=padding)
    report["backend"] = "meshforge.project_box"
    return packed, report


def uv_quality(mesh: Mesh) -> dict:
    """UV 拉伸与密度：统计每面 3D 面积 / UV 面积比值的离散度。"""
    p0 = mesh.verts[mesh.faces[:, 0]]
    p1 = mesh.verts[mesh.faces[:, 1]]
    p2 = mesh.verts[mesh.faces[:, 2]]
    area3d = 0.5 * np.linalg.norm(np.cross(p1 - p0, p2 - p0), axis=1)
    u0, u1, u2 = mesh.uv[:, 0], mesh.uv[:, 1], mesh.uv[:, 2]
    area_uv = 0.5 * np.abs(
        (u1[:, 0] - u0[:, 0]) * (u2[:, 1] - u0[:, 1])
        - (u2[:, 0] - u0[:, 0]) * (u1[:, 1] - u0[:, 1])
    )
    ok = (area_uv > 1e-12) & (area3d > 1e-12)
    if not ok.any():
        return {"faces": int(len(mesh.faces)), "ratio_cv": 1.0, "degenerate_uv": int((area_uv <= 1e-12).sum())}
    ratio = area3d[ok] / area_uv[ok]
    mean = float(ratio.mean())
    cv = float(ratio.std() / max(mean, 1e-9))
    lo, hi = mesh.uv.reshape(-1, 2).min(axis=0), mesh.uv.reshape(-1, 2).max(axis=0)
    return {
        "faces": int(len(mesh.faces)),
        "ratio_cv": round(cv, 4),
        "degenerate_uv": int((area_uv <= 1e-12).sum()),
        "uv_bounds": [round(float(lo[0]), 4), round(float(lo[1]), 4), round(float(hi[0]), 4), round(float(hi[1]), 4)],
        "outside_unit": int(((mesh.uv < -1e-6) | (mesh.uv > 1 + 1e-6)).any(axis=2).sum()),
    }