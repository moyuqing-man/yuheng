"""把 Gauss-9 的名义 STL 合成一个平台可用的 3D 资产（asset.json + GLB + materials.json）。

为什么自己拼：product-chain 产出的是**零件级** STL/STEP（各自以原点为中心），
而平台侧要的是一台**整机**的样子。这里只做"摆位 + 合成 + 上色"，不重做几何。

边界：
  - 只读名义 STL，不改几何；摆位表在 LAYOUT 里逐件写清，属于**装配示意**，
    不是公差装配（真实装配见 docs/gauss/docs/ASSEMBLY.md）；
  - 不做法线重算、不做 UV/烘焙，GLB 里只有位置 + 索引 + 材质；
  - 颜色是产品外观的**示意值**（7075 阳极黑 / PC 哑光灰 / TPE 深灰），不是贴图。
"""

from __future__ import annotations

import argparse
import json
import math
import os
import struct

import numpy as np

# part -> (dx, dy, dz, rx_deg, ry_deg, rz_deg, color, material_label)
# 坐标：X 前后（枪口 +X），Y 左右，Z 上下；单位 mm
LAYOUT = {
    # ---------------- 工程件（7075 阳极黑 / PA12 深灰）
    "main_chassis":   (0.0, 0.0, 0.0, 0, 0, 0, "#2B2F33", "7075-T6 阳极黑"),
    "coil_ring":      (-250.0, 0.0, 0.0, 0, 90, 0, "#3A4046", "7075-T6 阳极黑"),
    "rail_support":   (-190.0, 0.0, 0.0, 0, 90, 0, "#3A4046", "7075-T6 阳极黑"),
    "muzzle_collar":  (300.0, 0.0, 0.0, 0, 90, 0, "#3A4046", "7075-T6 阳极黑"),
    "stock_adapter":  (-330.0, 0.0, 0.0, 0, 0, 0, "#33383D", "PA12 深灰"),
    "battery_latch":  (-140.0, 0.0, -34.0, 0, 0, 0, "#33383D", "PA12 深灰"),
    "trigger_guard":  (-60.0, 0.0, -40.0, 0, 0, 0, "#33383D", "PA12 深灰"),
    "pcb_tray":       (10.0, 0.0, 0.0, 0, 0, 0, "#33383D", "PA12 深灰"),
    "optic_mount":    (20.0, 0.0, 12.0, 0, 0, 0, "#2B2F33", "7075-T6 阳极黑"),
}

# 打印件：上壳段（翻转 180° 扣在上方）、下壳段（正放）、压圈/门/贴片/护环
PRINT_LAYOUT = {
    "shell_top_front": (150.0, 0.0, 24.0, 180, 0, 0, "#5A6067", "PC 哑光灰（FDM 样件）"),
    "shell_top_mid":   (-10.0, 0.0, 24.0, 180, 0, 0, "#5A6067", "PC 哑光灰（FDM 样件）"),
    "shell_top_rear":  (-170.0, 0.0, 24.0, 180, 0, 0, "#5A6067", "PC 哑光灰（FDM 样件）"),
    "shell_bot_front": (140.0, 0.0, -30.0, 0, 0, 0, "#4E545A", "PC 深灰（FDM 样件）"),
    "shell_bot_mid":   (-30.0, 0.0, -30.0, 0, 0, 0, "#4E545A", "PC 深灰（FDM 样件）"),
    "shell_bot_rear":  (-200.0, 0.0, -30.0, 0, 0, 0, "#4E545A", "PC 深灰（FDM 样件）"),
    "display_bezel":   (-20.0, 0.0, 44.0, 90, 0, 0, "#202428", "PC 亮黑"),
    "battery_door":    (-140.0, 0.0, -48.0, 0, 0, 0, "#4E545A", "PC 深灰"),
    "grip_pad_left":   (-95.0, 26.0, -46.0, 0, 0, 0, "#1C1F22", "TPE 包胶"),
    "grip_pad_right":  (-95.0, -26.0, -46.0, 0, 0, 0, "#1C1F22", "TPE 包胶"),
    "muzzle_ring":     (322.0, 0.0, 0.0, 0, 90, 0, "#202428", "PC 亮黑（护环）"),
}

# 外购件的"占位盒"（不做几何，只给包络），让整机轮廓完整
PLACEHOLDER = {
    "opto_reddot":   ((20.0, 0.0, 40.0), (70.0, 40.0, 45.0), "#151719", "红点瞄具（外购）"),
    "display":       ((-20.0, 0.0, 40.0), (40.0, 4.0, 40.0), "#0D1013", "1.3in IPS（外购）"),
    "battery_pack":  ((-140.0, 0.0, -60.0), (130.0, 46.0, 60.0), "#2A2E31", "6S 5Ah 电池包（外购）"),
    "igbt_module":   (140.0, 0.0, -18.0),  # 由 layout 生成盒体
}


