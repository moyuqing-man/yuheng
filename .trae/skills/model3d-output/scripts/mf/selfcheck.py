"""对比自检与返工计划：把 3D 结果投影回原稿视角做量化比对，不合格给出具体返工参数。"""

from __future__ import annotations

import json
import os

import numpy as np
from PIL import Image

from . import mathutil as mu
from . import raster
from .asset import Asset
from .bake import uv_overlap_ratio
from .mask import coverage_stats as cov_stats
from .mask import covered_ratio, ink_mask, tolerant_iou
from .uv import uv_quality

THRESHOLDS = {
    "silhouette_iou": 0.75,
    "silhouette_recall": 0.88,
    "silhouette_precision": 0.55,
    "part_center_err": 0.045,
    "part_size_err": 0.35,
    "color_delta_e_mean": 10.0,
    "color_delta_e_max": 18.0,
    "manifold_ratio": 0.98,
    "uv_overlap": 0.02,
    "uv_ratio_cv": 1.5,
    "max_triangles": 600000,  # 浮雕基体 + 表面壳片会有一份几何重叠，预算相应放宽
    "socket_coverage": 0.9,
    "texture_coverage": 0.35,
}


def _load_mask(run_dir: str):
    """兼容旧接口：返回 (mask, source)。实现见 mf.mask.load_subject_mask。"""
    from .mask import load_subject_mask

    return load_subject_mask(run_dir)


def _artwork(run_dir: str) -> Image.Image | None:
    for name in ("01_original_subject.png", os.path.join("lineart", "01_original_subject.png")):
        p = os.path.join(run_dir, name)
        if os.path.exists(p):
            return Image.open(p).convert("RGB")
    return None


def _part_projection(asset: Asset, extent_x: float, extent_y: float):
    """返回 {id: (cx, cy, w, h)} 归一化 0–1 的前视投影框。"""
    out = {}
    for pid in asset.order:
        m = asset.parts[pid].world_mesh()
        if len(m.verts) == 0:
            continue
        x = m.verts[:, 0] / extent_x * 0.5 + 0.5
        y = 0.5 - m.verts[:, 1] / extent_y * 0.5
        out[pid] = (float((x.min() + x.max()) / 2), float((y.min() + y.max()) / 2),
                    float(x.max() - x.min()), float(y.max() - y.min()))
    return out


