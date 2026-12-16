"""Gauss-9 整机 3D 渲染（Blender 5.x 无界面）。

数据来源：deliverables/gauss/gauss_assembled.glb（由玉衡平台资产生成器从名义 STL 合成）
只做三件事：摆灯、摆机位、给材质一点金属/包胶区分；不改几何。

注意两处坑（都在这里处理掉）：
  1. glTF 是 Y-up，而本模型按 Z-up 建模 → 导入后按包围盒自动判定要不要绕 X 转 −90°；
  2. GLB 是从三角化 STL 合成的，顶点不共享 → 先 merge by distance 再按角度平滑，
     否则圆角看起来是一格一格的折面。
"""

import math
import os
import sys

import bpy
from mathutils import Vector

GLB = r"C:\Users\29427\Desktop\参赛作品\deliverables\gauss\gauss_assembled.glb"
OUT = r"C:\Users\29427\Desktop\参赛作品\deliverables\gauss\render"

# 外观示意配色：壳体深灰、结构件枪灰、包胶近黑；比资产里的纯色更适合布光
MAT_OVERRIDE = {
    "7075-T6 阳极黑": dict(color="#6E757D", metallic=0.95, rough=0.30),
    "PA12 深灰": dict(color="#4A4F55", metallic=0.05, rough=0.62),
    "PC 哑光灰（FDM 样件）": dict(color="#7C838B", metallic=0.0, rough=0.48),
    "PC 深灰（FDM 样件）": dict(color="#666C74", metallic=0.0, rough=0.55),
    "PC 深灰": dict(color="#666C74", metallic=0.0, rough=0.55),
    "PC 亮黑": dict(color="#181B1F", metallic=0.2, rough=0.18),
    "PC 亮黑（护环）": dict(color="#181B1F", metallic=0.2, rough=0.18),
    "TPE 包胶": dict(color="#22262A", metallic=0.0, rough=0.86),
    "红点瞄具（外购）": dict(color="#1A1D21", metallic=0.25, rough=0.22),
    "1.3in IPS（外购）": dict(color="#07090C", metallic=0.1, rough=0.10),
    "6S 5Ah 电池包（外购）": dict(color="#2E3338", metallic=0.15, rough=0.55),
    "IGBT 模块（外购）": dict(color="#3A3F45", metallic=0.6, rough=0.42),
}
CYAN = "#31E1F5"


def rgb(hexstr: str) -> tuple:
    h = hexstr.lstrip("#")
    srgb = [int(h[i:i + 2], 16) / 255.0 for i in (0, 2, 4)]
    lin = [c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4 for c in srgb]
    return tuple(lin) + (1.0,)


def clear():
    bpy.ops.wm.read_factory_settings(use_empty=True)
    sc = bpy.context.scene
    sc.render.engine = "CYCLES"
    sc.cycles.device = "CPU"
    sc.cycles.samples = 72
    sc.cycles.use_denoising = True
    sc.cycles.max_bounces = 8
    sc.render.resolution_x = 1920
    sc.render.resolution_y = 1080
    sc.render.resolution_percentage = 100
    sc.render.film_transparent = False
    sc.render.image_settings.file_format = "PNG"
    sc.render.image_settings.color_mode = "RGBA"
    try:
        sc.view_settings.view_transform = "AgX"
        sc.view_settings.look = "AgX - Medium High Contrast"
    except Exception:
        pass


def mat_principled(name, color, metallic, rough, emit=None, emit_strength=0.0):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    bsdf = m.node_tree.nodes.get("Principled BSDF")
    bsdf.inputs["Base Color"].default_value = rgb(color)
    bsdf.inputs["Metallic"].default_value = metallic
    bsdf.inputs["Roughness"].default_value = rough
    if emit:
        bsdf.inputs["Emission Color"].default_value = rgb(emit)
        bsdf.inputs["Emission Strength"].default_value = emit_strength
    return m


