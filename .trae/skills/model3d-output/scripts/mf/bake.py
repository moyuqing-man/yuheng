"""贴图烘焙：法线 / 环境光遮蔽(AO) / 曲率 / 反照率 / ORM / 高度 / 厚度 / 位置。

方法遵循业界 high→low 烘焙流程（Blender/3ds Max 的 cage/ray distance 思路）：
- 用低模的 UV 空间光栅化得到每个纹素的表面点与切线框架；
- 沿法线做双向射线投射命中高模，取命中点法线转切线空间；
- 未命中的纹素回退低模法线 (0.5,0.5,1)，避免出现黑缝。
"""

from __future__ import annotations

import numpy as np

from . import mathutil as mu
from .bvh import BVH, interpolate
from .mesh import Mesh


# ---------------------------------------------------------------- UV 光栅化


def rasterize_uv(mesh: Mesh, size: int):
    """返回 (coverage, tri, bary)。tri/bary 仅对覆盖纹素有定义。"""
    tri = np.full((size, size), -1, dtype=np.int64)
    bary = np.zeros((size, size, 3))
    uv = mesh.uv * size
    for i in range(len(mesh.faces)):
        a, b, c = uv[i]
        minx = max(int(np.floor(min(a[0], b[0], c[0]))), 0)
        maxx = min(int(np.ceil(max(a[0], b[0], c[0]))), size - 1)
        miny = max(int(np.floor(min(a[1], b[1], c[1]))), 0)
        maxy = min(int(np.ceil(max(a[1], b[1], c[1]))), size - 1)
        if maxx < minx or maxy < miny:
            continue
        xs = np.arange(minx, maxx + 1) + 0.5
        ys = np.arange(miny, maxy + 1) + 0.5
        gx, gy = np.meshgrid(xs, ys, indexing="xy")
        p = np.stack([gx.ravel(), gy.ravel()], axis=1)
        v0 = b - a
        v1 = c - a
        v2 = p - a
        d00 = v0 @ v0
        d01 = v0 @ v1
        d11 = v1 @ v1
        den = d00 * d11 - d01 * d01
        if abs(den) < 1e-12:
            continue
        d20 = v2 @ v0
        d21 = v2 @ v1
        v = (d11 * d20 - d01 * d21) / den
        w = (d00 * d21 - d01 * d20) / den
        u = 1 - v - w
        inside = (u >= -1e-6) & (v >= -1e-6) & (w >= -1e-6)
        if not inside.any():
            continue
        px = p[inside]
        ix = np.clip(px[:, 0].astype(int), 0, size - 1)
        iy = np.clip(px[:, 1].astype(int), 0, size - 1)
        tri[iy, ix] = i
        bary[iy, ix] = np.stack([u[inside], v[inside], w[inside]], axis=1)
    coverage = tri >= 0
    return coverage, tri, bary


# ---------------------------------------------------------------- 曲率


def vertex_curvature(mesh: Mesh) -> np.ndarray:
    """角度亏损法估计平均曲率（每单位长度），用于边缘磨损/高光贴图。"""
    v, f = mesh.verts, mesh.faces
    n = len(v)
    angle_sum = np.zeros(n)
    area_sum = np.zeros(n)
    fn = mu.triangle_normals(v, f)
    areas = mu.face_areas(v, f)
    for k in range(3):
        i0 = f[:, k]
        i1 = f[:, (k + 1) % 3]
        i2 = f[:, (k + 2) % 3]
        e1 = mu.normalize(v[i1] - v[i0])
        e2 = mu.normalize(v[i2] - v[i0])
        cosang = np.clip(np.einsum("ij,ij->i", e1, e2), -1, 1)
        ang = np.arccos(cosang)
        np.add.at(angle_sum, i0, ang)
        np.add.at(area_sum, i0, areas / 3.0)
    deficit = 2 * np.pi - angle_sum
    # 边界顶点角度亏损≈π，不做惩罚
    curv = deficit / np.maximum(area_sum, 1e-9)
    curv = np.clip(curv, -1e4, 1e4)
    return curv


# ---------------------------------------------------------------- 主流程


def _hemisphere_dirs(n: int, seed: int = 7) -> np.ndarray:
    rng = np.random.default_rng(seed)
    u1 = rng.random(n)
    u2 = rng.random(n)
    r = np.sqrt(u1)
    theta = 2 * np.pi * u2
    x = r * np.cos(theta)
    y = r * np.sin(theta)
    z = np.sqrt(np.maximum(0.0, 1 - u1))
    return np.stack([x, y, z], axis=1)


