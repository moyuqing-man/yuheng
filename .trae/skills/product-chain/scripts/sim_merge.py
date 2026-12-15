"""把六份仿真报告合并成一份 SIMULATION.md（C10）。

原来交付包里是 SIMULATION.md + DFM.md + EMC.md + FEA.md 四份，接收方要翻四次。
这里保留各自的分册（便于单点返工），同时生成一份合并版 SIMULATION.md：
  1 气动/热/EMC/结构（sim_build 原文）
  2 DFM 与成本
  3 EMC / 暗室物理模拟
  4 结构等效分析（闭式解）
  5 结构有限元（梁单元 + 板单元）
  6 旋翼气动 CFD（BEMT + 涡管）
  7 统一边界声明（哪些是算的、哪些没做）

用法（chain.py 在 sim_build 之后调用）：
  python sim_merge.py --sim-dir work/atlas4/sim --out work/atlas4/sim
"""

from __future__ import annotations

import argparse
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import load_json, utf8_stdout

import sim_build
import sim_emc
import sim_fea
import sim_fem
import sim_solid
import sim_cfd
import sim_dfm
import sim_loop_spice
import sim_timing
import sim_rig


def demote(md: str, levels: int = 2) -> str:
    """把分册标题整体降级，避免合并后出现多个 h1，也避免章节号重复。"""
    prefix = "#" * levels
    out = []
    for line in md.splitlines():
        if line.startswith("## "):
            out.append(prefix + "## " + line[3:])
        elif line.startswith("# "):
            out.append(prefix + "# " + line[2:])
        else:
            out.append(line)
    return "\n".join(out)


def summary_rows(reports: dict, primary_name: str = "sim_report.json") -> list:
    lines = ["| 模块 | 判据文件 | hard | soft | info | 整体 | 口径 |", "|---|---|---|---|---|---|---|"]
    names = {"sim": ("主报告", "解析估算（零维/一维，measured=false）"),
             "dfm": ("DFM 与成本", "规则表（unquoted）"),
             "emc": ("EMC / 暗室", "腔模 + 孔径（measured=false）"),
             "fea": ("结构等效", "梁 + 板闭式解"),
             "fem": ("结构有限元", "梁单元 + 板单元（二维 FE，带网格收敛）"),
             "solid": ("三维实体有限元", "Hex8，三维应力"),
             "cfd": ("旋翼气动 CFD", "BEMT + 涡管 Biot–Savart（非 RANS）"),
             "loop_spice": ("buck 环路 SPICE 复算", "MNA+Newton+BE+AC（自建内核）"),
             "timing": ("总线时序", "SPI/USB 预算表（手册假设，未实测）"),
             "rig": ("实验台工具链", "标准基准 + 台架读数模型 + 家族标定 / 留出"),
             "fidelity": ("气动保真度三档", "L1 已算 / L2·L3 只出算例规格（未求解）")}
    for key, (label, scope) in names.items():
        r = reports.get(key) or {}
        s = r.get("summary") or {}
        if not s:
            continue
        ok = "pass" if s.get("pass") else "**fail**"
        fname = primary_name if key == "sim" else f"{key}_report.json"
        info = s.get("info_total")
        lines.append(f'| {label} | `{fname}` | {s.get("hard_pass")}/{s.get("hard_total")} | '
                     f'{s.get("soft_pass")}/{s.get("soft_total")} | '
                     f'{info if info is not None else "—"} | {ok} | {scope} |')
    return lines


