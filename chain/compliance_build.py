"""F3/F4/F5 · 合规路径与演示脚本定稿（生成两份可交付文档）。

F3 无线电型号核准：SRRC（中国）、FCC Part 15（美国）、CE RED（欧盟）各自要测什么、谁负责。
F4 锂电运输与安全：UN38.3、MSDS、运输标签、充电器与整机安全标准。
F5 演示：5 分钟脚本 + 每步证据 + 断线兜底 + Q&A。

口径：**只写路径与待办，不写“已认证”**。没有送检就没有证书，所有条目 status 只能是
`path_only` / `not_started`，不能写 `certified`。

用法：
  python chain/compliance_build.py --docs output/drone-full/docs --out work/atlas4
"""

from __future__ import annotations

import argparse
import json
import os
from datetime import datetime


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


ITEMS = [
    # id, 类别, 要求, 适用性, 状态, 责任方, 需要的证据/文件, 说明
    ("F3-01", "无线电", "SRRC 型号核准（工信部）", "中国境内销售/使用 2.4G 图传与遥控",
     "path_only", "整机厂/品牌方",
     "型号核准申请表、射频测试报告（频率范围/功率/带宽/杂散）、样机 2 台、营业执照",
     "本包只有 2.4G 链路方案，没有射频前端实测；送检前先做预扫"),
    ("F3-02", "无线电", "FCC Part 15.247 / 15B（美国）", "出口美国",
     "path_only", "整机厂/品牌方", "FCC ID、 accredited lab 测试报告、标签与用户手册声明",
     "可用模块化认证（模块已有 FCC ID）降低整机测试量，但整机仍需 Part 15B"),
    ("F3-03", "无线电", "CE RED 2014/53/EU（欧盟）", "出口欧盟",
     "path_only", "整机厂/品牌方", "DoC、RED 测试报告（RF/EMC/安全）、技术文件 TC F",
     "RED 覆盖射频、EMC 与安全；需欧盟授权代表"),
    ("F3-04", "EMC", "CISPR 32 / FCC Part 15B 辐射与传导", "整机 EMC",
     "path_only", "整机厂/品牌方", "半电波暗室或开阔场测试报告",
     "本包 EMC 是腔模+孔径估算（measured=false），不能替代暗室报告"),
    ("F4-01", "电池", "UN38.3 运输测试", "锂聚合物电池航空/海运",
     "path_only", "电芯/电池 pack 供应商",
     "UN38.3 测试摘要（T1–T8）、电芯规格书、pack 规格书",
     "4S 锂聚 pack 属 9 类危险品；空运还需空运鉴定报告与 PI965/966 合规包装"),
    ("F4-02", "电池", "MSDS / SDS（安全数据表）", "运输、仓储、报关",
     "path_only", "电池供应商", "MSDS（GB/T 16483 / ISO 11014 格式）",
     "MSDS 由供应商出具；整机厂随货提供"),
    ("F4-03", "电池", "运输标签与包装（UN3480/UN3481）", "航空/快递",
     "path_only", "发货方", "锂电池标记、方向标签、危险品申报单、UN 包装证明",
     "电量建议 ≤30%（空运）；具体以承运人要求为准"),
    ("F4-04", "安全", "GB 4943.1 / EN 62368-1（信息技术设备安全）", "整机与充电器",
     "path_only", "整机厂/电源厂", "安规测试报告、关键件清单（保险丝/隔离/温升）",
     "本包充电由外部平衡充完成，整机不含充电电路；充电器需单独认证"),
    ("F4-05", "环保", "RoHS / REACH", "欧盟销售",
     "path_only", "供应链", "BOM 物质声明、供应商 RoHS 报告、REACH SVHC 清单",
     "BOM 里 18 行物料需逐项收集声明"),
    ("F5-01", "运行", "无人机实名登记与飞行合规", "中国境内飞行",
     "path_only", "运营人/飞手", "实名登记码、飞手执照、空域申请/报备记录",
     "作品演示只在封闭场地、系留/低空，不进入机场净空区"),
]

