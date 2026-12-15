import sys

sys.path.insert(0, r"C:\Users\29427\Desktop\参赛作品\tools")
import bpy

import render_gauss_concept as R

bpy.ops.wm.read_factory_settings(use_empty=True)
R.setup_render()
R.build_mats()
body = R.build()
print("[debug] dims", tuple(round(v, 4) for v in body.dimensions))
print("[debug] loc", tuple(round(v, 4) for v in body.location))
print("[debug] verts", len(body.data.vertices), "polys", len(body.data.polygons))
print("[debug] scale", tuple(body.scale))
R.studio(dark=True)
cam = R.camera("dbg", (0.82, -1.02, 0.38), (-0.03, 0, -0.005), 55.0, 0.375, 1.02)
bpy.context.scene.camera = cam
bpy.context.scene.render.resolution_x = 640
bpy.context.scene.render.resolution_y = 360
bpy.context.scene.cycles.samples = 24
bpy.context.scene.render.filepath = r"C:\Users\29427\Desktop\参赛作品\deliverables\gauss\render\_debug.png"
bpy.ops.render.render(write_still=True)
print("[debug] done")
