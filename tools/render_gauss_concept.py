"""Gauss-9 外观渲染：按 DESIGN_BRIEF 的尺寸/配色重建展示模型，再布光出图。

为什么不用 gauss_assembled.glb：那份是**工程件**（平板 + 抽壳托盘），片体拼起来没有枪形，
只适合评审结构与装配。展示渲染需要完整外形（机匣、线圈护环、握把、护圈、托、瞄具、电池舱），
所以这里按同一套尺寸重建：总长 728 mm（-424~+312）、机匣 46×66、线圈环 OD74/内孔 20、
枪口环 OD74、瞄具在 +8 mm、屏 1.3"（74×34 窗）。

口径：**外观示意模型**，不是可制造几何；工程几何见 output/gauss-full/models/step/。
"""

import math
import os
import sys

import bpy
from mathutils import Vector

OUT = r"C:\Users\29427\Desktop\参赛作品\deliverables\gauss\render"
MM = 0.001
SENSOR = 36.0


def srgb(h):
    h = h.lstrip("#")
    c = [int(h[i:i + 2], 16) / 255.0 for i in (0, 2, 4)]
    return tuple((v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4) for v in c) + (1.0,)


def mat(name, color, metallic=0.0, rough=0.5, emit=None, emit_strength=0.0,
        transmission=0.0, ior=1.45):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    b = m.node_tree.nodes["Principled BSDF"]
    b.inputs["Base Color"].default_value = srgb(color)
    b.inputs["Metallic"].default_value = metallic
    b.inputs["Roughness"].default_value = rough
    if emit:
        b.inputs["Emission Color"].default_value = srgb(emit)
        b.inputs["Emission Strength"].default_value = emit_strength
    if transmission:
        b.inputs["Transmission Weight"].default_value = transmission
        b.inputs["IOR"].default_value = ior
    return m


MATS = {}


def build_mats():
    MATS["gun"] = mat("M_gunmetal", "#5E666E", 1.0, 0.32)
    MATS["dark"] = mat("M_anodized", "#22262B", 0.85, 0.42)
    MATS["accent"] = mat("M_accent", "#98A1A9", 1.0, 0.18)
    MATS["poly"] = mat("M_polymer", "#2C3137", 0.0, 0.62)
    MATS["tpe"] = mat("M_tpe", "#181A1D", 0.0, 0.88)
    MATS["rubber"] = mat("M_rubber", "#0E1012", 0.0, 0.95)
    MATS["glass"] = mat("M_glass", "#A9DCEB", 0.0, 0.05, transmission=1.0, ior=1.5)
    MATS["screen"] = mat("M_screen", "#061014", 0.15, 0.08, emit="#0FB6D2", emit_strength=1.05)
    MATS["glow"] = mat("M_glow", "#0A1418", 0.0, 0.3, emit="#3BE3F8", emit_strength=4.6)
    MATS["dot"] = mat("M_reddot", "#140404", 0.0, 0.2, emit="#FF2B3A", emit_strength=14.0)


def attach(ob, key):
    ob.data.materials.clear()
    ob.data.materials.append(MATS[key])
    return ob


def bevel(ob, width=2.0, seg=2, angle=40.0):
    m = ob.modifiers.new("bev", "BEVEL")
    m.width = width
    m.segments = seg
    m.limit_method = "ANGLE"
    m.angle_limit = math.radians(angle)
    m.miter_outer = "MITER_ARC"
    return m


def box(name, center, size, key="gun", bev=2.0, seg=2, rot=(0, 0, 0)):
    bpy.ops.mesh.primitive_cube_add(size=1, location=center)
    ob = bpy.context.active_object
    ob.name = name
    ob.scale = size
    bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
    if rot != (0, 0, 0):
        ob.rotation_euler = tuple(math.radians(a) for a in rot)
        bpy.ops.object.transform_apply(location=False, rotation=True, scale=False)
    if bev:
        bevel(ob, bev, seg)
    return attach(ob, key)


def cyl(name, center, radius, depth, axis="x", key="gun", verts=64, bev=1.0):
    bpy.ops.mesh.primitive_cylinder_add(vertices=verts, radius=radius, depth=depth,
                                        location=center)
    ob = bpy.context.active_object
    ob.name = name
    if axis == "x":
        ob.rotation_euler = (0, math.radians(90), 0)
    elif axis == "y":
        ob.rotation_euler = (math.radians(90), 0, 0)
    bpy.ops.object.transform_apply(location=False, rotation=True, scale=True)
    if bev:
        bevel(ob, bev, 2)
    return attach(ob, key)


