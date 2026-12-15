"""教学步骤生成：把图纸、门禁、BOM、仿真变成可照着做的步骤清单。

交付的是“教学步骤”，不是动画：每一步都给 操作 / 判据 / 失败处理 / 依据文件。
明确不包含打印与试飞（本包未打印、未试飞），也不假装有实测数据：
实测栏留空，由执行人填写，判据来自图纸尺寸、门禁结论与解析仿真。
"""

from __future__ import annotations

import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

PROCESS_NOTES = {
    "cnc_aluminum": {
        "params": [("设备", "三轴 CNC，φ6 三刃立铣开粗、φ3 精修"),
                   ("切削", "切深 ≤0.5 mm/刀，转速 8000–12000 rpm"),
                   ("公差", "外形 ±0.1 mm，孔位 ±0.05 mm"),
                   ("后处理", "去毛刺 + 倒角 0.3，必要时阳极氧化")],
        "inspect": ["卡尺量长宽厚（图纸名义值 ±0.1）", "平台上看贴合，塞尺 0.1 mm 不进",
                    "螺纹孔用通止规检查"],
        "note": "铝件加工前先出 STEP，别用 STL 直接编程；STL 只做外形确认。",
    },
    "sls": {
        "params": [("设备", "SLS PA12，层厚 0.10 mm"),
                   ("限制", "最小壁厚 1.2 mm，最小孔 1.5 mm"),
                   ("公差", "±0.15 mm（Z 向 ±0.2）"),
                   ("后处理", "清粉 + 喷砂；螺纹处留 0.2 mm 余量攻丝")],
        "inspect": ["卡尺量关键尺寸", "目视无未熔粉、无翘曲", "装配孔先试插再压入"],
        "note": "尼龙件吸湿，装配前 80 °C 干燥 2 h（若环境湿度 >60%）。",
    },
    "injection": {
        "params": [("设备", "注塑 PC，模温 90–110 °C"),
                   ("限制", "壁厚 1.8–2.2 mm，脱模斜度 ≥1°"),
                   ("分型", "分型面走最大投影轮廓"),
                   ("外观", "外观面不做顶针印")],
        "inspect": ["首件全尺寸", "分型面飞边 ≤0.05 mm", "卡扣插拔 50 次无裂纹"],
        "note": "本包只有外观方案，没有模具图；开模前必须补分型面与浇口设计。",
    },
}

FAULT_ROWS = [
    ("上电无反应", "电池未插到位 / XT60 虚焊", "万用表量电池端与板端电压", "重新压接并补焊，限流上电复测"),
    ("5V 轨偏低", "BEC 过载或短路", "限流 0.5 A 上电，摸器件温度", "断开负载逐路排查，勿强行上电"),
    ("电机转向错", "电调信号线序 / 桨装反", "无桨低速测试，看转向", "对调任意两根相线或改参数"),
    ("解锁后自旋", "桨向与电机转向不匹配", "核对 CW/CCW 与安装位置", "按对角同向原则重装桨"),
    ("悬停漂移", "加速度计/指南针未校准", "看地面站姿态角与罗盘干扰值", "重新校准，远离金属台面"),
    ("振动超标", "桨不平衡 / 机臂松动", "看振动 RMS 与频谱峰值", "做动平衡，按扭矩复紧机臂"),
    ("续航明显偏短", "电池老化 / 悬停油门偏高", "记录悬停电流与单节电压", "换电池；核对整机重量是否超 1.35 kg"),
    ("图传卡顿", "天线遮挡 / 同频干扰", "换信道、改天线朝向", "拉开距离重测，避免天线贴金属"),
]


def fmt(v, nd=2):
    try:
        return f"{float(v):.{nd}f}"
    except Exception:
        return str(v)


def nfmt(v, nd=2):
    """数值格式化；取不到值时给占位符，绝不编数字。"""
    try:
        return f"{float(v):.{nd}f}"
    except Exception:
        return "—"


def rel_path(path: str) -> str:
    """写成相对当前目录的形式，教程里可以直接照抄。"""
    try:
        return os.path.relpath(path, os.getcwd()).replace("\\", "/")
    except Exception:
        return path


def script_rel(name: str) -> str:
    return rel_path(os.path.join(os.path.dirname(os.path.abspath(__file__)), name))


def load_special(sim_dir: str) -> dict:
    """三份专项报告与 sim_report.json 同目录；缺文件时给空 dict，教程降级为占位符。"""
    out = {}
    for stem in ("dfm", "emc", "fea", "fem", "cfd"):
        p = os.path.join(sim_dir, f"{stem}_report.json")
        out[stem] = load_json(p) if os.path.exists(p) else {}
    return out


def check_val(rep: dict, cid: str, key: str = "value", default="—"):
    for c in rep.get("checks") or []:
        if c.get("id") == cid:
            return c.get(key, default)
    return default


def first_num(s):
    """从 "<= 184 MPa（屈服 276 / SF 1.5）" 这类限值字符串里取出主阈值。"""
    try:
        return float(str(s).strip().lstrip("<>= ").split()[0])
    except Exception:
        return None


