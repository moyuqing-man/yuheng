"""3D 资产流水线：构建 → UV → 烘焙 → 对比自检 → 返工 → 导出 → 打包。"""

from __future__ import annotations

import json
import math
import os

import numpy as np
from PIL import Image

from . import io_formats as iof
from . import mathutil as mu
from . import raster
from . import selfcheck as sc
from . import uv as uvl
from .asset import Asset, build_from_lineart, fit_frames
from .bake import bake, uv_overlap_ratio
from .mask import tolerant_iou
from .mesh import Mesh


# ---------------------------------------------------------------- 图集


def combine_for_bake(asset: Asset, padding_ratio: float = 0.004):
    """把所有部件拼成带统一图集的单一网格：(mesh, materials, tiles)。

    UV 流程：每件先独立展开（保证无自重叠），再把**全部岛**一次性全局打包进一张图集。
    这比"每件分一个 sqrt 网格格子"利用率高（小件不独占格子），纹理覆盖率能到 0.7 以上。
    """
    ids = [pid for pid in asset.order if asset.parts[pid].mesh is not None and len(asset.parts[pid].mesh.faces)]
    if not ids:
        raise RuntimeError("资产没有可烘焙网格")
    locals_ = []
    reports = {}
    for pid in ids:
        local, rep = uvl.smart_unwrap(asset.parts[pid].mesh, padding=0.004)
        rep["overlap"] = round(float(uv_overlap_ratio(local, 128)), 4)
        reports[pid] = rep
        locals_.append(local)
    tile_report = uvl.pack_multi(locals_, padding=padding_ratio)

    combined: Mesh | None = None
    materials = []
    tiles = {}
    for k, pid in enumerate(ids):
        part = asset.parts[pid]
        m = locals_[k]
        part.mesh = m  # 回写图集 UV，保证导出贴图与资产 UV 对齐
        world = m.copy().apply(part.transform)
        world.fmat = np.full(len(world.faces), k, dtype=np.int64)
        combined = world if combined is None else combined.merge(world)
        materials.append({**part.material, "name": f"{pid}_{part.material.get('name', 'mat')}"})
        tiles[pid] = {"slot": k, "unwrap": reports[pid]}
        asset.uv_report.setdefault("parts", {})[pid] = reports[pid]
    asset.uv_report["atlas"] = tile_report
    return combined, materials, tiles


def bake_asset(
    asset: Asset,
    high_asset: Asset | None = None,
    size: int = 1024,
    maps=("normal", "ao", "curvature", "albedo", "orm", "height", "thickness"),
    samples: int = 12,
    ray_dist: float | None = None,
    combine: bool = True,
):
    if combine:
        low, materials, tiles = combine_for_bake(asset)
        high_mesh = None
        if high_asset is not None:
            high_mesh = Mesh.merge_all([high_asset.parts[p].world_mesh() for p in high_asset.order
                                        if high_asset.parts[p].mesh is not None])
        result = bake(low, high_mesh, size=size, maps=maps, samples=samples, ray_dist=ray_dist, materials=materials)
        result["tiles"] = tiles
        return result
    raise NotImplementedError("仅支持组合图集烘焙")


# ---------------------------------------------------------------- 导出


def _textures_as_images(maps: dict) -> dict:
    out = {}
    for k, arr in maps.items():
        if k in ("normal", "albedo", "orm", "ao", "curvature", "height", "thickness", "position", "roughness", "metallic"):
            a = np.clip(arr, 0, 1)
            if a.ndim == 3 and a.shape[2] == 3:
                out[k] = Image.fromarray((a * 255).astype(np.uint8), "RGB")
            else:
                out[k] = Image.fromarray((a[..., 0] * 255).astype(np.uint8), "L").convert("RGB")
    return out


