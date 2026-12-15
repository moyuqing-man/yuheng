# 七道门禁规格

门禁是**判定问题**，不是评分问题。每道门禁只有 `pass / warn / fail / na` 四态，`fail` 即阻断交付。

## G0 规格卡

目的：把"想要什么"固化成可计算字段，避免边做边改。

必填：`part_id`、`function`、`model`、`material`、`process`、`batch`、`accuracy.tolerance_mm`、`environment`。
建议填：`loads`、`interfaces`、`ctq`、`datums`、`parts`、`safety_factor_min`、`error_budget`、`cost_ceiling_cny`。

放行条件：字段齐全且可解析；材料在 `assets/materials.json`，工艺在 `assets/process-profiles.json`。
证据：`spec` 子命令输出 + `gate-report.json` 的 G0 节点。

## G1 接口与约束

目的：让装配关系变成自由度计数，而不是"看起来装得上"。

规则：每个 `interface` 给一组 `constraints`，取值 `Tx/Ty/Tz/Rx/Ry/Rz`。
- 同一自由度被两个接口约束 → `fail`（过约束，装配应力不可控）。
- 6 个自由度缺项 → `warn`（确认是否为可动件/柔性件）。
- 没有任何接口 → `fail`。

证据：`dof_count` 那条 finding 会写明已约束的自由度集合。

## G2 几何有效性

| 检查 | fail 条件 | 为什么致命 |
|---|---|---|
| watertight | 任一无向边使用次数 ≠ 2 | 无法定义内外，切片与体积都不可信 |
| manifold | 任一无向边 > 2 次 | 非流形几何多数 CAM/切片器直接拒绝 |
| orientation | 任一有向边重复 | 法向反了，壁厚射线会穿错方向 |
| degenerate | 面积 < 1e-12 的面 > 0 | 布尔与网格修复的常见源头 |
| duplicate | 重复面 > 0（warn） | 双面重叠导致切片双层 |
| shells | > 1（warn） | 可能是装配体，也可能漏合并 |
| unit | 包围盒 < 0.05 mm 或 > 10000 mm | 单位错（inch/mm）会毁掉整条链 |
| volume | ≤ 0 | 实体未闭合或法向整体反转 |

## G3 工艺规则

由工艺档案驱动，阈值见 `references/process-thresholds.md`。

- 壁厚：用 `wall_p01_mm`（1% 分位）判定，不用最小值。最小值常被单条擦边射线污染。
- 最小特征：`min_edge_mm` 低于工艺下限 → fail。这是快速代理，不替代内圆角/刀径检查。
- 悬垂：只对 `self_support=false` 的工艺判定；> 5% 面积 fail，1%–5% warn。
- 拔模/内圆角/深径比：网格模式给 `na`，必须在 B-rep（FreeCAD/OCCT）上复核后再签放行。

## G4 物理校核

所有结论必须来自可复算公式，输入写在 `calc.json`。

- 误差预算：RSS ≤ `allowance_um` 才 pass；同时输出 worst case 供人工判断。
- 静强度：`cantilever_stress` 的应力 ≤ `Sy / safety_factor_min`。
- 公差能力：`tolerance_cpk` ≥ 1.33 为 pass，1.0–1.33 为 warn，< 1.0 为 fail。
- 模态：输出一阶频率，人工确认与激励频率错开 ±20% 以上；脚本不替你做这个判断。
- 未提供任何计算 → G4 记 `warn`，不得声称"结构已验证"。

## G5 工艺能力与供应链

- 材料 × 工艺组合必须在工艺档案的 `materials` 列表内。
- 最高环境温度不得超过材料 `max_temp_C`。
- 标准件必须记录 `license` 与 `source`；`stock <= 0` 直接 fail。
- 成本只做上限提示，不替代报价；没有报价数据时写 `na`。

## G6 可检验性

- 无 `ctq` → fail（没有验收对象）。
- 无 `datums` → fail（图纸无法建立基准）。
- CTQ 缺 `inspection` → warn（必须补检验方法：CMM / 卡尺 / 塞规 / 扫描比对）。

## 放行与回归

- 全部门禁 `pass` → `PASS`，可交付。
- 存在 `warn` 且逐条写明接受理由 → `PASS_WITH_WARN`，可交付但需签字。
- 任一 `fail` → `FAIL`，`deliverable=false`，返回码 1。

回归要求：修改材料、工艺或关键尺寸后必须重跑 `check`，不允许沿用旧报告。