def build(split, project, spec, eng, pcb, step, sim, sim_dir="", pr=None) -> tuple:
    pr = pr or {}
    prs = pr.get("summary") or {}
    print_parts = pr.get("parts") or []
    el = split["engineering"]
    pu = split["purchased"]
    totals = split["totals"]
    sim_checks = {c["id"]: c for c in sim.get("checks", [])}
    derived = sim.get("derived", {})
    bolt = None
    base = os.path.join(os.path.dirname(os.path.abspath(ENG_PATH)), "parts")
    for entry in eng.get("parts", []):
        rep_path = os.path.join(base, entry.get("report") or "")
        if rep_path and os.path.exists(rep_path):
            rep = load_json(rep_path)
            for c in rep.get("calculations", []):
                if c.get("type") == "bolt_preload":
                    bolt = c
                    break
        if bolt:
            break
    preload = bolt["result"] if bolt else None
    torque = round(0.2 * preload * 3.0 / 1000.0, 2) if preload else None
    envelope = (step.get("summary") or {}).get("envelope_mm") or []

    # 五个专项仿真（DFM / EMC / FEA / FEM / CFD）与 sim_report.json 同目录
    special = load_special(sim_dir) if sim_dir else {}
    dfm_rep, emc_rep, fea_rep, fem_rep, cfd_rep = (
        special.get(k) or {} for k in ("dfm", "emc", "fea", "fem", "cfd"))
    dsum = dfm_rep.get("summary") or {}
    esum = emc_rep.get("summary") or {}
    fsum = fea_rep.get("summary") or {}
    fem_sum = fem_rep.get("summary") or {}
    cfd_sum = cfd_rep.get("summary") or {}
    fem_plate = fem_rep.get("plate") or {}
    fem_arm = fem_rep.get("arm") or {}
    cfd_d = cfd_rep.get("derived") or {}
    panel = dfm_rep.get("panel") or {}
    sheet = panel.get("sheet") or []
    sheet_txt = (f"{fmt(sheet[0], 0)}×{fmt(sheet[1], 0)} mm"
                 if isinstance(sheet, list) and len(sheet) == 2 else "—")
    lim3m = emc_rep.get("limit_dbuv_3m") or {}
    sim_rel = rel_path(sim_dir) if sim_dir else "work/atlas4/sim"
    run_rel = rel_path(os.path.dirname(os.path.abspath(sim_dir))) if sim_dir else "work/atlas4"
    nom_rel = f"{run_rel}/parts/nominal.json"
    pcb_rel = f"{run_rel}/pcb/pcb_build.json"
    e30 = check_val(emc_rep, "EMC-8")
    e300 = check_val(emc_rep, "EMC-9")
    lim30, lim300 = lim3m.get("30_230"), lim3m.get("230_1000")
    over300 = (float(e300) - float(lim300)) if isinstance(e300, float) and isinstance(lim300, float) else None
    lim_fea1 = first_num(check_val(fea_rep, "FEA-1", "limit"))
    lim_fea2 = first_num(check_val(fea_rep, "FEA-2", "limit"))
    lim_fea5 = first_num(check_val(fea_rep, "FEA-5", "limit"))
    lim_aperture = first_num(check_val(emc_rep, "EMC-10", "limit"))
    e_fix = check_val(emc_rep, "EMC-13")
    lim_fix = first_num(check_val(emc_rep, "EMC-13", "limit"))

    lines = []
    A = lines.append
    A("# Atlas-4 装配与调试教学（v1）")
    A("")
    A("> 这份文档教“怎么做、怎么判断做对了”，不教“看动画”。每一步都给了判据与失败处理，")
    A("> 判据来自图纸名义尺寸、partgate 门禁与解析仿真；实测空格由执行人填写。")
    A("")
    A("**本包没有做的事（先看清楚再动手）**：")
    A("")
    A("- 没有打印、没有加工、没有打样：STL/STEP 与 Gerber 是“可下单文件”，不是已完成的实物。")
    A("- 没有试飞：所有飞行相关判据只到地面系留与台架测试，空中测试必须由持证飞手另行组织。")
    A("- 没有认证：EMC / 无线电 / 适航均为 gap，不能对外声称通过。")
    A("- 第 16–18 章补了切片实打、打样上电、实测判据的**步骤与记录表**；"
      "本包仍未执行，表内实测值为空。")
    A("")
    A("三条红线：**无桨上电**、**限流上电**、**未称重未校准不飞**。")
    A("")

    A("## 1 教学对象与先修")
    A("")
    A("| 角色 | 需要先会 | 在本教程里负责 |")
    A("|---|---|---|")
    A("| 结构 | 看懂三视图、会用卡尺与扭矩起子 | 第 4–5 节：加工检验与结构装配 |")
    A("| 电气 | 会用万用表、能限流上电 | 第 6 节：上电与电源轨 |")
    A("| 飞手 | 会地面站、会做罗盘校准 | 第 7–8 节：固件校准与地面判据 |")
    A("")
    A("## 2 工具与耗材")
    A("")
    A("| 类别 | 项目 | 规格 / 用途 |")
    A("|---|---|---|")
    A("| 量具 | 数显卡尺 150 mm | 量名义尺寸，分辨率 0.01 mm |")
    A("| 量具 | 塞尺 0.05–1.0 mm | 查贴合与共面 |")
    A("| 工具 | 扭矩起子 0.5–3 N·m | 机臂与上壳螺钉 |")
    A("| 工具 | 恒流源 / 限流电源 0–30 V 5 A | 首板上电，限流 0.5 A |")
    A("| 工具 | 万用表 | 通断、电压、电流 |")
    A("| 耗材 | M3×10 沉头螺钉 ×16、M3 自锁螺母 ×16 | 见 BOM |")
    A("| 耗材 | 螺纹胶（中强度） | 防松，勿用在尼龙件 |")
    A("| 软件 | 切片 / 编程软件、地面站 | STL 切片；STEP 进 CAM |")
    A("")

    A("## 3 物料清点（对着 BOM 点一遍）")
    A("")
    A(f'- 自制工程件 **{len(el)}** 件，外购件 **{len(pu)}** 项，BOM 合计 **¥{fmt(totals["bom_cost_cny"], 1)}**'
      f'（{totals.get("cost_note", "参考价")}）。')
    A(f'- 装配包络（STEP 回读）：**{envelope[0] if envelope else "—"} × '
      f'{envelope[1] if len(envelope) > 1 else "—"} × {envelope[2] if len(envelope) > 2 else "—"} mm**。')
    A("")
    A("| 件号 | 名称 | 材料 / 工艺 | 尺寸 (mm) | 数量 | 检验要点 |")
    A("|---|---|---|---|---|---|")
    for p in el:
        dims = "×".join(fmt(x, 1) for x in p["dims_mm"])
        A(f'| {p["part"]} | {p["label"]} | {p["material_label"]} / {p["process"]} | {dims} | 1 | '
          f'{PROCESS_NOTES.get(p["process"], {}).get("inspect", ["按图检验"])[0]} |')
    for q in pu:
        A(f'| {q["ref"]} | {q["name"]} | {q["spec"]} | — | {q["qty"]} | 外观无破损、型号无误 |')
    A("")
    A("清点不通过就不进入下一步：缺件、错件、尺寸超差都要回到采购/加工，不允许“先装上再说”。")
    A("")

    A("## 4 加工与打印参数（下单前照抄）")
    A("")
    groups = {}
    for p in el:
        groups.setdefault(p["process"], []).append(p)
    for proc, parts in groups.items():
        note = PROCESS_NOTES.get(proc, {})
        A(f'### 4.{list(groups).index(proc) + 1} {proc}（{len(parts)} 件）')
        A("")
        A("| 参数 | 取值 |")
        A("|---|---|")
        for name, val in note.get("params", []):
            A(f'| {name} | {val} |')
        A("")
        A("| 件号 | 材料 | 关键尺寸 | 后处理 |")
        A("|---|---|---|---|")
        for p in parts:
            dims = "×".join(fmt(x, 1) for x in p["dims_mm"])
            A(f'| {p["part"]} | {p["material_label"]} | {dims} | '
              f'{"去毛刺/倒角" if proc == "cnc_aluminum" else "清粉/喷砂"} |')
        A("")
        A(f'> {note.get("note", "")}')
        A("")
    A("打印/加工完成后按第 3 节的检验要点逐件签字；**未检验的件不许进装配**。")
    A("")

    A("## 5 结构装配（7 步）")
    A("")
    if preload:
        A(f'- M3 8.8 预紧力 **{fmt(preload, 0)} N**（partgate 螺栓校核），'
          f'对应拧紧扭矩 **约 {torque} N·m**（K=0.2 干摩擦）。')
    else:
        A("- 预紧力未取到，按 M3 8.8 常规 1.2 N·m 执行并记录。")
    A("")
    A("| 步骤 | 操作 | 判据 | 失败处理 |")
    A("|---|---|---|---|")
    steps = [
        ("1", "底盘承接板上台面，装入 4 个 M3 螺母座", "螺母座压到底，无毛刺、无歪斜", "毛刺用锉刀修；歪斜的换件"),
        ("2", "四条机臂插入底盘方槽，先手拧 M3×10 定位",
         "机臂与槽贴合，塞尺 0.1 mm 不进", "贴合不良先查槽口毛刺与机臂直线度"),
        ("3", "对角线顺序预紧到规定扭矩", f"扭矩 {torque if torque else 1.2} N·m，对角线两轮到位",
         "过扭矩会压塌铝件，超差即换件重装"),
        ("4", "装左右起落架腿与脚垫", "四脚共面 ≤0.5 mm（塞尺 + 平台）", "调脚垫厚度或修腿端面"),
        ("5", "飞控板用减震球固定，USB 口朝机尾", "板面水平（气泡仪居中），减震球无扭曲", "重装减震球，检查螺钉长度不顶板"),
        ("6", "接四路电调、图传与电源线，走机臂内侧线槽", "线束不外露、不磨机臂、不压桨根", "重新走线，加扎带固定"),
        ("7", "合上壳（卡扣 + 2 颗沉头螺钉），装桨", "分缝均匀 ≤0.3 mm；桨向 CW/CCW 正确", "分缝不均查卡扣与壳体翘曲"),
    ]
    for row in steps:
        A("| " + " | ".join(row) + " |")
    A("")
    A("装配完成后整机称重并记录：判据 **≤1.35 kg**（brief §3）。超重先减上壳壁厚或换短螺钉，")
    A("不允许直接把指标改大。")
    A("")

    A("## 6 电气装配与首板上电（无桨）")
    A("")
    A("| 步骤 | 操作 | 判据 | 失败处理 |")
    A("|---|---|---|---|")
    elec = [
        ("1", "目视检查焊点、连锡、元件方向", "无连锡、无立碑、极性正确", "返修后重新目视"),
        ("2", "万用表量 VCC–GND 通断", "不短路（>10 kΩ）", "有短路先找锡渣，不得上电"),
        ("3", "限流 0.5 A、12 V 上电", "电流 <50 mA，无器件发热", "立即断电，摸发热点定位"),
        ("4", "量 5 V / 3.3 V 电源轨", "5 V ±5%、3.3 V ±5%", "查 BEC 反馈电阻与负载"),
        ("5", "插 USB 连地面站", "能识别、能读传感器", "换线换口，查晶振与固件"),
        ("6", "加速度计/陀螺自检", "静止时角速度 <2 °/s，倾角与台面一致", "重新校准；仍漂移则换 IMU"),
    ]
    for row in elec:
        A("| " + " | ".join(row) + " |")
    A("")
    A(f'- 板级判据来自 spec `TST-111`；板子为 {pcb.get("board", {}).get("board_mm", ["—", "—"])[0]}×'
      f'{pcb.get("board", {}).get("board_mm", ["—", "—"])[1]} mm 两层板，'
      f'DFM {len(pcb.get("dfm_violations", []))} 违规。')
    A("- 上电顺序：先限流、再满流；先无桨、再装桨。任何时候冒烟先断电再分析。")
    A("")

    A("## 7 固件烧录与校准")
    A("")
    A("| 步骤 | 操作 | 判据 | 失败处理 |")
    A("|---|---|---|---|")
    fw = [
        ("1", "烧录飞控固件（对应机型：四旋翼 X 型）", "版本号与发布记录一致", "烧录失败查 BOOT 引脚与串口"),
        ("2", "设置桨向：对角同向、相邻反向", "地面站电机测试图与实物一致", "改映射或对调相线"),
        ("3", "遥控器行程与通道映射", "四通道行程 -100%~+100%，无反向", "改通道反向设置"),
        ("4", "加速度计校准（水平台面）", "倾角误差 <1°", "远离振动源重校"),
        ("5", "指南针校准（远离金属）", "干扰值 <30%，三轴模长一致", "换位置重校，检查走线"),
        ("6", "设置失控保护、低电告警、返航高度", "断电遥控后能进入失控保护", "重设并复测"),
    ]
    for row in fw:
        A("| " + " | ".join(row) + " |")
    A("")
    A("校准数据必须保存一份到地面站配置文件，并记录固件版本号；换固件要重校。")
    A("")

    A("## 8 地面判据与首飞前检查（不含试飞）")
    A("")
    A("| 项目 | 方法 | 判据 | 不通过怎么办 |")
    A("|---|---|---|---|")
    ground = [
        ("四脚共面", "平台 + 塞尺", "≤0.5 mm", "修脚垫/腿端面"),
        ("机臂紧固", "扭矩起子复检", "全部达到规定扭矩", "按对角线顺序复紧"),
        ("整机重量", "电子秤", "≤1.35 kg", "减重：上壳壁厚、螺钉、线束"),
        ("悬停电流（系留）", "限流源读电流", f'≤{fmt(derived.get("current_hover_a", 0) * 1.15, 1)} A（估算值 +15%）',
         "查桨向、电机、电池内阻"),
        ("振动 RMS", "地面站日志", "≤0.3 g（工程经验值）", "桨动平衡、复紧机臂"),
        ("GPS 星数", "地面站", "≥12 颗，HDOP <1.0", "换开阔地重测"),
        ("罗盘干扰", "地面站", "<30%", "远离金属、改走线"),
        ("失控保护", "关遥控器", "5 s 内进入保护", "重设参数并复测"),
        ("图传距离", "空旷地拉距", "≥500 m（地面）", "换天线/信道"),
    ]
    for row in ground:
        A("| " + " | ".join(row) + " |")
    A("")
    A("> 空中测试（悬停 30 s、航线、返航）不在本包范围：本包未试飞，也没有试飞数据。")
    A("> 真要飞，必须由持证飞手在封闭场地按当地法规组织，并把实测值填回 `TST-141`。")
    A("")

    A("## 9 故障排查")
    A("")
    A("| 现象 | 可能原因 | 检查 | 处置 |")
    A("|---|---|---|---|")
    for row in FAULT_ROWS:
        A("| " + " | ".join(row) + " |")
    A("")

    A("## 10 关键数字，学员要能自己复算")
    A("")
    A("| 量 | 值 | 怎么来的 |")
    A("|---|---|---|")
    aero = sim_checks.get("AERO-3", {})
    A(f'| 悬停续航 | {fmt(derived.get("endurance_min", 0), 1)} min | '
      f'`{aero.get("formula", "")}`，代入 {aero.get("substitution", "")} |')
    tw = sim_checks.get("AERO-4", {})
    A(f'| 推重比 | {fmt(derived.get("tw", 0), 2)} | `{tw.get("formula", "")}` |')
    th = sim_checks.get("TH-2", {})
    A(f'| MOS 结温 | {fmt(derived.get("tj_c", 0), 1)} °C | `{th.get("formula", "")}` |')
    emc = sim_checks.get("EMC-2", {})
    A(f'| 共模发射（含措施） | {fmt(derived.get("e_cm_db_after", 0), 1)} dBµV/m | '
      f'`{emc.get("formula", "")}` |')
    A("")
    A("复算要求：能解释每个符号的物理意义，能说出改哪个参数会让结果变好或变坏。")
    A("")

    # ---------------- 11 DFM 与成本 ----------------
    A("## 11 DFM 与成本（可制造性 + 成本量级）")
    A("")
    A("> 这一节回答“造不造得出来、大概多少钱”，**不是报价**。报告里 `unquoted=true`：")
    A("> 单价取长三角小批量常见区间的量级值，正式报价必须拿 Gerber 与 STEP 去询。")
    A("")
    A("```bash")
    A(f"python {script_rel('sim_dfm.py')} --nominal {nom_rel} --pcb {pcb_rel} \\")
    A(f"    --out {sim_rel} --docs docs/        # 加 --docs 才会往交付包 docs/ 写一份 DFM.md")
    A("```")
    A("")
    A(f"> 路径按本次运行目录 `{run_rel}` 写；换目录只改 `--nominal / --pcb / --out` 三处。")
    A("")
    A("| 步骤 | 做什么 | 跑什么命令 | 看哪个文件 | 判据阈值 | 失败怎么改 |")
    A("|---|---|---|---|---|---|")
    dfm_steps = [
        ("1", "跑 DFM，先确认 4 条 hard 全过，再谈成本",
         "`sim_dfm.py`（先不加 `--docs`）",
         f"`{sim_rel}/dfm_report.json` → `summary` 与 `checks` 的 DFM-1…DFM-4",
         f"`hard_pass/hard_total` = {dsum.get('hard_pass', '—')}/{dsum.get('hard_total', '—')}；"
         f"DFM-4 违规数 = 0（本次 {check_val(dfm_rep, 'DFM-4')}）",
         "DFM-1 最小特征不够 → 加厚薄壁或改 SLS；DFM-2 长厚比超上限 → 分段加工 + 专用夹具；"
         "DFM-4 >0 → 回 `pcb_build.py` 改线宽/间距/孔环，不许改判据"),
        ("2", "加 `--docs` 出交付版，读拼板利用率与逐件成本",
         "`sim_dfm.py --docs docs/`",
         "`docs/DFM.md` §2 逐件成本、§3 拼板；报告里的 `panel` 与 `parts`",
         f"拼板 η ≥ 60%（本次 {nfmt(panel.get('util', 0) * 100 if panel else None, 1)}%，"
         f"{panel.get('cols', '—')}×{panel.get('rows', '—')} = {panel.get('count', '—')} 片）；"
         f"结构件单件合计 ¥{nfmt(check_val(dfm_rep, 'COST-1'))}，飞控板 ¥"
         f"{nfmt(check_val(dfm_rep, 'COST-2'))}，且 `unquoted=true`",
         "利用率贴线 → 换拼板档位或改板框，别指望板厂让步；超预算 → 先看装夹分摊"
         f"（10 件降到 ¥{nfmt(check_val(dfm_rep, 'COST-3'))}，说明装夹占比大）"),
        ("3", "改一件几何后按顺序重跑，确认 DFM 与成本同步刷新",
         "`export_nominal.py` → `sim_dfm.py`（参数同上）",
         f"`{nom_rel}` 的 `mass_g` / `volume_mm3`；重跑后的 `dfm_report.json`",
         "COST-1 与 `DFM.md` §2 逐件和一致（差 ≤0.01）；DFM-1…DFM-4 仍为 4/4",
         "只改 `DFM.md` 不重跑 → 视为无效记录；nominal 没更新 → 先跑 `export_nominal.py` 再重跑"),
    ]
    for row in dfm_steps:
        A("| " + " | ".join(row) + " |")
    A("")
    A("**这一节的边界（先记住再引用）**：")
    A("")
    A("- `unquoted=true` **不是报价**：不能签合同，只能用来判断“贵不贵、值不值得开模”。")
    A(f"- 拼板只做矩形整数排布（{sheet_txt} 档），未考虑阴阳拼、V-cut 与异形拼板；"
      "利用率卡在 60% 时板厂通常按最小面积计价，实际更贵。")
    A("- PCB 可制造性只引用 `pcb_build.py` 的 DFM 结论，未覆盖阻抗、叠层与 SMT 可焊性。")
    A("- 成本未含表面处理、公差加严、运费与良率；小批量按全检、无返工计。")
    A("")

    # ---------------- 12 EMC 暗室 ----------------
    A("## 12 EMC 暗室物理模拟（腔模 / 孔径 / 共模）")
    A("")
    A("> 本包**没有暗室，也没有全波求解器**：这一节用腔模、孔径屏蔽、短单极子三套解析式做量级判断，")
    A("> 只能决定“先改哪里”，不能用来宣称通过 CISPR 32 / FCC Part 15。")
    A("")
    A("```bash")
    A(f"python {script_rel('sim_emc.py')} --nominal {nom_rel} --pcb {pcb_rel} \\")
    A(f"    --out {sim_rel} --docs docs/        # 加 --docs 会写一份 EMC.md 到交付包")
    A("```")
    A("")
    A("| 步骤 | 做什么 | 跑什么命令 | 看哪个文件 | 判据阈值 | 失败怎么改 |")
    A("|---|---|---|---|---|---|")
    emc_steps = [
        ("1", "跑 EMC，先看两条 hard 与腔模是否撞机内谐波",
         "`sim_emc.py`（先不加 `--docs`）",
         f"`{sim_rel}/emc_report.json` → `checks` 的 EMC-7…EMC-10、`cavity_modes`",
         f"`hard_pass/hard_total` = {esum.get('hard_pass', '—')}/{esum.get('hard_total', '—')}；"
         f"EMC-8 ≤ {nfmt(lim30, 1)} dBµV/m（本次 {nfmt(e30, 1)}）；"
         f"EMC-10 孔径 {nfmt(check_val(emc_rep, 'EMC-10'), 0)} mm ≤ "
         f"{nfmt(lim_aperture, 1)} mm（λ/20 @1 GHz）；"
         f"EMC-7 一阶腔模 {nfmt((emc_rep.get('cavity_modes') or [{}])[0].get('mhz'), 0)} MHz 与谐波错开 ≥10%",
         "EMC-8 超限 → 先加双绞/磁环再缩线长；EMC-10 超 λ/20 → 长缝改 ≤5 mm 蜂窝或导电衬垫；"
         "腔模撞谐波 → 改腔高或在腔内贴吸波材料后重跑"),
        ("2", "直面 300 MHz 的 soft fail，再看整改复算能不能进限值",
         "`sim_emc.py`（整改后重跑刷新 EMC-9 与 EMC-13）",
         "`docs/EMC.md` §3 关键数字（含整改复算段）、§4 整改顺序；报告里的 EMC-9 与 EMC-13",
         f"EMC-9 ≤ {nfmt(lim300, 1)} dBµV/m（本次 {nfmt(e300, 1)}，超 {nfmt(over300, 1)} dBµV/m）；"
         f"EMC-13 整改复算 ≤ {nfmt(lim_fix, 1)} dBµV/m（本次 {nfmt(e_fix, 1)}）——"
         "但主模型未改，它只是方案验证，不能顶替 EMC-9",
         "按 §4 顺序改：10 mm 缝改蜂窝（高频 SE +6 dB）→ 电机线缩到 ≤150 mm → π 滤波 + 磁环；"
         "改完必须重跑并把新 EMC-9 / EMC-13 一起写回报告，不许口头说“已改好”"),
        ("3", "把边界写进交付文档，别让读者当成认证结论",
         "`sim_emc.py --docs docs/`（出交付版 EMC.md）",
         "`docs/EMC.md` 开头的边界栏与 §5“明确没做的事”；报告 `summary.measured`",
         "`measured=false`、`summary.note` 写明无暗室；交付文档只能写“解析估算、未认证”",
         "若有人拿 `EMC.md` 当认证结论 → 立即纠正；真要认证必须半电波暗室 + LISN + "
         "30–1000 MHz 整机工作模式全扫"),
    ]
    for row in emc_steps:
        A("| " + " | ".join(row) + " |")
    A("")
    A("**这一节的边界（先记住再引用）**：")
    A("")
    A("- `measured=false` **不是认证**：没有暗室、没有 LISN、没有近场探头数据，共模电流 5 mA 是量级假设。")
    A(f"- 屏蔽腔按理想矩形空腔算，未计内部线束、铜箔与介质加载，实际谐振会偏 ±10%："
      f"本次 30 MHz 孔径 SE {nfmt(emc_rep.get('shield_db_30mhz'), 1)} dB，"
      f"300 MHz 只剩 {nfmt(emc_rep.get('shield_db_300mhz'), 1)} dB —— 缝在高频上等于没屏蔽。")
    A(f"- 电机线 {nfmt(check_val(emc_rep, 'EMC-12'), 0)} MHz 处 λ/4 谐振落在限值带内，"
      "该频点发射被放大而不是衰减，双绞与缩短线长是硬要求。")
    A("- `summary.pass=true` 只表示两条 hard 过了；soft fail 照样写在报告里，不许删。")
    A("")

    # ---------------- 13 FEA ----------------
    A("## 13 结构等效分析（梁 + 板闭式解）")
    A("")
    A("> 机臂按悬臂梁、底板按四边简支薄板、螺钉按孔壁挤压，全是**闭式解**。")
    A("> 带网格的二维有限元在 §14（`FEM.md`），两者互为对账。坠落用能量法折成一次等效静载。")
    A("")
    A("```bash")
    A(f"python {script_rel('sim_fea.py')} --nominal {nom_rel} --pcb {pcb_rel} \\")
    A(f"    --out {sim_rel} --docs docs/        # 加 --docs 会写一份 FEA.md 到交付包")
    A("```")
    A("")
    A("| 步骤 | 做什么 | 跑什么命令 | 看哪个文件 | 判据阈值 | 失败怎么改 |")
    A("|---|---|---|---|---|---|")
    fea_steps = [
        ("1", "跑 FEA，先看强度：坠落、机臂、螺钉孔壁三条 hard",
         "`sim_fea.py`（先不加 `--docs`）",
         f"`{sim_rel}/fea_report.json` → `checks` 的 FEA-1、FEA-3、FEA-4、FEA-5",
         f"`hard_pass/hard_total` = {fsum.get('hard_pass', '—')}/{fsum.get('hard_total', '—')}；"
         f"FEA-1 底板应力 {nfmt(fea_rep.get('sigma_plate_mpa'), 1)} MPa ≤ "
         f"{nfmt(lim_fea1, 0)} MPa（SF {nfmt(fea_rep.get('sf_plate'), 2)}）；"
         f"FEA-4 孔壁 {nfmt(fea_rep.get('sigma_bearing_mpa'), 1)} MPa；"
         f"FEA-5 孔边峰值 {nfmt(check_val(fea_rep, 'FEA-5'), 1)} MPa ≤ {nfmt(lim_fea5, 0)} MPa",
         "强度不过 → 加厚截面（应力 ∝ 1/t²，配合 I∝t⁴，厚度 +20% 应力降约 30%）；"
         "孔壁挤压超限 → 加衬套或扩承压面积，别只加螺钉数量"),
        ("2", "看刚度：挠度要和板厚一半比，还要看它对压溃行程有多敏感",
         "`sim_fea.py`（改板后重跑刷新 FEA-2）",
         "`docs/FEA.md` §2 坠落工况、§4 建议整改；报告里的 `w_plate_mm`",
         f"FEA-2 挠度 {nfmt(fea_rep.get('w_plate_mm'), 2)} mm ≤ "
         f"{nfmt(lim_fea2, 1)} mm（板厚一半）；"
         "挠度 ∝ 1/压溃行程，行程减半 → 挠度翻倍",
         "先保起落架 2 mm 压溃行程（挠度会随行程线性放大），再考虑 2 条 3 mm 纵筋或 4→6 mm 板厚；"
         "改完重跑 FEA，并把新挠度写回报告"),
        ("3", "核对频率裕度与模型适用性，然后把边界写进文档",
         "`sim_fea.py --docs docs/`（出交付版 FEA.md）",
         "`docs/FEA.md` §3 其它（含频率）、§5“明确没做的事”；报告 `FEA-6`、`FEA-7`、`summary.measured`",
         f"FEA-6 最小裕度 {nfmt(fea_rep.get('freq_margin'), 2)}× ≥ 2×"
         f"（臂 {nfmt(fea_rep.get('f_arm_hz'), 0)} Hz、板 {nfmt(fea_rep.get('f_plate_hz'), 0)} Hz vs 1P 227 Hz）；"
         "FEA-7 写清“闭式解”；带网格的二维 FE 见 `FEM.md`；`measured=false`",
         "裕度 <2× → 加厚底板提频或换低 KV 电机；要签强度结论 → 必须做 1.2 m 跌落试验"
         "与敲击模态，不许拿解析值顶实测"),
    ]
    for row in fea_steps:
        A("| " + " | ".join(row) + " |")
    A("")
    A("**这一节的边界（先记住再引用）**：")
    A("")
    A("- 这是**梁 + 板闭式解**：无网格、无接触非线性、无塑性铰、无疲劳；网格版在 §14。")
    A("- 坠落按 1.2 m 自由落体折成一次等效静载（压溃行程 2 mm），忽略回弹、塑性耗散与整机翻转。")
    A("- 底板按四边简支、均布载荷、a/b≈2 的板解，实际由 16 颗螺钉约束，介于简支与固支之间，偏保守。")
    A("- `measured=false`：所有数字都是算出来的，实物必须按 brief 做 1.2 m 跌落验证。")
    A("")

    # ---------------- 14 FEM ----------------
    A("## 14 结构有限元（梁单元 + 板单元，真网格）")
    A("")
    A("> 这一节补上“有没有网格”的问题：机臂用 2 节点 Hermite 梁单元，底板用 4 节点 12 自由度")
    A("> 矩形板单元，带状 Cholesky 直接解，并做网格收敛性自检。仍然是**二维**有限元：")
    A("> 没有三维实体网格、没有接触、没有塑性、没有疲劳。")
    A("")
    A("```bash")
    A(f"python {script_rel('sim_fem.py')} --nominal {nom_rel} --pcb {pcb_rel} \\")
    A(f"    --out {sim_rel} --docs docs/        # 加 --docs 会写一份 FEM.md 到交付包")
    A("```")
    A("")
    A("| 步骤 | 做什么 | 跑什么命令 | 看哪个文件 | 判据阈值 | 失败怎么改 |")
    A("|---|---|---|---|---|---|")
    fem_steps = [
        ("1", "先跑自检：梁点载必须回到 PL³/3EI，板必须收敛到 Navier 级数",
         "`sim_fem.py`（先不加 `--docs`）",
         f"`{sim_rel}/fem_report.json` → `checks` 的 FEM-1…FEM-4",
         f"`hard_pass/hard_total` = {fem_sum.get('hard_pass', '—')}/{fem_sum.get('hard_total', '—')}；"
         f"FEM-1 误差 {nfmt(check_val(fem_rep, 'FEM-1'), 3)}%；"
         f"FEM-4 板挠度 {nfmt(fem_plate.get('w_fe_mm'), 3)} mm vs 级数 "
         f"{nfmt(fem_plate.get('w_series_mm'), 3)} mm（{nfmt(fem_plate.get('w_err_pct'), 2)}%）",
         "自检不过 → 先查网格/边界/单位，不许拿后面的结论说事；"
         "梁点载不精确 → 检查固支自由度与端部载荷施加位置"),
        ("2", "看网格收敛：粗网格的结论不能直接交付",
         "`sim_fem.py`（同上，观察 FEM-2 / FEM-7）",
         f"`docs/FEM.md` §3 梁收敛表、§4 板收敛表（4×2 → 16×8）",
         f"FEM-2 频率误差末级 {nfmt(check_val(fem_rep, 'FEM-2'), 4)}%；"
         f"FEM-7 板挠度误差末级 {nfmt(check_val(fem_rep, 'FEM-7'), 2)}%；末级 ≤3%",
         "误差不降 → 单元畸变或边界写错；末级仍 >3% → 加密网格或改用更高阶单元，"
         "不许把粗网格结果写成结论"),
        ("3", "看结论，并与闭式解（FEA.md）对账",
         "`sim_fem.py --docs docs/`（出交付版 FEM.md）",
         "`docs/FEM.md` §5 结论、§6“明确没做的事”；报告 FEM-5、FEM-6、FEM-9",
         f"FEM-5 板应力 {nfmt(fem_plate.get('sigma_fe_mpa'), 1)} MPa ≤ 184 MPa；"
         f"FEM-6 挠度 {nfmt(fem_plate.get('w_fe_mm'), 3)} mm ≤ 2 mm；"
         f"FEM-9 臂一阶 {nfmt(fem_arm.get('f1_fe_hz'), 0)} Hz / 1P 227 Hz ≥ 2×",
         "FE 与级数差 >5% → 先怀疑边界（简支 vs 固支）与网格；两者一致才写进结论；"
         "与 FEA 闭式解不一致 → 查系数与截面（闭式解应同步修正，不许两份报告各说各话"),
    ]
    for row in fem_steps:
        A("| " + " | ".join(row) + " |")
    A("")
    A("**这一节的边界（先记住再引用）**：")
    A("")
    A("- **二维有限元**：梁单元 + 板单元；没有三维实体网格，孔边应力集中/螺钉预紧/接触都不在模型里。")
    A("- 没有非线性：几何大变形、材料塑性、屈曲、跌落显式动力学均未做。")
    A("- 没有试验：所有数字都是算出来的，必须做 1.2 m 跌落与敲击模态。")
    A("")

    # ---------------- 15 CFD ----------------
    A("## 15 旋翼气动 CFD（叶素-动量 + 涡管）")
    A("")
    A("> 这一节补上“气动有没有数值解”的问题：沿半径分站解叶素-动量方程（含 Prandtl 叶尖损失），")
    A("> 二分出配平到悬停推力的转速，再用涡管模型的 Biot–Savart 数值积分和动量理论互校。")
    A("> **不是 RANS/LES**：没有 N-S 方程、没有体网格、没有边界层，叶型极曲线是名义假设。")
    A("")
    A("```bash")
    A(f"python {script_rel('sim_cfd.py')} --split {run_rel}/split/parts_split.json "
      f"--pcb {pcb_rel} \\")
    A(f"    --out {sim_rel} --docs docs/        # 加 --docs 会写一份 CFD.md 到交付包")
    A("```")
    A("")
    A("| 步骤 | 做什么 | 跑什么命令 | 看哪个文件 | 判据阈值 | 失败怎么改 |")
    A("|---|---|---|---|---|---|")
    cfd_steps = [
        ("1", "先跑自检：BEMT 配平残差 + 涡管远尾迹/盘面速度对动量理论",
         "`sim_cfd.py`（先不加 `--docs`）",
         f"`{sim_rel}/cfd_report.json` → `checks` 的 CFD-1、CFD-4、CFD-5、CFD-6",
         f"`hard_pass/hard_total` = {cfd_sum.get('hard_pass', '—')}/{cfd_sum.get('hard_total', '—')}；"
         f"CFD-1 残差 {nfmt(check_val(cfd_rep, 'CFD-1'), 3)}%；"
         f"CFD-4 远尾迹 {nfmt((cfd_d.get('vortex') or {}).get('far_ratio'), 3)}×v_h（理论 2.0）",
         "涡管远尾迹不等于 2v_h → 检查涡强 γ=2v_h、积分长度与分段数；"
         "BEMT 残差 >0.5% → 检查二分区间与失速平台"),
        ("2", "看悬停工作点：转速、FM、功率，与零维动量理论对账",
         "`sim_cfd.py`（同上，观察 CFD-2、CFD-3、CFD-7、CFD-8）",
         f"`docs/CFD.md` §3 悬停工作点、§4 涡管速度场、§6 半径分布",
         f"转速 {nfmt(cfd_d.get('rpm_hover'), 0)} rpm；FM {nfmt(cfd_d.get('fm'), 3)}；"
         f"电功率 {nfmt(cfd_d.get('p_elec_w'), 1)} W（与 0D 偏差 {nfmt(cfd_d.get('dev_pct'), 1)}%）；"
         f"桨尖 M {nfmt(cfd_d.get('tip_mach'), 3)}",
         "偏差 >20% → 先查弦长/实度假设与叶型极曲线；FM 越界 → 阻力系数或扭转假设不合理；"
         "偏差要如实写进报告，不许两边各取一个数"),
        ("3", "把边界写进文档，并安排台架实测",
         "`sim_cfd.py --docs docs/`（出交付版 CFD.md）",
         "`docs/CFD.md` §7“明确没做的事”；报告 `summary.measured=false`",
         "`measured=false`；报告必须写“非 RANS、无叶型实测、无风洞/试飞”",
         "真要做气动定型 → 悬停台架测推力-转速-电流曲线（至少 5 个油门点）+ 风洞或试飞；"
         "台架前不许把 CFD 数字当性能承诺"),
    ]
    for row in cfd_steps:
        A("| " + " | ".join(row) + " |")
    A("")
    A("**这一节的边界（先记住再引用）**：")
    A("")
    A("- **不是 RANS/LES**：没有 N-S 方程、没有体网格、没有湍流模型与边界层分离细节。")
    A("- 叶型、弦长、扭转、极曲线都是名义假设，实际桨可能差 10–20%；内段 α 超失速已如实标注。")
    A("- 没有风洞与试飞：必须做悬停台架（推力-转速-电流）才能把数字变成性能承诺。")
    A("")

    A("## 16 切片与实打（8 件可打印外壳）")
    A("")
    A("> 这一章给的是**操作步骤 + 判据**，不是“已打印”的证明：本包仍未上机打印，"
      "称重、照片与失败记录由执行人补，并填进 `test/fai_template.csv` 的打印件行。")
    A("")
    A("### 16.1 切片参数（PETG / 0.4 mm 喷嘴）")
    A("")
    A("| 参数 | 取值 | 理由 |")
    A("|---|---|---|")
    A("| 层高 | 0.20 mm | 强度与时间平衡；首层 0.24 mm |")
    A("| 壁线 | 3 圈（1.8 mm） | 与设计壁厚 1.8 mm 对齐，壁厚不足是首要失效 |")
    A("| 顶/底 | 4 / 4 层 | 盲孔螺柱底孔需要足够顶面 |")
    A("| 填充 | 20% gyroid | 非承力外壳；承力件走 CNC/SLS |")
    A("| 温度 | 喷嘴 240 ℃ / 热床 80 ℃ | PETG 常规窗口；首层慢速 20 mm/s |")
    A("| 支撑 | 上壳翻转打印，免支撑；机臂罩竖放 | 悬垂面积按 partgate 已压到 0–5% |")
    A("| 附着 | 5 mm brim（机臂罩/垫片） | 细长件防翘边 |")
    A("")
    A("### 16.2 逐件摆位与预估")
    A("")
    A("| 件号 | 摆位 | 预估质量 (g) | 预估时长 (min) | 首层面积 (mm²) |")
    A("|---|---|---|---|---|")
    for p in print_parts:
        A(f'| {p.get("part")} | {p.get("orientation", "—")} | {fmt(p.get("mass_g"), 1)} | '
          f'{fmt(p.get("print_time_min"), 0)} | {fmt(p.get("first_layer_mm2"), 0)} |')
    if not print_parts:
        A("| — | 打印报告缺失 | — | — | — |")
    A("")
    A(f'- 合计：**{fmt(prs.get("total_mass_g"), 1)} g** 线材质量 / '
      f'**{fmt(prs.get("total_time_min"), 0)} min**（估算，不含支撑与失败废料）。')
    A("- 判据：单件实测质量与预估偏差 ≤5%；首层面积 ≥100 mm²；最小孔 ≥1.0 mm。")
    A("")
    A("### 16.3 判据与失败处理")
    A("")
    A("| 步骤 | 操作 | 判据 | 失败处理 |")
    A("|---|---|---|---|")
    print_steps = [
        ("1", "切片后逐件检查层预览", "无悬空红色区域、无零厚度壁", "改摆位或加 brim，不许直接打"),
        ("2", "首层打印（只打 1 层）", "首层面积 ≥100 mm²，线条连续不脱床", "调 Z 补偿/热床温度，重打首层"),
        ("3", "整件打印", "无翘边、无层间开裂、无拉丝成墙", "翘边加 brim；开裂升 5 ℃ 喷嘴或降速"),
        ("4", "去支撑/修边", "配合面毛刺 ≤0.1 mm，螺柱孔通透", "铰刀轻修；孔偏大则换件"),
        ("5", "称重", "与预估偏差 ≤5%", "偏差大先查填充/壁厚设置，再查挤出量"),
        ("6", "试装", "上壳与底盘分缝 ≤0.3 mm；机臂罩能套入", "干涉处修整；孔位错则回到 B2 配作"),
    ]
    for row in print_steps:
        A("| " + " | ".join(row) + " |")
    A("")
    A("> 打印件不承诺承载：外观件只做包覆与导流；承力路径在 CNC 底盘/机臂与 SLS 起落架。")
    A("")

    A("## 17 打样与首板上电（5 片）")
    A("")
    A("### 17.1 下单口径")
    A("")
    A("| 项目 | 取值 | 依据 |")
    A("|---|---|---|")
    A(f'| 板尺寸 | {pcb.get("board", {}).get("board_mm", ["—", "—"])[0]} × '
      f'{pcb.get("board", {}).get("board_mm", ["—", "—"])[1]} mm | `pcb_build.json` |')
    A("| 层数 / 板厚 | 2 层 / 1.6 mm | 当前叠层；阻抗未控制（C3） |")
    A("| 表面 | HASL 有铅/无铅、绿油白字 | 常规工艺，最小线宽 0.1524 mm |")
    A("| 数量 | 5 片（首件 1 + 抽检 2 + 备用 2） | 首件全检，其余抽检电源轨 |")
    A("| 随包文件 | `pcb/fab-package.zip`（Gerber/钻孔/BOM/CPL） | 已过 G10 与网表比对 |")
    A("")
    A("### 17.2 收板与上电（无桨、限流）")
    A("")
    A("| 步骤 | 操作 | 判据 | 失败处理 |")
    A("|---|---|---|---|")
    board_steps = [
        ("1", "核对板号/版本/数量，目视外观", "5 片、无划伤、无绿油起泡", "拍照留证并向板厂反馈"),
        ("2", "卡尺量外形与板厚", f'{pcb.get("board", {}).get("board_mm", ["—", "—"])[0]}×'
         f'{pcb.get("board", {}).get("board_mm", ["—", "—"])[1]} ±0.2 / 1.6 ±0.16 mm',
         "超差换片，不修板边"),
        ("3", "万用表量 VCC–GND（断电）", ">10 kΩ，不短路", "有短路先找锡渣/连锡，不许上电"),
        ("4", "限流 100 mA、12 V 上电", "电流 <50 mA，无异味/发热点", "立即断电，红外/手摸定位"),
        ("5", "量 5 V / 3.3 V 轨", "5.0 V ±5% / 3.3 V ±5%", "查反馈分压与 LDO 负载"),
        ("6", "示波器测 3.3 V 纹波（20 MHz 带宽限制）", "≤50 mVpp", "查去耦与 buck 环路，记录波形"),
        ("7", "USB 连地面站，读 IMU", "能识别，静止 60 s 角速度 ≤2 °/s", "换线换口；仍漂移换 IMU"),
        ("8", "板温（满载 5 min）", "MOS 壳温 ≤90 ℃（结温 75.6 ℃ 估算）", "降载或加铜/散热"),
    ]
    for row in board_steps:
        A("| " + " | ".join(row) + " |")
    A("")
    A("### 17.3 判据与失败处理")
    A("")
    A("- 任一片出现**短路、电源轨超差、纹波超限、IMU 零偏超限**，该片判 `fail`，不入装配。")
    A("- 抽检片只重复步骤 3–6；首片必须走完 1–8 并填 `test/fai_template.csv` 的飞控板行。")
    A("- 打样阶段不允许飞：上电只做地面检查，装桨与试飞在台架与场地审批之后。")
    A("")

    A("## 18 实测判据与记录")
    A("")
    A("> 本包**没有实测数据**：下表是采集口径与判据，实测栏必须由执行人填写。"
      "仿真数字只作对照，不得当成测量值。")
    A("")
    A("### 18.1 示波器三项")
    A("")
    A("| 项目 | 测点 | 设置 | 判据 | 与仿真对照 |")
    A("|---|---|---|---|---|")
    measure_steps = [
        ("纹波", "3.3 V 对 GND（探头弹簧地）", "20 MHz 带宽限制、1× 探头",
         "≤50 mVpp", "LOOP 估算 1.57 mV（仅量级参考）"),
        ("开关节点", "SW 对 GND", "100 MHz、10× 探头", "无 >2× VIN 振铃，无连续振荡",
         "fsw 1.5 MHz，D≈0.353"),
        ("负载跳变", "5 V 轨，10%→90% 负载", "1 A/µs 边沿，记录恢复时间",
         "恢复 ≤200 µs，过冲 ≤10%", "PM 75.5°（算子模型，非 SPICE）"),
    ]
    for row in measure_steps:
        A("| " + " | ".join(row) + " |")
    A("")
    A("### 18.2 台架与系留")
    A("")
    A("| 项目 | 方法 | 判据 | 记录落点 |")
    A("|---|---|---|---|")
    A("| 推力-转速-电流 | 台架 5 个油门点（25/50/75/100%） | 与 BEMT 悬停点偏差 ≤15% | `test/fai_template.csv` + 台架原始表 |")
    A("| 整机振动 RMS | 系留、地面站日志 30 s | ≤0.3 g（工程经验值） | 日志文件 + 截图 |")
    A("| 机臂频响 | 锤击/激振，加速度计 | 一阶 ≥3000 Hz（仿真 4358 Hz） | 频响 CSV |")
    A("| 同层 3D 间隙 | 塞尺 / 目视 | 无干涉，分缝 ≤0.3 mm | 照片 + FAI 行 |")
    A("")
    A("### 18.3 试飞门槛（不许跳步）")
    A("")
    A("- 前置：FAI 全 `pass`、5 项 pending 功能测试全部有记录、失控保护与低电返航地面复测通过。")
    A("- 场地：封闭场地、持证飞手、观众隔离 ≥10 m、风速 ≤5 m/s。")
    A("- 首飞科目：系留悬停 30 s → 自由悬停 5 min → 低电返航 → 失控保护；任一项异常立即降落。")
    A("- **红线**：未完成地面判据不得起飞；不得在人群/机场净空区飞；不得把仿真值写成实测值。")
    A("")
    A("### 18.4 记录落点")
    A("")
    A("- 首件尺寸/外观/电气：`test/fai_template.csv`（F2）。")
    A("- 功能测试 13 executed / 5 pending：`test/functional_test.json`。")
    A("- 试飞与台架：新增 `test/flight_log/`，文件名带日期与架次，原始日志不许改。")
    A("- 任何 `fail` 都要写返工动作与复测结果，只写“已修复”不算记录。")
    A("")

    A("## 19 教学检查表")
    A("")
    A("- [ ] 能说出 9 个工程件各自的材料与工艺，以及为什么这样选。")
    A("- [ ] 能独立完成一次限流上电并解释每一步判据。")
    A("- [ ] 能复算续航与推重比，并说明误差来自哪里。")
    A("- [ ] 能解释为什么 EMC 的主要矛盾是共模而不是差模环路。")
    A("- [ ] 能读出 G8–G13 门禁结论，并指出哪个是 gap 而不是 pass。")
    A("- [ ] 能说清“本包没有打印、没有试飞、没有认证”。")
    A(f"- [ ] 能说清 DFM 报告里 `unquoted=true` 的含义，不会把单件 ¥{nfmt(check_val(dfm_rep, 'COST-1'))} 当报价。")
    A(f"- [ ] 能解释 300 MHz 超限 {nfmt(over300, 1)} dBµV/m 为什么是 soft fail，并说出整改顺序。")
    A(f"- [ ] 能区分闭式解与有限元：FEA {nfmt(fea_rep.get('w_plate_mm'), 2)} mm / "
      f"FEM {nfmt(fem_plate.get('w_fe_mm'), 3)} mm 为什么一致，而旧的闭式系数错在哪。")
    A("- [ ] 能说清 FEM 是二维有限元（梁+板单元），不是三维实体网格，也不能替代跌落试验。")
    A(f"- [ ] 能解释 CFD 的 FM {nfmt(cfd_d.get('fm'), 3)} 与转速 {nfmt(cfd_d.get('rpm_hover'), 0)} rpm "
      "怎么来的，以及为什么它还不是 RANS。")
    A("")

    A("## 20 证据索引")
    A("")
    A("| 内容 | 文件 |")
    A("|---|---|")
    A("| 方案与验收 | `spec/spec.v1.json`、`spec/PLAN_v1.md` |")
    A("| 工程件实体 | `models/stl/*.stl`、`models/step/*.step`、`models/step/atlas4_assembly.step` |")
    A("| 工程图 | `models/drawings/*.svg` |")
    A("| 采购与成本 | `docs/BOM.csv` |")
    A("| 电路制造文件 | `pcb/fab-package.zip` |")
    A("| 仿真估算 | `docs/SIMULATION.md` |")
    A("| DFM 与成本 | `docs/DFM.md`、`docs/sim/dfm_report.json` |")
    A("| EMC / 暗室物理模拟 | `docs/EMC.md`、`docs/sim/emc_report.json` |")
    A("| 结构等效分析（闭式） | `docs/FEA.md`、`docs/sim/fea_report.json` |")
    A("| 结构有限元（梁+板） | `docs/FEM.md`、`docs/sim/fem_report.json` |")
    A("| 旋翼气动 CFD（BEMT+涡管） | `docs/CFD.md`、`docs/sim/cfd_report.json` |")
    A("| 装配与使用 | `docs/ASSEMBLY.md`、`docs/USER_MANUAL.md` |")
    A("| 门禁结论 | `gates/`（随交付方保留） |")
    A("")
    A(f"> 生成时间：{now_iso()}　｜　数据源：split / engineering_gate / pcb_build / "
      "step_report / sim_report + dfm / emc / fea / fem / cfd_report")
    return "\n".join(lines) + "\n", {
        "sections": sum(1 for ln in lines if ln.startswith("## ")),
        "steps": (len(steps) + len(elec) + len(fw) + len(ground)
                  + len(print_steps) + len(board_steps) + len(measure_steps)
                  + len(dfm_steps) + len(emc_steps) + len(fea_steps)
                  + len(fem_steps) + len(cfd_steps)),
        "steps_by_section": {"结构装配": len(steps), "电气装配": len(elec),
                             "固件烧录": len(fw), "地面判据": len(ground),
                             "切片实打": len(print_steps), "打样上电": len(board_steps),
                             "实测判据": len(measure_steps),
                             "DFM": len(dfm_steps), "EMC": len(emc_steps),
                             "FEA": len(fea_steps), "FEM": len(fem_steps),
                             "CFD": len(cfd_steps)},
        "special": {k: {"hard": f'{v.get("hard_pass")}/{v.get("hard_total")}',
                        "soft": f'{v.get("soft_pass")}/{v.get("soft_total")}',
                        "measured": v.get("measured")}
                    for k, v in (("dfm", dsum), ("emc", esum), ("fea", fsum),
                                 ("fem", fem_sum), ("cfd", cfd_sum))},
        "parts_engineering": len(el), "parts_purchased": len(pu),
        "preload_n": preload, "torque_nm": torque,
    }


