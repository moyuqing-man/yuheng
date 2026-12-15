"""功能一致性测试记录：把固件、接线、电源、整机指标与验收项汇成一份可判定的记录。

输入：firmware_check.json / test_results.json / sim_report.json / loop_report.json /
      engineering_gate.json / spec.v2.json（缺省回退 spec.v1.json）
输出：test/functional_test.json + test/FUNCTIONAL_TEST.md

只把真实执行过的检查记为 executed；未上电、未试飞、无 3D 装配位置的项记为 pending，
并给出阈值与步骤，不伪装成实测通过。
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from datetime import datetime

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, save_json, utf8_stdout

REQUIRED_AC = ["AC-079", "AC-080", "AC-085", "AC-086", "AC-089",
               "AC-097", "AC-098", "AC-099", "AC-100"]


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def case(cid, name, kind, requirement, method, threshold, actual, unit,
         verdict, evidence, assumptions="") -> dict:
    return {
        "id": cid, "name": name, "kind": kind, "requirement": requirement,
        "method": method, "threshold": threshold, "actual": actual, "unit": unit,
        "verdict": verdict, "evidence": evidence, "assumptions": assumptions,
    }


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="功能一致性测试记录")
    ap.add_argument("--firmware", required=True, help="firmware_check.json")
    ap.add_argument("--host", required=True, help="test_results.json")
    ap.add_argument("--sim", required=True)
    ap.add_argument("--loop", required=True)
    ap.add_argument("--engineering", required=True)
    ap.add_argument("--spec", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--root", default="", help="项目根，用于写相对证据路径")
    args = ap.parse_args()

    root = os.path.abspath(args.root) if args.root else os.getcwd()
    fw = load_json(args.firmware)
    host = load_json(args.host)
    sim = load_json(args.sim)
    loop = load_json(args.loop)
    eng = load_json(args.engineering)
    spec = load_json(args.spec)
    out_dir = ensure_dir(args.out)

    fw_checks = {c["id"]: c for c in fw.get("checks") or []}
    host_cases = {c["id"]: c for c in host.get("cases") or []}
    derived = sim.get("derived") or {}
    loop_derived = loop.get("derived") or {}
    acceptance = {a.get("id"): a for a in spec.get("acceptance") or []}

    def host_pass(ids):
        return all(host_cases.get(i, {}).get("pass") for i in ids) and all(i in host_cases for i in ids)

    def host_value(cid, key="value"):
        return host_cases.get(cid, {}).get(key)

    ev_fwcheck = os.path.relpath(args.firmware, root).replace("\\", "/")
    ev_host = os.path.relpath(args.host, root).replace("\\", "/")
    ev_sim = os.path.relpath(args.sim, root).replace("\\", "/")
    ev_loop = os.path.relpath(args.loop, root).replace("\\", "/")
    ev_eng = os.path.relpath(args.engineering, root).replace("\\", "/")
    ev_spec = os.path.relpath(args.spec, root).replace("\\", "/")

    cases = []
    c1 = fw_checks.get("FC-01", {})
    cases.append(case("FT-01", "MCU 引脚映射与网表一致", "executed", "AC-097",
                      "firmware_check.py 解析 netlist.json 与 board_pins.h 逐网比对",
                      "22/22 焊盘一致，无缺失/多余", c1.get("value"), "signal",
                      "pass" if c1.get("pass") else "fail", ev_fwcheck,
                      "网表脚号为原理图级；封装脚号未核对"))
    c2 = fw_checks.get("FC-02", {})
    cases.append(case("FT-02", "连接器接线完整（含 NC 理由）", "executed", "AC-097",
                      "netlist 连接器脚位 → WIRING.md，NC 必须有理由",
                      "8 个连接器 / 35 个脚位 / 8 个 NC 全有记录",
                      f'{c2.get("value")}/8 连接器', "connector",
                      "pass" if c2.get("pass") else "fail", ev_fwcheck, ""))
    c3 = fw_checks.get("FC-04", {})
    cases.append(case("FT-03", "电源轨工作点（5V 反馈 / 3V3 裕量）", "executed", "AC-085",
                      "loop_report 直流工作点 + LDO 压差算术",
                      "5V 在 4.85–5.15 V；3V3 裕量 ≥1.3 V",
                      f'{loop_derived.get("vout_setpoint_v")} V / headroom '
                      f'{round(loop_derived.get("vout_setpoint_v", 0) - 3.3, 3)} V',
                      "V", "pass" if c3.get("pass") else "fail", ev_loop,
                      "AMS1117 压差取 1 A 最大 1.3 V（手册量级，未实测）"))

    cases.append(case("FT-04", "遥测帧 CRC / 往返 / 坏帧拒绝", "executed", "AC-098",
                      "主机单元测试 H01–H03：CRC16 已知向量、19 字节帧往返、单字节篡改",
                      "CRC 向量 0x29B1；往返误差 ≤0.01°；坏帧必须拒绝",
                      f'{sum(1 for i in ("H01", "H02", "H03") if host_pass([i]))}/3 通过',
                      "case", "pass" if host_pass(["H01", "H02", "H03"]) else "fail", ev_host, ""))
    cases.append(case("FT-05", "姿态阶跃超调", "executed", "AC-079",
                      "400 Hz 串级模型（角度 P=6.0，角速度 PID=2.5/12.0），0.2 rad 阶跃",
                      "超调 ≤20%", host_value("H04"), "%",
                      "pass" if host_pass(["H04"]) else "fail", ev_host,
                      "一阶角速度 plant（tau=50 ms），非台架频响"))
    cases.append(case("FT-06", "姿态阶跃稳定时间", "executed", "AC-079",
                      "同一模型，2% 误差带", "稳定时间 ≤1.0 s", host_value("H05"), "s",
                      "pass" if host_pass(["H05"]) else "fail", ev_host, ""))
    cases.append(case("FT-07", "混控饱和与差动符号", "executed", "AC-098",
                      "主机单元测试 H06–H07：饱和限幅、yaw/roll 差动方向",
                      "四路输出在 0.05–1.0；差动符号正确",
                      f'{sum(1 for i in ("H06", "H07") if host_pass([i]))}/2 通过',
                      "case", "pass" if host_pass(["H06", "H07"]) else "fail", ev_host, ""))
    cases.append(case("FT-08", "失效保护（低电 / 临界 / 失联 / 姿态）", "executed", "AC-080",
                      "主机单元测试 H08–H11：2 s 低电去抖、3.2 V 临界、0.5 s 失联、1 s 姿态发散",
                      "阈值与油门上限与 flight_config.h 一致",
                      f'{sum(1 for i in ("H08", "H09", "H10", "H11") if host_pass([i]))}/4 通过',
                      "case", "pass" if host_pass(["H08", "H09", "H10", "H11"]) else "fail",
                      ev_host, "阈值需台架用可调电源/遥控失联复现"))
    cases.append(case("FT-09", "解锁互锁与上锁清零", "executed", "AC-098",
                      "主机单元测试 H12–H13：油门/姿态/电压/失效保护互锁，上锁清积分",
                      "合法才解锁；非法全部拒绝；上锁积分归零",
                      f'{sum(1 for i in ("H12", "H13") if host_pass([i]))}/2 通过',
                      "case", "pass" if host_pass(["H12", "H13"]) else "fail", ev_host, ""))
    c5 = fw_checks.get("FC-05", {})
    cases.append(case("FT-10", "整机指标与方案目标一致", "executed", "AC-099",
                      "sim_report 解析估算：续航、重量、推重比、结温",
                      "续航 ≥25 min；质量 ≤1.35 kg；T/W ≥2；Tj ≤85 °C",
                      f'endurance {round(derived.get("endurance_min", 0), 2)} min, '
                      f'mass {(sim.get("inputs") or {}).get("mass_kg", {}).get("value")} kg, '
                      f'T/W {round(derived.get("tw", 0), 2)}, Tj {round(derived.get("tj_c", 0), 2)} °C',
                      "mixed", "pass" if c5.get("pass") else "fail", ev_sim,
                      "解析估算，非 FEA/CFD/实测"))
    eng_sum = eng.get("summary") or {}
    cases.append(case("FT-11", "工程件可制造性（上下文）", "executed", "AC-099",
                      "engineering_gate.json 六道门禁",
                      "9/9 PASS", f'{eng_sum.get("pass")}/{eng_sum.get("count")}',
                      "part", "pass" if eng_sum.get("pass_all") else "fail", ev_eng, ""))

    pending = [
        case("FT-P01", "上电与电源轨实测", "pending", "AC-085",
             "限流 100 mA 上电，万用表测 +5V / VDD33 / 3V3 纹波",
             "各轨在 ±5% 内；纹波 ≤50 mV", "—", "V", "pending",
             "docs/TUTORIAL.md（限流上电步骤）", "无实物板"),
        case("FT-P02", "IMU 静止零偏", "pending", "AC-085",
             "板静止 60 s，读 ICM-42688-P 角速度零偏",
             "零偏在 datasheet 范围（±0.5 dps 量级）", "—", "dps", "pending",
             "docs/TUTORIAL.md（IMU 校准步骤）", "无实物板与治具"),
        case("FT-P03", "悬停 / 低电返航 / 失联返航", "pending", "AC-080 / AC-089",
             "悬停 5 min；拉低电压触发返航；关遥控触发返航",
             "三项各有通过判据与原始日志；失效保护动作可复现", "—", "—", "pending",
             "docs/FUNCTIONAL_TEST.md", "未试飞"),
        case("FT-P04", "同层零件 AABB 间隙", "pending", "AC-086",
             "有 3D 装配位置后逐对计算同层 AABB 间隙",
             "≥0.5 mm，或写明允许接触", "—", "mm", "pending",
             "work/atlas4/parts/nominal.json", "名义件无装配位置，无法算 3D 间隙"),
        case("FT-P05", "台架频响与实机阶跃", "pending", "AC-079",
             "台架注入阶跃，记录角速度响应与相位裕度",
             "超调 ≤20%；相位裕度 ≥45°", "—", "—", "pending",
             "work/atlas4/firmware/include/flight_config.h", "仅主机参考模型，未在环"),
    ]

    host_sum = host.get("summary") or {}
    cases.append(case(
        "FT-12", "固件主机单元测试总览", "executed", "AC-100",
        "MSVC /std:c11 编译 flight_core.c + telemetry.c + host_tests.c 并运行",
        "≥10 例且 0 失败",
        f'{host_sum.get("pass", 0)}/{host_sum.get("cases", 0)}',
        "case", "pass" if host_sum.get("pass_all") else "fail", ev_host,
        "不是目标机在环"))

    coverage = []
    missing_cov = []
    for ac in REQUIRED_AC:
        refs = [c["id"] for c in cases + pending if ac in (c.get("requirement") or "")]
        if not refs:
            missing_cov.append(ac)
        coverage.append({
            "acceptance": ac,
            "criterion": (acceptance.get(ac) or {}).get("criterion"),
            "cases": refs,
            "executed": [r for r in refs if r.startswith("FT-") and not r.startswith("FT-P")],
            "pending": [r for r in refs if r.startswith("FT-P")],
            "status": "covered" if refs else "missing",
        })
    missing_ac = [ac for ac in REQUIRED_AC if ac not in acceptance]
    cases.append(case(
        "FT-13", "方案验收项覆盖", "executed", "AC-099",
        "把 spec 的固件/测试验收项逐条映射到测试用例",
        "9/9 验收项有 executed 或 pending 用例",
        f"{len(REQUIRED_AC) - len(missing_cov)}/{len(REQUIRED_AC)}",
        "acceptance", "pass" if not missing_cov and not missing_ac else "fail",
        ev_spec, f"missing_spec={missing_ac}"))

    executed = [c for c in cases if c["verdict"] != "pending"]
    fails = [c["id"] for c in executed if c["verdict"] != "pass"]
    pass_all = (bool(fw.get("pass")) and bool((host.get("summary") or {}).get("pass_all"))
                and not fails and not missing_cov and not missing_ac and len(executed) >= 10)
    report = {
        "schema": "productchain/functional-test@1",
        "generated_at": now_iso(),
        "scope": "固件/接线/电源/整机指标的脚本与主机测试；上电、台架、试飞未执行",
        "spec": os.path.abspath(args.spec),
        "summary": {
            "executed": len(executed),
            "pass": sum(1 for c in executed if c["verdict"] == "pass"),
            "fail": len(fails),
            "pending": len(pending),
            "coverage_required": len(REQUIRED_AC),
            "coverage_covered": len(REQUIRED_AC) - len(missing_cov),
            "coverage_missing": missing_cov,
            "missing_in_spec": missing_ac,
            "pass": pass_all,
        },
        "cases": cases,
        "pending": pending,
        "coverage": coverage,
        "notes": [
            "executed 只包含真实跑过的检查：网表比对、脚本算术、MSVC 主机单元测试。",
            "pending 是上电/台架/试飞/3D 装配位置相关项，已给阈值与步骤，未执行。",
            "主机测试不是目标机在环；阶跃来自参考模型，不替代台架频响。",
        ],
    }
    save_json(os.path.join(out_dir, "functional_test.json"), report)
    with open(os.path.join(out_dir, "FUNCTIONAL_TEST.md"), "w", encoding="utf-8") as f:
        render_md(f, report)

    print(json.dumps({"pass": pass_all, "summary": report["summary"],
                      "out": os.path.abspath(os.path.join(out_dir, "functional_test.json"))},
                     ensure_ascii=False))
    return 0 if pass_all else 1


def render_md(fp, report: dict) -> None:
    s = report["summary"]
    fp.write("# 功能一致性测试记录\n\n")
    fp.write(f"> 生成时间：{report['generated_at']}  \n")
    fp.write(f"> 范围：{report['scope']}  \n")
    fp.write(f"> 结论：executed {s['executed']} / pass {s['pass']} / fail {s['fail']}；"
             f"pending {s['pending']}；验收覆盖 {s['coverage_covered']}/{s['coverage_required']}；"
             f"总体 {'PASS' if s['pass'] else 'FAIL'}\n\n")
    fp.write("## 1. 已执行\n\n")
    fp.write("| ID | 用例 | 对应验收 | 阈值 | 实测 | 判定 |\n|---|---|---|---|---|---|\n")
    for c in report["cases"]:
        fp.write(f"| {c['id']} | {c['name']} | {c['requirement']} | {c['threshold']} | "
                 f"{c['actual']} {c['unit']} | {c['verdict']} |\n")
    fp.write("\n## 2. 待执行（有阈值与步骤，未实测）\n\n")
    fp.write("| ID | 用例 | 对应验收 | 阈值 | 方法 | 阻塞原因 |\n|---|---|---|---|---|---|\n")
    for c in report["pending"]:
        fp.write(f"| {c['id']} | {c['name']} | {c['requirement']} | {c['threshold']} | "
                 f"{c['method']} | {c['assumptions']} |\n")
    fp.write("\n## 3. 验收覆盖\n\n")
    fp.write("| 验收 | 判据 | 用例 | 状态 |\n|---|---|---|---|\n")
    for c in report["coverage"]:
        fp.write(f"| {c['acceptance']} | {c.get('criterion') or '—'} | "
                 f"{', '.join(c['cases']) or '—'} | {c['status']} |\n")
    fp.write("\n## 4. 诚实边界\n\n")
    for n in report["notes"]:
        fp.write(f"- {n}\n")


if __name__ == "__main__":
    raise SystemExit(main())