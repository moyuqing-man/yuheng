"""把「图像拆解 + 文字要求 + 手绘流程」编译成硬件产品 spec 树（spec-infer 的延伸）。

不做语义猜测：外观件全部带图像证据；工程件/制造/交付按 mechanism 标 inferred；
没有实现的仿真、实测、反馈一律标 gap，confidence <= 0.4。

产物是 spec.draft.json，后续必须过 schema_check 才能冻结，禁止跳过。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import sys

SKILL_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SPEC_SCRIPTS = os.path.join(os.path.dirname(SKILL_DIR), "spec-infer", "scripts")
sys.path.insert(0, SPEC_SCRIPTS)

from lib_spec import (SCHEMA_VERSION, ensure_dir, load_json, now_iso, save_json,
                      sha256_file, utf8_stdout)  # noqa: E402

SCHEMA = SCHEMA_VERSION


class Builder:
    def __init__(self, run_dir: str):
        self.run_dir = os.path.abspath(run_dir)
        self.nodes: list = []
        self.acceptance: list = []
        self.acc_seq = 0

    # ---------------------------------------------------------------- 基础
    def acc(self, node_id: str, criterion: str, verify: str) -> str:
        self.acc_seq += 1
        aid = f"AC-{self.acc_seq:03d}"
        self.acceptance.append({"id": aid, "node": node_id, "criterion": criterion, "verify": verify})
        return aid

    def node(self, nid: str, parent, level: int, title: str, intent: str, kind: str,
             status: str, confidence: float, evidence=None, inference: str = "none",
             depends_on=None, steps=None, outputs=None, note="") -> dict:
        hypothesis = status in ("inferred", "gap")
        node = {
            "id": nid,
            "parent": parent,
            "level": level,
            "title": title,
            "kind": kind,
            "intent": intent,
            "spec": {"inputs": [], "outputs": outputs or [], "steps": steps or []},
            "evidence": evidence or [],
            "status": status,
            "hypothesis": hypothesis,
            "inference": inference,
            "confidence": round(float(confidence), 2),
            "depends_on": depends_on or [],
            "acceptance": [],
            "note": note,
        }
        self.nodes.append(node)
        return node

    def leaf(self, nid, parent, level, title, intent, kind, status, confidence,
             criteria, evidence=None, inference="none", depends_on=None,
             note="", verify="脚本") -> dict:
        node = self.node(nid, parent, level, title, intent, kind, status, confidence,
                         evidence=evidence, inference=inference,
                         depends_on=depends_on, note=note)
        node["acceptance"] = [self.acc(nid, c, verify) for c in criteria]
        return node


def brief_clips(path: str) -> list:
    """按空行/标题切段，返回 [(ref, text)]；ref 带行号区间，便于回查。"""
    if not os.path.exists(path):
        return []
    lines = open(path, "r", encoding="utf-8").read().splitlines()
    clips, start = [], None
    for i, line in enumerate(lines, 1):
        blank = not line.strip()
        heading = line.lstrip().startswith("#")
        if blank or heading:
            if start is not None:
                text = "\n".join(lines[start - 1:i - 1]).strip()
                if text:
                    clips.append((f"brief.md#L{start}-L{i - 1}", text))
                start = None
            if heading and line.strip():
                start = i
            continue
        if start is None:
            start = i
    if start is not None:
        text = "\n".join(lines[start - 1:]).strip()
        if text:
            clips.append((f"brief.md#L{start}-L{len(lines)}", text))
    return clips


def pick_clip(clips, *keywords):
    for ref, text in clips:
        if any(k in text for k in keywords):
            return [{"kind": "text", "ref": ref, "note": text[:80]}]
    return []


def read_image_size(path: str):
    try:
        from PIL import Image
        with Image.open(path) as im:
            return list(im.size)
    except Exception:
        return None


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="从图像拆解 + 文字要求生成硬件产品 spec")
    ap.add_argument("--project", required=True, help="deliverables/<name>-chain/project.json")
    ap.add_argument("--split", default="", help="parts_split.json（可选，用于工程件绑定）")
    ap.add_argument("--image", default="", help="主体帧，会复制到 run/evidence/frame.jpg")
    ap.add_argument("--brief", required=True, help="文字要求（AI 编写的需求稿）")
    ap.add_argument("--flow", default="", help="手绘流程转录稿")
    ap.add_argument("--run", required=True, help="本次分析的 run 目录（证据根）")
    ap.add_argument("--profile", default="product-hardware")
    ap.add_argument("--name", required=True)
    ap.add_argument("--goal", required=True)
    ap.add_argument("--users", default="")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    ensure_dir(os.path.join(args.run, "evidence"))
    project = load_json(args.project)
    parts = project["parts"]
    subject = project.get("subject") or {}
    size = subject.get("image_size") or [0, 0]

    image_ref = None
    if args.image and os.path.exists(args.image):
        dst = os.path.join(args.run, "evidence", "frame.jpg")
        shutil.copyfile(args.image, dst)
        image_ref = "evidence/frame.jpg"
        size = read_image_size(dst) or size

    img_ev = ([{"kind": "image", "ref": image_ref, "note": f"主体正视帧 {size[0]}×{size[1]}"}]
              if image_ref else [])
    flow_ev = ([{"kind": "text", "ref": "evidence/flow_handwritten.md", "note": "手绘流程转录"}]
               if args.flow and os.path.exists(args.flow) else [])
    clips = brief_clips(args.brief)
    ev_req = pick_clip(clips, "功能", "需求", "指标")

    b = Builder(args.run)

    # ------------------------------------------------------------ 1 产品定义
    b.node("PRD-01", None, 1, "产品定义", "这个产品做什么、给谁用、用什么指标判断做成了",
           "module", "confirmed", 0.95, evidence=img_ev + ev_req)
    b.leaf("PRD-11", "PRD-01", 2, "功能需求", "必须完成的功能与优先级", "requirement",
           "inferred", 0.8, ["三条核心功能各有一条可执行验收，缺一不改版"], evidence=ev_req)
    b.leaf("PRD-12", "PRD-01", 2, "性能指标", "可测量的指标与目标值", "requirement",
           "inferred", 0.7,
           ["续航、载重、图传距离三项均有目标值与测量方法"], evidence=ev_req + flow_ev)
    b.leaf("PRD-13", "PRD-01", 2, "约束与合规", "尺寸、重量、成本与认证边界", "requirement",
           "inferred", 0.6,
           ["列出适用标准；未取得的认证必须写“未认证”，不得暗示已通过"],
           evidence=ev_req, note="安规/EMC/无线电认证未做，只列清单")

    # ------------------------------------------------------------ 2 外观拆解
    b.node("APP-01", None, 1, "外观拆解", "从图像拆出的外观件，以及合模 / 分模关系",
           "module", "confirmed", 0.95, evidence=img_ev)

    l1 = [p for p in parts if p["level"] == 1]
    l1.sort(key=lambda p: int(re.sub(r"\D", "", p["id"]) or 0))
    for k, part in enumerate(l1, 1):
        pid = f"APP-1{k}"
        vis = part.get("visibility")
        status = "confirmed" if vis == "visible" else "inferred"
        conf = 1.0 if vis == "visible" else 0.75
        inf = "front_view" if vis == "visible" else "occlusion"
        ev = img_ev + [{"kind": "text", "ref": "evidence/flow_handwritten.md",
                        "note": "手绘流程：外观拆解件 → 合模部件/模块"}]
        b.node(pid, "APP-01", 2, part["label"], part.get("function", ""), "appearance",
               status, conf, evidence=ev, inference=inf,
               note=f'原图 bbox {part.get("bbox_norm")}，visibility={vis}')
        kids = [p for p in parts if p.get("parent") == part["id"] and p["level"] == 2]
        kids.sort(key=lambda p: [int(x) for x in re.findall(r"\d+", p["id"])])
        for j, kid in enumerate(kids, 1):
            cid = f"{pid}{j}"
            kvis = kid.get("visibility")
            kstatus = "confirmed" if kvis == "visible" else "inferred"
            b.leaf(cid, pid, 3, kid["label"], kid.get("function", ""), "appearance",
                   kstatus, 1.0 if kvis == "visible" else 0.75,
                   [f'{kid["label"]} 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）',
                    f'{kid["label"]} 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）'],
                   evidence=img_ev,
                   inference="front_view" if kvis == "visible" else "occlusion",
                   note=f'原图 bbox {kid.get("bbox_norm")}' if kid.get("bbox_norm") else "")

    b.node("APP-16", "APP-01", 2, "合模与分件", "哪些外观件合为一个模具件，分型面放在哪里",
           "appearance", "inferred", 0.55, evidence=flow_ev, inference="mechanism")
    b.leaf("APP-161", "APP-16", 3, "上壳合模件", "上壳与电池仓盖合并为一个注塑件，减少分缝",
           "appearance", "inferred", 0.55,
           ["分型面沿最大投影轮廓，无侧向倒扣（否则必须写侧抽机构）"],
           evidence=img_ev, inference="mechanism", note="注塑件，当前只有 SLA/SLS 样件")
    b.leaf("APP-162", "APP-16", 3, "机臂合模件", "机臂与电机座一体，减少装配面",
           "appearance", "inferred", 0.5,
           ["合模后壁厚 ≥ 1.2 mm，且电机座安装面平面度 ≤ 0.1 mm"],
           evidence=img_ev, inference="mechanism")
    b.leaf("APP-163", "APP-16", 3, "起落架一体件", "左右起落架与脚垫一体，弹性缓冲",
           "appearance", "inferred", 0.5,
           ["落地冲击 2 倍自重下不屈服（见 STR-117/118 校核）"],
           evidence=img_ev, inference="mechanism")

    # ------------------------------------------------------------ 3 结构工程
    b.node("STR-01", None, 1, "结构工程", "承载路径、连接方式、零件选型与数学校核",
           "module", "inferred", 0.8, evidence=img_ev + flow_ev, inference="mechanism")

    b.node("STR-11", "STR-01", 2, "结构方案", "主承力路径与工程件划分（从零件库选型或自定义）",
           "structure", "inferred", 0.75, evidence=flow_ev + img_ev, inference="mechanism")

    eng_rows = [
        ("STR-111", "底盘承接板", "M1", "承飞控、电池与四臂根", "6061-t6", "cnc_aluminum"),
        ("STR-112", "电池仓框", "M1.2", "电池定位与插拔导向", "6061-t6", "cnc_aluminum"),
        ("STR-113", "左前机臂", "M2.1", "连接机身与左前动力单元", "6061-t6", "cnc_aluminum"),
        ("STR-114", "右前机臂", "M2.2", "连接机身与右前动力单元", "6061-t6", "cnc_aluminum"),
        ("STR-115", "左后机臂", "M2.3", "连接机身与左后动力单元", "6061-t6", "cnc_aluminum"),
        ("STR-116", "右后机臂", "M2.4", "连接机身与右后动力单元", "6061-t6", "cnc_aluminum"),
        ("STR-117", "左起落架腿", "M5.1", "起降支撑与落地缓冲", "pa12", "sls"),
        ("STR-118", "右起落架腿", "M5.2", "起降支撑与落地缓冲", "pa12", "sls"),
        ("STR-119", "云台支架", "M4.1", "相机三轴增稳的固定基座", "6061-t6", "cnc_aluminum"),
    ]
    for nid, label, src, intent, material, process in eng_rows:
        b.leaf(nid, "STR-11", 3, label, intent, "structure", "inferred", 0.7,
               [f"{label} 通过 manufacturable-part-gate 六道门禁，verdict ∈ {{PASS, PASS_WITH_WARN}}",
                f"{label} 的材料与工艺可解析（{material} / {process}），且有名义尺寸图"],
               evidence=img_ev, inference="mechanism",
               note=f"来源标注件 {src}；尺寸按名义假设，见 STR-13")

    b.node("STR-12", "STR-01", 2, "连接与紧固", "接口自由度、紧固件与防松",
           "structure", "inferred", 0.65, evidence=flow_ev, inference="mechanism")
    b.leaf("STR-121", "STR-12", 3, "螺纹连接与预紧", "M3 螺钉把机臂压紧在底盘上，预紧力可复算",
           "structure", "inferred", 0.65,
           ["给出预紧力与拧紧扭矩，且预紧力 ≤ 0.7×Sy×As"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("STR-122", "STR-12", 3, "接口与自由度约束", "每个配合面约束哪些自由度，是否过约束",
           "structure", "inferred", 0.6,
           ["六自由度逐项有归属，无重复约束（partgate G1 通过）"], evidence=flow_ev,
           inference="mechanism")

    b.node("STR-13", "STR-01", 2, "数学陈述", "解释原理与基本设计公式，既是计算书也是设计纲领",
           "structure", "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    math_rows = [
        ("STR-131", "悬臂梁弯曲校核", "σ = M·c/I，δ = F·L³/(3EI)，判断机臂与起落架是否屈服/超差"),
        ("STR-132", "误差预算（RSS）", "RSS = √Σeᵢ²，与允许偏差比较，判断装配后能否达标"),
        ("STR-133", "热漂移", "ΔL = α·L·ΔT，判断温升对相机基线的影响"),
        ("STR-134", "一阶模态与共振裕度", "f₁ = (β₁²/2π)·√(EI/(ρAL⁴))，避开电机激励频率 ±20%"),
        ("STR-135", "质量与推重比", "T/W = Σ推力 / (m·g)，判断能否悬停与机动"),
    ]
    for nid, label, intent in math_rows:
        b.leaf(nid, "STR-13", 3, label, intent, "structure", "inferred", 0.72,
               [f"{label} 有公式、输入、结果与假设四项，可被第三人复算"],
               evidence=flow_ev, inference="mechanism")

    b.node("STR-14", "STR-01", 2, "仿真与校核", "结构 / 热 / 电磁 / 运动四类仿真",
           "structure", "gap", 0.3, evidence=flow_ev, inference="mechanism")
    sim_rows = [
        ("STR-141", "结构仿真", "FEA 求应力云图与变形（当前只有梁理论手算）"),
        ("STR-142", "热仿真", "芯片结温与舱内温升（当前只有一维热阻估算）"),
        ("STR-143", "电磁兼容仿真", "辐射发射与线束串扰（当前未做）"),
        ("STR-144", "运动 / 气动仿真", "桨盘载荷与姿态响应（当前未做）"),
    ]
    for nid, label, intent in sim_rows:
        b.leaf(nid, "STR-14", 3, label, intent, "structure", "gap", 0.3,
               [f"{label} 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成"],
               evidence=flow_ev, inference="mechanism",
               note="环境无 FEA/CFD 求解器：本回合只做闭式手算，仿真明确标 gap")

    b.node("STR-15", "STR-01", 2, "零件库与选型", "现成件优先：电机、桨、紧固件、轴承",
           "structure", "inferred", 0.75, evidence=flow_ev, inference="mechanism")
    sel_rows = [
        ("STR-151", "电机与桨叶选型", "按推重比与桨盘载荷选现成电机/桨，不自定义"),
        ("STR-152", "紧固件与轴承选型", "M3 内六角 + 法兰轴承，记录料号与许可"),
        ("STR-153", "材料与工艺选型", "承力件用 6061-T6，缓冲件用 PA12，外观件注塑"),
    ]
    for nid, label, intent in sel_rows:
        b.leaf(nid, "STR-15", 3, label, intent, "structure", "inferred", 0.7,
               [f"{label} 的每个外购件都有料号、许可、库存与来源"], evidence=flow_ev,
               inference="mechanism")

    # ------------------------------------------------------------ 4 电子电气
    b.node("ELE-01", None, 1, "电子电气", "供电、控制、驱动与接口",
           "module", "inferred", 0.7, evidence=img_ev + flow_ev, inference="mechanism")
    b.node("ELE-11", "ELE-01", 2, "供电与电池", "电压平台、容量与保护",
           "electrical", "inferred", 0.65, evidence=flow_ev, inference="mechanism")
    b.leaf("ELE-111", "ELE-11", 3, "4S 动力电池", "14.8V 锂聚合物，带 XT60 与平衡头",
           "electrical", "inferred", 0.65,
           ["电池容量与放电倍率满足续航指标，且低压保护阈值写入固件"],
           evidence=flow_ev, inference="mechanism")
    b.leaf("ELE-112", "ELE-11", 3, "分电与保护", "分电板、保险与反接保护",
           "electrical", "inferred", 0.55,
           ["任一路短路时保险先断，不烧主控"], evidence=flow_ev, inference="mechanism")
    b.node("ELE-12", "ELE-01", 2, "主控板", "飞控 PCB 的功能块、层叠与接口",
           "electrical", "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    b.leaf("ELE-121", "ELE-12", 3, "ATL-FC4 飞控板", "60×45mm 两层板，含 IMU、气压计、四路电调接口、图传接口",
           "electrical", "inferred", 0.7,
           ["Gerber 七层齐全，DFM 无硬违规，门禁输出 fab-package.zip",
            "BOM/CPL 与板文件同批哈希一致"],
           evidence=flow_ev, inference="mechanism",
           note="由 product-chain/pcb_build.py 生成并由 pcb-output 门禁判定")

    # ------------------------------------------------------------ 5 固件
    b.node("FW-01", None, 1, "固件算法", "控制律、状态机与通信",
           "module", "inferred", 0.55, evidence=flow_ev, inference="mechanism")
    b.node("FW-11", "FW-01", 2, "姿态控制", "串级 PID 与失效保护",
           "firmware", "inferred", 0.55, evidence=flow_ev, inference="mechanism")
    b.leaf("FW-111", "FW-11", 3, "姿态控制回路", "角速度内环 + 角度外环，400Hz",
           "firmware", "inferred", 0.55,
           ["阶跃响应超调 ≤ 20%，且参数有记录可复现"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("FW-112", "FW-11", 3, "失效保护", "低电、失控、姿态发散三类保护",
           "firmware", "inferred", 0.5,
           ["三类保护各有触发阈值与动作，可在台架复现"], evidence=flow_ev,
           inference="mechanism")

    # ------------------------------------------------------------ 6 制造
    b.node("MFG-01", None, 1, "制造工艺", "板级制造、零件成型、装配与量产可行性",
           "module", "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    b.node("MFG-11", "MFG-01", 2, "PCB 制造", "Gerber → DFM → 打样",
           "manufacturing", "inferred", 0.75, evidence=flow_ev, inference="mechanism")
    b.leaf("MFG-111", "MFG-11", 3, "Gerber 与 DFM", "七层制造文件 + 厂家能力基线比对",
           "manufacturing", "inferred", 0.8,
           ["intake / gerber / dfm 三道报告 pass，硬违规为 0"], evidence=flow_ev,
           inference="mechanism")
    b.node("MFG-12", "MFG-01", 2, "结构件成型", "选材料、选工艺、出可制造模型",
           "manufacturing", "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    b.leaf("MFG-121", "MFG-12", 3, "工艺路线", "CNC 铝件 / SLS 尼龙 / 注塑外观件的分工",
           "manufacturing", "inferred", 0.7,
           ["每个结构件有 process 与 material，且与 partgate 工艺库一致"],
           evidence=flow_ev, inference="mechanism")
    b.node("MFG-13", "MFG-01", 2, "装配与工装", "装配顺序、扭矩与定位工装",
           "manufacturing", "inferred", 0.6, evidence=flow_ev, inference="mechanism")
    b.leaf("MFG-131", "MFG-13", 3, "装配顺序与扭矩", "先装起落架再合壳，M3 扭矩按预紧力反算",
           "manufacturing", "inferred", 0.6,
           ["装配步骤可被无经验者照做，且每步有检查点"], evidence=flow_ev,
           inference="mechanism")
    b.node("MFG-14", "MFG-01", 2, "量产可行性", "模具、节拍、成本与认证",
           "manufacturing", "gap", 0.35, evidence=flow_ev, inference="mechanism")
    b.leaf("MFG-141", "MFG-14", 3, "量产门槛", "注塑模具、SMT 产线、认证与良率",
           "manufacturing", "gap", 0.35,
           ["列出模具费、起订量、认证项与良率假设，未取得的必须写“未取得”"],
           evidence=flow_ev, inference="mechanism",
           note="无工厂报价与认证记录：只给假设区间，不当作结论")

    # ------------------------------------------------------------ 7 测试
    b.node("TST-01", None, 1, "测试验证", "板级、结构、功能与反馈",
           "module", "inferred", 0.55, evidence=flow_ev, inference="mechanism")
    b.node("TST-11", "TST-01", 2, "板级测试", "上电、ICT 与功能测试",
           "test", "gap", 0.3, evidence=flow_ev, inference="mechanism")
    b.leaf("TST-111", "TST-11", 3, "上电与功能测试", "限流上电、各电源轨电压、IMU 自检",
           "test", "gap", 0.3,
           ["各电源轨电压在 ±5% 内，IMU 静止零偏在数据手册范围内"],
           evidence=flow_ev, inference="mechanism", note="无实物板与治具，测试未执行")
    b.node("TST-12", "TST-01", 2, "结构与装配测试", "尺寸、干涉与振动",
           "test", "inferred", 0.5, evidence=flow_ev, inference="mechanism")
    b.leaf("TST-121", "TST-12", 3, "尺寸与干涉检查", "包围盒间隙与装配干涉粗筛",
           "test", "inferred", 0.5,
           ["同层零件 AABB 间隙 ≥ 0.5 mm，或写明允许接触"],
           evidence=flow_ev, inference="mechanism", note="AABB 粗筛，不等同于真实干涉分析")
    b.node("TST-13", "TST-01", 2, "多端反馈与监测", "主观反馈与客观监测各自怎么采、怎么判",
           "test", "gap", 0.3, evidence=flow_ev, inference="mechanism")
    b.leaf("TST-131", "TST-13", 3, "主观反馈采集", "试飞员对抖动、噪声、手感的评分表",
           "test", "gap", 0.3,
           ["≥5 名试飞员按 5 级量表评分，且记录机型/电池/风速"], evidence=flow_ev,
           inference="mechanism", note="无试飞数据，只给采集表模板")
    b.leaf("TST-132", "TST-13", 3, "客观监测指标", "日志里的振动 RMS、温升、电流峰值",
           "test", "gap", 0.3,
           ["每架次日志落盘，指标超阈值自动标记"], evidence=flow_ev,
           inference="mechanism", note="无实机日志")
    b.node("TST-14", "TST-01", 2, "飞行与功能测试", "整机功能闭环与失效保护",
           "test", "gap", 0.3, evidence=flow_ev, inference="mechanism")
    b.leaf("TST-141", "TST-14", 3, "悬停与失效保护测试", "悬停 5 分钟、低电返航、失控保护",
           "test", "gap", 0.3,
           ["三项测试各有通过判据与原始记录"], evidence=flow_ev,
           inference="mechanism", note="未试飞")

    # ------------------------------------------------------------ 8 交付
    b.node("DLV-01", None, 1, "交付", "数学、图纸、BOM、文档、视频与回执",
           "module", "inferred", 0.85, evidence=flow_ev, inference="mechanism")
    b.node("DLV-11", "DLV-01", 2, "设计与数学", "设计纲领与计算书",
           "delivery", "inferred", 0.85, evidence=flow_ev, inference="mechanism")
    b.leaf("DLV-111", "DLV-11", 3, "数学与设计纲领", "把公式、假设与判据写成可复核文档",
           "delivery", "inferred", 0.85,
           ["公式、输入、结果、假设四项齐全，且与 STR-13 计算一致"],
           evidence=flow_ev, inference="mechanism")
    b.node("DLV-12", "DLV-01", 2, "3D 与工程图", "实体模型与名义尺寸图",
           "delivery", "inferred", 0.8, evidence=flow_ev, inference="mechanism")
    b.leaf("DLV-121", "DLV-12", 3, "名义实体 STL", "每个工程件一个可切片实体",
           "delivery", "inferred", 0.8,
           ["STL 水密、流形、朝向一致（partgate G2 通过）"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("DLV-122", "DLV-12", 3, "工程图（SVG）", "三视图 + 名义尺寸 + 公差说明",
           "delivery", "inferred", 0.75,
           ["三视图尺寸与 STL 包围盒一致（脚本比对）"], evidence=flow_ev,
           inference="mechanism", note="非 STEP/GB 标准图框，标注为“名义尺寸草图”")
    b.node("DLV-13", "DLV-01", 2, "BOM 与采购", "件号、数量、价格与交期",
           "delivery", "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    b.leaf("DLV-131", "DLV-13", 3, "BOM 与采购清单", "外购件 + 自制件 + 紧固件",
           "delivery", "inferred", 0.7,
           ["每行有件号、数量、来源；价格标注“参考价/未询价”"],
           evidence=flow_ev, inference="mechanism")
    b.node("DLV-14", "DLV-01", 2, "说明书与视频", "使用、装配与演示",
           "delivery", "inferred", 0.7, evidence=flow_ev, inference="mechanism")
    b.leaf("DLV-141", "DLV-14", 3, "使用说明书", "开机、校准、飞行、充电与存放",
           "delivery", "inferred", 0.7,
           ["按说明可完成一次完整起降，且安全提示在前"], evidence=flow_ev,
           inference="mechanism")
    b.leaf("DLV-142", "DLV-14", 3, "装配说明与安装动画", "爆炸顺序 + GIF/HTML 动画",
           "delivery", "inferred", 0.65,
           ["每个装配步骤有顺序号与检查点；动画与爆炸矩阵一致"],
           evidence=flow_ev, inference="mechanism", note="GIF 由脚本绘制，不是实拍视频")
    b.node("DLV-15", "DLV-01", 2, "交付回执", "签收、验收结论与遗留项",
           "delivery", "inferred", 0.9, evidence=flow_ev, inference="mechanism")
    b.leaf("DLV-151", "DLV-15", 3, "交付回执", "列出交付物、缺口与签字栏",
           "delivery", "inferred", 0.9,
           ["回执列出全部交付物与未完成项，签字栏未签则视为未交付"],
           evidence=flow_ev, inference="mechanism")

    # ------------------------------------------------------------ 汇总
    spec = {
        "schema_version": SCHEMA,
        "spec_version": "v0-draft",
        "profile": args.profile,
        "product": {
            "name": args.name,
            "goal": args.goal,
            "users": [u.strip() for u in args.users.split(",") if u.strip()],
            "scope": "外观拆解 → 工程件 → PCB → 制造与交付；仿真/实测未做处标 gap",
        },
        "nodes": b.nodes,
        "acceptance": b.acceptance,
        "conflicts": [
            {"id": "CF-01", "note": "输入只有单张正视照片，无侧视/俯视；手绘流程要求结构计算与验证",
             "resolution": "pending", "decision": "厚度/深度按名义假设补齐，相关节点标 inferred，禁止写 confirmed"},
            {"id": "CF-02", "note": "上游 G4 软失败：L3 基元 M1.2.1 / M2.1.1 / M3.2.1 与拟合几何不一致",
             "resolution": "pending", "decision": "L3 只作为建模基元，不进入采购 BOM；工程件按父件轴向尺寸取名"},
            {"id": "CF-03", "note": "手绘流程要求 PCB 打样与板级物理测试，本环境无 kicad-cli 与工厂",
             "resolution": "pending", "decision": "生成可被 DFM 校验的 Gerber/BOM，打样与实测标 gap"},
        ],
        "gaps": [n["id"] for n in b.nodes if n["status"] == "gap"],
        "meta": {
            "created_at": now_iso(),
            "evidence_path": os.path.abspath(args.brief),
            "evidence_sha256": sha256_file(args.brief),
            "parents": [],
            "cr": None,
            "note": "impl-spec 由图像拆解 + 文字要求 + 手绘流程生成；语义已填充，待 schema_check",
        },
    }

    save_json(args.out, spec)
    stats = {
        "nodes": len(spec["nodes"]),
        "confirmed": len([n for n in spec["nodes"] if n["status"] == "confirmed"]),
        "inferred": len([n for n in spec["nodes"] if n["status"] == "inferred"]),
        "gap": len(spec["gaps"]),
        "acceptance": len(spec["acceptance"]),
    }
    print(json.dumps({"pass": True, "out": os.path.abspath(args.out), "stats": stats},
                     ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())