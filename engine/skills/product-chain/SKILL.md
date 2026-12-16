---
name: product-chain
title: 外观拆解 → 工程件 → PCB → 仿真 → 交付（编排）
description: 把已冻结的硬件 spec 落成可交付资产：拆外观件/工程件/现成件，生成名义 STL、STEP（自建平面 B-rep 写出器 + 自建零依赖读取器/校验/等轴测预览）与三视图，把外观壳体抽成壁厚 1.8 mm 的可直接 3D 打印薄壁件（盲孔螺柱 + FDM 门禁 + 打印前检查），跑飞控 PCB 的 Gerber/DFM 并把板装进 3D 装配，用 Blender（可选）做独立复核，跑 partgate 六道门禁，产出气动/热/EMC/结构 解析估算、教学步骤、BOM、数学陈述、多方案、装配说明、说明书与交付回执，并用 G8–G13 门禁把“缺哪一项”变成机器可读结论。
---

# 产品落地链（product-chain）

上游是 `impl-spec` 冻结的 spec（`spec/spec.v1.json`）。本技能只做一件事：

> 把 spec 里的节点变成**能被检查的文件**，并明确哪些还没做。

十二条纪律：

1. **只读上游**：不改 `runs/`、`deliverables/*-chain/`、已冻结 spec；复制而不是搬移。
2. **不伪造**：没有工厂就不写“已打样”，没有求解器就不写“仿真通过”，没有询价就写“参考价（未询价）”。
3. **尺寸可追**：毫米尺寸 = 标注像素 × 0.1945 mm/px（轮距 360 mm 声明值），第三维是名义假设，逐件写明。
4. **门禁可读**：每步一个 `gates/G*.json`，字段固定 `schema/gate/name/pass/status/severity/stats/violations/artifacts`。
5. **先粗后细**：先拆件、再算、再出模型与图，最后才写文档；文档数字全部从 JSON 读。
6. **交付清单硬判**：缺教程 / 3D（STL+STEP）/ PCB / BOM / 仿真 / 说明 / 回执任一项，G12 直接 fail；安装动画改为可选。
7. **STEP 交给第三方内核出，自己再读一遍**：几何由 `cad_fillet_export.py` 调 OpenCASCADE（OCP，FreeCAD 同源内核）生成真圆柱面 / 圆环面圆角与抽壳，`cad_verify.py` 在新进程里回读 + KiCad OCC 二次导入；`step_export.py` 的自建 AP214 B-rep 保留为**零依赖回退链**（`step_nominal/`），`step_validate.py` 继续独立校验拓扑与度量。没有 CAD 内核时 G9 直接 fail，不许拿名义件冒充生产件。
8. **公差只有一套数字**：`mfg_spec.py` 出每件公差表（IT8/IT13、H8、位置度 A|B|C）；STEP 用标准 `PROPERTY_DEFINITION` 携带，2D 图（PDF/DXF）按同一份表标注。改公差必须 STEP 与图纸同版本改，不许只改文档。
9. **能用真工具就用真工具，也可以不用**：Blender 在就做独立 STL 复核（体积对 CAD B-rep）+ 渲染；不在就记 `skipped`，G9 不靠它。
10. **仿真只做能复核的**：动量理论 / BEMT+涡管 / 集总热阻 / 环天线 / 悬臂梁 / 二维有限元（梁+板）/ 三维实体 hex8 / 自建 SPICE，公式、代入值与网格收敛全部落表；三维实体只做线弹性小变形，不冒充商业 FE 的接触/塑性/疲劳，也不冒充 RANS 与暗室。
11. **不覆盖**：spec tag 已存在就复用并校验 lock，绝不重写 v1。
12. **整体先行（PC-08 硬门禁）**：L1 整体形态 → L2 学科评估 → L3 总布局 → L4 模块 → L5 零件 → L6 工艺；G8 由 `chain/whole_first_check.py` 判——必做学科（按 domain 查 `profiles/product-hardware.json`）必须有指标+阈值+证据，`phase=part` 的依赖链必须经过 `whole/layout`；缺整机评估直接给零件 → G8 fail 并报 `discipline:<category>` / `node_id`。PLAN 按整体→零件顺序渲染。

## 一条命令

