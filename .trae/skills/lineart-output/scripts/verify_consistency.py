"""步骤 9：一致性校验（边缘召回 / 墨线密度 / 掩码外残留 / 标注后线稿可见性 / 标签碰撞）。"""

from __future__ import annotations

import argparse
import os

import cv2
import numpy as np

from lib_common import imread, load_json, save_json

TH = {
    "edge_recall": 0.90,
    "density_min": 0.02,
    "density_max": 0.35,
    "outside_residue": 0.02,
    "visibility": 0.90,
    "abstract_density_min": 0.003,
    "abstract_density_max": 0.15,
}


def subject_mask(original: np.ndarray) -> np.ndarray:
    gray = cv2.cvtColor(original, cv2.COLOR_BGR2GRAY)
    hsv = cv2.cvtColor(original, cv2.COLOR_BGR2HSV)
    mask = ((gray < 248) | (hsv[:, :, 1] > 25)).astype(np.uint8) * 255
    mask = cv2.morphologyEx(mask, cv2.MORPH_CLOSE, np.ones((9, 9), np.uint8))
    return mask


def edge_recall(original: np.ndarray, ink: np.ndarray) -> float:
    gray = cv2.cvtColor(original, cv2.COLOR_BGR2GRAY)
    edges = cv2.Canny(gray, 60, 170)
    if edges.sum() == 0:
        return 1.0
    inv = np.where(ink > 0, 0, 255).astype(np.uint8)
    dist = cv2.distanceTransform(inv, cv2.DIST_L2, 3)
    ys, xs = np.nonzero(edges)
    return float(np.mean(dist[ys, xs] <= 2.0))