# 边界声明按「本域实际跑了哪些模块」生成：没跑的模块不写，避免把旋翼口径贴到手持终端上
BOUNDARY = {
    "sim": "主报告 `{primary}`：零维/一维解析估算，公式、代入值与阈值逐条可复核；"
           "不是三维 FE、不是显式动力学、不是全波。",
    "dfm": "DFM 与成本是规则表 + 算术：`unquoted=true`，正式报价必须拿 Gerber/STEP 去询。",
    "emc": "EMC 是腔模 + 孔径 + 短单极子：`measured=false`，不能声称通过 CISPR 32 / FCC Part 15。",
    "fea": "结构闭式解（梁 + 板）只做量级校核，不含孔边应力集中与接触。",
    "fem": "二维有限元带网格收敛自检；三维实体网格、接触/塑性/疲劳未做。",
    "solid": "三维实体 Hex8 带网格收敛自检；材料非线性、螺钉预紧与跌落瞬态未做。",
    "cfd": "气动是 BEMT + 涡管，不是 RANS/LES；没有本项目桨的实测与风洞。",
    "loop_spice": "buck 环路用自建 SPICE 内核复算：没有 ngspice 器件库、温度/噪声与 LTE 自适应，"
                  "也没有实测 Bode。",
    "timing": "总线时序按手册参数做预算表，未用示波器实测。",
    "rig": "实验台是标准基准 + 台架读数模型 + 家族标定/留出，不是本项目实测。",
    "fidelity": "L2/L3 只出算例规格与预算，没有求解器、没有结果。",
}


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="合并仿真分册")
    ap.add_argument("--sim-dir", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--primary", default="sim_report.json",
                    help="主报告文件名（由域插件的 sim.primary.report 决定）")
    ap.add_argument("--require-all", action="store_true",
                    help="要求域内所有分册都存在（缺一份即 fail）")
    ap.add_argument("--title", default="仿真与工程分析（合并版）")
    ap.add_argument("--primary-md", default="",
                    help="主报告自带的 Markdown 分册（有则原文引用，不再重排）")
    args = ap.parse_args()

    sim_dir = os.path.abspath(args.sim_dir)
    reports = {}
    for key, fname in (("sim", args.primary), ("dfm", "dfm_report.json"),
                       ("emc", "emc_report.json"), ("fea", "fea_report.json"),
                       ("fem", "fem_report.json"), ("cfd", "cfd_report.json"),
                       ("timing", "timing_report.json"),
                       ("solid", "solid_report.json"),
                       ("loop_spice", "loop_spice_report.json"),
                       ("rig", "rig_report.json"),
                       ("fidelity", "aero_levels.json")):
        p = os.path.join(sim_dir, fname)
        reports[key] = load_json(p) if os.path.exists(p) else {}

    ran = [k for k in BOUNDARY if reports.get(k)]
    parts = [f"# {args.title}", "",
             "> 本文件把本产品域实际跑过的仿真分册合到一处（"
             + "、".join(ran) + "）；运行时未跑的模块不出现在这里，也不记为缺失。",
             "> 分册仍在各自的 `*.md`，SSOT 是各自的 `*_report.json`。",
             "> 一句总口径：**全部是解析估算、二维/三维有限元与自建算子，"
             "没有暗室实测、没有询价、没有实物验证**。",
             "", "## 0. 汇总", ""]
    parts += summary_rows(reports, args.primary)
    parts += [""]

    if reports.get("sim"):
        prim_md = os.path.join(sim_dir, args.primary_md) if args.primary_md else ""
        if prim_md and os.path.exists(prim_md):
            with open(prim_md, "r", encoding="utf-8") as fh:
                parts += ["## 1. 主报告（解析估算，原文引用）", "",
                          demote(fh.read()), ""]
        else:
            parts += ["## 1. 主报告（解析估算）", "",
                      demote(sim_build.render_markdown(reports["sim"])), ""]
    if reports.get("dfm"):
        parts += ["## 2. DFM 与成本", "",
                  demote(sim_dfm.render(reports["dfm"]["checks"], reports["dfm"])), ""]
    if reports.get("emc"):
        parts += ["## 3. EMC / 暗室物理模拟", "",
                  demote(sim_emc.render(reports["emc"]["checks"], reports["emc"])), ""]
    if reports.get("fea"):
        parts += ["## 4. 结构等效分析（闭式解）", "",
                  demote(sim_fea.render(reports["fea"]["checks"], reports["fea"])), ""]
    if reports.get("fem"):
        parts += ["## 5. 结构有限元（梁单元 + 板单元）", "",
                  demote(sim_fem.render(reports["fem"]["checks"], reports["fem"])), ""]
    if reports.get("cfd"):
        parts += ["## 6. 旋翼气动 CFD（BEMT + 涡管）", "",
                  demote(sim_cfd.render(reports["cfd"]["checks"], reports["cfd"])), ""]
    if reports.get("solid"):
        parts += ["## 6b. 三维实体有限元（Hex8）", "",
                  demote(sim_solid.render(reports["solid"])), ""]
    if reports.get("loop_spice"):
        parts += ["## 7. buck 环路 SPICE 复算（MNA + Newton + BE + AC）", "",
                  demote(sim_loop_spice.render(reports["loop_spice"])), ""]
    if reports.get("timing"):
        parts += ["## 8. 关键总线时序预算（SPI1 + USB FS）", "",
                  demote(sim_timing.render(reports["timing"]["checks"], reports["timing"])), ""]
    if reports.get("rig"):
        parts += ["## 8b. 实验台工具链（标准基准 + 风洞台/通用台）", "",
                  sim_rig.render_brief(reports["rig"]),
                  "> 详见 `RIG.md`：基准取自 ISA / ISO 376 / GUM；标定只用 fit 组，"
                  "跨家族用 holdout 检验；本项目桨未实测，只出预期读数与记录模板。仍是 BEMT，不是 RANS。", ""]
    if reports.get("fidelity"):
        F = reports["fidelity"]
        rows = ["| 档 | 方法 | 状态 | 目标容差 | 成本 |", "|---|---|---|---|---|"]
        for lv in F.get("levels") or []:
            rows.append(f'| {lv["id"]} | {lv["name"]} | {"已算" if lv["solved"] else "待算（未求解）"} | '
                        f'{lv["tolerance"]["ct_pct"]:.0f}%/{lv["tolerance"]["cp_pct"]:.0f}% | {lv["cost"]} |')
        parts += ["## 8c. 气动保真度三档（L1 BEMT / L2 RANS / L3 LES）", ""] + rows + [
            "", "> 详见 `AERO_LEVELS.md`（算例规格另见 `aero_L2_case.md` / `aero_L3_case.md`）："
                "三档同一套归一化口径，L2/L3 只出规格、预算与判据，**没有求解器、没有结果**。", ""]
        c = F.get("cases") or {}
        st = c.get("stl") or {}
        if c:
            fcnt = c.get("files") or {}
            parts += ["### 8c-1. 算例包（`sim/cases/`）", "",
                      f'- L2 `cases/L2/`：{fcnt.get("L2", 0)} 个文件；L3 `cases/L3/`：'
                      f'{fcnt.get("L3", 0)} 个文件（OpenFOAM v2312 字典 + 后处理脚本 + 名义桨叶 STL）；',
                      f'- 桨叶几何：{st.get("triangles", 0)} 三角面，'
                      f'{"水密" if st.get("closed") else "不水密"}，体积 {st.get("volume_mm3", 0):.0f} mm³；',
                      f'- `post_ct_cp.py --selftest`：L2 {"通过" if (c.get("selftest") or {}).get("L2") else "未通过"}、'
                      f'L3 {"通过" if (c.get("selftest") or {}).get("L3") else "未通过"}；',
                      "- 没跑过 blockMesh / snappyHexMesh / foamRun：能不能生成网格、能不能收敛，全部未知。", ""]

    parts += ["## 9. 统一边界声明", ""]
    for i, key in enumerate(ran, 1):
        parts.append(f"{i}. " + BOUNDARY[key].replace("{primary}", args.primary))
    parts += [f"{len(ran) + 1}. 未打印、未打样、未上电测波形、未做环境与可靠性试验：全部按 gap 记；"
              "报告里的 hard pass 只代表“按公式算得通”，不代表“实物已验证”。", ""]

    out_dir = os.path.abspath(args.out)
    os.makedirs(out_dir, exist_ok=True)
    path = os.path.join(out_dir, "SIMULATION.md")
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(parts) + "\n")

    present = [k for k, v in reports.items() if v]
    missing = [k for k, v in reports.items() if not v]
    ok = bool(reports.get("sim")) and all(
        (reports[k].get("summary") or {}).get("pass") for k in present)
    if args.require_all and missing:
        ok = False
    print(f'{{"merged": "{path}", "pass": {"true" if ok else "false"}, '
          f'"files": {len(present)}, "missing": {len(missing)}}}')
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())