```bash
python engine/skills/product-chain/scripts/chain.py \
  --project deliverables/drone-chain/project.json \
  --image runs/drone/00_selected_frame.jpg \
  --brief work/atlas4/brief.md \
  --flow work/atlas4/evidence/flow_handwritten.md \
  --run work/atlas4 --spec-repo spec/atlas4 --docs docs/atlas4 \
  --out deliverables/drone-product --package output/drone-full \
  --name "Atlas-4 四旋翼巡检无人机" \
  --goal "把一张产品照片编译成可制造、可验收、可改版的工程资产" \
  --users "持证飞手,巡检班组" --sku atlas4 --request work/req_atlas4.json
```

退出码 0 仅代表 G8–G13 全过；`chain_report.json` 里的 `open_items` 仍然要随交付交接。

## 六个门禁

| 门 | 名称 | 靠什么判 | 失败怎么办 |
|---|---|---|---|
| G8 | 实现方案 | split 成功 + spec schema pass + 版本锁一致 + PLAN 已渲染；**整体先行 hard**：whole/layout 存在、必做学科有指标+阈值+证据、part 依赖链经过 whole/layout（`whole_first_check.py`，含旧 spec 迁移）；**给了 `--request` 时**还要求输入解析成功（字段全带 source） | 回 impl-spec 改树，不许跳过；按 `whole_first.violations` 的 `node_id` 补学科/顺序 |
| G9 | 工程件 | 每件 partgate verdict ∈ {PASS, PASS_WITH_WARN}、图纸尺寸 = STL 包围盒、**生产 STEP 由 CAD 内核出（cad_valid 10/10、圆环面 >0）、第三方回读 10/10 + KiCad OCC ok、公差属性 10/10**、`step_nominal/` 自建链 10/10 回退、孔位依据审计（assumed 必须可调/现场配作）；**外观可打印外壳 8/8 过 FDM 门禁 + STEP 回读**；Blender 有则按 CAD 体积复核、无则 skipped | 改截面/改材料/改工艺后重跑；CAD 内核缺失（FreeCAD 或 `pip install cadquery-ocp`）时不许用名义件顶替 |
| G10 | PCB 制造 | 引脚级网表自检 0 问题 + ERC 10 条 hard 全过 + 布线 32/32 网全通（0 短路/0 孤立/0 NC 误连）+ Gerber/DFM 0 违规 + 连通性 hard 全过（含 NET-6/7/8 网表比对）+ KiCad DRC 无 error + **元件审计/渲染/采购三份报告不再跳过** + **叠层/阻抗/直流压降/回流 12 条 hard 全过** | 修网表或布线，不许放宽规则 |
| G11 | 仿真估算 | 气动/热/EMC/结构 的 hard 项全过，且 **DFM（4 条）· EMC（2 条）· FEA（3 条）· FEM（6 条）· 三维实体（7 条）· CFD（5 条）· 环路 SPICE（16 条）** 专项 hard 全过；**公开案例实验台（4 条）**：每条参数须有 source、参照须与输入不同源；精度残差按 soft 记录不阻断；EMC 允许“措施后通过”，但 `measured=false`；FEM/CFD 自检（梁点载、级数解、动量理论）必须过；**环路用自建 SPICE 内核（MNA+Newton+BE+AC），RI=1/G_CS 已按 datasheet 核对，fc 按 hard 判** | 改参数或补措施，不许把阈值改松 |
| G12 | 交付清单 | 教程 + STL/STEP + 图纸 + PCB + BOM + 仿真 + 说明 + 回执齐全，动画与 3D 预览可选 | 缺什么补什么，不许口头补齐 |
| G13 | 总检 | G8–G12 全过 | 按 blocked 列表逐项返工 |

## 脚本分工

