"""网格读取：STL（ASCII/二进制）、OBJ，其余格式回退 trimesh（可选依赖）。"""

from __future__ import annotations

import struct
from pathlib import Path

import numpy as np


class MeshError(RuntimeError):
    """模型文件不可读或格式不受支持。"""


def load_mesh(path):
    """返回 (vertices[N,3] float64, faces[M,3] int64)。"""
    p = Path(path)
    if not p.exists():
        raise MeshError(f"模型文件不存在: {p}")
    suffix = p.suffix.lower()
    if suffix == ".stl":
        return _read_stl(p)
    if suffix == ".obj":
        return _read_obj(p)
    return _read_via_trimesh(p)


def _read_stl(p):
    raw = p.read_bytes()
    if len(raw) >= 84:
        count = struct.unpack("<I", raw[80:84])[0]
        if count > 0 and len(raw) == 84 + 50 * count:
            rec = np.frombuffer(raw, dtype=np.uint8, offset=84).reshape(count, 50)
            tri = rec[:, 12:48].copy().view("<f4").reshape(count, 3, 3)
            verts = tri.reshape(-1, 3).astype(np.float64)
            faces = np.arange(count * 3, dtype=np.int64).reshape(count, 3)
            return verts, faces

    text = raw.decode("utf-8", "ignore")
    if "vertex" not in text.lower():
        raise MeshError(f"STL 解析失败（既不是二进制也不含 vertex 行）: {p}")

    coords = []
    for line in text.splitlines():
        s = line.strip()
        if s[:6].lower() == "vertex":
            parts = s.split()
            if len(parts) >= 4:
                coords.append((float(parts[1]), float(parts[2]), float(parts[3])))
    if not coords or len(coords) % 3 != 0:
        raise MeshError(f"STL 顶点数异常（{len(coords)}），无法组成三角形: {p}")
    verts = np.asarray(coords, dtype=np.float64)
    faces = np.arange(len(verts), dtype=np.int64).reshape(-1, 3)
    return verts, faces


def _read_obj(p):
    verts, faces = [], []
    for line in p.read_text(encoding="utf-8", errors="ignore").splitlines():
        s = line.strip()
        if s.startswith("v "):
            parts = s.split()
            verts.append((float(parts[1]), float(parts[2]), float(parts[3])))
        elif s.startswith("f "):
            idx = []
            for token in s.split()[1:]:
                head = token.split("/")[0]
                if not head:
                    continue
                i = int(head)
                idx.append(i - 1 if i > 0 else len(verts) + i)
            for k in range(1, len(idx) - 1):
                faces.append((idx[0], idx[k], idx[k + 1]))
    if not verts or not faces:
        raise MeshError(f"OBJ 未解析到有效几何: {p}")
    return np.asarray(verts, dtype=np.float64), np.asarray(faces, dtype=np.int64)


def _read_via_trimesh(p):
    try:
        import trimesh
    except Exception as exc:  # pragma: no cover - 取决于环境
        raise MeshError(
            f"不支持 {p.suffix}，且未安装 trimesh；请先导出 STL/OBJ 或执行 pip install trimesh。({exc})"
        )
    mesh = trimesh.load(str(p), force="mesh")
    verts = np.asarray(mesh.vertices, dtype=np.float64)
    faces = np.asarray(mesh.faces, dtype=np.int64)
    if len(faces) == 0:
        raise MeshError(f"trimesh 读取后没有三角面: {p}")
    return verts, faces