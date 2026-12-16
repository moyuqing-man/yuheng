"""步骤 5：DFM 规则判定。把厂家能力基线变成可执行的数字，越界就是硬违规。

规则全部来自 profile（见 templates/profile.example.json），脚本不内置"我觉得可以"的默认值。
"""

from __future__ import annotations

import argparse
import json

from pcb_common import load_json, load_profile, save_json

COPPER_LAYERS = ("top", "bottom", "inner1", "inner2", "inner3", "inner4")


def add(violations, rule_id, layer, actual, required, hint, severity="hard"):
    violations.append({
        "id": rule_id, "layer": layer, "actual": actual,
        "required": required, "hint": hint, "severity": severity,
    })


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--gerber", required=True, help="gerber_check.json")
    ap.add_argument("--profile", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    profile = load_profile(args.profile)
    gb = load_json(args.gerber)
    layers = gb.get("layers", {})
    violations = []
    applied = []

    def rule(name, key):
        value = profile.get(key)
        if value is not None:
            applied.append({"rule": name, "source": key, "value": value})
        return value

    min_trace = rule("最小线宽/线距", "min_trace_mm")
    if min_trace is not None:
        for layer in COPPER_LAYERS:
            info = layers.get(layer)
            if not info:
                continue
            mf = info.get("min_feature_mm")
            if mf is None:
                add(violations, "dfm.min_feature_unknown", layer, "unknown",
                    f">= {min_trace}mm", "该层未解析出光圈尺寸：确认 Gerber 未使用宏定义", "soft")
            elif mf < min_trace - 1e-6:
                add(violations, "dfm.min_trace", layer, f"{mf}mm", f">= {min_trace}mm",
                    "最细线/最小焊盘低于厂能力：放宽线宽或换更高档工艺")

    min_hole = rule("最小成品孔径", "min_hole_mm")
    drill = layers.get("drill")
    if min_hole is not None and drill:
        mh = drill.get("min_hole_mm")
        if mh is None:
            add(violations, "dfm.min_hole_unknown", "drill", "unknown",
                f">= {min_hole}mm", "钻孔文件未解析出刀具直径", "soft")
        elif mh < min_hole - 1e-6:
            add(violations, "dfm.min_hole", "drill", f"{mh}mm", f">= {min_hole}mm",
                "孔径小于厂能力：改小孔为常规孔或换工艺")

    max_holes = rule("最大孔数", "max_holes")
    if max_holes is not None and drill:
        if drill.get("holes", 0) > max_holes:
            add(violations, "dfm.hole_count", "drill", drill["holes"], f"<= {max_holes}",
                "孔数超出报价档位：合并过孔或接受加价")

    max_board = rule("最大板尺寸", "max_board_mm")
    board = gb.get("board_mm")
    if max_board and board:
        if board["w"] > max_board[0] + 1e-6 or board["h"] > max_board[1] + 1e-6:
            add(violations, "dfm.board_size", "outline",
                f'{board["w"]}x{board["h"]}mm', f"<= {max_board[0]}x{max_board[1]}mm",
                "超出拼板/设备尺寸：缩小板型或改拼板方案")

    min_edge = rule("铜到板边间距", "edge_clearance_mm")
    if min_edge is not None and board:
        for layer in ("top", "bottom"):
            info = layers.get(layer)
            if not info:
                continue
            bb = info.get("bbox_mm")
            if not bb:
                continue
            left = bb["x"] - board["x"]
            bottom = bb["y"] - board["y"]
            right = (board["x"] + board["w"]) - (bb["x"] + bb["w"])
            top = (board["y"] + board["h"]) - (bb["y"] + bb["h"])
            gap = min(left, bottom, right, top)
            if gap < min_edge - 1e-6:
                add(violations, "dfm.edge_clearance", layer, f"{round(gap, 3)}mm",
                    f">= {min_edge}mm", "铜到板边过近：铣边毛刺可能短路（按包围盒粗判）")

    finish = rule("表面处理", "surface_finish")
    if finish and str(finish).upper() not in ("HASL", "LEAD_FREE_HASL", "ENIG", "OSP", "IMMERSION_SILVER", "IMMERSION_TIN", "HARD_GOLD"):
        add(violations, "dfm.finish_unknown", "all", finish, "known finish",
            "表面处理写法无法识别，工厂可能按默认工艺生产", "soft")

    impedance = profile.get("impedance")
    if impedance:
        applied.append({"rule": "阻抗控制", "source": "impedance", "value": True})
        add(violations, "dfm.impedance_unverified", "stackup", impedance, "stackup note + fab confirmation",
            "声明了阻抗控制但无叠层反算记录：需板厂回签叠层表", "soft")

    if not layers.get("silk_top"):
        add(violations, "dfm.silk_missing", "silk_top", "absent", "present",
            "缺顶层丝印：装配与维修缺位号参考", "soft")

    hard = [v for v in violations if v["severity"] == "hard"]
    soft = [v for v in violations if v["severity"] != "hard"]
    report = {
        "stage": "dfm",
        "profile": profile.get("name"),
        "rules_applied": applied,
        "violations": violations,
        "counts": {"hard": len(hard), "soft": len(soft)},
        "pass": not hard,
        "waivable": [v["id"] for v in hard],
    }
    save_json(args.out, report)
    print(json.dumps({"stage": "dfm", "pass": report["pass"], "counts": report["counts"]},
                     ensure_ascii=False, indent=2))
    raise SystemExit(0 if report["pass"] else 1)


if __name__ == "__main__":
    main()