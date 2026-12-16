# spec 数据契约

`spec.json` 是方案的唯一真源，`PLAN_*.md` / `CHANGE_*.md` 都是它的渲染结果。

## 顶层

| 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `schema_version` | string | 是 | 固定 `"1.0"`，与方案版本无关 |
| `spec_version` | string | 是 | 方案版本，如 `v1`、`v2` |
| `profile` | string | 否 | 使用的骨架模板名 |
| `product` | object | 是 | `name` / `goal` / `users[]` |
| `nodes` | array | 是 | 方案树，见下 |
| `acceptance` | array | 是 | 验收项池，节点按 ID 引用 |
| `conflicts` | array | 否 | 画面与文字冲突记录 |
| `gaps` | array | 否 | 未解决缺口的节点 ID |
| `meta` | object | 是 | 证据指纹、父版本、CR、冻结信息 |

## 节点

| 字段 | 类型 | 必填 | 约束 |
|---|---|---|---|
| `id` | string | 是 | `^[A-Z]{2,4}-\d{2,4}$`，全局唯一，**永不复用** |
| `parent` | string/null | 是 | 根节点为 `null` |
| `level` | int | 是 | 根为 1，必须等于父级 +1 |
| `title` | string | 是 | 同级不重名 |
| `kind` | enum | 是 | `module` `requirement` `flow` `data` `task` `acceptance` `note`，以及硬件扩展 `appearance` `structure` `electrical` `firmware` `manufacturing` `test` `delivery`，整体先行扩展 `discipline` |
| `phase` | enum | 否（新方案必填） | 整体先行顺序：`whole`（L1 整体形态 / L2 学科评估）→ `layout`（L3 总布局）→ `module`（L4）→ `part`（L5 零件）；旧 spec 不写时按层级迁移（level1=whole / level2=layout / level≥3=part） |
| `discipline` | object | 否（`kind=discipline` 必填） | 学科评估：`{category, metric, value, unit, threshold, truth_level}`；`category ∈ {aero, ergo, thermal, structural, stability, safety, regulatory, electrical, manufacturing}`；`truth_level ∈ {closed_form, numerical, measured}`；必须有指标 + 阈值 + 证据，`phase` 只能是 `whole`/`layout` |
| `intent` | string | 是 | 这个节点解决什么问题，不写实现细节 |
| `spec` | object | 否 | `inputs[]` / `outputs[]` / `steps[]` |
| `evidence` | array | 条件 | 无证据时必须 `hypothesis: true` |
| `status` | enum | 是 | `confirmed` `inferred` `gap` `removed` |
| `hypothesis` | bool | 是 | 推断件一律 `true` |
| `inference` | enum | 否 | `symmetric` `mechanism` `anatomy` `continuation` `none`，以及视图推断 `front_view` `side_view` `top_view` `occlusion` `symmetry_mirror` |
| `confidence` | number | 是 | 0–1 |
| `depends_on` | array | 否 | 节点 ID，必须存在 |
| `acceptance` | array | 条件 | 叶子节点至少 1 条 |
| `note` | string | 否 | 补充说明 |

## 证据条目

```json
{ "kind": "frame", "ref": "evidence/frames/F003.jpg", "t": "00:06.0", "note": "结算页" }
```

- `kind`：`frame` / `image` / `text` / `url`
- `ref`：相对 run 目录的路径，或 `文件#L3-L6` 形式的文字引用
- 校验时 `frame` / `image` 的文件必须真实存在

## 状态语义

| status | 含义 | 允许的 confidence |
|---|---|---|
| `confirmed` | 有证据支撑，且证据能直接对应 | 不限 |
| `inferred` | 按对称/机制/常识推出 | 不限，但建议 ≥0.5 |
| `gap` | 没依据但必须占位 | ≤0.4 |
| `removed` | 已删除，编号保留 | — |

`inferred` / `gap` 必须 `hypothesis: true`；`confirmed` 标了 `hypothesis` 会给 warning。

## 验收项

```json
{ "id": "AC-011", "node": "MOD-21", "criterion": "标题为空时提交按钮不可用", "verify": "手动" }
```

- `criterion` 必须可判定，禁止「体验流畅」这类无法验收的表述。
- `verify`：`手动` / `脚本` / `接口` / `视觉`。

## 校验规则（schema_check）

1. ID 唯一、格式合法、`parent` 存在、`level` 连续、无环。
2. 枚举值合法；`confidence` 在 0–1。
3. 无证据必须有 `hypothesis: true`（孤儿节点拦截）。
4. 叶子节点必须有 `acceptance`，且引用的验收项存在。
5. `depends_on` 必须指向存在的节点，不能自依赖。
6. profile 的 `required_product_fields` / `required_node_fields` 齐全。
7. `--run` 给出时校验证据文件存在。

## 稳定 ID 分配

- 模块：`MOD-01`、`MOD-02`；子模块用父号拼接：`MOD-11`、`MOD-12`。
- 需求：`REQ-01`；任务：`TASK-01`；数据：`DATA-01`。
- 删除后该编号不再分给任何新节点，避免 diff 把「删 A 加 B」误判成「A 被改」。
- 硬件产品（`profile: product-hardware`）沿用同一规则：一级八段 `PRD/APP/STR/ELE/FW/MFG/TST/DLV`，
  二级 `APP-11`，三级在二级后加一位 `APP-111`，仍满足 `^[A-Z]{2,4}-\d{2,4}$`。

## 硬件产品扩展（impl-spec）

spec-infer 原本面向软件（页面、接口、状态机）。`impl-spec` 在**不改 schema 主干**的前提下做三件事：

1. **枚举扩展**：`kind` 增加 `appearance / structure / electrical / firmware / manufacturing / test / delivery`，
   `inference` 增加单视角照片必需的 `front_view / side_view / top_view / occlusion / symmetry_mirror`。
2. **profile 扩展**：`profiles/product-hardware.json` 给八段骨架与必填字段，换产品不换流程。
3. **证据扩展**：一张照片只提供一个视角，未展示部位的 `status` 只能是 `inferred` 或 `gap`，
   并在 `inference` 写明是按正视 / 侧面 / 遮挡 / 镜像推出来的，禁止写成 `confirmed`。

门禁与版本链完全复用：`schema_check` → `commit_version`（同 tag 拒绝覆盖）→ `gate`（六道检查）→ `render_plan`。

## 整体先行扩展（PC-08）

- 节点新增可选字段 `phase` 与 `discipline`，`kind` 新增 `discipline`；不改旧 spec 的校验行为（旧 spec 不写也通过 schema）。
- 新方案必须按 `whole → layout → module → part` 展开：整机学科评估（`phase=whole` 的 `discipline` 节点）通过前不得冻结零件；`phase=part` 的依赖链必须经过 `whole/layout`。
- 必做学科清单由 `profiles/product-hardware.json` 的 `whole_first.required_disciplines` 按品类 domain 声明（如 `handheld`: ergo/thermal/structural；`vehicle`: aero/ergo/structural/safety）。
- G8 硬门禁由 `chain/whole_first_check.py` 执行；PLAN 文档按 whole→layout→module→part 分组渲染。