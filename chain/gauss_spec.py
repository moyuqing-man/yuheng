"""Gauss-9 的硬件 spec 树生成器（复用 impl-spec 的 Builder，内容换产品）。

为什么单独一个脚本：build_spec_visual.py 的节点内容是 Atlas-4 写死的（机臂/桨/飞控），
换产品不能靠改几个字符串。这里保留同一套 schema 与节点类型，只换产品内容与证据。

Gauss-9 的特殊之处：
  - 高压（450 V）与低压（3.3/5 V）分板，控制板只做低压，高压走外购模块；
  - 「精度」不是一句口号：STR-14 把导轨直线度、瞄具复零、弹丸-膛配合、后坐扰动
    四项写成误差预算，RSS ≤3 MOA 才算过；
  - 固件不在本交付（FW-01 只给接口与时序约束，固件工作量另立）。
"""

from __future__ import annotations

import argparse
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(ROOT, "engine", "skills", "impl-spec", "scripts"))
sys.path.insert(0, os.path.join(ROOT, "engine", "skills", "spec-infer", "scripts"))

from lib_spec import (ensure_dir, load_json, now_iso, save_json, sha256_file,
                      utf8_stdout)  # noqa: E402
import build_spec_visual as B  # noqa: E402


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="Gauss-9 硬件 spec 树")
    ap.add_argument("--project", required=True)
    ap.add_argument("--brief", required=True)
    ap.add_argument("--flow", default="")
    ap.add_argument("--run", required=True)
    ap.add_argument("--name", default="Gauss-9 磁轨手持电磁投射样机")
    ap.add_argument("--goal", default="把一份设计稿与文字要求编译成可制造、可验收、可改版的电磁投射样机工程资产")
    ap.add_argument("--users", default="实验室研究员,工业设计团队")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    ensure_dir(os.path.join(args.run, "evidence"))
    project = load_json(args.project)
    parts = project["parts"]
    ev_brief = [{"kind": "text", "ref": "brief.md#§0-§7", "note": "设计输入：定位/指标/约束/验收口径"}]
    ev_flow = ([{"kind": "text", "ref": "evidence/flow_handwritten.md", "note": "手绘流程转录"}]
               if args.flow and os.path.exists(args.flow) else [])
    ev_img = [{"kind": "text", "ref": "brief.md#§3", "note": "设计稿右侧视图（1 px = 1 mm）"}]

    b = B.Builder(args.run)

    # ---------------------------------------------------------------- 1 产品定义
    b.node("PRD-01", None, 1, "产品定义", "这个产品是什么、给谁用、用什么指标判断做成了",
           "module", "confirmed", 0.95, evidence=ev_img + ev_brief)
    b.leaf("PRD-11", "PRD-01", 2, "功能需求",
           "储能与放电、6 级时序、屏显、红点瞄具、2 s 换电、安全互锁、故障保护",
           "requirement", "confirmed", 0.9,
           ["七条功能各有一条可执行验收；缺一不改版"], evidence=ev_brief)
    b.leaf("PRD-12", "PRD-01", 2, "性能指标",
           "285.5 J 储能 / 46.8 m/s 初速 / ≤3 MOA / ≤3.2 kg / 6 发每分钟",
           "requirement", "inferred", 0.7,
           ["每项指标有目标值、代入公式与判定阈值（G11 复算）"], evidence=ev_brief,
           inference="mechanism")
    b.leaf("PRD-13", "PRD-01", 2, "约束与合规",
           "演示件定位、非武器口径、450 V 电气安全、电池运输与仿真枪认定边界",
           "requirement", "inferred", 0.6,
           ["列出适用法规与判断要素；未取得的认定写“未认定”，不得暗示已合规"],
           evidence=ev_brief, inference="mechanism",
           note="按《枪支管理法》《仿真枪认定标准》口径写边界，不给操作指引")
    b.node("PRD-14", "PRD-01", 2, "关键外购件与降级路径",
           "哪些件靠外购、失效模式是什么、拿不到货时怎么降级", "requirement", "gap", 0.35,
           evidence=ev_brief, inference="mechanism",
           note="三类件均为现货，但脉冲寿命/直线度/低温容量无实测，见 TECH_READINESS.md")
    b.leaf("PRD-141", "PRD-14", 3, "脉冲电容组 6 × 470 µF / 450 V",
           "285.5 J 储能与 360 A 峰值的能量源", "requirement", "gap", 0.3,
           ["给出容值/ESR/脉冲击穿次数与降级方案（8 × 330 µF）"], evidence=ev_brief,
           inference="mechanism", note="寿命与反极性保护未实测")
    b.leaf("PRD-142", "PRD-14", 3, "6S 5 Ah 智能电池包",
           "111 Wh、30C 放电与 2 s 换电的能量前提", "requirement", "gap", 0.3,
           ["给出放电倍率、低温容量保持与 BMS 保护点"], evidence=ev_brief,
           inference="mechanism", note="−20 ℃ 容量保持率无实测数据")
    b.leaf("PRD-143", "PRD-14", 3, "PEEK 导轨管 φ24 × φ20 × 400",
           "非磁性、绝缘、耐磨的弹丸导向件", "requirement", "gap", 0.3,
           ["给出长径比、直线度与灌封同轴度公差链"], evidence=ev_brief,
           inference="mechanism", note="来料直线度需实测，本交付按 0.10 mm/400 mm 假设")

    # ---------------------------------------------------------------- 2 外观拆解
    b.node("APP-01", None, 1, "外观拆解", "从设计稿拆出的外观件，以及分段 / 合模关系",
           "module", "confirmed", 0.95, evidence=ev_img)
    l1 = sorted([p for p in parts if p["level"] == 1 and str(p["id"]).startswith("A")],
                key=lambda p: p["id"])
    for k, part in enumerate(l1, 1):
        pid = f"APP-1{k}"
        vis = part.get("visibility")
        b.node(pid, "APP-01", 2, part["label"], part.get("function", ""), "appearance",
               "confirmed" if vis == "visible" else "inferred",
               1.0 if vis == "visible" else 0.75, evidence=ev_img,
               inference="front_view" if vis == "visible" else "occlusion",
               note=f'原图 bbox {part.get("bbox_norm")}，visibility={vis}')
        kids = [p for p in parts if p.get("parent") == part["id"] and p["level"] == 2]
        kids.sort(key=lambda p: [int(x) for x in re.findall(r"\d+", p["id"])])
        for j, kid in enumerate(kids, 1):
            b.leaf(f"{pid}{j}", pid, 3, kid["label"], kid.get("function", ""), "appearance",
                   "confirmed" if kid.get("visibility") == "visible" else "inferred",
                   1.0 if kid.get("visibility") == "visible" else 0.75,
                   [f'{kid["label"]} 的轮廓与设计稿 bbox 偏差 ≤ 2 mm',
                    f'{kid["label"]} 的材质与色系在交付包中有记录'],
                   evidence=ev_img,
                   inference="front_view" if kid.get("visibility") == "visible" else "occlusion")
    for k, part in enumerate([p for p in parts if p["level"] == 1
                              and str(p["id"]).startswith("M")], 1):
        b.leaf(f"APP-8{k}", "APP-01", 2, part["label"], part.get("function", ""),
               "appearance", "inferred", 0.6,
               [f'{part["label"]} 的接口与包络写入 spec，外购件不逆向'],
               evidence=ev_img, inference="occlusion",
               note="外购总成：只定义接口与包络，不自制")
    b.node("APP-91", "APP-01", 2, "分段与合模", "哪些外观件分段、段间怎么接、分型面在哪",
           "appearance", "inferred", 0.6, evidence=ev_brief, inference="mechanism")
    b.leaf("APP-911", "APP-91", 3, "上/下壳三段分件",
           "620 mm 总长超过 FDM 幅面，按 180–200 mm 分三段，段间燕尾 + M3 自攻",
           "appearance", "inferred", 0.6,
           ["每段 ≤210 mm，段间错位 ≤0.15 mm，看不到缝"], evidence=ev_brief,
           inference="mechanism")
    b.leaf("APP-912", "APP-91", 3, "显示压圈独立",
           "压住 1.3 英寸屏并抑制眩光，压圈与上壳单边间隙 0.10–0.20 mm",
           "appearance", "inferred", 0.6,
           ["压圈不夹伤屏边，拆装 5 次后间隙不变"], evidence=ev_brief,
           inference="mechanism")
    b.leaf("APP-913", "APP-91", 3, "外露线圈护环与发光饰条",
           "科幻形态的主要视觉锚点：三道切角护环 + 导光条",
           "appearance", "inferred", 0.55,
           ["护环与线圈单边间隙 ≥1.5 mm，不参与承力"], evidence=ev_brief,
           inference="mechanism")

    # ---------------------------------------------------------------- 3 结构工程
    b.node("STR-01", None, 1, "结构工程", "承载路径、连接方式、零件选型与数学校核",
           "module", "inferred", 0.8, evidence=ev_brief, inference="mechanism")
    b.node("STR-11", "STR-01", 2, "结构方案", "主承力路径与工程件划分", "structure",
           "inferred", 0.8, evidence=ev_brief, inference="mechanism")
    eng_rows = [
        ("STR-111", "主梁", "E1", "串起 6 级线圈、控制板托盘与托座，承受脉冲反力", "7075-t6", "cnc_aluminum"),
        ("STR-112", "线圈座环", "E2", "定心线圈并承受 62 N 脉冲反力（6 件）", "7075-t6", "cnc_aluminum"),
        ("STR-113", "导轨支承座", "E3", "两端支承导轨管，决定膛线同轴度（2 件）", "7075-t6", "cnc_aluminum"),
        ("STR-114", "电池闸门锁扣", "E4", "单手 2 s 换电，二次保险防误开", "pa12", "sls"),
        ("STR-115", "扳机护圈", "E5", "戴手套可扣，兼作扳机止挡", "pa12", "sls"),
        ("STR-116", "控制板托盘", "E6", "托住 60×45 控制板并做线束固定", "pa12", "sls"),
        ("STR-117", "瞄具底座", "E7", "21 mm 导轨 + 双定位销，拆装复零", "7075-t6", "cnc_aluminum"),
        ("STR-118", "枪口环座", "E8", "定心导轨管端面并安装枪口护环", "7075-t6", "cnc_aluminum"),
        ("STR-119", "托座", "E9", "抵肩面与后坐吸能垫安装面", "pa12", "sls"),
    ]
    for nid, label, src, intent, material, process in eng_rows:
        b.leaf(nid, "STR-11", 3, label, intent, "structure", "inferred", 0.7,
               [f"{label} 通过 manufacturable-part-gate 六道门禁，verdict ∈ {{PASS, PASS_WITH_WARN}}",
                f"{label} 的材料与工艺可解析（{material} / {process}），且有名义尺寸图"],
               evidence=ev_brief, inference="mechanism",
               note=f"来源标注件 {src}；第三维为显式假设")
    b.node("STR-12", "STR-01", 2, "连接与紧固", "接口自由度、紧固件与防松", "structure",
           "inferred", 0.7, evidence=ev_brief, inference="mechanism")
    b.leaf("STR-121", "STR-12", 3, "M3 螺钉连接与防松",
           "线圈座环 4 颗 M3、主梁 8 颗 M3，全部加螺纹胶并标扭矩",
           "structure", "inferred", 0.7,
           ["给出预紧力与扭矩，预紧力 ≤0.7×Sy×As，且振动后残余预紧 ≥70%"],
           evidence=ev_brief, inference="mechanism")
    b.leaf("STR-122", "STR-12", 3, "接口与自由度约束",
           "每个配合面约束哪些自由度，是否过约束（导轨管两端支承是典型过约束点）",
           "structure", "inferred", 0.65,
           ["六自由度逐项有归属；两端支承一处做长槽释放轴向自由度"],
           evidence=ev_brief, inference="mechanism")
    b.node("STR-13", "STR-01", 2, "数学陈述", "解释原理与基本设计公式", "structure",
           "inferred", 0.75, evidence=ev_brief, inference="mechanism")
    b.leaf("STR-131", "STR-13", 3, "储能与能量转换",
           "E = ½CU²、KE = ½mv²、η = KE/E；单级 47.6 J、总 285.5 J",
           "structure", "inferred", 0.8,
           ["公式、代入值与结论写进 DESIGN_MATH.md，且与 G11 报告一致"],
           evidence=ev_brief, inference="mechanism")
    b.leaf("STR-132", "STR-13", 3, "RLC 脉冲放电",
           "i(t) = (U/ωL)e^(−αt)sin(ωt)，α = R/2L，ω = √(ω0²−α²)",
           "structure", "inferred", 0.75,
           ["峰值电流、脉宽、∫i²dt 三个量给出解析解并与数值积分互证"],
           evidence=ev_brief, inference="mechanism")
    b.leaf("STR-133", "STR-13", 3, "后坐冲量与抵肩力",
           "p = m·v，F_avg = p/Δt；1.17 N·s 冲量摊到 30 ms",
           "structure", "inferred", 0.7,
           ["抵肩峰值力 ≤300 N、平均 ≤120 N，且吸能垫压缩 ≤3 mm"],
           evidence=ev_brief, inference="mechanism")
    b.leaf("STR-134", "STR-13", 3, "导轨弯曲与脉冲挠度",
           "简支梁 δ = FL³/(48EI)，σ = FL/(4W)；导轨跨距 380 mm",
           "structure", "inferred", 0.7,
           ["δ ≤0.5 mm，σ ≤Sy/2，且与有限差分结果互证"], evidence=ev_brief,
           inference="mechanism")
    b.node("STR-14", "STR-01", 2, "综合精度预算（≤3 MOA）",
           "把「打得准」拆成可测的四项误差并做 RSS", "structure", "inferred", 0.7,
           evidence=ev_brief, inference="mechanism",
           note="用户明确要求：不能因为精度问题导致产品不适用")
    b.leaf("STR-141", "STR-14", 3, "导轨直线度与两座同轴度",
           "两支承座 Φ26H8 同轴度 0.03 mm，管来料直线度 0.10/400 mm",
           "structure", "inferred", 0.65,
           ["同轴度用三坐标或芯棒检验，≤0.03 mm"], evidence=ev_brief,
           inference="mechanism")
    b.leaf("STR-142", "STR-14", 3, "瞄具复零与导轨贴合",
           "21 mm 导轨 + 双定位销，拆装复零 ≤0.5 MOA",
           "structure", "inferred", 0.65,
           ["拆装 10 次后 25 m 落点偏移 ≤3.6 mm"], evidence=ev_brief,
           inference="mechanism")
    b.leaf("STR-143", "STR-14", 3, "弹丸-膛配合",
           "弹丸 φ12，管內径 φ20，同轴度靠 3D 打印定位工装保证 0.2 mm",
           "structure", "inferred", 0.6,
           ["装填后弹丸轴线与管轴线夹角 ≤0.35 mrad"], evidence=ev_brief,
           inference="mechanism")
    b.leaf("STR-144", "STR-14", 3, "后坐扰动与握持刚度",
           "后坐 1.17 N·s 造成的枪口翻转 ≤0.2 mrad（由托座与握把共同承担）",
           "structure", "inferred", 0.6,
           ["RSS 后综合散布 ≤3 MOA 且 25 m 实测落点圆 ≤22 mm"], evidence=ev_brief,
           inference="mechanism")

    # ---------------------------------------------------------------- 4 电子电气
    b.node("ELE-01", None, 1, "电子电气", "储能、放电时序、控制板与安全互锁", "module",
           "inferred", 0.75, evidence=ev_brief, inference="mechanism")
    b.node("ELE-11", "ELE-01", 2, "储能与电池", "450 V 电容组、6S 电池包与充电链路",
           "electrical", "inferred", 0.75, evidence=ev_brief, inference="mechanism")
    b.leaf("ELE-111", "ELE-11", 3, "6 × 470 µF / 450 V 电容组",
           "单级 47.6 J，总 285.5 J；均压电阻 + 泄放电阻",
           "electrical", "inferred", 0.75,
           ["泄放 <5 s 至 <50 V；均压偏差 ≤5%；反极性保护有效"],
           evidence=ev_brief, inference="mechanism")
    b.leaf("ELE-112", "ELE-11", 3, "6S 5 Ah 智能电池包与升压充电",
           "22.2 V 升压到 450 V，60 W 恒功率，单发充电 ≤8 s",
           "electrical", "inferred", 0.7,
           ["充电时间、效率与放电倍率均有计算；低电保护点 3.0 V/cell"],
           evidence=ev_brief, inference="mechanism")
    b.leaf("ELE-113", "ELE-11", 3, "换电时序与机械断开",
           "闸门打开 → 高压泄放 → XT90-S 断开 → 新包插入 → 预充 → 允许发射",
           "electrical", "inferred", 0.7,
           ["换电 2 s 内完成；泄放未完成前 IGBT 使能被硬件拉低"],
           evidence=ev_brief, inference="mechanism")
    b.node("ELE-12", "ELE-01", 2, "控制板", "60×45 两层低压板的引脚级网表与布线",
           "electrical", "inferred", 0.75, evidence=ev_brief, inference="mechanism")
    b.leaf("ELE-121", "ELE-12", 3, "GS-CB1 控制板",
           "MCU / IMU / 环境光 / 5 V buck / 3.3 V LDO / 屏 / 红点 / 蜂鸣 / 6 路栅驱接口 / 电流采样",
           "electrical", "inferred", 0.75,
           ["Gerber 七层齐全，DFM 硬违规为 0，门禁产出 fab-package.zip",
            "ERC 硬项全过、布线 100% 布通、引脚级网表 0 问题"],
           evidence=ev_brief, inference="mechanism",
           note="由 product-chain/pcb_build.py 生成，网表唯一事实源 netlist_gauss.py")
    b.leaf("ELE-122", "ELE-12", 3, "高压侧接口（不布在控制板）",
           "IGBT 模块只从控制板取 6 路栅驱 PWM 与故障回读，功率回路独立母排",
           "electrical", "inferred", 0.7,
           ["栅驱与功率回路间距 ≥6 mm，且不在同一层走线"],
           evidence=ev_brief, inference="mechanism")
    b.node("ELE-13", "ELE-01", 2, "显示与瞄具接口", "1.3 英寸屏与红点供电/使能",
           "electrical", "inferred", 0.7, evidence=ev_brief, inference="mechanism")
    b.leaf("ELE-131", "ELE-13", 3, "1.3 英寸 IPS 屏",
           "SPI 240×240，3.3 V 供电，背光 PWM 调光（1 kHz 避开采样）",
           "electrical", "inferred", 0.7,
           ["刷新 ≥30 Hz 时 SPI 时钟 ≥24 MHz，且背光电流纹波 ≤5%"],
           evidence=ev_brief, inference="mechanism")
    b.leaf("ELE-132", "ELE-13", 3, "红点瞄具供电与使能",
           "CR2032 独立供电 + 板级使能脚，可硬件关断",
           "electrical", "inferred", 0.65,
           ["使能关断后瞄具漏电 <1 µA；开机自检能读到瞄具状态"],
           evidence=ev_brief, inference="mechanism")
    b.node("ELE-14", "ELE-01", 2, "高压安全", "爬电、绝缘、互锁与泄放", "electrical",
           "inferred", 0.75, evidence=ev_brief, inference="mechanism")
    b.leaf("ELE-141", "ELE-14", 3, "450 V 爬电与绝缘",
           "按 IPC-2221B 内外层间距表，450 V 取 ≥6 mm（B4 档 2.5 mm 的 2.4 倍裕量）",
           "electrical", "inferred", 0.75,
           ["实测 500 V 绝缘 ≥100 MΩ；沿面距离 ≥6 mm"],
           evidence=ev_brief, inference="mechanism")
    b.leaf("ELE-142", "ELE-14", 3, "安全互锁与故障保护",
           "三重互锁：闸门关到位 + 托座压力 + 双人钥匙；过流 10 µs 关断",
           "electrical", "inferred", 0.7,
           ["任一互锁断开时 IGBT 使能硬件拉低，且不依赖固件"],
           evidence=ev_brief, inference="mechanism")

    # ---------------------------------------------------------------- 5 固件（本交付只有接口）
    b.node("FW-01", None, 1, "固件与发射时序（本交付不含固件）",
           "只定义接口与时序约束，固件本体另立工作包", "module", "inferred", 0.5,
           evidence=ev_brief, inference="mechanism")
    b.leaf("FW-11", "FW-01", 2, "6 级触发时序",
           "弹丸位置触发（光电/线圈反电动势过零），级间延时 0.4–1.2 ms 可标定",
           "firmware", "inferred", 0.5,
           ["时序表可配置，掉电后保持；单级误触发时硬件限流生效"],
           evidence=ev_brief, inference="mechanism", note="时序参数需台架标定，本交付只给范围")
    b.leaf("FW-12", "FW-01", 2, "屏显与状态机",
           "电压/电量/档位/弹数/温度/故障码六项状态；故障优先级表",
           "firmware", "inferred", 0.5,
           ["六项状态各有数据源与刷新周期，故障态优先级高于正常显示"],
           evidence=ev_brief, inference="mechanism")

    # ---------------------------------------------------------------- 6 制造
    b.node("MFG-01", None, 1, "制造工艺", "板级制造、零件成型、装配与量产", "module",
           "inferred", 0.7, evidence=ev_brief, inference="mechanism")
    b.node("MFG-11", "MFG-01", 2, "PCB 制造", "Gerber → DFM → 打样", "manufacturing",
           "inferred", 0.75, evidence=ev_brief, inference="mechanism")
    b.leaf("MFG-111", "MFG-11", 3, "Gerber 与 DFM",
           "七层制造文件 + 厂家能力基线比对", "manufacturing", "inferred", 0.8,
           ["intake / gerber / dfm 三道报告 pass，硬违规为 0"], evidence=ev_brief,
           inference="mechanism")
    b.node("MFG-12", "MFG-01", 2, "结构件成型", "选材料、选工艺、出可制造模型",
           "manufacturing", "inferred", 0.75, evidence=ev_brief, inference="mechanism")
    b.leaf("MFG-121", "MFG-12", 3, "工艺路线",
           "7075-T6 CNC / PA12 SLS / PC FDM 样件 / 量产注塑",
           "manufacturing", "inferred", 0.75,
           ["每个结构件有 process 与 material，且与 partgate 工艺库一致"],
           evidence=ev_brief, inference="mechanism")
    b.node("MFG-13", "MFG-01", 2, "装配与工装", "装配顺序、扭矩与同轴度工装",
           "manufacturing", "inferred", 0.7, evidence=ev_brief, inference="mechanism")
    b.leaf("MFG-131", "MFG-13", 3, "装配顺序与扭矩",
           "先串主梁与座环（芯棒定位）→ 装导轨管 → 装控制板托盘 → 合壳 → 装瞄具",
           "manufacturing", "inferred", 0.7,
           ["装配步骤可被无经验者照做，且每步有检查点与扭矩值"],
           evidence=ev_brief, inference="mechanism")
    b.node("MFG-14", "MFG-01", 2, "量产与成本", "模具、节拍、成本与认证", "manufacturing",
           "gap", 0.35, evidence=ev_brief, inference="mechanism")
    b.leaf("MFG-141", "MFG-14", 3, "BOM 成本与模具",
           "小批量 10 台 BOM ≤8600 元（含 6 组电容与功率模块），注塑模具未报价",
           "manufacturing", "gap", 0.35,
           ["每个价格标注“参考价（未询价）”，模具费单列"], evidence=ev_brief,
           inference="mechanism")

    # ---------------------------------------------------------------- 7 验证
    b.node("TST-01", None, 1, "验证与认证", "机械 / 电气 / 环境 / 合规四类验证", "module",
           "inferred", 0.5, evidence=ev_brief, inference="mechanism")
    b.node("TST-11", "TST-01", 2, "机械测试", "跌落、扳机寿命、换电插拔寿命", "test",
           "gap", 0.3, evidence=ev_brief, inference="mechanism")
    b.leaf("TST-111", "TST-11", 3, "1.5 m 六面跌落",
           "胶条与托座先着地，壳体不开裂、瞄具不复零漂移 >0.5 MOA", "test", "gap", 0.3,
           ["跌落前后功能自检全过，壳体裂纹 ≤0.2 mm"], evidence=ev_brief,
           inference="mechanism", note="无跌落台，只做解析估算")
    b.node("TST-12", "TST-01", 2, "电气测试", "上电、纹波、耐压、泄放", "test", "gap", 0.3,
           evidence=ev_brief, inference="mechanism")
    b.leaf("TST-121", "TST-12", 3, "上电与绝缘耐压",
           "3.3 V 纹波 ≤30 mV、5 V ≤50 mV、500 V 绝缘 ≥100 MΩ、泄放 <5 s", "test",
           "gap", 0.3, ["示波器记录 20 MHz 带宽纹波并留波形"], evidence=ev_brief,
           inference="mechanism", note="未打样、未上电")
    b.node("TST-13", "TST-01", 2, "环境与可靠性", "高低温、湿热、寿命", "test", "gap", 0.25,
           evidence=ev_brief, inference="mechanism")
    b.leaf("TST-131", "TST-13", 3, "高低温循环",
           "−20~55 ℃ 循环 20 次，屏无坏点、瞄具复零 ≤0.5 MOA、容值漂移 ≤5%", "test",
           "gap", 0.25, ["循环后逐项复测并留记录"], evidence=ev_brief,
           inference="mechanism")
    b.node("TST-14", "TST-01", 2, "合规认证", "CE/FCC 预扫、UN38.3、仿真枪认定", "test",
           "gap", 0.2, evidence=ev_brief, inference="mechanism")
    b.leaf("TST-141", "TST-14", 3, "电磁与电池与认定路径",
           "30 MHz–1 GHz 预扫、UN38.3 运输、演示件认定", "test", "gap", 0.2,
           ["列出适用标准与送测路径；未取得写“未认证/未认定”"], evidence=ev_brief,
           inference="mechanism")

    # ---------------------------------------------------------------- 8 交付
    b.node("DLV-01", None, 1, "交付", "文档、模型、检验与回执", "module", "inferred", 0.7,
           evidence=ev_brief, inference="mechanism")
    b.leaf("DLV-11", "DLV-01", 2, "文档与教程",
           "设计说明、数学陈述、教程、说明书、装配说明、BOM、合规口径",
           "delivery", "inferred", 0.7,
           ["每份文档的数字都能追溯到 JSON/报告"], evidence=ev_brief, inference="mechanism")
    b.leaf("DLV-12", "DLV-01", 2, "模型与图纸",
           "生产 STEP、可打印 STL、2D 生产图、公差表", "delivery", "inferred", 0.75,
           ["STEP 由第三方内核回读通过，图纸与模型同尺寸口径"], evidence=ev_brief,
           inference="mechanism")
    b.leaf("DLV-13", "DLV-01", 2, "首件检验与回执",
           "FAI 模板 + 交付回执", "delivery", "inferred", 0.7,
           ["FAI 项数 ≥40，实测值留空待填"], evidence=ev_brief, inference="mechanism")
    b.leaf("DLV-14", "DLV-01", 2, "演示件用途声明",
           "说明书首屏写明“演示件、非武器、不得改制”，并给出受控场地要求",
           "delivery", "inferred", 0.7,
           ["声明出现在 README、说明书与交付回执三处"], evidence=ev_brief,
           inference="mechanism")

    draft = {
        "schema_version": B.SCHEMA,
        "spec_version": "v0-draft",
        "profile": "product-hardware",
        "product": {
            "name": args.name,
            "goal": args.goal,
            "users": [u.strip() for u in args.users.split(",") if u.strip()],
            "scope": ("概念设计 → 外观分段拆解 → 工程件 → 低压控制板 PCB → 解析仿真 → 制造与交付；"
                      "固件、高压功率级、实测与认定明确不在本交付"),
        },
        "nodes": b.nodes,
        "acceptance": b.acceptance,
        "conflicts": [
            {"id": "CF-01",
             "note": "输入是单张右侧视图（1 px = 1 mm），无俯视/正视；宽度、高度与孔位是设计假设",
             "resolution": "pending",
             "decision": "第三维按显式假设补齐，相关节点标 inferred，禁止写 confirmed"},
            {"id": "CF-02",
             "note": "脉冲电容、功率模块、PEEK 管为外购件，本环境无法验证其脉冲击穿与寿命",
             "resolution": "pending",
             "decision": "只定义接口与包络，进 PRD-14 与 gap，不写“已验证寿命”"},
            {"id": "CF-03",
             "note": "无工厂、无暗室、无跌落台、无高压试验台：打样、上电、认证与发射实测均无法执行",
             "resolution": "pending",
             "decision": "生成可被 DFM 校验的 Gerber/BOM 与可复算的解析估算；实测与认定一律标 gap"},
            {"id": "CF-04",
             "note": "电磁投射装置的法律属性依属地法规而异，工程文档不能替代主管部门认定",
             "resolution": "pending",
             "decision": "按「演示件、非武器」口径写边界与用途声明，认定结论留 gap"},
        ],
        "gaps": [n["id"] for n in b.nodes if n["status"] == "gap"],
        "meta": {
            "created_at": now_iso(),
            "evidence_path": os.path.abspath(args.brief),
            "evidence_sha256": sha256_file(args.brief),
            "parents": [],
            "cr": None,
            "note": "gauss_spec.py 由设计稿拆解 + 文字要求生成；待 schema_check",
        },
    }
    save_json(args.out, draft)
    print({"nodes": len(b.nodes), "acceptance": len(b.acceptance),
           "gaps": len(draft["gaps"]), "out": args.out})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
