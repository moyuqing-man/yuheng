# 复用机制

复用的前提是「骨架不变、内容可换」。三件套各管一层：

## 1. Profile：骨架复用

`profiles/<name>.json`：

```json
{
  "profile": "web-app",
  "required_product_fields": ["name", "goal", "users"],
  "required_node_fields": ["id", "parent", "level", "title", "kind", "intent", "status", "confidence"],
  "modules": [
    { "id": "MOD-01", "title": "入口与鉴权", "intent": "...",
      "children": [{ "id": "MOD-11", "title": "登录方式", "intent": "..." }] }
  ],
  "acceptance_templates": ["主路径可在三分钟内完成"]
}
```

- `build_spec` 用 profile 铺骨架，节点都标 `gap`，语义留给人/AI 填。
- 换产品只换 profile 与证据，脚本与主链不动。
- 同一 profile 的项目，ID 含义一致，跨项目对照方案时不用重新认树。

新建 profile 的最小要求：一级模块 3–6 个、每个 2–3 个子项、必填字段与验收模板。

## 2. Pattern：内容复用

`patterns/<name>.json`：

```json
{
  "id": "PAT-007",
  "tags": ["登录", "小程序", "无密码"],
  "applies_when": ["只有一种身份来源", "无历史账号体系"],
  "not_applies_when": ["需要多角色权限"],
  "nodes": [
    { "title": "登录方式", "intent": "仅微信一键登录", "kind": "flow",
      "spec": { "steps": ["wx.login", "换取 openid", "建立会话"] },
      "acceptance": ["拒绝授权时给出可重试提示"] }
  ],
  "source_runs": ["runs/demo"]
}
```

- 检索靠 `tags` + `applies_when`，命中后**改字段再落地**，不整段照搬。
- `not_applies_when` 和 `applies_when` 同等重要：只写适用条件的 pattern 会在错误场景被误用。
- 一条 pattern 落地后必须留 `source_runs`，便于回溯它从哪个项目长出来。

## 3. 指纹缓存：推理复用

- 帧的 `phash` 作为 key，命中则跳过重复观察。
- `evidence.json` 的 `sha256` 写进 `meta.evidence_sha256`，同一份证据换版本时不重复分析。
- 缓存只缓存「观察结论」，不缓存「方案节点」——方案必须随 CR 演进。

## 复用纪律

1. 复用的是结构与话术，不是结论：置信度、证据、验收必须按新证据重算。
2. 跨项目复用前先跑 `schema_check`，profile 不同会直接暴露字段缺口。
3. pattern 库按「反例」维护：每次误用都补一条 `not_applies_when`。

## 接入新项目的成本

| 步骤 | 复用后 |
|---|---|
| 定骨架 | 选 profile，0 成本 |
| 抽证据 | 同一条命令 |
| 填语义 | 检索 pattern 起手，再按证据改 |
| 出方案 | `render_plan` 直接出 |
| 后续迭代 | 走 CR → diff → gate，与首个项目完全一致 |