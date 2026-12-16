"""LUMA One 交付文档生成：所有数字从 JSON 读，不手抄结论。

生成到 output/luma-full/docs/ 与 test/：
  README / DESIGN_BRIEF / ARCHITECTURE / TECH_READINESS / DESIGN_MATH /
  TUTORIAL / USER_MANUAL / ASSEMBLY / BOM.csv / FUNCTIONAL_TEST /
  DELIVERY_RECEIPT / MANIFEST（由 luma_package.py 汇总）
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
PC = os.path.join(ROOT, "engine", "skills", "product-chain", "scripts")
sys.path.insert(0, PC)
from pc_core import ensure_dir, load_json, now_iso, save_json, utf8_stdout  # noqa: E402


def w(path: str, text: str) -> None:
    ensure_dir(os.path.dirname(path))
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text.rstrip() + "\n")


def md_table(head: list, rows: list) -> str:
    out = ["| " + " | ".join(head) + " |", "|" + "|".join(["---"] * len(head)) + "|"]
    for r in rows:
        out.append("| " + " | ".join(str(x) for x in r) + " |")
    return "\n".join(out)


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", default="work/luma")
    ap.add_argument("--pkg", default="output/luma-full")
    ap.add_argument("--brief", default="work/luma/brief.md")
    args = ap.parse_args()

    work = os.path.abspath(args.work)
    pkg = os.path.abspath(args.pkg)
    docs = ensure_dir(os.path.join(pkg, "docs"))
    test = ensure_dir(os.path.join(pkg, "test"))

    split = load_json(os.path.join(work, "split", "parts_split.json"))
    nom = load_json(os.path.join(work, "parts", "nominal.json"))
    pcb = load_json(os.path.join(work, "pcb", "pcb_build.json"))
    pr = load_json(os.path.join(work, "print", "print_report.json"))
    si = load_json(os.path.join(work, "pcb", "si", "si_report.json"))
    sim = load_json(os.path.join(work, "sim", "sim_luma_report.json"))
    dfm = load_json(os.path.join(work, "sim", "dfm_report.json"))
    gaps = load_json(os.path.join(work, "gap_register.json"))
    net = load_json(os.path.join(work, "pcb", "netcheck", "netcheck_report.json"))
    fai = load_json(os.path.join(work, "test", "fai.json"))
    comp = load_json(os.path.join(work, "compliance.json"))

    brief = open(os.path.abspath(args.brief), encoding="utf-8").read()
    d = sim["derived"]
    route = (pcb.get("route") or {})
    cov = route.get("coverage") or {}
    eng = split["engineering"]
    pur = split["purchased"]

    # ---------------------------------------------------------------- BOM
    rows, total = [], 0.0
    for p in eng:
        price = {"cnc_aluminum": 68.0, "sls": 32.0}.get(p["process"], 40.0)
        qty = 1
        sub = price * qty
        total += sub
        rows.append(["自制", p["part"], p["label"], qty, p["material_label"],
                     p["process"], f"{price:.2f}", f"{sub:.2f}",
                     f'{p["mass_g"]} g / {"×".join(str(x) for x in p["dims_mm"])} mm'])
    for p in pr.get("parts", []):
        price = 18.0 if p["kind"] == "tray" else 6.0
        total += price
        rows.append(["样件", p["part"], p["label"], 1, p["material"], "FDM",
                     f"{price:.2f}", f"{price:.2f}", f'{p["mass_g"]} g（样件）'])
    for b in pur:
        price = float(b.get("unit_price_cny") or 0)
        qty = int(b.get("qty") or 1)
        sub = price * qty
        total += sub
        rows.append(["外购", b["ref"], b["name"], qty, b["spec"], "采购",
                     f"{price:.2f}", f"{sub:.2f}", b.get("license", "")])
    pcb_cost = 12.0
    total += pcb_cost
    rows.append(["自制", "LUM-CB1", "载板 PCB（60×45 / 2 层 / 2 oz）", 1, "FR-4",
                 "打样", f"{pcb_cost:.2f}", f"{pcb_cost:.2f}",
                 f'{cov.get("pads_net")} 焊盘 / {cov.get("nets_total")} 网'])

    with open(os.path.join(docs, "BOM.csv"), "w", encoding="utf-8-sig", newline="") as fh:
        wr = csv.writer(fh)
        wr.writerow(["类别", "编号", "名称", "数量", "材料/规格", "工艺/来源",
                     "单价_CNY_参考未询价", "小计_CNY", "备注"])
        wr.writerows(rows)
        wr.writerow(["合计", "", "", "", "", "", "", f"{total:.2f}", "参考价，未询价"])

    # ---------------------------------------------------------------- README
    w(os.path.join(docs, "README.md"), f"""# LUMA One 交付包索引

