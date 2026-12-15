"""资产图：从 lineart-output 产物构建可拆合 3D 资产，并支持拆件 / 合并 / 插槽 / 材质合成。"""

from __future__ import annotations

import json
import math
import os

import numpy as np

from . import mathutil as mu
from . import primitives as P
from . import uv as uvl
from .mesh import Mesh

KEYWORD_DEPTH = [
    (("桨", "prop", "blade", "叶片"), ("thin", 0.035)),
    (("螺丝", "screw", "螺栓", "铆钉", "卡扣"), ("ratio", 0.28)),
    (("机臂", "arm", "tube", "杆"), ("ratio", 0.20)),
    (("机身", "body", "fuselage", "外壳", "壳体", "screen", "屏幕"), ("ratio", 0.50)),
    (("电机", "motor", "云台", "gimbal"), ("ratio", 0.72)),
    (("电池", "battery"), ("ratio", 0.45)),
    (("眼", "eye", "eyeball"), ("ratio", 0.90)),
    (("虹膜", "iris", "瞳孔", "pupil", "角膜"), ("layer", 0.02)),
    (("睫", "lash", "眉", "brow"), ("layer", 0.015)),
    (("唇", "lip", "嘴", "mouth"), ("ratio", 0.40)),
    (("鼻", "nose", "nostril"), ("ratio", 0.65)),
    (("耳", "ear", "耳廓"), ("ratio", 0.30)),
    (("发", "hair", "发丝"), ("ratio", 0.40)),
    (("头", "head", "面", "face", "颅"), ("ratio", 0.62)),
    (("躯干", "torso", "胸", "chest", "身体", "body_mass"), ("ratio", 0.52)),
    (("臂", "arm", "腿", "leg", "肢", "手", "足"), ("ratio", 0.85)),
]

METAL_WORDS = ("金属", "铝", "钢", "铜", "电机", "螺丝", "轴承", "motor", "metal", "aluminium")
GLASS_WORDS = ("玻璃", "镜片", "lens", "glass", "角膜", "虹膜", "瞳孔")
RUBBER_WORDS = ("橡胶", "轮胎", "垫", "rubber", "seal")
SOFT_WORDS = ("皮肤", "唇", "肉", "skin", "lip", "黏膜", "舌")


def _match(rules, label: str, default):
    text = str(label).lower()
    for words, val in rules:
        if any(w.lower() in text for w in words):
            return val
    return default


def _depth_of(label: str, level: int, w: float, h: float, kind: str) -> float:
    rule = _match(KEYWORD_DEPTH, label, None)
    if rule:
        mode, val = rule
        return max(1e-4, val * (max(w, h) if mode == "thin" else min(w, h)))
    base = {1: 0.5, 2: 0.45, 3: 0.3}.get(int(level), 0.4)
    if kind == "ellipsoid":
        base = 0.85
    if kind == "cylinder":
        base = 0.95
    return max(1e-4, base * min(w, h))


def _material_of(label: str, color_hex: str, family: str = "") -> dict:
    text = str(label).lower()
    metal = 0.0
    rough = 0.55
    if any(w.lower() in text for w in METAL_WORDS):
        metal, rough = 0.85, 0.34
    elif any(w.lower() in text for w in GLASS_WORDS):
        metal, rough = 0.0, 0.08
    elif any(w.lower() in text for w in RUBBER_WORDS):
        metal, rough = 0.0, 0.92
    elif any(w.lower() in text for w in SOFT_WORDS):
        metal, rough = 0.0, 0.62
    return {
        "name": f"mat_{mu_slug(label)}",
        "base_color": color_hex if color_hex else "#B4B4B4",
        "roughness": rough,
        "metallic": metal,
        "family": family,
    }


def _mix_hex(a: str, b: str, t: float) -> str:
    try:
        ra, ga, ba = int(a[1:3], 16), int(a[3:5], 16), int(a[5:7], 16)
        rb, gb, bb = int(b[1:3], 16), int(b[3:5], 16), int(b[5:7], 16)
    except Exception:
        return a
    return "#%02X%02X%02X" % (int(ra * (1 - t) + rb * t), int(ga * (1 - t) + gb * t),
                              int(ba * (1 - t) + bb * t))


def _dominant_hex(rgb: np.ndarray) -> str:
    """一组 0~1 RGB 的代表色（中位数，抗高光/阴影极值）。"""
    arr = np.asarray(rgb, dtype=np.float64).reshape(-1, 3)
    if not arr.size:
        return "#CDB39F"
    med = np.median(arr, axis=0)
    return "#%02X%02X%02X" % tuple(int(np.clip(v * 255, 0, 255)) for v in med)


def mu_slug(text: str) -> str:
    keep = []
    for ch in str(text):
        if ch.isalnum() or ch in "-_":
            keep.append(ch)
        else:
            keep.append("_")
    out = "".join(keep).strip("_")
    while "__" in out:
        out = out.replace("__", "_")
    return out or "part"


