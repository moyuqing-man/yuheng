"""MCP server（stdio，零依赖 JSON-RPC）：面向复杂编排任务。

协议：MCP 2024-11-05，stdio 传输使用按行分隔的 JSON。
启动：python scripts/mcp_server.py
"""

from __future__ import annotations

import json
import os
import sys
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from mf import __version__  # noqa: E402
from mf import io_formats as iof  # noqa: E402
from mf import primitives as P  # noqa: E402
from mf import raster  # noqa: E402
from mf import selfcheck as sc  # noqa: E402
from mf.asset import Asset, build_from_lineart  # noqa: E402
from mf.partition import partition, to_annotations  # noqa: E402

SERVER_INFO = {"name": "meshforge", "version": __version__}
PROTOCOL = "2024-11-05"


TOOLS = [
    {
        "name": "mf_full_pipeline",
        "description": "整链：从 lineart-output 运行目录生成可拆合 3D 资产（构建→UV→烘焙→对比自检→返工→导出→预览）。适合需要多轮返工的复杂任务。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "run_dir": {"type": "string", "description": "lineart-output 的 runs/<name> 目录"},
                "out_dir": {"type": "string", "description": "输出目录"},
                "name": {"type": "string"},
                "tex_size": {"type": "integer", "default": 1024},
                "maps": {"type": "string", "default": "normal,ao,curvature,albedo,orm,height,thickness"},
                "samples": {"type": "integer", "default": 12},
                "depth_scale": {"type": "number", "default": 1.0},
                "tune": {"type": "boolean", "default": True},
                "subject_type": {"type": "string", "enum": ["artifact", "creature"]},
                "formats": {"type": "string", "default": "glb,obj,stl"},
                "fit": {"type": "string", "enum": ["auto", "mask", "oriented", "primitive"], "default": "auto",
                        "description": "auto=按掩码质量自动；mask=原稿轮廓挤出；oriented=细长件主轴定向；primitive=纯图元"},
            },
            "required": ["run_dir", "out_dir"],
        },
    },
    {
        "name": "mf_build_asset",
        "description": "按标注/几何/色彩产物构建分层可拆合资产（L1 模块 / L2 子模块 / L3 零件 或 器官三级），并自动生成装配插槽。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "run_dir": {"type": "string"},
                "out": {"type": "string", "description": "asset.json 输出路径"},
                "depth_scale": {"type": "number", "default": 1.0},
                "bevel_ratio": {"type": "number", "default": 0.06},
                "min_part_px": {"type": "number", "default": 8.0},
                "detail": {"type": "string", "enum": ["low", "mid", "high"], "default": "low"},
                "fit": {"type": "string", "enum": ["auto", "mask", "oriented", "primitive"], "default": "auto"},
                "subject_type": {"type": "string", "enum": ["artifact", "creature"]},
                "height_units": {"type": "number", "default": 2.0},
            },
            "required": ["run_dir", "out"],
        },
    },
    {
        "name": "mf_auto_partition",
        "description": "无标注冷启动：从原稿一键粗分辨模块/部位/色彩（Lab 聚类 + 连通域 + 图元建议），可另存 annotations 草案。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "image": {"type": "string"},
                "out_dir": {"type": "string"},
                "k": {"type": "integer", "default": 6},
                "min_area_ratio": {"type": "number", "default": 0.004},
                "subject_type": {"type": "string", "enum": ["artifact", "creature"]},
                "annotations_out": {"type": "string"},
            },
            "required": ["image", "out_dir"],
        },
    },
    {
        "name": "mf_unwrap",
        "description": "UV 展开与图集打包（smart=按法线分岛+货架打包；xatlas 存在时自动用 xatlas）。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "asset": {"type": "string"},
                "mode": {"type": "string", "enum": ["smart", "box", "keep"], "default": "smart"},
                "padding": {"type": "number", "default": 0.01},
            },
            "required": ["asset"],
        },
    },
    {
        "name": "mf_bake_maps",
        "description": "烘焙各式贴图：法线（切线空间，high→low 双向射线）、AO、曲率、反照率、ORM、高度、厚度。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "asset": {"type": "string"},
                "high": {"type": "string", "description": "高模 asset.json（可省略，用低模自遮蔽）"},
                "out_dir": {"type": "string"},
                "size": {"type": "integer", "default": 1024},
                "maps": {"type": "string", "default": "normal,ao,curvature,albedo,orm,height,thickness"},
                "samples": {"type": "integer", "default": 12},
                "ray_dist": {"type": "number"},
            },
            "required": ["asset", "out_dir"],
        },
    },
    {
        "name": "mf_boolean",
        "description": "部件布尔：union / subtract / intersect。默认 BSP-CSG 自建内核，检测到 manifold3d 时自动升级为保流形内核。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "asset": {"type": "string"},
                "ids": {"type": "array", "items": {"type": "string"}},
                "op": {"type": "string", "enum": ["union", "subtract", "intersect"], "default": "union"},
                "keep_source": {"type": "boolean", "default": False},
            },
            "required": ["asset", "ids"],
        },
    },
    {
        "name": "mf_merge_parts",
        "description": "节点级合并（join，保留材质/UV）或布尔合并（union，生成流形外壳，需重做 UV）。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "asset": {"type": "string"},
                "ids": {"type": "array", "items": {"type": "string"}},
                "op": {"type": "string", "enum": ["join", "union"], "default": "join"},
                "keep_source": {"type": "boolean", "default": False},
            },
            "required": ["asset", "ids"],
        },
    },
    {
        "name": "mf_disassemble",
        "description": "拆件：按径向爆炸展开，写回拆卸矩阵（assembly.json 可逆）。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "asset": {"type": "string"},
                "factor": {"type": "number", "default": 0.35},
            },
            "required": ["asset"],
        },
    },
    {
        "name": "mf_assemble",
        "description": "按插槽把子件对位拼回父件（拆件的逆操作）。",
        "inputSchema": {
            "type": "object",
            "properties": {"asset": {"type": "string"}, "child_id": {"type": "string"}},
            "required": ["asset", "child_id"],
        },
    },
    {
        "name": "mf_selfcheck",
        "description": "对比自检：剪影 IoU、部位框偏差、色彩 ΔE00、流形率、UV 重叠、贴图覆盖，返回 deficiencies 与返工计划。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "asset": {"type": "string"},
                "run_dir": {"type": "string"},
                "out": {"type": "string"},
            },
            "required": ["asset", "run_dir"],
        },
    },
    {
        "name": "mf_export_asset",
        "description": "导出 GLB（含法线/ORM/反照率贴图）、OBJ+MTL、STL、PLY，以及 assembly.json（零件树/材质/插槽/拆卸矩阵）。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "asset": {"type": "string"},
                "out_dir": {"type": "string"},
                "textures_dir": {"type": "string"},
                "formats": {"type": "string", "default": "glb,obj,stl"},
                "exploded": {"type": "boolean", "default": True},
            },
            "required": ["asset", "out_dir"],
        },
    },
    {
        "name": "mf_render_preview",
        "description": "渲染预览（front/iso/sheet），可高亮单个部位，用于人工复核。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "asset": {"type": "string"},
                "out": {"type": "string"},
                "view": {"type": "string", "default": "iso"},
                "width": {"type": "integer", "default": 900},
                "height": {"type": "integer", "default": 900},
                "highlight": {"type": "string"},
            },
            "required": ["asset", "out"],
        },
    },
    {
        "name": "mf_inspect_asset",
        "description": "资产体检：层级、网格统计、UV 质量、UV 重叠、材质与插槽。",
        "inputSchema": {"type": "object", "properties": {"asset": {"type": "string"}}, "required": ["asset"]},
    },
    {
        "name": "mf_primitive",
        "description": "程序化图元（rounded_box/ellipsoid/cylinder/cone/capsule/torus/lathe/screw/blade/extrude），直接导出文件。",
        "inputSchema": {
            "type": "object",
            "properties": {
                "shape": {"type": "string"},
                "params": {"type": "object"},
                "out": {"type": "string"},
            },
            "required": ["shape", "out"],
        },
    },
]