RESPONSIBILITY = [
    ("整机厂 / 品牌方", "SRRC/FCC/CE 送检、DoC、标签、用户手册合规声明"),
    ("电池供应商", "UN38.3、MSDS、电芯规格书、危险品包装证明"),
    ("电源/充电器供应商", "安规认证（GB 4943.1 / EN 62368-1）与关键件清单"),
    ("结构/PCB 供应商", "RoHS/REACH 声明、材料与工艺变更通知"),
    ("运营人 / 飞手", "实名登记、执照、空域报备、飞行日志"),
]


def render_compliance(items: list) -> str:
    lines = ["# 合规路径与待办（F3 无线电 / F4 电池与安全）", "",
             f"> 生成于 {now_iso()}", "",
             "**先看口径**：本包只给路径、责任方与所需文件，**没有送检、没有证书**。",
             "任何一条都不能写成“已认证 / 已通过 / 可上市”。", "",
             "## 1. 条目", "",
             "| 编号 | 类别 | 要求 | 适用性 | 状态 | 责任方 | 需要的证据 |",
             "|---|---|---|---|---|---|---|"]
    for i in items:
        lines.append(f"| {i['id']} | {i['category']} | {i['requirement']} | {i['applicability']} | "
                     f"{i['status']} | {i['owner']} | {i['evidence']} |")
    lines += ["", "## 2. 责任方", "", "| 角色 | 负责 |", "|---|---|"]
    for r, d in RESPONSIBILITY:
        lines.append(f"| {r} | {d} |")
    lines += ["", "## 3. 说明与顺序", ""]
    for i in items:
        lines.append(f'- **{i["id"]}**：{i["note"]}')
    lines += ["", "建议顺序：先做预扫（EMC/RF）→ 改板 → 再送 SRRC/FCC/CE；"
              "电池文件与电芯采购同步启动；整机安规在结构与 BOM 冻结后做。", "",
              "## 4. 作品层面的说法", "",
              "- 可以说：已识别 SRRC/FCC/CE、UN38.3、MSDS、安规与环保路径，并列了责任方与所需文件。",
              "- 不能说：已通过认证、可直接上市、电池可随意空运。", ""]
    return "\n".join(lines) + "\n"


