---
name: pcb-output
title: PCB 输出（设计→制造包：收料 · 元件审计 · DFM 门禁 · 追溯打包）
description: 把 PCB 设计资产变成"敢下单"的制造包：收料清单与哈希 → 元件四向一致性（符号/封装/3D/料号）→ Gerber/钻孔几何复核 → DFM 规则判定 → 渲染审图 → 门禁汇总（硬门禁 + 带期限豁免）→ 打包含 manifest 与 sha256。核心只用 Python 标准库；有 kicad-cli/KiKit 时走工程导出，没有时用内置 Gerber/Excellon 解析器接管。所有结论落 JSON，门禁不通过拒绝打包。
---

# PCB 输出（pcb-output）

本技能把"板子画完了"变成"板子可以下单了"：**每一步都有产物契约，每一道门禁都能被机器复现**。
它不教你怎么画板，它负责在出包前把会花钱的错误拦住。

## 何时使用

- 用户说"帮我检查这块板能不能打样""出制造包""做个 PCB 流水线/门禁""审一下 Gerber"。
- 已有 Gerber/钻孔包，或已有 KiCad 工程（需要本机 `kicad-cli`）。
- 需要把设计、元件库、DFM 规则、交付清单固化成可重复执行的流程（含 CI）。
- 需要一份"自动化流水线设计稿"：用 `references/pipeline-spec.md` 的八章骨架落地。

## 质量红线

任何一条不满足，不得声称"可以下单"：

1. **`gates.json.pass` 只能由脚本产出**，不许手改 JSON 让流程通过；要过就改设计/改规则/走豁免。
2. **每个结论都有报告与阈值**，不口述"我检查过了"；报告缺失按失败处理。
3. **不能自动判定的项必须写明**：阻焊桥实际宽度、孔环、阻抗、电气正确性、装配干涉。禁止用"应该没问题"掩盖。
4. **元件必须有料号**，且符号引脚数 = 封装焊盘数 = `parts.json` 声明值。
5. **豁免必须可审计**：理由 + 审批人 + 过期日，随包交付；过期自动失效。
6. **单位必须统一、板框必须有效**；任一不满足直接阻断。
7. **解析器不支持的结构**（光圈宏、复杂圆弧）必须出现在 `warnings` 与交接说明里。
8. **交付包必须含 `manifest.json`**（文件 sha256 + 规则 sha256 + 工具版本），否则无法对账。

## 依赖与回退（三级）

| 能力 | 默认（零依赖） | 可选增强 | 缺失后果 |
|---|---|---|---|
| Gerber 解析 | 内置 RS-274X 子集 | gerbonara / pygerber（未接入） | 无 |
| 钻孔解析 | 内置 Excellon | 同上 | 无 |
| 渲染审图 | 内置 SVG | Pillow → 额外 PNG | 只有 SVG |
| 规则文件 | JSON | pyyaml → YAML | 用 JSON |
| 工程导出 | 需要 Gerber 包 | `kicad-cli`（Gerber/钻孔/DRC/网表） | 工程模式不可用 |
| 拼板 | 人工/外部工具 | `kikit` | 本技能不拼板 |

**验收前置**：`python scripts/pipeline.py selftest` 必须输出 `SELFTEST PASS`。
它会现场造一块 100×80 mm 两层板跑完整链，再分别制造"0.1 mm 细线"和"缺钻孔"两个反例。

## 架构

```
scripts/
  pipeline.py            整链编排 + selftest（造板→跑链→反例验证）
  env_check.py           环境/后端探测，决定 project 还是 gerber 模式
  intake.py              收料：层归类、缺层/重名/层数、输入哈希
  lib_audit.py           元件四向一致性 + 可采购性
  gerber_check.py        Gerber 几何：单位、包围盒、最小特征、板框、钻孔
  dfm_check.py           规则判定：线宽/孔径/板尺寸/孔数/铜边距/表面处理
  render_preview.py      重画一遍：SVG/PNG 审图
  gate.py                门禁汇总 + 豁免生效/过期
  package.py             打包 + manifest（sha256、规则哈希、工具版本）
  pcb_common.py          解析器与公共 IO
references/
  design-rules.md        设计规则与 DFM 基线（可查/不可查清单）
  pipeline-spec.md       流水线设计稿八章骨架、门禁定义、失败策略、度量
  report-schema.md       各 JSON 报告的字段与判定口径
  license-ledger.md      开源工具/元件许可证台账与法务三条
templates/
  profile.example.json   板厂能力基线
  parts.example.json     料号 + 符号/封装/3D
  waivers.example.json   豁免记录
  github-actions-pcb.yml CI 接线示例
```

## 主链（9 步，顺序不可跳）

### 0. 自测

```bash
python scripts/pipeline.py selftest
```

输出末行必须是 `SELFTEST PASS`；出现 `FAIL` 先修环境/代码，不要继续跑真实板子。

### 1. 环境

```bash
python scripts/env_check.py --out runs/<name>/env.json
```

