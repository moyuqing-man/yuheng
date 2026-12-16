# 报告字段与判定口径

所有阶段一律输出 UTF-8 JSON，字段名固定；下游只读这些字段，不解析 stdout。
`stage` 标识阶段，`pass` 是该阶段的最终判定，`violations` 是明细。

## 通用结构

```json
{
  "stage": "dfm",
  "pass": false,
  "counts": {"hard": 1, "soft": 2},
  "violations": [
    {
      "id": "dfm.min_trace",
      "layer": "top",
      "actual": "0.1mm",
      "required": ">= 0.1524mm",
      "hint": "放宽线宽或换更高档工艺",
      "severity": "hard"
    }
  ]
}
```

- `severity=hard`：阻断打包；`soft`：记录并放行，但必须出现在交接说明里。
- `id` 是稳定标识，用于豁免、趋势统计、告警规则；**不要**用自然语言当 ID。

## 各阶段专有字段

| 文件 | 专有字段 | 用途 |
|---|---|---|
| `env.json` | `mode`、`backend`、`features`、`blocking` | 决定走工程模式还是 Gerber 模式 |
| `intake.json` | `layers`、`aux`、`hashes`、`mode` | 这次到底用了哪一版文件 |
| `lib_audit.json` | `checked[]`（含 `symbol_pins`/`footprint_pads`） | 四向一致性明细 |
| `gerber_check.json` | `layers[layer].bbox_mm`、`min_feature_mm`、`board_mm`、`units` | 几何事实 |
| `dfm.json` | `rules_applied[]`、`waivable[]` | 规则可追溯 |
| `render/render.json` | `artifacts[]`、`bounds_mm` | 审图产物路径 |
| `gates.json` | `gates[]`、`blocked_by[]`、`waived[]`、`expired_waivers[]` | 出包判决书 |
| `manifest.json` | `files[].sha256`、`profile.sha256`、`toolchain` | 可复现与对账 |
| `pipeline_report.json` | `steps[]`、`failed[]` | 编排层排障 |

## 判定口径（必须一致）

1. **最小特征** = 实际被使用的最小光圈尺寸；仅定义未使用的光圈不计入。
2. **板尺寸** 取板框层的包围盒；光圈自身宽度会让结果略大于标称尺寸，属正常。
3. **铜到板边** 用包围盒粗判，比真实间距略严；出现告警时先看渲染图再决定。
4. **单位混用** 任一层的 `%MO%` 与其他层不同即判硬违规。
5. **报告缺失**：`gate.py` 对必需报告缺失判 `fail`；`allow_missing_lib_audit=true` 时元件审计可跳过。

## 不要做的事

- 不要手改 `pass` 字段让流程通过；要改就改规则或走豁免。
- 不要把 `warnings` 当装饰：内置解析器不支持的语法（光圈宏、圆弧）必须体现在交接说明里。
- 不要在报告里写"应该没问题"这类自我肯定；无法判定就写 `unknown` 并给 `hint`。