def ring_x(name, x0, x1, r_in, r_out, key="gun", seg=72, bev=1.2):
    """绕 X 轴的圆环：线圈护环 / 枪管 / 枪口环。"""
    verts, faces = [], []
    for x in (x0, x1):
        for r in (r_in, r_out):
            for i in range(seg):
                a = 2 * math.pi * i / seg
                verts.append((x, r * math.cos(a), r * math.sin(a)))
    n = seg
    for i in range(n):
        j = (i + 1) % n
        faces.append((n + i, n + j, 3 * n + j, 3 * n + i))
        faces.append((i, 2 * n + i, 2 * n + j, j))
        faces.append((i, n + i, n + j, j))
        faces.append((2 * n + i, 3 * n + i, 3 * n + j, 2 * n + j))
    me = bpy.data.meshes.new(name)
    me.from_pydata(verts, [], faces)
    me.validate()
    me.update()
    ob = bpy.data.objects.new(name, me)
    bpy.context.collection.objects.link(ob)
    if bev:
        bevel(ob, bev, 1)
    return attach(ob, key)


def join_all(objs, name):
    bpy.ops.object.select_all(action="DESELECT")
    for o in objs:
        o.select_set(True)
    bpy.context.view_layer.objects.active = objs[0]
    bpy.ops.object.join()
    ob = bpy.context.active_object
    ob.name = name
    return ob