def visibility(ink: np.ndarray, report: dict | None) -> tuple[float, int]:
    if not report or not report.get("label_boxes"):
        return 1.0, 0
    ox, oy = report.get("image_origin", [0, 0])
    s = max(1, int(report.get("scale", 1)))
    covered = np.zeros_like(ink)
    h, w = ink.shape[:2]
    for x0, y0, x1, y1 in report["label_boxes"]:
        X0 = int(max(0, (x0 - ox) / s))
        Y0 = int(max(0, (y0 - oy) / s))
        X1 = int(min(w, (x1 - ox) / s))
        Y1 = int(min(h, (y1 - oy) / s))
        if X1 > X0 and Y1 > Y0:
            covered[Y0:Y1, X0:X1] = 255
    ink_px = int((ink > 0).sum())
    if ink_px == 0:
        return 1.0, 0
    hit = int(((ink > 0) & (covered > 0)).sum())
    return float(1.0 - hit / ink_px), hit


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--original", required=True)
    ap.add_argument("--lineart", required=True)
    ap.add_argument("--abstract", default=None, help="02c_lineart_abstract.png（结构线稿）")
    ap.add_argument("--abstract-report", default=None, help="abstract_report.json")
    ap.add_argument("--annotated", default=None)
    ap.add_argument("--annotations", default=None)
    ap.add_argument("--report", default=None, help="annotate_report.json")
    ap.add_argument("--mask", default=None, help="可选：主体掩码，优先于自动阈值")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    original = imread(args.original)
    lineart = imread(args.lineart)
    if lineart.shape[:2] != original.shape[:2]:
        lineart = cv2.resize(lineart, (original.shape[1], original.shape[0]), interpolation=cv2.INTER_NEAREST)
    gray_ink = cv2.cvtColor(lineart, cv2.COLOR_BGR2GRAY)
    ink = (gray_ink < 128).astype(np.uint8) * 255

    mask = imread(args.mask, cv2.IMREAD_GRAYSCALE) if args.mask else subject_mask(original)
    if mask.shape[:2] != ink.shape[:2]:
        mask = cv2.resize(mask, (ink.shape[1], ink.shape[0]), interpolation=cv2.INTER_NEAREST)

    recall = edge_recall(original, ink)
    mask_dil = cv2.dilate(mask, np.ones((9, 9), np.uint8))
    ink_px = max(1, int((ink > 0).sum()))
    subject_px = max(1, int((mask > 0).sum()))
    density = float(ink_px / subject_px)
    residue = float(((ink > 0) & (mask_dil == 0)).sum() / ink_px)

    report = load_json(args.report) if args.report and os.path.exists(args.report) else None
    vis, covered_px = visibility(ink, report)
    collisions = int(report.get("collisions", 0)) if report else 0
    current_scale = int(report.get("scale", 1)) if report else 1

    checks = {
        "edge_recall": {"value": round(recall, 4), "threshold": TH["edge_recall"], "pass": recall >= TH["edge_recall"]},
        "ink_density": {"value": round(density, 4),
                        "threshold": [TH["density_min"], TH["density_max"]],
                        "pass": TH["density_min"] <= density <= TH["density_max"]},
        "outside_residue": {"value": round(residue, 4), "threshold": TH["outside_residue"],
                            "pass": residue <= TH["outside_residue"]},
        "label_visibility": {"value": round(vis, 4), "threshold": TH["visibility"], "pass": vis >= TH["visibility"]},
        "label_collision": {"value": collisions, "threshold": 0, "pass": collisions == 0},
    }

    # 结构线稿：密度更低但必须仍落在细节线稿上（不能自己长线）
    if args.abstract and os.path.exists(args.abstract):
        ab = imread(args.abstract, cv2.IMREAD_GRAYSCALE)
        if ab.shape[:2] != ink.shape[:2]:
            ab = cv2.resize(ab, (ink.shape[1], ink.shape[0]), interpolation=cv2.INTER_NEAREST)
        ab_ink = (ab < 128).astype(np.uint8) * 255
        ab_px = max(1, int((ab_ink > 0).sum()))
        ab_density = float(ab_px / subject_px)
        dist_to_detail = cv2.distanceTransform(np.where(ink > 0, 0, 255).astype(np.uint8), cv2.DIST_L2, 3)
        ys, xs = np.nonzero(ab_ink)
        anchor = float(np.mean(dist_to_detail[ys, xs] <= 2.0)) if len(xs) else 1.0
        ab_report = load_json(args.abstract_report) if args.abstract_report and os.path.exists(args.abstract_report) else {}
        checks["abstract_density"] = {"value": round(ab_density, 4),
                                     "threshold": [TH["abstract_density_min"], TH["abstract_density_max"]],
                                     "pass": TH["abstract_density_min"] <= ab_density <= TH["abstract_density_max"]}
        checks["abstract_anchor"] = {"value": round(anchor, 4), "threshold": 0.98, "pass": anchor >= 0.98}
        checks["abstract_gate"] = {"value": bool(ab_report.get("pass")), "threshold": True,
                                   "pass": bool(ab_report.get("pass"))}
    passed = all(c["pass"] for c in checks.values())

    suggestions = []
    if not checks["edge_recall"]["pass"]:
        suggestions.append("边缘召回不足：提高 --detail（high）、降低 Canny 低阈值或换更清晰的源帧")
    if not checks["ink_density"]["pass"]:
        if density < TH["density_min"]:
            suggestions.append("墨线过少：降低 XDoG eps / 增加尺度层数")
        else:
            suggestions.append("墨线过多（疑似阴影残留）：提高 eps、加强主体隔离或去掉阴影")
    if not checks["outside_residue"]["pass"]:
        suggestions.append("掩码外残留：收紧 --subject 框或加大背景抑制")
    if not checks["label_visibility"]["pass"]:
        suggestions.append(f"标注遮挡线稿 {covered_px} 像素：把标签移到主体外围、减小字号或减少同级标签")
    if collisions:
        suggestions.append("存在标签碰撞：减少同级标签或调整部位 bbox")

    out = {
        "pass": passed,
        "checks": checks,
        "metrics": {"ink_pixels": ink_px, "subject_pixels": subject_px,
                    "annotated_scale": current_scale, "covered_ink_pixels": covered_px},
        "suggestions": suggestions,
    }
    save_json(args.out, out)
    print(f"[{'PASS' if passed else 'FAIL'}] 一致性校验")
    for k, v in checks.items():
        print(f"  - {k}: {v['value']} (阈值 {v['threshold']}) {'OK' if v['pass'] else 'FAIL'}")
    for s in suggestions:
        print(f"  * {s}")


if __name__ == "__main__":
    main()