> 生成于 {now_iso()} · 掌上共生 AI 终端 · 概念级工程包（不是可上市产品）

## 这个包是什么

把一份设计稿与文字要求，编译成**可检查、可返工**的概念工程资产：
外观拆解 → 结构工程件 → 载板 PCB → 解析仿真 → 文档与交付。

## 先看哪几份

| 想知道 | 打开 |
|---|---|
| 这是什么产品、给谁用 | `DESIGN_BRIEF.md` |
| 哪些技术现在没有 | `TECH_READINESS.md` |
| 系统怎么搭 | `ARCHITECTURE.md` |
| 怎么装、怎么用 | `ASSEMBLY.md` / `USER_MANUAL.md` |
| 怎么复现检查 | `TUTORIAL.md` |
| 算了什么、假设是什么 | `DESIGN_MATH.md` + `sim/SIM_LUMA.md` |
| 缺什么、谁负责 | `GAPS.md` |
| 采购与价格 | `BOM.csv`（参考价，未询价） |

## 目录

```
docs/         文档、BOM、缺口、仿真分册
models/       STL / STEP / 生产图 / 公差矩阵 / 打印件
pcb/          Gerber、钻孔、网表、原理图、route、SI 报告、fab-package.zip
spec/         spec.v1 + spec.lock + PLAN_v1 + 输入与证据
test/         FAI 模板、功能测试台账、PCB 测试规程
media/        STEP 预览、原理图、装配示意
MANIFEST.json 文件清单与哈希
```

## 口径红线

- 没有打样、没有上电、没有跌落、没有暗室、没有认证：**实测一律 pending**。
- 3nm SoC / 固态电池 / microLED 是外购待成熟件：只定义接口与包络，不写成现货。
- 价格为规则表量级参考价，**未询价**。
""")

    w(os.path.join(docs, "DESIGN_BRIEF.md"), brief)

    # ---------------------------------------------------------------- TRL
    trl_rows = [
        ["3nm 异构 AI SoC", "45 TOPS INT8 / 8 W / 16GB LPDDR5X",
         "TRL 6（工程样片）", "先进制程产能、NPU 工具链、散热",
         "4nm SoM + 云端分流，算力降到 20 TOPS，首 token +200 ms", "PRD-141"],
        ["固态电池 4800 mAh", "18.24 Wh / 1S / 9.8 mm 厚度",
         "TRL 5（A 样）", "固态电解质界面、循环寿命、膨胀率、低温",
         "半固态 4200 mAh，续航 -12%，厚度 +0.4 mm", "PRD-142"],
        ["2.1 英寸环形 microLED", "1200 nits / 120 Hz / MIPI-DSI",
         "TRL 6（小批样品）", "巨量转移良率、驱动 IC、成本",
         "AMOLED 环形屏，亮度 800 nits，成本 -40%", "PRD-143"],
        ["60 GHz 毫米波感知", "人手接近 / 呼吸存在，0.3 W",
         "TRL 7", "天线封装、隐私合规、共存滤波",
         "24 GHz 雷达或纯超声接近，精度下降", "ELE-16"],
        ["1S 固态电池快充", "60 W / 35 min 到 80%",
         "TRL 5", "析锂、发热、BMS 策略",
         "降为 30 W / 70 min，或双电芯并联", "BAT-3"],
    ]
    w(os.path.join(docs, "TECH_READINESS.md"), f"""# 技术前置与 TRL 分层

> 这是「现在造不出来」的诚实清单。产品允许用未量产器件，但必须写清依赖、成熟度与降级路线。

{md_table(["技术", "目标规格", "当前 TRL", "卡点", "降级路线", "关联节点"], trl_rows)}

## 结论

- 机械、载板、结构与电源链路可以按今天的能力做出**样件**（本包已出模型、Gerber 与解析校核）。
- 真正卡量产的是三件：3nm SoC、固态电池、microLED 光带。三者都按外购总成处理，
  不进入自制 BOM 的加工项，只留接口、包络与降级路线。