# ----------------------------------------------------------------- 建模（单位 mm）
def build():
    P = []

    # 后段机匣：电池舱 + 屏 + 瞄具底座都在这段
    P.append(box("rear_body", (-185, 0, 0), (230, 46, 66), "dark", bev=6.0, seg=3))
    P.append(box("rear_spine", (-185, 0, 34), (230, 26, 6), "gun", bev=2.5, seg=2))
    # 前段护罩：比机匣窄、矮，让 74 的线圈环明显外露
    P.append(box("front_shroud", (115, 0, 0), (370, 38, 46), "dark", bev=5.0, seg=3))
    P.append(box("shroud_spine", (115, 0, 24), (366, 22, 7), "gun", bev=2.0, seg=2))
    # 过渡段（切角，避免两段生硬拼接）
    P.append(box("step_block", (-64, 0, 0), (24, 44, 58), "gun", bev=6.0, seg=3))

    # 顶部 21 mm 导轨
    P.append(box("rail", (-105, 0, 35.5), (350, 30, 7), "gun", bev=1.5, seg=2))
    for i in range(13):
        P.append(box(f"rail_tooth_{i}", (-270 + i * 25, 0, 40.2), (11, 30, 5), "gun",
                     bev=1.0, seg=1))

    # 6 级线圈护环：OD74 / 内孔 20 / 宽 24，节距 60
    for i in range(6):
        cx = -40 + i * 60
        P.append(ring_x(f"coil_ring_{i}", cx - 12, cx + 12, 10, 37, "gun", bev=1.6))
        P.append(ring_x(f"coil_glow_{i}", cx - 12.2, cx - 11.2, 19, 36, "glow", bev=0))
        P.append(ring_x(f"coil_band_{i}", cx - 4, cx + 4, 37, 39.6, "accent", bev=0.9))
        for s in (1, -1):
            P.append(cyl(f"ring_screw_{i}_{s}", (cx, s * 40, 0), 2.6, 2.2, "y", "accent",
                         20, 0.4))

    # 枪管 / 枪口环
    P.append(ring_x("barrel", -80, 318, 10, 12, "accent", seg=56, bev=0.8))
    # 枪口：单环 + 一道亮环，不做一叠片子（叠片看起来像消音器，不像电磁枪）
    P.append(ring_x("muzzle_collar", 292, 310, 10, 37, "gun", bev=1.8))
    P.append(ring_x("muzzle_accent", 300, 306, 37, 40, "accent", bev=0.9))
    P.append(cyl("muzzle_bore", (301, 0, 0), 10.4, 19, "x", "rubber", 48, 0.5))
    P.append(box("vent_window", (245, -19.9, 10), (36, 1.6, 7), "dot", bev=0, seg=1))

    # 托：金属托体 + 下方斜切楔（让托不是一块方砖）+ 抵肩垫 + 贴腮板 + 背带孔
    P.append(box("stock", (-358, 0, 4), (116, 42, 52), "gun", bev=6.0, seg=3))
    P.append(box("stock_wedge", (-372, 0, -24), (86, 38, 30), "gun", bev=5.0, seg=2, rot=(0, -8, 0)))
    P.append(box("stock_comb", (-350, 0, 32), (92, 34, 9), "dark", bev=4.0, seg=2))
    P.append(box("butt_pad", (-424, 0, 0), (22, 44, 60), "tpe", bev=5.0, seg=3))
    for s in (1, -1):
        P.append(box(f"sling_lug_{s}", (-392, s * 22, -18), (26, 4, 9), "accent",
                     bev=2.0, seg=2))

    # 握把（后倾 18°）+ 贴片 + 底盖
    P.append(box("grip", (-232, 0, -74), (52, 36, 88), "poly", bev=6.0, seg=3, rot=(0, 18, 0)))
    for s in (1, -1):
        P.append(box(f"grip_pad_{s}", (-232, s * 17.2, -74), (44, 3.0, 80), "tpe",
                     bev=2.0, seg=2, rot=(0, 18, 0)))
    P.append(box("grip_cap", (-252, 0, -116), (46, 32, 8), "accent", bev=2.0, seg=2,
                 rot=(0, 18, 0)))

    # 扳机护圈（前柱 + 底梁 + 后柱）与扳机
    P.append(box("guard_front", (-168, 0, -58), (10, 22, 40), "poly", bev=3.0, seg=2))
    P.append(box("guard_bottom", (-196, 0, -74), (56, 22, 9), "poly", bev=3.0, seg=2))
    P.append(box("guard_rear", (-220, 0, -60), (10, 22, 34), "poly", bev=3.0, seg=2))
    P.append(box("trigger", (-184, 0, -52), (8, 13, 28), "accent", bev=2.0, seg=2, rot=(0, 14, 0)))

    # 显示屏（左侧）：凹台 + 玻璃 + 发光 UI
    P.append(box("display_bezel", (-130, -23.6, 6), (86, 3.2, 44), "dark", bev=3.0, seg=2))
    P.append(box("display_glass", (-130, -25.2, 6), (74, 1.2, 34), "glass", bev=1.0, seg=1))
    P.append(box("display_ui", (-130, -25.9, 6), (66, 0.6, 26), "screen", bev=0, seg=1))
    for i, (w, z) in enumerate(((18, 14), (11, 6), (14, -2), (9, -10))):
        P.append(box(f"ui_bar_{i}", (-152 + w / 2, -26.3, z), (w, 0.4, 3.0), "glow",
                     bev=0, seg=1))

    # 红点瞄具
    P.append(box("optic_base", (8, 0, 41), (76, 28, 8), "gun", bev=2.0, seg=2))
    P.append(cyl("optic_hood", (16, 0, 56), 20, 42, "x", "gun", 56, 1.4))
    P.append(cyl("optic_lens", (36, 0, 56), 17.6, 2.5, "x", "rubber", 48, 0.5))
    P.append(cyl("optic_glass", (6, 0, 56), 18, 1.6, "x", "glass", 48, 0.5))
    P.append(cyl("optic_dot", (7.4, 0, 56), 1.5, 1.0, "x", "dot", 16, 0))
    P.append(box("optic_knob", (16, 23, 56), (14, 8, 14), "accent", bev=2.0, seg=2))

    # 电池舱（右侧，闸门 + 锁扣 + 电量灯）
    P.append(box("battery_neck", (-225, 24, -6), (150, 10, 50), "dark", bev=3.0, seg=2))
    P.append(box("battery_pack", (-225, 40, -8), (150, 40, 56), "poly", bev=5.0, seg=3))
    P.append(box("battery_door", (-225, 60.5, -8), (138, 4, 44), "dark", bev=3.0, seg=2))
    P.append(box("battery_latch", (-163, 62, -8), (14, 8, 26), "accent", bev=2.0, seg=2))
    P.append(box("battery_led", (-286, 62.6, 10), (22, 2, 4), "glow", bev=0, seg=1))

    # 护罩两侧的泄放导光条（上电亮，泄放完成灭）
    for s in (1, -1):
        P.append(box(f"side_glow_{s}", (110, s * 19.6, 6), (340, 1.6, 2.4), "glow", bev=0, seg=1))

    # 螺钉
    for x in (-280, -240, -100):
        for s in (1, -1):
            P.append(cyl(f"screw_{x}_{s}", (x, s * 22, -16), 3.0, 1.8, "y", "accent", 20, 0.4))

    body = join_all(P, "Gauss_9_showmodel")
    for poly in body.data.polygons:
        poly.use_smooth = True
    body.data.update()
    try:
        bpy.context.view_layer.objects.active = body
        bpy.ops.object.shade_smooth_by_angle(angle=math.radians(30))
    except Exception:
        pass
    body.scale = (MM, MM, MM)
    bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
    # join 之后物体的原点是「第一个零件的原点」（并不在 0），缩放会把几何缩到那个原点附近，
    # 所以必须把原点挪到几何中心并归零，否则整把枪会留在 x=-185 m 的位置（相机里就是一片黑）。
    bpy.ops.object.origin_set(type="ORIGIN_GEOMETRY", center="BOUNDS")
    body.location = (0.0, 0.0, 0.0)
    bpy.context.view_layer.update()
    return body


