#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""输入适配层 CLI（PC-10）。

用法：
  python chain/intake/cli.py --mode text --text "墙面自行车挂架，承重 15kg" --sku bike-hook \
      --out fixtures/intake/text_bike_hook
  python chain/intake/cli.py --mode image --image fixtures/intake/reference_bracket.png \
      --hint "壁挂支架参考图" --sku image-bracket --out fixtures/intake/image_bracket
  python chain/intake/cli.py --mode multiview --views <dir> --out work/intake/views_demo
  python chain/intake/cli.py --mode video --video <mp4> --out work/intake/video_demo
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHAIN = HERE.parent
ROOT = CHAIN.parent
for p in (str(CHAIN), str(ROOT / "tools")):
    if p not in sys.path:
        sys.path.insert(0, p)

import intake  # noqa: E402
import validate_graph  # noqa: E402


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    ap = argparse.ArgumentParser(description="输入适配层（文字/参考图/多视图/视频）")
    ap.add_argument("--mode", required=True,
                    choices=["text", "image", "multiview", "video"])
    ap.add_argument("--out", required=True, help="输出目录")
    ap.add_argument("--sku", default="")
    ap.add_argument("--text", default="")
    ap.add_argument("--category", default="")
    ap.add_argument("--image", default="")
    ap.add_argument("--hint", default="")
    ap.add_argument("--known-length-mm", type=float, default=None)
    ap.add_argument("--views", default="")
    ap.add_argument("--video", default="")
    ap.add_argument("--carve", action="store_true",
                    help="PC-23：多视图/视频执行视觉外壳雕刻（主体锁定→体素→STL）")
    ap.add_argument("--height-mm", type=float, default=None,
                    help="PC-23：已知主体高度/最大尺寸（mm），用于把体素换算成毫米")
    ap.add_argument("--voxel", type=int, default=40)
    ap.add_argument("--max-frames", type=int, default=8)
    args = ap.parse_args(argv)

    kw = {"sku": args.sku or None}
    if args.mode == "text":
        kw.update({"text": args.text, "category": args.category or None})
    elif args.mode == "image":
        kw.update({"image": args.image, "hint": args.hint,
                   "category": args.category or None,
                   "known_length_mm": args.known_length_mm})
    elif args.mode == "multiview":
        kw.update({"views_dir": args.views})
    elif args.mode == "video":
        kw.update({"video": args.video})

    try:
        if args.carve and args.mode in ("multiview", "video"):
            from . import hull as hull_mod
            if args.mode == "multiview":
                res = hull_mod.run_multiview_carve(
                    views_dir=args.views, out_dir=args.out, sku=args.sku or None,
                    height_mm=args.height_mm, voxel=args.voxel)
            else:
                res = hull_mod.run_video_carve(
                    video=args.video, out_dir=args.out, sku=args.sku or None,
                    height_mm=args.height_mm, max_frames=args.max_frames, voxel=args.voxel)
        else:
            res = intake.run_to_dir(args.mode, args.out, **kw)
    except Exception as exc:
        print(json.dumps({"pass": False, "error": str(exc)}, ensure_ascii=False, indent=2))
        return 1

    validation = None
    if res.get("graph"):
        validation = validate_graph.validate_graph(res["graph"])
    hull = res.get("hull")
    summary = {
        "pass": (res.get("g0") or {}).get("pass", False) and (validation is None or validation["pass"])
                and (hull is None or bool(hull.get("pass"))),
        "hull": ({"pass": hull.get("pass"), "views_valid": hull.get("views_valid"),
                  "bbox_mm": hull.get("bbox_mm"), "volume_mm3": hull.get("volume_mm3"),
                  "triangles": hull.get("triangles"), "stl": hull.get("stl")} if hull else None),
        "mode": res.get("mode"),
        "sku": res.get("sku"),
        "written": res.get("written"),
        "g0": {"status": (res.get("g0") or {}).get("status"),
               "assumed_count": (res.get("g0") or {}).get("assumed_count"),
               "confidence": (res.get("g0") or {}).get("confidence")},
        "confidence": res.get("confidence"),
        "assumed": len(res.get("assumed") or []),
        "graph_validation": ({"pass": validation["pass"], "stats": validation["stats"],
                              "errors": validation["errors"][:5]} if validation else None),
    }
    print(json.dumps(summary, ensure_ascii=False, indent=2))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
