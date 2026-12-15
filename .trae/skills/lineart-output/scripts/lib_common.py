"""共享工具：读写、字体、色系、坐标与掩码。"""

from __future__ import annotations

import json
import math
import os
import re
import sys

import cv2
import numpy as np
from PIL import Image, ImageDraw, ImageFont

# ----------------------------------------------------------------------------- 基础 IO


def ensure_dir(path: str) -> str:
    os.makedirs(path, exist_ok=True)
    return path


def load_json(path: str) -> dict:
    with open(path, "r", encoding="utf-8-sig") as f:
        return json.load(f)


def save_json(path: str, data) -> None:
    ensure_dir(os.path.dirname(os.path.abspath(path)) or ".")
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False, indent=2)


def imread(path: str, flags=cv2.IMREAD_COLOR) -> np.ndarray:
    """支持中文路径的读取。"""
    data = np.fromfile(path, dtype=np.uint8)
    img = cv2.imdecode(data, flags)
    if img is None:
        raise FileNotFoundError(f"无法读取图像: {path}")
    return img


def imwrite(path: str, img: np.ndarray) -> None:
    ensure_dir(os.path.dirname(os.path.abspath(path)) or ".")
    ext = os.path.splitext(path)[1] or ".png"
    ok, buf = cv2.imencode(ext, img)
    if not ok:
        raise RuntimeError(f"写入失败: {path}")
    buf.tofile(path)


def rgb_to_hex(rgb) -> str:
    r, g, b = [int(round(max(0, min(255, c)))) for c in rgb[:3]]
    return f"#{r:02X}{g:02X}{b:02X}"


def hex_to_rgb(text: str):
    text = text.lstrip("#")
    return tuple(int(text[i : i + 2], 16) for i in (0, 2, 4))


# ----------------------------------------------------------------------------- 字体

FONT_CANDIDATES = [
    r"C:\Windows\Fonts\msyh.ttc",
    r"C:\Windows\Fonts\msyhbd.ttc",
    r"C:\Windows\Fonts\simhei.ttf",
    r"C:\Windows\Fonts\simsun.ttc",
    r"C:\Windows\Fonts\Deng.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    "/System/Library/Fonts/PingFang.ttc",
]


def find_font_path() -> str | None:
    env = os.environ.get("LINEART_FONT")
    if env and os.path.exists(env):
        return env
    for p in FONT_CANDIDATES:
        if os.path.exists(p):
            return p
    return None


def get_font(size: int) -> ImageFont.FreeTypeFont:
    path = find_font_path()
    if path:
        try:
            return ImageFont.truetype(path, size=size)
        except OSError:
            pass
    return ImageFont.load_default()


def text_size(draw: ImageDraw.ImageDraw, text: str, font) -> tuple[int, int]:
    box = draw.textbbox((0, 0), text, font=font)
    return box[2] - box[0], box[3] - box[1]


# ----------------------------------------------------------------------------- 色系

FAMILY_ORDER = [
    "red", "vermilion", "orange", "amber", "yellow", "lime", "green",
    "teal", "cyan", "blue", "indigo", "violet", "magenta", "neutral",
]

FAMILY_CN = {
    "red": "红", "vermilion": "朱红", "orange": "橙", "amber": "琥珀",
    "yellow": "黄", "lime": "黄绿", "green": "绿", "teal": "青绿",
    "cyan": "青", "blue": "蓝", "indigo": "靛", "violet": "紫",
    "magenta": "洋红", "neutral": "中性",
}

FAMILY_HUE = {
    "red": 0, "vermilion": 12, "orange": 26, "amber": 42, "yellow": 55,
    "lime": 80, "green": 120, "teal": 165, "cyan": 185, "blue": 215,
    "indigo": 245, "violet": 270, "magenta": 315, "neutral": None,
}


def hsl_to_rgb(h: float, s: float, l: float) -> tuple[int, int, int]:
    h = h % 360 / 360.0
    if s <= 0:
        v = int(round(l * 255))
        return v, v, v
    q = l * (1 + s) if l < 0.5 else l + s - l * s
    p = 2 * l - q

    def hue2rgb(t):
        t = t % 1.0
        if t < 1 / 6:
            return p + (q - p) * 6 * t
        if t < 1 / 2:
            return q
        if t < 2 / 3:
            return p + (q - p) * (2 / 3 - t) * 6
        return p

    r = hue2rgb(h + 1 / 3)
    g = hue2rgb(h)
    b = hue2rgb(h - 1 / 3)
    return tuple(int(round(c * 255)) for c in (r, g, b))


SHADE_L = (0.78, 0.60, 0.44, 0.30)  # shade0..shade3
SHADE_S = (0.55, 0.68, 0.72, 0.62)


def family_shades(family: str) -> list[str]:
    hue = FAMILY_HUE.get(family)
    if hue is None:
        gray = [0.92, 0.74, 0.52, 0.26]
        return [rgb_to_hex((int(g * 255),) * 3) for g in gray]
    return [rgb_to_hex(hsl_to_rgb(hue, SHADE_S[i], SHADE_L[i])) for i in range(4)]


def family_color(family: str, shade: int = 1) -> str:
    return family_shades(family)[max(0, min(3, shade))]


def hue_to_family(h: float) -> str:
    if h is None or (isinstance(h, float) and math.isnan(h)):
        return "neutral"
    h = h % 360
    if h < 8 or h >= 340:
        return "red"
    if h < 14:
        return "vermilion"
    if h < 32:
        return "orange"
    if h < 50:
        return "amber"
    if h < 68:
        return "yellow"
    if h < 100:
        return "lime"
    if h < 145:
        return "green"
    if h < 175:
        return "teal"
    if h < 198:
        return "cyan"
    if h < 232:
        return "blue"
    if h < 258:
        return "indigo"
    if h < 288:
        return "violet"
    if h < 340:
        return "magenta"
    return "red"


