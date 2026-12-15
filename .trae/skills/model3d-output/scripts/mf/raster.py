"""软件光栅化渲染：z-buffer、正交/透视、多视图、线框叠加、剪影提取。

用途：交付预览图 + 与原稿做剪影/部位对比自检。不依赖 OpenGL。
"""

from __future__ import annotations

import numpy as np
from PIL import Image, ImageDraw

from . import mathutil as mu
from .mesh import Mesh

VIEWS = {
    "front": (np.array([0.0, 0.0, -1.0]), np.array([0.0, 1.0, 0.0])),
    "back": (np.array([0.0, 0.0, 1.0]), np.array([0.0, 1.0, 0.0])),
    "left": (np.array([1.0, 0.0, 0.0]), np.array([0.0, 1.0, 0.0])),
    "right": (np.array([-1.0, 0.0, 0.0]), np.array([0.0, 1.0, 0.0])),
    "top": (np.array([0.0, -1.0, 0.0]), np.array([0.0, 0.0, -1.0])),
    "bottom": (np.array([0.0, 1.0, 0.0]), np.array([0.0, 0.0, 1.0])),
    "iso": (mu.normalize(np.array([-0.6, -0.55, -0.6])), np.array([0.0, 1.0, 0.0])),
    "hero": (mu.normalize(np.array([-0.45, -0.3, -0.85])), np.array([0.0, 1.0, 0.0])),
}


def _basis(forward: np.ndarray, up: np.ndarray):
    f = mu.normalize(forward)  # 相机朝向（从相机指向物体）
    # 屏幕右向 = cross(up, 相机后向)；直接用 cross(up, f) 会得到左右镜像的画面
    r = mu.normalize(np.cross(up, -f))
    u = np.cross(r, f)
    return r, u, f


def project(points: np.ndarray, view: str, center: np.ndarray, extent, width: int, height: int):
    forward, up = VIEWS.get(view, VIEWS["iso"])
    r, u, f = _basis(forward, up)
    ex, ey = (float(extent), float(extent)) if np.isscalar(extent) else (float(extent[0]), float(extent[1]))
    rel = points - center
    x = rel @ r / ex
    y = rel @ u / ey
    z = rel @ f
    sx = (x * 0.5 + 0.5) * width
    sy = (0.5 - y * 0.5) * height
    return np.stack([sx, sy], axis=1), z