ENG_PATH = ""


def main() -> int:
    global ENG_PATH
    utf8_stdout()
    ap = argparse.ArgumentParser(description="生成教学步骤 TUTORIAL.md")
    ap.add_argument("--split", required=True)
    ap.add_argument("--project", required=True)
    ap.add_argument("--spec", required=True)
    ap.add_argument("--engineering", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--step", required=True)
    ap.add_argument("--sim", required=True)
    ap.add_argument("--print", dest="print_report", default="",
                    help="print_report.json（F1 切片与实打章节；缺则降级为占位）")
    ap.add_argument("--docs", required=True, help="交付包 docs/ 目录")
    ap.add_argument("--report", default="", help="tutorial_report.json 输出路径")
    args = ap.parse_args()

    ENG_PATH = os.path.abspath(args.engineering)
    split = load_json(args.split)
    project = load_json(args.project)
    spec = load_json(args.spec)
    eng = load_json(args.engineering)
    pcb = load_json(args.pcb)
    step = load_json(args.step)
    sim = load_json(args.sim)
    pr = load_json(os.path.abspath(args.print_report)) \
        if args.print_report and os.path.exists(os.path.abspath(args.print_report)) else {}

    text, stats = build(split, project, spec, eng, pcb, step, sim,
                        sim_dir=os.path.dirname(os.path.abspath(args.sim)), pr=pr)
    docs = ensure_dir(os.path.abspath(args.docs))
    path = os.path.join(docs, "TUTORIAL.md")
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    report = {"schema": "productchain/tutorial@1", "generated_at": now_iso(),
              "file": path, "bytes": len(text.encode("utf-8")), **stats,
              "sections_required": ["物料清点", "加工与打印参数", "结构装配",
                                    "电气装配", "固件烧录", "地面判据", "故障排查",
                                    "切片与实打", "打样与首板上电", "实测判据",
                                    "DFM 与成本", "EMC 暗室", "结构等效分析"]}
    missing = [s for s in report["sections_required"] if s not in text]
    report["missing_sections"] = missing
    report["pass"] = not missing and stats["sections"] >= 15
    if args.report:
        save_json(os.path.abspath(args.report), report)
    print(json.dumps({"pass": report["pass"], "file": path, "bytes": report["bytes"],
                      "sections": stats["sections"], "steps": stats["steps"],
                      "missing": missing}, ensure_ascii=False, indent=2))
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())