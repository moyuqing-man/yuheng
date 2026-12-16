"""步骤 10b：交付打包（三道门禁全部通过才允许输出）。"""

from __future__ import annotations

import argparse
import glob
import json
import os
import shutil

import cv2
import numpy as np
from PIL import Image, ImageDraw

from lib_common import ensure_dir, get_font, imread, imwrite, load_json, save_json

REQUIRED = {
    "lineart": ["01_original_subject.png", "02_lineart.png"],
}


def find(run_dir: str, *rels: str) -> str | None:
    for rel in rels:
        p = os.path.join(run_dir, rel)
        if os.path.exists(p):
            return p
    hits = glob.glob(os.path.join(run_dir, "**", os.path.basename(rels[0])), recursive=True)
    return hits[0] if hits else None


def gate_report(run_dir: str) -> dict:
    checks = {}

    ver = find(run_dir, "verification_check.json", "verification/verification_check.json")
    checks["verification"] = {"file": ver, "pass": bool(ver and load_json(ver).get("pass"))}

    line = find(run_dir, "verify_report.json", "verify/verify_report.json")
    checks["consistency"] = {"file": line, "pass": bool(line and load_json(line).get("pass"))}

    ann = find(run_dir, "annotate/annotate_report.json", "annotate_report.json")
    collisions = None
    if ann:
        collisions = load_json(ann).get("collisions")
    checks["annotation"] = {"file": ann, "pass": ann is not None and collisions == 0, "collisions": collisions}

    type_hint = "artifact"
    enriched = find(run_dir, "annotate/annotations.enriched.json", "annotations.json")
    if enriched:
        type_hint = load_json(enriched).get("subject", {}).get("type", "artifact")
    checks["subject_type"] = type_hint

    color = find(run_dir, "color/color_report.json")
    geo = find(run_dir, "geometry/geometry_params.json")
    checks["color"] = {"file": color, "pass": color is not None}
    checks["geometry"] = {"file": geo, "pass": geo is not None}

    abstract = find(run_dir, "lineart/abstract_report.json", "abstract_report.json")
    abstract_pass = bool(abstract and load_json(abstract).get("pass"))
    checks["abstract"] = {"file": abstract, "pass": abstract_pass}

    desc = find(run_dir, "04_description.md", "description.md")
    checks["description"] = {"file": desc, "pass": desc is not None}

    return checks


def build_compare(original: str, lineart: str, colorized: str | None, out_path: str) -> None:
    panels = []
    for path, cap in ((original, "原图"), (lineart, "结构线稿"), (colorized, "结构线稿上色")):
        if not path or not os.path.exists(path):
            continue
        img = imread(path)
        h = 900
        scale = h / img.shape[0]
        img = cv2.resize(img, (max(1, int(img.shape[1] * scale)), h), interpolation=cv2.INTER_AREA)
        pil = Image.fromarray(cv2.cvtColor(img, cv2.COLOR_BGR2RGB))
        bar = Image.new("RGB", (pil.width, 62), (255, 255, 255))
        ImageDraw.Draw(bar).text((16, 14), cap, font=get_font(32), fill=(28, 32, 42))
        canvas = Image.new("RGB", (pil.width, pil.height + 62), (255, 255, 255))
        canvas.paste(bar, (0, 0))
        canvas.paste(pil, (0, 62))
        panels.append(canvas)
    if not panels:
        return
    gap = 16
    total_w = sum(p.width for p in panels) + gap * (len(panels) - 1)
    total_h = max(p.height for p in panels)
    out = Image.new("RGB", (total_w, total_h), (250, 250, 252))
    x = 0
    for p in panels:
        out.paste(p, (x, 0))
        x += p.width + gap
    out.save(out_path)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--run-dir", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    gates = gate_report(args.run_dir)
    failed = [k for k, v in gates.items() if isinstance(v, dict) and not v.get("pass")]
    print("[GATE] " + json.dumps({k: (v.get("pass") if isinstance(v, dict) else v) for k, v in gates.items()},
                                 ensure_ascii=False))
    if failed:
        print("[REFUSED] 门禁未通过: " + ", ".join(failed))
        for k in failed:
            if k == "description":
                print("  → 先写 04_description.md（结构说明 + 查证结论）")
            elif k == "color":
                print("  → 所有主体都必须跑 color_analyze.py")
            elif k == "geometry":
                print("  → 所有主体都必须跑 geometry.py")
            elif k == "abstract":
                print("  → 先跑 abstract_lineart.py（结构线稿门禁未通过：去阴影/去斑杂不达标）")
        raise SystemExit(1)

    out_dir = ensure_dir(args.out)
    orig = find(args.run_dir, "lineart/01_original_subject.png")
    lineart = find(args.run_dir, "lineart/02_lineart.png")
    annotated = find(args.run_dir, "annotate/03_annotated_with_legend.png")
    selected = find(args.run_dir, "00_selected_frame.jpg", "frames/00_selected_frame.jpg")
    colorized = find(args.run_dir, "color/lineart_color.png")
    abstract = find(args.run_dir, "lineart/02c_lineart_abstract.png")
    description = find(args.run_dir, "04_description.md", "description.md")

    copies = {
        "00_selected_frame.jpg": selected,
        "01_original_subject.png": orig,
        "02_lineart.png": lineart,
        "02b_lineart_color.png": colorized,
        "02c_lineart_abstract.png": abstract,
        "03_annotated_with_legend.png": annotated,
        "04_description.md": description,
        "abstract_report.json": find(args.run_dir, "lineart/abstract_report.json"),
        "abstract_paths.json": find(args.run_dir, "lineart/abstract_paths.json"),
    }
    for name, src in copies.items():
        if src:
            shutil.copyfile(src, os.path.join(out_dir, name))

    for p in glob.glob(os.path.join(args.run_dir, "**", "03b_mobile_p*.png"), recursive=True):
        shutil.copyfile(p, os.path.join(out_dir, os.path.basename(p)))

    for sub in ("parts", "geometry", "color"):
        src_dir = find(args.run_dir, sub, f"annotate/{sub}") if sub == "parts" else find(args.run_dir, sub)
        if src_dir and os.path.isdir(src_dir):
            dst = os.path.join(out_dir, sub)
            if os.path.exists(dst):
                shutil.rmtree(dst)
            shutil.copytree(src_dir, dst)

    if orig and abstract:
        build_compare(orig, abstract, colorized, os.path.join(out_dir, "05_compare.png"))

    manifest = {
        "run_dir": os.path.abspath(args.run_dir),
        "output_dir": os.path.abspath(out_dir),
        "gates": {k: (v.get("pass") if isinstance(v, dict) else v) for k, v in gates.items()},
        "files": [],
    }
    for root, _, files in os.walk(out_dir):
        for f in sorted(files):
            p = os.path.join(root, f)
            manifest["files"].append({
                "path": os.path.relpath(p, out_dir).replace("\\", "/"),
                "bytes": os.path.getsize(p),
            })
    save_json(os.path.join(out_dir, "manifest.json"), manifest)
    print(f"[OK] 已打包 {len(manifest['files'])} 个文件 → {out_dir}")


if __name__ == "__main__":
    main()