"""向量 / 矩阵 / 颜色工具。全部为 numpy 实现，不依赖 scipy。"""

from __future__ import annotations

import math

import numpy as np

# ---------------------------------------------------------------- 基础向量


def normalize(v: np.ndarray, axis: int = -1, eps: float = 1e-12) -> np.ndarray:
    v = np.asarray(v, dtype=np.float64)
    n = np.linalg.norm(v, axis=axis, keepdims=True)
    return v / np.maximum(n, eps)


def look_at_rotation(forward: np.ndarray, up: np.ndarray = None) -> np.ndarray:
    """由朝向构造 3x3 旋转（列 = 右 / 上 / 后）。"""
    f = normalize(forward)
    up = np.array([0.0, 1.0, 0.0]) if up is None else normalize(up)
    if abs(float(np.dot(f, up))) > 0.999:
        up = np.array([0.0, 0.0, 1.0])
    right = normalize(np.cross(up, f))
    true_up = np.cross(f, right)
    return np.stack([right, true_up, -f], axis=1)


def rotation_axis_angle(axis: np.ndarray, angle_rad: float) -> np.ndarray:
    """Rodrigues 旋转矩阵。"""
    a = normalize(np.asarray(axis, dtype=np.float64))
    c, s = math.cos(angle_rad), math.sin(angle_rad)
    x, y, z = a
    return np.array(
        [
            [c + x * x * (1 - c), x * y * (1 - c) - z * s, x * z * (1 - c) + y * s],
            [y * x * (1 - c) + z * s, c + y * y * (1 - c), y * z * (1 - c) - x * s],
            [z * x * (1 - c) - y * s, z * y * (1 - c) + x * s, c + z * z * (1 - c)],
        ]
    )


def euler_xyz(rx: float, ry: float, rz: float) -> np.ndarray:
    """角度制欧拉角，顺序 X→Y→Z（外旋）。"""
    return rotation_axis_angle((0, 0, 1), math.radians(rz)) @ rotation_axis_angle(
        (0, 1, 0), math.radians(ry)
    ) @ rotation_axis_angle((1, 0, 0), math.radians(rx))


def make_transform(
    translate=(0, 0, 0), rotate: np.ndarray | None = None, scale=(1, 1, 1)
) -> np.ndarray:
    """返回 4x4 齐次矩阵。"""
    m = np.eye(4)
    s = np.diag(np.asarray(scale, dtype=np.float64))
    r = np.eye(3) if rotate is None else np.asarray(rotate, dtype=np.float64)
    m[:3, :3] = r @ s
    m[:3, 3] = np.asarray(translate, dtype=np.float64)
    return m


def apply_matrix(points: np.ndarray, m: np.ndarray) -> np.ndarray:
    pts = np.asarray(points, dtype=np.float64)
    return pts @ m[:3, :3].T + m[:3, 3]


def transform_direction(vectors: np.ndarray, m: np.ndarray) -> np.ndarray:
    """法线变换用逆转置。"""
    nm = np.linalg.inv(m[:3, :3]).T
    return np.asarray(vectors, dtype=np.float64) @ nm.T


def compose(a: np.ndarray, b: np.ndarray) -> np.ndarray:
    return a @ b


# ---------------------------------------------------------------- 几何工具


def triangle_normals(verts: np.ndarray, faces: np.ndarray) -> np.ndarray:
    p0 = verts[faces[:, 0]]
    p1 = verts[faces[:, 1]]
    p2 = verts[faces[:, 2]]
    return normalize(np.cross(p1 - p0, p2 - p0))


def vertex_normals(verts: np.ndarray, faces: np.ndarray) -> np.ndarray:
    """面积加权顶点法线（含角度权重会更好，这里用叉积即面积权重）。"""
    p0 = verts[faces[:, 0]]
    p1 = verts[faces[:, 1]]
    p2 = verts[faces[:, 2]]
    fn = np.cross(p1 - p0, p2 - p0)  # 长度 = 2*面积
    out = np.zeros_like(verts, dtype=np.float64)
    for i in range(3):
        np.add.at(out, faces[:, i], fn)
    return normalize(out)


def face_areas(verts: np.ndarray, faces: np.ndarray) -> np.ndarray:
    p0 = verts[faces[:, 0]]
    p1 = verts[faces[:, 1]]
    p2 = verts[faces[:, 2]]
    return 0.5 * np.linalg.norm(np.cross(p1 - p0, p2 - p0), axis=1)


def mesh_volume(verts: np.ndarray, faces: np.ndarray) -> float:
    p0 = verts[faces[:, 0]]
    p1 = verts[faces[:, 1]]
    p2 = verts[faces[:, 2]]
    return float(np.sum(np.einsum("ij,ij->i", p0, np.cross(p1, p2))) / 6.0)


def barycentric(points: np.ndarray, a: np.ndarray, b: np.ndarray, c: np.ndarray) -> np.ndarray:
    """返回 (N,3) 重心坐标，退化三角形返回 (1,0,0)。"""
    v0 = b - a
    v1 = c - a
    v2 = points - a
    d00 = np.einsum("ij,ij->i", v0, v0)
    d01 = np.einsum("ij,ij->i", v0, v1)
    d11 = np.einsum("ij,ij->i", v1, v1)
    d20 = np.einsum("ij,ij->i", v2, v0)
    d21 = np.einsum("ij,ij->i", v2, v1)
    denom = d00 * d11 - d01 * d01
    denom = np.where(np.abs(denom) < 1e-20, 1e-20, denom)
    v = (d11 * d20 - d01 * d21) / denom
    w = (d00 * d21 - d01 * d20) / denom
    u = 1.0 - v - w
    return np.stack([u, v, w], axis=1)