- `mode=project`：有 `kicad-cli`，可先从工程导出；`mode=gerber`：直接吃制造包。
- `blocking` 只在 `--require-kicad` 时为真；缺 KiCad 不阻断。

### 2. 收料

```bash
python scripts/intake.py --input <工程或Gerber目录> --profile fab/profile.json --out runs/<name>/intake.json
```

判据：必需层齐全、同层唯一、铜层文件数 = `profile.layers`、无无法归类的制造文件。
`hashes` 记录这一版到底用了哪些文件。

### 3. 元件

```bash
python scripts/lib_audit.py --parts lib/parts.json --out runs/<name>/lib_audit.json
```

- 解析 `.kicad_sym` 的引脚数与 `.kicad_mod` 的焊盘数，与 `pins` 三方对齐。
- 检查封装/符号/3D 文件是否存在、库存是否 ≥ MOQ、是否 EOL。
- 没有 `parts.json` 时本步可跳过（`profile.allow_missing_lib_audit=true`），但交接说明必须写明"未做元件审计"。

### 4. 几何

```bash
python scripts/gerber_check.py --input <Gerber目录> --out runs/<name>/gerber_check.json
```

判据：单位一致、板框包围盒有效、铜不越出板框（包围盒粗判）、钻孔非空、各层可解析。
`limit` 字段会列出本步骤**不覆盖**的项。

### 5. DFM

```bash
python scripts/dfm_check.py --gerber runs/<name>/gerber_check.json --profile fab/profile.json --out runs/<name>/dfm.json
```

规则全部来自 profile：`min_trace_mm`、`min_hole_mm`、`max_board_mm`、`max_holes`、
`edge_clearance_mm`、`surface_finish`、`impedance`。
**最小特征按实际使用的光圈计算**，只定义未使用的不计入。

### 6. 审图

```bash
python scripts/render_preview.py --input <Gerber目录> --out runs/<name>/render
```

产出 `composite.svg`、逐层 `layer_*.svg`，有 Pillow 时加 `composite.png`。
渲染成功只说明文件自洽；极性、丝印、连接器方向仍需人眼确认并签字。

### 7. 门禁

```bash
python scripts/gate.py --run-dir runs/<name> --profile fab/profile.json \
  --waivers fab/waivers.json --out runs/<name>/gates.json
```

- G1 收料 / G2 元件 / G3 几何 / G4 DFM 为硬门禁；G5 审图、G6 采购为软门禁。
- 硬违规命中豁免 ID 时才会放行，并在 `waived` 中留档；过期豁免列在 `expired_waivers`。
- `pass=false` 时输出 `blocked_by`，按 ID 回到对应步骤返工。

### 8. 打包与追溯

```bash
python scripts/package.py --run-dir runs/<name> --profile fab/profile.json \
  --out output/<name>/fab-package.zip
```

- 校验 `gates.json.pass` 与交付清单（`profile.delivery`），缺项拒绝打包。
- `manifest.json`：每个文件的 sha256、规则文件 sha256、`env.json` 里的工具版本。
- 下单后把订单号/批次/ECN 补进 `order.json`，与 manifest 一起归档。

## 一键整链

```bash
python scripts/pipeline.py \
  --input board/gerber --profile fab/profile.json --parts lib/parts.json \
  --waivers fab/waivers.json --run-dir runs/<name> --zip output/<name>/fab-package.zip
```

- 默认遇硬失败即停；`--keep-going` 会跑完并汇总所有问题（适合首轮摸底）。
- `--skip-render` 只在无图形环境时使用，且交接说明要标注"未审图"。
- 每次运行都会写 `pipeline_report.json`（含每步命令、退出码、stdout 末尾），便于复现。

## 工程模式（有 KiCad）

```bash
kicad-cli pcb export gerbers -o build/gerber board.kicad_pcb
kicad-cli pcb export drill   -o build/gerber board.kicad_pcb
kicad-cli pcb drc --format json -o build/drc.json board.kicad_pcb
```

导出后把 `build/gerber` 交给本技能；`drc.json` 的错误数由 CI 单独卡（本技能不重复实现 DRC）。
工程与 Gerber 必须来自同一次提交，`intake.json.hashes` 是唯一凭证。

## 返工与豁免

1. 看 `gates.json.blocked_by` 定位门禁，再看对应报告的 `violations[].hint`。
2. 改设计/改规则后**重跑该阶段及其下游**，不要只改报告。
3. 确实无法改的（工艺极限、已确认的特殊结构），写 `waivers.json`：
   `id` + `reason` + `approver` + `expires`，然后重跑 `gate.py`。
4. 豁免不是免死金牌：同一条规则连续两版都豁免，说明设计或规则该改了。

## 交付纪律

- 中间产物一律 `runs/<name>/`，交付包 `output/<name>/`；不要把报告散落在根目录。
- 数字与阈值写进报告，不口述"已通过"。
- `pass` 与 `severity` 不允许人工改写；要改就改输入、规则或豁免。
- 未覆盖的检查项（阻焊桥、孔环、阻抗、电气、装配干涉）必须在交接说明里逐条列出。