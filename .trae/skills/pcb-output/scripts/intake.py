"""步骤 2：收料与清单。把输入目录变成"有哪些文件、缺哪层、版本哈希是多少"。

不做几何判断，只回答三个问题：文件齐不齐、同一层有没有重名、这次到底用的是哪一版。
"""

from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

from pcb_common import classify_layer, load_json, load_profile, rel, save_json, sha256_file

DEFAULT_REQUIRED = ["top", "bottom", "mask_top", "mask_bottom", "silk_top", "outline", "drill"]
SKIP_SUFFIXES = {".kicad_sym", ".kicad_mod", ".kicad_prl", ".kicad_dru", ".kicad_wks",
                 ".step", ".stp", ".wrl", ".net", ".py", ".yaml", ".yml"}
SKIP_DIRS = {"lib", ".git", "__pycache__"}


def pick_aux(root: Path, keywords, suffixes):
    hits = []
    for f in root.rglob("*"):
        if not f.is_file():
            continue
        name = f.name.lower()
        if f.suffix.lower() in suffixes and any(k in name for k in keywords):
            hits.append(f)
    return [str(p) for p in sorted(hits)]


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--input", required=True, help="工程目录或 Gerber 目录")
    ap.add_argument("--profile", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    root = Path(args.input).resolve()
    profile = load_profile(args.profile)
    required = profile.get("required_layers", DEFAULT_REQUIRED)
    expected_layers = int(profile.get("layers", 2))

    layers = {}
    unknown = []
    projects = []
    aux = {"bom": [], "cpl": [], "readme": []}
    hashes = {}

    for f in sorted(root.rglob("*")):
        if not f.is_file():
            continue
        if any(part in SKIP_DIRS for part in f.relative_to(root).parts[:-1]):
            continue
        if f.suffix.lower() in SKIP_SUFFIXES:
            continue
        name = f.name.lower()
        if f.suffix in (".kicad_pcb", ".kicad_sch", ".kicad_pro"):
            projects.append(str(f))
            continue
        if f.suffix.lower() in (".csv",):
            if any(k in name for k in ("cpl", "pos", "pick", "place")):
                aux["cpl"].append(str(f))
            elif "bom" in name:
                aux["bom"].append(str(f))
            continue
        if f.suffix.lower() in (".pdf", ".md", ".txt", ".png", ".jpg", ".zip", ".json"):
            if f.suffix.lower() in (".pdf", ".md"):
                aux["readme"].append(str(f))
            continue
        layer = classify_layer(f.name)
        if layer == "unknown":
            m = re.search(r"\.g(\d+)$", name)
            layer = f"inner{m.group(1)}" if m else "unknown"
        if layer == "unknown":
            unknown.append(str(f))
            continue
        layers.setdefault(layer, []).append(str(f))

        if f.stat().st_size <= 50 * 1024 * 1024:
            hashes[rel(root, f)] = sha256_file(f)

    violations = []
    for layer in required:
        if not layers.get(layer):
            violations.append({
                "id": "input.missing_layer",
                "layer": layer,
                "actual": "absent",
                "required": "one file",
                "hint": f"缺少 {layer} 层文件；确认导出时勾选该层并检查扩展名",
            })
    for layer, files in layers.items():
        if len(files) > 1:
            violations.append({
                "id": "input.duplicate_layer",
                "layer": layer,
                "actual": len(files),
                "required": 1,
                "hint": "同层多文件会导致工厂猜层：" + ", ".join(Path(p).name for p in files),
            })

    copper_found = len(layers.get("top", [])) + len(layers.get("bottom", [])) + sum(
        1 for k in layers if k.startswith("inner"))
    if copper_found != expected_layers:
        violations.append({
            "id": "input.layer_count",
            "layer": "copper",
            "actual": copper_found,
            "required": expected_layers,
            "hint": "叠层声明与铜层文件数不一致：改 profile.layers 或补导内层",
        })

    if unknown:
        violations.append({
            "id": "input.unknown_files",
            "layer": "unknown",
            "actual": len(unknown),
            "required": 0,
            "hint": "有制造文件无法归类，工厂可能误读：" + ", ".join(Path(p).name for p in unknown[:6]),
        })

    mode = "project" if projects else "gerber"
    report = {
        "stage": "intake",
        "input": str(root),
        "mode": mode,
        "profile": profile.get("name"),
        "profile_path": str(Path(args.profile).resolve()),
        "layers": {k: [rel(root, p) for p in v] for k, v in layers.items()},
        "unknown": [rel(root, p) for p in unknown],
        "aux": {k: [rel(root, p) for p in v] for k, v in aux.items()},
        "projects": [rel(root, p) for p in projects],
        "hashes": hashes,
        "violations": violations,
        "pass": not violations,
        "note": "project 模式需 kicad-cli 先导出 Gerber；gerber 模式直接进入几何校验",
    }
    save_json(args.out, report)
    print(json.dumps({k: report[k] for k in ("stage", "mode", "pass", "violations")},
                     ensure_ascii=False, indent=2))
    raise SystemExit(0 if report["pass"] else 1)


if __name__ == "__main__":
    main()