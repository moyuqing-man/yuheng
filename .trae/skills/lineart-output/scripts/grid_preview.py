"""辅助：坐标网格预览，用于书写归一化 bbox/polygon。"""

from __future__ import annotations

import argparse

import cv2
import numpy as np

from lib_common import imread, imwrite


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--image", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--step", type=float, default=0.05, help="网格步长（归一化）")
    args = ap.parse_args()

    img = imread(args.image)
    h, w = img.shape[:2]
    layer = img.copy()
    step = max(0.01, args.step)
    x = step
    while x < 1.0:
        color = (120, 160, 240) if abs((x / step) % 2) < 1e-6 else (205, 215, 232)
        cv2.line(layer, (int(x * w), 0), (int(x * w), h), color, 1)
        x += step
    y = step
    while y < 1.0:
        color = (120, 160, 240) if abs((y / step) % 2) < 1e-6 else (205, 215, 232)
        cv2.line(layer, (0, int(y * h)), (w, int(y * h)), color, 1)
        y += step
    for i in range(1, int(1 / step)):
        val = i * step
        cv2.putText(layer, f"{val:.2f}", (int(val * w) + 2, 16), cv2.FONT_HERSHEY_SIMPLEX,
                    0.4, (30, 40, 60), 1, cv2.LINE_AA)
        cv2.putText(layer, f"{val:.2f}", (2, int(val * h) + 14), cv2.FONT_HERSHEY_SIMPLEX,
                    0.4, (30, 40, 60), 1, cv2.LINE_AA)
    imwrite(args.out, layer)
    print(f"[OK] 网格预览: {args.out}（坐标 0–1，步长 {step}）")


if __name__ == "__main__":
    main()