# ----------------------------------------------------------------- 场景
def studio(dark=True):
    sc = bpy.context.scene
    sc.world = bpy.data.worlds.new("W")
    sc.world.use_nodes = True
    bg = sc.world.node_tree.nodes["Background"]
    if dark:
        bg.inputs[0].default_value = srgb("#101318")
        bg.inputs[1].default_value = 0.55
        floor_mat = mat("M_floor", "#12161B", 0.3, 0.22)
        energy = (110.0, 34.0, 80.0, 40.0)
    else:
        bg.inputs[0].default_value = srgb("#F1F4F7")
        bg.inputs[1].default_value = 2.6
        floor_mat = mat("M_floor", "#DFE4E9", 0.0, 0.5)
        energy = (62.0, 26.0, 30.0, 34.0)

    bpy.ops.mesh.primitive_plane_add(size=24, location=(0, 0, -0.126))
    fl = bpy.context.active_object
    fl.name = "floor"
    fl.data.materials.append(floor_mat)

    def area(name, loc, rot_deg, watt, sx, sy, color="#FFFFFF"):
        ld = bpy.data.lights.new(name, "AREA")
        ld.energy = watt
        ld.shape = "RECTANGLE"
        ld.size, ld.size_y = sx, sy
        ld.color = srgb(color)[:3]
        ob = bpy.data.objects.new(name, ld)
        ob.location = loc
        ob.rotation_euler = tuple(math.radians(a) for a in rot_deg)
        bpy.context.collection.objects.link(ob)

    area("key", (0.80, -1.00, 0.90), (48, 0, 38), energy[0], 1.3, 0.7, "#FFF3E6")
    area("fill", (-1.15, -0.70, 0.40), (72, 0, -56), energy[1], 1.8, 1.1, "#D6E6FF")
    area("rim", (-0.55, 1.10, 0.80), (126, 0, -20), energy[2], 1.1, 0.45, "#A6E2FF")
    area("topstrip", (-0.05, 0.0, 1.10), (0, 0, 0), energy[3], 2.0, 0.28, "#FFFFFF")