def _load(path: str) -> Asset:
    return Asset.load(path)


def _call_tool(name: str, args: dict) -> dict:
    if name == "mf_full_pipeline":
        from mf.pipeline import run_pipeline
        maps = tuple(m.strip() for m in args.get("maps", "normal,ao,curvature,albedo,orm,height,thickness").split(","))
        fmts = tuple(f.strip() for f in args.get("formats", "glb,obj,stl").split(","))
        rep = run_pipeline(
            args["run_dir"], args["out_dir"], name=args.get("name"),
            tex_size=int(args.get("tex_size", 1024)), maps=maps,
            samples=int(args.get("samples", 12)), depth_scale=float(args.get("depth_scale", 1.0)),
            tune=bool(args.get("tune", True)), subject_type=args.get("subject_type"), formats=fmts,
            fit=args.get("fit", "auto"),
        )
        return {
            "ok": True, "selfcheck_pass": rep["selfcheck_pass"], "silhouette_iou": rep["silhouette_iou"],
            "deficiencies": rep["deficiencies"], "out_dir": rep["out_dir"],
        }
    if name == "mf_build_asset":
        asset = build_from_lineart(
            args["run_dir"], out_name=args.get("name"), subject_type=args.get("subject_type"),
            height_units=float(args.get("height_units", 2.0)),
            bevel_ratio=float(args.get("bevel_ratio", 0.06)),
            depth_scale=float(args.get("depth_scale", 1.0)),
            min_part_px=float(args.get("min_part_px", 8.0)), detail=args.get("detail", "low"),
            fit=args.get("fit", "mask"),
        )
        asset.save(args["out"])
        return {"ok": True, "asset": args["out"], "stats": asset.stats()}
    if name == "mf_auto_partition":
        rep = partition(
            args["image"], args["out_dir"], k=int(args.get("k", 6)),
            min_area_ratio=float(args.get("min_area_ratio", 0.004)),
            subject_type=args.get("subject_type", "artifact"),
        )
        out = {"ok": True, "regions": len(rep["regions"]), "overlay": os.path.join(args["out_dir"], "coarse_partition_overlay.png")}
        if args.get("annotations_out"):
            ann = to_annotations(rep)
            with open(args["annotations_out"], "w", encoding="utf-8") as f:
                json.dump(ann, f, ensure_ascii=False, indent=2)
            out["annotations_draft"] = args["annotations_out"]
        return out
    if name == "mf_unwrap":
        from mf import uv as uvl
        asset = _load(args["asset"])
        for pid in asset.order:
            p = asset.parts[pid]
            if p.mesh is None:
                continue
            if args.get("mode", "smart") == "smart":
                p.mesh, _ = uvl.smart_unwrap(p.mesh, padding=float(args.get("padding", 0.01)))
            elif args.get("mode") == "box":
                p.mesh = uvl.project_box(p.mesh)
        asset.save(args["asset"])
        return {"ok": True, "parts": len(asset.order)}
    if name == "mf_bake_maps":
        from mf.pipeline import _textures_as_images, bake_asset
        asset = _load(args["asset"])
        high = _load(args["high"]) if args.get("high") else None
        maps = tuple(m.strip() for m in args.get("maps", "normal,ao,curvature,albedo,orm,height,thickness").split(","))
        res = bake_asset(asset, high, size=int(args.get("size", 1024)), maps=maps,
                         samples=int(args.get("samples", 12)), ray_dist=args.get("ray_dist"))
        os.makedirs(args["out_dir"], exist_ok=True)
        files = {}
        for k, img in _textures_as_images(res["maps"]).items():
            p = os.path.join(args["out_dir"], f"{asset.name}_{k}.png")
            img.save(p)
            files[k] = p
        asset.uv_report = res["stats"]
        asset.save(args["asset"])
        return {"ok": True, "maps": files, "stats": res["stats"]}
    if name == "mf_boolean":
        from mf.csg import boolean
        asset = _load(args["asset"])
        ids = args["ids"]
        base = _load(args["asset"]).parts[ids[0]].world_mesh()
        acc = base
        for pid in ids[1:]:
            acc = boolean(acc, asset.parts[pid].world_mesh(), op=args.get("op", "union"))
        return {"ok": True, "stats": acc.stats(), "backend": acc.meta.get("backend")}
    if name in ("mf_merge_parts",):
        asset = _load(args["asset"])
        rep = asset.merge_parts(args["ids"], op=args.get("op", "join"), keep_source=bool(args.get("keep_source", False)))
        if rep.get("merged"):
            asset.save(args["asset"])
        return rep
    if name == "mf_disassemble":
        asset = _load(args["asset"])
        rep = asset.disassemble(factor=float(args.get("factor", 0.35)))
        asset.save(args["asset"])
        return {"ok": True, **rep}
    if name == "mf_assemble":
        asset = _load(args["asset"])
        rep = asset.attach(args["child_id"])
        if rep.get("attached"):
            asset.save(args["asset"])
        return rep
    if name == "mf_selfcheck":
        asset = _load(args["asset"])
        rep = sc.run(asset, args["run_dir"], out_path=args.get("out"))
        return {"ok": True, **rep}
    if name == "mf_export_asset":
        from PIL import Image
        from mf.pipeline import export
        asset = _load(args["asset"])
        textures = {}
        tdir = args.get("textures_dir")
        if tdir:
            for k in ("albedo", "normal", "orm", "ao", "curvature", "height", "thickness"):
                p = os.path.join(tdir, f"{asset.name}_{k}.png")
                if os.path.exists(p):
                    textures[k] = Image.open(p).convert("RGB")
        fmts = tuple(f.strip() for f in args.get("formats", "glb,obj,stl").split(","))
        rep = export(asset, args["out_dir"], textures=textures, formats=fmts,
                     exploded=bool(args.get("exploded", True)))
        return {"ok": True, **rep}
    if name == "mf_render_preview":
        asset = _load(args["asset"])
        parts = asset.world_parts()
        os.makedirs(os.path.dirname(os.path.abspath(args["out"])) or ".", exist_ok=True)
        if args.get("view") == "sheet":
            img = raster.render_sheet(parts, int(args.get("width", 900)) // 2, int(args.get("height", 900)) // 2)
        else:
            img = raster.render(parts, int(args.get("width", 900)), int(args.get("height", 900)),
                                view=args.get("view", "iso"), highlight=args.get("highlight"))
        img.save(args["out"])
        return {"ok": True, "out": args["out"]}
    if name == "mf_inspect_asset":
        asset = _load(args["asset"])
        from mf.bake import uv_overlap_ratio
        from mf.uv import uv_quality
        parts = {}
        for pid in asset.order:
            p = asset.parts[pid]
            if p.mesh is None:
                continue
            parts[pid] = {"label": p.label, "level": p.level, "stats": p.mesh.stats(),
                          "uv": uv_quality(p.mesh), "uv_overlap": round(uv_overlap_ratio(p.mesh, 128), 4),
                          "material": p.material, "sockets": p.sockets}
        return {"ok": True, "summary": asset.stats(), "parts": parts}
    if name == "mf_primitive":
        shape = args["shape"]
        if shape not in P.PRIMITIVES:
            return {"ok": False, "error": f"未知图元 {shape}"}
        mesh = P.PRIMITIVES[shape](**(args.get("params") or {}))
        out = args["out"]
        ext = os.path.splitext(out)[1].lower()
        if ext == ".glb":
            iof.write_glb(out, [{"name": shape, "mesh": mesh, "materials": [{"name": shape, "base_color": "#C9CDD3"}]}], shape)
        elif ext == ".obj":
            iof.write_obj(out, [{"name": shape, "mesh": mesh, "materials": [{"name": shape, "base_color": "#C9CDD3"}]}])
        elif ext == ".stl":
            iof.write_stl(out, mesh)
        elif ext == ".ply":
            iof.write_ply(out, mesh)
        else:
            return {"ok": False, "error": "仅支持 .glb/.obj/.stl/.ply"}
        return {"ok": True, "out": out, "stats": mesh.stats()}
    return {"ok": False, "error": f"未知工具 {name}"}


def _respond(mid, result=None, error=None):
    msg = {"jsonrpc": "2.0", "id": mid}
    if error is not None:
        msg["error"] = error
    else:
        msg["result"] = result
    sys.stdout.write(json.dumps(msg, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def handle(msg: dict):
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        return _respond(mid, {
            "protocolVersion": PROTOCOL,
            "capabilities": {"tools": {"listChanged": False}},
            "serverInfo": SERVER_INFO,
            "instructions": "meshforge：程序化 3D 建模、拆合、贴图/法线烘焙、对比自检。复杂任务优先用 mf_full_pipeline。",
        })
    if method in ("notifications/initialized", "notifications/cancelled"):
        return
    if method == "ping":
        return _respond(mid, {})
    if method == "tools/list":
        return _respond(mid, {"tools": TOOLS})
    if method == "tools/call":
        name = params.get("name")
        args = params.get("arguments") or {}
        try:
            result = _call_tool(name, args)
            text = json.dumps(result, ensure_ascii=False)
            return _respond(mid, {"content": [{"type": "text", "text": text}], "isError": not result.get("ok", True)})
        except Exception as e:
            tb = traceback.format_exc()
            return _respond(mid, {"content": [{"type": "text", "text": json.dumps({"ok": False, "error": str(e), "trace": tb}, ensure_ascii=False)}], "isError": True})
    if method in ("resources/list", "prompts/list"):
        return _respond(mid, {"resources": []} if method == "resources/list" else {"prompts": []})
    if mid is not None:
        return _respond(mid, error={"code": -32601, "message": f"Method not found: {method}"})


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(msg, list):
            for m in msg:
                handle(m)
        else:
            handle(msg)


if __name__ == "__main__":
    main()