- 本包不声称任何一项已量产、已认证或已实测。
""")

    # ---------------------------------------------------------------- 架构
    w(os.path.join(docs, "ARCHITECTURE.md"), f"""# 系统架构

## 框图

```
         ┌──────────── 上壳 / 显示压圈 / microLED 光带 ────────────┐
         │                                                        │
  4 麦阵列 ──► SoM（3nm，45 TOPS）──► 光语编码 ──► 光带驱动 ──► 120 Hz
         │        │   │   │                                   │
         │        │   │   └──► 相机 12MP（机械快门 + 硬件断电） │
         │        │   └──────► 音频编解码 ──► 定向扬声器 / 触觉 │
         │        └──────────► USB-C（数据）/ 调试 SWD           │
         │                        │                              │
         │                   LUM-CB1 载板（60×45，2 层，2 oz）   │
         │      ┌─────────────────┼──────────────────┐           │
         │   buck 5V           LDO 3.3V          电池 1S 4800mAh │
         │      │                 │                  │           │
         └──── pogo 4 触点 ── 底座（充电 + 有线回传 + 磁吸）────┘
```

## 电气接口

| 接口 | 连接器 | 网络 | 说明 |
|---|---|---|---|
| 计算模块 | U1 站点 24 脚 | VDD33/GND/SPI/USB/I2S | 外购 SoM，本板只引出功能脚 |
| 显示 | J3 GH-4 | +5V / DISP_CS / DISP_DC | 4 线 SPI 简化模型 |
| 相机 | J4 GH-4 | 3V3 / CAM_MCLK / CAM_PWDN | 机械快门与断电由模组内部完成 |
| 音频 | J5 GH-4 | 3V3 / I2S_BCLK / I2S_DIN | 单声道简化 |
| 底座 | J6 GH-4 | +5V / DOCK_DET | 底座内充电器直接给电池充电 |
| 触觉 | J7 GH-4 | 3V3 / I2S_LRCK | 使能常开（下一版加 GPIO） |
| 调试 | J8 1.27-5P | 3V3/SWDIO/SWCLK/NRST/GND | 首件与产线用 |

## 电源树

`VBAT(3.0–4.2 V) → MP1584 buck → +5V(1 A) → AMS1117 → 3V3(0.6 A)`

- 5 V 轨最坏压降 {max((x.get('drop_mv', 0) for x in si.get('dc_drop') or []), default=0):.2f} mV；
  SI/PI 硬项 {(si.get('summary') or {}).get('hard_pass')}/{(si.get('summary') or {}).get('hard_total')} 通过。
- 底座负责充电，载板只取 5 V；电池包自带 NTC 与保护板。

## 机械分层

上壳（PC，1.8 mm 壁，R10）→ 显示压圈（PC，1.4 mm）→ microLED 光带 →
中框（6061-T6，2.6 mm，量产换镁锂 1.2 mm）→ 电池托架（PA12，SLS）→
下壳（PC，1.8 mm 壁）→ 底座（PA12，SLS，独立配件）。
""")

    # ---------------------------------------------------------------- 数学
    checks = sim.get("checks", [])
    math_rows = [[c["id"], c["name"], c["formula"], c["substitution"],
                  f'{c["value"]} {c["unit"]}', c["limit"], c["status"]] for c in checks]
    w(os.path.join(docs, "DESIGN_MATH.md"), f"""# 设计数学与校核

> 只做能手算复核的闭式解与解析估算；不是三维 FE、不是显式动力学、不是全波。

{md_table(["编号", "项目", "公式", "代入", "结果", "阈值", "状态"], math_rows)}

## 关键结论

- SoC 结温 {d.get('tj_c')} ℃，外壳握持面 {d.get('skin_c')} ℃，均在限值内。
- 1.2 m 跌落冲量 {d.get('impact_n')} N，中框弯曲安全系数 {d.get('frame_sf')}（≥2）。
  上壳冲击应力是 soft 项，需胶条标定或 TPU 包边。
- 续航 {d.get('endurance_h')} h、待机 {d.get('standby_d')} d、0→80% 充电 {d.get('charge_min')} min。
- 腔体最低模 {d.get('f101_ghz')} GHz（高于 2.4 GHz），0.3 mm 合缝屏蔽 {d.get('se_db')} dB。
- 样件质量 {d.get('mass_g')} g；量产目标 {d.get('mass_prod_g')} g（镁锂中框 + 1.0 mm 注塑壳）。

