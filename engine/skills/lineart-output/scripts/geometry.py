"""步骤 6：几何拆解（逐部位拟合可重复构建的几何基元）。"""

from __future__ import annotations

import argparse
import math
import os

import cv2
import numpy as np
from PIL import Image, ImageDraw

from lib_common import (
    ensure_dir, get_font, imread, imwrite, largest_contour, load_json, part_contour,
    part_mask, save_json, slugify, text_size,
)

COLOR = (72, 45, 220)  # BGR 近似 #DC2D48 → 渲染为强调色


def fit_geometry(part: dict, contour: np.ndarray, w: int, h: int) -> dict:
    area = float(cv2.contourArea(contour))
    peri = float(cv2.arcLength(contour, True))
    circularity = 4 * math.pi * area / (peri * peri) if peri > 1e-6 else 0.0
    (cx, cy), radius = cv2.minEnclosingCircle(contour)
    ellipse = cv2.fitEllipse(contour) if len(contour) >= 5 else None
    rect = cv2.minAreaRect(contour)
    approx = cv2.approxPolyDP(contour, 0.02 * peri, True)
    ys, xs = np.nonzero(part_mask(part, w, h))
    pts = np.column_stack([xs, ys]).astype(np.float32)
    pca_angle, aspect = 0.0, 1.0
    if len(pts) >= 10:
        mean, eigvec = cv2.PCACompute(pts, mean=None, maxComponents=2)
        pca_angle = math.degrees(math.atan2(float(eigvec[0, 1]), float(eigvec[0, 0]))) % 180
        vals = cv2.PCAComputeVar(pts, mean) if hasattr(cv2, "PCAComputeVar") else None
        if vals is not None:
            v = vals.reshape(-1)
            aspect = float(math.sqrt(max(v[0], 1e-6) / max(v[-1], 1e-6)))

    primitive = part.get("geometry_primitive")
    forced = primitive in ("circle", "ellipse")
    if forced:
        # 显式圆/椭圆口径：用最小面积矩形定长短轴（比 fitEllipse 稳，短边不会被拉成 44 px）。
        rw, rh = rect[1]
        if primitive == "circle" and min(rw, rh) > 0 and max(rw, rh) / max(min(rw, rh), 1e-6) <= 1.12:
            d = (float(rw) + float(rh)) / 2.0
            return {
                "id": part["id"], "label": part.get("label", ""),
                "level": part.get("level", 1), "primitive": "circle",
                "center": [round(float(rect[0][0]), 1), round(float(rect[0][1]), 1)],
                "area": round(area, 1), "circularity": round(circularity, 3),
                "pca_angle": round(pca_angle, 1), "aspect": round(aspect, 3),
                "size": [round(d, 1), round(d, 1)], "angle": 0.0,
            }
        primitive = "ellipse"
    if not primitive:
        if circularity > 0.82:
            primitive = "circle"
        elif ellipse and min(ellipse[1]) / max(ellipse[1]) > 0.35:
            primitive = "ellipse"
        elif float(cv2.contourArea(cv2.boxPoints(rect))) > 0 and area / max(1.0, cv2.contourArea(cv2.boxPoints(rect))) > 0.86:
            primitive = "box"
        else:
            primitive = "polygon"

    data = {
        "id": part["id"],
        "label": part.get("label", ""),
        "level": part.get("level", 1),
        "primitive": primitive,
        "center": [round(float(cx), 1), round(float(cy), 1)],
        "area": round(area, 1),
        "circularity": round(circularity, 3),
        "pca_angle": round(pca_angle, 1),
        "aspect": round(aspect, 3),
    }
    if primitive in ("circle", "ellipse") and (forced or ellipse):
        if forced:
            (rx, ry), (rw, rh), rang = rect
            data["size"] = [round(float(rw), 1), round(float(rh), 1)]
            data["angle"] = round(float(rang), 1)
            data["center"] = [round(float(rx), 1), round(float(ry), 1)]
        else:
            (ex, ey), (ma, mi), ang = ellipse
            data["size"] = [round(float(ma), 1), round(float(mi), 1)]
            data["angle"] = round(float(ang), 1)
            data["center"] = [round(float(ex), 1), round(float(ey), 1)]
    elif primitive == "box":
        (rx, ry), (rw, rh), rang = rect
        data["size"] = [round(float(rw), 1), round(float(rh), 1)]
        data["angle"] = round(float(rang), 1)
        data["center"] = [round(float(rx), 1), round(float(ry), 1)]
    elif primitive == "polygon":
        data["vertices"] = [[int(x), int(y)] for x, y in approx.reshape(-1, 2).tolist()]
    else:
        data["radius"] = round(float(radius), 1)
    return data