def _tangent_frames(dirs: np.ndarray) -> np.ndarray:
    up = np.tile(np.array([0.0, 0.0, 1.0]), (len(dirs), 1))
    alt = np.tile(np.array([1.0, 0.0, 0.0]), (len(dirs), 1))
    up = np.where(np.abs(dirs[:, 2:3]) > 0.9, alt, up)
    t = mu.normalize(np.cross(up, dirs))
    b = np.cross(dirs, t)
    return t, b


def _dilate(img: np.ndarray, mask: np.ndarray, iterations: int = 4) -> np.ndarray:
    out = img.copy()
    m = mask.copy()
    for _ in range(iterations):
        if m.all():
            break
        pad_img = np.pad(out, ((1, 1), (1, 1), (0, 0)), mode="edge")
        pad_m = np.pad(m, 1, mode="constant", constant_values=False)
        acc = np.zeros_like(out)
        cnt = np.zeros(m.shape, dtype=np.float64)
        for dy in (0, 1, 2):
            for dx in (0, 1, 2):
                if dy == 1 and dx == 1:
                    continue
                nb = pad_img[dy : dy + out.shape[0], dx : dx + out.shape[1]]
                nbm = pad_m[dy : dy + out.shape[0], dx : dx + out.shape[1]]
                acc += nb * nbm[:, :, None]
                cnt += nbm
        newly = (~m) & (cnt > 0)
        out[newly] = acc[newly] / cnt[newly][:, None]
        m = m | newly
    return out


