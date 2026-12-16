"""LUMA One 的硬件 spec 树生成器（复用 impl-spec 的 Builder 结构，内容换产品）。

为什么单独一个脚本：build_spec_visual.py 的节点内容（机臂/桨/飞控）是 Atlas-4 写死的，
换产品不能靠改几个字符串。这里保留同一套 schema 与节点类型，只换产品内容与证据。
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
    ap = argparse.ArgumentParser(description="LUMA One 硬件 spec 树")
    ap.add_argument("--project", required=True)
    ap.add_argument("--brief", required=True)
    ap.add_argument("--flow", default="")
    ap.add_argument("--run", required=True)
    ap.add_argument("--name", default="LUMA One 掌上共生 AI 终端")
    ap.add_argument("--goal", default="把一份设计稿与文字要求编译成可制造、可验收、可改版的概念工程资产")
    ap.add_argument("--users", default="移动办公者,现场工程师")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    ensure_dir(os.path.join(args.run, "evidence"))
    project = load_json(args.project)
    parts = project["parts"]
    brief_clips = B.brief_clips(args.brief)
    ev_req = B.pick_clip(brief_clips, "功能", "需求", "指标")
    flow_ev = ([{"kind": "text", "ref": "evidence/flow_handwritten.md", "note": "手绘流程转录"}]
               if args.flow and os.path.exists(args.flow) else [])
    img_ev = [{"kind": "text", "ref": "brief.md#L1-L8", "note": "设计稿正视图（单视图）"}]

    b = B.Builder(args.run)

    # ---------------------------------------------------------------- 1 产品定义
    b.node("PRD-01", None, 1, "产品定义", "这个产品做什么、给谁用、用什么指标判断做成了",
           "module", "confirmed", 0.95, evidence=img_ev + ev_req)
    b.leaf("PRD-11", "PRD-01", 2, "功能需求", "常驻语音、在场感知、光语反馈、影像记录、隐私硬开关、底座协同",
           "requirement", "inferred", 0.8,
           ["六条功能各有一条可执行验收，缺一不改版"], evidence=ev_req)
    b.leaf("PRD-12", "PRD-01", 2, "性能指标", "96×61×9.8 mm / ≤92 g / 45 TOPS / 24 h 混合续航",
           "requirement", "inferred", 0.7,
           ["尺寸、重量、算力、续航四项均有目标值与测量方法"], evidence=ev_req)
    b.leaf("PRD-13", "PRD-01", 2, "约束与合规", "无线、电池、隐私与可维修性边界",
           "requirement", "inferred", 0.6,
           ["列出适用标准；未取得的认证写“未认证”，不得暗示已通过"], evidence=ev_req,
           note="CE/FCC/3C 与电池运输认证未做，只列路径")
    b.node("PRD-14", "PRD-01", 2, "技术前置与 TRL 分层",
           "哪些技术现在没有、要到什么成熟度才能量产", "requirement", "gap", 0.35,
           evidence=ev_req, inference="mechanism",
           note="3nm SoC / 固态电池 / microLED 光带均为外购待成熟件，见 TECH_READINESS.md")
    b.leaf("PRD-141", "PRD-14", 3, "3nm 异构 AI SoC（45 TOPS @ 8 W）",
           "本地 7B 模型首 token ≤600 ms 的算力前提", "requirement", "gap", 0.3,
           ["给出 TDP、NPU 算力、内存带宽与降级方案（4nm + 云端分流）"], evidence=ev_req,
           inference="mechanism", note="TRL 6：工程样片，未规模量产")
    b.leaf("PRD-142", "PRD-14", 3, "固态电池 4800 mAh（1S）",
           "9.8 mm 厚度内做到 24 h 续航的能量前提", "requirement", "gap", 0.25,
           ["给出能量密度、循环寿命、膨胀率与半固态降级方案"], evidence=ev_req,
           inference="mechanism", note="TRL 5：A 样，循环 300 次容量保持待验证")
    b.leaf("PRD-143", "PRD-14", 3, "2.1 英寸环形 microLED 光带",
           "1200 nits / 120 Hz 的光语载体", "requirement", "gap", 0.3,
           ["给出亮度、像素密度、功耗与 AMOLED 降级方案"], evidence=ev_req,
           inference="mechanism", note="TRL 6：小批样品，成本仍高")

    # ---------------------------------------------------------------- 2 外观拆解
    b.node("APP-01", None, 1, "外观拆解", "从设计稿拆出的外观件，以及合模 / 分件关系",
           "module", "confirmed", 0.95, evidence=img_ev)
    l1 = sorted([p for p in parts if p["level"] == 1 and str(p["id"]).startswith("A")],
                key=lambda p: p["id"])
    for k, part in enumerate(l1, 1):
        pid = f"APP-1{k}"
        vis = part.get("visibility")
        b.node(pid, "APP-01", 2, part["label"], part.get("function", ""), "appearance",
               "confirmed" if vis == "visible" else "inferred",
               1.0 if vis == "visible" else 0.75, evidence=img_ev,
               inference="front_view" if vis == "visible" else "occlusion",
               note=f'原图 bbox {part.get("bbox_norm")}，visibility={vis}')
        kids = [p for p in parts if p.get("parent") == part["id"] and p["level"] == 2]
        kids.sort(key=lambda p: [int(x) for x in re.findall(r"\d+", p["id"])])
        for j, kid in enumerate(kids, 1):
            b.leaf(f"{pid}{j}", pid, 3, kid["label"], kid.get("function", ""), "appearance",
                   "confirmed" if kid.get("visibility") == "visible" else "inferred",
                   1.0 if kid.get("visibility") == "visible" else 0.75,
                   [f'{kid["label"]} 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）',
                    f'{kid["label"]} 的材质与色系在交付包中有记录'],
                   evidence=img_ev,
                   inference="front_view" if kid.get("visibility") == "visible" else "occlusion")
    for k, part in enumerate([p for p in parts if p["level"] == 1
                              and str(p["id"]).startswith("M")], 1):
        b.leaf(f"APP-8{k}", "APP-01", 2, part["label"],
               part.get("function", ""), "appearance", "inferred", 0.6,
               [f'{part["label"]} 的接口与包络写入 spec，外购件不逆向'],
               evidence=img_ev, inference="occlusion",
               note="外购/待成熟总成：只定义接口与包络，不自制")
    b.node("APP-91", "APP-01", 2, "合模与分件", "哪些外观件合为一个模具件，分型面放在哪里",
           "appearance", "inferred", 0.55, evidence=flow_ev, inference="mechanism")
    b.leaf("APP-911", "APP-91", 3, "上壳 / 下壳分件",
           "要拆机维修，上下壳分件，四周 R10 圆角对齐", "appearance", "inferred", 0.6,
           ["分型面沿最大投影轮廓，无侧向倒扣"], evidence=flow_ev, inference="mechanism")
    b.leaf("APP-912", "APP-91", 3, "显示压圈独立",
           "压住 microLED 光带，遮住灯珠边缘", "appearance", "inferred", 0.55,
           ["压圈与上壳单边间隙 0.10–0.20 mm，不夹伤光带"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("APP-913", "APP-91", 3, "侧胶条与壳体同色系",
           "左右胶条先着地，吸收 1.2 m 跌落能量", "appearance", "inferred", 0.5,
           ["胶条硬度低于壳体，压缩 0.5 mm 后不与壳体干涉"], evidence=flow_ev,
           inference="mechanism")

    # ---------------------------------------------------------------- 3 结构工程
    b.node("STR-01", None, 1, "结构工程", "承载路径、连接方式、零件选型与数学校核",
           "module", "inferred", 0.8, evidence=img_ev + flow_ev, inference="mechanism")
    b.node("STR-11", "STR-01", 2, "结构方案", "主承力路径与工程件划分", "structure",
           "inferred", 0.75, evidence=flow_ev + img_ev, inference="mechanism")
    eng_rows = [
        ("STR-111", "中框承力板", "A1.3", "承 SoM、电池与螺钉，兼作天线地", "6061-t6", "cnc_aluminum"),
        ("STR-112", "电池托架", "A2.1", "托住电池，留膨胀间隙", "pa12", "sls"),
        ("STR-113", "相机支架", "A3.1", "保证光轴与上壳窗口同轴", "6061-t6", "cnc_aluminum"),
        ("STR-114", "触点支架", "A5.2", "固定 4 枚 pogo 弹针共面", "pa12", "sls"),
        ("STR-115", "按键支架", "A6.2", "固定轻触开关与压感 FPC", "pa12", "sls"),
        ("STR-116", "底座本体", "A5.1", "承托整机，藏磁吸环与弹针", "pa12", "sls"),
    ]
    for nid, label, src, intent, material, process in eng_rows:
        b.leaf(nid, "STR-11", 3, label, intent, "structure", "inferred", 0.7,
               [f"{label} 通过 manufacturable-part-gate 六道门禁，verdict ∈ {{PASS, PASS_WITH_WARN}}",
                f"{label} 的材料与工艺可解析（{material} / {process}），且有名义尺寸图"],
               evidence=img_ev, inference="mechanism",
               note=f"来源标注件 {src}；尺寸按名义假设")
    b.node("STR-12", "STR-01", 2, "连接与紧固", "接口自由度、紧固件与防松", "structure",
           "inferred", 0.65, evidence=flow_ev, inference="mechanism")
    b.leaf("STR-121", "STR-12", 3, "M3 自攻螺纹连接",
           "4 颗 M3 从底部进入中框，预紧力可复算", "structure", "inferred", 0.65,
           ["给出预紧力与拧紧扭矩，且预紧力 ≤ 0.7×Sy×As"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("STR-122", "STR-12", 3, "接口与自由度约束",
           "每个配合面约束哪些自由度，是否过约束", "structure", "inferred", 0.6,
           ["六自由度逐项有归属，无重复约束（partgate G1 通过）"], evidence=flow_ev,
           inference="mechanism")
    b.node("STR-13", "STR-01", 2, "数学陈述", "解释原理与基本设计公式", "structure",
           "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    for nid, label, intent in [
        ("STR-131", "板弯曲与跌落冲击", "σ = M·c/I，δ = F·L³/(3EI)，判断 1.2 m 跌落下壳体是否屈服"),
        ("STR-132", "误差预算（RSS）", "RSS = √Σeᵢ²，判断相机光轴与显示压圈能否装配达标"),
        ("STR-133", "热漂移", "ΔL = α·L·ΔT，判断温升对光轴与压圈间隙的影响"),
        ("STR-134", "一阶模态与共振裕度", "f₁ = (β₁²/2π)·√(EI/(ρAL⁴))，避开触觉马达激励频率 ±20%"),
        ("STR-135", "整机质量与握持力矩", "m = ΣρV，M = m·g·x_cg，判断单手握持是否疲劳"),
    ]:
        b.leaf(nid, "STR-13", 3, label, intent, "structure", "inferred", 0.72,
               [f"{label} 有公式、输入、结果与假设四项，可被第三人复算"],
               evidence=flow_ev, inference="mechanism")
    b.node("STR-14", "STR-01", 2, "仿真与校核", "结构 / 热 / 电磁 / 声学四类仿真", "structure",
           "gap", 0.3, evidence=flow_ev, inference="mechanism")
    for nid, label, intent in [
        ("STR-141", "结构有限元", "跌落与按压工况的应力云图（本回合只有闭式解 + 解析估算）"),
        ("STR-142", "热仿真", "SoC 结温与外壳温度（本回合只有一维热阻 + 集总热容）"),
        ("STR-143", "电磁兼容仿真", "60 GHz 感知与 WiFi 共存（本回合只有腔模与孔径估算）"),
        ("STR-144", "声学仿真", "四麦阵列远场拾音与定向扬声器（本回合未做）"),
    ]:
        b.leaf(nid, "STR-14", 3, label, intent, "structure", "gap", 0.3,
               [f"{label} 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成"],
               evidence=flow_ev, inference="mechanism",
               note="环境无商业 FE/CFD/声学求解器：本回合只做能手算复核的估算，仿真明确标 gap")
    b.node("STR-15", "STR-01", 2, "零件库与选型", "现成件优先：SoM、电池、光带、相机、弹针", "structure",
           "inferred", 0.75, evidence=flow_ev, inference="mechanism")
    for nid, label, intent in [
        ("STR-151", "计算模块选型", "按算力/TDP/封装选外购 SoM，不自定义 SoC"),
        ("STR-152", "电池与弹针选型", "1S 固态电池 + 4 触点 pogo，记录料号与许可"),
        ("STR-153", "材料与工艺选型", "承力件 6061-T6，壳体 PC，胶条 PETG，托架 SLS PA12"),
    ]:
        b.leaf(nid, "STR-15", 3, label, intent, "structure", "inferred", 0.7,
               [f"{label} 的每个外购件都有料号、许可、库存与来源"], evidence=flow_ev,
               inference="mechanism")
    b.node("STR-16", "STR-01", 2, "尺寸链", "壳体-中框-电池-压圈的关键配合链", "structure",
           "inferred", 0.65, evidence=flow_ev, inference="mechanism")
    b.leaf("STR-161", "STR-16", 3, "壳体合缝与压圈间隙",
           "上壳 + 光带 + 压圈 + 中框 的堆叠链，极值法与统计法各算一遍", "structure",
           "inferred", 0.65, ["单边间隙落在 0.05–0.25 mm，且最坏情况不夹伤光带"],
           evidence=flow_ev, inference="mechanism")

    # ---------------------------------------------------------------- 4 电子电气
    b.node("ELE-01", None, 1, "电子电气", "供电、计算、影像、音频、隐私与接口", "module",
           "inferred", 0.7, evidence=img_ev + flow_ev, inference="mechanism")
    b.node("ELE-11", "ELE-01", 2, "供电与电池", "电压平台、容量、充电与保护", "electrical",
           "inferred", 0.65, evidence=flow_ev, inference="mechanism")
    b.leaf("ELE-111", "ELE-11", 3, "1S 固态电池包",
           "3.8 V / 4800 mAh / 18.24 Wh，带 NTC 与保护板", "electrical", "inferred", 0.6,
           ["容量与放电倍率满足续航指标，且低压保护阈值写入固件"], evidence=flow_ev,
           inference="mechanism", note="固态电芯为外购待成熟件（TRL 5）")
    b.leaf("ELE-112", "ELE-11", 3, "buck + LDO 电源树",
           "VBAT → 5 V（MP1584）→ 3.3 V（AMS1117），5 V 轨 1 A", "electrical",
           "inferred", 0.7,
           ["纹波 ≤ 30 mV，5 V 压降 ≤ 3%，环路相位裕度 ≥ 45°"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("ELE-113", "ELE-11", 3, "底座充电与磁吸",
           "底座内充电器对电池包充电，载板只取 5 V", "electrical", "inferred", 0.55,
           ["pogo 4 触点接触电阻 ≤ 50 mΩ，反接不损坏"], evidence=flow_ev,
           inference="mechanism")
    b.node("ELE-12", "ELE-01", 2, "主控与载板", "载板功能块、层叠与接口", "electrical",
           "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    b.leaf("ELE-121", "ELE-12", 3, "LUM-CB1 载板",
           "60×45 mm 两层板：SoM 站点、IMU、环境光、电源、USB-C、显示/相机/音频/底座/调试",
           "electrical", "inferred", 0.7,
           ["Gerber 七层齐全，DFM 无硬违规，门禁输出 fab-package.zip",
            "BOM/CPL 与板文件同批哈希一致", "ERC 硬项全过、布线 100% 布通"],
           evidence=flow_ev, inference="mechanism",
           note="由 product-chain/pcb_build.py 生成，网表唯一事实源 netlist_luma.py")
    b.node("ELE-13", "ELE-01", 2, "影像与显示", "12MP 相机、microLED 光带与压圈", "electrical",
           "inferred", 0.65, evidence=flow_ev, inference="mechanism")
    b.leaf("ELE-131", "ELE-13", 3, "12MP 相机与硬件断电",
           "机械快门 + 物理断路，按下即拍，只进本地加密分区", "electrical", "inferred", 0.6,
           ["断路后相机电流 < 1 µA，且固件能读到断路状态"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("ELE-132", "ELE-13", 3, "microLED 光带与压圈",
           "2.1 英寸 1200 nits / 120 Hz，压圈单边间隙 0.10–0.20 mm", "electrical",
           "inferred", 0.55,
           ["亮度与色域达标，压圈不遮挡有效显示区"], evidence=flow_ev,
           inference="mechanism", note="光带为外购待成熟件（TRL 6）")
    b.node("ELE-14", "ELE-01", 2, "音频与触觉", "四麦阵列、定向扬声器、线性马达", "electrical",
           "inferred", 0.6, evidence=flow_ev, inference="mechanism")
    b.leaf("ELE-141", "ELE-14", 3, "四麦阵列与定向声场",
           "5 m 唤醒率 ≥95%，1 m 声压 78 dB", "electrical", "inferred", 0.55,
           ["安静室内 100 次唤醒成功 ≥95 次，误唤醒 ≤1 次/24 h"], evidence=flow_ev,
           inference="mechanism")
    b.node("ELE-15", "ELE-01", 2, "隐私与安全", "硬件断路开关、安全元件、本地加密", "electrical",
           "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    b.leaf("ELE-151", "ELE-15", 3, "麦克风 / 相机物理断路",
           "拨杆在电路上真断电，不依赖固件", "electrical", "inferred", 0.7,
           ["断路时麦克风偏置电流为 0，固件读到 GPIO 低电平"], evidence=flow_ev,
           inference="mechanism")
    b.node("ELE-16", "ELE-01", 2, "天线与 EMC", "WiFi/BT/UWB/60 GHz 共存与屏蔽", "electrical",
           "inferred", 0.55, evidence=flow_ev, inference="mechanism")
    b.leaf("ELE-161", "ELE-16", 3, "天线布局与地平面",
           "中框兼作天线地，塑料壳体开窗", "electrical", "inferred", 0.5,
           ["天线净空 ≥3 mm，整机 OTA 效率 ≥40%"], evidence=flow_ev, inference="mechanism")

    # ---------------------------------------------------------------- 5 固件与 AI
    b.node("FW-01", None, 1, "固件与 AI 运行时", "唤醒、推理、光语、隐私与更新", "module",
           "inferred", 0.55, evidence=flow_ev, inference="mechanism")
    b.node("FW-11", "FW-01", 2, "本地推理运行时", "7B 模型 + 量化 + KV 缓存管理", "firmware",
           "inferred", 0.55, evidence=flow_ev, inference="mechanism")
    b.leaf("FW-111", "FW-11", 3, "7B 本地推理",
           "INT4 量化，首 token ≤600 ms，断网可用", "firmware", "inferred", 0.55,
           ["首 token 与持续吞吐有记录，且掉网后功能不降级到不可用"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("FW-112", "FW-11", 3, "云端分流与降级",
           "本地做摘要/翻译/日程，云端做长文与检索", "firmware", "inferred", 0.5,
           ["云端不可达时自动退回本地，不丢会话"], evidence=flow_ev, inference="mechanism")
    b.node("FW-12", "FW-01", 2, "唤醒与光语", "离线唤醒、状态机与光语编码", "firmware",
           "inferred", 0.55, evidence=flow_ev, inference="mechanism")
    b.leaf("FW-121", "FW-12", 3, "离线唤醒词",
           "低功耗常驻，误唤醒可控", "firmware", "inferred", 0.5,
           ["待机功耗 ≤2 mW，唤醒延迟 ≤300 ms"], evidence=flow_ev, inference="mechanism")
    b.leaf("FW-122", "FW-12", 3, "光语编码",
           "颜色/流向/呼吸频率表达在听/在想/完成/拒绝/低电", "firmware", "inferred", 0.5,
           ["五种状态 1 m 可辨，色弱用户有第二编码（亮度/节奏）"], evidence=flow_ev,
           inference="mechanism")
    b.node("FW-13", "FW-01", 2, "隐私与安全", "本地优先、加密分区、审计", "firmware",
           "inferred", 0.6, evidence=flow_ev, inference="mechanism")
    b.leaf("FW-131", "FW-13", 3, "本地加密分区",
           "照片与转写只进本地加密盘，默认不上云", "firmware", "inferred", 0.6,
           ["断网可用；上云必须逐次显式授权"], evidence=flow_ev, inference="mechanism")

    # ---------------------------------------------------------------- 6 制造
    b.node("MFG-01", None, 1, "制造工艺", "板级制造、零件成型、装配与量产", "module",
           "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    b.node("MFG-11", "MFG-01", 2, "PCB 制造", "Gerber → DFM → 打样", "manufacturing",
           "inferred", 0.75, evidence=flow_ev, inference="mechanism")
    b.leaf("MFG-111", "MFG-11", 3, "Gerber 与 DFM",
           "七层制造文件 + 厂家能力基线比对", "manufacturing", "inferred", 0.8,
           ["intake / gerber / dfm 三道报告 pass，硬违规为 0"], evidence=flow_ev,
           inference="mechanism")
    b.node("MFG-12", "MFG-01", 2, "结构件成型", "选材料、选工艺、出可制造模型", "manufacturing",
           "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    b.leaf("MFG-121", "MFG-12", 3, "工艺路线",
           "CNC 铝件 / SLS 尼龙 / FDM 外壳样件 / 注塑量产", "manufacturing", "inferred", 0.7,
           ["每个结构件有 process 与 material，且与 partgate 工艺库一致"], evidence=flow_ev,
           inference="mechanism")
    b.node("MFG-13", "MFG-01", 2, "装配与工装", "装配顺序、扭矩与定位工装", "manufacturing",
           "inferred", 0.6, evidence=flow_ev, inference="mechanism")
    b.leaf("MFG-131", "MFG-13", 3, "装配顺序与扭矩",
           "先装中框与电池，再合壳，M3 扭矩按预紧力反算", "manufacturing", "inferred", 0.6,
           ["装配步骤可被无经验者照做，且每步有检查点"], evidence=flow_ev,
           inference="mechanism")
    b.node("MFG-14", "MFG-01", 2, "量产与成本", "模具、节拍、成本与认证", "manufacturing",
           "gap", 0.35, evidence=flow_ev, inference="mechanism")
    b.leaf("MFG-141", "MFG-14", 3, "BOM 成本与模具",
           "小批量 100 台 BOM ≤2650 元，注塑模具未报价", "manufacturing", "gap", 0.35,
           ["每个价格标注“参考价（未询价）”，模具费单列"], evidence=flow_ev,
           inference="mechanism")

    # ---------------------------------------------------------------- 7 验证
    b.node("TST-01", None, 1, "验证与认证", "机械 / 电气 / 环境 / 合规四类验证", "module",
           "inferred", 0.5, evidence=flow_ev, inference="mechanism")
    b.node("TST-11", "TST-01", 2, "机械测试", "跌落、按压、插拔寿命", "test", "gap", 0.3,
           evidence=flow_ev, inference="mechanism")
    b.leaf("TST-111", "TST-11", 3, "1.2 m 六面跌落",
           "胶条先着地，壳体不开裂、功能不失效", "test", "gap", 0.3,
           ["跌落前后功能自检全过，壳体裂纹 ≤0.2 mm"], evidence=flow_ev,
           inference="mechanism", note="无跌落台，只做解析估算")
    b.node("TST-12", "TST-01", 2, "电气测试", "上电、纹波、压降、SI", "test", "gap", 0.3,
           evidence=flow_ev, inference="mechanism")
    b.leaf("TST-121", "TST-12", 3, "上电与纹波",
           "5 V 纹波 ≤30 mV，3.3 V ≤15 mV", "test", "gap", 0.3,
           ["示波器记录 20 MHz 带宽纹波，留波形截图"], evidence=flow_ev,
           inference="mechanism", note="未打样、未上电")
    b.node("TST-13", "TST-01", 2, "环境与可靠性", "高低温、湿热、寿命", "test", "gap", 0.25,
           evidence=flow_ev, inference="mechanism")
    b.leaf("TST-131", "TST-13", 3, "高低温循环",
           "-10~45 ℃ 循环 20 次，压圈不夹伤光带", "test", "gap", 0.25,
           ["循环后光带无坏点，间隙仍在 0.05–0.25 mm"], evidence=flow_ev,
           inference="mechanism")
    b.node("TST-14", "TST-01", 2, "合规认证", "CE/FCC/3C、电池运输、隐私", "test", "gap", 0.2,
           evidence=flow_ev, inference="mechanism")
    b.leaf("TST-141", "TST-14", 3, "无线与电池认证",
           "WiFi/BT/UWB/60 GHz 与 1S 固态电池", "test", "gap", 0.2,
           ["列出适用标准与送测路径；未取得写“未认证”"], evidence=flow_ev,
           inference="mechanism")

    # ---------------------------------------------------------------- 8 交付
    b.node("DLV-01", None, 1, "交付", "文档、模型、检验与回执", "module", "inferred", 0.7,
           evidence=flow_ev, inference="mechanism")
    b.leaf("DLV-11", "DLV-01", 2, "文档与教程",
           "设计说明、教程、说明书、装配说明、BOM", "delivery", "inferred", 0.7,
           ["每份文档的数字都能追溯到 JSON/报告"], evidence=flow_ev, inference="mechanism")
    b.leaf("DLV-12", "DLV-01", 2, "模型与图纸",
           "生产 STEP、可打印 STL、2D 生产图、公差表", "delivery", "inferred", 0.75,
           ["STEP 由第三方内核回读通过，图纸与模型同尺寸口径"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("DLV-13", "DLV-01", 2, "首件检验与回执",
           "FAI 模板 + 交付回执", "delivery", "inferred", 0.7,
           ["FAI 项数 ≥40，实测值留空待填"], evidence=flow_ev, inference="mechanism")

    draft = {
        "schema_version": B.SCHEMA,
        "spec_version": "v0-draft",
        "profile": "product-hardware",
        "product": {
            "name": args.name,
            "goal": args.goal,
            "users": [u.strip() for u in args.users.split(",") if u.strip()],
            "scope": "概念设计 → 外观拆解 → 工程件 → 载板 PCB → 制造与交付；未做处标 gap",
        },
        "nodes": b.nodes,
        "acceptance": b.acceptance,
        "conflicts": [
            {"id": "CF-01",
             "note": "输入是设计稿正视图，无侧视/俯视；厚度、壁厚与孔位是设计假设",
             "resolution": "pending",
             "decision": "厚度/深度按名义假设补齐，相关节点标 inferred，禁止写 confirmed"},
            {"id": "CF-02",
             "note": "3nm SoC / 固态电池 / microLED 为外购待成熟件，本环境无法验证其真实参数",
             "resolution": "pending",
             "decision": "只定义接口与包络，进 TRL 表与 gap；不混进可采购现货 BOM"},
            {"id": "CF-03",
             "note": "无工厂、无暗室、无跌落台：打样、上电、认证与实测均无法执行",
             "resolution": "pending",
             "decision": "生成可被 DFM 校验的 Gerber/BOM 与解析估算，实测与认证标 gap"},
        ],
        "gaps": [n["id"] for n in b.nodes if n["status"] == "gap"],
        "meta": {
            "created_at": now_iso(),
            "evidence_path": os.path.abspath(args.brief),
            "evidence_sha256": sha256_file(args.brief),
            "parents": [],
            "cr": None,
            "note": "luma_spec.py 由设计稿拆解 + 文字要求 + 手绘流程生成；待 schema_check",
        },
    }
    save_json(args.out, draft)
    print({"nodes": len(b.nodes), "acceptance": len(b.acceptance), "out": args.out})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