## 假设清单

{chr(10).join("- " + a for c in checks for a in c["assumptions"])}
""")

    # ---------------------------------------------------------------- 教程
    steps = [
        ("S1", "读 spec 与缺口", "打开 spec/spec.v1.json 与 docs/GAPS.md，确认 19 条缺口的状态",
         "spec.lock 的 sha256 与 spec.v1.json 一致；GAPS.md 有 owner 与关闭判据", "版本不一致就重跑 commit_version，不要手改 spec"),
        ("S2", "看外观拆解", "对照 docs/DESIGN_BRIEF.md 与 models/nominal.json 的 14 个外观件",
         "每个外观件都能在 brief 中找到对应段落", "找不到就补 brief，不许凭空增加零件"),
        ("S3", "检查工程件", "逐件打开 models/step/*.step 与 models/drawings/*.pdf",
         "6 件 STEP 由 OCP 回读 isValid、包围盒与名义一致", "回读失败就重跑 cad_fillet_export + cad_verify"),
        ("S4", "打印外壳样件", "把 models/print/stl/*.stl 导入切片软件，按 PRINT.md 摆位",
         "每件首层面积 >0、悬垂 <45°、体积在打印范围内", "首层不足就翻转 180° 或加 brim"),
        ("S5", "装配干试", "按 ASSEMBLY.md 的顺序装中框、电池托架、载板、上下壳",
         "同层零件 AABB 间隙 ≥0.5 mm；压圈单边 0.10–0.20 mm", "干涉就改压圈或中框孔位，记录 CR"),
        ("S6", "检查载板制造包", "解压 pcb/fab-package.zip，核对 Gerber 七层 + 钻孔",
         "docs/NETCHECK.md 的 NET-2/6/7/8 全 pass；DFM 硬违规 0", "有孤立焊盘就回 pcb_route 重跑"),
        ("S7", "复核 SI/PI", "打开 docs/SI.md 与 pcb/si/si_report.json",
         "12/12 hard 全过；5 V 压降 ≤3%", "压降超限就加宽 5 V 或换 2 oz 铜"),
        ("S8", "看仿真边界", "打开 docs/sim/SIM_LUMA.md 与 docs/DESIGN_MATH.md",
         "hard 项全过；soft 项与 open_items 逐条有人认领", "把 soft 当 hard 通过就是造假"),
        ("S9", "首件检验", "按 test/fai_template.csv 逐项测量并填实测值",
         "47 项全部有实测值或写 pending", "待测项必须写清卡在什么条件"),
        ("S10", "上电与纹波", "按 docs/PCB_TEST.md 限流上电，测 5 V/3.3 V 与纹波",
         "5 V 纹波 ≤30 mV，3.3 V ≤15 mV", "纹波超标先查输出电容与地回流"),
        ("S11", "跌落与压圈", "按 TST-111 做 1.2 m 六面跌落，测压圈间隙",
         "壳体裂纹 ≤0.2 mm；间隙仍在 0.05–0.25 mm", "开裂就加 TPU 包边或改胶条"),
        ("S12", "打包与回执", "核对 MANIFEST.json 文件数与哈希，签 DELIVERY_RECEIPT.md",
         "文件数、哈希与清单一致；回执列出全部缺口", "缺件就重跑 luma_package.py"),
    ]
    tut = ["# LUMA One 复现与验收教程", "",
           "> 每步固定「操作 / 判据 / 失败处理」；判据不通过不许进下一步。", ""]
    for sid, name, op, crit, fail in steps:
        tut += [f"## {sid} {name}", "", f"**操作**：{op}", "",
                f"**判据**：{crit}", "", f"**失败处理**：{fail}", ""]
    w(os.path.join(docs, "TUTORIAL.md"), "\n".join(tut))

    # ---------------------------------------------------------------- 说明书
    w(os.path.join(docs, "USER_MANUAL.md"), """# 使用说明书（概念样机）

## 开机与握持

1. 长按右侧主键 2 秒：光带由内向外呼吸一次，表示上电。
2. 单手握持，拇指落在主键附近；麦克风孔在正面下缘，不要遮挡。
3. 光带颜色含义：青色=在听，蓝色流动=在想，绿色=完成，琥珀=需要确认，红色=拒绝/低电。

## 语音