def bake(
    low: Mesh,
    high: Mesh | None = None,
    size: int = 512,
    maps=("normal", "ao", "curvature", "albedo", "orm", "height", "thickness"),
    samples: int = 12,
    ray_dist: float | None = None,
    ao_dist: float | None = None,
    materials: list[dict] | None = None,
    seed: int = 7,
) -> dict:
    """烘焙主入口。返回 {'maps': {name: (H,W,3|4)}, 'stats': {...}}。"""
    maps = tuple(maps)
    coverage, tri, bary = rasterize_uv(low, size)
    covered = int(coverage.sum())
    if covered == 0:
        raise RuntimeError("UV 覆盖为空：请先执行 unwrap")

    ys, xs = np.nonzero(coverage)
    t_idx = tri[ys, xs]
    b = bary[ys, xs]

    faces = low.faces[t_idx]
    P = np.einsum("ij,ijk->ik", b, low.verts[faces])
    Nv = low.normals
    N = mu.normalize(np.einsum("ij,ijk->ik", b, Nv[faces]))
    Tf, Bf = low.tangents()
    T = Tf[t_idx]
    B = Bf[t_idx]

    lo, hi = low.bounds()
    diag = float(np.linalg.norm(hi - lo)) or 1.0
    ray_dist = diag * 0.06 if ray_dist is None else float(ray_dist)
    ao_dist = diag * 0.35 if ao_dist is None else float(ao_dist)

    out: dict[str, np.ndarray] = {}
    stats: dict = {"size": size, "covered": covered, "coverage_ratio": round(covered / (size * size), 4)}

    hit = np.zeros(covered, dtype=bool)
    t_hit = np.full(covered, np.inf)
    n_high = N.copy()
    curv = np.zeros(covered)
    thickness = np.zeros(covered)
    positions = P.copy()

    if high is not None:
        bvh = BVH(high.verts, high.faces)
        # 双向投射：先外后内，取最近命中
        o1 = P + N * ray_dist
        hit1, t1, tri1, bary1 = bvh.cast(o1, -N, ray_dist * 2.0)
        o2 = P - N * ray_dist
        hit2, t2, tri2, bary2 = bvh.cast(o2, N, ray_dist * 2.0)
        d1 = np.where(hit1, ray_dist - t1, np.inf)
        d2 = np.where(hit2, ray_dist - t2, np.inf)
        use1 = d1 <= d2
        hit = np.where(use1, hit1, hit2)
        sel_tri = np.where(use1, tri1, tri2)
        sel_bary = np.where(use1[:, None], bary1, bary2)
        dist = np.where(use1, d1, d2)

        ok = hit & np.isfinite(dist)
        if ok.any():
            hn = mu.normalize(interpolate(high.normals, sel_tri[ok], high.faces, sel_bary[ok]))
            n_high[ok] = hn
            curv_all = vertex_curvature(high)
            curv[ok] = interpolate(curv_all[:, None], sel_tri[ok], high.faces, sel_bary[ok])[:, 0]
            hit_point = interpolate(high.verts, sel_tri[ok], high.faces, sel_bary[ok])
            positions[ok] = hit_point
            t_hit[ok] = dist[ok]
            # 厚度：从命中点向内打反向射线
            hit3, t3, _, _ = bvh.cast(hit_point - N[ok] * ray_dist * 0.02, -N[ok], ao_dist)
            thickness[ok] = np.where(hit3, t3, ao_dist)

    if "normal" in maps:
        ts = np.stack(
            [np.einsum("ij,ij->i", n_high, T), np.einsum("ij,ij->i", n_high, B), np.einsum("ij,ij->i", n_high, N)],
            axis=1,
        )
        ts = mu.normalize(ts)
        img = np.zeros((size, size, 3))
        img[..., 2] = 1.0
        img[ys, xs] = np.clip(ts * 0.5 + 0.5, 0, 1)
        out["normal"] = _dilate(img, coverage)

    if "height" in maps:
        h = np.clip(0.5 - t_hit / max(2 * ray_dist, 1e-9), 0, 1)
        h[~np.isfinite(t_hit)] = 0.5
        img = np.zeros((size, size, 3))
        img[ys, xs] = h[:, None]
        out["height"] = _dilate(img, coverage)

    if "position" in maps:
        lo2, hi2 = np.min(positions, axis=0), np.max(positions, axis=0)
        norm = (positions - lo2) / np.maximum(hi2 - lo2, 1e-9)
        img = np.zeros((size, size, 3))
        img[ys, xs] = norm
        out["position"] = _dilate(img, coverage)

    if "curvature" in maps:
        c = np.clip(curv / (np.percentile(np.abs(curv[np.abs(curv) > 0]), 90) + 1e-9) * 0.5 + 0.5, 0, 1)
        img = np.zeros((size, size, 3))
        img[ys, xs] = c[:, None]
        out["curvature"] = _dilate(img, coverage)

    if "thickness" in maps:
        th = np.clip(thickness / max(ao_dist, 1e-9), 0, 1)
        img = np.zeros((size, size, 3))
        img[ys, xs] = th[:, None]
        out["thickness"] = _dilate(img, coverage)

    mat_colors, mat_rough, mat_metal = _material_arrays(low, materials)
    tex_mat = low.fmat[t_idx] if len(low.fmat) else np.zeros(covered, dtype=np.int64)

    if "albedo" in maps:
        img = np.zeros((size, size, 3))
        col = mat_colors[tex_mat]
        if high is not None and hit.any():
            hcol = np.where(hit[:, None], col, col)
            col = hcol
        img[ys, xs] = np.clip(col, 0, 1)
        out["albedo"] = _dilate(img, coverage)

    ao = np.ones(covered)
    if "ao" in maps:
        ao = _bake_ao(positions, N, high, ao_dist, samples, seed) if high is not None else _self_ao(low, positions, N, ao_dist, samples, seed)
        img = np.zeros((size, size, 3))
        img[ys, xs] = ao[:, None]
        out["ao"] = _dilate(img, coverage)

    if "orm" in maps:
        img = np.zeros((size, size, 3))
        rough = mat_rough[tex_mat]
        metal = mat_metal[tex_mat]
        img[ys, xs] = np.stack([ao, np.clip(rough, 0, 1), np.clip(metal, 0, 1)], axis=1)
        out["orm"] = _dilate(img, coverage)

    img = np.zeros((size, size, 3))
    img[ys, xs] = mat_rough[tex_mat][:, None]
    out["roughness"] = _dilate(img, coverage)
    img = np.zeros((size, size, 3))
    img[ys, xs] = mat_metal[tex_mat][:, None]
    out["metallic"] = _dilate(img, coverage)

    hit_ratio = float(hit.mean()) if high is not None else 0.0
    stats.update(
        {
            "maps": sorted(out.keys()),
            "hit_ratio": round(hit_ratio, 4),
            "ray_dist": round(ray_dist, 5),
            "samples": samples,
            "mean_curvature": round(float(curv.mean()), 6),
            "texel_density": round(float(covered / max(1e-9, low.area())), 3),
        }
    )
    return {"maps": out, "stats": stats, "coverage": coverage, "tri": tri, "bary": bary}


