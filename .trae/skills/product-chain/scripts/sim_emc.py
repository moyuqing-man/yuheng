"""EMC / 暗室物理模拟（解析式，零依赖）。

做法：把“暗室”换成能算的东西，而不是假装测过。
  1. 屏蔽腔当矩形谐振腔：TE_mnp 模的截止频率，看机内开关谐波是否撞腔体谐振。
  2. 开孔/缝隙当孔径天线：SE = 20log10(λ / 2L)，看最大的孔缝能压多少 dB。
  3. 共模电流当短单极子：E = 1.26e-6 · f · I · L / r，换到 dBµV/m 与 CISPR 32 Class B 比。
  4. 线束当偶极子：300 mm 线的 λ/4 谐振落在 250 MHz，正好在限值带里。

边界：没有全波求解、没有暗室、没有 LISN；一切结论标 measured=false。
"""

from __future__ import annotations

import argparse
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import load_json, utf8_stdout
from sim_common import dump, finish, head, info_row, row, summarize, table

C0 = 3.0e8            # m/s
MU0 = 4e-7 * math.pi

# 设计输入：能追溯到 brief / split / pcb，改这里等于改假设
INPUTS = {
    "cavity_mm": {"value": [190.0, 90.0, 16.0],
                  "source": "body_frame 212.2×105 内缩 10 mm 壁厚 → 190×90；腔高取 16 mm（名义）"},
    "slot_mm": {"value": 10.0, "source": "上壳最大开孔/散热缝 10 mm（名义）"},
    "cm_current_ma": {"value": 5.0, "source": "未加措施时电机线共模电流 5 mA（典型量级）"},
    "cable_m": {"value": 0.30, "source": "机臂内电机线 300 mm"},
    "clock_mhz": {"value": 30.0, "source": "电调开关节点振铃主频 30 MHz（sim_build 同源）"},
    "measure_dist_m": {"value": 3.0, "source": "CISPR 32 Class B 常按 3 m 或 10 m 测，本机按 3 m 核算"},
    "twist_db": {"value": 12.0, "source": "双绞 + 加磁环实测经验衰减 8–15 dB 取 12"},
    "limit_30_230": {"value": 30.0, "source": "CISPR 32 Class B 30–230 MHz：30 dBµV/m @10 m"},
    "limit_230_1000": {"value": 37.0, "source": "CISPR 32 Class B 230–1000 MHz：37 dBµV/m @10 m"},
}


def dbuv(v_per_m: float) -> float:
    return 20.0 * math.log10(max(v_per_m, 1e-12) / 1e-6)


def limit_at_3m(dbuv_10m: float) -> float:
    """10 m 限值折算到 3 m：+20log10(10/3)。"""
    return dbuv_10m + 20.0 * math.log10(10.0 / 3.0)


def cavity_modes(a: float, b: float, d: float, n: int = 4) -> list:
    """矩形腔 TE_mnp 谐振频率（MHz），按频率取前 n 个。"""
    out = []
    for m in range(0, 4):
        for p in range(0, 4):
            for q in range(0, 4):
                if m + p + q == 0:
                    continue
                f = C0 / 2.0 * math.sqrt((m / a) ** 2 + (p / b) ** 2 + (q / d) ** 2)
                out.append({"mode": f"TE{m}{p}{q}", "mhz": f / 1e6})
    out.sort(key=lambda x: x["mhz"])
    return out[:n]