def camera(name, direction, target, lens=58.0, radius=0.40, margin=1.06, ortho=False,
           fstop=None, fit_ob=None):
    """按包围盒自动取景：把 8 个角点投到相机空间算需要的距离，避免"看起来差不多"却裁掉枪口。"""
    cd = bpy.data.cameras.new(name)
    cd.lens = lens
    cd.clip_start = 0.004
    cd.clip_end = 60
    ob = bpy.data.objects.new(name, cd)
    bpy.context.collection.objects.link(ob)
    d = Vector(direction).normalized()
    ob.location = Vector(target) + d * 1.2
    ob.rotation_euler = (-d).to_track_quat("-Z", "Y").to_euler()
    bpy.context.view_layer.update()

    corners = []
    if fit_ob is not None:
        corners = [fit_ob.matrix_world @ Vector(c) for c in fit_ob.bound_box]
    sc = bpy.context.scene
    aspect = sc.render.resolution_x / sc.render.resolution_y

    if ortho:
        cd.type = "ORTHO"
        if corners:
            inv = ob.matrix_world.inverted()
            pts = [inv @ p for p in corners]
            u = max(abs(p.x) for p in pts) * 2.0
            v = max(abs(p.y) for p in pts) * 2.0
            cd.ortho_scale = max(u, v * aspect) * margin
        else:
            cd.ortho_scale = radius * 2.02
        ob.location = Vector(target) + d * 3.0
        ob.rotation_euler = (-d).to_track_quat("-Z", "Y").to_euler()
    else:
        tan_h = math.tan(math.atan(SENSOR / (2 * lens)))
        tan_v = tan_h / aspect
        dist = max(radius * margin / tan_h, 0.6)
        for _ in range(3):
            ob.location = Vector(target) + d * dist
            bpy.context.view_layer.update()
            inv = ob.matrix_world.inverted()
            need = 0.0
            for p in corners:
                q = inv @ p
                depth = -q.z
                if depth <= 1e-6:
                    continue
                need = max(need, abs(q.x) / (tan_h * depth), abs(q.y) / (tan_v * depth))
            if need <= 0:
                break
            dist *= need * margin
        ob.location = Vector(target) + d * dist
        ob.rotation_euler = (-d).to_track_quat("-Z", "Y").to_euler()
        if fstop:
            cd.dof.use_dof = True
            cd.dof.aperture_fstop = fstop
            cd.dof.focus_distance = dist
    return ob


def render(cam, path, samples=96):
    sc = bpy.context.scene
    sc.camera = cam
    sc.cycles.samples = samples
    sc.render.filepath = path
    bpy.ops.render.render(write_still=True)
    print("[render]", path)


def setup_render():
    sc = bpy.context.scene
    sc.render.engine = "CYCLES"
    sc.cycles.device = "CPU"
    sc.cycles.use_denoising = True
    sc.cycles.max_bounces = 10
    sc.render.resolution_x = 1920
    sc.render.resolution_y = 1080
    sc.render.film_transparent = False
    sc.render.image_settings.file_format = "PNG"
    sc.render.image_settings.color_mode = "RGBA"
    try:
        sc.view_settings.view_transform = "AgX"
        sc.view_settings.look = "AgX - Medium High Contrast"
        sc.view_settings.exposure = 0.30
    except Exception:
        pass


def main():
    os.makedirs(OUT, exist_ok=True)
    bpy.ops.wm.read_factory_settings(use_empty=True)
    setup_render()
    build_mats()
    body = build()
    studio(dark=True)

    c = Vector((0.0, 0.0, -0.004))
    # (名称, 方向, 目标, 焦距, 正交, 半径(特写用), 余量, 光圈, 采样, 是否用整机包围盒自动取景)
    shots = [
        ("gauss_01_hero", (0.82, -1.02, 0.38), c, 55.0, False, 0.385, 1.07, None, 128, True),
        ("gauss_02_side", (0.0, -1.0, 0.03), c, 70.0, True, 0.42, 1.10, None, 140, True),
        ("gauss_03_rear", (-0.88, 0.70, 0.34), Vector((-0.10, 0, -0.01)),
         55.0, False, 0.385, 1.07, None, 128, True),
        ("gauss_04_sight_display", (0.28, -0.66, 0.30), Vector((-0.10, 0, 0.03)),
         85.0, False, 0.145, 1.05, 5.6, 160, False),
        ("gauss_05_coils", (0.42, -0.62, 0.18), Vector((0.10, 0, 0.0)),
         85.0, False, 0.185, 1.05, 5.6, 160, False),
        ("gauss_06_top", (0.32, -0.40, 0.90), c, 45.0, False, 0.385, 1.10, None, 128, True),
    ]
    for name, d, t, lens, ortho, r, margin, fstop, sp, fit in shots:
        cam = camera("cam_" + name, d, t, lens, r, margin, ortho, fstop,
                     fit_ob=body if fit else None)
        render(cam, os.path.join(OUT, name + ".png"), sp)

    for ob in list(bpy.data.objects):
        if ob.type == "LIGHT" or ob.name == "floor":
            bpy.data.objects.remove(ob, do_unlink=True)
    bpy.data.worlds.remove(bpy.context.scene.world)
    studio(dark=False)
    cam = camera("cam_white", (0.80, -0.99, 0.36), c, 55.0, 0.38, 1.10, fit_ob=body)
    render(cam, os.path.join(OUT, "gauss_07_white.png"), 112)
    return 0


if __name__ == "__main__":
    sys.exit(main())