def read_stl(path: str) -> tuple[np.ndarray, np.ndarray]:
    with open(path, "rb") as fh:
        head = fh.read(84)
        if len(head) < 84:
            raise SystemExit(f"STL 太短: {path}")
        n = struct.unpack("<I", head[80:84])[0]
        data = fh.read(n * 50)
    if len(data) != n * 50:
        raise SystemExit(f"STL 截断: {path}")
    a = np.frombuffer(data, dtype=np.uint8).reshape(n, 50)
    tri = a[:, 12:48].copy().view("<f4").reshape(n, 3, 3).astype(np.float64)
    return tri.reshape(-1, 3), n


def rot_matrix(rx: float, ry: float, rz: float) -> np.ndarray:
    rx, ry, rz = (math.radians(v) for v in (rx, ry, rz))
    mx = np.array([[1, 0, 0], [0, math.cos(rx), -math.sin(rx)], [0, math.sin(rx), math.cos(rx)]])
    my = np.array([[math.cos(ry), 0, math.sin(ry)], [0, 1, 0], [-math.sin(ry), 0, math.cos(ry)]])
    mz = np.array([[math.cos(rz), -math.sin(rz), 0], [math.sin(rz), math.cos(rz), 0], [0, 0, 1]])
    return mz @ my @ mx


def hex_rgb(h: str) -> list[float]:
    h = h.lstrip("#")
    return [int(h[i:i + 2], 16) / 255.0 for i in (0, 2, 4)]


def box_mesh(center, size) -> np.ndarray:
    cx, cy, cz = center
    sx, sy, sz = (s / 2.0 for s in size)
    corners = np.array([[x, y, z] for x in (-sx, sx) for y in (-sy, sy) for z in (-sz, sz)])
    idx = [(0, 1, 3), (0, 3, 2), (4, 6, 7), (4, 7, 5), (0, 4, 5), (0, 5, 1),
           (2, 3, 7), (2, 7, 6), (0, 2, 6), (0, 6, 4), (1, 5, 7), (1, 7, 3)]
    tris = np.array([[corners[a], corners[b], corners[c]] for a, b, c in idx])
    return tris.reshape(-1, 3) + np.array([cx, cy, cz])


