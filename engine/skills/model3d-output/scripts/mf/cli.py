"""meshforge 命令行：面向简单、重复、快速的工作。

复杂编排（多轮返工、整链生成）走 MCP server，见 mcp_server.py。
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys

import numpy as np

from . import __version__, backends
from . import io_formats as iof
from . import primitives as P
from . import raster
from .asset import Asset, build_from_lineart
from .bake import bake, uv_overlap_ratio
from .mesh import Mesh
from .partition import partition, to_annotations
from . import selfcheck as sc
from . import uv as uvl


def _print(obj):
    print(json.dumps(obj, ensure_ascii=False, indent=2))


def _load(path: str) -> Asset:
    return Asset.load(path)


# ---------------------------------------------------------------- 子命令


def cmd_doctor(args):
    from .bake import _self_ao  # noqa: F401  确认模块可导入
    rep = {
        "tool": "meshforge",
        "version": __version__,
        "python": sys.version.split()[0],
        "optional_backends": backends(),
        "notes": "manifold3d/xatlas 存在则自动用于布尔与 UV；缺失时回退自建实现",
    }
    _print(rep)


def cmd_prim(args):
    shape = args.shape
    size = tuple(float(v) for v in args.size.split(",")) if args.size else None
    kwargs = {}
    if shape in ("box", "rounded_box", "plate"):
        kwargs["size"] = size or (1.0, 1.0, 1.0)
        if args.bevel is not None:
            kwargs["bevel"] = args.bevel
    elif shape in ("ellipsoid", "sphere"):
        kwargs["size"] = size or (1.0, 1.0, 1.0) if shape == "ellipsoid" else None
        if shape == "sphere":
            kwargs = {"radius": (size[0] / 2 if size else 0.5)}
    elif shape == "cylinder":
        kwargs = {"radius": size[0] / 2 if size else 0.5, "height": size[1] if size and len(size) > 1 else 1.0,
                  "segments": args.segments}
    elif shape == "cone":
        kwargs = {"r_bottom": size[0] / 2 if size else 0.5, "r_top": size[1] / 2 if size and len(size) > 1 else 0.0,
                  "height": size[2] if size and len(size) > 2 else 1.0, "segments": args.segments}
    elif shape == "capsule":
        kwargs = {"radius": size[0] / 2 if size else 0.3, "height": size[1] if size and len(size) > 1 else 1.0}
    elif shape == "torus":
        kwargs = {"major": size[0] / 2 if size else 0.5, "minor": size[1] / 2 if size and len(size) > 1 else 0.12}
    elif shape == "screw":
        kwargs = {"radius": size[0] / 2 if size else 0.08, "length": size[1] if size and len(size) > 1 else 0.5}
    elif shape == "blade":
        kwargs = {"length": size[0] if size else 2.0, "chord_root": size[1] if size and len(size) > 1 else 0.4}
    elif shape == "loft_blend":
        w = size[0] if size else 1.0
        h = size[1] if size and len(size) > 1 else 1.0
        kwargs = {"polygon": P.polygon_from_bbox(w, h, n=40),
                  "height": size[2] if size and len(size) > 2 else 0.3,
                  "blend": 0.14, "sections": 9}
    elif shape == "loft":
        w = size[0] if size else 1.0
        h = size[1] if size and len(size) > 1 else 1.0
        base = P.polygon_from_bbox(w, h, n=40)
        secs = []
        for t in np.linspace(0.0, 1.0, 9):
            s = 1.0 - 0.12 * (1.0 - math.sin(math.pi * t))
            secs.append(np.column_stack([base * s, np.full(len(base), -0.15 + 0.3 * t)]))
        kwargs = {"sections": secs}
    else:
        raise SystemExit(f"未知图元: {shape}")
    mesh = P.PRIMITIVES[shape](**kwargs)
    mesh.meta["name"] = shape
    out = args.out
    os.makedirs(os.path.dirname(os.path.abspath(out)) or ".", exist_ok=True)
    ext = os.path.splitext(out)[1].lower()
    if ext == ".glb":
        res = iof.write_glb(out, [{"name": shape, "mesh": mesh, "materials": [{"name": shape, "base_color": "#C9CDD3"}]}], shape)
    elif ext == ".obj":
        res = iof.write_obj(out, [{"name": shape, "mesh": mesh, "materials": [{"name": shape, "base_color": "#C9CDD3"}]}])
    elif ext == ".stl":
        res = iof.write_stl(out, mesh)
    elif ext == ".ply":
        res = iof.write_ply(out, mesh)
    else:
        raise SystemExit("输出格式只支持 .glb/.obj/.stl/.ply")
    _print({"primitive": shape, "stats": mesh.stats(), "export": res})


def cmd_partition(args):
    rep = partition(args.image, args.out, k=args.k, min_area_ratio=args.min_area,
                    subject_type=args.type)
    if args.annotations:
        ann = to_annotations(rep)
        os.makedirs(os.path.dirname(os.path.abspath(args.annotations)) or ".", exist_ok=True)
        with open(args.annotations, "w", encoding="utf-8") as f:
            json.dump(ann, f, ensure_ascii=False, indent=2)
        rep["annotations_draft"] = args.annotations
    _print({"regions": len(rep["regions"]), "out": args.out, "annotations_draft": args.annotations})


def cmd_build(args):
    asset = build_from_lineart(
        args.run, out_name=args.name, subject_type=args.type, height_units=args.height_units,
        bevel_ratio=args.bevel_ratio, depth_scale=args.depth_scale, min_part_px=args.min_part_px,
        detail=args.detail, fit=args.fit, curve=args.curve,
    )
    asset.save(args.out)
    _print({"asset": args.out, **asset.stats()})


def cmd_inspect(args):
    asset = _load(args.asset)
    detail = {}
    for pid in asset.order:
        p = asset.parts[pid]
        if p.mesh is None:
            continue
        detail[pid] = {"label": p.label, "level": p.level, "material": p.material.get("base_color"),
                       "stats": p.mesh.stats(), "uv": uvl.uv_quality(p.mesh),
                       "uv_overlap": round(uv_overlap_ratio(p.mesh, 128), 4)}
    _print({"summary": asset.stats(), "parts": detail})


def cmd_unwrap(args):
    asset = _load(args.asset)
    total = 0
    for pid in asset.order:
        p = asset.parts[pid]
        if p.mesh is None or len(p.mesh.faces) == 0:
            continue
        if args.mode == "smart":
            p.mesh, rep = uvl.smart_unwrap(p.mesh, padding=args.padding)
        elif args.mode == "box":
            p.mesh = uvl.project_box(p.mesh)
            rep = {"backend": "project_box"}
        else:
            rep = {"backend": "keep"}
        total += 1
        asset.uv_report[pid] = rep
    asset.save(args.asset)
    _print({"unwrapped": total, "mode": args.mode})


def cmd_bake(args):
    from .pipeline import bake_asset, _textures_as_images

    asset = _load(args.asset)
    high = _load(args.high) if args.high else None
    maps = tuple(m.strip() for m in args.maps.split(",") if m.strip())
    res = bake_asset(asset, high, size=args.size, maps=maps, samples=args.samples,
                     ray_dist=args.ray_dist)
    os.makedirs(args.out, exist_ok=True)
    imgs = _textures_as_images(res["maps"])
    for name, img in imgs.items():
        img.save(os.path.join(args.out, f"{asset.name}_{name}.png"))
    asset.uv_report = res["stats"]
    asset.save(args.asset)
    _print({"maps": sorted(imgs), "stats": res["stats"], "out": args.out})


def cmd_render(args):
    asset = _load(args.asset)
    parts = asset.world_parts()
    os.makedirs(os.path.dirname(os.path.abspath(args.out)) or ".", exist_ok=True)
    if args.view == "sheet":
        img = raster.render_sheet(parts, args.width, args.height)
    else:
        img = raster.render(parts, args.width, args.height, view=args.view, wire=args.wire,
                            highlight=args.highlight)
    img.save(args.out)
    _print({"out": args.out, "view": args.view})


def cmd_split(args):
    asset = _load(args.asset)
    rep = asset.disassemble(factor=args.factor)
    asset.save(args.asset)
    _print({"parts": len(asset.parts), "factor": args.factor})


def cmd_merge(args):
    asset = _load(args.asset)
    ids = [i.strip() for i in args.ids.split(",") if i.strip()]
    rep = asset.merge_parts(ids, op=args.op, keep_source=args.keep_source)
    if rep.get("merged"):
        asset.save(args.asset)
    _print(rep)


def cmd_sockets(args):
    asset = _load(args.asset)
    rep = asset.auto_sockets()
    asset.save(args.asset)
    _print(rep)


def cmd_selfcheck(args):
    asset = _load(args.asset)
    rep = sc.run(asset, args.run, out_path=args.out)
    _print({"pass": rep["pass"], "metrics": rep["metrics"],
            "deficiencies": rep["deficiencies"], "rework": rep["rework"], "out": args.out})


def cmd_export(args):
    asset = _load(args.asset)
    textures = {}
    for name in ("albedo", "normal", "orm", "ao", "curvature", "height", "thickness"):
        p = os.path.join(args.textures, f"{asset.name}_{name}.png") if args.textures else ""
        if p and os.path.exists(p):
            from PIL import Image
            textures[name] = Image.open(p).convert("RGB")
    formats = tuple(f.strip() for f in args.formats.split(",") if f.strip())
    rep = _load_export(asset, args.out, textures, formats, exploded=not args.no_exploded)
    _print(rep)


def _load_export(asset, out, textures, formats, exploded):
    from .pipeline import export
    return export(asset, out, textures=textures, formats=formats, exploded=exploded)


def cmd_pipeline(args):
    from .pipeline import run_pipeline
    maps = tuple(m.strip() for m in args.maps.split(",") if m.strip())
    formats = tuple(f.strip() for f in args.formats.split(",") if f.strip())
    rep = run_pipeline(
        args.run, args.out, name=args.name, depth_scale=args.depth_scale,
        bevel_ratio=args.bevel_ratio, min_part_px=args.min_part_px, tex_size=args.size,
        maps=maps, samples=args.samples, ray_dist=args.ray_dist, tune=not args.no_tune,
        formats=formats, height_units=args.height_units, subject_type=args.type,
        fit=args.fit, curve=args.curve,
    )
    _print({"name": rep["name"], "silhouette_iou": rep["silhouette_iou"],
            "selfcheck_pass": rep["selfcheck_pass"], "deficiencies": len(rep["deficiencies"]),
            "out": rep["out_dir"]})


# ---------------------------------------------------------------- 入口


def build_parser():
    ap = argparse.ArgumentParser(prog="meshforge", description="轻量 3D 资产工具：程序化建模 / 拆合 / 烘焙 / 自检")
    ap.add_argument("--version", action="version", version=f"meshforge {__version__}")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("doctor", help="环境与可选后端自检")
    p.set_defaults(func=cmd_doctor)

    p = sub.add_parser("prim", help="快速生成单个图元并导出")
    p.add_argument("--shape", required=True, choices=sorted(P.PRIMITIVES.keys()))
    p.add_argument("--size", default=None, help="逗号分隔尺寸，如 1,0.6,0.2")
    p.add_argument("--bevel", type=float, default=None)
    p.add_argument("--segments", type=int, default=32)
    p.add_argument("--out", required=True)
    p.set_defaults(func=cmd_prim)

    p = sub.add_parser("partition", help="原稿一键粗分辨模块/部位/色彩")
    p.add_argument("--image", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--k", type=int, default=6)
    p.add_argument("--min-area", type=float, default=0.004)
    p.add_argument("--type", default="artifact", choices=["artifact", "creature"])
    p.add_argument("--annotations", default=None, help="同时写出 annotations 草案 JSON")
    p.set_defaults(func=cmd_partition)

    p = sub.add_parser("build", help="从 lineart-output 产物构建可拆合资产")
    p.add_argument("--run", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--name", default=None)
    p.add_argument("--type", default=None, choices=["artifact", "creature"])
    p.add_argument("--height-units", type=float, default=2.0)
    p.add_argument("--bevel-ratio", type=float, default=0.06)
    p.add_argument("--depth-scale", type=float, default=1.0)
    p.add_argument("--min-part-px", type=float, default=8.0)
    p.add_argument("--detail", default="low", choices=["low", "mid", "high"])
    p.add_argument("--fit", default="auto", choices=["auto", "mask", "oriented", "primitive"],
                   help="auto=按掩码质量自动选择 / mask=原稿轮廓挤出 / oriented=细长件主轴定向 / primitive=纯图元")
    p.add_argument("--curve", action=argparse.BooleanOptionalAction, default=True,
                   help="弧面件用多截面放样（面过渡）替代恒定截面 extrude；--no-curve 关闭")
    p.set_defaults(func=cmd_build)

    p = sub.add_parser("inspect", help="查看资产结构与网格质量")
    p.add_argument("--asset", required=True)
    p.set_defaults(func=cmd_inspect)

    p = sub.add_parser("unwrap", help="UV 展开（smart/box/keep）")
    p.add_argument("--asset", required=True)
    p.add_argument("--mode", default="smart", choices=["smart", "box", "keep"])
    p.add_argument("--padding", type=float, default=0.01)
    p.set_defaults(func=cmd_unwrap)

    p = sub.add_parser("bake", help="烘焙贴图（法线/AO/曲率/反照率/ORM/高度/厚度）")
    p.add_argument("--asset", required=True)
    p.add_argument("--high", default=None, help="高模资产（asset.json）")
    p.add_argument("--size", type=int, default=1024)
    p.add_argument("--maps", default="normal,ao,curvature,albedo,orm,height,thickness")
    p.add_argument("--samples", type=int, default=12)
    p.add_argument("--ray-dist", type=float, default=None)
    p.add_argument("--out", required=True)
    p.set_defaults(func=cmd_bake)

    p = sub.add_parser("render", help="渲染预览图")
    p.add_argument("--asset", required=True)
    p.add_argument("--view", default="front")
    p.add_argument("--width", type=int, default=900)
    p.add_argument("--height", type=int, default=900)
    p.add_argument("--wire", action="store_true")
    p.add_argument("--highlight", default=None)
    p.add_argument("--out", required=True)
    p.set_defaults(func=cmd_render)

    p = sub.add_parser("split", help="拆件（爆炸图 + 拆卸矩阵）")
    p.add_argument("--asset", required=True)
    p.add_argument("--factor", type=float, default=0.35)
    p.set_defaults(func=cmd_split)

    p = sub.add_parser("merge", help="合并部件（join 保材质 / union 布尔）")
    p.add_argument("--asset", required=True)
    p.add_argument("--ids", required=True)
    p.add_argument("--op", default="join", choices=["join", "union"])
    p.add_argument("--keep-source", action="store_true")
    p.set_defaults(func=cmd_merge)

    p = sub.add_parser("sockets", help="重建装配插槽")
    p.add_argument("--asset", required=True)
    p.set_defaults(func=cmd_sockets)

    p = sub.add_parser("selfcheck", help="与原稿对比自检 + 返工计划")
    p.add_argument("--asset", required=True)
    p.add_argument("--run", required=True)
    p.add_argument("--out", default=None)
    p.set_defaults(func=cmd_selfcheck)

    p = sub.add_parser("export", help="导出 GLB/OBJ/STL/PLY + assembly.json")
    p.add_argument("--asset", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--textures", default=None)
    p.add_argument("--formats", default="glb,obj,stl")
    p.add_argument("--no-exploded", action="store_true")
    p.set_defaults(func=cmd_export)

    p = sub.add_parser("pipeline", help="整链：构建→UV→烘焙→自检→导出")
    p.add_argument("--run", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--name", default=None)
    p.add_argument("--type", default=None, choices=["artifact", "creature"])
    p.add_argument("--size", type=int, default=1024)
    p.add_argument("--maps", default="normal,ao,curvature,albedo,orm,height,thickness")
    p.add_argument("--samples", type=int, default=12)
    p.add_argument("--ray-dist", type=float, default=None)
    p.add_argument("--depth-scale", type=float, default=1.0)
    p.add_argument("--bevel-ratio", type=float, default=0.06)
    p.add_argument("--min-part-px", type=float, default=8.0)
    p.add_argument("--height-units", type=float, default=2.0)
    p.add_argument("--formats", default="glb,obj,stl")
    p.add_argument("--fit", default="auto", choices=["auto", "mask", "oriented", "primitive"])
    p.add_argument("--curve", action=argparse.BooleanOptionalAction, default=True,
                   help="弧面件用多截面放样（面过渡）替代恒定截面 extrude；--no-curve 关闭")
    p.add_argument("--no-tune", action="store_true")
    p.set_defaults(func=cmd_pipeline)
    return ap


def main(argv=None):
    ap = build_parser()
    args = ap.parse_args(argv)
    args.func(args)


if __name__ == "__main__":
    main()