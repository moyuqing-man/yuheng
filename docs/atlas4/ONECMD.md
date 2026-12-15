# 一条命令复跑报告（E1）

> 生成于 2026-12-15T03:16:51+08:00 · 解释器 `C:\Users\29427\AppData\Local\Programs\Python\Python311\python.exe` · plan `pipeline.atlas4.json` · 结论 **pass**

## 1. 步骤

| # | 步骤 | 状态 | 退出码 | 用时(s) |
|---|---|---|---|---|
| 1 | env · 锁版本环境自检（E2） | skipped | — | — |
| 2 | lineart_env · 线稿链环境记录 | skipped | — | — |
| 3 | annotate · 三级拆解标注（读 annotations.json） | skipped | — | — |
| 4 | color · 色彩分析 | skipped | — | — |
| 5 | geometry · 几何拆解 | skipped | — | — |
| 6 | verification_check · 查证记录校验 | skipped | — | — |
| 7 | verify_consistency · 一致性校验 | skipped | — | — |
| 8 | mobile · 手机竖版重排 | skipped | — | — |
| 9 | package · 线稿交付打包 | skipped | — | — |
| 10 | model3d · 3D 资产（建模/UV/烘焙/自检/导出） | skipped | — | — |
| 11 | audit · 旧链审计 G0–G7 | skipped | — | — |
| 12 | product · 产品落地 G8–G13 | pass | 0 | 952.57 |

## 2. 门禁总账

| 门 | 名称 | 状态 | 违规数 |
|---|---|---|---|
| G7 | 功能闭环与变更（固件/接线/功能测试/spec 改版） | pass | 0 |
| G8 | 实现方案（spec v1 冻结 + gap 登记） | pass | 0 |
| G9 | 工程件（生产 STEP 真圆角 + 公差 + 第三方 CAD 校验 + 可打印外壳） | pass | 0 |
| G10 | PCB 制造（原理图/ERC + 布线 + Gerber + 连通性 + KiCad + SI/PI） | pass | 0 |
| G11 | 仿真估算（旋翼飞行器域 / rotorcraft） | pass | 0 |
| G12 | 交付清单（教程 + 3D + 可打印外壳 + PCB + BOM + 仿真） | pass | 0 |
| G13 | 交付包总检（含门禁 schema 校验） | pass | 0 |

- hard_blocking：`[]`
- 门禁计数：`{'gates': 14, 'pass': 14, 'fail': 0, 'closed_violations': 10, 'open_violations': 0}`
- 环境自检：`{'pass': True, 'python': '3.11.4', 'core_bad': [], 'tools_missing': ['ffmpeg']}`