def run(
    asset: Asset,
    run_dir: str,
    out_path: str | None = None,
    texture_stats: dict | None = None,
    bake_stats: dict | None = None,
    render_size: int = 640,
) -> dict:
    run_dir = os.path.abspath(run_dir)
    art = _artwork(run_dir)
    mask, mask_source = _load_mask(run_dir)
    deficiencies: list[dict] = []
    metrics: dict = {"mask_source": mask_source}

    # ---------------------------------------------------------- 1. 剪影对比
    lo, hi = asset.bounds()
    height_units = float(asset.meta.get("height_units", 2.0)) or 2.0
    aspect = (art.width / art.height) if art else 1.0
    ey = height_units * 0.5
    ex = ey * aspect

    silhouette_iou = None
    if mask is not None:
        w = mask.shape[1]
        h = mask.shape[0]
        img = raster.render(
            asset.world_parts(), width=w, height=h, view="front", extent=(ex, ey),
            center=np.zeros(3), background=None, silhouette_only=True,
        )
        stats = cov_stats(img, mask)
        tol_px = 0.008 * float(np.hypot(w, h))
        tol_iou = tolerant_iou(img, mask, tol_px)
        ink = ink_mask(run_dir)
        ink_rec = covered_ratio(img, ink, dilate=3) if ink is not None else None
        silhouette_iou = float(stats["iou"])
        metrics.update({
            "silhouette_iou": round(silhouette_iou, 4),
            "silhouette_iou_tolerant": round(tol_iou, 4),
            "silhouette_recall": stats["recall"],
            "silhouette_precision": stats["precision"],
            "mask_coverage": stats["render_ratio"],
            "ink_coverage": round(ink_rec, 4) if ink_rec is not None else None,
            "tolerance_px": round(tol_px, 1),
        })
        if ink_rec is not None and ink_rec < THRESHOLDS["silhouette_recall"]:
            deficiencies.append({
                "code": "SILHOUETTE_MISS",
                "severity": "high" if ink_rec < 0.75 else "medium",
                "detail": f"原稿结构线覆盖率={ink_rec:.3f} < {THRESHOLDS['silhouette_recall']}：有画到的结构没被模型覆盖",
                "fix": "检查缺失/偏移部位：按 deficiencies 里的 PART_FRAME_MISMATCH 修正，或降低 --min-part-px 补齐小件；"
                       "斜置结构请用 --fit oriented/mask；若原稿是 3/4 视角而非正交前视，先做视角归一或补前/侧视对，"
                       "否则压扁的投影必然覆盖不到原稿线条",
            })
        # 掩码若是回退推导的（02_mask 失效），IoU 只能当参考，不作为硬门禁
        mask_reliable = mask_source in ("02_mask", "alpha")
        if not mask_reliable:
            deficiencies.append({
                "code": "MASK_APPROXIMATE",
                "severity": "medium",
                "detail": f"参考掩码来自兜底推导（{mask_source}），浅色主体内部会缺失，剪影 IoU/精度不可作硬判据",
                "fix": "回上游 lineart-output 重跑主体分割，产出有效的 02_mask.png（见 lineart-output 的 mask 规范），再重跑自检",
            })
        elif stats["precision"] < THRESHOLDS["silhouette_precision"]:
            deficiencies.append({
                "code": "SILHOUETTE_OVERFLOW",
                "severity": "medium",
                "detail": f"剪影精度={stats['precision']:.3f} < {THRESHOLDS['silhouette_precision']}：模型外溢超出原稿主体",
                "fix": "改用轮廓拟合（build --fit mask）或减小该件 --depth-scale；分组节点不要建实体（见 containers）",
            })
        if mask_reliable and tol_iou < THRESHOLDS["silhouette_iou"]:
            deficiencies.append({
                "code": "SILHOUETTE_IOU_LOW",
                "severity": "high" if tol_iou < 0.6 else "medium",
                "detail": f"容差剪影 IoU={tol_iou:.3f} < {THRESHOLDS['silhouette_iou']}（严格 IoU={silhouette_iou:.3f}）",
                "fix": "整体轮廓不贴合：优先 build --fit mask 用原稿轮廓，再按部位逐个修正图元/尺寸",
            })
        elif not mask_reliable and stats["precision"] < 0.30:
            deficiencies.append({
                "code": "SILHOUETTE_OVERFLOW",
                "severity": "low",
                "detail": f"剪影精度仅 {stats['precision']:.3f}（参考掩码不完整，仅作提示）",
                "fix": "用 --fit oriented 收窄细长件，或减小越界件的深度/尺寸",
            })
    else:
        deficiencies.append({
            "code": "MASK_MISSING",
            "severity": "high",
            "detail": "没有可用的原稿主体掩码，剪影无法对比自检",
            "fix": "回上游产出 02_mask.png（或带 alpha 的抠图），再重跑自检",
        })

    # ---------------------------------------------------------- 2. 部位投影框对比
    proj = _part_projection(asset, ex, ey)
    center_errs, size_errs = [], []
    for pid, p in proj.items():
        part = asset.parts[pid]
        if "decal" in part.tags:
            # 壳片按椭圆/掩码从基体表面裁下，投影本就小于标注框，不做框对齐判定
            continue
        bb = part.source.get("bbox_norm")
        if not bb:
            continue
        tx = bb[0] + bb[2] / 2
        ty = bb[1] + bb[3] / 2
        cx, cy, pw, ph = p
        ce = float(np.hypot(cx - tx, cy - ty))
        sw = abs(pw - bb[2]) / max(bb[2], 1e-6)
        sh = abs(ph - bb[3]) / max(bb[3], 1e-6)
        se = float(max(sw, sh))
        center_errs.append(ce)
        size_errs.append(se)
        if ce > THRESHOLDS["part_center_err"] or se > THRESHOLDS["part_size_err"]:
            deficiencies.append({
                "code": "PART_FRAME_MISMATCH",
                "severity": "medium" if se < 0.6 else "high",
                "part_id": pid,
                "detail": f"{pid} {part.label}: 中心偏差={ce:.3f}, 尺寸偏差={se:.2f}",
                "fix": f"按原稿 bbox 调整该件：目标尺寸={bb[2]:.3f}×{bb[3]:.3f}（归一化），当前投影={pw:.3f}×{ph:.3f}",
            })
    metrics["part_center_err_mean"] = round(float(np.mean(center_errs)), 4) if center_errs else None
    metrics["part_size_err_max"] = round(float(np.max(size_errs)), 4) if size_errs else None

    # ---------------------------------------------------------- 3. 色彩对比
    de_list = []
    for pid in asset.order:
        part = asset.parts[pid]
        ref = part.source.get("color_hex") or None
        src = part.source
        if not ref:
            continue
        a = mu.rgb_to_lab(mu.hex_to_linear_rgb(ref)[None, :])
        b = mu.rgb_to_lab(mu.hex_to_linear_rgb(part.material.get("base_color", "#B4B4B4"))[None, :])
        de = float(mu.delta_e00(a, b)[0])
        de_list.append(de)
        if de > THRESHOLDS["color_delta_e_max"]:
            deficiencies.append({
                "code": "COLOR_DELTA_E_HIGH",
                "severity": "medium",
                "part_id": pid,
                "detail": f"{pid} {part.label}: ΔE00={de:.1f}",
                "fix": f"把材质基色改为原稿色 {ref}",
            })
    metrics["color_delta_e_mean"] = round(float(np.mean(de_list)), 2) if de_list else None
    metrics["color_delta_e_max"] = round(float(np.max(de_list)), 2) if de_list else None

    # ---------------------------------------------------------- 4. 几何与 UV
    tri_total = 0
    manifold_min = 1.0
    degenerate = 0
    uv_overlap_max = 0.0
    uv_cv_max = 0.0
    for pid in asset.order:
        part = asset.parts[pid]
        if part.mesh is None:
            continue
        st = part.mesh.stats()
        tri_total += st["triangles"]
        if "decal" not in part.tags:
            # 壳片是"同一张曲面裁下来的开口面片"，本来就是非闭合面，不参与流形门禁
            manifold_min = min(manifold_min, st["manifold_ratio"])
        degenerate += st["degenerate"]
        if st["triangles"] > 0:
            uv_overlap_max = max(uv_overlap_max, uv_overlap_ratio(part.mesh, 192))
            uv_cv_max = max(uv_cv_max, float(uv_quality(part.mesh).get("ratio_cv", 0.0)))
    metrics.update({
        "triangles": int(tri_total),
        "manifold_ratio_min": round(float(manifold_min), 4),
        "degenerate_faces": int(degenerate),
        "uv_overlap_max": round(float(uv_overlap_max), 4),
        "uv_ratio_cv_max": round(float(uv_cv_max), 4),
    })
    if manifold_min < THRESHOLDS["manifold_ratio"]:
        deficiencies.append({
            "code": "NON_MANIFOLD",
            "severity": "high",
            "detail": f"最低流形率={manifold_min:.3f}",
            "fix": "提高图元细分（res/segments）、避免零厚薄板；布尔结果请用 union 并重新 unwrap",
        })
    if degenerate:
        deficiencies.append({
            "code": "DEGENERATE_FACES",
            "severity": "medium",
            "detail": f"退化面 {degenerate} 个",
            "fix": "清理零面积三角形（weld 或提高最小尺寸）",
        })
    if uv_overlap_max > THRESHOLDS["uv_overlap"]:
        deficiencies.append({
            "code": "UV_OVERLAP",
            "severity": "high",
            "detail": f"UV 重叠率={uv_overlap_max:.3f}",
            "fix": "执行 unwrap --mode smart 重新分岛打包，必要时提高 --padding",
        })
    if tri_total > THRESHOLDS["max_triangles"]:
        deficiencies.append({
            "code": "OVER_BUDGET",
            "severity": "medium",
            "detail": f"三角面 {tri_total} 超出预算 {THRESHOLDS['max_triangles']}",
            "fix": "降低细分，或对 L3 用途 decimate --cell 做轻量化",
        })

    # 缺件检查
    ann = None
    for cand in (os.path.join(run_dir, "annotate", "annotations.enriched.json"),
                 os.path.join(run_dir, "annotations.json")):
        if os.path.exists(cand):
            with open(cand, "r", encoding="utf-8-sig") as f:
                ann = json.load(f)
            break
    if ann:
        expect = {p.get("id") for p in ann.get("parts", [])}
        got = set(asset.parts.keys())
        missing = sorted(expect - got)
        metrics["missing_parts"] = missing
        if missing:
            deficiencies.append({
                "code": "MISSING_PARTS",
                "severity": "high",
                "detail": f"缺少 {len(missing)} 个标注部位: {', '.join(missing[:8])}",
                "fix": "降低 --min-part-px 或在该部位补充图元定义后重跑 build",
            })

    # 可见性（补上部 skill 的"未展示区域"规则）
    no_vis = [p for p in asset.order
              if "base" not in asset.parts[p].tags and not asset.parts[p].source.get("visibility_declared", False)]
    if no_vis:
        metrics["visibility_missing"] = len(no_vis)
        deficiencies.append({
            "code": "VISIBILITY_UNMARKED",
            "severity": "low",
            "detail": f"{len(no_vis)} 个部位没有 visibility 标注，无法区分「图中可见 / 遮挡推断」",
            "fix": "在 annotations 中补 visibility（visible/partial/occluded）与 inference 来源，再重建资产",
        })

    # 上游数据一致性（geometry 与 annotations 是否同一坐标系）
    # 口径：两侧都用「按图像归一化的轴对齐 bbox」。geometry_bbox_norm 是旋转矩 (w,h)
    # 按 geometry 画布归一化，与 annotations 的图像归一化 bbox 不可直接比，故改用 bbox_norm。
    inconsistent = []
    for pid in asset.order:
        s = asset.parts[pid].source
        g = s.get("bbox_norm")
        a = s.get("annotation_bbox_norm")
        if not g or not a:
            continue
        if abs(g[0] - a[0]) > 0.08 or abs(g[1] - a[1]) > 0.08 or abs(g[2] - a[2]) > 0.5 or abs(g[3] - a[3]) > 0.5:
            inconsistent.append(pid)
    metrics["source_inconsistent_parts"] = len(inconsistent)
    if inconsistent:
        deficiencies.append({
            "code": "SOURCE_INCONSISTENT",
            "severity": "medium",
            "detail": f"{len(inconsistent)} 个部位的 geometry 与 annotations 坐标不一致: {', '.join(inconsistent[:6])}",
            "fix": "geometry_params.json 可能来自另一次线稿：用当前 01_original_subject.png 重跑 lineart 的 geometry.py，再重建 3D 资产",
        })

    # 插槽覆盖
    parented = [p for p in asset.order if asset.parts[p].parent]
    with_socket = [p for p in parented if asset.parts[p].sockets]
    cov = len(with_socket) / max(1, len(parented))
    metrics["socket_coverage"] = round(float(cov), 3)
    if parented and cov < THRESHOLDS["socket_coverage"]:
        deficiencies.append({
            "code": "SOCKET_MISSING",
            "severity": "medium",
            "detail": f"插槽覆盖={cov:.2f}",
            "fix": "执行 sockets 命令重建插槽，或检查父子关系是否完整",
        })

    # 贴图覆盖
    if texture_stats:
        covr = float(texture_stats.get("coverage_ratio", 0.0))
        metrics["texture_coverage"] = round(covr, 4)
        if covr < THRESHOLDS["texture_coverage"]:
            deficiencies.append({
                "code": "TEXTURE_COVERAGE_LOW",
                "severity": "high",
                "detail": f"UV 贴图覆盖率={covr:.2f}",
                "fix": "提高图集分辨率 --size，或降低 UV padding；确认 unwrap 已执行",
            })
        if bake_stats and bake_stats.get("hit_ratio", 1.0) < 0.9:
            deficiencies.append({
                "code": "BAKE_MISS",
                "severity": "medium",
                "detail": f"法线烘焙命中率={bake_stats.get('hit_ratio')}",
                "fix": "增大 --ray-dist（默认对角 6%）或确认高模与低模对齐",
            })

    severe = [d for d in deficiencies if d["severity"] == "high"]
    report = {
        "pass": len(severe) == 0,
        "thresholds": THRESHOLDS,
        "metrics": metrics,
        "deficiencies": deficiencies,
        "rework": _rework_plan(deficiencies),
        "checked_at": __import__("datetime").datetime.now().isoformat(timespec="seconds"),
    }
    if out_path:
        os.makedirs(os.path.dirname(os.path.abspath(out_path)) or ".", exist_ok=True)
        with open(out_path, "w", encoding="utf-8") as f:
            json.dump(report, f, ensure_ascii=False, indent=2)
    return report


