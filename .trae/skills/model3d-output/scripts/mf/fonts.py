"""CJK 字体查找（与 lineart-output 保持一致，可用 MESHFORGE_FONT / LINEART_FONT 覆盖）。"""

from __future__ import annotations

import os

from PIL import ImageFont

CANDIDATES = [
    r"C:\Windows\Fonts\msyh.ttc",
    r"C:\Windows\Fonts\msyhbd.ttc",
    r"C:\Windows\Fonts\simhei.ttf",
    r"C:\Windows\Fonts\simsun.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    "/System/Library/Fonts/PingFang.ttc",
]


def font_path() -> str | None:
    for env in ("MESHFORGE_FONT", "LINEART_FONT"):
        p = os.environ.get(env)
        if p and os.path.exists(p):
            return p
    for p in CANDIDATES:
        if os.path.exists(p):
            return p
    return None


def get_font(size: int = 18):
    p = font_path()
    if p:
        try:
            return ImageFont.truetype(p, size=size)
        except OSError:
            pass
    return ImageFont.load_default()