def import_model():
    before = set(bpy.data.objects)
    bpy.ops.import_scene.gltf(filepath=GLB)
    new = [o for o in bpy.data.objects if o not in before]
    meshes = [o for o in new if o.type == "MESH"]

    # 顶点不共享：先焊缝（局部单位 mm，1 µm 容差），再按 30° 平滑
    for o in meshes:
        me = o.data
        import bmesh
        bm = bmesh.new()
        bm.from_mesh(me)
        bmesh.ops.remove_doubles(bm, verts=bm.verts, dist=1e-3)
        bm.to_mesh(me)
        bm.free()
        me.update()
        try:
            bpy.context.view_layer.objects.active = o
            bpy.ops.object.shade_smooth_by_angle(angle=math.radians(28))
        except Exception:
            pass

    # 材质按 glTF extras 的 material 字段重写
    for o in meshes:
        label = str(o.get("material") or "")
        cfg = MAT_OVERRIDE.get(label)
        if not cfg:
            continue
        m = mat_principled(f"M_{o.name}", cfg["color"], cfg["metallic"], cfg["rough"])
        o.data.materials.clear()
        o.data.materials.append(m)

    root = bpy.data.objects.new("GS_ROOT", None)
    bpy.context.collection.objects.link(root)
    for o in meshes:
        if o.parent is None:
            o.parent = root
            o.matrix_parent_inverse = root.matrix_world.inverted()
    root.scale = (0.001, 0.001, 0.001)      # mm → m

    def bbox():
        pts = []
        for o in meshes:
            for c in o.bound_box:
                pts.append(o.matrix_world @ Vector(c))
        lo = Vector((min(p.x for p in pts), min(p.y for p in pts), min(p.z for p in pts)))
        hi = Vector((max(p.x for p in pts), max(p.y for p in pts), max(p.z for p in pts)))
        return lo, hi

    bpy.context.view_layer.update()
    lo, hi = bbox()
    size = hi - lo
    # glTF Y-up → 本模型 Z-up：若高度跑到 Y 上，绕 X 转 −90°
    if size.z < size.y:
        root.rotation_euler = (-math.pi / 2, 0.0, 0.0)
        bpy.context.view_layer.update()
        lo, hi = bbox()
        size = hi - lo
    print(f"[bbox] lo={tuple(round(v, 3) for v in lo)} hi={tuple(round(v, 3) for v in hi)} "
          f"size={tuple(round(v, 3) for v in size)}")
    return meshes, (lo + hi) / 2, lo, hi


def add_emissive(meshes):
    """加导光条与泄放指示窗（设计里有导光条/泄放指示，这里只做发光几何，不加结构）。"""
    glow = mat_principled("M_GLOW", "#0B1A1D", 0.0, 0.35, emit=CYAN, emit_strength=6.0)

    def strip(name, loc, scale):
        bpy.ops.mesh.primitive_cube_add(size=1, location=loc)
        ob = bpy.context.active_object
        ob.name = name
        ob.scale = scale
        ob.data.materials.append(glow)
        return ob

    # 主梁两侧的导光条（沿 X 长 460 mm，Z 高 2.5 mm）
    for y in (0.040, -0.040):
        strip("glow_strip", (-0.02, y, 0.004), (0.46, 0.0025, 0.0025))
    # 枪口护环内圈一道光
    strip("glow_muzzle", (0.318, 0.0, 0.0), (0.002, 0.048, 0.048))
    # 屏边指示
    strip("glow_status", (-0.075, 0.0, 0.036), (0.004, 0.010, 0.002))
    return glow