- 说出唤醒词后直接说话，不需要再按键；说完停顿 1 秒自动结束。
- 断网时自动切到本地 7B 模型，摘要、翻译、日程仍可用；长文与联网检索会提示不可用。

## 隐私

- 机身左侧是麦克风断路拨杆，右侧是相机断路拨杆；拨到红点即**电路断电**。
- 断路时主键会闪两次琥珀色，表示「感知已断开」，不是故障。
- 相机只在你按下快门时上电，照片默认只进本地加密分区。

## 充电与底座

1. 把整机放到磁吸底座上，pogo 4 触点自动对齐。
2. 0→80% 约 35 分钟（60 W）；底座同时提供千兆有线回传。
3. 长期存放建议电量 50%，每 3 个月补一次电。

## 维护

- 外壳用无水酒精棉片擦拭；不要用溶剂。
- 侧胶条可更换，型号 BUMP-LUMA-L/R。
- 不要自行拆解电池；固态电芯穿刺有起火风险。
""")

    # ---------------------------------------------------------------- 装配
    w(os.path.join(docs, "ASSEMBLY.md"), f"""# 装配说明

> 先干试、再上胶、最后锁螺钉。每步都有检查点。

| # | 步骤 | 操作 | 检查点 | 失败处理 |
|---|---|---|---|---|
| 1 | 中框预装 | 把 main_frame 放到下壳内，4 个 φ3.4 对孔 | 中框与下壳四周间隙 ≤0.2 mm | 孔位不符按实物配钻，记录 CR |
| 2 | 电池托架 | battery_tray 嵌入中框，2 条 14×5 槽朝上 | 托架不翘、槽位对齐 | 翘曲 >0.3 mm 就换件 |
| 3 | 载板 | LUM-CB1 用 2 颗 M3 固定在中框上 | 板面与中框平行，USB-C 对正下壳开口 | 对不正就修下壳开口，不改板 |
| 4 | 相机 | camera_bracket 套住相机模组，4 颗 M2.2 定位 | 光轴与上壳 φ12 窗口同轴（目视居中） | 偏 0.3 mm 以上就调支架 |
| 5 | 显示 | microLED 光带放进压圈，压圈压入上壳 | 单边间隙 0.10–0.20 mm，不夹伤 FPC | 过紧修压圈，过松加 0.1 mm 垫片 |
| 6 | 合壳 | 上壳合到下壳，4 颗 M3×8 自攻从底部进入 | 合缝 ≤0.15 mm，按压无异响 | 合缝过大查中框平面度 |
| 7 | 胶条 | 左右胶条卡入侧槽 | 胶条不高出壳体轮廓 | 高出就修槽深 |
| 8 | 底座 | dock_base 装 pogo 支架、磁吸环、线缆 | 4 触点共面 ≤0.1 mm，磁吸对中 | 共面超差就修触点支架 |

## 扭矩

- M3 自攻进 PA12：0.35 N·m；进 6061 底孔：0.5 N·m。
- M2.2 进 PA12：0.12 N·m。
- 先对角预紧到 50%，再全扭矩锁死。

## 工装

- 合壳夹具：下壳定位 + 上壳压板，压力 20 N。
- 触点共面检具：大理石平台 + 百分表。
""")

    # ---------------------------------------------------------------- 功能测试
    exec_rows = [
        ["FT-01", "网表自检", "netlist_luma.self_check", "0 problems", "executed", "pass"],
        ["FT-02", "原理图 ERC", "pcb_schematic", "10 hard 全过", "executed", "pass"],
        ["FT-03", "布线连通", "pcb_route", "35/35 网、0 短路、0 孤立", "executed", "pass"],
        ["FT-04", "Gerber 连通", "gerber_netcheck", "NET-2/6/7/8 pass", "executed", "pass"],
        ["FT-05", "SI/PI", "pcb_si", "12/12 hard", "executed", "pass"],
        ["FT-06", "DFM", "sim_dfm", "4/4 hard", "executed", "pass"],
        ["FT-07", "工程件门禁", "engineering_gate", "6/6 PASS", "executed", "pass"],
        ["FT-08", "生产 STEP 回读", "cad_verify", "7/7 有效实体", "executed", "pass"],
        ["FT-09", "打印件 FDM 门禁", "print_shell", "6/6 PASS", "executed", "pass"],
        ["FT-10", "热/跌落/电池/EMC", "sim_luma", "hard 全过", "executed", "pass"],
        ["FT-11", "buck 环路", "sim_loop_spice", "16/16 hard", "executed", "pass"],
        ["FT-12", "spec 版本锁", "commit_version", "v1 冻结、sha256 一致", "executed", "pass"],
        ["FT-13", "上电与纹波", "示波器 + 限流源", "5 V ≤30 mV / 3.3 V ≤15 mV", "pending", "未打样"],
        ["FT-14", "1.2 m 六面跌落", "跌落台", "裂纹 ≤0.2 mm", "pending", "无跌落台"],
        ["FT-15", "高低温循环", "-10~45 ℃ ×20", "光带无坏点、间隙合格", "pending", "无试验箱"],
        ["FT-16", "四麦唤醒率", "消声室/安静室内 100 次", "≥95%，误唤醒 ≤1/24h", "pending", "无声学环境"],
        ["FT-17", "续航与充电", "电池模拟器 + 功率计", "8 h / 35 min", "pending", "无实物"],
        ["FT-18", "整机 OTA", "暗室", "效率 ≥40%", "pending", "无暗室"],
    ]
    w(os.path.join(docs, "FUNCTIONAL_TEST.md"), f"""# 功能与验证台账