def _material_arrays(mesh: Mesh, materials: list[dict] | None):
    nmat = int(mesh.fmat.max()) + 1 if len(mesh.fmat) else 1
    if not materials:
        materials = [{"base_color": "#B4B4B4", "roughness": 0.55, "metallic": 0.0} for _ in range(nmat)]
    colors = np.zeros((nmat, 3))
    rough = np.zeros(nmat)
    metal = np.zeros(nmat)
    for i in range(nmat):
        mt = materials[i] if i < len(materials) else materials[-1]
        colors[i] = mu.hex_to_linear_rgb(mt.get("base_color", "#B4B4B4"))
        rough[i] = float(mt.get("roughness", 0.55))
        metal[i] = float(mt.get("metallic", 0.0))
    return colors, rough, metal


def _bake_ao(points, normals, high: Mesh | None, dist: float, samples: int, seed: int) -> np.ndarray:
    if high is None:
        return np.ones(len(points))
    bvh = BVH(high.verts, high.faces)
    hemi = _hemisphere_dirs(max(4, int(samples)), seed)
    t, b = _tangent_frames(normals)
    result = np.zeros(len(points))
    for d in hemi:
        dirs = mu.normalize(normals * d[2] + t * d[0] + b * d[1])
        origin = points + normals * dist * 1e-3
        hit, _, _, _ = bvh.cast(origin, dirs, dist)
        result += (~hit).astype(np.float64)
    return result / len(hemi)


def _self_ao(low: Mesh, points, normals, dist: float, samples: int, seed: int) -> np.ndarray:
    """无高模时，用低模自身做 AO（自遮挡）。"""
    bvh = BVH(low.verts, low.faces)
    hemi = _hemisphere_dirs(max(4, int(samples)), seed)
    t, b = _tangent_frames(normals)
    result = np.zeros(len(points))
    for d in hemi:
        dirs = mu.normalize(normals * d[2] + t * d[0] + b * d[1])
        origin = points + normals * max(dist * 1e-3, 1e-6)
        hit, _, _, _ = bvh.cast(origin, dirs, dist * 0.6)
        result += (~hit).astype(np.float64)
    return result / len(hemi)


def uv_overlap_ratio(mesh: Mesh, size: int = 256) -> float:
    """UV 重叠率：被多于一个三角形写入的纹素占比（自检用）。

    统计前把每个三角形向重心收缩约 3 个纹素：相邻三角形共享边上的采样点
    会同时落入两个三角形，若不收缩会造成虚假重叠。
    """
    counts = np.zeros((size, size), dtype=np.int32)
    uv = mesh.uv * size
    shrink = max(1e-4, 3.0 / max(size, 1))
    for i in range(len(mesh.faces)):
        a, b, c = uv[i]
        cen = (a + b + c) / 3.0
        a = a + (cen - a) * shrink
        b = b + (cen - b) * shrink
        c = c + (cen - c) * shrink
        minx = max(int(np.floor(min(a[0], b[0], c[0]))), 0)
        maxx = min(int(np.ceil(max(a[0], b[0], c[0]))), size - 1)
        miny = max(int(np.floor(min(a[1], b[1], c[1]))), 0)
        maxy = min(int(np.ceil(max(a[1], b[1], c[1]))), size - 1)
        if maxx < minx or maxy < miny:
            continue
        xs = np.arange(minx, maxx + 1) + 0.5
        ys = np.arange(miny, maxy + 1) + 0.5
        gx, gy = np.meshgrid(xs, ys, indexing="xy")
        p = np.stack([gx.ravel(), gy.ravel()], axis=1)
        v0, v1 = b - a, c - a
        d00, d01, d11 = v0 @ v0, v0 @ v1, v1 @ v1
        den = d00 * d11 - d01 * d01
        if abs(den) < 1e-12:
            continue
        v2 = p - a
        d20, d21 = v2 @ v0, v2 @ v1
        v = (d11 * d20 - d01 * d21) / den
        w = (d00 * d21 - d01 * d20) / den
        u = 1 - v - w
        inside = (u >= 0) & (v >= 0) & (w >= 0)
        if not inside.any():
            continue
        px = p[inside]
        ix = np.clip(px[:, 0].astype(int), 0, size - 1)
        iy = np.clip(px[:, 1].astype(int), 0, size - 1)
        counts[iy, ix] += 1
    covered = counts > 0
    if not covered.any():
        return 1.0
    return float((counts > 1).sum() / covered.sum())