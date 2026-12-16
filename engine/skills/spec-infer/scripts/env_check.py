"""环境自检：确认可用解码后端与可选依赖，产出 env.json。"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import platform
import shutil
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib_spec import now_iso, save_json, utf8_stdout


def has_module(name: str) -> bool:
    return importlib.util.find_spec(name) is not None


def find_ffmpeg() -> str | None:
    exe = shutil.which("ffmpeg")
    if exe:
        return exe
    try:
        import imageio_ffmpeg  # type: ignore

        path = imageio_ffmpeg.get_ffmpeg_exe()
        if path and os.path.exists(path):
            return path
    except Exception:
        pass
    return None


def ffmpeg_version(exe: str) -> str:
    try:
        out = subprocess.run([exe, "-version"], capture_output=True, text=True, timeout=20)
        return (out.stdout or out.stderr).splitlines()[0][:80]
    except Exception as exc:  # pragma: no cover
        return f"unknown ({exc})"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="spec-infer 环境自检")
    ap.add_argument("--out", required=True)
    ap.add_argument("--need", default="any", choices=["any", "video", "image", "text"])
    ap.add_argument("--model-name", default="")
    args = ap.parse_args()

    ffmpeg = find_ffmpeg()
    modules = {name: has_module(name) for name in ("PIL", "numpy", "cv2", "imageio_ffmpeg")}
    decoders = []
    if ffmpeg:
        decoders.append("ffmpeg")
    if modules["cv2"]:
        decoders.append("cv2")
    if modules["imageio_ffmpeg"]:
        decoders.append("imageio_ffmpeg")

    py_ok = sys.version_info >= (3, 10)
    blocking = False
    notes = []

    if not py_ok:
        blocking = True
        notes.append("Python 需 3.10+")
    if args.need == "video" and not decoders:
        blocking = True
        notes.append("视频输入需要解码后端：安装 ffmpeg，或 pip install imageio-ffmpeg / opencv-python")
    if not modules["PIL"]:
        notes.append("无 Pillow：感知哈希与近似去重降级为 sha256 精确去重")
    if not modules["numpy"]:
        notes.append("无 numpy：抽出帧只做文件级处理，不影响主链")

    report = {
        "tool": "spec-infer",
        "checked_at": now_iso(),
        "model_name": args.model_name,
        "python": {"version": platform.python_version(), "ok": py_ok, "executable": sys.executable},
        "platform": platform.platform(),
        "modules": modules,
        "decoders": decoders,
        "ffmpeg": {"path": ffmpeg, "version": ffmpeg_version(ffmpeg) if ffmpeg else None},
        "capabilities": {
            "video": bool(decoders),
            "image": True,
            "text": True,
            "phash": modules["PIL"],
        },
        "degraded": (not modules["PIL"]) or (not modules["numpy"]),
        "blocking": blocking,
        "notes": notes,
    }
    save_json(args.out, report)
    print(json.dumps({"pass": not blocking, "blocking": blocking, "degraded": report["degraded"],
                      "decoders": decoders, "out": args.out}, ensure_ascii=False))
    return 0 if not blocking else 2


if __name__ == "__main__":
    raise SystemExit(main())