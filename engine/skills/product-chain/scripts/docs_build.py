"""交付文档与安装动画：BOM、数学陈述、多方案、装配、说明书、反馈计划、回执。

所有数字都从上游 JSON 读，不在文档里手写结论；文档里的“未做”必须与门禁一致。
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import shutil
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout

OPTIONS = [
    ("A（选定）", "机臂 6061-T6 方管 + 底盘 4mm 铝板，起落架 PA12 SLS",
     "刚度/质量平衡，CNC 公差 ±0.1mm 可复算", "单件成本高，装配点多"),
    ("B", "全 PA12 SLS 一体机身 + 机臂",
     "零件数最少，迭代快，外观自由", "刚度低（E=1.7GPa），长期蠕变，量产单价高"),
    ("C", "注塑上壳 + 碳纤维管机臂 + 铝内衬",
     "量产单价最低，外观最好", "模具费高，碳管热膨胀与铝内衬配合需重新校核"),
]

SOFT_OPTIONS = [
    ("A（选定）", "串级 PID（角速度内环 400Hz / 角度外环 100Hz）", "实现简单，参数可解释"),
    ("B", "LQR 全状态反馈", "理论最优，但需完整建模与状态估计"),
    ("C", "自适应/学习控制", "抗扰强", "不可解释，试飞风险高"),
]


def read_gate_report(work: str, part: str) -> dict:
    p = os.path.join(work, part, "gate-report.json")
    return load_json(p) if os.path.exists(p) else {}


def write_bom(path: str, split: dict) -> list:
    rows = []
    for item in split["purchased"]:
        rows.append([item["ref"], item["name"], item["spec"], item["qty"],
                     f'{item["unit_price_cny"]:.2f}',
                     f'{item["qty"] * item["unit_price_cny"]:.2f}',
                     item["source"], item.get("price_note", "参考价（未询价）")])
    for part in split["engineering"]:
        rows.append([part["part"], part["label"] + "（自制）",
                     f'{part["dims_mm"][0]}×{part["dims_mm"][1]}×{part["dims_mm"][2]} mm',
                     1, "—", "—", f'{part["process"]}/{part["material"]}', "加工费未询价"])
    ensure_dir(os.path.dirname(os.path.abspath(path)))
    with open(path, "w", encoding="utf-8-sig", newline="") as f:
        w = csv.writer(f)
        w.writerow(["件号", "名称", "规格", "数量", "参考单价(CNY)", "参考小计(CNY)",
                    "来源/工艺", "价格说明"])
        w.writerows(rows)
    return rows


def write_design_math(path: str, spec: dict, split: dict, eng: dict, work: str) -> None:
    nm = {n["id"]: n for n in spec["nodes"]}
    math_nodes = [n for n in spec["nodes"] if n["id"].startswith("STR-13")]
    lines = ["# 数学陈述与设计纲领（v1）", "",
             "> 读者是结构师。每条结论都给出公式、输入、结果与假设；没有算过的不写结论。", "",
             "## 1. 设计纲领", "",
             "1. 先把外观拆成可制造件，再给每个件定材料与工艺，最后才谈尺寸公差。",
             "2. 承力路径从桨盘 → 机臂 → 底盘 → 起落架，任一段失效都不允许靠软件补偿。",
             "3. 所有名义尺寸来自单视角照片比例换算，第三维是假设；假设必须能被下一轮侧视图推翻。",
             "4. 数学只用于做取舍与判据，不用于美化：算不过就改截面或改材料。", "",
             "## 2. 设计公式（spec STR-13）", "",
             "| spec 节点 | 主题 | 意图 |", "|---|---|---|"]
    for n in math_nodes:
        lines.append(f'| {n["id"]} | {n["title"]} | {n.get("intent", "")} |')
    lines += ["", "## 3. 逐件校核结果", "",
              "| 件号 | 材料/工艺 | 校核项 | 结果 | 公式 |", "|---|---|---|---|---|"]
    for part in split["engineering"]:
        rep = read_gate_report(work, part["part"])
        for c in rep.get("calculations", []):
            formula = c.get("formula", "").replace("|", r"\|")
            lines.append(f'| {part["part"]} | {part["material"]}/{part["process"]} | '
                         f'{c["name"]} | {c["result"]} {c.get("unit", "")} | '
                         f'{formula} |')
    lines += ["", "## 4. 判据与阈值", "",
              "- 静强度：σ ≤ Sy / SF，SF=2.0；铝合金 Sy=276 MPa，许用 138 MPa；PA12 Sy=48 MPa，许用 24 MPa。",
              "- 工艺能力：Cpk ≥ 1.33 视为稳定；1.0–1.33 记 warn，< 1.0 直接 fail。",
              "- 误差预算：RSS ≤ 允许偏差（相机基线 20 µm）。",
              "- 热漂移：ΔL = α·L·ΔT，仅作量级判断，不替代热仿真。", "",
              "## 5. 明确未做的部分", "",
              "- 结构：闭式解 + 二维有限元（`FEM.md`：Hermite 梁单元 + 12 自由度板单元，"
              "带网格收敛性自检）；没有三维实体网格、接触、塑性与疲劳。",
              "- 气动：`CFD.md` 用叶素-动量（BEMT）+ 涡管 Biot–Savart，不是 RANS/LES，"
              "无叶型实测极曲线；热/EMC 仍为一维解析（集总热阻、环天线），见 `SIMULATION.md`。",
              "- 无暗室实测与认证：EMC 结论只作设计判据，不声称通过。",
              "- 无打样、无试飞：板级与整机实测均为 gap。"]
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")


def write_options(path: str) -> None:
    lines = ["# 多方案比较（机 / 电 / 软）", "",
             "## 机械结构", "", "| 方案 | 做法 | 优点 | 代价 |", "|---|---|---|---|"]
    for row in OPTIONS:
        lines.append("| " + " | ".join(row) + " |")
    lines += ["", "## 电气", "",
              "| 方案 | 做法 | 优点 | 代价 |", "|---|---|---|---|",
              "| A（选定） | 单板集成飞控 + 四路电调接口，2 层 60×45mm | 成本低，接口统一 | 无冗余，EMC 余量小 |",
              "| B | 飞控 + 独立 4in1 电调板 | 电流路径短，散热好 | 多一层板与线束，成本上升 |",
              "| C | 双余度飞控（主备切换） | 可靠性高 | 重量与成本翻倍，仅工业级需要 |",
              "", "## 软件", "", "| 方案 | 做法 | 说明 |", "|---|---|---|"]
    for row in SOFT_OPTIONS:
        lines.append("| " + " | ".join(row) + " |")
    lines += ["", "选定理由：A 在‘能造、能算、能验’三项上都最容易被复核；B/C 作为下一阶段选项保留。"]
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")


def write_assembly(path: str, split: dict, eng: dict, work: str) -> None:
    bolt = None
    for part in split["engineering"]:
        rep = read_gate_report(work, part["part"])
        for c in rep.get("calculations", []):
            if c["type"] == "bolt_preload":
                bolt = c
                break
        if bolt:
            break
    torque = None
    if bolt:
        torque = round(0.2 * bolt["result"] * 3.0 / 1000.0, 2)
    lines = ["# 装配说明（v1）", "",
             f"- M3 8.8 预紧力：{bolt['result']:.0f} N" if bolt else "- 预紧力：未计算",
             f"- 对应拧紧扭矩：约 {torque} N·m（K=0.2 干摩擦）" if torque else "", "",
             "## 装配顺序", "",
             "1. 底盘承接板上台面，装 4 个 M3 螺母座（检查无毛刺）。",
             "2. 四条机臂插入底盘方槽，先手拧 M3×10 定位，对角线顺序预紧到规定扭矩。",
             "3. 装起落架腿与脚垫，检查落地四脚共面（塞尺 ≤0.5 mm）。",
             "4. 飞控板用减震球固定在底盘，注意 USB 口朝向机尾。",
             "5. 接四路电调、图传与电源，先限流上电测各电源轨。",
             "6. 合上壳（卡扣 + 2 颗沉头螺钉），检查分缝均匀。",
             "7. 装桨（注意 CW/CCW），整机称重并记录。", "",
             "## 每步检查点", "",
             "| 步骤 | 检查 | 判据 |", "|---|---|---|",
             "| 2 | 机臂与底盘贴合 | 塞尺 0.1 mm 不进 |",
             "| 3 | 四脚共面 | ≤0.5 mm |",
             "| 4 | 飞控水平 | 气泡水平仪居中 |",
             "| 5 | 电源轨 | 5V ±5%，3.3V ±5% |",
             "| 7 | 整机重量 | ≤1.35 kg |"]
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")


def write_manual(path: str) -> None:
    lines = ["# 使用说明书（v1）", "",
             "> 本机为工程样机，未取得任何无线电或适航认证；只能在封闭场地、有人看护下飞行。", "",
             "## 1. 安全提示", "",
             "- 上电前取下桨；调试一律在无桨状态进行。",
             "- 电池鼓包、破皮立即停用；充电必须有人看守。",
             "- 风速超过 5 级或能见度不足时不飞。", "",
             "## 2. 开机与校准", "",
             "1. 展开机臂，检查桨叶方向与螺钉。",
             "2. 装电池，先开遥控器再上电。",
             "3. 等待飞控自检通过（LED 常亮），在水平台面做加速度计校准。",
             "4. 指南针校准：原地旋转两圈，确认无磁场干扰。", "",
             "## 3. 飞行", "",
             "- 起飞点半径 5 m 内无人；首次起飞悬停 30 s 观察姿态。",
             "- 低电告警（3.6 V/cell）立即返航；不要依赖极限续航。", "",
             "## 4. 充电与存放", "",
             "- 用 4S 平衡充，1C 充电；存放电压 3.8 V/cell。",
             "- 长期存放取出电池，避免高温与潮湿。", "",
             "## 5. 常见问题", "",
             "| 现象 | 可能原因 | 处理 |", "|---|---|---|",
             "| 起飞侧翻 | 桨向错 / 电机序错 | 核对 CW/CCW 与电调序号 |",
             "| 悬停漂移 | 指南针受扰 / 未校准 | 换点重新校准 |",
             "| 图传卡顿 | 天线遮挡 / 同频干扰 | 调整天线角度，换频点 |"]
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")


def write_feedback(path: str) -> None:
    lines = ["# 多端反馈与监测计划", "",
             "> 这一页是采集计划，不是结果：本回合没有试飞数据，任何评分都不得填成“已完成”。", "",
             "## 1. 主观反馈（试飞员，5 级量表）", "",
             "| 项目 | 1 分 | 5 分 | 采集方式 |", "|---|---|---|---|",
             "| 悬停稳定性 | 明显漂移 | 几乎不动 | 5 名飞手独立打分 |",
             "| 操控跟手性 | 迟滞 | 指哪打哪 | 同上 |",
             "| 噪声感受 | 刺耳 | 可接受 | 同上 |",
             "| 装配手感 | 卡滞 | 顺滑 | 装配人员打分 |", "",
             "## 2. 客观监测（飞控日志）", "",
             "| 指标 | 采样 | 阈值 | 判定 |", "|---|---|---|---|",
             "| 振动 RMS | 1 kHz | ≤ 30 m/s² | 超阈值标记架次 |",
             "| 电流峰值 | 100 Hz | ≤ 60 A | 超阈值查桨/电调 |",
             "| 电池温度 | 1 Hz | ≤ 60 ℃ | 超阈值降落 |",
             "| 姿态误差 | 400 Hz | ≤ 5° | 超阈值回看控制参数 |", "",
             "## 3. 采集记录（待填）", "",
             "| 架次 | 日期 | 飞手 | 风速 | 主观均分 | 客观异常 | 结论 |", "|---|---|---|---|---|---|---|",
             "| — | 未试飞 | — | — | — | — | — |"]
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")


def write_receipt(path: str, gates: dict, open_items: list) -> None:
    lines = ["# 交付回执", "", f"- 生成时间：{now_iso()}", "- 交付方：玉衡 · 设计资产编译器", "",
             "## 1. 交付物清单与状态", "",
             "| 交付物 | 位置 | 状态 |", "|---|---|---|"]
    for name, where, status in gates["artifacts"]:
        lines.append(f"| {name} | {where} | {status} |")
    lines += ["", "## 2. 门禁结论", "", "| 门禁 | 名称 | 结论 |", "|---|---|---|"]
    for g in gates["gates"]:
        lines.append(f'| {g["id"]} | {g["name"]} | {g["status"]} |')
    lines += ["", "## 3. 遗留项（必须随交付一起交接）", ""]
    for item in open_items:
        lines.append(f"- {item}")
    lines += ["", "> G12 交付完整性、G13 总检在本回执生成后由脚本判定，"
                  "结论见交付方 `gates/G12.json`、`gates/G13.json` 与 `chain_report.json`。", ""]
    lines += ["", "## 4. 签收", "",
              "| 角色 | 姓名 | 日期 | 签字 |", "|---|---|---|---|",
              "| 交付方 |  |  |  |", "| 接收方 |  |  |  |", "",
              "> 接收方未签字，本回执不构成交付完成。"]
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")


def write_animation(path: str, project: dict) -> str:
    try:
        from PIL import Image, ImageDraw
    except Exception:
        return ""
    w, h, frames = 520, 360, 20
    parts = [p for p in project["parts"] if p["level"] == 1]
    colors = [(90, 209, 255), (245, 166, 35), (126, 231, 135), (255, 120, 160), (190, 160, 255)]
    imgs = []
    for i in range(frames):
        t = i / (frames - 1)
        ease = 1 - (1 - t) ** 3
        img = Image.new("RGB", (w, h), (15, 17, 21))
        d = ImageDraw.Draw(img)
        d.text((16, 12), "Atlas-4 assembly (nominal order)", fill=(220, 225, 235))
        for k, p in enumerate(parts):
            bw = 92
            bh = 26
            x = 40 + k * 96
            y_final = 210
            y = int(y_final - 110 * (1 - ease))
            d.rectangle([x, y, x + bw, y + bh], outline=colors[k % len(colors)], width=2)
            d.text((x + 4, y + 6), p["id"], fill=colors[k % len(colors)])
            d.line([x + bw // 2, y + bh, x + bw // 2, y_final + bh], fill=(60, 66, 80))
        d.rectangle([40, 210, 40 + 5 * 96 - 4, 236], outline=(120, 128, 145), width=1)
        d.text((16, 330), f"step {min(int(t * 5) + 1, 5)}/5", fill=(140, 148, 165))
        imgs.append(img)
    ensure_dir(os.path.dirname(os.path.abspath(path)))
    imgs[0].save(path, save_all=True, append_images=imgs[1:], duration=90, loop=0)
    return path


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="生成交付文档与安装动画")
    ap.add_argument("--spec", required=True)
    ap.add_argument("--split", required=True)
    ap.add_argument("--project", required=True)
    ap.add_argument("--engineering", required=True)
    ap.add_argument("--pcb", required=True)
    ap.add_argument("--work", required=True, help="工程件工作目录（读 gate-report）")
    ap.add_argument("--out", required=True, help="交付包目录")
    ap.add_argument("--gates", required=True, help="门禁汇总 JSON（chain 生成）")
    args = ap.parse_args()

    spec = load_json(args.spec)
    split = load_json(args.split)
    project = load_json(args.project)
    eng = load_json(args.engineering)
    pcb = load_json(args.pcb)
    gates = load_json(args.gates)
    out = ensure_dir(os.path.abspath(args.out))
    docs = ensure_dir(os.path.join(out, "docs"))
    media = ensure_dir(os.path.join(out, "media"))

    rows = write_bom(os.path.join(docs, "BOM.csv"), split)
    write_design_math(os.path.join(docs, "DESIGN_MATH.md"), spec, split, eng, args.work)
    write_options(os.path.join(docs, "OPTIONS.md"))
    write_assembly(os.path.join(docs, "ASSEMBLY.md"), split, eng, args.work)
    write_manual(os.path.join(docs, "USER_MANUAL.md"))
    write_feedback(os.path.join(docs, "FEEDBACK_PLAN.md"))

    # 遗留项按**产品域**生成：气动/BEMT/试飞这类话术只属于旋翼域，不能套到手持或电磁投射产品上。
    _dom = (os.environ.get("PRODUCTCHAIN_DOMAIN", "") or "").strip().lower()
    _rotor = _dom in ("", "rotorcraft", "drone", "uav")
    _mold_part = "其余外观件" if not _rotor else "其余 7 件外观件"
    open_items = list(eng.get("open_items", [])) + list(pcb.get("open_items", []))
    open_items += [
        f"已出 1 件外观件的注塑模具可行性示意（分型/拔模/收缩/合模力，docs/MOLD.md）；"
        f"{_mold_part}仍未出模具图，且全部未做模流分析与试模",
        ("仿真为解析估算 + 二维有限元（梁/板单元）+ BEMT 气动；没有三维实体有限元、RANS、全波求解，"
         "EMC 未进暗室实测" if _rotor else
         "仿真为解析估算（闭式解 + 数值互证）：没有三维实体有限元、场求解或全波电磁求解，"
         "EMC 未进暗室实测"),
        ("未打样、未打印、未试飞：板级与整机实测均为 gap" if _rotor else
         "未打样、未打印、未实测：板级与整机实测均为 gap"),
        "生产 STEP 已由第三方内核（OpenCASCADE/FreeCAD）重出：圆柱面 + 圆环面真圆角、公差以产品属性随文件；"
        "仍未做 AP242 语义 PMI（可视化标注在 2D PDF/DXF），孔位是设计假设、未与实物件配作，未打样验证",
        "BOM 价格为参考价（未询价），不含加工费、模具费、运费与税",
    ]
    write_receipt(os.path.join(docs, "DELIVERY_RECEIPT.md"), gates, open_items)

    gif = write_animation(os.path.join(media, "install_anim.gif"), project)

    # 产品文档覆盖：装配步骤、方案取舍、合规路径这类内容属于产品资产，链只负责排版与判定。
    # 产品用 PRODUCTCHAIN_DOCS_OVERRIDE 提供同名文件，这里整篇替换通用模板（未提供的仍用模板）。
    _ov = os.environ.get("PRODUCTCHAIN_DOCS_OVERRIDE", "").strip()
    if _ov and os.path.isdir(_ov):
        _n = 0
        for _fn in sorted(os.listdir(_ov)):
            _src = os.path.join(_ov, _fn)
            if os.path.isfile(_src):
                shutil.copy2(_src, os.path.join(docs, _fn))
                _n += 1
        sys.stderr.write(f"docs override: {_n} files from {_ov}\n")

    save_json(os.path.join(out, "MANIFEST.json"), {
        "schema": "productchain/manifest@1",
        "generated_at": now_iso(),
        "bom_rows": len(rows),
        "bom_cost_cny": split["totals"]["bom_cost_cny"],
        "animation": os.path.basename(gif) if gif else None,
        "docs": sorted(os.listdir(docs)),
        "tutorial": os.path.exists(os.path.join(docs, "TUTORIAL.md")),
        "simulation": os.path.exists(os.path.join(docs, "SIMULATION.md")),
        "open_items": open_items,
    })
    print(json.dumps({"pass": True, "out": out, "docs": len(os.listdir(docs)),
                      "bom_rows": len(rows), "bom_cost_cny": split["totals"]["bom_cost_cny"],
                      "animation": bool(gif)}, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())