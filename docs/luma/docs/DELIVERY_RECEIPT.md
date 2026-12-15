# 交付回执

- 产品：LUMA One 掌上共生 AI 终端（概念级工程包）
- 生成时间：2026-12-15T02:35:26+08:00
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
- 质量为样件口径 133.1 g；92 g 目标依赖镁锂中框与 1.0 mm 注塑壳。
- 价格为参考价，未询价；模具费与认证费未含。

接收方签字：__________　日期：__________
