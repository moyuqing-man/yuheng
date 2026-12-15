# LUMA One 交付包索引

> 生成于 2026-12-15T02:35:26+08:00 · 掌上共生 AI 终端 · 概念级工程包（不是可上市产品）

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