| 脚本 | 输入 | 输出 |
|---|---|---|
| `split_parts.py` | `project.json` | 外观件 / 工程件 / 现成件 / L3 基元四类，工程件名义尺寸与质量 |
| `chain/whole_first_check.py` | spec（+ 可选 model.graph） | G8 整体先行门禁：phase 顺序、必做学科覆盖、`discipline:<cat>`/`node_id` 违规（PC-08） |
| `chain/content_check.py` | docs + spec/BOM/sim | G12/G13 内容一致性：白名单、跨产品禁词、关键数字交叉核对（PC-05） |
| `part_geom.py` | — | 几何内核：截面多边形 + 通孔（12/16/20 边形）+ 45° 倒角 + 挤出 → 面表 / STL / 体积；圆孔同时带真圆元数据（`circles`），供 STEP 写圆柱面；STL 与 STEP 共用一套几何 |
| `export_nominal.py` | `parts_split.json` | `stl/*.stl`（带孔/倒角/壁厚）+ `drawings/*_drawing.svg` + `nominal.json`（体积、质量、孔数现算） |
| `cad_core.py` | — | 探测 FreeCADCmd / OCP(py3.11) 后端，无界面跑 CAD 脚本，结果走 JSON；没装就明确 `missing` |
| `cad_fillet_export.py` | split + nominal + step_report + pcb | 生产件 `step/*.step`（真圆柱/圆环面圆角 + 抽壳 + `PROPERTY_DEFINITION` 公差）+ `stl/*.stl` + `atlas4_assembly.step` + `cad_fillet_report.json`（表面普查/体积/圆角实值） |
| `ocp_build.py` / `ocp_read.py` | plan JSON | OpenCASCADE 构建 / 回读（py3.11 子进程）；`ocp_read` 是第三方回读证据 |
| `cad_verify.py` | parts 目录 + nominal + cad 报告 | `cad_verify.json` + `docs/CAD.md`：新进程回读 10/10、KiCad OCC 导入、生产 STL 水密/壁厚、圆角半径与内圆角判据 |
| `mfg_spec.py` | — | 每件公差表（IT8/IT13、H8、位置度 A\|B\|C、基准/表面/检验）+ STEP 产品属性键值 |
| `drawing_build.py` | split + nominal + cad 报告 | `drawings/*.svg/.pdf/.dxf`（尺寸偏差 + 形位公差框 + 基准 + 标题栏）+ `tolerance_matrix.json` + `docs/TOLERANCE.md` |
| `step_export.py` | split + project + pcb | 回退链 `step_nominal/<part>.step`（平面 + 圆柱面）+ `atlas4_assembly.step` + `step_report.json`（写出侧自检） |
| `step_validate.py` | step 目录 + nominal + step_report | `step_validate.json`（语法/语义/拓扑/度量/装配五层）+ `preview_step.svg/.png`（零依赖等轴测预览） |
| `blender_build.py` | nominal + step_report + pcb | `blender/atlas4_scene.blend` + 2 张预览 PNG + `blender_report.json`（独立体积/包围盒复核；无 Blender 则 skipped） |
| `engineering_gate.py` | split + nominal | 每件 `spec.json`/`calc.json`/`gate-report.json`，汇总 `engineering_gate.json` |
| `print_shell.py` | project + split | `print/stl/*.stl` + `print/step/*.step`（8 件可打印外壳）+ `print/gates/<part>/gate-report.json`（fdm 档案）+ `print_report.json` + `PRINT.md` |
| `pcb_build.py` | — | `board/` 七层 Gerber + BOM/CPL → 调 pcb-output → `fab-package.zip` + `pcb_build.json`；`--reuse-route` 时按「网表 sha256 + 布线参数」命中 `route/route_inputs.json` 就跳过 `pcb_route`（下游 Gerber/DFM/DRC 仍全量重算） |
| `sim_build.py` | split + pcb | `sim/sim_report.json` + `sim/SIMULATION.md`（气动 / 热 / EMC / 结构解析估算） |
| `sim_dfm.py` | nominal + pcb | `sim/dfm_report.json` + `sim/DFM.md`（可制造性 6 条 + 成本/起订量 5 条；`unquoted=true`） |
| `sim_emc.py` | nominal + pcb | `sim/emc_report.json` + `sim/EMC.md`（腔模谐振 / 孔径屏蔽 / 共模发射 / 远场判定；`measured=false`） |
| `sim_fea.py` | nominal + pcb | `sim/fea_report.json` + `sim/FEA.md`（悬臂梁 + 简支板 + 孔壁挤压；闭式解，系数按 a/b≈2 修正） |
| `sim_fem.py` | nominal + pcb | `sim/fem_report.json` + `sim/FEM.md`（二维有限元：Hermite 梁单元 + 12 自由度板单元，带状 Cholesky，网格收敛性自检） |
| `sim_solid.py` | — | `sim/solid_report.json` + `sim/SOLID.md`（三维实体 Hex8：机体板 + 机臂方管；Jacobi CG；网格收敛 + 梁理论对照） |
| `sim_cfd.py` | split + pcb | `sim/cfd_report.json` + `sim/CFD.md`（BEMT + Prandtl 叶尖损失 + 涡管 Biot–Savart；非 RANS，无叶型实测） |
| `spice_engine.py` | — | 零依赖 SPICE 内核：MNA + Newton + 后向欧拉瞬态 + 复频域 AC（R/L/C/V/I/D/DL/G/E/S/CL） |
| `sim_loop.py` | pcb_build + netlist + BOM | 旧版 `sim/loop_report.json`（算子替代 SPICE，保留作对照，不再进 G11） |
| `sim_loop_spice.py` | pcb_build + netlist + BOM | `sim/loop_spice_report.json` + `sim/LOOP_SPICE.md`（RI=1/G_CS datasheet 核对；AC 断环 + Ridley He；逐周期 PCM 瞬态；fc hard） |
| `pcb_si.py` | pcb_build + route + gnd_pour | `pcb/si/si_report.json` + `SI.md`（叠层/微带 Z0、直流压降、电流密度、回流覆盖；12 条 hard） |
| `phase2_build.py` | pcb + docs + test | `test/pcb_testplan.md` + `test/pcb_test_template.csv` + `test/pcb_test.json`（19 条首件/上电/示波器/跌落台架）+ `docs/RFQ.csv` + `docs/BOM_PCB.csv` + `docs/QUOTE.md`；`--import-test` 导入实测判定 |
| `sim_common.py` | — | 各专项共用的判据行 / 汇总 / 落盘工具（与 `sim_report.json` 同 schema） |
| `sim_merge.py` | 七份 `*_report.json` | 合并版 `SIMULATION.md`（气动热 + DFM + EMC + FEA + FEM + CFD + 环路 + 统一边界声明；分册保留） |
| `bench_run.py` | `bench_cases.json` + `bench_library.json` + `bench_data/` | `sim/bench_report.json` + `sim/BENCH.md`（外部公开机械复算：3 副 APC 桨对 UIUC 风洞实测 CT/CP、M6 螺栓对 ISO 898-1、Lee Spring 弹簧对目录刚度、igus TR18x4/DS10x25 丝杠对公布效率；hard 判台账可溯源与参照独立，精度残差按 soft 逐条报；`--check` 只做入库自检） |
| `bench_library.json` | — | 案例库目录：7 个模型（桨/动量/气垫/螺栓/轴承/弹簧/丝杠）各自的输入输出、公式、公开数据源、标定案例、已知偏差与覆盖缺口；新案例须按 `add_rule` 六条入库 |
| `bench_models.py` | — | 实验台模型库：参数化 BEMT（可切名义/实测极曲线）、动量理论、气垫泄漏功率、螺栓预紧、轴承 L10、弹簧刚度、丝杠效率；全部闭式解 |
| `resolve_input.py` | `req.json` + `resolve_rules.json` | `resolve.json` + `RESOLVE.md`：输入解析阶梯 L0–L5（已知 / 权威检索 / 图比例反推 / 类别区间 / 科幻降维 / 物理拒绝），逐字段留 status 与 source，未查证留空；`chain.py --request` 会在 G8 前自动调用 |
| `gerber_netcheck.py` | gerber 目录 + drl + pcb (+ netlist) | `netcheck_report.json` + `NETCHECK.md`（RS-274X 子集解析 + 并查集连通性；有网表时 NET-2 转 hard 且 NC 焊盘豁免，并加 NET-6/7/8） |
| `kicad_check.py` | pcb + profile (+ netlist/route) | `kicad_report.json` + `KICAD.md`（生成 `.kicad_pcb` + 配套 `.kicad_pro`（最小线宽/间距按本板实际 0.1524 写，不用默认 0.2 误报）→ DRC → 回环导出；灌引脚级网表后电气检查生效，NC 焊盘留 net 0） |
| `footprint_lib.py` | KiCad 10 官方封装库 | vendor 进 `lib/footprints/*.kicad_mod`（IPC-7351B 名义 land pattern）：`pad_table` + 焊盘几何单一事实源 + `pad_verify.json` 尺寸复核 |
| `netlist_source.py` | footprint_lib | 网表唯一事实源：41 器件 / 141 焊盘（8 NC）/ 33 网络；焊盘几何取官方封装，U1/U2（0.5 mm）与 U3（0.65 mm）的 land pattern 位置用 2.5 mm 建模站点 |
| `pcb_schematic.py` | netlist_source | `schematic.json` + `atlas4.net` + `schematic.svg`（符号式：方框+引脚+网络标签）+ ERC 11 条（10 hard） |
| `pcb_route.py` | netlist_source | `route.json`（0.0625 栅格两层迷宫布线：MST + A\* + 3 轮失败优先重试；信号 0.1524 / +5V 0.3；焊盘按封装原尺寸建禁布区、THT 焊盘两层都避让；含独立并查集复算 `verify`，NC 焊盘不布线且查误连） |
| `sim_ngspice_xcheck.py` | loop_spice_report | `ngspice_xcheck.json`：同一网表用 ngspice 重跑 AC 环路与功率级瞬态，比 PM / fc / ΔIL / 纹波 |
| `align_check.py` | split + project + nominal | `align_report.json` + `ALIGN.md`（外观件投影尺寸 vs 工程件名义尺寸；主轴硬判、第二维与 Z 标设计假设） |
| `tutorial_build.py` | split + eng + pcb + step + sim | `docs/TUTORIAL.md`（17 节 43 步，含判据与失败处理）+ `tutorial_report.json` |
| `docs_build.py` | spec + split + 两个 gate | `docs/` 七份文档 + `media/install_anim.gif` + `MANIFEST.json` |
| `chain.py` | 以上全部 | `gates/G8–G13.json` + `chain_report.json` + 交付包 |

