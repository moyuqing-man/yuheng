"""步骤 1：环境自检。输出 JSON，决定后续走原生视频 / 抽帧 / 单图。"""

from __future__ import annotations

import argparse
import importlib.util
import json
import platform
import shutil
import sys

from lib_common import find_font_path, save_json


def module_version(name: str):
    spec = importlib.util.find_spec(name)
    if not spec:
        return None
    try:
        mod = __import__(name)
        return getattr(mod, "__version__", "installed")
    except Exception as exc:  # pragma: no cover
        return f"error: {exc}"


def locate_ffmpeg():
    exe = shutil.which("ffmpeg")
    if exe:
        return {"present": True, "source": "system", "path": exe}
    try:
        import imageio_ffmpeg

        return {"present": True, "source": "imageio-ffmpeg", "path": imageio_ffmpeg.get_ffmpeg_exe()}
    except Exception:
        return {"present": False, "source": None, "path": None}


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--model-name", default="unknown")
    ap.add_argument("--declare-video", choices=["yes", "no"], default="no")
    ap.add_argument("--declare-image", choices=["yes", "no"], default="yes")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    deps = {name: module_version(name) for name in ("cv2", "numpy", "PIL")}
    missing = [k for k, v in deps.items() if v is None]
    ffmpeg = locate_ffmpeg()
    font = find_font_path()

    warnings = []
    if not ffmpeg["present"]:
        warnings.append("未找到 ffmpeg，视频抽帧将回退到 OpenCV 解码（精度略低）")
    if not font:
        warnings.append("未找到 CJK 字体，标注中文可能显示为方块；可设置 LINEART_FONT")
    if missing:
        warnings.append("缺少依赖: " + ", ".join(missing) + "；请 pip install opencv-python numpy pillow")

    declare_video = args.declare_video == "yes"
    declare_image = args.declare_image == "yes"
    if declare_video:
        mode = "video_native"
    elif declare_image:
        mode = "frames"
    else:
        mode = "image_only"

    report = {
        "python": platform.python_version(),
        "platform": platform.platform(),
        "model": args.model_name,
        "capabilities": {"video_native": declare_video, "image_native": declare_image},
        "mode": mode,
        "deps": deps,
        "ffmpeg": ffmpeg,
        "font": {"path": font, "ok": bool(font)},
        "blocking": bool(missing),
        "warnings": warnings,
        "notes": [
            "脚本无法内省 LLM 能力，必须由 Agent 用 --declare-video/--declare-image 显式声明。",
            "未声明视频能力时按不支持处理，直接抽帧。",
        ],
    }
    save_json(args.out, report)
    print(json.dumps(report, ensure_ascii=False, indent=2))
    sys.exit(2 if report["blocking"] else 0)


if __name__ == "__main__":
    main()