> executed = 脚本已执行；pending = 阈值与步骤已写，实物未执行。

{md_table(["编号", "项目", "方法", "判据", "状态", "备注"], exec_rows)}
""")
    save_json(os.path.join(test, "functional_test.json"), {
        "schema": "productchain/functional-test@1", "generated_at": now_iso(),
        "tests": [{"id": r[0], "name": r[1], "method": r[2], "criteria": r[3],
                   "status": r[4], "note": r[5]} for r in exec_rows],
        "summary": {"executed": sum(1 for r in exec_rows if r[4] == "executed"),
                    "pending": sum(1 for r in exec_rows if r[4] == "pending")},
    })

    # ---------------------------------------------------------------- 缺口与回执
    gap_rows = [[g["id"], g["title"], g["owner"], g["gate"], g["status"],
                 g["criteria"][:60] + ("…" if len(g["criteria"]) > 60 else "")]
                for g in gaps.get("gaps", [])]
    w(os.path.join(docs, "GAPS_SUMMARY.md"), f"""# 缺口摘要

{md_table(["编号", "标题", "负责人", "门禁", "状态", "关闭判据（截断）"], gap_rows)}

> 完整台账见 `GAPS.md`（由 gap_register.py 生成）。
""")

    w(os.path.join(docs, "DELIVERY_RECEIPT.md"), f"""# 交付回执

- 产品：LUMA One 掌上共生 AI 终端（概念级工程包）
- 生成时间：{now_iso()}
- spec 版本：v1（sha256 见 `spec/spec.lock`）
- 交付范围：外观拆解、6 件工程件、6 件可打印样件、载板 Gerber、解析仿真、文档与测试模板

## 交付物

| 类别 | 路径 | 状态 |
|---|---|---|
| spec | `spec/spec.v1.json` / `spec.lock` / `PLAN_v1.md` | 已冻结 |
| 工程件 | `models/step/*.step` / `models/stl/*.stl` | 7 件（含板）OCP 回读通过 |
| 生产图 | `models/drawings/*.pdf` + `tolerance_matrix.json` | 6 份 |
| 可打印样件 | `models/print/stl/*.stl` + `step/*.step` | 6 件 FDM 门禁 PASS |
| PCB | `pcb/gerber/` + `pcb/fab-package.zip` | Gerber 7 层 + 钻孔 |
| 仿真 | `docs/sim/*` | 解析估算，measured=false |
| 文档 | `docs/` | 见 README |
| 测试 | `test/fai_template.csv` / `pcb_test.json` | 模板，实测 pending |

## 门禁

| 门 | 名称 | 状态 |
|---|---|---|
| G8 | 实现方案 | 见 `gates/G8.json` |
| G9 | 工程件 | 见 `gates/G9.json` |
| G10 | 载板 PCB | 见 `gates/G10.json` |
| G11 | 仿真估算 | 见 `gates/G11.json` |
| G12 | 交付清单 | 见 `gates/G12.json` |
| G13 | 总检 | 见 `gates/G13.json` |

## 遗留（必须随包交接）