def pick_text_color(bg_hex: str) -> tuple[int, int, int]:
    r, g, b = hex_to_rgb(bg_hex)
    luma = 0.299 * r + 0.587 * g + 0.114 * b
    return (255, 255, 255) if luma < 150 else (20, 25, 35)


def mix(hex_color: str, other: str = "#FFFFFF", ratio: float = 0.5) -> str:
    a = hex_to_rgb(hex_color)
    b = hex_to_rgb(other)
    return rgb_to_hex(tuple(a[i] * (1 - ratio) + b[i] * ratio for i in range(3)))


# ----------------------------------------------------------------------------- 坐标与掩码


def parse_bbox(text: str) -> list[float]:
    parts = [float(x) for x in re.split(r"[,\s]+", text.strip()) if x]
    if len(parts) != 4:
        raise ValueError("bbox 需要 4 个数字: x,y,w,h")
    return parts


def normalize_parts(parts: list[dict]) -> list[dict]:
    for p in parts:
        if "bbox" in p and p["bbox"]:
            p["bbox"] = [float(v) for v in p["bbox"]]
        if "polygon" in p and p["polygon"]:
            p["polygon"] = [[float(v) for v in pt] for pt in p["polygon"]]
    return parts


def bbox_to_px(bbox, w: int, h: int) -> tuple[int, int, int, int]:
    x, y, bw, bh = bbox
    x0 = int(round(x * w))
    y0 = int(round(y * h))
    x1 = int(round((x + bw) * w))
    y1 = int(round((y + bh) * h))
    return max(0, x0), max(0, y0), min(w, x1), min(h, y1)


def polygon_to_px(poly, w: int, h: int) -> np.ndarray:
    return np.array([[int(round(px * w)), int(round(py * h))] for px, py in poly], dtype=np.int32)


def part_mask(part: dict, w: int, h: int) -> np.ndarray:
    """返回 uint8 0/255 掩码。polygon 优先，其次 bbox。"""
    mask = np.zeros((h, w), np.uint8)
    if part.get("polygon"):
        cv2.fillPoly(mask, [polygon_to_px(part["polygon"], w, h)], 255)
        return mask
    if part.get("bbox"):
        x0, y0, x1, y1 = bbox_to_px(part["bbox"], w, h)
        if x1 > x0 and y1 > y0:
            if part.get("geometry_primitive") == "ellipsoid":
                cv2.ellipse(mask, ((x0 + x1) // 2, (y0 + y1) // 2),
                            ((x1 - x0) // 2, (y1 - y0) // 2), 0, 0, 360, 255, -1)
            else:
                mask[y0:y1, x0:x1] = 255
    return mask


def part_centroid(part: dict, w: int, h: int) -> tuple[int, int]:
    mask = part_mask(part, w, h)
    ys, xs = np.nonzero(mask)
    if len(xs) == 0:
        if part.get("bbox"):
            x0, y0, x1, y1 = bbox_to_px(part["bbox"], w, h)
            return (x0 + x1) // 2, (y0 + y1) // 2
        return w // 2, h // 2
    return int(xs.mean()), int(ys.mean())


def largest_contour(mask: np.ndarray) -> np.ndarray | None:
    contours, _ = cv2.findContours(mask, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
    if not contours:
        return None
    return max(contours, key=cv2.contourArea)


def part_contour(part: dict, w: int, h: int) -> np.ndarray | None:
    return largest_contour(part_mask(part, w, h))


# ----------------------------------------------------------------------------- 杂项


def slugify(text: str, fallback: str = "part") -> str:
    text = re.sub(r"[\\/:*?\"<>|\s]+", "_", str(text)).strip("_")
    return text or fallback


def parse_subject(text: str | None, w: int, h: int) -> tuple[int, int, int, int]:
    """解析 --subject：'bbox:x,y,w,h'、'all' 或像素框 'x,y,w,h'。"""
    if not text or text == "all":
        return 0, 0, w, h
    raw = text.split(":", 1)[1] if ":" in text else text
    vals = [float(v) for v in re.split(r"[,\s]+", raw) if v]
    if len(vals) != 4:
        return 0, 0, w, h
    if max(vals) <= 1.0:
        return bbox_to_px(vals, w, h)
    x, y, bw, bh = vals
    x0, y0 = max(0, int(x)), max(0, int(y))
    x1, y1 = min(w, int(x + bw)), min(h, int(y + bh))
    return x0, y0, x1, y1


def crop_with_pad(img: np.ndarray, bbox_px, pad_ratio: float = 0.08) -> tuple[np.ndarray, tuple]:
    h, w = img.shape[:2]
    x0, y0, x1, y1 = bbox_px
    pad = int(round(max(x1 - x0, y1 - y0) * pad_ratio))
    X0, Y0 = max(0, x0 - pad), max(0, y0 - pad)
    X1, Y1 = min(w, x1 + pad), min(h, y1 + pad)
    return img[Y0:Y1, X0:X1].copy(), (X0, Y0, X1, Y1)


def write_text(path: str, text: str) -> None:
    ensure_dir(os.path.dirname(os.path.abspath(path)) or ".")
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def fail(msg: str, code: int = 1):
    print(f"[ERROR] {msg}", file=sys.stderr)
    sys.exit(code)