def export(
    asset: Asset,
    out_dir: str,
    textures: dict | None = None,
    formats=("glb", "obj", "stl"),
    exploded: bool = True,
    write_assembly: bool = True,
) -> dict:
    os.makedirs(out_dir, exist_ok=True)
    tex_dir = os.path.join(out_dir, "textures")
    tex_files = {}
    if textures:
        os.makedirs(tex_dir, exist_ok=True)
        for name, img in textures.items():
            p = os.path.join(tex_dir, f"{asset.name}_{name}.png")
            img.save(p)
            tex_files[name] = p
    glb_tex = {}
    if textures:
        for k in ("albedo", "orm", "normal"):
            if k in textures:
                glb_tex[k] = textures[k]

    nodes = []
    for pid in asset.order:
        part = asset.parts[pid]
        if part.mesh is None or len(part.mesh.faces) == 0:
            continue
        nodes.append({
            "name": f"{pid}_{part.label}",
            "mesh": part.mesh,
            "materials": [part.material],
            "textures": glb_tex,
            "matrix": part.transform,
            "extras": {
                "part_id": pid,
                "level": part.level,
                "parent": part.parent,
                "visibility": part.visibility,
                "confidence": part.confidence,
                "sockets": part.sockets,
            },
        })
    out = {"textures": tex_files, "nodes": len(nodes)}
    base = os.path.join(out_dir, f"{asset.name}_assembled")
    if "glb" in formats:
        out["glb"] = iof.write_glb(base + ".glb", nodes, asset.name, extras={"stats": asset.stats(), "uv": asset.uv_report})
    if "obj" in formats:
        out["obj"] = iof.write_obj(base + ".obj", nodes)
    if "stl" in formats:
        merged = Mesh.merge_all([n["mesh"].copy().apply(n["matrix"]) for n in nodes])
        out["stl"] = iof.write_stl(base + ".stl", merged)
    if "ply" in formats:
        merged = Mesh.merge_all([n["mesh"].copy().apply(n["matrix"]) for n in nodes])
        out["ply"] = iof.write_ply(base + ".ply", merged)

    if exploded and len(nodes) > 1:
        save = {pid: asset.parts[pid].transform.copy() for pid in asset.order}
        asset.disassemble(factor=0.45)
        ex_nodes = []
        for pid in asset.order:
            part = asset.parts[pid]
            if part.mesh is None or len(part.mesh.faces) == 0:
                continue
            ex_nodes.append({
                "name": f"{pid}_{part.label}",
                "mesh": part.mesh,
                "materials": [part.material],
                "textures": glb_tex,
                "matrix": part.transform,
                "extras": {"part_id": pid, "level": part.level, "parent": part.parent},
            })
        if "glb" in formats:
            out["glb_exploded"] = iof.write_glb(base + "_exploded.glb", ex_nodes, asset.name + "_exploded")
        for pid, m in save.items():
            asset.parts[pid].transform = m

    if write_assembly:
        p = os.path.join(out_dir, "assembly.json")
        data = asset.to_dict()
        data["assembly"] = {
            "units": asset.meta.get("height_units"),
            "coordinate_system": asset.meta.get("coordinate_system"),
            "explode_axis": "radial",
            "textures": tex_files,
        }
        with open(p, "w", encoding="utf-8") as f:
            json.dump(data, f, ensure_ascii=False, indent=2)
        out["assembly"] = p
    return out


# ---------------------------------------------------------------- 预览


def previews(asset: Asset, out_dir: str, artwork_path: str | None = None) -> dict:
    os.makedirs(out_dir, exist_ok=True)
    parts = asset.world_parts()
    out = {}
    bg = (246, 247, 250)
    sheet = raster.render_sheet(parts, 460, 460)
    p = os.path.join(out_dir, "3d_sheet.png")
    sheet.save(p)
    out["sheet"] = p

    art = Image.open(artwork_path).convert("RGB") if artwork_path and os.path.exists(artwork_path) else None
    hu = float(asset.meta.get("height_units", 2.0))
    W = 900
    H = int(min(1200, max(620, W * art.height / max(1, art.width)))) if art else W

    def _hi(view: str, w: int, h: int, aspect: float | None):
        ss = 2
        if aspect is not None:
            ey = hu * 0.5
            ex = ey * aspect
            extent = (ex, ey)
        else:
            extent = None
        img = raster.render(parts, w * ss, h * ss, view=view, extent=extent,
                            center=np.zeros(3) if extent else None, background=bg)
        return img.resize((w, h), Image.LANCZOS)

    front = _hi("front", W, H, (art.width / max(1, art.height)) if art else (W / max(1, H)))
    pv = os.path.join(out_dir, "3d_front.png")
    front.save(pv)
    out["front"] = pv

    iso = _hi("iso", 900, 900, None)
    pv = os.path.join(out_dir, "3d_iso.png")
    iso.save(pv)
    out["iso"] = pv

    if art is not None:
        cmp_img = raster.compare_image(art, front)
        pc = os.path.join(out_dir, "3d_vs_artwork.png")
        cmp_img.save(pc)
        out["compare"] = pc
    return out


# ---------------------------------------------------------------- 主流水线


