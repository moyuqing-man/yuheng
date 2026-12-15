# LUMA One 复现与验收教程

> 每步固定「操作 / 判据 / 失败处理」；判据不通过不许进下一步。

## S1 读 spec 与缺口

**操作**：打开 spec/spec.v1.json 与 docs/GAPS.md，确认 19 条缺口的状态

**判据**：spec.lock 的 sha256 与 spec.v1.json 一致；GAPS.md 有 owner 与关闭判据

**失败处理**：版本不一致就重跑 commit_version，不要手改 spec

## S2 看外观拆解

**操作**：对照 docs/DESIGN_BRIEF.md 与 models/nominal.json 的 14 个外观件

**判据**：每个外观件都能在 brief 中找到对应段落

**失败处理**：找不到就补 brief，不许凭空增加零件

## S3 检查工程件

**操作**：逐件打开 models/step/*.step 与 models/drawings/*.pdf

**判据**：6 件 STEP 由 OCP 回读 isValid、包围盒与名义一致

**失败处理**：回读失败就重跑 cad_fillet_export + cad_verify

## S4 打印外壳样件

**操作**：把 models/print/stl/*.stl 导入切片软件，按 PRINT.md 摆位

**判据**：每件首层面积 >0、悬垂 <45°、体积在打印范围内

**失败处理**：首层不足就翻转 180° 或加 brim

## S5 装配干试

**操作**：按 ASSEMBLY.md 的顺序装中框、电池托架、载板、上下壳

**判据**：同层零件 AABB 间隙 ≥0.5 mm；压圈单边 0.10–0.20 mm

**失败处理**：干涉就改压圈或中框孔位，记录 CR

## S6 检查载板制造包

**操作**：解压 pcb/fab-package.zip，核对 Gerber 七层 + 钻孔

**判据**：docs/NETCHECK.md 的 NET-2/6/7/8 全 pass；DFM 硬违规 0

**失败处理**：有孤立焊盘就回 pcb_route 重跑

## S7 复核 SI/PI

**操作**：打开 docs/SI.md 与 pcb/si/si_report.json

**判据**：12/12 hard 全过；5 V 压降 ≤3%

**失败处理**：压降超限就加宽 5 V 或换 2 oz 铜

## S8 看仿真边界

**操作**：打开 docs/sim/SIM_LUMA.md 与 docs/DESIGN_MATH.md

**判据**：hard 项全过；soft 项与 open_items 逐条有人认领

**失败处理**：把 soft 当 hard 通过就是造假

## S9 首件检验

**操作**：按 test/fai_template.csv 逐项测量并填实测值

**判据**：47 项全部有实测值或写 pending

**失败处理**：待测项必须写清卡在什么条件

## S10 上电与纹波

**操作**：按 docs/PCB_TEST.md 限流上电，测 5 V/3.3 V 与纹波

**判据**：5 V 纹波 ≤30 mV，3.3 V ≤15 mV

**失败处理**：纹波超标先查输出电容与地回流

## S11 跌落与压圈

**操作**：按 TST-111 做 1.2 m 六面跌落，测压圈间隙

**判据**：壳体裂纹 ≤0.2 mm；间隙仍在 0.05–0.25 mm

**失败处理**：开裂就加 TPU 包边或改胶条

## S12 打包与回执

**操作**：核对 MANIFEST.json 文件数与哈希，签 DELIVERY_RECEIPT.md

**判据**：文件数、哈希与清单一致；回执列出全部缺口

**失败处理**：缺件就重跑 luma_package.py
