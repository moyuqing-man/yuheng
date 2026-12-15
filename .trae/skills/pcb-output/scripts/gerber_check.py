"""步骤 4：制造文件几何复核。回答"导出的板子到底长什么样、有多大、最小特征是多少"。

只用内置解析器：不依赖 KiCad/Gerbonara。解析不了的结构会写进 warnings，不会假装通过。
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

from pcb_common import (classify_layer, parse_excellon, parse_gerber, rel,
                        scan_gerber_dir, save_json)


def collect(root: Path):
    layers, unknown = scan_gerber_dir(root)
    for f in root.rglob("*"):
        if not f.is_file():
            continue
        if classify_layer(f.name) != "unknown":
            continue
        import re
        m = re.search(r"\.g(\d+)$", f.name.lower())
        if m:
            layers.setdefault(f"inner{m.group(1)}", []).append(str(f))
    return layers, unknown


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--input", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--tolerance-mm", type=float, default=0.5)
    args = ap.parse_args()

    root = Path(args.input).resolve()
    layers, unknown = collect(root)

    summary = {}
    warnings = []
    violations = []
    units_seen = set()
    bboxes = {}

    for layer, files in sorted(layers.items()):
        if not files:
            continue
        path = files[0]
        if layer == "drill":
            info = parse_excellon(path)
            units_seen.add(info["units"])
            summary[layer] = {
                "file": rel(root, path),
                "units": info["units"],
                "holes": info["holes"],
                "slots": info["slots"],
                "tools": {str(k): v for k, v in info["tools"].items()},
                "min_hole_mm": info["min_hole"],
                "max_hole_mm": info["max_hole"],
                "warnings": info["warnings"],
            }
            if info["holes"] == 0 and info["slots"] == 0:
                violations.append({"id": "gerber.drill_empty", "layer": "drill",
                                   "actual": 0, "required": "> 0",
                                   "hint": "钻孔文件没有孔：确认是否导出、是否选错文件", "severity": "hard"})
            continue

        g = parse_gerber(path)
        units_seen.add(g.units)
        summary[layer] = {
            "file": rel(root, path),
            "units": g.units,
            "format": g.format,
            "apertures": len(g.apertures),
            "min_feature_mm": g.min_feature,
            "segments": g.segments,
            "flashes": g.flashes,
            "regions": g.regions,
            "bbox_mm": {"x": round(g.min_x or 0, 3), "y": round(g.min_y or 0, 3),
                        "w": g.width, "h": g.height},
            "warnings": g.warnings[:8],
        }
        warnings.extend(f"{layer}: {w}" for w in g.warnings[:8])
        if g.primitives:
            bboxes[layer] = (g.min_x, g.min_y, g.width, g.height)

        if not g.primitives:
            violations.append({"id": "gerber.empty_layer", "layer": layer,
                               "actual": 0, "required": "> 0",
                               "hint": "该层没有任何图元：可能导错文件或该层为空",
                               "severity": "hard" if layer in ("top", "bottom", "outline") else "soft"})

    if len(units_seen) > 1:
        violations.append({"id": "gerber.unit_mixed", "layer": "all",
                           "actual": sorted(units_seen), "required": "single unit",
                           "hint": "各层单位不一致（mm/inch 混用），工厂会按错比例生产",
                           "severity": "hard"})

    outline = summary.get("outline", {}).get("bbox_mm")
    if not outline or outline["w"] <= 0 or outline["h"] <= 0:
        violations.append({"id": "gerber.outline_invalid", "layer": "outline",
                           "actual": outline, "required": "w>0 且 h>0",
                           "hint": "板框缺失或范围为零：检查板框是否画在 Edge.Cuts 并闭合",
                           "severity": "hard"})
    else:
        for layer in ("top", "bottom"):
            bb = summary.get(layer, {}).get("bbox_mm")
            if not bb:
                continue
            tol = args.tolerance_mm
            if (bb["x"] < outline["x"] - tol or bb["y"] < outline["y"] - tol or
                    bb["x"] + bb["w"] > outline["x"] + outline["w"] + tol or
                    bb["y"] + bb["h"] > outline["y"] + outline["h"] + tol):
                violations.append({
                    "id": "gerber.copper_outside_outline", "layer": layer,
                    "actual": bb, "required": f"within outline ±{tol}mm",
                    "hint": "铜皮外扩到板框之外：注意铜到板边间距，工厂可能直接铣掉",
                    "severity": "hard",
                })

    hard = [v for v in violations if v["severity"] == "hard"]
    report = {
        "stage": "gerber_check",
        "input": str(root),
        "layers": summary,
        "unknown_files": [rel(root, p) for p in unknown],
        "board_mm": outline,
        "units": sorted(units_seen),
        "warnings": warnings,
        "violations": violations,
        "counts": {"hard": len(hard), "soft": len(violations) - len(hard)},
        "pass": not hard,
        "limits": [
            "内置解析器不展开光圈宏与复杂圆弧，最小特征按光圈尺寸估算。",
            "阻焊桥、孔环、阻抗需要 KiCad DRC 或板厂 DFM 引擎，本步骤不替代。",
        ],
    }
    save_json(args.out, report)
    print(json.dumps({"stage": "gerber_check", "pass": report["pass"],
                      "board_mm": report["board_mm"], "counts": report["counts"]},
                     ensure_ascii=False, indent=2))
    raise SystemExit(0 if report["pass"] else 1)


if __name__ == "__main__":
    main()