def write_glb(path: str, nodes: list[dict], scene: str) -> dict:
    """极简 glTF 2.0 二进制写出器：每节点一个 mesh/primitive，材质是纯色 PBR。"""
    bin_parts: list[bytes] = []
    offset = 0

    def push(arr: np.ndarray) -> tuple[int, int]:
        nonlocal offset
        raw = arr.tobytes()
        while len(raw) % 4:
            raw += b"\x00"
        off = offset
        bin_parts.append(raw)
        offset += len(raw)
        return off, len(raw)

    accessors, buffer_views, meshes, materials, gnodes = [], [], [], [], []
    for nd in nodes:
        tris = nd["tris"]
        pos = tris.reshape(-1, 3)
        idx = np.arange(len(pos), dtype=np.uint32)
        p_off, p_len = push(pos.astype("<f4"))
        i_off, i_len = push(idx)
        buffer_views.append({"buffer": 0, "byteOffset": p_off, "byteLength": p_len,
                             "target": 34962})
        buffer_views.append({"buffer": 0, "byteOffset": i_off, "byteLength": i_len,
                             "target": 34963})
        accessors.append({"bufferView": len(buffer_views) - 2, "componentType": 5126,
                          "count": len(pos), "type": "VEC3",
                          "min": pos.min(axis=0).round(4).tolist(),
                          "max": pos.max(axis=0).round(4).tolist()})
        accessors.append({"bufferView": len(buffer_views) - 1, "componentType": 5125,
                          "count": len(idx), "type": "SCALAR"})
        rgb = hex_rgb(nd["color"])
        materials.append({"name": nd["material"],
                          "pbrMetallicRoughness": {
                              "baseColorFactor": [round(c, 4) for c in rgb] + [1.0],
                              "metallicFactor": 0.75 if "7075" in nd["material"] else 0.05,
                              "roughnessFactor": 0.35 if "7075" in nd["material"] else 0.7}})
        meshes.append({"name": nd["name"], "primitives": [{
            "attributes": {"POSITION": len(accessors) - 2}, "indices": len(accessors) - 1,
            "material": len(materials) - 1}]})
        gnodes.append({"name": nd["name"], "mesh": len(meshes) - 1,
                       "extras": {"part": nd["name"], "material": nd["material"]}})

    blob = b"".join(bin_parts)
    gltf = {
        "asset": {"version": "2.0", "generator": "gauss-asset/1.0"},
        "scene": 0,
        "scenes": [{"name": scene, "nodes": list(range(len(gnodes)))}],
        "nodes": gnodes, "meshes": meshes, "materials": materials,
        "accessors": accessors, "bufferViews": buffer_views,
        "buffers": [{"byteLength": len(blob)}],
    }
    js = json.dumps(gltf, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    while len(js) % 4:
        js += b" "
    total = 12 + 8 + len(js) + 8 + len(blob)
    out = bytearray()
    out += struct.pack("<III", 0x46546C67, 2, total)
    out += struct.pack("<II", len(js), 0x4E4F534A) + js
    out += struct.pack("<II", len(blob), 0x004E4942) + blob
    with open(path, "wb") as fh:
        fh.write(bytes(out))
    return {"path": path, "bytes": len(out), "nodes": len(gnodes),
            "triangles": int(sum(len(n["tris"]) for n in nodes))}


def main() -> int:
    ap = argparse.ArgumentParser(description="Gauss-9 平台 3D 资产")
    ap.add_argument("--parts", default="work/gauss/parts")
    ap.add_argument("--print", dest="pr", default="work/gauss/print")
    ap.add_argument("--out", default="deliverables/gauss")
    args = ap.parse_args()

    os.makedirs(args.out, exist_ok=True)
    nodes = []
    missing = []

    def add(name, layout, stl_path):
        dx, dy, dz, rx, ry, rz, color, mat = layout
        verts, _ = read_stl(stl_path)
        verts = verts @ rot_matrix(rx, ry, rz).T + np.array([dx, dy, dz])
        nodes.append({"name": name, "tris": verts.reshape(-1, 3, 3),
                      "color": color, "material": mat,
                      "bbox": [verts.min(axis=0).round(2).tolist(),
                               verts.max(axis=0).round(2).tolist()]})

    for part, lay in LAYOUT.items():
        p = os.path.join(args.parts, "stl", f"{part}.stl")
        if os.path.exists(p):
            add(part, lay, p)
        else:
            missing.append(p)
    for part, lay in PRINT_LAYOUT.items():
        p = os.path.join(args.pr, "stl", f"{part}.stl")
        if os.path.exists(p):
            add(part, lay, p)
        else:
            missing.append(p)

    # 外购件：只给包络盒
    for name, (center, size, color, mat) in {
        "reddot": ((20.0, 0.0, 40.0), (70.0, 40.0, 45.0), "#151719", "红点瞄具（外购）"),
        "display": ((-20.0, 0.0, 40.0), (40.0, 4.0, 40.0), "#0D1013", "1.3in IPS（外购）"),
        "battery_pack": ((-140.0, 0.0, -60.0), (130.0, 46.0, 60.0), "#2A2E31",
                         "6S 5Ah 电池包（外购）"),
        "igbt_module": ((120.0, 0.0, -18.0), (80.0, 50.0, 22.0), "#26292C", "IGBT 模块（外购）"),
    }.items():
        tris = box_mesh(center, size).reshape(-1, 3, 3)
        nodes.append({"name": name, "tris": tris, "color": color, "material": mat,
                      "bbox": [tris.reshape(-1, 3).min(axis=0).round(2).tolist(),
                               tris.reshape(-1, 3).max(axis=0).round(2).tolist()]})

    glb = write_glb(os.path.join(args.out, "gauss_assembled.glb"), nodes, "Gauss-9")
    lo = np.min([n["bbox"][0] for n in nodes], axis=0).tolist()
    hi = np.max([n["bbox"][1] for n in nodes], axis=0).tolist()
    asset = {
        "schema": "yuheng/asset@1",
        "product": "Gauss-9 磁轨手持电磁投射样机",
        "sku": "gauss",
        "units": "mm",
        "up_axis": "Z",
        "forward_axis": "+X（枪口方向）",
        "generated_from": "product-chain nominal STL（零件级，各自原点居中）",
        "assembly_note": "摆位是装配示意，不是公差装配；真实装配见 docs/gauss/docs/ASSEMBLY.md",
        "bbox_mm": [lo, hi],
        "size_mm": [round(hi[i] - lo[i], 1) for i in range(3)],
        "nodes": [{"name": n["name"], "material": n["material"],
                   "color": n["color"], "bbox_mm": n["bbox"]} for n in nodes],
        "glb": "gauss_assembled.glb",
        "materials": "materials.json",
        "disclaimer": "演示件、非武器；本资产仅用于形态评审与展示，不构成可制造装配",
    }
    with open(os.path.join(args.out, "asset.json"), "w", encoding="utf-8") as fh:
        json.dump(asset, fh, ensure_ascii=False, indent=2)

    mats = {}
    for n in nodes:
        mats.setdefault(n["material"], {"label": n["material"], "color": n["color"],
                                        "parts": []})["parts"].append(n["name"])
    for k, v in mats.items():
        v["metallic"] = 0.75 if "7075" in k else 0.05
        v["roughness"] = 0.35 if "7075" in k else 0.7
    with open(os.path.join(args.out, "materials.json"), "w", encoding="utf-8") as fh:
        json.dump({"schema": "yuheng/materials@1", "sku": "gauss",
                   "note": "外观示意色，非贴图；7075 为阳极黑，PC/TPE 为哑光灰",
                   "materials": mats}, fh, ensure_ascii=False, indent=2)

    print(json.dumps({"glb": glb, "asset_nodes": len(nodes), "size_mm": asset["size_mm"],
                      "missing_stl": missing}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