def _rework_plan(deficiencies: list[dict]) -> list[str]:
    plan = []
    codes = {d["code"] for d in deficiencies}
    if "SILHOUETTE_IOU_LOW" in codes or "SILHOUETTE_OVERFLOW" in codes:
        plan.append("重建：python scripts/mf.py build --run <run> --fit mask（按原稿轮廓挤出，贴合斜置结构）")
    if "SILHOUETTE_MISS" in codes:
        plan.append("补件：build --min-part-px 4；仍缺则在上游 annotations 补该部位（含被遮挡件）")
    if "MASK_APPROXIMATE" in codes or "MASK_MISSING" in codes:
        plan.append("上游返工：lineart-output 重跑主体分割产出有效 02_mask.png（浅色主体需闭合轮廓/抠图），再重跑自检")
    if "PART_FRAME_MISMATCH" in codes:
        plan.append("按 deficiencies[].fix 里的目标尺寸修正 geometry 参数后重跑 build")
    if "COLOR_DELTA_E_HIGH" in codes:
        plan.append("用原稿 color_hex 覆盖材质基色后重跑 materialize")
    if "UV_OVERLAP" in codes:
        plan.append("python scripts/mf.py unwrap --asset <asset.json> --mode smart --padding 0.02")
    if "NON_MANIFOLD" in codes or "DEGENERATE_FACES" in codes:
        plan.append("提高图元细分并 weld：build --res-boost，再跑 inspect 复核")
    if "TEXTURE_COVERAGE_LOW" in codes or "BAKE_MISS" in codes:
        plan.append("python scripts/mf.py bake --size 1024 --ray-dist <更大值>")
    if "MISSING_PARTS" in codes:
        plan.append("build --min-part-px 4 补齐小件")
    if "VISIBILITY_UNMARKED" in codes:
        plan.append("在上游 annotations 补 visibility/inference 字段（见 lineart-output 的 occluded 规范）")
    if not plan:
        plan.append("无需返工")
    return plan