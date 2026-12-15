"""步骤 2：输入与选帧（图片直通 / 视频切镜 + 等间隔 + 清晰度去重）。"""

from __future__ import annotations

import argparse
import os
import shutil

import cv2
import numpy as np
from PIL import Image, ImageDraw

from lib_common import ensure_dir, get_font, imread, imwrite, save_json, text_size


def frame_metrics(frame: np.ndarray, prev_hist=None):
    gray = cv2.cvtColor(frame, cv2.COLOR_BGR2GRAY)
    sharp = float(cv2.Laplacian(gray, cv2.CV_64F).var())
    edges = cv2.Canny(gray, 60, 160).astype(np.float32) / 255.0
    h, w = gray.shape
    yy, xx = np.mgrid[0:h, 0:w]
    cx, cy = w / 2.0, h / 2.0
    sigma = max(w, h) * 0.45
    weight = np.exp(-(((xx - cx) ** 2 + (yy - cy) ** 2) / (2 * sigma ** 2)))
    if edges.sum() > 0:
        salience = 0.5 * float((edges * weight).sum() / edges.sum()) + 0.5 * float(weight[edges > 0].mean())
    else:
        salience = 0.0

    hsv = cv2.cvtColor(frame, cv2.COLOR_BGR2HSV)
    hist = cv2.calcHist([hsv], [0, 1], None, [32, 32], [0, 180, 0, 256])
    cv2.normalize(hist, hist)
    cut = 0.0
    if prev_hist is not None:
        cut = 1.0 - float(cv2.compareHist(prev_hist, hist, cv2.HISTCMP_CORREL))
    return {"sharpness": sharp, "salience": salience, "scene_cut": cut, "hist": hist}


def normalize(values: list[float]) -> list[float]:
    if not values:
        return []
    lo, hi = min(values), max(values)
    if hi - lo < 1e-9:
        return [1.0 for _ in values]
    return [(v - lo) / (hi - lo) for v in values]


def contact_sheet(items: list[tuple[str, str]], path: str, cols: int = 4, thumb_w: int = 380) -> None:
    if not items:
        return
    font = get_font(20)
    pad, label_h = 12, 34
    thumbs = []
    for img_path, caption in items:
        img = imread(img_path)
        h, w = img.shape[:2]
        scale = thumb_w / w
        thumb = cv2.resize(img, (thumb_w, max(1, int(h * scale))), interpolation=cv2.INTER_AREA)
        thumbs.append((thumb, caption))
    cell_h = max(t.shape[0] for t, _ in thumbs) + label_h + pad
    rows = (len(thumbs) + cols - 1) // cols
    sheet = Image.new("RGB", (cols * (thumb_w + pad) + pad, rows * cell_h + pad), (245, 246, 248))
    draw = ImageDraw.Draw(sheet)
    for idx, (thumb, caption) in enumerate(thumbs):
        r, c = divmod(idx, cols)
        x = pad + c * (thumb_w + pad)
        y = pad + r * cell_h
        sheet.paste(Image.fromarray(cv2.cvtColor(thumb, cv2.COLOR_BGR2RGB)), (x, y))
        draw.text((x, y + thumb.shape[0] + 6), caption, font=font, fill=(40, 40, 46))
    sheet.save(path)


def pick_diverse(cands: list[dict], max_frames: int) -> list[dict]:
    """按得分降序，剔除时间过近 / 直方图几乎相同的帧。"""
    picked = []
    for cand in sorted(cands, key=lambda x: x["score"], reverse=True):
        dup = False
        for p in picked:
            if abs(cand["time"] - p["time"]) < 0.6:
                dup = True
                break
            if cand.get("hist") is not None and p.get("hist") is not None:
                corr = float(cv2.compareHist(cand["hist"], p["hist"], cv2.HISTCMP_CORREL))
                if corr > 0.985:
                    dup = True
                    break
        if not dup:
            picked.append(cand)
        if len(picked) >= max_frames:
            break
    return sorted(picked, key=lambda x: x["time"])


