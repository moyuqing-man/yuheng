"""Blender 集成：把零件在真实 3D 工具里组装、独立校验、出预览图。

本机有 Blender（探测路径见 blender_report.json 的 blender），所以这一层不是“假装可视化”：
  - 用 Blender 自己的 STL 导入器 + bmesh 体积计算，对 9 个件做**独立于写出器**的复核
    （体积/包围盒与 nominal.json 对比），blender 缺席时明确记为 gap，不伪造；
  - 把 9 个件 + PCB 板装进同一个场景，存 .blend（可双击打开界面），
    并渲染装配图与爆炸图 PNG；
  - PCB 板按 pcb_build.json 的板尺寸建成实体放进场景，这就是“电路板集成在 3D 工具里”。

渲染用 Cycles CPU，避免无头环境没有 GL 上下文；采样低，只求看清楚结构关系。
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, tool_probe, utf8_stdout

CANDIDATES = [
    r"D:\steam\steamapps\common\Blender\blender.exe",
    r"C:\Program Files\Blender Foundation\Blender 5.3\blender.exe",
    r"C:\Program Files\Blender Foundation\Blender 4.2\blender.exe",
    r"C:\Program Files\Blender Foundation\Blender 4.1\blender.exe",
    r"C:\Program Files\Blender Foundation\Blender 4.0\blender.exe",
]

SCENE = r'''
import bpy, bmesh, json, math, os, sys
from mathutils import Vector

argv = sys.argv[sys.argv.index("--") + 1:]
cfg = json.load(open(argv[0], encoding="utf-8"))
out_dir = cfg["out"]
parts = cfg["parts"]
board = cfg["board"]
scale = 0.001  # mm -> m

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene

def mat(name, rgb, metallic=0.0, rough=0.45):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    b = m.node_tree.nodes.get("Principled BSDF")
    b.inputs["Base Color"].default_value = (*rgb, 1.0)
    b.inputs["Metallic"].default_value = metallic
    b.inputs["Roughness"].default_value = rough
    return m

MATS = {
    "aluminum": mat("aluminum_6061", (0.72, 0.74, 0.78), 0.85, 0.35),
    "pa12": mat("pa12_nylon", (0.16, 0.17, 0.19), 0.0, 0.6),
    "pcb": mat("pcb_fr4", (0.05, 0.28, 0.16), 0.0, 0.5),
}

report = {"objects": [], "imported": 0, "failed": []}

def import_stl(path, name):
    try:
        bpy.ops.wm.stl_import(filepath=path)
    except Exception:
        bpy.ops.import_mesh.stl(filepath=path)
    objs = [o for o in bpy.context.selected_objects]
    obj = objs[0] if objs else None
    if obj is None:
        report["failed"].append(name)
        return None
    obj.name = name
    return obj

for p in parts:
    obj = import_stl(p["stl"], p["part"])
    if obj is None:
        continue
    obj.scale = (scale, scale, scale)
    obj.location = (p["offset"][0] * scale, p["offset"][1] * scale, p["offset"][2] * scale)
    obj.data.materials.append(MATS["pa12"] if p["material"] == "pa12" else MATS["aluminum"])
    bm = bmesh.new()
    bm.from_mesh(obj.data)
    vol = abs(bm.calc_volume(signed=True))
    xs = [v.co.x for v in bm.verts]
    ys = [v.co.y for v in bm.verts]
    zs = [v.co.z for v in bm.verts]
    bm.free()
    report["objects"].append({
        "part": p["part"], "volume_mm3": round(vol, 2),
        "expected_volume_mm3": p["volume_mm3"],
        "bbox_mm": [round(max(xs) - min(xs), 3), round(max(ys) - min(ys), 3),
                    round(max(zs) - min(zs), 3)],
    })
    report["imported"] += 1

# PCB 板：按 pcb_build.json 的板尺寸建实体，放在底盘上方（垫高 1.2 mm）
bx, by, bz = board["dims_mm"]
bpy.ops.mesh.primitive_cube_add(size=1.0, location=(board["offset"][0] * scale,
                                                    board["offset"][1] * scale,
                                                    board["offset"][2] * scale))
pcb = bpy.context.active_object
pcb.name = "pcb_board"
pcb.scale = (bx * scale, by * scale, bz * scale)
pcb.data.materials.append(MATS["pcb"])
report["objects"].append({"part": "pcb_board", "volume_mm3": round(bx * by * bz, 2),
                          "expected_volume_mm3": round(bx * by * bz, 2),
                          "bbox_mm": [bx, by, bz]})

# 相机与灯光
cam_data = bpy.data.cameras.new("cam")
cam = bpy.data.objects.new("cam", cam_data)
scene.collection.objects.link(cam)
scene.camera = cam
target = Vector((0.0, 0.0, 0.0))

def look_at(obj, tgt):
    d = tgt - obj.location
    obj.rotation_euler = d.to_track_quat('-Z', 'Y').to_euler()

cam.location = Vector((0.28, -0.34, 0.26))
look_at(cam, target)
cam_data.lens = 60

# 按装配包围盒自动构图，别让零件出画
bpy.context.view_layer.update()
lo = [1e9, 1e9, 1e9]
hi = [-1e9, -1e9, -1e9]
for obj in [o for o in bpy.data.objects if o.type == 'MESH']:
    for corner in obj.bound_box:
        w = obj.matrix_world @ Vector(corner)
        for i in range(3):
            lo[i] = min(lo[i], w[i])
            hi[i] = max(hi[i], w[i])
center = Vector(((lo[0] + hi[0]) / 2, (lo[1] + hi[1]) / 2, (lo[2] + hi[2]) / 2))
size = max(hi[i] - lo[i] for i in range(3))
cam.location = center + Vector((0.62, -0.78, 0.55)).normalized() * (size * 2.0)
look_at(cam, center)
target = center
report["envelope_mm"] = [round((hi[i] - lo[i]) * 1000.0, 2) for i in range(3)]

sun = bpy.data.objects.new("sun", bpy.data.lights.new("sun", type='SUN'))
sun.data.energy = 3.0
sun.location = (0.4, -0.3, 0.6)
look_at(sun, target)
scene.collection.objects.link(sun)

key = bpy.data.objects.new("key", bpy.data.lights.new("key", type='AREA'))
key.data.energy = 60.0
key.data.size = 0.5
key.location = (-0.35, -0.25, 0.35)
look_at(key, target)
scene.collection.objects.link(key)

world = bpy.data.worlds.new("w")
world.use_nodes = True
world.node_tree.nodes["Background"].inputs[0].default_value = (0.05, 0.055, 0.07, 1.0)
world.node_tree.nodes["Background"].inputs[1].default_value = 0.8
scene.world = world

scene.render.engine = 'CYCLES'
scene.cycles.device = 'CPU'
scene.cycles.samples = 24
scene.render.resolution_x = 1200
scene.render.resolution_y = 800
scene.render.film_transparent = False
scene.render.image_settings.file_format = 'PNG'

blend_path = os.path.join(out_dir, f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}_scene.blend')
bpy.ops.wm.save_as_mainfile(filepath=blend_path)
report["blend"] = blend_path

iso = os.path.join(out_dir, "preview_iso.png")
scene.render.filepath = iso
bpy.ops.render.render(write_still=True)
report["preview_iso"] = iso

# 爆炸图：每个件按序抬升，展示层叠关系；抬升后重新构图，避免出画
for k, obj in enumerate([o for o in bpy.data.objects if o.type == 'MESH']):
    obj.location.z += (0.035 + 0.012 * k)
bpy.context.view_layer.update()
e_lo = [1e9, 1e9, 1e9]
e_hi = [-1e9, -1e9, -1e9]
for obj in [o for o in bpy.data.objects if o.type == 'MESH']:
    for corner in obj.bound_box:
        w = obj.matrix_world @ Vector(corner)
        for i in range(3):
            e_lo[i] = min(e_lo[i], w[i])
            e_hi[i] = max(e_hi[i], w[i])
e_center = Vector(((e_lo[0] + e_hi[0]) / 2, (e_lo[1] + e_hi[1]) / 2, (e_lo[2] + e_hi[2]) / 2))
e_size = max(e_hi[i] - e_lo[i] for i in range(3))
cam.location = e_center + Vector((0.62, -0.78, 0.55)).normalized() * (e_size * 1.9)
look_at(cam, e_center)
exploded = os.path.join(out_dir, "preview_exploded.png")
scene.render.filepath = exploded
bpy.ops.render.render(write_still=True)
report["preview_exploded"] = exploded

json.dump(report, open(cfg["report"], "w", encoding="utf-8"), ensure_ascii=False, indent=2)
print("BLENDER_OK", report["imported"])
'''


def find_blender() -> str:
    env = os.environ.get("BLENDER_EXE", "")
    if env and os.path.exists(env):
        return env
    for p in CANDIDATES:
        if os.path.exists(p):
            return p
    found = shutil.which("blender")
    return found or ""


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="Blender 组装 / 独立校验 / 预览渲染")
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--step-report", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--package", default="", help="可选：把预览复制进交付包")
    args = ap.parse_args()

    out = ensure_dir(os.path.abspath(args.out))
    nominal = load_json(args.nominal)
    step = load_json(args.step_report)
    pcb = load_json(args.pcb)
    blender = find_blender()
    probe = tool_probe()

    board_mm = (pcb.get("board") or {}).get("board_mm") or [60.0, 45.0]
    layout = {p["part"]: p for p in step.get("layout", [])}
    # 生产 STL 来自 CAD（带曲面圆角），体积基准必须取 cad_fillet_report，而不是名义体积；
    # 没跑 CAD 时退回 nominal，报告里另有 cad 字段说明用的是哪一份。
    cad_path = os.path.join(os.path.dirname(os.path.abspath(args.nominal)),
                            "cad_fillet_report.json")
    cad = load_json(cad_path) if os.path.exists(cad_path) else {}
    cad_vol = {p["part"]: p.get("volume_mm3") for p in cad.get("parts", [])}
    parts = []
    for p in nominal.get("parts", []):
        lay = layout.get(p["part"], {})
        dims = p["dims_mm"]
        parts.append({
            "part": p["part"], "stl": os.path.join(os.path.dirname(os.path.abspath(args.nominal)),
                                                   p["stl"]),
            "offset": lay.get("offset_mm", [0.0, 0.0, 0.0]),
            "material": "pa12" if p["material"] == "pa12" else "aluminum",
            "volume_mm3": round(float(cad_vol.get(p["part"])
                                      or p.get("volume_mm3")
                                      or dims[0] * dims[1] * dims[2]), 2),
        })
    board = {"dims_mm": [float(board_mm[0]), float(board_mm[1]), 1.6],
             "offset": [0.0, 0.0, 4.8]}  # 底盘上表面 2.0 + 垫高 1.2 + 板半厚 0.8

    report = {"schema": "productchain/blender@1", "generated_at": now_iso(),
              "blender": blender, "tool_probe": probe,
              "parts": len(parts), "board": board}
    if not blender:
        report["summary"] = {"pass": False, "status": "skipped",
                             "note": "未找到 Blender 可执行文件：3D 预览与独立复核记为 gap"}
        save_json(os.path.join(out, "blender_report.json"), report)
        print(json.dumps({"pass": False, "status": "skipped"}, ensure_ascii=False))
        return 0

    cfg_path = os.path.join(out, "_scene_cfg.json")
    rep_path = os.path.join(out, "blender_report.json")
    scene_path = os.path.join(out, "_scene.py")
    with open(scene_path, "w", encoding="utf-8") as f:
        f.write(SCENE)
    save_json(cfg_path, {"out": out, "parts": parts, "board": board, "report": rep_path})

    cmd = [blender, "-b", "--factory-startup", "-P", scene_path, "--", cfg_path]
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=900)
    if not os.path.exists(rep_path):
        report["summary"] = {"pass": False, "status": "error",
                             "note": "Blender 未产出报告",
                             "returncode": proc.returncode,
                             "stderr": (proc.stderr or "")[-1500:]}
        save_json(os.path.join(out, "blender_report.json"), report)
        print(json.dumps({"pass": False, "status": "error",
                          "stderr": proc.stderr[-500:]}, ensure_ascii=False))
        return 1

    scene = load_json(rep_path)
    vols = []
    for o in scene.get("objects", []):
        exp = o.get("expected_volume_mm3") or 0
        err = abs(o["volume_mm3"] - exp) / exp if exp else 1.0
        o["volume_error"] = round(err, 8)
        vols.append(o)

    dims_by_part = {p["part"]: p for p in nominal.get("parts", [])}
    for o in vols:
        p = dims_by_part.get(o["part"])
        if p:
            o["bbox_match"] = all(abs(o["bbox_mm"][i] - float(p["dims_mm"][i])) <= 0.01
                                  for i in range(3))
    # STL 是 B-rep 的三角化：曲面圆角处会有离散误差（~0.1%），阈值按三角化精度定 0.3%，
    # 不是放宽设计判据；尺寸仍用 bbox 严格卡 0.01 mm。
    bad = [o["part"] for o in vols if o["volume_error"] > 3e-3 or not o.get("bbox_match", True)]
    report.update({
        "objects": vols,
        "blend": scene.get("blend"), "preview_iso": scene.get("preview_iso"),
        "preview_exploded": scene.get("preview_exploded"),
        "envelope_mm": scene.get("envelope_mm"),
        "summary": {"pass": not bad and scene.get("imported") == len(parts),
                    "status": "pass" if not bad else "fail",
                    "imported": scene.get("imported"), "parts": len(parts),
                    "bad_parts": bad,
                    "note": "Blender 独立回读生产 STL：体积与 CAD B-rep（或名义）一致、包围盒一致才 pass"},
    })
    save_json(rep_path, report)

    if args.package and report["summary"]["pass"]:
        pkg = ensure_dir(os.path.join(os.path.abspath(args.package), "media", "preview"))
        for k in ("preview_iso", "preview_exploded"):
            src = report.get(k)
            if src and os.path.exists(src):
                shutil.copyfile(src, os.path.join(pkg, os.path.basename(src)))
        if report.get("blend") and os.path.exists(report["blend"]):
            shutil.copyfile(report["blend"], os.path.join(
                pkg, f'{os.environ.get("PRODUCTCHAIN_SKU", "atlas4")}_scene.blend'))

    print(json.dumps({"pass": report["summary"]["pass"], "status": report["summary"]["status"],
                      "imported": report["summary"].get("imported"),
                      "envelope_mm": report.get("envelope_mm"),
                      "bad": report["summary"].get("bad_parts")},
                     ensure_ascii=False, indent=2))
    return 0 if report["summary"]["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())