class Part:
    def __init__(self, pid: str, label: str, level: int):
        self.id = pid
        self.label = label
        self.level = int(level)
        self.parent: str | None = None
        self.children: list[str] = []
        self.mesh: Mesh | None = None
        self.transform = np.eye(4)
        self.material: dict = {"name": f"mat_{mu_slug(label)}", "base_color": "#B4B4B4", "roughness": 0.55, "metallic": 0.0}
        self.visibility = "visible"
        self.confidence = 1.0
        self.source: dict = {}
        self.sockets: list[dict] = []
        self.tags: list[str] = []

    def world_mesh(self) -> Mesh:
        m = self.mesh.copy() if self.mesh is not None else Mesh(np.zeros((0, 3)), np.zeros((0, 3), int))
        return m.apply(self.transform)

    def to_dict(self) -> dict:
        return {
            "id": self.id,
            "label": self.label,
            "level": self.level,
            "parent": self.parent,
            "children": list(self.children),
            "visibility": self.visibility,
            "confidence": round(float(self.confidence), 3),
            "material": self.material,
            "transform": [round(float(v), 6) for v in np.asarray(self.transform).reshape(-1)],
            "source": self.source,
            "sockets": self.sockets,
            "tags": self.tags,
            "mesh_stats": self.mesh.stats() if self.mesh is not None else {},
        }