def build(pcb: dict) -> tuple:
    cav = [v / 1000.0 for v in INPUTS["cavity_mm"]["value"]]
    slot = INPUTS["slot_mm"]["value"] / 1000.0
    i_cm = INPUTS["cm_current_ma"]["value"] / 1000.0
    cable = INPUTS["cable_m"]["value"]
    f0 = INPUTS["clock_mhz"]["value"] * 1e6
    r = INPUTS["measure_dist_m"]["value"]
    checks = []

    modes = cavity_modes(cav[0], cav[1], cav[2], 4)
    f1 = modes[0]["mhz"]
    harm = [k for k in range(1, 12) if abs(k * f0 / 1e6 - f1) / f1 < 0.10]
    near = f"{harm[0]} 次谐波 {harm[0] * f0 / 1e6:.0f} MHz" if harm else "最近谐波均偏离 >10%"
    checks.append(row(
        "EMC-7", "EMC", "屏蔽腔一阶谐振与机内谐波",
        "f_mnp = (c/2)·√((m/a)²+(n/b)²+(p/d)²)",
        f"腔 {cav[0] * 1e3:.0f}×{cav[1] * 1e3:.0f}×{cav[2] * 1e3:.0f} mm → "
        f"{modes[0]['mode']} = {f1:.0f} MHz；{near}",
        f1, "MHz", "与主要谐波错开 ≥ 10%",
        not harm, "soft",
        ["按理想矩形空腔，未计内部线束、铜箔与介质加载；实际谐振会偏移 ±10%"],
        "INPUTS.cavity_mm + 腔模公式"))

    # 30 MHz 基频：孔径屏蔽 + 双绞磁环
    lam30 = C0 / f0
    se30 = max(0.0, 20.0 * math.log10(lam30 / (2.0 * slot)))
    e_raw30 = 1.26e-6 * f0 * i_cm * cable / r
    e_after30 = dbuv(e_raw30) - se30 - INPUTS["twist_db"]["value"]
    lim30 = limit_at_3m(INPUTS["limit_30_230"]["value"])
    checks.append(row(
        "EMC-8", "EMC", "30 MHz 共模发射（含屏蔽与双绞）",
        "E = 1.26e-6·f·I·L/r；E_after = E − SE − 12 dB",
        f"I={i_cm * 1e3:.1f} mA, L={cable * 1e3:.0f} mm, SE={se30:.1f} dB → "
        f"{dbuv(e_raw30):.1f} − {se30:.1f} − {INPUTS['twist_db']['value']:.0f} dB",
        e_after30, "dBµV/m", f"<= {lim30:.1f} dBµV/m（CISPR 32 B @3 m）",
        e_after30 <= lim30, "hard",
        ["短单极子模型要求 l << λ（300 mm vs 10 m，满足）", "未计地平面反射与机架耦合"],
        "INPUTS + 孔径屏蔽公式"))

    # 300 MHz（10 次谐波）：同一个缝就是大问题了
    f10 = 10 * f0
    lam300 = C0 / f10
    se300 = max(0.0, 20.0 * math.log10(lam300 / (2.0 * slot)))
    e_raw300 = 1.26e-6 * f10 * i_cm * cable / r
    e_after300 = dbuv(e_raw300) - se300 - INPUTS["twist_db"]["value"]
    lim300 = limit_at_3m(INPUTS["limit_230_1000"]["value"])
    checks.append(row(
        "EMC-9", "EMC", "300 MHz 谐波（孔径效率提升后）",
        "同上，f = 10·f0，L 不变",
        f"λ={lam300 * 100:.0f} cm, SE 仅 {se300:.1f} dB → "
        f"{dbuv(e_raw300):.1f} − {se300:.1f} − {INPUTS['twist_db']['value']:.0f} dB",
        e_after300, "dBµV/m", f"<= {lim300:.1f} dBµV/m",
        e_after300 <= lim300, "soft",
        ["10 次谐波幅值按基频等幅最不利假设，实际会低 10–20 dB",
         "整改优先级最高的是把 10 mm 缝改成蜂窝/导电衬垫"],
        "INPUTS + 孔径屏蔽公式"))

    lam1g = C0 / 1e9
    checks.append(row(
        "EMC-10", "EMC", "最大孔缝相对波长", "L <= λ/20 @1 GHz",
        f"L = {slot * 1e3:.0f} mm，λ/20 = {lam1g / 20 * 1e3:.1f} mm",
        slot * 1e3, "mm", f"<= {lam1g / 20 * 1e3:.1f} mm",
        slot <= lam1g / 20.0, "hard",
        ["只按最大单孔算，未计多孔阵列的叠加泄漏"], "INPUTS.slot_mm"))

    f_res = C0 / (4.0 * cable) / 1e6
    checks.append(info_row(
        "EMC-12", "EMC", "线束 λ/4 谐振", round(f_res, 1), "MHz",
        f"{cable * 1e3:.0f} mm 线在 λ/4 处谐振；落在 30–230 MHz 限值带内，"
        f"该频点发射会被放大而不是衰减",
        ["按自由空间单根线，未计机臂金属腔与邻近地线"],
        "INPUTS.cable_m"))

    lam30_all = C0 / 30e6
    checks.append(info_row(
        "EMC-11", "EMC", "近场/远场边界", round(lam30_all / (2 * math.pi), 2), "m",
        f"30 MHz 时 r = λ/2π = {lam30_all / (2 * math.pi):.2f} m < 3 m → 3 m 属远场，"
        f"可直接用远场限值；150 MHz 以上边界更近",
        ["远场判据按 r > λ/2π"], "INPUTS.measure_dist_m"))

    # ---------------- 整改复算（what-if，不是已改设计） ----------------
    slot2 = 5.0 / 1000.0
    cable2 = 0.15
    twist2 = 18.0
    se300b = max(0.0, 20.0 * math.log10(lam300 / (2.0 * slot2)))
    e_raw300b = 1.26e-6 * f10 * i_cm * cable2 / r
    e_after300b = dbuv(e_raw300b) - se300b - twist2
    checks.append(row(
        "EMC-13", "EMC", "整改复算：缝 10→5 mm + 线缆 300→150 mm + 磁环加强",
        "同上，L=5 mm、cable=150 mm、twist=18 dB",
        f"SE={se300b:.1f} dB、E_raw={dbuv(e_raw300b):.1f} → {e_after300b:.1f} dBµV/m",
        e_after300b, "dBµV/m", f"<= {lim300:.1f} dBµV/m",
        e_after300b <= lim300, "soft",
        ["这是**方案复算**，主模型与实物都没改；`requires_design_change=true`",
         "蜂窝网 / 导电衬垫的 5 mm 孔径、双绞+磁环 18 dB 都按供应商典型值取"],
        "本脚本 what-if",
        {"requires_design_change": True, "baseline_id": "EMC-9",
         "delta_db": round(e_after300b - e_after300, 1)}))

    meta = {
        "cavity_modes": modes, "shield_db_30mhz": round(se30, 1),
        "shield_db_300mhz": round(se300, 1),
        "e_raw_dbuv_30": round(dbuv(e_raw30), 1),
        "e_after_dbuv_30": round(e_after30, 1),
        "e_after_dbuv_300": round(e_after300, 1),
        "limit_dbuv_3m": {"30_230": round(lim30, 1), "230_1000": round(lim300, 1)},
        "e_after_dbuv_300_fix": round(e_after300b, 1),
        "remediation": {"slot_mm": 5.0, "cable_mm": 150.0, "twist_db": twist2},
        "cable_resonance_mhz": round(f_res, 1),
        "board_mm": (pcb.get("board") or {}).get("board_mm"),
    }
    return checks, meta