def draw_single(lineart: np.ndarray, contour: np.ndarray, geo: dict, bbox, scale: int = 2) -> np.ndarray:
    x0, y0, x1, y1 = bbox
    pad = int(max(x1 - x0, y1 - y0) * 0.12) + 4
    h, w = lineart.shape[:2]
    X0, Y0 = max(0, x0 - pad), max(0, y0 - pad)
    X1, Y1 = min(w, x1 + pad), min(h, y1 + pad)
    crop = lineart[Y0:Y1, X0:X1]
    crop = cv2.resize(crop, ((X1 - X0) * scale, (Y1 - Y0) * scale), interpolation=cv2.INTER_CUBIC)
    off = np.array([[-X0], [-Y0]], dtype=np.float32)
    cv2.drawContours(crop, [((contour.astype(np.float32) + off.T) * scale).astype(np.int32)], -1,
                     (150, 150, 150), 1)
    prim = geo["primitive"]
    if prim in ("circle", "ellipse") and "size" in geo:
        cx, cy = geo["center"]
        ma, mi = geo["size"]
        ang = geo.get("angle", 0)
        cv2.ellipse(crop, (int((cx - X0) * scale), int((cy - Y0) * scale)),
                    (int(ma / 2 * scale), int(mi / 2 * scale)), ang, 0, 360, COLOR, 2)
    elif prim == "box" and "size" in geo:
        (cx, cy), (rw, rh), ang = cv2.minAreaRect(contour)
        pts = cv2.boxPoints(((cx, cy), (rw, rh), ang))
        pts = ((pts - np.array([X0, Y0])) * scale).astype(np.int32)
        cv2.polylines(crop, [pts], True, COLOR, 2)
    elif prim == "polygon" and geo.get("vertices"):
        pts = (np.array(geo["vertices"], np.float32) - np.array([X0, Y0])) * scale
        cv2.polylines(crop, [pts.astype(np.int32)], True, COLOR, 2)
    else:
        cx, cy = geo["center"]
        r = int(geo.get("radius", 1) * scale)
        cv2.circle(crop, (int((cx - X0) * scale), int((cy - Y0) * scale)), r, COLOR, 2)
    return crop


def build_sheet(items: list[tuple[str, str]], path: str, cols: int = 4, thumb_w: int = 340) -> None:
    if not items:
        return
    font = get_font(19)
    thumbs = []
    for p, caption in items:
        img = imread(p)
        hh, ww = img.shape[:2]
        s = thumb_w / ww
        thumb = cv2.resize(img, (thumb_w, max(1, int(hh * s))), interpolation=cv2.INTER_AREA)
        thumbs.append((thumb, caption))
    cell_h = max(t[0].shape[0] for t in thumbs) + 44
    rows = (len(thumbs) + cols - 1) // cols
    sheet = Image.new("RGB", (cols * (thumb_w + 16) + 16, rows * cell_h + 16), (250, 251, 253))
    draw = ImageDraw.Draw(sheet)
    for i, (thumb, cap) in enumerate(thumbs):
        r, c = divmod(i, cols)
        x, y = 16 + c * (thumb_w + 16), 16 + r * cell_h
        pil = Image.fromarray(cv2.cvtColor(thumb, cv2.COLOR_BGR2RGB))
        sheet.paste(pil, (x, y))
        draw.text((x, y + thumb.shape[0] + 8), cap, font=font, fill=(40, 44, 54))
    sheet.save(path)