## 产物结构

```
deliverables/<name>-product/
  gates/G8.json … G13.json
  chain_report.json          # 门禁 + 统计 + 命令退出码 + 未完成项
output/<name>-full/
  MANIFEST.json
  spec/spec.v1.json  spec.lock  PLAN_v1.md
  models/stl/*.stl   models/step/*.step + atlas4_assembly.step + step_report.json + step_validate.json
  models/step_nominal/*.step                    # 零依赖回退链（自建 B-rep）
  models/cad_fillet_report.json  models/cad_verify.json
  models/print/stl/*.stl  models/print/step/*.step  models/print/gates/…  models/print/print_report.json
  models/drawings/*.svg + *.pdf + *.dxf + tolerance_matrix.json   models/nominal.json
  pcb/gerber/…       pcb/fab-package.zip     pcb/pcb_build.json
  pcb/si/si_report.json  pcb/parts.json  pcb/lib/{symbols,footprints}  pcb/gnd_pour.json
  docs/SI.md  docs/PCB_TEST.md  docs/RFQ.csv  docs/BOM_PCB.csv  docs/QUOTE.md
  test/pcb_testplan.md  test/pcb_test_template.csv  test/pcb_test.json
  docs/pcb/{netlist.json, schematic.json, route.json, atlas4.net}
  media/preview/schematic.svg
  docs/BOM.csv DESIGN_MATH.md OPTIONS.md ASSEMBLY.md
       USER_MANUAL.md FEEDBACK_PLAN.md DELIVERY_RECEIPT.md
       TUTORIAL.md SIMULATION.md DFM.md EMC.md FEA.md FEM.md SOLID.md CFD.md LOOP_SPICE.md ALIGN.md PRINT.md
       CAD.md TOLERANCE.md SI.md PCB_TEST.md QUOTE.md
       BOM.csv BOM_PCB.csv RFQ.csv
       sim/dfm_report.json emc_report.json fea_report.json fem_report.json solid_report.json cfd_report.json loop_spice_report.json
  media/preview/atlas4_scene.blend  preview_iso.png  preview_exploded.png
                preview_step.svg  preview_step.png   # 自建预览，零依赖
  media/install_anim.gif    # 可选，不再是交付硬项
```

