"""证据采集：视频抽帧 / 图片归档 / 文字切块，产出 evidence.json。

视频解码后端优先级：系统 ffmpeg → imageio-ffmpeg → OpenCV。
三种都没有时只对图片/文字可用（与 env_check 的 blocking 判定一致）。
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import re
import shutil
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import ensure_dir, now_iso, save_json, sha256_file, utf8_stdout

VIDEO_EXT = {".mp4", ".mov", ".avi", ".mkv", ".webm", ".m4v", ".flv"}
IMAGE_EXT = {".jpg", ".jpeg", ".png", ".webp", ".bmp", ".tif", ".tiff"}


# --------------------------------------------------------------------- 工具


def find_ffmpeg() -> str | None:
    exe = shutil.which("ffmpeg")
    if exe:
        return exe
    try:
        import imageio_ffmpeg  # type: ignore

        path = imageio_ffmpeg.get_ffmpeg_exe()
        return path if path and os.path.exists(path) else None
    except Exception:
        return None


def has_cv2() -> bool:
    try:
        import cv2  # noqa: F401

        return True
    except Exception:
        return False


def image_info(path: str) -> dict:
    try:
        from PIL import Image

        with Image.open(path) as im:
            return {"width": im.size[0], "height": im.size[1]}
    except Exception:
        return {"width": None, "height": None}


def phash(path: str) -> str | None:
    """64 位感知哈希；没有 Pillow 时返回 None（退化为 sha256 去重）。"""
    try:
        from PIL import Image

        resample = getattr(getattr(Image, "Resampling", Image), "LANCZOS")
        with Image.open(path) as im:
            small = im.convert("L").resize((8, 8), resample)
            getter = getattr(small, "get_flattened_data", None)
            px = list(getter() if getter else small.getdata())
        avg = sum(px) / len(px)
        bits = "".join("1" if v >= avg else "0" for v in px)
        return f"{int(bits, 2):016x}"
    except Exception:
        return None


def hamming(a: str, b: str) -> int:
    return bin(int(a, 16) ^ int(b, 16)).count("1")


# --------------------------------------------------------------------- 抽帧


def _ffmpeg_frames(ffmpeg: str, src: str, tmp: str, mode: str, interval: float):
    pattern = os.path.join(tmp, "%05d.jpg")
    if mode == "scene":
        cmd = [ffmpeg, "-hide_banner", "-i", src, "-vf", "select='gt(scene,0.3)',showinfo",
               "-vsync", "vfr", "-q:v", "3", pattern]
    else:
        cmd = [ffmpeg, "-hide_banner", "-i", src, "-vf", f"fps=1/{interval}", "-q:v", "3", pattern]
    proc = subprocess.run(cmd, capture_output=True, text=True, errors="ignore")
    if proc.returncode != 0 and not glob.glob(os.path.join(tmp, "*.jpg")):
        tail = "\n".join((proc.stderr or "").strip().splitlines()[-4:])
        raise RuntimeError(f"ffmpeg 抽帧失败：{tail}")
    times = [float(x) for x in re.findall(r"pts_time:([0-9.]+)", proc.stderr or "")]
    files = sorted(glob.glob(os.path.join(tmp, "*.jpg")))
    result = []
    for i, path in enumerate(files):
        t = times[i] if i < len(times) else (i * interval if mode != "scene" else None)
        result.append((path, t))
    return result


def _cv2_frames(src: str, tmp: str, interval: float):
    import cv2  # type: ignore

    cap = cv2.VideoCapture(src)
    fps = cap.get(cv2.CAP_PROP_FPS) or 25.0
    step = max(1, int(round(fps * interval)))
    result, idx, saved = [], 0, 0
    while True:
        ok, frame = cap.read()
        if not ok:
            break
        if idx % step == 0:
            saved += 1
            path = os.path.join(tmp, f"{saved:05d}.jpg")
            cv2.imwrite(path, frame)
            result.append((path, idx / fps))
        idx += 1
    cap.release()
    return result


def fmt_time(seconds: float | None) -> str | None:
    if seconds is None:
        return None
    seconds = max(0.0, float(seconds))
    h, rem = divmod(seconds, 3600)
    m, s = divmod(rem, 60)
    return f"{int(h):02d}:{int(m):02d}:{s:06.3f}"


def select_even(items: list, limit: int) -> list:
    if len(items) <= limit:
        return items
    if limit <= 1:
        return items[:limit]
    step = (len(items) - 1) / (limit - 1)
    return [items[round(i * step)] for i in range(limit)]


# --------------------------------------------------------------------- 文字


def chunk_text(path: str) -> list:
    with open(path, "r", encoding="utf-8-sig") as f:
        lines = f.read().splitlines()
    base = os.path.basename(path)
    blocks, cur, start, section = [], [], None, ""

    def flush(end_line: int):
        nonlocal cur, start
        if cur:
            text = "\n".join(cur).strip()
            if text:
                blocks.append({
                    "ref": f"{base}#L{start}-L{end_line}",
                    "section": section,
                    "text": text,
                })
        cur, start = [], None

    for i, line in enumerate(lines, 1):
        stripped = line.strip()
        if not stripped:
            flush(i - 1)
            continue
        if stripped.startswith("#"):
            flush(i - 1)
            section = stripped.lstrip("#").strip()
            continue
        is_bullet = bool(re.match(r"^([-*+]|\d+[.)])\s+", stripped))
        if is_bullet and cur and re.match(r"^([-*+]|\d+[.)])\s+", cur[0].strip()):
            flush(i - 1)
        if start is None:
            start = i
        cur.append(line)
    flush(len(lines))
    return blocks


# --------------------------------------------------------------------- 主流程


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="spec-infer 证据采集")
    ap.add_argument("--input", default="", help="视频 / 图片 / 图片目录，可留空表示纯文字")
    ap.add_argument("--text", default="", help="文字描述文件（.md/.txt）")
    ap.add_argument("--out", required=True, help="证据输出目录，例如 runs/x/evidence")
    ap.add_argument("--mode", default="uniform", choices=["uniform", "scene"])
    ap.add_argument("--interval", type=float, default=2.0, help="等间隔抽帧秒数")
    ap.add_argument("--max-frames", type=int, default=12)
    args = ap.parse_args()

    if not args.input and not args.text:
        print(json.dumps({"pass": False, "error": "至少需要 --input 或 --text"}, ensure_ascii=False))
        return 2

    out_dir = ensure_dir(args.out)
    frames_dir = ensure_dir(os.path.join(out_dir, "frames"))
    tmp_dir = ensure_dir(os.path.join(out_dir, "_raw"))

    source = {"kind": "text", "path": args.text or None, "sha256": None}
    candidates: list = []   # (path, seconds, reason)
    warnings: list = []

    if args.input:
        if not os.path.exists(args.input):
            print(json.dumps({"pass": False, "error": f"输入不存在：{args.input}"}, ensure_ascii=False))
            return 2
        ext = os.path.splitext(args.input)[1].lower()
        if ext in VIDEO_EXT:
            source = {"kind": "video", "path": os.path.abspath(args.input),
                      "sha256": sha256_file(args.input), "mode": args.mode, "interval": args.interval}
            ffmpeg = find_ffmpeg()
            if ffmpeg:
                candidates = [(p, t, args.mode) for p, t in
                              _ffmpeg_frames(ffmpeg, args.input, tmp_dir, args.mode, args.interval)]
            elif has_cv2():
                warnings.append("未找到 ffmpeg，使用 OpenCV 解码（时间戳按帧号估算）")
                candidates = [(p, t, "uniform") for p, t in _cv2_frames(args.input, tmp_dir, args.interval)]
            else:
                print(json.dumps({"pass": False, "blocking": True,
                                  "error": "视频输入缺少解码后端：安装 ffmpeg 或 pip install imageio-ffmpeg / opencv-python"},
                                 ensure_ascii=False))
                return 2
        elif ext in IMAGE_EXT:
            source = {"kind": "image", "path": os.path.abspath(args.input), "sha256": sha256_file(args.input)}
            candidates = [(args.input, 0.0, "input_image")]
        elif os.path.isdir(args.input):
            files = sorted(p for p in glob.glob(os.path.join(args.input, "*"))
                           if os.path.splitext(p)[1].lower() in IMAGE_EXT)
            if not files:
                print(json.dumps({"pass": False, "error": f"目录内没有图片：{args.input}"}, ensure_ascii=False))
                return 2
            source = {"kind": "images", "path": os.path.abspath(args.input), "count": len(files)}
            candidates = [(p, None, "input_image") for p in files]
        else:
            print(json.dumps({"pass": False, "error": f"不支持的输入类型：{ext}"}, ensure_ascii=False))
            return 2

    # 去重 + 限幅
    kept, seen_hash, seen_phash = [], set(), []
    for path, seconds, reason in candidates:
        digest = sha256_file(path)
        if digest in seen_hash:
            continue
        ph = phash(path)
        if ph and any(hamming(ph, other) <= 4 for other in seen_phash):
            continue
        seen_hash.add(digest)
        if ph:
            seen_phash.append(ph)
        kept.append({"path": path, "t": seconds, "reason": reason, "sha256": digest, "phash": ph})

    dropped = len(candidates) - len(kept)
    kept = select_even(kept, max(1, args.max_frames))

    frames = []
    for i, item in enumerate(kept, 1):
        fid = f"F{i:03d}"
        src_ext = os.path.splitext(item["path"])[1].lower()
        dst = os.path.join(frames_dir, f"{fid}.jpg")
        if src_ext in {".jpg", ".jpeg"}:
            shutil.copyfile(item["path"], dst)
        else:
            try:
                from PIL import Image

                with Image.open(item["path"]) as im:
                    im.convert("RGB").save(dst, "JPEG", quality=92)
            except Exception:
                dst = os.path.join(frames_dir, f"{fid}{src_ext or '.jpg'}")
                shutil.copyfile(item["path"], dst)
        info = image_info(dst)
        frames.append({
            "id": fid,
            "file": f"frames/{os.path.basename(dst)}",
            "t": fmt_time(item["t"]),
            "time_seconds": item["t"],
            "reason": item["reason"],
            "sha256": item["sha256"],
            "phash": item["phash"],
            "width": info["width"],
            "height": info["height"],
        })

    clips = []
    if args.text:
        if not os.path.exists(args.text):
            print(json.dumps({"pass": False, "error": f"文字文件不存在：{args.text}"}, ensure_ascii=False))
            return 2
        for i, block in enumerate(chunk_text(args.text), 1):
            clips.append({"id": f"T{i:03d}", **block})
        if source["kind"] == "text":
            source = {"kind": "text", "path": os.path.abspath(args.text),
                      "sha256": sha256_file(args.text)}

    evidence = {
        "evidence_version": "1.0",
        "created_at": now_iso(),
        "source": source,
        "frames": frames,
        "clips": clips,
        "observations": [],
        "stats": {
            "candidates": len(candidates),
            "deduped": dropped,
            "kept_frames": len(frames),
            "clips": len(clips),
        },
        "warnings": warnings,
    }
    save_json(os.path.join(out_dir, "evidence.json"), evidence)

    if os.path.isdir(tmp_dir):
        shutil.rmtree(tmp_dir, ignore_errors=True)

    print(json.dumps({"pass": True, "frames": len(frames), "clips": len(clips),
                      "deduped": dropped, "out": os.path.join(out_dir, "evidence.json")},
                     ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())