def draw_overlay(lineart: np.ndarray, geos: list[dict]) -> np.ndarray:
    canvas = cv2.addWeighted(lineart, 0.55, np.full_like(lineart, 255), 0.45, 0)
    for geo in geos:
        prim = geo["primitive"]
        if prim in ("circle", "ellipse") and "size" in geo:
            cx, cy = geo["center"]
            ma, mi = geo["size"]
            cv2.ellipse(canvas, (int(cx), int(cy)), (max(1, int(ma / 2)), max(1, int(mi / 2))),
                        geo.get("angle", 0), 0, 360, COLOR, 2)
        elif prim == "box" and "size" in geo:
            cx, cy = geo["center"]
            rw, rh = geo["size"]
            pts = cv2.boxPoints(((cx, cy), (rw, rh), geo.get("angle", 0)))
            cv2.polylines(canvas, [pts.astype(np.int32)], True, COLOR, 2)
        elif prim == "polygon" and geo.get("vertices"):
            cv2.polylines(canvas, [np.array(geo["vertices"], np.int32)], True, COLOR, 2)
        else:
            cv2.circle(canvas, (int(geo["center"][0]), int(geo["center"][1])),
                       max(1, int(geo.get("radius", 1))), COLOR, 2)
        cv2.putText(canvas, geo["id"], (int(geo["center"][0]) + 4, int(geo["center"][1]) - 4),
                    cv2.FONT_HERSHEY_SIMPLEX, 0.55, COLOR, 1, cv2.LINE_AA)
    return canvas


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--lineart", required=True)
    ap.add_argument("--annotations", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--scale", type=int, default=2)
    ap.add_argument("--fit-lineart", default="",
                    help="L3 显式基元用的稠密线稿（默认取 --lineart 同目录的 02_lineart.png）")
    args = ap.parse_args()

    out_dir = ensure_dir(os.path.join(args.out, "geometry"))
    lineart = imread(args.lineart)
    h, w = lineart.shape[:2]
    data = load_json(args.annotations)
    parts = data.get("parts", [])
    if not parts:
        raise SystemExit("annotations.json 里没有 parts")

    geos, items, skipped = [], [], []
    gray = cv2.cvtColor(lineart, cv2.COLOR_BGR2GRAY)
    ink = (gray < 128).astype(np.uint8) * 255

    # L3 显式基元改在稠密线稿上取轮廓：02c 抽象线稿笔画稀疏，框内常只剩一条边线，
    # 会把「电池仓长方体」拟成 49.9×13.5 的细条，导致 G4 包围盒对不上。
    fit_path = args.fit_lineart
    if not fit_path:
        cand = os.path.join(os.path.dirname(os.path.abspath(args.lineart)), "02_lineart.png")
        fit_path = cand if os.path.exists(cand) else ""
    ink_fit = ink
    if fit_path:
        fit_img = imread(fit_path)
        if fit_img.shape[:2] != (h, w):
            fit_img = cv2.resize(fit_img, (w, h), interpolation=cv2.INTER_AREA)
        ink_fit = (cv2.cvtColor(fit_img, cv2.COLOR_BGR2GRAY) < 128).astype(np.uint8) * 255

    for p in parts:
        mask = part_mask(p, w, h)
        contour = part_contour(p, w, h)
        if contour is None or cv2.contourArea(contour) < 16:
            skipped.append(p.get("id"))
            continue
        if p.get("geometry_primitive"):
            inner = cv2.bitwise_and(ink_fit, mask)
            inner = cv2.morphologyEx(inner, cv2.MORPH_CLOSE, np.ones((3, 3), np.uint8))
            c2 = largest_contour(inner)
            if c2 is not None and cv2.contourArea(c2) >= 16:
                contour = c2
        geo = fit_geometry(p, contour, w, h)
        geos.append(geo)
        ys, xs = np.nonzero(part_mask(p, w, h))
        bbox = (int(xs.min()), int(ys.min()), int(xs.max()), int(ys.max()))
        img = draw_single(lineart, contour, geo, bbox, scale=args.scale)
        name = f"{slugify(geo['id'])}_{slugify(geo['label'])}.png"
        imwrite(os.path.join(out_dir, name), img)
        items.append((os.path.join(out_dir, name), f"{geo['id']} {geo['label']} · {geo['primitive']}"))

    params = {
        "image": os.path.abspath(args.lineart),
        "size": [int(w), int(h)],
        "primitive_legend": {
            "circle": "圆", "ellipse": "椭圆", "box": "旋转矩形",
            "polygon": "多边形", "circle_fallback": "最小外接圆",
        },
        "parts": geos,
        "skipped": skipped,
        "note": "L3 部位应能按 center/size/angle 重复构建；同一部位多个基元请拆成多个条目",
    }
    save_json(os.path.join(args.out, "geometry_params.json"), params)
    build_sheet(items, os.path.join(args.out, "geometry_sheet.png"))
    imwrite(os.path.join(args.out, "geometry_overlay.png"), draw_overlay(lineart, geos))

    print(f"[OK] 几何拆解: {len(geos)} 个部位，跳过 {len(skipped)} 个")
    print(f"[OUT] {os.path.join(args.out, 'geometry_sheet.png')}")
    print(f"[OUT] {os.path.join(args.out, 'geometry_overlay.png')}")


if __name__ == "__main__":
    main()