## 工程件口径（当前 9 件）

| spec 节点 | 件号 | 材料/工艺 | 名义尺寸来源 |
|---|---|---|---|
| STR-111 | body_frame | 6061-T6 / CNC | M1 轴向 1091×540 px → 212×105 mm，板厚 4 mm |
| STR-112 | battery_tray | 6061-T6 / CNC | M1.2 → 100.8×27.8 mm，深度名义 60 mm |
| STR-113…116 | arm_fl/fr/rl/rr | 6061-T6 / CNC | M2.1–M2.4 轴向长度，截面统一 21×21 方管 |
| STR-117/118 | leg_left/right | PA12 / SLS | M5.1/M5.2，厚度 8 mm |
| STR-119 | gimbal_bracket | 6061-T6 / CNC | M4.1 → 54×30 mm，厚 8 mm |

机臂与起落架按悬臂梁校核（σ = M·c/I，δ = FL³/3EI）；相机支架另算 RSS 误差预算与热漂移。

几何口径（`part_geom.py`）：底板/腿/云台架/电池仓都按**实体**建，不再是一张等厚板——
`pocketed_plate()` 做单面盲口袋（承力带全厚、袋底留 3.0 mm），`open_tray()` 做开口抽壳
（底板 1.6/3.0 + 等壁厚侧壁 1.6/2.5 + 顶圈 + 过孔螺柱 od7），电池仓另有 2 条 16×6 绑带槽；
机臂为 1.6 mm 壁厚方管（内腔贯通），机臂与起落架保留 45° 倒角。圆孔按孔径取 12/16/20 边形，
圆角按**弦长 ≥0.55 mm** 反推分段数（`arc_segments()`，90° 弧一步 π/2seg），
避免小内圆角折边低于 0.5 mm 最小特征。螺纹按底孔建模（M3 → φ2.5）并标注，
公差落 `tolerances` + 图纸注记（不做 AP242 PMI），拔模对 CNC/SLS 判「不适用」。
9 件合计 38 个孔（含 4 个螺纹底孔、4 个机臂横孔）、4132 三角面、390.7 g（板 315.5 / 臂 75.2）。
**底盘 body_frame 保持 4 mm 实心**：按当前坠落工况板应力 151.6 MPa，抽壳到 1.6 mm 会到 ≈947 MPa
（1/t² 放大 6.25 倍），远超 184 MPa 许用（SF 1.5）；要么加筋要么换 7075-T6，已记入待办。