def read_video_candidates(path: str, mode: str, interval_sec: float, max_scan: int = 1500):
    cap = cv2.VideoCapture(path)
    if not cap.isOpened():
        raise SystemExit(f"无法打开视频: {path}")
    fps = cap.get(cv2.CAP_PROP_FPS) or 25.0
    total = int(cap.get(cv2.CAP_PROP_FRAME_COUNT) or 0)
    step = max(1, int(round(fps * interval_sec)))
    if total and total / step > max_scan:
        step = max(step, total // max_scan)

    cands, prev_hist = [], None
    idx = 0
    while True:
        ok, frame = cap.read()
        if not ok:
            break
        if idx % step == 0:
            m = frame_metrics(frame, prev_hist)
            prev_hist = m.pop("hist", None)
            score = m["sharpness"]
            cands.append({
                "index": idx,
                "time": round(idx / fps, 3),
                "frame": frame,
                "sharpness": round(m["sharpness"], 2),
                "salience": round(m["salience"], 4),
                "scene_cut": round(m["scene_cut"], 4),
                "score": score,
                "hist": prev_hist,
            })
        idx += 1
    cap.release()

    if not cands:
        raise SystemExit("视频未解出任何帧")

    sharp_n = normalize([c["sharpness"] for c in cands])
    sal_n = normalize([c["salience"] for c in cands])
    for c, s1, s2 in zip(cands, sharp_n, sal_n):
        cut_bonus = 0.15 if (mode in ("hybrid", "scene") and c["scene_cut"] > 0.35) else 0.0
        c["score"] = round(0.55 * s1 + 0.30 * s2 + cut_bonus, 4)
    return cands, fps


def handle_video(args) -> dict:
    out = args.out
    cands, fps = read_video_candidates(args.input, args.mode, args.interval)
    if args.mode == "scene":
        cuts = [c for c in cands if c["scene_cut"] > 0.35]
        pool = cuts or cands
    else:
        pool = cands

    picked = pick_diverse(pool, args.max_frames)
    ensure_dir(out)
    items, records = [], []
    for i, c in enumerate(picked):
        name = f"f_{c['index']:06d}.png"
        p = os.path.join(out, name)
        imwrite(p, c["frame"])
        note = "切镜点" if c["scene_cut"] > 0.35 else "候选帧"
        items.append((p, f"#{i + 1} {c['time']:.2f}s score={c['score']:.2f}"))
        records.append({
            "path": name,
            "time": c["time"],
            "sharpness": c["sharpness"],
            "salience": c["salience"],
            "scene_cut": c["scene_cut"],
            "score": c["score"],
            "note": note,
        })

    contact_sheet(items, os.path.join(out, "contact_sheet.png"))
    best = max(records, key=lambda r: r["score"]) if records else None
    selection = {
        "input": os.path.abspath(args.input),
        "mode": args.mode,
        "query": args.query,
        "fps": round(float(fps), 3),
        "candidates": records,
        "selected": best["path"] if best else None,
        "reason": "候选帧中清晰度/显著度综合得分最高" if best else "无候选",
        "agent_action": "请用多模态确认 selected 是否完整展示文字描述主体；不符则改选并写明理由",
    }
    save_json(os.path.join(out, "selection.json"), selection)

    selected_path = os.path.join(out, "00_selected_frame.jpg")
    if best:
        shutil.copyfile(os.path.join(out, best["path"]), selected_path)
        if os.path.basename(os.path.normpath(out)) == "frames":
            shutil.copyfile(selected_path, os.path.join(os.path.dirname(os.path.normpath(out)), "00_selected_frame.jpg"))
    return {"selection": selection, "selected": selected_path}


def handle_image(args) -> dict:
    out = args.out
    ensure_dir(out)
    img = imread(args.input)
    selected_path = os.path.join(out, "00_selected_frame.jpg")
    imwrite(selected_path, img)
    record = {
        "path": os.path.basename(selected_path),
        "time": 0,
        "sharpness": round(float(cv2.Laplacian(cv2.cvtColor(img, cv2.COLOR_BGR2GRAY), cv2.CV_64F).var()), 2),
        "salience": 1.0,
        "score": 1.0,
        "note": "单图输入，直接作为首帧",
    }
    selection = {
        "input": os.path.abspath(args.input),
        "mode": "image",
        "query": args.query,
        "candidates": [record],
        "selected": record["path"],
        "reason": "输入为单张图片，无需抽帧",
    }
    save_json(os.path.join(out, "selection.json"), selection)
    return {"selection": selection, "selected": selected_path}


def handle_dir(args) -> dict:
    out = args.out
    ensure_dir(out)
    exts = (".jpg", ".jpeg", ".png", ".webp", ".bmp")
    files = [os.path.join(args.input, f) for f in sorted(os.listdir(args.input))
             if f.lower().endswith(exts)]
    if not files:
        raise SystemExit(f"目录内没有图片: {args.input}")
    cands = []
    for i, f in enumerate(files):
        img = imread(f)
        m = frame_metrics(img)
        m.pop("hist", None)
        cands.append({"index": i, "path": f, "img": img, "time": i, **m, "score": m["sharpness"]})

    sharp_n = normalize([c["sharpness"] for c in cands])
    sal_n = normalize([c["salience"] for c in cands])
    for c, s1, s2 in zip(cands, sharp_n, sal_n):
        c["score"] = 0.6 * s1 + 0.4 * s2

    picked = pick_diverse(cands, args.max_frames)
    records, items = [], []
    for i, c in enumerate(picked):
        name = f"f_{i:03d}{os.path.splitext(c['path'])[1]}"
        p = os.path.join(out, name)
        shutil.copyfile(c["path"], p)
        items.append((p, f"#{i + 1} {os.path.basename(c['path'])}"))
        records.append({"path": name, "time": c["time"], "sharpness": round(c["sharpness"], 2),
                        "salience": round(c["salience"], 4), "score": round(c["score"], 4), "note": "图集候选"})

    contact_sheet(items, os.path.join(out, "contact_sheet.png"))
    best = max(records, key=lambda r: r["score"])
    selection = {
        "input": os.path.abspath(args.input),
        "mode": "dir",
        "query": args.query,
        "candidates": records,
        "selected": best["path"],
        "reason": "图集中清晰度/显著度综合得分最高",
    }
    save_json(os.path.join(out, "selection.json"), selection)
    selected_path = os.path.join(out, "00_selected_frame.jpg")
    shutil.copyfile(os.path.join(out, best["path"]), selected_path)
    return {"selection": selection, "selected": selected_path}


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--input", required=True, help="视频 / 图片 / 图片目录")
    ap.add_argument("--out", required=True)
    ap.add_argument("--query", default="", help="文字描述的主体，用于记录与人工确认")
    ap.add_argument("--mode", choices=["hybrid", "scene", "uniform"], default="hybrid")
    ap.add_argument("--interval", type=float, default=0.8, help="等间隔抽样秒数")
    ap.add_argument("--max-frames", type=int, default=12)
    args = ap.parse_args()

    lower = args.input.lower()
    if os.path.isdir(args.input):
        result = handle_dir(args)
    elif lower.endswith((".mp4", ".mov", ".avi", ".mkv", ".webm", ".m4v")):
        result = handle_video(args)
    else:
        result = handle_image(args)

    sel = result["selection"]
    out_norm = os.path.normpath(args.out)
    if os.path.basename(out_norm) == "frames" and result.get("selected") and os.path.exists(result["selected"]):
        shutil.copyfile(result["selected"], os.path.join(os.path.dirname(out_norm), "00_selected_frame.jpg"))
    print(f"[OK] 选帧完成: {sel['selected']}  (候选 {len(sel['candidates'])} 个)")
    print(f"[NEXT] 用多模态确认后，将最终帧放到 runs/<name>/00_selected_frame.jpg 再跑 lineart.py")


if __name__ == "__main__":
    main()