def bounds(points: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    pts = np.asarray(points, dtype=np.float64)
    return pts.min(axis=0), pts.max(axis=0)


def safe_div(a, b, fill=0.0):
    b = np.asarray(b, dtype=np.float64)
    return np.where(np.abs(b) < 1e-12, fill, np.asarray(a, dtype=np.float64) / np.where(np.abs(b) < 1e-12, 1.0, b))


# ---------------------------------------------------------------- 颜色


def hex_to_rgb(text: str) -> tuple[int, int, int]:
    t = str(text).strip().lstrip("#")
    if len(t) == 3:
        t = "".join(c * 2 for c in t)
    if len(t) != 6:
        return (200, 200, 200)
    return tuple(int(t[i : i + 2], 16) for i in (0, 2, 4))


def srgb_to_linear(c: float) -> float:
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def linear_to_srgb(c: float) -> float:
    return c * 12.92 if c <= 0.0031308 else 1.055 * (c ** (1 / 2.4)) - 0.055


def hex_to_linear_rgb(text: str) -> np.ndarray:
    rgb = np.array(hex_to_rgb(text), dtype=np.float64) / 255.0
    return np.array([srgb_to_linear(float(c)) for c in rgb])


def rgb_to_lab(rgb: np.ndarray) -> np.ndarray:
    """sRGB(0-1) → CIE Lab (D65)。输入 (N,3)。"""
    rgb = np.asarray(rgb, dtype=np.float64)
    lin = np.where(rgb <= 0.04045, rgb / 12.92, ((rgb + 0.055) / 1.055) ** 2.4)
    m = np.array(
        [
            [0.4124564, 0.3575761, 0.1804375],
            [0.2126729, 0.7151522, 0.0721750],
            [0.0193339, 0.1191920, 0.9503041],
        ]
    )
    xyz = lin @ m.T
    white = np.array([0.95047, 1.0, 1.08883])
    xyz = xyz / white
    eps = 216 / 24389
    kappa = 24389 / 27

    def f(t):
        return np.where(t > eps, np.cbrt(t), (kappa * t + 16) / 116)

    fx, fy, fz = f(xyz[:, 0]), f(xyz[:, 1]), f(xyz[:, 2])
    return np.stack([116 * fy - 16, 500 * (fx - fy), 200 * (fy - fz)], axis=1)


def delta_e00(lab1: np.ndarray, lab2: np.ndarray) -> np.ndarray:
    """CIEDE2000 色差（kL=kC=kH=1）。"""
    l1, a1, b1 = lab1[:, 0], lab1[:, 1], lab1[:, 2]
    l2, a2, b2 = lab2[:, 0], lab2[:, 1], lab2[:, 2]
    c1 = np.hypot(a1, b1)
    c2 = np.hypot(a2, b2)
    cbar = (c1 + c2) / 2.0
    g = 0.5 * (1 - np.sqrt(cbar**7 / (cbar**7 + 25.0**7 + 1e-30)))
    a1p = (1 + g) * a1
    a2p = (1 + g) * a2
    c1p = np.hypot(a1p, b1)
    c2p = np.hypot(a2p, b2)
    h1p = np.degrees(np.arctan2(b1, a1p)) % 360
    h2p = np.degrees(np.arctan2(b2, a2p)) % 360
    dlp = l2 - l1
    dcp = c2p - c1p
    dhp = h2p - h1p
    dhp = np.where(dhp > 180, dhp - 360, np.where(dhp < -180, dhp + 360, dhp))
    dhp = np.where((c1p * c2p) < 1e-12, 0.0, dhp)
    dhp_big = 2 * np.sqrt(c1p * c2p) * np.sin(np.radians(dhp) / 2.0)
    lbar = (l1 + l2) / 2
    cbarp = (c1p + c2p) / 2
    hsum = h1p + h2p
    hbar = np.where(
        (c1p * c2p) < 1e-12,
        hsum,
        np.where(np.abs(h1p - h2p) <= 180, hsum / 2, np.where(hsum < 360, (hsum + 360) / 2, (hsum - 360) / 2)),
    )
    t = (
        1
        - 0.17 * np.cos(np.radians(hbar - 30))
        + 0.24 * np.cos(np.radians(2 * hbar))
        + 0.32 * np.cos(np.radians(3 * hbar + 6))
        - 0.20 * np.cos(np.radians(4 * hbar - 63))
    )
    dtheta = 30 * np.exp(-(((hbar - 275) / 25) ** 2))
    rc = 2 * np.sqrt(cbarp**7 / (cbarp**7 + 25.0**7 + 1e-30))
    sl = 1 + (0.015 * (lbar - 50) ** 2) / np.sqrt(20 + (lbar - 50) ** 2)
    sc = 1 + 0.045 * cbarp
    sh = 1 + 0.015 * cbarp * t
    rt = -np.sin(np.radians(2 * dtheta)) * rc
    return np.sqrt(
        (dlp / sl) ** 2 + (dcp / sc) ** 2 + (dhp_big / sh) ** 2 + rt * (dcp / sc) * (dhp_big / sh)
    )


def mix_hex(a: str, b: str, t: float) -> str:
    ca, cb = np.array(hex_to_rgb(a), float), np.array(hex_to_rgb(b), float)
    c = ca * (1 - t) + cb * t
    return "#%02X%02X%02X" % tuple(int(round(max(0, min(255, v)))) for v in c)