def render_demo(items: list) -> str:
    lines = ["# 5 分钟演示脚本（F5 定稿）", "",
             f"> 生成于 {now_iso()} · 目标：评委在 5 分钟内看到「照片 → 可检查的工程资产」全链，"
             "并且知道哪些没做。", "",
             "## 0. 演示前 3 分钟检查", "",
             "- [ ] `py -3.11 chain/run_chain.py --all --fast` 能跑完（或已有一份 `onecmd_report.json`）",
             "- [ ] `deliverables/drone-product/gates/index.json` 的 `hard_blocking` 为空",
             "- [ ] 浏览器已打开 `output/drone-full/MANIFEST.json` 与 `docs/TUTORIAL.md`",
             "- [ ] 3D 查看器已加载 `deliverables/drone3d/drone_assembled.glb`",
             "- [ ] 断网也能演示（所有文件本地）", "",
             "## 1. 时间轴", "",
             "| 时间 | 动作 | 打开什么 | 一句话 | 证据 |",
             "|---|---|---|---|---|"]
    acts = [
        ("0:00–0:30", "开场：把问题说清", "`图铸-ATLAS4-手机教学.html` 封面",
         "不是“生成一张图”，是把照片编译成可拆、可检、可返工的工程资产。",
         "手机页封面 + 一句话定位"),
        ("0:30–1:20", "照片 → 线稿/拆解", "`runs/drone/annotate/03_annotated_with_legend.png`、"
         "`runs/drone/mobile/03b_mobile_p1.png`",
         "三级拆解：模块→子模块→零件；每个件有色彩、几何、可见性。",
         "标注大图 + 手机竖版"),
        ("1:20–2:10", "3D 可拆合", "`deliverables/drone3d/drone_assembled.glb`（爆炸视图）",
         "172,816 面、9 张贴图，能拆能合；剪影 IoU 0.9645。",
         "GLB + `selfcheck.json`"),
        ("2:10–3:00", "方案树与 gap", "`spec/atlas4/spec.v2.json` + `docs/atlas4/PLAN_v2.md` + "
         "`docs/GAPS.md`",
         "107 节点、14 个 gap 全部有 owner/判据/门禁；改版走 CR-001。",
         "spec.lock + GAPS.md"),
        ("3:00–3:50", "工程件与制造", "`output/drone-full/models/step/`、`models/print/`、"
         "`pcb/fab-package.zip`、`docs/PMI.md`",
         "真圆角/公差 STEP、8 件可打印外壳、Gerber 包、单件 AP242 PMI。",
         "CAD 回读 + 网表比对 + CAM 复核"),
        ("3:50–4:30", "门禁与一键复跑", "`deliverables/drone-product/gates/index.json` + "
         "`work/atlas4/onecmd_report.json`",
         "G7–G13 全绿、hard_blocking 为空；一条命令可复跑，门禁有 schema。",
         "index.json + ONECMD.md"),
        ("4:30–5:00", "收尾：说清没做什么", "`docs/COMPLIANCE.md` 与红线页",
         "未打样/未打印/未烧录/未试飞/未认证；下一步是实测与合规。",
         "合规路径 + 待办"),
    ]
    for a in acts:
        lines.append("| " + " | ".join(a) + " |")
    lines += ["", "## 2. 断线兜底", "",
              "- 如果 3D 打不开：直接开 `deliverables/drone3d/preview/3d_sheet.png`，口述 IoU。",
              "- 如果命令跑不动：开 `work/atlas4/onecmd_report.json` 与日志，说明哪一步失败、为什么。",
              "- 如果被问“真的能造吗”：打开 `docs/COMPLIANCE.md` 与 `docs/FAI.md`，"
              "说“文件齐、判据齐，但没打样/没实测”。", "",
              "## 3. 三条红线话术", "",
              "1. **能说**：名义件 + 解析估算 + 二维有限元 + BEMT + 门禁判据。",
              "2. **能说**：引脚级网表 + ERC 10 条 hard + DRC 0 error + 网表↔版图逐网比对。",
              "3. **不能说**：已打样 / 已打印 / 已烧录 / 已试飞 / 已认证 / 可直接量产。", "",
              "## 4. 预设问答", "",
              "| 问题 | 回答 |", "|---|---|",
              "| 这是 AI 画的吗？ | 线稿/标注是 AI 判断，几何/门禁/STEP/PCB 是确定性脚本；两者分开记录。 |",
              "| 为什么有 14 个 gap？ | 缺口不是失败，是待办；每条有 owner、关闭判据与门禁。 |",
              "| 能直接生产吗？ | 不能。文件与判据齐，但未打样/未实测/未认证，路径在 COMPLIANCE.md。 |",
              "| 和现有 CAD 反推有什么区别？ | 从单张照片出发，带证据链、版本锁与可返工门禁，不是只出一个网格。 |", ""]
    return "\n".join(lines) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(description="合规路径与演示脚本")
    ap.add_argument("--docs", required=True, help="交付包 docs/")
    ap.add_argument("--out", required=True, help="work/<name>")
    args = ap.parse_args()

    items = [{"id": i[0], "category": i[1], "requirement": i[2], "applicability": i[3],
              "status": i[4], "owner": i[5], "evidence": i[6], "note": i[7]}
             for i in ITEMS]
    payload = {"schema": "designchain/compliance@1", "generated_at": now_iso(),
               "items": items,
               "summary": {"total": len(items),
                           "certified": sum(1 for i in items if i["status"] == "certified"),
                           "path_only": sum(1 for i in items if i["status"] == "path_only"),
                           "note": "没有送检；certified 必须为 0"},
               "responsibility": [{"role": r, "owns": d} for r, d in RESPONSIBILITY]}
    docs = os.path.abspath(args.docs)
    os.makedirs(docs, exist_ok=True)
    with open(os.path.join(docs, "COMPLIANCE.md"), "w", encoding="utf-8") as f:
        f.write(render_compliance(items))
    with open(os.path.join(docs, "DEMO.md"), "w", encoding="utf-8") as f:
        f.write(render_demo(items))
    os.makedirs(os.path.abspath(args.out), exist_ok=True)
    with open(os.path.join(os.path.abspath(args.out), "compliance.json"), "w",
              encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False, indent=2)
    print(json.dumps({"pass": payload["summary"]["certified"] == 0,
                      "items": len(items), "docs": docs}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