def add_studio(dark=True):
    if dark:
        sc = bpy.context.scene
        sc.world = bpy.data.worlds.new("W")
        sc.world.use_nodes = True
        bg = sc.world.node_tree.nodes["Background"]
        bg.inputs[0].default_value = rgb("#07090C")
        bg.inputs[1].default_value = 1.0

        floor = mat_principled("M_FLOOR", "#0C0F13", 0.25, 0.28)
    else:
        sc = bpy.context.scene
        sc.world = bpy.data.worlds.new("W")
        sc.world.use_nodes = True
        bg = sc.world.node_tree.nodes["Background"]
        bg.inputs[0].default_value = rgb("#F2F4F7")
        bg.inputs[1].default_value = 1.6
        floor = mat_principled("M_FLOOR", "#E7EAEE", 0.0, 0.55)

    bpy.ops.mesh.primitive_plane_add(size=14, location=(0, 0, -0.098))
    fl = bpy.context.active_object
    fl.name = "floor"
    fl.data.materials.append(floor)

    def area(name, loc, rot, energy, size, color="#FFFFFF"):
        ld = bpy.data.lights.new(name, type="AREA")
        ld.energy = energy
        ld.shape = "RECTANGLE"
        ld.size = size[0]
        ld.size_y = size[1]
        ld.color = rgb(color)[:3]
        ob = bpy.data.objects.new(name, ld)
        ob.location = loc
        ob.rotation_euler = rot
        bpy.context.collection.objects.link(ob)
        return ob

    # 三点光 + 一条顶部条光（长条高光让机匣有金属感）
    area("key", (0.55, -0.85, 0.85), (math.radians(52), 0, math.radians(34)),
         1800 if dark else 900, (1.6, 0.9), "#FFF6EA")
    area("fill", (-0.95, -0.55, 0.35), (math.radians(78), 0, math.radians(-62)),
         420 if dark else 500, (1.2, 1.2), "#DCE8FF")
    area("rim", (-0.35, 1.05, 0.62), (math.radians(126), 0, math.radians(-16)),
         900 if dark else 300, (1.2, 0.5), "#BFE9FF")
    area("top", (-0.10, 0.02, 1.05), (0, 0, 0), 500 if dark else 260, (1.4, 0.25), "#FFFFFF")


def add_camera(name, loc, target, lens=55.0, ortho=None):
    cd = bpy.data.cameras.new(name)
    cd.lens = lens
    cd.clip_start = 0.005
    cd.clip_end = 100
    if ortho:
        cd.type = "ORTHO"
        cd.ortho_scale = ortho
    ob = bpy.data.objects.new(name, cd)
    bpy.context.collection.objects.link(ob)
    ob.location = loc
    d = (Vector(target) - Vector(loc))
    ob.rotation_euler = d.to_track_quat("-Z", "Y").to_euler()
    return ob


def render(cam, path):
    sc = bpy.context.scene
    sc.camera = cam
    sc.render.filepath = path
    bpy.ops.render.render(write_still=True)
    print(f"[render] {path}")


def main() -> int:
    os.makedirs(OUT, exist_ok=True)
    clear()
    meshes, center, lo, hi = import_model()
    add_emissive(meshes)
    add_studio(dark=True)

    c = (center.x, center.y, center.z - 0.004)
    shots_dark = [
        ("01_hero_three_quarter", (0.62, -0.86, 0.36), c, 58.0, None),
        ("02_side_profile", (c[0], -1.60, c[2]), c, 60.0, 0.86),
        ("03_rear_three_quarter", (-0.74, 0.62, 0.30), (c[0] - 0.06, 0, c[2]), 58.0, None),
        ("04_detail_sight_display", (0.10, -0.34, 0.13), (-0.03, 0, 0.032), 85.0, None),
        ("05_coil_muzzle", (0.46, -0.30, 0.10), (0.20, 0, 0.0), 90.0, None),
    ]
    for name, loc, tgt, lens, ortho in shots_dark:
        cam = add_camera("cam_" + name, loc, tgt, lens, ortho)
        render(cam, os.path.join(OUT, name + ".png"))

    # 白底说明书版：重摆灯与世界
    for ob in list(bpy.data.objects):
        if ob.type == "LIGHT" or ob.name == "floor":
            bpy.data.objects.remove(ob, do_unlink=True)
    bpy.data.worlds.remove(bpy.context.scene.world)
    add_studio(dark=False)
    cam = add_camera("cam_06_hero_white", (0.58, -0.90, 0.34), c, 58.0)
    render(cam, os.path.join(OUT, "06_hero_white.png"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
