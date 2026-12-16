---
name: spec-infer
title: 推测实现方案（证据 → spec → 版本链 → 双方案交付）
description: 把视频抽帧、图片与文字描述整理成结构化、可 diff、可复用的实现方案。证据层统一编号，方案落成带稳定 ID 的 spec.json（需求/模块/流程/任务/验收树），变更走 CR → 结构化 diff → 影响面 → 补丁 → 新版本；旧版本冻结不覆盖，每次交付同时给初始方案与修改方案，并经 schema、影响面覆盖、版本锁三道门禁。
---

# 推测实现方案（spec-infer）

输入是「视频 / 图片 / 文字描述」，输出是**能一直往下改的方案**：不是一篇写完就过期的文档，而是一棵带稳定 ID 的树 + 一条只追加的版本链。

- 方案唯一真源：`spec.json`。`PLAN_*.md` / `CHANGE_*.md` 都由它渲染，禁止手改文档。
- 初始方案冻结：`spec.v1.json` 一旦提交，hash 写进 `spec.lock`，永不覆盖。
- 修改方案只增量：CR → diff → 影响面 → 补丁 → 新版本，每次都同时给「初始方案 + 本轮修改方案」。
- 全链确定性：抽帧、切句、diff、影响面、校验、渲染、打包都是脚本；AI 只负责观察、命名、拆解、写推测依据。

## 何时使用

- 用户说「按这个视频/截图做个实现方案」「拆一下这个产品怎么实现」「出改造方案/升级方案」。
- 已有方案要跟着产品迭代，需要「改了什么 + 影响哪里 + 回归哪些验收」。
- 需要同一套方法复用到多个产品（同 schema 换内容，不重写流程）。

## 质量红线（任一不满足不得交付）

1. **每个节点可追溯**：必须有 `evidence`（帧/图片/文字引用），或显式 `hypothesis: true` + `confidence`。孤儿节点直接拦。
2. **ID 永不复用**：删除只标 `status: removed`，不回收编号。
3. **能力标签齐全**：每个叶子节点至少一条验收项 `acceptance`，否则无法判断「修好了没有」。
4. **推测与查证分开**：`status: confirmed` 才能不标假设；`gap` 的 `confidence ≤ 0.4`。
5. **旧版本不可覆盖**：`spec.<tag>.json` 的 sha256 必须与 `spec.lock` 一致，被改动即门禁失败。
6. **影响面必须覆盖**：`diff` 里每个改动节点，其全部下游依赖必须出现在 `impact.json`，漏一个即拦。
7. **变更必须有来源**：每条 CR 必带 `source`（用户反馈 / 截图 / 帧号 / 缺陷单），禁止「用户说要改」。
8. **文档不许手改**：改方案只能改 spec 或提 CR，重新渲染文档。

## 整体先行（PC-08，不可跳过）

方案树必须按 **L1 整体形态 → L2 学科评估 → L3 总布局 → L4 模块 → L5 零件 → L6 工艺** 的顺序展开，没有整机评估不得直接给零件：

- 每个节点可带 `phase`：`whole`（L1 整体形态 / L2 学科评估）/ `layout`（L3 总布局）/ `module`（L4）/ `part`（L5 零件）；旧 spec 不写 `phase` 时按层级迁移（level1=whole、level2=layout、level≥3=part），但新方案必须显式写。
- 学科评估写成 `kind: "discipline"` 节点（或节点带 `discipline` 对象）：
  `discipline: { category, metric, value, unit, threshold, truth_level }`，`category ∈ {aero, ergo, thermal, structural, stability, safety, regulatory, electrical, manufacturing}`，`truth_level ∈ {closed_form, numerical, measured}`；必须同时有**指标 + 阈值 + 证据**，缺任一项 G8 直接 fail。
- 必做学科按品类 domain 查 `profiles/product-hardware.json` 的 `whole_first.required_disciplines`（如 `handheld`: ergo/thermal/structural；`vehicle`: aero/ergo/structural/safety；`bracket`: structural/stability/safety）。
- 每个 `phase: "part"` 节点的依赖链（`parent` + `depends_on`）必须经过 `whole`/`layout`；不允许 layout 依赖 part 的倒序。
- 门禁脚本：`chain/whole_first_check.py --spec <spec.json> --domain <domain>`；PLAN 文档按 whole→layout→module→part 分组输出。

## 目录约定

