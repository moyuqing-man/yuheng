# 查证规范

## 1. 何时必须查证

- 结构是否存在、名称是否准确、功能是否成立。
- 生命体：解剖结构层级、器官归属、常见形态差异、色彩常识（如虹膜色系、唇色范围）。
- 建模拆件惯例：同类部位通常拆成哪些几何基元。

## 2. 数据格式

```json
{
  "queries": [
    {"query": "SplashDrone 3+ 投放机构", "tool": "WebSearch", "result_count": 8,
     "urls": ["https://..."]}
  ],
  "claims": [
    {"id": "C1", "claim": "该机型有鱼饵投放机构", "status": "verified",
     "sources": ["https://..."], "note": "官方规格页"},
    {"id": "C2", "claim": "机臂为前后两段折叠", "status": "no_data",
     "sources": [], "note": "没有可靠资料，保留为推测"}
  ],
  "modifications": [
    {"target": "annotations.json#M6", "change": "新增投放机构模块", "reason": "官方规格确认"}
  ],
  "self_affirmation": false
}
```

`status` 取值：

- `verified`：至少 1 个可访问来源支持。
- `refuted`：来源与自己的标注矛盾，必须改线稿/标注并写入 `modifications`。
- `no_data`：查不到可靠资料，必须写明 `note`，不得伪装成已验证。

## 3. 硬性校验（`check_verification.py`）

1. `queries` ≥ 2，且至少 1 条来自 WebSearch/WebFetch。
2. 每个 `claim` 必须有 `status`；`verified` / `refuted` 必须有非空 `sources`。
3. 存在 `refuted` 时，`modifications` 不能为空。
4. 禁止出现"我觉得没问题 / 应该没问题 / 无需查证 / 一眼正确"等自我肯定表述；出现即失败。
5. `self_affirmation` 必须为 `false`。

失败时输出 `fail_reasons`，并按建议重新查证，不得绕过。

## 4. 记录纪律

- 查询词、来源 URL、结论、修改四处齐全，缺一不可。
- 查证结论与推测分开写：`hypothesis.md` 只放未验证假设。