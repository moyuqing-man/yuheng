"""导出/导入：GLB(glTF 2.0)、OBJ+MTL、STL、PLY、以及自检用 JSON。"""

from __future__ import annotations

import io
import json
import struct

import numpy as np
from PIL import Image

from . import mathutil as mu
from .mesh import Mesh


# ---------------------------------------------------------------- GLB


class _GltfBuilder:
    def __init__(self):
        self.bin = bytearray()
        self.buffer_views: list[dict] = []
        self.accessors: list[dict] = []
        self.meshes: list[dict] = []
        self.materials: list[dict] = []
        self.textures: list[dict] = []
        self.images: list[dict] = []
        self.samplers: list[dict] = [{"magFilter": 9729, "minFilter": 9987, "wrapS": 10497, "wrapT": 10497}]
        self.nodes: list[dict] = []

    def _align(self):
        while len(self.bin) % 4:
            self.bin.append(0)

    def add_view(self, data: bytes, target: int | None = None) -> int:
        self._align()
        offset = len(self.bin)
        self.bin.extend(data)
        view = {"buffer": 0, "byteOffset": offset, "byteLength": len(data)}
        if target is not None:
            view["target"] = target
        self.buffer_views.append(view)
        return len(self.buffer_views) - 1

    def add_accessor(self, array: np.ndarray, comp_type: int, type_str: str, target=None, minmax=False) -> int:
        # accessor 声明的 componentType 必须是真实落盘的宽度：
        # 之前直接把 float64 写进 5126(float32) 的视图，字节数翻倍会让整段缓冲区错位，
        # three.js 读出来就是 NaN（几何算不出包围球）。
        dt = {
            5120: np.int8, 5121: np.uint8, 5122: np.int16, 5123: np.uint16,
            5125: np.uint32, 5126: np.float32,
        }.get(comp_type)
        if dt is None:
            raise ValueError(f"不支持的 componentType: {comp_type}")
        arr = np.ascontiguousarray(np.asarray(array, dtype=dt))
        view = self.add_view(arr.tobytes(), target)
        acc = {
            "bufferView": view,
            "componentType": comp_type,
            "count": int(arr.shape[0]),
            "type": type_str,
        }
        if minmax:
            acc["min"] = [float(v) for v in np.min(arr, axis=0)]
            acc["max"] = [float(v) for v in np.max(arr, axis=0)]
        self.accessors.append(acc)
        return len(self.accessors) - 1

    def add_image(self, img: Image.Image) -> int:
        buf = io.BytesIO()
        img.save(buf, format="PNG", optimize=True)
        view = self.add_view(buf.getvalue())
        self.images.append({"bufferView": view, "mimeType": "image/png"})
        self.textures.append({"sampler": 0, "source": len(self.images) - 1})
        return len(self.textures) - 1

    def add_material(self, mat: dict, tex: dict | None = None) -> int:
        pbr = {
            "baseColorFactor": [float(v) for v in mat.get("base_color_linear", [0.6, 0.6, 0.6, 1.0])],
            "metallicFactor": float(mat.get("metallic", 0.0)),
            "roughnessFactor": float(mat.get("roughness", 0.55)),
        }
        m = {"name": mat.get("name", "material"), "pbrMetallicRoughness": pbr, "doubleSided": False}
        if tex:
            if "albedo" in tex:
                idx = self.add_image(tex["albedo"])
                pbr["baseColorTexture"] = {"index": idx}
                pbr["baseColorFactor"] = [1.0, 1.0, 1.0, 1.0]
            if "orm" in tex:
                idx = self.add_image(tex["orm"])
                pbr["metallicRoughnessTexture"] = {"index": idx}
                m["occlusionTexture"] = {"index": idx, "strength": 1.0}
            if "normal" in tex:
                idx = self.add_image(tex["normal"])
                m["normalTexture"] = {"index": idx, "scale": 1.0}
        self.materials.append(m)
        return len(self.materials) - 1

    def add_mesh(self, mesh: Mesh, material_ids: list[int], with_tangent: bool = True) -> int:
        """按材质分组，构建 primitive 列表。

        导出前做一次 sanitize：坐标含 NaN/Inf 的三角直接丢弃（不写进 GLB），
        法线/切线里的非有限值回退成常量，避免 three.js 一算包围球就报 NaN。
        """
        prims = []
        tangents = mesh.tangents()
        n_face = len(mesh.faces)
        finite_v = np.isfinite(np.asarray(mesh.verts, dtype=np.float64)).all(axis=1)
        face_ok = np.ones(n_face, dtype=bool) if finite_v.all() else finite_v[mesh.faces].all(axis=1)
        dropped = int((~face_ok).sum())
        for mat_id in sorted(set(int(v) for v in mesh.fmat)) if len(mesh.fmat) else [0]:
            sel_all = mesh.fmat == mat_id if len(mesh.fmat) else np.ones(n_face, dtype=bool)
            sel = sel_all & face_ok
            dropped += int(sel_all.sum() - sel.sum())
            if not sel.any():
                continue
            faces = mesh.faces[sel]
            uv = mesh.uv[sel]
            tan = tangents[0][sel]
            # 按 (顶点, uv) 拆分
            flat_v = faces.reshape(-1)
            flat_uv = uv.reshape(-1, 2)
            flat_n = mesh.normals[flat_v]
            flat_t = np.repeat(tan, 3, axis=0)
            key = np.concatenate(
                [flat_v[:, None], np.round(flat_uv * 1e6).astype(np.int64)], axis=1
            )
            _, first, inverse = np.unique(key, axis=0, return_index=True, return_inverse=True)
            inverse = inverse.reshape(-1)
            pos = mesh.verts[flat_v[first]]
            nor = flat_n[first]
            uvs = flat_uv[first]
            tan_v = flat_t[first]
            w = np.ones((len(tan_v), 1))
            tan_v = np.concatenate([tan_v, w], axis=1)
            idx = inverse.reshape(-1, 3).astype(np.uint32)
            # 二次过滤：顶点/uv 里残留的非有限值会让三角整条不可用，直接丢
            ok2 = np.isfinite(pos).all(axis=1)[idx].all(axis=1)
            if not ok2.all():
                dropped += int((~ok2).sum())
                idx = idx[ok2]
                if not len(idx):
                    continue
                used = np.unique(idx)
                remap = -np.ones(len(pos), dtype=np.int64)
                remap[used] = np.arange(len(used))
                pos = pos[used]
                nor = nor[used]
                uvs = uvs[used]
                tan_v = tan_v[used]
                idx = remap[idx].astype(np.uint32)
            nor = np.where(np.isfinite(nor), nor, np.array([0.0, 0.0, 1.0]))
            tan_v = np.where(np.isfinite(tan_v), tan_v, np.array([1.0, 0.0, 0.0, 0.0]))
            prim = {
                "attributes": {"POSITION": self.add_accessor(pos, 5126, "VEC3", 34962, minmax=True)},
                "indices": self.add_accessor(idx, 5125, "SCALAR", 34963),
                "material": material_ids[mat_id] if mat_id < len(material_ids) else material_ids[0],
                "mode": 4,
            }
            prim["attributes"]["NORMAL"] = self.add_accessor(nor, 5126, "VEC3", 34962)
            prim["attributes"]["TEXCOORD_0"] = self.add_accessor(uvs, 5126, "VEC2", 34962)
            if with_tangent:
                prim["attributes"]["TANGENT"] = self.add_accessor(tan_v, 5126, "VEC4", 34962)
            prims.append(prim)
        if dropped:
            mesh.meta["nan_dropped_triangles"] = int(mesh.meta.get("nan_dropped_triangles", 0)) + dropped
        self.meshes.append({"name": mesh.meta.get("name", "mesh"), "primitives": prims})
        return len(self.meshes) - 1

    def to_glb(self, scene_name: str, extras: dict | None = None) -> bytes:
        gltf = {
            "asset": {"version": "2.0", "generator": "meshforge 1.0 (self-built)"},
            "scene": 0,
            "scenes": [{"name": scene_name, "nodes": [n for n in range(len(self.nodes))]}],
            "nodes": self.nodes,
            "meshes": self.meshes,
            "materials": self.materials,
            "bufferViews": self.buffer_views,
            "accessors": self.accessors,
            "buffers": [{"byteLength": len(self.bin)}],
            "samplers": self.samplers,
        }
        if self.textures:
            gltf["textures"] = self.textures
            gltf["images"] = self.images
        if extras:
            gltf["extras"] = extras
        json_bytes = json.dumps(gltf, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        while len(json_bytes) % 4:
            json_bytes += b" "
        bin_bytes = bytes(self.bin)
        while len(bin_bytes) % 4:
            bin_bytes += b"\x00"
        total = 12 + 8 + len(json_bytes) + 8 + len(bin_bytes)
        out = bytearray()
        out += struct.pack("<III", 0x46546C67, 2, total)
        out += struct.pack("<II", len(json_bytes), 0x4E4F534A)
        out += json_bytes
        out += struct.pack("<II", len(bin_bytes), 0x004E4942)
        out += bin_bytes
        return bytes(out)


def write_glb(path: str, nodes_spec: list[dict], scene_name: str = "scene", extras: dict | None = None) -> dict:
    """nodes_spec: [{name, mesh, materials:[{...}], textures:{name:PIL}, matrix:4x4|None, translation, children, extras}]"""
    b = _GltfBuilder()
    mesh_ids = []
    for spec in nodes_spec:
        mats = spec.get("materials") or [{"name": "default", "base_color": "#B4B4B4"}]
        tex = spec.get("textures") or {}
        mat_ids = []
        for m in mats:
            m2 = dict(m)
            m2.setdefault("base_color_linear", list(mu.hex_to_linear_rgb(m.get("base_color", "#B4B4B4"))) + [1.0])
            mat_ids.append(b.add_material(m2, {k: v for k, v in tex.items() if k in ("albedo", "orm", "normal")}))
        mid = b.add_mesh(spec["mesh"], mat_ids)
        node = {"name": spec.get("name", "node"), "mesh": mid}
        if spec.get("matrix") is not None:
            node["matrix"] = [float(v) for v in np.asarray(spec["matrix"], dtype=np.float64).reshape(-1, order="F")]
        if spec.get("children"):
            node["children"] = spec["children"]
        if spec.get("extras"):
            node["extras"] = spec["extras"]
        b.nodes.append(node)
        mesh_ids.append(mid)
    data = b.to_glb(scene_name, extras)
    with open(path, "wb") as f:
        f.write(data)
    dropped = sum(int(((getattr(s.get("mesh"), "meta", None) or {}).get("nan_dropped_triangles", 0))) for s in nodes_spec)
    return {"path": path, "bytes": len(data), "nodes": len(b.nodes), "materials": len(b.materials),
            "nan_dropped_triangles": dropped}


# ---------------------------------------------------------------- OBJ / MTL


def write_obj(path_obj: str, nodes_spec: list[dict], mtl_name: str | None = None) -> dict:
    lines: list[str] = ["# meshforge export"]
    mtl_name = mtl_name or (path_obj.rsplit(".", 1)[0] + ".mtl")
    lines.append(f"mtllib {mtl_name.split(chr(92))[-1].split('/')[-1]}")
    v_off = 1
    vt_off = 1
    vn_off = 1
    mats_used = {}
    for spec in nodes_spec:
        mesh: Mesh = spec["mesh"]
        name = spec.get("name", "part")
        lines.append(f"o {name}")
        for v in mesh.verts:
            lines.append(f"v {v[0]:.6f} {v[1]:.6f} {v[2]:.6f}")
        for uv in mesh.uv.reshape(-1, 2):
            lines.append(f"vt {uv[0]:.6f} {uv[1]:.6f}")
        for n in mesh.normals:
            lines.append(f"vn {n[0]:.6f} {n[1]:.6f} {n[2]:.6f}")
        mats = spec.get("materials") or [{"name": "default", "base_color": "#B4B4B4"}]
        for m in mats:
            mats_used[m.get("name", "material")] = m
        by_mat = {}
        for fi, tri in enumerate(mesh.faces):
            by_mat.setdefault(int(mesh.fmat[fi]), []).append((fi, tri))
        for mat_id, items in sorted(by_mat.items()):
            mname = mats[mat_id].get("name", f"mat{mat_id}") if mat_id < len(mats) else "default"
            lines.append(f"usemtl {mname}")
            for fi, tri in items:
                fac = []
                for k in range(3):
                    vi = v_off + int(tri[k])
                    ti = vt_off + fi * 3 + k
                    ni = vn_off + int(tri[k])
                    fac.append(f"{vi}/{ti}/{ni}")
                lines.append("f " + " ".join(fac))
        v_off += len(mesh.verts)
        vt_off += len(mesh.uv.reshape(-1, 2))
        vn_off += len(mesh.normals)
    with open(path_obj, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")
    with open(mtl_name, "w", encoding="utf-8", newline="\n") as f:
        f.write("# meshforge materials\n")
        for name, m in mats_used.items():
            rgb = np.array(mu.hex_to_rgb(m.get("base_color", "#B4B4B4")), dtype=np.float64) / 255.0
            f.write(f"newmtl {name}\n")
            f.write(f"Kd {rgb[0]:.4f} {rgb[1]:.4f} {rgb[2]:.4f}\n")
            f.write(f"Ks {0.2:.4f} {0.2:.4f} {0.2:.4f}\n")
            f.write(f"Ns {max(1.0, (1 - float(m.get('roughness', 0.55))) * 200):.2f}\n")
            f.write(f"Pr {float(m.get('roughness', 0.55)):.4f}\n")
            f.write(f"Pm {float(m.get('metallic', 0.0)):.4f}\n")
            f.write("illum 2\n")
    return {"path_obj": path_obj, "path_mtl": mtl_name}


def write_stl(path: str, mesh: Mesh, name: str = "meshforge") -> dict:
    tris = mesh.verts[mesh.faces]
    n = mu.triangle_normals(mesh.verts, mesh.faces)
    # 非有限坐标的三角直接丢弃；法线里的 NaN 归零，避免下游读成坏面
    ok = np.isfinite(tris).all(axis=(1, 2)) & np.isfinite(n).all(axis=1)
    dropped = int((~ok).sum())
    if dropped:
        tris = tris[ok]
        n = n[ok]
    n = np.where(np.isfinite(n), n, 0.0)
    with open(path, "wb") as f:
        f.write(name.encode("ascii", "replace")[:80].ljust(80, b"\x00"))
        f.write(struct.pack("<I", len(tris)))
        for i in range(len(tris)):
            f.write(struct.pack("<3f", *n[i]))
            for k in range(3):
                f.write(struct.pack("<3f", *tris[i, k]))
            f.write(struct.pack("<H", 0))
    return {"path": path, "triangles": int(len(tris)), "nan_dropped_triangles": dropped}


def write_ply(path: str, mesh: Mesh, colors: np.ndarray | None = None) -> dict:
    with open(path, "w", encoding="ascii", newline="\n") as f:
        f.write("ply\nformat ascii 1.0\n")
        f.write(f"element vertex {len(mesh.verts)}\n")
        f.write("property float x\nproperty float y\nproperty float z\n")
        if colors is not None:
            f.write("property uchar red\nproperty uchar green\nproperty uchar blue\n")
        f.write(f"element face {len(mesh.faces)}\nproperty list uchar int vertex_indices\nend_header\n")
        for i, v in enumerate(mesh.verts):
            if colors is not None:
                c = colors[i]
                f.write(f"{v[0]:.6f} {v[1]:.6f} {v[2]:.6f} {int(c[0])} {int(c[1])} {int(c[2])}\n")
            else:
                f.write(f"{v[0]:.6f} {v[1]:.6f} {v[2]:.6f}\n")
        for tri in mesh.faces:
            f.write(f"3 {tri[0]} {tri[1]} {tri[2]}\n")
    return {"path": path, "vertices": int(len(mesh.verts)), "faces": int(len(mesh.faces))}


def save_png(path: str, arr: np.ndarray) -> str:
    a = np.clip(arr, 0, 1)
    if a.ndim == 3 and a.shape[2] == 3:
        img = Image.fromarray((a * 255).astype(np.uint8), "RGB")
    elif a.ndim == 3 and a.shape[2] == 4:
        img = Image.fromarray((a * 255).astype(np.uint8), "RGBA")
    else:
        img = Image.fromarray((a * 255).astype(np.uint8), "L")
    img.save(path)
    return path