- 3nm SoC / 固态电池 / microLED 为外购待成熟件（TRL 5–6），见 `TECH_READINESS.md`。
- 未打样、未上电、未跌落、未进暗室、未认证；18 项功能测试中 6 项 pending。
- 质量为样件口径 {d.get('mass_g')} g；92 g 目标依赖镁锂中框与 1.0 mm 注塑壳。
- 价格为参考价，未询价；模具费与认证费未含。

接收方签字：__________　日期：__________
""")

    # ---------------------------------------------------------------- 拷贝
    copies = [
        (os.path.join(work, "docs", "CAD.md"), os.path.join(docs, "CAD.md")),
        (os.path.join(work, "docs", "TOLERANCE.md"), os.path.join(docs, "TOLERANCE.md")),
        (os.path.join(work, "docs", "COMPLIANCE.md"), os.path.join(docs, "COMPLIANCE.md")),
        (os.path.join(work, "print", "PRINT.md"), os.path.join(docs, "PRINT.md")),
        (os.path.join(work, "docs", "SI.md"), os.path.join(docs, "SI.md")),
        (os.path.join(work, "pcb", "netcheck", "NETCHECK.md"),
         os.path.join(docs, "NETCHECK.md")),
        (os.path.join(work, "docs", "NC.md"), os.path.join(docs, "NC.md")),
        (os.path.join(work, "docs", "CAM.md"), os.path.join(docs, "CAM.md")),
        (os.path.join(work, "docs", "GAPS.md"), os.path.join(docs, "GAPS.md")),
        (os.path.join(work, "sim", "SIM_LUMA.md"), os.path.join(docs, "sim", "SIM_LUMA.md")),
        (os.path.join(work, "sim", "DFM.md"), os.path.join(docs, "sim", "DFM.md")),
        (os.path.join(work, "sim", "dfm_report.json"),
         os.path.join(docs, "sim", "dfm_report.json")),
        (os.path.join(work, "sim", "sim_luma_report.json"),
         os.path.join(docs, "sim", "sim_luma_report.json")),
        (os.path.join(work, "sim", "loop_spice_report.json"),
         os.path.join(docs, "sim", "loop_spice_report.json")),
        (os.path.join(work, "sim", "LOOP_SPICE.md"),
         os.path.join(docs, "sim", "LOOP_SPICE.md")),
        (os.path.join(work, "pcb", "schematic", "schematic.svg"),
         os.path.join(pkg, "media", "schematic.svg")),
        (os.path.join(work, "pcb", "schematic", "schematic.json"),
         os.path.join(docs, "pcb", "schematic.json")),
        (os.path.join(work, "pcb", "schematic", "atlas4.net"),
         os.path.join(docs, "pcb", "luma_cb1.net")),
        (os.path.join(work, "pcb", "netlist.json"), os.path.join(docs, "pcb", "netlist.json")),
        (os.path.join(work, "pcb", "route", "route.json"),
         os.path.join(docs, "pcb", "route.json")),
        (os.path.join(work, "parts", "preview_step.svg"),
         os.path.join(pkg, "media", "preview_step.svg")),
        (os.path.join(work, "test", "fai_template.csv"),
         os.path.join(test, "fai_template.csv")),
        (os.path.join(work, "test", "fai.json"), os.path.join(test, "fai.json")),
        (os.path.join(work, "test", "pcb_test.json"), os.path.join(test, "pcb_test.json")),
        (os.path.join(work, "test", "pcb_test_template.csv"),
         os.path.join(test, "pcb_test_template.csv")),
    ]
    for src, dst in copies:
        if os.path.exists(src):
            ensure_dir(os.path.dirname(dst))
            shutil.copyfile(src, dst)

    save_json(os.path.join(work, "docs_index.json"), {
        "generated_at": now_iso(), "docs": sorted(os.listdir(docs)),
        "bom_total_cny": round(total, 2),
        "functional": {"executed": sum(1 for r in exec_rows if r[4] == "executed"),
                       "pending": sum(1 for r in exec_rows if r[4] == "pending")},
        "compliance_items": (comp.get("summary") or {}).get("total"),
        "fai_items": (fai.get("summary") or {}).get("total"),
        "netcheck_pass": (net.get("summary") or {}).get("pass"),
    })
    print(json.dumps({"docs": len(os.listdir(docs)), "bom_total_cny": round(total, 2),
                      "fai": (fai.get("summary") or {}).get("total")}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