def render(
    parts: list[tuple[Mesh, str, str]],
    width: int = 900,
    height: int = 900,
    view: str = "front",
    extent=None,
    center: np.ndarray | None = None,
    background: tuple[int, int, int] | None = (18, 20, 24),
    wire: bool = False,
    highlight: str | None = None,
    ambient: float = 0.32,
    silhouette_only: bool = False,
    part_outline: bool = False,
) -> Image.Image | np.ndarray:
    """parts: [(mesh, "#RRGGBB", name)]。silhouette_only=True 时返回布尔掩码。"""
    if not parts:
        img = Image.new("RGB", (width, height), background or (0, 0, 0))
        return np.zeros((height, width), bool) if silhouette_only else img

    all_pts = np.vstack([m.verts for m, _, _ in parts if len(m.verts)])
    lo, hi = all_pts.min(axis=0), all_pts.max(axis=0)
    if center is None:
        center = (lo + hi) / 2.0
    forward, up = VIEWS.get(view, VIEWS["iso"])
    if extent is None:
        # extent 是"半幅"：按当前视图的投影范围取值，宽扁/瘦高物体都能填满画面
        _r, _u, _f = _basis(forward, up)
        rel = all_pts - center
        proj_x, proj_y = rel @ _r, rel @ _u
        extent = float(max(np.abs(proj_x).max(), np.abs(proj_y).max())) * 1.06 or 1.0

    color_buf = np.zeros((height, width, 3), dtype=np.float64)
    mask_buf = np.zeros((height, width), dtype=bool)
    depth = np.full((height, width), np.inf)

    forward, up = VIEWS.get(view, VIEWS["iso"])
    light_dirs = [
        (mu.normalize(-forward + np.array([0.35, 0.55, 0.0])), 0.62),
        (mu.normalize(-forward + np.array([-0.6, -0.2, 0.4])), 0.26),
        (mu.normalize(up), 0.12),
    ]

    order = sorted(range(len(parts)), key=lambda i: -(len(parts[i][0].faces)))
    for idx in order:
        mesh, color_hex, name = parts[idx]
        if len(mesh.faces) == 0:
            continue
        is_hi = highlight is not None and highlight == name
        base = np.array(mu.hex_to_rgb(color_hex), dtype=np.float64) / 255.0
        # 逐面颜色（如原稿采样色）：有就用，让形变不丢画面信息
        fc = mesh.meta.get("fcolors") if mesh.meta else None
        if fc is not None:
            fc = np.asarray(fc, dtype=np.float64).reshape(-1, 3)
            if len(fc) != len(mesh.faces):
                fc = None
        if highlight is not None and not is_hi:
            base = base * 0.55 + 0.45 * np.array([0.42, 0.45, 0.5])
            if fc is not None:
                fc = fc * 0.55 + 0.45 * np.array([0.42, 0.45, 0.5])
        sx, sz = project(mesh.verts, view, center, extent, width, height)
        fn = mu.triangle_normals(mesh.verts, mesh.faces)
        tri2d = sx[mesh.faces]
        tri_z = sz[mesh.faces]

        # 面法线朝向相机为正
        view_dir = mu.normalize(forward)
        facing = np.einsum("ij,j->i", fn, -view_dir)
        shade = np.full(len(fn), ambient)
        for ldir, w in light_dirs:
            # light_dirs 已是"指向光源"的方向
            shade += np.clip(np.einsum("ij,j->i", fn, ldir), 0, 1) * w
        shade = np.clip(shade, 0, 1.15)
        rim = np.clip(1.0 - np.abs(facing), 0, 1) ** 2 * 0.18

        for i in range(len(mesh.faces)):
            t = tri2d[i]
            z = tri_z[i]
            minx = int(max(np.floor(t[:, 0].min()), 0))
            maxx = int(min(np.ceil(t[:, 0].max()), width - 1))
            miny = int(max(np.floor(t[:, 1].min()), 0))
            maxy = int(min(np.ceil(t[:, 1].max()), height - 1))
            if maxx < minx or maxy < miny:
                continue
            xs = np.arange(minx, maxx + 1) + 0.5
            ys = np.arange(miny, maxy + 1) + 0.5
            gx, gy = np.meshgrid(xs, ys, indexing="xy")
            x0, y0 = t[0]
            x1, y1 = t[1]
            x2, y2 = t[2]
            den = (y1 - y2) * (x0 - x2) + (x2 - x1) * (y0 - y2)
            if abs(den) < 1e-9:
                continue
            w0 = ((y1 - y2) * (gx - x2) + (x2 - x1) * (gy - y2)) / den
            w1 = ((y2 - y0) * (gx - x2) + (x0 - x2) * (gy - y2)) / den
            w2 = 1 - w0 - w1
            inside = (w0 >= -1e-6) & (w1 >= -1e-6) & (w2 >= -1e-6)
            if not inside.any():
                continue
            iz = w0 * z[0] + w1 * z[1] + w2 * z[2]
            iy = gy[inside].astype(int)
            ix = gx[inside].astype(int)
            zz = iz[inside]
            better = zz < depth[iy, ix]
            if not better.any():
                continue
            iy, ix, zz = iy[better], ix[better], zz[better]
            depth[iy, ix] = zz
            mask_buf[iy, ix] = True
            sd = shade[i] + rim[i]
            color_buf[iy, ix] = np.clip((fc[i] if fc is not None else base) * sd, 0, 1)

    if silhouette_only:
        return mask_buf

    if background is None:
        alpha = mask_buf.astype(np.uint8) * 255
        rgb = (np.clip(color_buf, 0, 1) * 255).astype(np.uint8)
        rgba = np.dstack([rgb, alpha])
        img = Image.fromarray(rgba, "RGBA")
    else:
        bg = np.array(background, dtype=np.float64) / 255.0
        # 竖向渐变背景
        grad = np.linspace(1.12, 0.78, height)[:, None, None]
        bg_img = np.clip(bg[None, None, :] * grad, 0, 1)
        comp = np.where(mask_buf[:, :, None], np.clip(color_buf, 0, 1), bg_img)
        img = Image.fromarray((comp * 255).astype(np.uint8), "RGB")

    if wire or part_outline:
        draw = ImageDraw.Draw(img)
        for mesh, color_hex, name in parts:
            sx, _ = project(mesh.verts, view, center, extent, width, height)
            edges = np.vstack([mesh.faces[:, [0, 1]], mesh.faces[:, [1, 2]], mesh.faces[:, [2, 0]]])
            e = np.unique(np.sort(edges, axis=1), axis=0)
            step = max(1, len(e) // 900)
            col = (255, 190, 60) if (highlight and name == highlight) else (30, 34, 40)
            for a, b in e[::step]:
                draw.line([tuple(sx[a]), tuple(sx[b])], fill=col, width=1)
    return img


def render_sheet(
    parts: list[tuple[Mesh, str, str]],
    width: int = 420,
    height: int = 420,
    views=("front", "left", "iso", "top"),
    background=(246, 247, 250),
) -> Image.Image:
    tiles = [render(parts, width, height, view=v, background=background) for v in views]
    sheet = Image.new("RGB", (width * len(tiles), height), background)
    for i, t in enumerate(tiles):
        sheet.paste(t, (i * width, 0))
    return sheet


def compare_image(
    artwork: Image.Image,
    render_img: Image.Image,
    labels=("原稿", "3D 预览"),
    pad: int = 12,
    bg=(246, 247, 250),
) -> Image.Image:
    """左右对比图（原稿 vs 渲染），等高等宽等比缩放。"""
    h = max(artwork.height, render_img.height)
    w1 = int(artwork.width * h / artwork.height)
    w2 = int(render_img.width * h / render_img.height)
    a = artwork.resize((w1, h), Image.LANCZOS).convert("RGB")
    b = render_img.resize((w2, h), Image.LANCZOS).convert("RGB")
    out = Image.new("RGB", (w1 + w2 + pad * 3, h + pad * 2 + 28), bg)
    out.paste(a, (pad, pad))
    out.paste(b, (pad * 2 + w1, pad))
    d = ImageDraw.Draw(out)
    try:
        from .fonts import get_font

        font = get_font(20)
    except Exception:
        font = None
    d.text((pad + 4, h + pad + 2), labels[0], fill=(40, 46, 58), font=font)
    d.text((pad * 2 + w1 + 4, h + pad + 2), labels[1], fill=(40, 46, 58), font=font)
    return out


def mask_iou(a: np.ndarray, b: np.ndarray) -> float:
    a = a.astype(bool)
    b = b.astype(bool)
    inter = np.logical_and(a, b).sum()
    union = np.logical_or(a, b).sum()
    return float(inter / union) if union else 0.0