**曲面口径（自建 STEP）**：只有仍是 prism 的 `body_frame` 在 STEP 里写**真圆柱面**
（`CYLINDRICAL_SURFACE`，13 条）；抽壳/口袋件是多腔体面表，走通用平面 B-rep 写出，孔壁为多边形平面。
**生产 STEP**（§30，OpenCASCADE）另有一套：10/10 有效实体、180 条圆柱面 + 24 条圆环面、
R1 顶底周圈真圆角、公差随文件（`PROPERTY_DEFINITION`）。STL 始终是多边形——STL 格式只有三角面，
这是格式限制，不是精度偷懒。体积记两个数：`volume_mm3`（网格，供 partgate/Blender/STL）与
`volume_exact_mm3`（解析），不用放宽阈值去抹平差值。
**没有**的是自建写出器的曲面圆角与布尔运算（斜孔/侧孔/孔相交未实现——38 孔全部沿主轴或方管横孔，
当前无此类需求，触发条件见链路说明 §26）；孔位依据进 G9 审计（assumed 必须可调或现场配作）。

## 可打印外壳口径（外观件 8 件）

外观 3D（GLB）是识图重建的浅浮雕，没有壁厚 / 内腔，切片软件切不出来；`print_shell.py`
按标注尺寸把它重建成**参数化薄壁实体**，逐件出 STL + STEP，并过 `fdm` 工艺档案的 G0–G6。

| 件 | 来源 | 外形 L×W×H (mm) | 做法 |
|---|---|---|---|
| shell_canopy | M1.1 | 158.3×105.0×51.3 | 开口抽壳（壁 1.8 / 底 1.8 / R6）+ 4 个 φ6.5 盲孔螺柱（φ2.8 底孔，深 10） |
| shell_battery_bay | M1.2 | 100.7×60.0×27.8 | 同上，深度 60 与工程件 battery_tray 同一假设 |
| cover_arm_fl/fr/rl/rr | M2.1–M2.4 | 21×21×{60.9, 50.2, 46.7, 71.8} | 21×21 方管套，壁 1.8，竖放打印 |
| pad_left / pad_right | M5.3 / M5.4 | 28.6×9.1×3 / 35.8×9.1×3 | 倒角垫片 + 1 个 φ3.4 通孔 |

排除：M4 / M4.2 是外购云台与镜头；M5.1 / M5.2 起落架腿已由工程件（SLS/PA12）覆盖；
M2 / M5 是组级标注，不是单件。

判据（`print_report.json` → `parts[].checks`）：水密 / 流形 / 朝向 / 单壳 / 壁厚 1% 分位 ≥1.2 /
悬垂 ≤5%（贴床首层不计）/ 打印体积 220×220×250 / 首层面积 ≥100 mm² / 最小孔 ≥1.0 /
STEP 回读通过；G4 用装配误差预算代替承载校核（外观件非承力件）。
摆位按「最少支撑」定：上壳翻转 180° 让外顶面贴床、开口朝上，悬垂面积为 0。