```
<project>/
  runs/<name>/                # 单次分析的工作区
    env.json
    evidence/evidence.json
    evidence/frames/F001.jpg
    spec.draft.json           # AI 填充中的草稿
    schema_check.json
  spec/                       # 版本库（项目级，跨 run 复用）
    spec.v1.json              # 冻结基线（只读）
    spec.head.json            # 当前版本
    spec.lock                 # 各版本 sha256
    changes/CR-001.json
    diffs/v1-v2.json
    impact/v1-v2.json
    patches/v1-v2.patch.json
    history/                  # 补丁链，可回放到任意版本
  docs/
    PLAN_v1.md  CHANGE_CR-001.md  PLAN_v2.md
  output/<name>/              # 交付包
```

## 主链（9 步，顺序不可跳）

### 1. 环境自检 `scripts/env_check.py`

```bash
python scripts/env_check.py --out runs/<name>/env.json
```

- 记录 Python 版本、Pillow / numpy / ffmpeg / imageio-ffmpeg / cv2 的可用性。
- 视频输入**至少需要一个解码后端**（ffmpeg 或 imageio-ffmpeg 或 cv2）；三者都没有时 `blocking: true`，先装或改用图片输入。
- 图片与纯文字输入**零额外依赖**即可跑完全链。

### 2. 证据采集 `scripts/extract_evidence.py`

```bash
python scripts/extract_evidence.py --input <video|image|dir> --text <描述.md> --out runs/<name>/evidence --max-frames 12
```

- 视频：等间隔抽帧（默认 2 秒/帧）或场景切分（`--mode scene`），帧编号 `F001…`，算 sha256 + 感知哈希，近似重复（汉明距离 ≤ 4）只留一张。
- 图片：直接归档为首帧，不做放大。
- 文字：按空行/标题/列表切块，每块带 `ref`（`描述.md#L3-L6`），编号 `T001…`。
- 产物：`evidence.json`（`frames[]`、`clips[]`，`observations[]` 留给 AI 填）、`frames/`。

证据只是「原料」，**不做解释**。解释属于第 3 步。

### 3. 方案脚手架与填充 `scripts/build_spec.py`

```bash
python scripts/build_spec.py --evidence runs/<name>/evidence/evidence.json --profile web-app \
  --name "<产品名>" --goal "<一句话目标>" --out runs/<name>/spec.draft.json
```

脚本只产出**空骨架**：按 profile 铺一级模块、把文字块变成需求候选（`REQ-*`，`status: inferred`），全部标 `hypothesis: true`。语义必须由 AI 填：

- 把每帧/每段文字对到节点上，填 `evidence`；
- 缺失的部位按对称/机制/常识补出并标 `inference` 依据；
- 冲突（画面与文字不一致）写进 `conflicts[]`，不许静默取舍；
- 叶子节点补 `acceptance`；
- 没依据的写 `status: gap` + `confidence ≤ 0.4`。

### 4. schema 校验 `scripts/schema_check.py`

```bash
python scripts/schema_check.py --spec runs/<name>/spec.draft.json --run runs/<name> --profile web-app --out runs/<name>/schema_check.json
```

查：ID 唯一且符合 `^[A-Z]{2,4}-\d{2,4}$`、`parent` 存在且层级连续、无环、枚举合法、证据文件真实存在、叶子有验收、`inferred/gap` 的假设标记与置信度一致、profile 必填字段齐全。

`pass: false` 时必须回第 3 步改，不许进版本库。

### 5. 冻结基线 `scripts/commit_version.py`

```bash
python scripts/commit_version.py --spec runs/<name>/spec.draft.json --repo spec --tag v1
```

- 写 `spec/spec.v1.json`、更新 `spec.head.json`、追加 `spec.lock`（sha256 + 时间 + CR）。
- 同 tag 已存在直接拒绝——**不覆盖**是硬约束。

### 6. 渲染初始方案 `scripts/render_plan.py`

```bash
python scripts/render_plan.py --spec spec/spec.v1.json --out docs/PLAN_v1.md
```

渲染：产品定义、模块树、逐节点（意图 / 状态 / 置信度 / 证据 / 依赖 / 验收）、验收清单、冲突与缺口、版本谱系。`PLAN_v1.md` 是冻结产物，后续任何改版只重新渲染，不改这一份。

### 7. 变更回合 `scripts/spec_diff.py` → `impact_analyze.py` → `apply_patch.py`

```bash
# ① 人/AI 写变更请求
#    spec/changes/CR-001.json  {cr_id, base, source, requested, affected_estimate}
# ② AI 写补丁（只含被改节点）
python scripts/apply_patch.py --base spec/spec.v1.json --patch spec/patches/v1-v2.patch.json \
  --repo spec --tag v2 --cr CR-001
# ③ 对冻结后的新版本算 diff 与影响面
python scripts/spec_diff.py --base spec/spec.v1.json --head spec/spec.v2.json \
  --out spec/diffs/v1-v2.json
python scripts/impact_analyze.py --spec spec/spec.v1.json --head spec/spec.v2.json \
  --diff spec/diffs/v1-v2.json --out spec/impact/v1-v2.json
```