class Asset:
    def __init__(self, name: str = "asset", subject_type: str = "artifact"):
        self.name = name
        self.subject_type = subject_type
        self.parts: dict[str, Part] = {}
        self.order: list[str] = []
        self.meta: dict = {}
        self.textures: dict[str, dict] = {}
        self.uv_report: dict = {}

    # ------------------------------------------------------------ 组装

    def add(self, part: Part) -> Part:
        if part.id in self.parts:
            raise ValueError(f"重复部位 id: {part.id}")
        self.parts[part.id] = part
        self.order.append(part.id)
        if part.parent and part.parent in self.parts:
            self.parts[part.parent].children.append(part.id)
        return part

    def roots(self) -> list[str]:
        return [p for p in self.order if not self.parts[p].parent]

    def children_of(self, pid: str) -> list[str]:
        return list(self.parts[pid].children)

    def world_parts(self) -> list[tuple[Mesh, str, str]]:
        out = []
        for pid in self.order:
            p = self.parts[pid]
            m = p.world_mesh()
            if len(m.faces):
                m.meta["name"] = f"{pid}_{p.label}"
                out.append((m, p.material.get("base_color", "#B4B4B4"), pid))
        return out

    def bounds(self):
        pts = [p.world_mesh().verts for p in self.parts.values() if p.mesh is not None and len(p.mesh.faces)]
        pts = [x for x in pts if len(x)]
        if not pts:
            z = np.zeros(3)
            return z, z
        allp = np.vstack(pts)
        return allp.min(axis=0), allp.max(axis=0)

    def stats(self) -> dict:
        tris = sum(len(p.mesh.faces) for p in self.parts.values() if p.mesh is not None)
        verts = sum(len(p.mesh.verts) for p in self.parts.values() if p.mesh is not None)
        lo, hi = self.bounds()
        return {
            "name": self.name,
            "subject_type": self.subject_type,
            "parts": len(self.parts),
            "levels": {k: sum(1 for p in self.parts.values() if p.level == k) for k in sorted({p.level for p in self.parts.values()})},
            "triangles": int(tris),
            "vertices": int(verts),
            "size": [round(float(v), 4) for v in (hi - lo)],
            "bounds_min": [round(float(v), 4) for v in lo],
            "bounds_max": [round(float(v), 4) for v in hi],
        }

    # ------------------------------------------------------------ 插槽

    def auto_sockets(self, default_radius_ratio: float = 0.28) -> dict:
        count = 0
        for pid in self.order:
            p = self.parts[pid]
            if not p.parent or p.parent not in self.parts:
                continue
            parent = self.parts[p.parent]
            cm = p.world_mesh()
            pm = parent.world_mesh()
            if len(cm.verts) == 0 or len(pm.verts) == 0:
                continue
            c_lo, c_hi = cm.bounds()
            p_lo, p_hi = pm.bounds()
            c = (c_lo + c_hi) / 2
            pc = (p_lo + p_hi) / 2
            pos = np.clip(c, p_lo, p_hi)
            direction = mu.normalize(c - pc)
            radius = float(min(c_hi - c_lo) * default_radius_ratio)
            p.sockets = [
                {
                    "name": f"{pid}_joint",
                    "position": [round(float(v), 5) for v in pos],
                    "normal": [round(float(v), 5) for v in direction],
                    "radius": round(max(radius, 1e-4), 5),
                    "mate": p.parent,
                }
            ]
            count += 1
        return {"sockets": count}

    def attach(self, child_id: str, socket_name: str | None = None) -> dict:
        """把子件按插槽对位拼回父件（拆合的可逆操作）。"""
        child = self.parts[child_id]
        if not child.parent:
            return {"attached": False, "reason": "没有父级"}
        parent = self.parts[child.parent]
        sock = None
        for s in child.sockets:
            if socket_name is None or s["name"] == socket_name:
                sock = s
                break
        if not sock:
            return {"attached": False, "reason": "缺少插槽，请先运行 auto_sockets"}
        target = np.array(sock["position"], dtype=np.float64)
        cm = child.world_mesh()
        c = cm.center()
        delta = target - c
        child.transform = mu.make_transform(translate=delta) @ child.transform
        return {"attached": True, "child": child.id, "parent": parent.id, "delta": [float(v) for v in delta]}

    # ------------------------------------------------------------ 拆合

    def disassemble(self, factor: float = 0.35, axes: str = "xyz") -> dict:
        """沿"从资产中心指向部件中心"的方向外扩，生成爆炸图与拆卸矩阵。"""
        lo, hi = self.bounds()
        center = (lo + hi) / 2
        scale = float(max(hi - lo)) or 1.0
        moves = {}
        for pid in self.order:
            p = self.parts[pid]
            if p.level <= 1:
                vec = p.world_mesh().center() - center
                vec = mu.normalize(vec)
            else:
                vec = p.world_mesh().center() - center
                vec = mu.normalize(vec)
                if np.linalg.norm(vec) < 1e-6:
                    vec = np.array([0.0, 0.0, 1.0])
            depth_boost = 1.0 + 0.6 * max(0, p.level - 1)
            delta = vec * scale * factor * depth_boost
            if "x" not in axes:
                delta[0] = 0
            if "y" not in axes:
                delta[1] = 0
            if "z" not in axes:
                delta[2] = 0
            p.transform = mu.make_transform(translate=delta) @ p.transform
            moves[pid] = [round(float(v), 5) for v in delta]
        return {"factor": factor, "moves": moves}

    def merge_parts(self, ids: list[str], op: str = "join", keep_source: bool = False) -> dict:
        """合并：join=节点级合并（保留材质/U​​V）；union=布尔并（流形外壳，UV 需重做）。"""
        ids = [i for i in ids if i in self.parts]
        if len(ids) < 2:
            return {"merged": False, "reason": "至少需要 2 个部位"}
        from .csg import boolean

        meshes = [self.parts[i].world_mesh() for i in ids]
        mats = [self.parts[i].material for i in ids]
        if op == "union":
            out = meshes[0]
            for m in meshes[1:]:
                out = boolean(out, m, "union")
            out.fmat = np.zeros(len(out.faces), dtype=np.int64)
            material = {**mats[0], "name": f"mat_{mu_slug('_'.join(ids))}"}
            materials = [material]
            uv_done = False
        else:
            out = Mesh.merge_all(meshes)
            materials = []
            for k, m in enumerate(mats):
                materials.append({**m, "name": f"{m.get('name','mat')}_{k}"})
            uv_done = True
        label = "+".join(self.parts[i].label for i in ids)
        pid = "U" + str(len([k for k in self.parts if k.startswith("U")]) + 1)
        new = Part(pid, label, min(self.parts[i].level for i in ids))
        new.mesh = out.apply(np.linalg.inv(np.eye(4)))
        # 几何已烘焙到世界坐标，transform 置为单位阵
        new.transform = np.eye(4)
        new.material = materials[0]
        new.materials = materials
        new.source = {"merged_from": ids, "op": op}
        new.mesh.meta["materials"] = materials
        new.visibility = "derived"
        self.add(new)
        if not keep_source:
            for i in ids:
                self.remove(i)
        return {"merged": True, "id": pid, "op": op, "materials": len(materials), "uv_rebuilt": not uv_done}

    def remove(self, pid: str):
        p = self.parts.pop(pid, None)
        if not p:
            return
        for c in list(p.children):
            if c in self.parts:
                self.parts[c].parent = None
        if p.parent and p.parent in self.parts:
            self.parts[p.parent].children = [c for c in self.parts[p.parent].children if c != pid]
        self.order = [o for o in self.order if o != pid]

    # ------------------------------------------------------------ 序列化

    def to_dict(self) -> dict:
        return {
            "name": self.name,
            "subject_type": self.subject_type,
            "meta": self.meta,
            "stats": self.stats(),
            "uv": self.uv_report,
            "parts": [self.parts[pid].to_dict() for pid in self.order],
        }

    def save_json(self, path: str) -> str:
        os.makedirs(os.path.dirname(os.path.abspath(path)) or ".", exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            json.dump(self.to_dict(), f, ensure_ascii=False, indent=2)
        return path

    def save(self, path: str) -> str:
        """资产 = asset.json（结构/材质/插槽）+ .meshes.npz（几何）。"""
        self.save_json(path)
        arrays = {}
        for pid in self.order:
            m = self.parts[pid].mesh
            if m is None:
                continue
            arrays[f"{pid}|verts"] = m.verts
            arrays[f"{pid}|faces"] = m.faces
            arrays[f"{pid}|uv"] = m.uv
            arrays[f"{pid}|fmat"] = m.fmat
        npz = os.path.splitext(path)[0] + ".meshes.npz"
        np.savez_compressed(npz, **arrays)
        return npz

    @staticmethod
    def load(path: str) -> "Asset":
        asset = Asset.load_json(path)
        npz = os.path.splitext(path)[0] + ".meshes.npz"
        if os.path.exists(npz):
            data = np.load(npz)
            for pid in asset.order:
                key = f"{pid}|verts"
                if key not in data:
                    continue
                asset.parts[pid].mesh = Mesh(
                    data[key], data[f"{pid}|faces"], data[f"{pid}|uv"], data[f"{pid}|fmat"]
                )
        return asset

    @staticmethod
    def load_json(path: str) -> "Asset":
        with open(path, "r", encoding="utf-8-sig") as f:
            data = json.load(f)
        asset = Asset(data.get("name", "asset"), data.get("subject_type", "artifact"))
        asset.meta = data.get("meta", {})
        for pd in data.get("parts", []):
            p = Part(pd["id"], pd.get("label", pd["id"]), pd.get("level", 1))
            p.parent = pd.get("parent")
            p.children = list(pd.get("children", []))
            p.visibility = pd.get("visibility", "visible")
            p.confidence = float(pd.get("confidence", 1.0))
            p.material = pd.get("material", p.material)
            p.source = pd.get("source", {})
            p.sockets = pd.get("sockets", [])
            p.tags = pd.get("tags", [])
            m = pd.get("transform")
            p.transform = np.array(m, dtype=np.float64).reshape(4, 4) if m else np.eye(4)
            asset.parts[p.id] = p
            asset.order.append(p.id)
        return asset


# ---------------------------------------------------------------- 从 lineart 产物构建


def fit_frames(asset: Asset, max_ratio: float = 20.0, min_ratio: float = 0.05) -> dict:
    """返工步骤：把每个部件的投影框对齐回原稿 bbox（等比/非等比缩放），
    消除图元选择带来的尺寸误差；缩放系数超出安全范围的不动并报告。"""
    hu = float(asset.meta.get("height_units", 2.0)) or 2.0
    W, H = asset.meta.get("image_size", [1, 1])
    aspect = float(W) / max(float(H), 1e-9)
    fitted, skipped = 0, []
    residuals = []
    for pid in asset.order:
        part = asset.parts[pid]
        if part.mesh is None or not len(part.mesh.faces):
            continue
        if part.source.get("frame_source") == "mask_contour":
            continue  # 已是原稿轮廓，不能再被标注框拉伸
        if "decal" in part.tags or part.source.get("frame_source") in ("mask_shell", "mask_relief_solid"):
            continue  # 壳片/基体是同一张曲面的子集，拉伸会脱离基体表面（出现浮块）
        bb = part.source.get("bbox_norm")
        if not bb or bb[2] <= 1e-5 or bb[3] <= 1e-5:
            skipped.append(pid)
            continue
        target_w = bb[2] * hu * aspect
        target_h = bb[3] * hu
        cur = part.mesh.size()
        if cur[0] <= 1e-9 or cur[1] <= 1e-9:
            skipped.append(pid)
            continue
        sx, sy = target_w / cur[0], target_h / cur[1]
        if not (min_ratio <= sx <= max_ratio and min_ratio <= sy <= max_ratio):
            skipped.append(pid)
            continue
        part.mesh.verts[:, 0] *= sx
        part.mesh.verts[:, 1] *= sy
        part.mesh.meta["frame_fit"] = [round(float(sx), 4), round(float(sy), 4)]
        part.mesh._normals = None
        fitted += 1
        residuals.append(max(abs(sx - 1), abs(sy - 1)))
    return {
        "fitted": fitted,
        "skipped": skipped,
        "max_scale_deviation": round(float(max(residuals)), 4) if residuals else 0.0,
    }


def mark_containers(asset: Asset, cover_ratio: float = 0.85) -> dict:
    """识别"只是分组"的层级节点（不生成实体网格）。

    判据：子件的包围框并集在两个轴向都覆盖了父框的 ≥ cover_ratio。
    这说明父节点没有自己的额外体量，只是把子件圈在一起（如"机臂""动力单元"），
    若给它建实体，会在剪影里变成一块盖住全部子件的大板。
    反之（如"机身"带有上壳、电池仓等细节件，子件只占其中一部分）父节点仍是实体。
    """
    marked = []
    for pid in asset.order:
        p = asset.parts[pid]
        kids = [c for c in p.children if c in asset.parts]
        if not kids:
            continue
        pb = p.source.get("bbox_norm")
        if not pb or pb[2] <= 1e-6 or pb[3] <= 1e-6:
            continue
        xs0, ys0, xs1, ys1 = [], [], [], []
        for c in kids:
            cb = asset.parts[c].source.get("bbox_norm")
            if not cb:
                continue
            xs0.append(cb[0])
            ys0.append(cb[1])
            xs1.append(cb[0] + cb[2])
            ys1.append(cb[1] + cb[3])
        if not xs0:
            continue
        cover_x = (max(xs1) - min(xs0)) / pb[2]
        cover_y = (max(ys1) - min(ys0)) / pb[3]
        if cover_x >= cover_ratio and cover_y >= cover_ratio:
            p.mesh = None
            p.visibility = "group"
            p.tags = list(dict.fromkeys(p.tags + ["group", "container"]))
            marked.append(pid)
    return {"containers": marked}


def _load_json(path):
    if path and os.path.exists(path):
        with open(path, "r", encoding="utf-8-sig") as f:
            return json.load(f)
    return None


CREATURE_SHAPES = [
    (("虹膜", "iris", "瞳孔", "pupil", "角膜"), "cylinder"),
    (("睫", "lash", "眉", "brow"), "plate"),
    (("唇", "lip", "嘴", "口", "mouth"), "ellipsoid"),
    (("鼻", "nose", "nostril"), "ellipsoid"),
    (("耳", "ear", "耳廓"), "ellipsoid"),
    (("眼", "eye", "眼球"), "ellipsoid"),
    (("发", "hair", "发丝"), "ellipsoid"),
    (("面", "脸", "头", "颅", "face", "head"), "ellipsoid"),
    (("颈", "脖", "neck"), "cylinder"),
    (("臂", "腿", "肢", "手", "足", "arm", "leg"), "cylinder"),
    (("躯干", "胸", "torso", "chest"), "ellipsoid"),
]


def _pick_primitive(label: str, geom_prim: str, subject_type: str) -> str:
    text = str(label).lower()
    if any(w in text for w in ("桨", "prop", "blade", "叶片")):
        return "blade"
    if any(w in text for w in ("螺丝", "screw", "螺栓", "铆钉")):
        return "screw"
    if subject_type == "creature":
        # 生命体优先按语义形状建模：脸=椭球、颈=圆柱……几何框的 "box" 不再一律变盒子
        for words, kind in CREATURE_SHAPES:
            if any(w.lower() in text for w in words):
                return kind
    if any(w in text for w in ("耳", "ear")):
        return "ellipsoid"
    mapping = {"circle": "cylinder", "circle_fallback": "cylinder", "ellipse": "ellipsoid",
               "box": "rounded_box", "polygon": "extrude"}
    if geom_prim in mapping:
        return mapping[geom_prim]
    return "rounded_box"



def build_from_lineart(
    run_dir: str,
    out_name: str | None = None,
    subject_type: str | None = None,
    height_units: float = 2.0,
    bevel_ratio: float = 0.06,
    depth_scale: float = 1.0,
    min_part_px: float = 8.0,
    detail: str = "low",
    fit: str = "auto",
    curve: bool = True,
) -> Asset:
    """读取 lineart-output 的 4 份 JSON + 掩码，生成可拆合资产（不含烘焙）。

    fit：
    - "auto"：02_mask/alpha 有效时用 "mask"，否则 "oriented"；
    - "mask"：大件按原稿轮廓挤出（斜置机臂、菱形机身贴合），小件回退图元；
    - "oriented"：细长件用掩码主轴旋转框（治斜置结构），其余用图元；
    - "primitive"：全部按标注框做图元，完全不依赖掩码。

    curve：True 时弧面件用多截面放样（loft_blend，面过渡）替代恒定截面 extrude，
           把"弧形过渡靠拼接"改为真实放样；前视剪影不变。
    """
    from . import mask as maskmod

    run_dir = os.path.abspath(run_dir)
    ann = None
    for cand in (
        os.path.join(run_dir, "annotate", "annotations.enriched.json"),
        os.path.join(run_dir, "annotations.enriched.json"),
        os.path.join(run_dir, "annotations.json"),
    ):
        ann = _load_json(cand)
        if ann:
            break
    if not ann:
        raise FileNotFoundError("缺少 annotations.enriched.json / annotations.json")
    geom = _load_json(os.path.join(run_dir, "geometry", "geometry_params.json"))
    color = _load_json(os.path.join(run_dir, "color", "color_report.json"))

    subject_type = subject_type or (ann.get("subject", {}) or {}).get("type", "artifact")
    name = out_name or os.path.basename(run_dir.rstrip("\\/"))

    geom_parts = {}
    geom_size = None
    if geom:
        size = geom.get("size") or [0, 0]
        geom_size = (float(size[0]), float(size[1]))
        for gp in geom.get("parts", []):
            geom_parts[gp.get("id")] = gp
    color_parts = {cp.get("id"): cp for cp in (color or {}).get("parts", [])}

    ann_parts = ann.get("parts", [])
    if not ann_parts:
        raise ValueError("annotations 中没有 parts")

    # 以实际线稿图尺寸为准（geometry 可能来自另一次运行，尺寸/长宽比不一致）
    img_w = img_h = None
    subject_img = None
    for cand in (os.path.join(run_dir, "lineart", "01_original_subject.png"),
                 os.path.join(run_dir, "01_original_subject.png")):
        if os.path.exists(cand):
            try:
                from PIL import Image
                import cv2

                with Image.open(cand) as im:
                    img_w, img_h = float(im.width), float(im.height)
                subject_img = cv2.imdecode(np.fromfile(cand, dtype=np.uint8), cv2.IMREAD_COLOR)
            except Exception:
                img_w = img_h = None
                subject_img = None
            break
    if img_w is None:
        if geom_size:
            img_w, img_h = geom_size
        else:
            img_w, img_h = 1.0, 1.0

    geom_consistent = True
    if geom_size and geom_size[0] > 0:
        ar_a = img_w / max(img_h, 1e-9)
        ar_g = geom_size[0] / max(geom_size[1], 1e-9)
        geom_consistent = abs(ar_a - ar_g) / max(ar_a, 1e-9) < 0.06

    asset = Asset(name, subject_type)
    asset.meta = {
        "source_run": run_dir,
        "image_size": [img_w, img_h],
        "geometry_size": list(geom_size) if geom_size else None,
        "geometry_consistent": bool(geom_consistent),
        "height_units": height_units,
        "coordinate_system": "Y-up, +Z toward viewer, orthographic front view = source image",
        "built_by": "meshforge.build_from_lineart",
    }
    scale = height_units / max(img_h, 1e-9)
    mask_img, mask_src = maskmod.load_subject_mask(run_dir)
    eff_fit = fit
    if subject_type == "creature":
        # 生命体不吃"整体剪影挤出"：每个标注框里的掩码都是同一块胸像，
        # 逐件挤出会得到一叠互相复制的整身片；改用语义图元 + 主体基体
        eff_fit = "primitive"
    elif fit == "auto":
        eff_fit = "mask" if mask_src in ("02_mask", "alpha") else "oriented"
    asset.meta["mask_source"] = mask_src
    asset.meta["fit"] = eff_fit

    base_depth = 0.0
    relief_height = None
    base_solid = None
    base_face_px = base_face_py = None
    base_face_inside = None
    base_face_rgb = None
    if mask_img is not None and mask_img.any():
        import cv2

        dt = cv2.distanceTransform(mask_img.astype(np.uint8), cv2.DIST_L2, 5)
        dt = dt / max(1e-6, float(dt.max()))
        # 浅浮雕：只做出可读的体积；生命体略厚（胸像），人造物更薄（硬表面）
        depth_k = 0.26 if subject_type == "creature" else 0.10
        relief_height = depth_k * min(img_w, img_h) * np.power(dt, 0.55)
        relief_height = cv2.GaussianBlur(relief_height, (0, 0), max(1.0, 0.018 * min(img_h, img_w)))
        step_px = max(5, int(round(min(img_w, img_h) / 320.0)))
        solid = P.grid_relief(mask_img.astype(bool), relief_height, step=step_px, scale=scale,
                              thickness=None)
        if len(solid.faces):
            base_depth = float(relief_height.max()) * scale
            solid = solid.translated((-img_w * scale / 2.0, img_h * scale / 2.0, 0.0))
            solid.meta.update({"name": "B0_主体基体", "part_id": "B0", "primitive": "relief"})
            # 基体面片颜色直接取自原稿：形变再大也不丢五官，避免"贴片补丁"感
            _H, _W = mask_img.shape
            _cent = solid.verts[solid.faces].mean(axis=1)
            _px = np.rint(_cent[:, 0] / scale + img_w / 2.0).astype(np.int64)
            _py = np.rint(img_h / 2.0 - _cent[:, 1] / scale).astype(np.int64)
            _valid = (_px >= 0) & (_px < _W) & (_py >= 0) & (_py < _H)
            base_face_px = np.clip(_px, 0, _W - 1)
            base_face_py = np.clip(_py, 0, _H - 1)
            base_face_inside = _valid & mask_img[base_face_py, base_face_px]
            if subject_img is not None:
                bgr = subject_img[base_face_py, base_face_px][:, ::-1].astype(np.float64) / 255.0
                solid.meta["fcolors"] = bgr
                base_face_rgb = bgr
                face_color = _dominant_hex(bgr[base_face_inside]) if base_face_inside.any() else "#CDB39F"
            else:
                face_color = (color_parts.get("O1", {}) or {}).get("color_hex") or "#CDB39F"
            base = Part("B0", "主体基体", 0)
            base.mesh = solid
            base.tags = ["base", "relief", "solid", subject_type]
            base.source = {
                "bbox_norm": [0.0, 0.0, 1.0, 1.0],
                "depth_units": round(float(base_depth), 5),
                "surface_z": round(float(base_depth), 5),
                "frame_source": "mask_relief_solid",
                "color_hex": face_color,
                "visibility": "visible",
            }
            base.material = {"name": "mat_base_body", "base_color": face_color, "roughness": 0.72,
                             "metallic": 0.0, "family": "neutral"}
            base.transform = mu.make_transform(translate=(0.0, 0.0, 0.0))
            asset.add(base)
            asset.meta["base_body"] = {"id": "B0", "depth_units": round(float(base_depth), 5),
                                       "vertices": int(solid.verts.shape[0])}
            base_solid = solid

    for ap in ann_parts:
        pid = ap.get("id")
        label = ap.get("label", pid)
        level = int(ap.get("level", 1))
        gp = geom_parts.get(pid, {})
        cp = color_parts.get(pid, {})

        bbox = ap.get("bbox") or [0.5, 0.5, 0.05, 0.05]
        ann_cx = (float(bbox[0]) + float(bbox[2]) / 2) * img_w
        ann_cy = (float(bbox[1]) + float(bbox[3]) / 2) * img_h
        ann_w, ann_h = float(bbox[2]) * img_w, float(bbox[3]) * img_h
        geom_bbox_norm = None
        use_geom = False
        if gp.get("size") and geom_size and geom_consistent:
            gw, gh = geom_size
            gsx, gsy = float(gp["size"][0]), float(gp["size"][1])
            gcx, gcy = [float(v) for v in gp.get("center", [gw / 2, gh / 2])]
            geom_bbox_norm = [round(gcx / gw, 4), round(gcy / gh, 4), round(gsx / gw, 4), round(gsy / gh, 4)]
            # geometry 由真实掩码轮廓拟合而来，比手写标注框可信
            use_geom = not (gsx < min_part_px and gsy < min_part_px)
        if use_geom:
            w_px, h_px = float(gp["size"][0]), float(gp["size"][1])
            cx, cy = [float(v) for v in gp.get("center", [img_w / 2, img_h / 2])]
            angle = float(gp.get("angle", 0.0) or 0.0)
        else:
            w_px, h_px = ann_w, ann_h
            cx, cy = ann_cx, ann_cy
            angle = 0.0
        if max(w_px, h_px) < min_part_px:
            continue
        w = max(w_px * scale, 1e-4)
        h = max(h_px * scale, 1e-4)
        th = math.radians(angle)
        # 旋转后的轴对齐包围尺寸（geometry 的 angle 是图像平面内的旋转）
        aw = abs(w * math.cos(th)) + abs(h * math.sin(th))
        ah = abs(w * math.sin(th)) + abs(h * math.cos(th))
        kind = _pick_primitive(label, gp.get("primitive", ""), subject_type)

        surface_px = 0.0
        if relief_height is not None:
            sy = int(np.clip(cy, 0, img_h - 1))
            sx = int(np.clip(cx, 0, img_w - 1))
            surface_px = float(relief_height[sy, sx])

        # 细长件：按掩码主轴拟合定向框（斜置机臂/起落架不再外溢，也不缩水）
        poly_units = None
        frame_source = "geometry" if use_geom else "annotation"
        if base_solid is None and eff_fit in ("oriented", "mask") and mask_img is not None:
            oe = maskmod.oriented_extent(mask_img, bbox, (img_w, img_h), min_fill=0.3)
            if oe is not None:
                ang, ocx, ocy, ow, oh, _fill = oe
                aspect = max(ow, oh) / max(min(ow, oh), 1e-6)
                if aspect >= 1.8:
                    angle = ang
                    cx, cy = ocx, ocy
                    w_px, h_px = ow, oh
                    w = max(w_px * scale, 1e-4)
                    h = max(h_px * scale, 1e-4)
                    th = math.radians(angle)
                    aw = abs(w * math.cos(th)) + abs(h * math.sin(th))
                    ah = abs(w * math.sin(th)) + abs(h * math.cos(th))
                    frame_source = "mask_oriented"

        # 大件优先按原稿轮廓挤出：斜置机臂、菱形机身、桨叶外形都能贴合
        if base_solid is None and eff_fit == "mask" and mask_img is not None and (float(bbox[2]) * float(bbox[3])) >= 0.008:
            poly_px = maskmod.contour_polygon(mask_img, bbox, (img_w, img_h), max_fill=0.90)
            if poly_px is not None and len(poly_px) >= 3:
                pmin, pmax = poly_px.min(axis=0), poly_px.max(axis=0)
                cx = float((pmin[0] + pmax[0]) / 2.0)
                cy = float((pmin[1] + pmax[1]) / 2.0)
                w_px, h_px = float(pmax[0] - pmin[0]), float(pmax[1] - pmin[1])
                w = max(w_px * scale, 1e-4)
                h = max(h_px * scale, 1e-4)
                aw, ah = w, h
                angle = 0.0
                poly_units = np.stack(
                    [(poly_px[:, 0] - cx) * scale, -(poly_px[:, 1] - cy) * scale], axis=1
                )
                kind = "contour"
                frame_source = "mask_contour"

        depth = _depth_of(label, level, aw, ah,
                          _pick_primitive(label, gp.get("primitive", ""), subject_type)) * depth_scale
        # 裁剪到画幅内：整体比例不失真，只把越界的部件推回画面
        aw_px0, ah_px0 = aw / scale, ah / scale
        if aw_px0 > img_w:
            aw = img_w * scale
            aw_px0 = img_w
        if ah_px0 > img_h:
            ah = img_h * scale
            ah_px0 = img_h
        cx = float(np.clip(cx, aw_px0 / 2, img_w - aw_px0 / 2))
        cy = float(np.clip(cy, ah_px0 / 2, img_h - ah_px0 / 2))

        mesh = None
        fcolors = None
        if base_solid is not None:
            # 部位 = 基体表面按标注框裁下的一层"壳片"：几何与基体完全重合，
            # 装配态被基体遮住（看不到补丁/疣），拆解时作为独立零件展开。
            half_w = max(aw_px0 * 0.52, 1.0)
            half_h = max(ah_px0 * 0.52, 1.0)
            dx = (base_face_px - cx) / half_w
            dy = (base_face_py - cy) / half_h
            sel = base_face_inside & (dx * dx + dy * dy <= 1.0)
            if sel.any():
                # 只取朝外的顶面片：背面/侧壁不参与，避免悬空薄墙与双份几何
                bn = mu.triangle_normals(base_solid.verts, base_solid.faces)
                sel = sel & (bn[:, 2] > 0.35)
            if int(sel.sum()) >= 2:
                bf = base_solid.faces
                faces = bf[sel]
                used = np.unique(faces)
                remap = np.full(base_solid.verts.shape[0], -1, np.int64)
                remap[used] = np.arange(len(used), dtype=np.int64)
                mesh = Mesh(base_solid.verts[used].copy(), remap[faces], base_solid.uv[sel])
                if base_face_rgb is not None:
                    fcolors = base_face_rgb[sel]
                    mesh.meta["fcolors"] = fcolors
                mesh.meta["primitive"] = "decal"
                kind = "decal"
                depth = 0.02
                frame_source = "mask_shell"
        elif poly_units is not None:
            if curve:
                mesh = P.loft_blend(poly_units, height=max(depth, 1e-3), blend=0.14, sections=7).orient_components()
                kind = "loft_blend"
            else:
                mesh = P.extrude(poly_units, height=max(depth, 1e-3), bevel=0.0).orient_components()
            if mesh.stats()["manifold_ratio"] < 0.95:
                mesh = None
                kind = _pick_primitive(label, gp.get("primitive", ""), subject_type)
                frame_source = "geometry" if use_geom else "annotation"
        if mesh is None:
            if base_solid is not None:
                # 标注框落在剪影外/选不到基体面片：保留部位记录但不加悬浮图元
                kind = "shell_empty"
                frame_source = f"{frame_source}_empty"
            else:
                mesh = _make_mesh(kind, w, h, depth, label, level, bevel_ratio, ap, detail, curve)

        px = (cx / max(img_w, 1e-9) - 0.5) * height_units * (img_w / max(img_h, 1e-9))
        py = (0.5 - cy / max(img_h, 1e-9)) * height_units
        pz = 0.0  # 真正的层深在装配阶段按父子关系统一计算
        if kind == "decal":
            # 壳片直接从基体表面裁出来，已经站在世界坐标里，不再平移/居中
            px = py = pz = 0.0
        elif mesh is not None:
            if kind != "contour":
                mesh = mesh.rotated((0, 0, 1), -angle)
            mesh = mesh.translated((-mesh.center()[0], -mesh.center()[1], -mesh.center()[2]))
        if mesh is not None:
            mesh.meta.update({"name": f"{pid}_{label}", "part_id": pid, "primitive": kind})
        part = Part(pid, label, level)
        part.mesh = mesh
        part.transform = mu.make_transform(translate=(px, py, pz))
        part.parent = ap.get("parent")
        color_hex = cp.get("color_hex") or ap.get("color_hex") or "#B4B4B4"
        if fcolors is not None:
            # 拆解视图里每件都用自己表面的原稿代表色
            color_hex = _dominant_hex(fcolors)
        part.material = _material_of(label, color_hex, cp.get("family", ap.get("color_family", "")))
        vis = ap.get("visibility", "visible")
        part.visibility = vis
        part.confidence = float(ap.get("confidence", 1.0)) * (0.7 if vis != "visible" else 1.0)
        aw_px, ah_px = aw / scale, ah / scale
        part.source = {
            "bbox_norm": [
                round((cx - aw_px / 2) / img_w, 4),
                round((cy - ah_px / 2) / img_h, 4),
                round(aw_px / img_w, 4),
                round(ah_px / img_h, 4),
            ],
            "annotation_bbox_norm": list(bbox),
            "geometry_bbox_norm": geom_bbox_norm,
            "frame_source": frame_source,
            "centroid_norm": ap.get("centroid"),
            "geometry_primitive": gp.get("primitive"),
            "angle": angle,
            "size_px": [w_px, h_px],
            "depth_units": round(float(depth), 5),
            "surface_z": round(float(surface_px * scale), 5),
            "color_family": cp.get("family", ap.get("color_family")),
            "color_hex": color_hex,
            "visibility": vis,
            "visibility_declared": "visibility" in ap,
            "inference": ap.get("inference"),
            "hypothesis": bool(ap.get("hypothesis", False)),
        }
        if poly_units is not None:
            part.source["contour_points"] = int(len(poly_units))
        part.tags = [t for t in (kind, subject_type, f"L{level}") if t]
        asset.add(part)

    # 父级缺失的挂到最近 L1（保证树完整）
    for pid in asset.order:
        p = asset.parts[pid]
        if p.parent and p.parent not in asset.parts:
            p.parent = None
    for pid in asset.order:
        p = asset.parts[pid]
        if p.parent and pid not in asset.parts[p.parent].children:
            asset.parts[p.parent].children.append(pid)

    # ---- 深度装配：浮雕件底面贴 z=0；小图元浮在曲面之上；父子件逐层前移
    front: dict[str, float] = {}
    for pid in asset.order:
        p = asset.parts[pid]
        try:
            d = float(p.source.get("depth_units", 0.1) or 0.1)
        except (TypeError, ValueError):
            d = 0.1
        parent = asset.parts.get(p.parent) if p.parent else None
        parent_relief = bool(parent and "relief" in parent.tags)
        if "base" in p.tags:
            p.transform[2, 3] = 0.0
            front[pid] = d
            continue
        elif "decal" in p.tags:
            p.transform[2, 3] = 0.0
            front[pid] = float(p.source.get("surface_z", 0.0) or 0.0) + 0.02 + 0.004 * int(p.level)
            continue
        elif subject_type == "creature" and (parent is None or parent_relief):
            sz = float(p.source.get("surface_z", 0.0) or 0.0)
            zb = max(0.0, sz - 0.20 * d)
        elif p.parent and p.parent in front:
            zb = front[p.parent] - 0.42 * d
        elif subject_type == "creature":
            label = str(p.label).lower()
            if any(w in label for w in ("发", "hair", "后脑")):
                zb = 0.04 * base_depth
            elif any(w in label for w in ("面", "脸", "头", "face", "head")):
                zb = 0.30 * base_depth
            else:
                zb = 0.22 * base_depth
        else:
            zb = 0.0
        p.transform[2, 3] = zb + d / 2.0
        front[pid] = zb + d
    asset.meta["depth_stack"] = {pid: round(float(asset.parts[pid].transform[2, 3]), 4)
                                 for pid in asset.order}

    asset.auto_sockets()
    if base_solid is not None:
        # 壳片零件与基体是同一张曲面，不能因为"子件覆盖率高"被降级成空组
        asset.meta["containers"] = []
    else:
        asset.meta["containers"] = mark_containers(asset)["containers"]
    asset.meta["parts_built"] = len(asset.parts)
    return asset


def _make_mesh(kind: str, w: float, h: float, depth: float, label: str, level: int, bevel_ratio: float, ap: dict, detail: str = "low", curve: bool = True) -> Mesh:
    boost = {"low": 0, "mid": 1, "high": 2}.get(detail, 0)
    if kind == "cylinder":
        return P.cylinder(radius=min(w, h) / 2.0, height=depth, segments=32 + 16 * boost)
    if kind == "plate":
        return P.plate((w, h, max(depth, min(w, h) * 0.05)))
    if kind == "ellipsoid":
        return P.ellipsoid((w, h, depth), res=10 + 4 * boost)
    if kind == "blade":
        return P.blade(
            length=max(w, h),
            chord_root=min(w, h) * 0.55,
            chord_tip=min(w, h) * 0.3,
            thickness=max(depth, min(w, h) * 0.06),
            twist_deg=22.0,
            sections=9 + 4 * boost,
            chord_pts=9 + 4 * boost,
        )
    if kind == "screw":
        return P.screw(
            radius=min(w, h) * 0.25,
            length=max(w, h),
            pitch=min(w, h) * 0.4,
            head_radius=min(w, h) * 0.5,
            head_height=min(w, h) * 0.3,
        ).rotated((1, 0, 0), 90)
    if kind in ("extrude", "loft_blend"):
        poly = ap.get("polygon")
        if poly:
            pts = np.array(poly, dtype=np.float64)
            pts = (pts - pts.mean(axis=0)) * np.array([w, h])
        else:
            pts = P.polygon_from_bbox(w, h, n=24 + 8 * boost)
        if curve or kind == "loft_blend":
            return P.loft_blend(pts, height=max(depth, 1e-3), blend=0.14, sections=7 + 2 * boost)
        return P.extrude(pts, height=depth, bevel=min(depth, min(w, h) * 0.12) * 0.5)
    bevel = max(1e-5, min(w, h, depth) * bevel_ratio)
    return P.rounded_box((w, h, depth), bevel=bevel, res=6 + 3 * boost)