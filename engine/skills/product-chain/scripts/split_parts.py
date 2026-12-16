"""拆件：把标注件分成「外观拆解件 / 工程件 / 现成件」，并给工程件定名义尺寸。

角色判定是显式表，不做黑箱猜测；每个决定都写进 roles_reason，便于复核。
"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pc_core
from pc_core import (ENGINEERING_PARTS, MATERIALS, SCALE_MM_PER_PX, dimension_from_parts,
                     ensure_dir, load_json, now_iso, save_json, utf8_stdout)
from part_geom import build as geom_build, volume as geom_volume

# 产品档案覆盖：现成件表与外购来源 ID（不设档案时用下方 Atlas-4 默认表）
PURCHASED_IDS = set((pc_core.PROFILE or {}).get("purchased_source_ids") or [])

# 现成件（买，不自己造）：ref, 名称, 数量, 规格, 来源, 许可, 单价（参考价）
PURCHASED = [
    {"ref": "MOT-2312", "name": "无刷电机 2312 920KV", "qty": 4, "spec": "12N14P / 2S-4S",
     "source": "step.parts", "license": "MIT", "unit_price_cny": 95.0, "stock": 40},
    {"ref": "PROP-9450", "name": "自紧桨 9450（CW/CCW 各一对）", "qty": 4, "spec": "9.4×5.0 in",
     "source": "step.parts", "license": "MIT", "unit_price_cny": 18.0, "stock": 60},
    {"ref": "CAM-G3", "name": "三轴增稳相机模块", "qty": 1, "spec": "1/2.3in / 4K30",
     "source": "step.parts", "license": "Apache-2.0", "unit_price_cny": 680.0, "stock": 5},
    {"ref": "BAT-4S5200", "name": "4S 5200mAh 锂聚合物电池", "qty": 1, "spec": "14.8V / 30C",
     "source": "step.parts", "license": "MIT", "unit_price_cny": 260.0, "stock": 12},
    {"ref": "SCR-M3X10", "name": "M3×10 内六角沉头螺钉", "qty": 16, "spec": "ISO 10642 / 8.8",
     "source": "step.parts", "license": "MIT", "unit_price_cny": 0.35, "stock": 300},
    {"ref": "NUT-M3", "name": "M3 尼龙自锁螺母", "qty": 16, "spec": "ISO 10511",
     "source": "step.parts", "license": "MIT", "unit_price_cny": 0.15, "stock": 300},
    {"ref": "DMP-M3", "name": "云台减震球", "qty": 4, "spec": "M3 硅胶",
     "source": "step.parts", "license": "MIT", "unit_price_cny": 2.5, "stock": 40},
    {"ref": "CON-XT60", "name": "XT60 插头（公母）", "qty": 2, "spec": "60A",
     "source": "step.parts", "license": "MIT", "unit_price_cny": 3.0, "stock": 30},
]
if (pc_core.PROFILE or {}).get("purchased"):
    PURCHASED = pc_core.PROFILE["purchased"]


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="把标注件拆成外观件 / 工程件 / 现成件")
    ap.add_argument("--project", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    project = load_json(args.project)
    parts = project["parts"]
    by_source = {e["source"]: e for e in ENGINEERING_PARTS}

    appearance, engineering, roles = [], [], []
    for p in parts:
        pid = p["id"]
        if pid in by_source:
            role = "engineering"
        elif p.get("derived") or pid == "B0":
            role = "derived"
        elif p["level"] == 3:
            role = "primitive"
        elif pid in PURCHASED_IDS or pid.startswith("M3.") or pid in ("M3", "M4.2.1"):
            role = "purchased"
        else:
            role = "appearance"
        roles.append({"part_id": pid, "label": p["label"], "level": p["level"],
                      "role": role,
                      "reason": {
                          "engineering": "承力/定位件，需要材料与工艺门禁",
                          "derived": "3D 合成基体，不属于上游标注，不进 BOM",
                          "primitive": "L3 建模基元，只用于网格重建，不进 BOM",
                          "purchased": "标准件/外购总成，按料号采购，不自制",
                          "appearance": "外观拆解件，进合模/分件与外观样件",
                      }[role]})
        if role == "appearance":
            appearance.append({
                "part_id": pid, "label": p["label"], "level": p["level"],
                "parent": p.get("parent"), "visibility": p.get("visibility"),
                "bbox_norm": p.get("bbox_norm"), "function": p.get("function"),
                "mold_group": ("上壳合模" if pid in ("M1.1", "M1.2")
                               else "机臂合模" if pid.startswith("M2.")
                               else "起落架一体" if pid.startswith("M5.")
                               else "独立外观件"),
            })

    for spec in ENGINEERING_PARTS:
        dims = dimension_from_parts(project, spec["source"], spec)
        dims_r = [round(d, 2) for d in dims]
        # 质量按真实几何（含通孔/长槽/抽壳/口袋）算，不再用包围盒实心体积，
        # 否则抽壳件会虚高 30–60%，BOM 与 DFM 报价跟着错
        geo = geom_build(spec["part"], dims_r, spec["process"])
        vol_mm3 = abs(geom_volume(geo))
        mass = round(vol_mm3 * MATERIALS[spec["material"]]["rho"] / 1e6, 2)
        engineering.append({
            **spec,
            "dims_mm": dims_r,
            "mass_g": mass,
            "volume_mm3": round(vol_mm3, 3),
            "make_or_buy": "make",
            "material_label": MATERIALS[spec["material"]]["label"],
            "assumptions": [
                "长度/宽度 = 标注件轴向像素 × 0.1945 mm/px（轮距 360mm 声明值）",
                ("截面统一 21×21 方管，便于同批加工" if spec["section"] == "square"
                 else f"第三维取名义值 {spec['thickness_mm']} mm"),
            ],
        })

    purchased = []
    cost = 0.0
    for item in PURCHASED:
        purchased.append({**item, "price_note": "参考价（未询价）", "lead_time_days": None})
        cost += item["qty"] * item["unit_price_cny"]

    # 自制板：打样 5 片总价作为参考；产品档案可用 pcb_board 覆盖板名/料号/单价
    pcb_row = {"ref": "PCB-ATLFC4", "name": "ATL-FC4 飞控板（自制打样）", "qty": 1,
               "spec": "60×45mm 2 层 ENIG", "source": "product-chain/pcb_build.py",
               "license": "CERN-OHL-P-2.0", "unit_price_cny": 120.0,
               "price_note": "参考价（5 片打样均摊，未询价）", "lead_time_days": None}
    pcb_row.update((pc_core.PROFILE or {}).get("pcb_board") or {})
    pcb_qty = int(pcb_row.get("qty") or 1)
    pcb_unit_price = float(pcb_row.get("unit_price_cny") or 0.0)
    purchased.append(pcb_row)
    cost += pcb_unit_price * pcb_qty

    total_mass = sum(e["mass_g"] for e in engineering)
    out = {
        "schema": "productchain/split@1",
        "generated_at": now_iso(),
        "project": project.get("project_id"),
        "scale_mm_per_px": round(SCALE_MM_PER_PX, 6),
        "appearance": appearance,
        "engineering": engineering,
        "purchased": purchased,
        "roles": roles,
        "totals": {
            "parts": len(parts),
            "appearance": len(appearance),
            "engineering": len(engineering),
            "purchased": len(purchased),
            "engineering_mass_g": round(total_mass, 1),
            "bom_cost_cny": round(cost, 2),
            "cost_note": "全部为参考价（未询价），不含模具费、加工费、运费与税",
        },
        "open_items": [
            "外观件只确定材料与合模分组，注塑模具费与分型面未出图",
            "工程件第三维为名义假设：单视角照片无法测量深度",
        ],
    }
    save_json(args.out, out)
    print(json.dumps({k: out["totals"][k] for k in
                      ("parts", "appearance", "engineering", "purchased",
                       "engineering_mass_g", "bom_cost_cny")}, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())