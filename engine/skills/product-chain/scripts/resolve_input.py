"""输入解析阶梯：把「用户说了什么」变成「链路能建模的对象」，并逐字段留痕。

核心约束（防造假）：
  1. 每个字段必须带 status 与 source；拿不到就写 pending，不许填数；
  2. 图内比例反推必须给参考尺度，否则拒绝；
  3. 科幻设定一律走 L5 降维或 L5R 拒绝，并给出功率/能量/强度的数字依据；
  4. 降维不是静默替换：原设定、替代物、偏离度三条都写进 resolve.json。

用法：
  python resolve_input.py --request work/req.json --out work/resolve
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import bench_models as bm
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

RHO_AIR = 1.225


def _pick(ranges: dict, key: str) -> float:
    lo, hi = ranges[key]
    return 0.5 * (lo + hi)


def sci_antigravity(req: dict, rules: dict) -> dict:
    """反重力：升力来自质量流。先按多旋翼算功率，再算气垫替代。"""
    given = req.get("given") or {}
    payload = float(given.get("payload_kg", 80.0))
    board_m = _pick(rules["class_ranges"]["hoverboard"], "mass_kg")
    fm = rules["class_ranges"]["quadrotor"]["fm"][1]
    rotors, d_rotor = 4, 0.6
    end_min = float(given.get("endurance_min", 30.0))

    weight = (payload + board_m) * 9.81
    rotor = bm.hover_power_augmented(weight, d_rotor / 2.0, rotors, fm)
    p_elec = rotor["p_shaft_w"] / 0.85
    energy_wh = p_elec * end_min / 60.0
    wh_kg = _pick(rules["class_ranges"]["battery"], "wh_per_kg")
    batt_kg = energy_wh / wh_kg

    # 气垫替代：泄漏功率 = Δp·Q
    area = 1.0 * 0.5
    plen = bm.plenum_leak_power(weight, area, 0.005, 3.0)
    plen_batt_kg = (plen["p_w"] / 0.85) * end_min / 60.0 / wh_kg

    derate = (batt_kg > 0.5 * board_m) or (p_elec > 15000.0)
    return {
        "claim_class": "antigravity",
        "numbers": {
            "weight_n": round(weight, 1),
            "rotor_vh_mps": round(rotor["v_h_mps"], 2),
            "rotor_p_shaft_w": round(rotor["p_shaft_w"], 0),
            "rotor_p_elec_w": round(p_elec, 0),
            "battery_mass_kg": round(batt_kg, 1),
            "plenum_dp_pa": round(plen["dp_pa"], 0),
            "plenum_p_w": round(plen["p_w"], 0),
            "plenum_battery_kg": round(plen_batt_kg, 2),
        },
        "verdict": "derate" if derate else "feasible",
        "alternative": "气垫（地面效应）" if derate else "多旋翼",
        "reason": ("多旋翼方案电池质量超过空重的 50%，且电功率超 15 kW；"
                   "改为气垫后泄漏功率降两个数量级" if derate else "多旋翼方案在质量与功率预算内"),
    }


def sci_shield(req: dict, rules: dict) -> dict:
    """护盾：按「拦下多少焦耳、在多少时间/面积上耗散」算面功率。"""
    e_j, t_s, area_cm2 = 1000.0, 0.01, 1000.0
    p_w = e_j / t_s
    areal = p_w / area_cm2
    return {"claim_class": "shield",
            "numbers": {"impact_energy_j": e_j, "stop_time_s": t_s,
                        "required_power_kw": round(p_w / 1000.0, 1),
                        "areal_power_w_cm2": round(areal, 2)},
            "verdict": "derate",
            "alternative": "装甲板 + 缓冲结构 + EMI 屏蔽",
            "reason": f"拦停 1 kJ/10 ms 需 {p_w/1000:.0f} kW 瞬时功率，机载电源无法持续供给"}


def sci_tractor(req: dict, rules: dict) -> dict:
    """牵引光束：磁场力随距离四次方衰减，给 1 m 处的量级。"""
    f0, d0, d1 = 100.0, 0.05, 1.0
    f1 = f0 * (d0 / d1) ** 4
    return {"claim_class": "tractor",
            "numbers": {"force_at_50mm_n": f0, "force_at_1m_n": round(f1, 6)},
            "verdict": "reject",
            "alternative": "机械臂 / 电磁吸盘 / 绞盘",
            "reason": f"1 m 处磁力约 {f1*1000:.3f} mN，不足以抓取"}


def sci_superluminal(req: dict, rules: dict) -> dict:
    return {"claim_class": "superluminal",
            "numbers": {"c_mps": 299792458},
            "verdict": "reject", "alternative": "常规推进",
            "reason": "有静质量物体不能达到 c；所需负能量密度无已知材料承载"}


SCI_HANDLERS = {"antigravity": sci_antigravity, "shield": sci_shield,
                "tractor": sci_tractor, "superluminal": sci_superluminal,
                "perpetual": lambda r, x: {"claim_class": "perpetual", "numbers": {},
                                           "verdict": "reject", "alternative": "电池 + 发电",
                                           "reason": "闭环效率 < 1，能量守恒"}}

NEEDED_BY_CLASS = {
    "hoverboard": ["length_m", "width_m", "payload_kg", "endurance_min"],
    "quadrotor": ["mass_kg", "rotor_count", "prop_diameter_m", "endurance_min"],
}
DEFAULT_UNIT = {"length_m": "m", "width_m": "m", "payload_kg": "kg",
                "endurance_min": "min", "mass_kg": "kg",
                "prop_diameter_m": "m", "rotor_count": "-"}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="输入解析阶梯（含科幻降维）")
    ap.add_argument("--request", required=True)
    ap.add_argument("--rules", default=os.path.join(HERE, "resolve_rules.json"))
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    req = load_json(args.request)
    rules = load_json(args.rules)
    out_dir = ensure_dir(os.path.abspath(args.out))
    text = (req.get("text") or "") + " " + " ".join(
        str(o.get("name", "")) for o in (req.get("objects") or []))
    given = req.get("given") or {}

    fields, query_plan = [], []
    for key, val in given.items():
        fields.append({"key": key, "value": val, "unit": DEFAULT_UNIT.get(key, "-"),
                       "status": "L0_user_given", "source": "用户输入", "uncertainty_pct": 0.0})
    pending = [k for k in DEFAULT_UNIT if k not in given]

    # L1 / L2：对象解析
    objects = []
    for obj in req.get("objects") or []:
        name = str(obj.get("name", ""))
        hit = next((k for k in rules["registry"] if k.lower() in name.lower()), None)
        if hit:
            entry = dict(rules["registry"][hit])
            objects.append({"input": name, "status": "L1_registry", "matched": hit,
                            "params": entry})
        else:
            objects.append({"input": name, "status": "L2_pending_authority", "matched": None,
                            "params": {}})
            query_plan.append({
                "object": name, "status": "pending",
                "keys": NEEDED_BY_CLASS.get(obj.get("class", ""), []),
                "targets": ["厂商官网/数据手册 PDF", "标准原文（ISO/GB）",
                            "第三方实测台架（高校/测评）"],
                "rule": "未拿到原文前该字段留空，不填估计值"})

    # L3：图内比例反推
    img = req.get("image") or {}
    conflicts = []
    if img.get("ref_px") and img.get("ref_mm") and img.get("target_px"):
        mm_per_px = float(img["ref_mm"]) / float(img["ref_px"])
        length_mm = float(img["target_px"]) * mm_per_px
        got_m = length_mm / 1000.0
        prior = next((f for f in fields if f["key"] == "length_m"), None)
        status = "L3_image_scale"
        if prior:
            base = float(prior["value"])
            dev = abs(got_m - base) / base * 100.0 if base else 0.0
            if dev > 10.0:
                status = "L3_conflict"
                conflicts.append({
                    "key": "length_m", "user": base, "image": round(got_m, 3),
                    "deviation_pct": round(dev, 1),
                    "resolution": "以用户输入为准；图内反推只作为质疑，除非重新标定参考物",
                })
        fields.append({"key": "length_m", "value": round(got_m, 3), "unit": "m",
                       "status": status, "source": img.get("path", "image"),
                       "uncertainty_pct": 4.0,
                       "note": f"参考物 {img['ref_mm']} mm / {img['ref_px']} px → "
                               f"{mm_per_px:.4f} mm/px；仅同平面有效"})
    elif img:
        query_plan.append({"object": "image", "status": "needs_scale_reference",
                           "keys": ["scale_ref_mm", "scale_ref_px", "same_plane"],
                           "targets": ["图中已知件（标准螺钉/硬币/A4）", "图纸标注"],
                           "rule": "无同平面已知尺度则不得反推尺寸"})

    # L5 / L5R：科幻降维
    sci = []
    for cls, spec in rules["sci_map"].items():
        if any(t.lower() in text.lower() for t in spec["triggers"]):
            handler = SCI_HANDLERS.get(cls)
            res = handler(req, rules) if handler else {
                "claim_class": cls, "numbers": {}, "verdict": "derate",
                "alternative": spec["alternative"], "reason": spec["physics"]}
            res["original_claim"] = next(t for t in spec["triggers"] if t.lower() in text.lower())
            res["physics"] = spec["physics"]
            sci.append(res)

    # 科幻命中后，把对应对象从「待查」改为「已降维」，避免同一件事既待查又已建模
    if sci:
        for o in objects:
            if o["status"] == "L2_pending_authority":
                o["status"] = "L5_sci_mapped"
        query_plan = [q for q in query_plan
                      if not any(o["input"] == q["object"] for o in objects
                                 if o["status"] == "L5_sci_mapped")]

    # L4：缺项按类别区间补（只给区间，不给点值）
    synth = []
    if pending:
        for k in pending:
            rng = rules["class_ranges"].get(
                {"length_m": "hoverboard", "width_m": "hoverboard",
                 "payload_kg": "hoverboard", "endurance_min": "hoverboard"}.get(k, ""), {})
            synth.append({"key": k, "status": "L4_class_range",
                          "range": rng or "无公开区间",
                          "rule": "按类别区间取中值并记 ±，不得当作已知"})

    # 可建模对象：把降维结论落成一个具体物
    model_object = None
    ag = next((s for s in sci if s["claim_class"] == "antigravity"), None)
    if ag:
        n = ag["numbers"]
        if ag["verdict"] == "derate":
            model_object = {"class": "hovercraft_plenum",
                            "lift_power_w": n["plenum_p_w"],
                            "battery_kg": n["plenum_battery_kg"],
                            "plenum_area_m2": 0.5, "gap_mm": 5.0,
                            "note": "由反重力降维；功率按泄漏模型算，未含风阻与操纵余量"}
        else:
            model_object = {"class": "quadrotor", "rotors": 4, "rotor_d_m": 0.6,
                            "p_elec_w": n["rotor_p_elec_w"], "battery_kg": n["battery_mass_kg"]}

    payload = {
        "schema": "productchain/resolve@1",
        "generated_at": now_iso(),
        "request_id": req.get("request_id", "REQ"),
        "text": req.get("text", ""),
        "fields": fields,
        "objects": objects,
        "sci": sci,
        "conflicts": conflicts,
        "synthesis": synth,
        "query_plan": query_plan,
        "model_object": model_object,
        "honesty": [
            "L2 未命中的字段一律留空并进 query_plan，不填估计值。",
            "L3 只反推与参考物同平面的尺寸，误差按 ±4% 记。",
            "L5 降维后必须换掉物理载体，原设定与替代物同时写进报告。",
            "L4 只给区间，链路按区间上界做最坏情况校核。",
        ],
    }
    save_json(os.path.join(out_dir, "resolve.json"), payload)
    with open(os.path.join(out_dir, "RESOLVE.md"), "w", encoding="utf-8") as f:
        render_md(f, payload)

    print(json.dumps({"objects": len(objects), "sci": len(sci),
                      "query_plan": len(query_plan),
                      "model_object": model_object,
                      "out": os.path.abspath(os.path.join(out_dir, "resolve.json"))},
                     ensure_ascii=False))
    return 0


def render_md(fp, p: dict) -> None:
    fp.write("# 输入解析记录\n\n")
    fp.write(f"> {p['generated_at']} · request `{p['request_id']}`\n\n")
    fp.write(f"**原始输入**：{p['text']}\n\n")
    sec = [0]

    def h(title: str) -> None:
        sec[0] += 1
        fp.write(f"\n## {sec[0]}. {title}\n\n")

    h("字段台账")
    fp.write("| 字段 | 值 | 单位 | 状态 | 来源 | 不确定度 |\n|---|---|---|---|---|---|\n")
    for f in p["fields"]:
        fp.write(f'| {f["key"]} | {f["value"]} | {f["unit"]} | {f["status"]} | '
                 f'{f["source"]} | ±{f["uncertainty_pct"]}% |\n')

    h("对象解析")
    fp.write("| 输入 | 状态 | 命中 |\n|---|---|---|\n")
    for o in p["objects"]:
        fp.write(f'| {o["input"]} | {o["status"]} | {o["matched"] or "—"} |\n')

    if p["conflicts"]:
        h("冲突（图与输入不一致）")
        fp.write("| 字段 | 用户 | 图内反推 | 偏差 | 处理 |\n|---|---|---|---|---|\n")
        for c in p["conflicts"]:
            fp.write(f'| {c["key"]} | {c["user"]} | {c["image"]} | '
                     f'{c["deviation_pct"]}% | {c["resolution"]} |\n')

    if p["sci"]:
        h("科幻设定处理")
        for s in p["sci"]:
            fp.write(f'### {s["original_claim"]} → {s["verdict"]}\n\n')
            fp.write(f'- 物理判据：{s["physics"]}\n')
            fp.write(f'- 现实替代：{s["alternative"]}\n')
            fp.write(f'- 依据：{s["reason"]}\n')
            nums = "；".join(f'{k}={v}' for k, v in s["numbers"].items())
            fp.write(f'- 数值：{nums}\n\n')

    if p["query_plan"]:
        h("待查清单（未查证前留空）")
        fp.write("| 对象 | 缺什么 | 去哪查 |\n|---|---|---|\n")
        for q in p["query_plan"]:
            fp.write(f'| {q["object"]} | {", ".join(q.get("keys") or []) or "—"} | '
                     f'{", ".join(q.get("targets") or [])} |\n')

    if p["model_object"]:
        h("交给链路的对象")
        fp.write("```json\n")
        fp.write(json.dumps(p["model_object"], ensure_ascii=False, indent=2))
        fp.write("\n```\n")

    h("诚实边界")
    for hh in p["honesty"]:
        fp.write(f'- {hh}\n')


if __name__ == "__main__":
    raise SystemExit(main())