- **补丁是唯一编辑入口**：不直接改 `spec.v2.json`，否则 diff 与历史链对不上。
- **diff 是结构化的**：按 ID 对齐，给 `added / removed / modified`，`modified` 精确到字段级 `before → after`，不做文本比对。
- **影响面**：正向依赖 + 父子传播，算直接 / 传递 / 受影响验收项。
- 补丁落盘到 `patches/` 与 `history/`，可重放：任意版本都能由补丁链重建。

补丁应用时会自动跑一次 schema；不通过直接拒绝冻结，不会产生坏版本。

### 8. 门禁 `scripts/gate.py`

```bash
python scripts/gate.py --repo spec --tag v2 --diff spec/diffs/v1-v2.json \
  --impact spec/impact/v1-v2.json --cr spec/changes/CR-001.json --out spec/gate.v2.json
```

六道检查全过才放行：

| 检查 | 失败含义 |
|---|---|
| schema pass | 方案结构坏了 |
| 版本锁一致 | 历史被改过 |
| 影响面覆盖下游 | 有人漏评了连带改动 |
| 改动节点均有验收 | 改完无法验证 |
| CR 有 source | 变更来路不明 |
| 无孤儿 / 无悬空依赖 | 树断了 |

### 9. 双方案交付 `scripts/render_plan.py` → `scripts/package_output.py`

```bash
python scripts/render_plan.py --spec spec/spec.v2.json --change spec/changes/CR-001.json \
  --diff spec/diffs/v1-v2.json --impact spec/impact/v1-v2.json --out docs/CHANGE_CR-001.md
python scripts/render_plan.py --spec spec/spec.v2.json --out docs/PLAN_v2.md
python scripts/package_output.py --repo spec --docs docs --runs runs/<name> --out output/<name> --gate spec/gate.v2.json
```

交付包里**同时**有：冻结的 `PLAN_v1.md`、本轮 `CHANGE_CR-001.md`、当前 `PLAN_v2.md`、全部 spec 版本与补丁链、证据、校验报告。`gate.pass != true` 拒绝打包。

## spec 节点契约

```json
{
  "id": "MOD-03",
  "parent": "MOD-00",
  "level": 2,
  "title": "订单结算",
  "kind": "module",
  "intent": "支持三种支付方式完成结算",
  "spec": { "inputs": [], "outputs": [], "steps": [] },
  "evidence": [{ "kind": "frame", "ref": "evidence/frames/F003.jpg", "t": "00:06.0", "note": "结算页" }],
  "status": "inferred",
  "hypothesis": true,
  "inference": "mechanism",
  "confidence": 0.72,
  "depends_on": ["MOD-02"],
  "acceptance": ["AC-031"]
}
```

- `kind`：`module` / `requirement` / `flow` / `data` / `task` / `acceptance` / `note`
- `status`：`confirmed` / `inferred` / `gap` / `removed`
- `inference`：`symmetric` / `mechanism` / `anatomy` / `continuation` / `none`
- 字段细则见 `references/spec-schema.md`。

## 复用三件套

| 机制 | 位置 | 作用 |
|---|---|---|
| Profile | `profiles/*.json` | 预置层级骨架、必填字段、标准验收清单，换产品不换流程 |
| Pattern | `patterns/*.json` | 带 `tags` 与适用条件的方案片段，检索复用，不让模型每次重想 |
| 指纹缓存 | `evidence.frames[].phash` | 同帧不重复推理，跨 run 直接命中 |

细则见 `references/reuse-spec.md`。

## 依赖

- 必需：Python 3.10+，仅标准库即可跑图片/文字全链。
- 可选：`Pillow`（感知哈希、近似去重）、`numpy`（无则退化）、`ffmpeg` 或 `imageio-ffmpeg` 或 `opencv-python`（任一即可解视频）。
- 缺可选依赖不算失败：`env_check` 标 `degraded` 并给出可用路径；只有「视频输入且零解码后端」才 `blocking`。

## 交付纪律

- 工作产物只进 `runs/`，版本只进 `spec/`，交付只进 `output/`。
- 阈值与结论写进报告，不口述「已通过」。
- 推测永远与查证分开标注；`gap` 不允许伪装成结论。
- 文档由 spec 渲染，任何手改都会在下一次渲染时被覆盖。