**没有**：切片、上机打印、首件实测、翘曲 / 收缩修正、支撑与失败废料估算；
孔位是「四角等距内缩 9 mm」的设计假设。合计 172.6 g / 56.5 m 线材（PETG，估算值）。

## 外部接口（都留口子，默认空跑）

| 接口 | 配置文件 | 没配时的行为 |
|---|---|---|
| 报价查询（1688/淘宝/立创） | `work/quote_config.json`（模板 `quote_config.example.json`） | `quote_probe()` 返回 `unconfigured`，DFM 成本只用规则表量级值，标 `unquoted=true` |
| 第三方 CAD（机械 STEP） | 自动探测 `FreeCADCmd`，或 `work/cad_backend.json` 指定 `freecad_cmd` / `ocp_python` | 两者都没有时 G9 fail：不允许用名义 B-rep 顶替生产件 |
| 第三方 CAD（PCB） | 自动探测 `kicad-cli` | 无 KiCad 时该判据 `skipped`，不影响 G10；嘉立创云端 EDA 只出人工导入步骤 |

两者都**不会自动登录或下单**：需要扫码/授权的环节一律交回人来点。

## 常见失败

- **G9 fail / dims_mismatch**：`nominal.json` 与 STL 不一致 → 重跑 `export_nominal.py`，不要手改 STL。
- **G9 fail / STEP_SELFCHECK_FAIL**：回退链写出器的边闭合、法向或体积校验没过 → 看 `step_report.json` 的 `problems`，别改成跳过校验。
- **G9 fail / CAD_FILLET_EXPORT_FAIL**：`cad_fillet_report.json` 里某件 `ok=false` → 看该件 `error` / `log`（多为圆角半径大于壁厚或内腔过小）；改 `feature_spec` 的壁厚/半径，不许把圆角删掉充数。
- **G9 fail / THIRD_PARTY_CAD_CHECK_FAIL**：`cad_verify.json` 的 `checks` 指出哪条没过（导入/实体数/体积回读/圆环面/公差属性/水密/壁厚/圆角半径）；按 part 修几何后重跑，不许放宽阈值。
- **G9 fail / PRODUCTION_DRAWING_MISSING**：9 件必须有 PDF+DXF（Edge/Chrome 缺失会导致只有 SVG）→ 装浏览器或改 `drawing_build.py` 的 `find_browser()`。
- **G10 dfm.min_trace**：Gerber 里出现 < 0.1524 mm 的光圈 → 改线宽，不是改 profile。
- **G10 input.missing_layer**：七层缺一 → 检查扩展名是否被 `classify_layer` 识别。
- **G11 fail**：某条 hard 仿真判据没过 → 改设计参数（桨径、板面积、走线）而不是改阈值；EMC 只能走“措施后通过”。
- **G12 missing**：文档没生成通常意味着 `tutorial_build.py` / `docs_build.py` 抛异常 → 先看 `chain_report.logs`。
- **G8 lock fail**：`spec.v1.json` 被手改 → 从 `spec.lock` 对不上，恢复文件或重开 tag（旧 tag 不得覆盖）。

## 依赖

- 必需：Python 3.10+、标准库；`numpy`（partgate 几何体检 + 三维实体 FE + SPICE 内核）。
- 可选：`Pillow`（安装动画 GIF，缺失不影响交付判定）；**Blender**（3D 预览与独立 STL 复核，缺失记 `skipped`，不影响 G9）。
- 生产 CAD：**FreeCAD**（有则优先）或 **OpenCASCADE Python 绑定** `cadquery-ocp`（本机用 `py -3.11 -m pip install cadquery-ocp` 装的是 8.0.1）；两者都没有 → G9 fail，STEP 退回 `step_nominal/` 并写进 `open_items`。
- 外部工具：`kicad-cli`（本机 KiCad 10，PCB DRC + 机械 STEP 的 OCC 二次导入）、`FreeCAD` / 商业 CAD（本机用 OCP 顶替，第三方内核已回读）、`gmsh` / `ngspice`（本机无，仿真走解析估算）。凡未装，一律写进 `open_items`，不报“已完成”。
- 复用：`spec-infer`（schema/版本/渲染）、`pcb-output`（Gerber 门禁）、`manufacturable-part-gate`（零件门禁）。