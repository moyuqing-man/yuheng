---
name: manufacturable-part-gate
description: Gate AI-generated parts against geometry, physics, and process checks before manufacturing. Use for custom part design, DFM review, error budgets, or parts sourcing. Not for PCB work.
---

# 可制造零件门禁（manufacturable-part-gate）

把「AI 画出来的零件」变成「能下单、能检验、能装配的零件」。核心不是多画几刀，而是**七道 fail-closed 门禁**：任一门禁 fail，就不产出交付物，回到建模重生成。

AI 只负责意图、参数与约束；几何由确定性内核/网格给出，结论由公式与规则给出。禁止用自然语言断言"这个结构强度够"。

## 何时使用

- 用户要设计、修改、审查一个自制机械零件/结构件/治具，或问"这个能不能做出来"。
- 需要 DFM 检查、公差能力判断、壁厚/悬垂/最小特征核查。
- 需要误差预算、热漂移、悬臂刚度、螺栓预紧、轴承寿命这类可复算的物理校核。
- 需要选标准件、查许可、出 BOM 与验收判据。

不适用：PCB 布局与布线、纯软件、纯外观渲染（走 model3d-output）。

## 硬规则

1. **不允许跳过门禁**。`check` 返回码非 0 时，禁止声称"设计完成/可制造"。
2. **不允许编造数值**。所有物理结论必须来自 `scripts/` 的公式输出，或用户提供的实测/供应商数据；缺输入就写 `na` 并说明。
3. **warn 必须逐条给出接受理由**，写进报告，不得静默放行。
4. **标准件必须记录许可与来源**。MIT 许可的仓库不等于其中每个 STEP 都可自由再分发。
5. 单位一律 mm / N / MPa / ℃；发现包围盒异常（<0.05 mm 或 >10000 mm）先查单位，不要改判据。

## 依赖与自检

命令中的 `scripts/` 指本技能目录下的 `engine/skills/manufacturable-part-gate/scripts/`，PyPI 依赖见同目录 `requirements.txt`。

```bash
python scripts/env_check.py --out runs/<name>/env.json
```

- `blocking` 非空 → 先装依赖，不得继续。
- `degraded` 包含 `trimesh` → 只接受 STL/OBJ；包含 `scipy` → 大网格连通分量会变慢。
- 依赖矩阵、降级行为与外部二进制（FreeCADCmd / ccx / prusa-slicer）见 `references/dependencies.md`。

自测（修改脚本后必须跑）：

```bash
python scripts/selftest.py
```

16 项断言全 `ok` 才算脚本可用；任一 `FAIL` 先修脚本，不要带病交付。

## 主链

### 1. 初始化工作目录

```bash
python scripts/partgate.py init runs/<name> --process cnc_aluminum --material 6061-t6
```

生成 `spec.json`（规格卡）与 `calc.json`（物理计算）。把模型放进 `runs/<name>/models/`，改 `spec.json` 的 `model` 字段。

### 2. 写规格卡（G0）

字段清单与示例见 `assets/spec-card.example.json`。必填：`part_id`、`function`、`model`、`material`、`process`、`batch`、`accuracy.tolerance_mm`、`environment`。

```bash
python scripts/partgate.py spec runs/<name>/spec.json
```

`material` 取值见 `assets/materials.json`，`process` 取值见 `assets/process-profiles.json`。

### 3. 接口与约束（G1）

在 `interfaces` 里逐条声明 `constraints`（`Tx/Ty/Tz/Rx/Ry/Rz`）。同一自由度被两个接口约束 = 过约束，直接 fail；6 个自由度没配齐 = warn，必须说明是否为可动件。

### 4. 几何体检（G2）

```bash
python scripts/partgate.py geom runs/<name>/models/part.stl --process cnc_aluminum --samples 600
```

判据：水密、流形、朝向一致、无退化面、单壳体（或多壳体已说明）、体积为正、单位合理。壁厚用射线采样，报告 `wall_p01_mm`（1% 分位）与 `wall_p50_mm`；用 1% 分位而不是极小值，避免单条射线擦边造成的假报警。

### 5. 工艺规则（G3）

同一命令内完成，阈值来自工艺档案：最小壁厚、最小特征、最小内圆角、深径比、悬垂角、拔模角。增材工艺才判悬垂；注塑才判拔模（网格模式记为 `na`，需 B-rep 复核）。

### 6. 物理校核（G4）

```bash
python scripts/partgate.py calc runs/<name>/calc.json
```

可用类型：`thermal_drift`、`abbe_error`、`cantilever_deflection`、`cantilever_stress`、`cantilever_freq`、`rect_i`、`round_i`、`tube_i`、`bolt_preload`、`bolt_slip`、`bearing_l10`、`error_budget`、`tolerance_cpk`。

公式、适用条件与安全系数取值见 `references/physics-models.md`。`error_budget` 用 RSS 合成，必须 ≤ `accuracy.allowable_drift_um`。

### 7. 汇总与交付（G5/G6）

```bash
python scripts/partgate.py check runs/<name>/spec.json --samples 600
```

输出 `gate-report.json` 与 `gate-report.md`，含逐门禁结论、几何指标、物理计算、失败/告警清单。返回码 0 = 可交付，1 = 有 fail，2 = 输入/依赖错误。

交付五件套：STEP/STL 模型、带 GD&T 的 2D 图、BOM（含许可与库存）、`gate-report.md`、首件检验（FAI）记录。前四项由本技能产出或校验，FAI 属实物闭环。

## 门禁判据速查

| 门禁 | 判 fail 的典型条件 |
|---|---|
| G0 规格卡 | 缺字段、材料/工艺不在库、公差非正、温度区间颠倒 |
| G1 接口 | 同向双约束（过约束）；无接口定义 |
| G2 几何 | 不水密、非流形、朝向不一致、退化面、单位异常 |
| G3 工艺规则 | 1% 分位壁厚 < 最小壁厚；最短边 < 最小特征；悬垂面积 > 5% |
| G4 物理 | 误差预算 RSS 超允许值；应力超许用；Cpk < 1.0 |
| G5 能力与供应链 | Cpk < 1.0；材料超温；标准件无许可或零库存 |
| G6 可检验 | 无 CTQ、无基准；CTQ 无检验方法（warn） |

## 常见处置

- 壁厚 fail：加厚、加筋、改材料，或换工艺（SLS 替代 FDM）；不要靠提高采样数"消掉"报警。
- 悬垂 fail：改朝向或加支撑，并在报告里写明支撑面是否影响配合。
- 水密 fail：回 CAD 做布尔并集/修复，不要用网格修补掩盖装配体错误。
- Cpk fail：放宽非关键公差、改工艺，或把该特征改为可调结构。
- 模型缺失：先确认 `model` 相对 `spec.json` 的路径，再怀疑几何。

## 参考资料

- `references/gate-spec.md`：七道门禁的判据、证据与放行条件。
- `references/process-thresholds.md`：工艺阈值表与供应商能力覆盖方法。
- `references/physics-models.md`：公式、单位、适用边界、安全系数策略。
- `references/parts-sources.md`：step.parts / cq_warehouse / BOLTS 等仓库用法与许可红线。
- `references/ai-failure-modes.md`：AI 生成零件的失败黑名单与检测方式。
- `references/dependencies.md`：依赖矩阵、安装、降级行为。