def render(checks, meta) -> str:
    lines = head("EMC / 暗室物理模拟", "productchain/emc@1", [
        "**没有暗室，也没有全波求解器**：本报告用腔模、孔径屏蔽与短单极子三套解析式做量级判断。",
        "结论只能用来决定“先改哪里”，不能用来宣称通过 CISPR 32 / FCC Part 15。",
        "真实认证必须：开阔场或半电波暗室 + LISN + 近场探头扫描 + 整机工作模式全覆盖。",
    ])
    lines += ["## 1. 判据表", ""] + table(checks)
    lines += ["", "## 2. 腔体谐振（前 4 阶）", "", "| 模式 | 频率 MHz |", "|---|---|"]
    for m in meta["cavity_modes"]:
        lines.append(f'| {m["mode"]} | {m["mhz"]:.0f} |')
    lines += ["", "## 3. 关键数字", "",
              f'- 30 MHz 孔径屏蔽效能 {meta["shield_db_30mhz"]} dB；'
              f'300 MHz 只剩 {meta["shield_db_300mhz"]} dB —— 缝在高频上等于没屏蔽。',
              f'- 30 MHz 共模发射：{meta["e_raw_dbuv_30"]} → 加措施后 '
              f'{meta["e_after_dbuv_30"]} dBµV/m，限值 {meta["limit_dbuv_3m"]["30_230"]}（3 m）。',
              f'- 300 MHz：加同样措施后仍有 {meta["e_after_dbuv_300"]} dBµV/m，'
              f'限值 {meta["limit_dbuv_3m"]["230_1000"]} —— 这是本机最可能过不去的点。',
              f'- 整改复算（EMC-13）：缝改 5 mm、电机线缩到 150 mm、磁环加到 18 dB 后为 '
              f'{meta["e_after_dbuv_300_fix"]} dBµV/m，能进限值；**主模型未改，属方案验证**。',
              f'- 线束 300 mm 的 λ/4 谐振 {meta["cable_resonance_mhz"]} MHz，'
              f'正好在限值带里，说明电机线必须双绞并缩短。',
              "", "## 4. 整改顺序（按性价比）", "",
              "1. 10 mm 长缝改蜂窝网或加导电衬垫，把最大孔径压到 ≤5 mm（高频 SE +6 dB）。",
              "2. 电机三相线双绞、缩短到 ≤150 mm，共模电流源直接降一半。",
              "3. 电调输入端加 π 型滤波 + 共模磁环，压开关谐波。",
              "4. 首件用近场探头在 30–1000 MHz 扫一遍，按实测峰值再决定是否加屏蔽罩。",
              "", "## 5. 明确没做的事", "",
              "- 无全波仿真：不做线束-腔体-天线联合求解，模态与耦合都是解析近似。",
              "- 无暗室实测：`measured=false`，不声称通过任何认证。",
              "- 无 LISN / 电流探头数据：共模电流是量级假设，不是实测值。"]
    return "\n".join(lines) + "\n"


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="EMC / 暗室物理模拟")
    ap.add_argument("--nominal", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--docs", default="")
    args = ap.parse_args()

    load_json(args.nominal)
    pcb = load_json(args.pcb)
    checks, meta = build(pcb)
    summary = summarize(checks, measured=False, note="腔模 + 孔径屏蔽 + 短单极子解析式；无暗室")
    payload = {"schema": "productchain/emc@1", "inputs": INPUTS, **meta,
               "checks": checks, "summary": summary}
    finish(args.out, "emc", payload, render(checks, meta), args.docs)
    print(dump({"summary": summary, "e_after_30": meta["e_after_dbuv_30"],
                "e_after_300": meta["e_after_dbuv_300"]}))
    return 0 if summary["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())