def _silhouette_score(asset: Asset, run_dir: str) -> float:
    mask, _src = sc._load_mask(run_dir)
    if mask is None:
        return 0.0
    h, w = mask.shape
    aspect = w / h
    hu = float(asset.meta.get("height_units", 2.0))
    ey = hu * 0.5
    ex = ey * aspect
    img = raster.render(asset.world_parts(), width=w, height=h, view="front", extent=(ex, ey),
                        center=np.zeros(3), background=None, silhouette_only=True)
    return float(tolerant_iou(img, mask, 0.008 * float(np.hypot(w, h))))


def run_pipeline(
    run_dir: str,
    out_dir: str,
    name: str | None = None,
    depth_scale: float = 1.0,
    bevel_ratio: float = 0.06,
    min_part_px: float = 8.0,
    tex_size: int = 1024,
    maps=("normal", "ao", "curvature", "albedo", "orm", "height", "thickness"),
    samples: int = 12,
    ray_dist: float | None = None,
    tune: bool = True,
    rounds: int = 3,
    formats=("glb", "obj", "stl"),
    height_units: float = 2.0,
    subject_type: str | None = None,
    fit: str = "auto",
    curve: bool = True,
) -> dict:
    run_dir = os.path.abspath(run_dir)
    name = name or os.path.basename(run_dir.rstrip("\\/"))
    os.makedirs(out_dir, exist_ok=True)
    log: dict = {"name": name, "run_dir": run_dir, "out_dir": os.path.abspath(out_dir), "rounds": []}

    best = None
    scale = depth_scale
    candidates = [depth_scale]
    # 轮廓/定向拟合时前视剪影与厚度基本无关，不做深度调优；纯图元时厚度会影响剪影
    if tune and fit == "primitive":
        candidates = [depth_scale, depth_scale * 0.8, depth_scale * 1.25, depth_scale * 0.6, depth_scale * 1.6]
    for attempt in range(max(1, rounds)):
        asset = build_from_lineart(
            run_dir, out_name=name, subject_type=subject_type, height_units=height_units,
            bevel_ratio=bevel_ratio, depth_scale=scale, min_part_px=min_part_px, detail="low", fit=fit,
            curve=curve,
        )
        score = _silhouette_score(asset, run_dir)
        log["rounds"].append({"attempt": attempt + 1, "depth_scale": round(scale, 4), "silhouette_iou": round(score, 4)})
        if best is None or score > best[0]:
            best = (score, asset, scale)
        if score >= sc.THRESHOLDS["silhouette_iou"] or not tune or fit != "primitive" or attempt == len(candidates) - 1:
            break
        if attempt + 1 < len(candidates):
            scale = candidates[attempt + 1]

    score, asset, scale = best
    asset.meta["depth_scale"] = scale
    asset.meta["silhouette_iou"] = round(score, 4)
    frame_fit = fit_frames(asset)
    asset.meta["frame_fit"] = frame_fit

    high = build_from_lineart(
        run_dir, out_name=name + "_high", subject_type=subject_type, height_units=height_units,
        bevel_ratio=max(bevel_ratio, 0.05), depth_scale=scale, min_part_px=min_part_px, detail="high",
        fit=fit, curve=curve,
    )
    fit_frames(high)

    baked = bake_asset(asset, high, size=tex_size, maps=maps, samples=samples, ray_dist=ray_dist)
    textures = _textures_as_images(baked["maps"])
    asset.uv_report = {**asset.uv_report, **baked["stats"]}
    asset.textures = {k: f"{name}_{k}.png" for k in textures}

    report = sc.run(asset, run_dir, out_path=os.path.join(out_dir, "selfcheck.json"),
                    texture_stats=baked["stats"], bake_stats=baked["stats"])

    prev = previews(asset, os.path.join(out_dir, "preview"),
                    artwork_path=os.path.join(run_dir, "lineart", "01_original_subject.png"))
    exp = export(asset, out_dir, textures=textures, formats=formats, exploded=True)
    asset.save(os.path.join(out_dir, "asset.json"))

    log.update({
        "selected_depth_scale": round(scale, 4),
        "silhouette_iou": round(score, 4),
        "bake": baked["stats"],
        "selfcheck_pass": report["pass"],
        "deficiencies": report["deficiencies"],
        "previews": prev,
        "export": exp,
    })
    with open(os.path.join(out_dir, "pipeline_report.json"), "w", encoding="utf-8") as f:
        json.dump(log, f, ensure_ascii=False, indent=2)
    return log