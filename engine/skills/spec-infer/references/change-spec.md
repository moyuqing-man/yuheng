# 变更闭环契约

一次变更 = 一条 CR + 一个补丁 + 一份 diff + 一份影响面 + 一次门禁。五件齐了才算改完。

## CR（变更请求）

```json
{
  "cr_id": "CR-001",
  "base": "v1",
  "source": { "kind": "feedback", "ref": "用户访谈 #12", "detail": "填到一半退出就丢了" },
  "requested": "发布商品支持草稿保存",
  "reason": "发布流程容易中断",
  "affected_estimate": ["MOD-21"],
  "priority": "P1"
}
```

- `source.kind`：`feedback` / `bug` / `frame` / `text` / `analytics`
- `source.ref` 必填：说不出从哪来的变更一律拒绝。
- `base` 必须等于 diff 的 `from`，门禁会核对。

## 补丁

```json
{
  "cr_id": "CR-001",
  "base": "v1",
  "ops": [
    { "op": "update", "id": "MOD-21", "set": { "intent": "...", "spec.steps": ["..."] } },
    { "op": "add", "node": { "id": "MOD-24", "...": "..." } },
    { "op": "remove", "id": "MOD-09" },
    { "op": "acceptance.add", "item": { "id": "AC-013", "node": "MOD-24", "criterion": "...", "verify": "手动" } },
    { "op": "acceptance.update", "id": "AC-011", "set": { "criterion": "..." } },
    { "op": "product.update", "set": { "goal": "..." } },
    { "op": "conflict.add", "item": { "id": "C002", "note": "..." } }
  ]
}
```

规则：

- `update` 的 `set` 支持点路径（`spec.steps`），只写要改的字段。
- `add` 的 ID 不能已存在（编号不复用）。
- `remove` 只把节点标 `status: removed`，不物理删除，下游 diff 才能看见历史。
- 补丁本身落盘到 `patches/<from>-<to>.patch.json`，可重放：任意版本都能由补丁链重建。

## diff

```json
{
  "from": "v1", "to": "v2",
  "summary": { "added": 1, "removed": 0, "modified": 1, "acceptance_added": 1 },
  "changed_ids": ["MOD-21", "MOD-24"],
  "nodes": {
    "added": ["MOD-24"],
    "removed": [],
    "modified": [{ "id": "MOD-21", "fields": { "intent": { "before": "...", "after": "..." } } }]
  }
}
```

按 ID 对齐，不按文本。字段级 `before/after`，便于变更方案直接引用。

## 影响面

- **直接下游**：`depends_on` 指向被改节点，或父节点被改。
- **传递下游**：沿依赖与父子关系 BFS 得到的全部后继。
- **回归验收**：落在改动集合或下游集合上的验收项，逐条列出原因。
- **uncovered**：被改但没有验收项的节点，直接算风险。

门禁会**独立重算一次**再和 `impact.json` 比对，防止用过期的影响面蒙混过关。

## 门禁清单

| 检查 | 阻断条件 |
|---|---|
| `lock_integrity` | 任一历史版本 hash 与 lock 不符 |
| `schema` | 结构校验有 error |
| `diff_lineage` | `diff.from` 无对应版本，或 `diff.to ≠ 当前 tag` |
| `impact_matches_diff` | 影响面的改动集合与 diff 不一致 |
| `impact_coverage` | 独立重算出的下游没被影响面覆盖 |
| `changed_has_acceptance` | 改动节点没有验收项 |
| `cr_traceable` | CR 缺 source / requested / base 对不上 |
| `graph_integrity` | ID 重复、父子或依赖悬空 |

任何一项失败 → 不打包，回到对应步骤返工。

## 版本谱系

- `spec.v1.json` 冻结后只读，hash 进 `spec.lock`。
- 新版本由补丁从基线推导，`meta.parents` 记录父版本。
- 同一 tag 不允许二次提交；要改就出 `v3`，不改 `v2`。