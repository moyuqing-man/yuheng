# Agent Team 编排 · 执行文档 v2（增量修订）

> 继承关系：本文件**只覆盖**所声明章节，其余一律沿用 `PLAN_v1.md`。
> 冲突判定：同章节以版本号高者为准；未在本文件出现的条款继续有效。
> 本文件同样冻结，后续变更另开 `PLAN_v3.md`。

- 版本：v2.0
- 冻结日期：2026-12-15
- 修订方式：增量（非全量重写）
- 覆盖章节：v1 §13.1 的 `thread_context` 档（群消息前文关联）

## 差异表（相对 v1）

| 变更项 | v1 | v2 | 原因 | 影响文件 |
|---|---|---|---|---|
| 群消息 `thread_context` 档 | 一句话描述：检索最近 200 条 + 共享池 + 未决决定，相关则升 p1 | 完整规格：流水线、召回六路、实体抽取、打分公式、硬规则、上下文包格式、防抖、隔离、降级、回放 | 该逻辑是团队「不打扰但不错过」的核心，口头描述无法实现也无法验收 | 新增 `team/thread.rs`；`config/team.json` 增 `thread` 段；新增 `thread_links` 表；新增 `thread.context` 工具与两条 GET |
| 私聊隔离 | v1 只规定读取过滤 | 明确：上下文关联**绝不检索** `dm/` 与信箱内容 | 否则私聊内容会经「关联包」泄露给全群，绕过 v1 §7.2 可见性矩阵 | `team/thread.rs` 召回白名单 |
| 修订方式 | v1 §23 隐含「v2 为全量文档」 | 改为增量覆盖 | 避免重复搬运，降低版本间漂移 | 本文件头部 |

---

## 1. 目标

群消息进来后，默认**不打扰你**，但也不能把有价值的信息漏掉。本模块负责：

1. 判断这条消息在「说哪件事」——把它挂到已有的话题线、共享池条目、未决决定、活跃目标或历史信封上。
2. 只输出**引用清单 + 一句摘要**，不复制原文，不堆全文。
3. 用**确定性规则**给出升级结论（归档 / 附注 / 升级），模型只参与可选的一句话摘要。
4. 全过程可回放：同样输入必须得到同样输出。

设计取舍：关联判定不交给模型，避免同一条消息两次跑出两个结论，也便于验收。

---

## 2. 输入与输出

### 2.1 输入

```json
{
  "chat_id": "feishu:oc_xxx",
  "chat_name": "3D打印交流群",
  "msg": {
    "msg_id": "om_yyy",
    "at": "2026-12-15T10:15:00+08:00",
    "sender": { "name": "张三", "external_id": "ou_zzz" },
    "text": "你们那个四旋翼的机臂是用 3mm 还是 4mm 碳板？",
    "reply_to": "om_xxx",
    "links": [],
    "attachments": []
  },
  "goal_context": ["goal_001"]
}
```

### 2.2 输出（`context.json`，随信封一起落盘）

```json
{
  "v": 1,
  "msg_id": "om_yyy",
  "chat_id": "feishu:oc_xxx",
  "thread_id": "th_20261215_101500",
  "entities": [
    { "type": "sku", "value": "atlas4" },
    { "type": "part", "value": "机臂" },
    { "type": "number", "value": "3mm|4mm" }
  ],
  "refs": [
    { "type": "decision", "id": "dec_20261210_003", "why": "实体重合", "score": 0.58, "quote": "机臂壁厚选 3mm 还是 4mm 待定" }
  ],
  "top_score": 0.58,
  "decision": "escalate",
  "await_decision": "dec_20261210_003",
  "degraded": false,
  "partial": false,
  "computed_at": "2026-12-15T10:15:02+08:00"
}
```

约束：`refs ≤ 6` 条；每条 `quote ≤ 60 字`；整个包 ≤ 1200 字；超限按 score 截断。

---

## 3. 处理流水线

```
① 归一化（去签名/表情/重复字符，解析 @、链接、附件、语言）
② 防抖合并（同 chat 10 秒内连发 → 合成一个 burst）
③ 话题段定位（引用链优先，其次时间窗切段）
④ 实体抽取（规则：sku / 门禁号 / 路径 / 数字+单位 / 型号 / 日期 / 链接域名 / @人）
⑤ 六路召回（各 ≤20 条，合并去重后 ≤60 条候选）
⑥ 打分与排序（公式见 §5），取 top6
⑦ 判定（硬规则 → 阈值 → 归档/附注/升级）
⑧ 生成上下文包 → 挂到信封 `refs` 与 `body` 末尾 → 落 `threads/*.jsonl`
⑨ 未升级的写入当日摘要，不推送
```

耗时预算：②–⑦ 全程 ≤ 300 ms（纯本地计算，不含可选摘要调用）。

---

## 4. 防抖与话题段

### 4.1 防抖合并（burst）

- 维度：`chat_id`
- 窗口：`burst_ms`（默认 10000）
- 任务：窗口内所有消息合成**一个**信封，`body` 为逐条 `[HH:MM] 说话人：原文` 拼接（≤2000 字，超出按时间顺序截尾）。
- 优先级：取窗口内最高（@我 > 关键词 > 其他）。
- `refs`：合并去重，上限 8。
- 例外：@你 的消息**不等待窗口**，立即单独入队（否则回复延迟 10 秒不可接受）。

### 4.2 话题段切分

判定顺序：

1. 有 `reply_to` 且能回溯到同 chat 内的消息 → 归入被回复消息所在的段。
2. 无引用关系 → 与上一条同 chat 消息比较时间间隔：`≤ 5 分钟` 归同段，`> 5 分钟` 开新段。
3. 消息带显式话题标签（如 `#机臂`）→ 以标签为段键，跨时间也归并。
4. 段的最大长度 40 条；超出后开新段但保留 `parent_thread` 指针（最多 3 层）。

段 id 形如 `th_<日期>_<首次消息短id>`，落 DB 索引用于统计。

---

## 5. 六路召回

| 路 | 来源 | 匹配条件 | 上限 |
|---|---|---|---|
| R1 引用链 | 同 chat 历史消息 | `reply_to` 链回溯，最多 `chain_max_hops`（8）跳 | 8 |
| R2 同话题段 | 同 chat 同段消息 | 实体重合 ≥1 | 20 |
| R3 共享池 | `pool_items` | 实体重合 ≥1 或关键词命中 | 15 |
| R4 未决决定 | `decisions.state=pending` | 选项字母 / 关键词 / 实体命中 | 10 |
| R5 活跃目标 | `events/goals/*` | 实体命中 | 5 |
| R6 历史信封 | `events_index` 近 30 天 | 同 `kind` 或 `source.ref` 或实体重合 | 15 |

**白名单硬约束**：召回只允许访问 `room/`、`pool_items`、`decisions`、`goals`、`events_index`、交付物路径索引。

**禁止访问**：`dm/`、`mail/`、`sessions/`、通道凭据。此约束在代码里以目录白名单实现，不靠调用方自觉——否则私聊内容会经由关联包泄露给全群，绕过 v1 §7.2。

---

## 6. 实体抽取（规则，不依赖模型）

| 类型 | 规则 |
|---|---|
| `sku` | 命中 `config/team.json.entities.skus` 词表，或形如 `[A-Z]{2,}-\d+` / 已知产品名 |
| `gate` | `G0`–`G13`、`gate.<名>`、门禁违规项编号 |
| `path` | 含 `/` 或 `\` 且带已知扩展名（step/stl/kicad_pcb/json/md/png） |
| `number` | 数字 + 单位（mm/cm/kg/g/MPa/℃/V/A/W/%/元），保留原文 |
| `part` | 命中 `entities.parts` 词表（机臂/脚垫/电池仓/上壳…） |
| `date` | `YYYY-MM-DD`、`今天/明天/下周` 归一化为日期 |
| `url` | 提取域名 + 路径，不抓取内容 |
| `person` | `@昵称` 与已登记的 owner/agent 昵称 |

词表缺失时只跑正则，`degraded=true`。

---

## 7. 打分

### 7.1 分量

| 分量 | 计算 |
|---|---|
| `entity_overlap` | `\|E_新 ∩ E_候选\| / \|E_新\|`（以新消息实体数为分母，避免长历史文本稀释） |
| `chain_score` | `1 / (1 + d)`，`d` 为引用跳数；无引用链记 0 |
| `time_decay` | `exp(-Δt_h / τ)`，`τ` 默认 72；同一话题段内记 1.0 |
| `segment_sim` | 中文按 2-gram、英文按词，去停用词后做 Jaccard；不引入向量库 |
| `pool_hit` | 共享池命中 1 个实体记 0.5，≥2 个记 1.0 |
| `open_decision` | 命中未决决定记 1.0（仅用于排序，升级由 §8 硬规则决定） |

### 7.2 总分

```
score = 0.30*entity_overlap + 0.20*chain_score + 0.15*time_decay
      + 0.15*segment_sim  + 0.10*pool_hit   + 0.10*open_decision
```

- 无实体且无引用链：总分强制记 0（直接归档），避免纯寒暄被关键词误捞。
- 单条候选得分 < `annotate_threshold`（0.25）不进入 `refs`。
- 所有候选都对不上时，`refs=[]`、`decision=archive`。

---

## 8. 判定规则

### 8.1 硬规则（优先于总分）

| 编号 | 条件 | 结论 |
|---|---|---|
| H1 | 命中未决决定（选项字母 / 决定标题关键词 / 同实体） | `escalate`，p1，`await_decision=<decision_id>` |
| H2 | 命中活跃目标的核心实体 | `escalate`，p1 |
| H3 | 提到门禁编号、交付物路径、SKU 版本号 | `escalate`，p1 |
| H4 | 命中 @你 或关键词（v1 §13 的 mention/keyword 档） | 由对应档处理，本模块只补上下文，不改优先级 |

### 8.2 阈值规则（无硬规则命中时）

| `top_score` | 结论 | 动作 |
|---|---|---|
| ≥ 0.45 | `escalate` → p1 | 进 planner，带 `refs` |
| 0.25 – 0.45 | `annotate` → p2 | 只归档并在当日摘要里标「与 X 相关」 |
| < 0.25 | `archive` → p2 | 归档，不进摘要 |

### 8.3 群消息不能代替你裁决

即使 H1 命中未决决定，群消息也只能作为**证据**附到卡片上；不允许由外部群成员的话替你选定选项。`decided_by` 仍只能是 `owner` 或 `planner_auto`。

---

## 9. 上下文包如何被使用

- 信封 `refs` 追加 `{type:"decision|pool|goal|event|msg|file", id}`，`body` 末尾追加一行：
  `关联：decision dec_001（0.58）、goal goal_001（0.41）；前文 3 条，详见 context.json`
- planner 需要原文时按 `refs` 调 `msg.list` / `fs.read` 拉取，受 v1 §7.2 可见性约束。
- 上下文包**不含**原文全文，只存 `quote`（≤60 字），避免信封膨胀与原文扩散。

---

## 10. 落盘与回放

- 每个 chat 每天一个文件：`.tuzhu/team/threads/<chat_slug>/<YYYYMMDD>.jsonl`，每行一条完整 `context.json`。
- 关联明细落表 `thread_links`（见 §12），供统计与排障。
- 回放接口 `thread.replay`：输入 chat + 日期，重新计算并**逐条比对**，输出差异清单。要求：同输入同输出（关掉可选摘要时严格一致）。

---

## 11. 降级与失败

| 情况 | 行为 | 标记 |
|---|---|---|
| 共享池/决定表为空 | 跳过 R3/R4，不报错 | — |
| 词表缺失 | 只用正则 | `degraded=true` |
| 历史消息文件缺失 | 用 `msg_index` 恢复 id 列表，`quote` 置空 | `partial=true` |
| 模型不可用 | 不生成一句话摘要，`quote` 取原文前 40 字 | `degraded=true` |
| 计算超 300 ms | 截断候选，保留 top3 | `partial=true` |
| 单 chat 当日消息 > 5000 条 | 只扫最近 200 条 + 引用链 | `partial=true` |

任何降级都不得阻断信封投递：最坏情况是 `refs=[]` + `decision=archive`。

---

## 12. 数据库增量

```sql
CREATE TABLE IF NOT EXISTS thread_links(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_slug TEXT NOT NULL, chat_id TEXT NOT NULL, msg_id TEXT NOT NULL,
  target_type TEXT NOT NULL, target_id TEXT NOT NULL,
  feature TEXT NOT NULL, score REAL NOT NULL, decision TEXT NOT NULL, ts REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_thread_links_msg ON thread_links(project_slug, msg_id);
```

---

## 13. 配置增量（`config/team.json`）

```json
{
  "thread": {
    "window_msgs": 200,
    "window_days": 7,
    "burst_ms": 10000,
    "segment_gap_s": 300,
    "segment_max_msgs": 40,
    "chain_max_hops": 8,
    "max_candidates": 60,
    "max_refs": 6,
    "tau_hours": 72,
    "upgrade_threshold": 0.45,
    "annotate_threshold": 0.25,
    "min_entity_hit": 1
  },
  "entities": {
    "skus": ["atlas4", "luma-one"],
    "parts": ["机臂", "脚垫", "电池仓", "上壳", "法兰", "螺柱"],
    "keywords": ["报价", "评审", "链接", "打样", "厚度", "公差"]
  }
}
```

---

## 14. 接口与工具增量

| 名称 | 类型 | 安全级 | 说明 |
|---|---|---|---|
| `thread.context` | 工具 | ReadOnly | 输入 `msg_id`，返回该消息的上下文包（调试/前端展示） |
| `thread.replay` | 工具 | ReadOnly | 输入 `chat_id,date`，回放并比对 |
| `GET /team/thread?msg_id=` | 路由 | — | 单条消息的关联结果 |
| `GET /team/threads?chat_id=&date=` | 路由 | — | 当日关联日志 |

---

## 15. 验收判据

1. 一条回复他人的群消息：`refs` 含被回复消息，`thread_id` 与之一致，`entity_overlap` 计算可复算。
2. 消息里出现某未决决定的选项字母：`decision=escalate`、`await_decision` 指向该决定、信封优先级 p1。
3. 同 chat 10 秒内连发 5 条：只生成 1 个信封，`body` 含 5 行，优先级取最高；@你 的那条**单独**入队不合并。
4. 一条纯寒暄（无实体、无引用）：`refs=[]`、`decision=archive`、不进当日摘要。
5. 私聊内容不出现在任何群消息 `refs` 中（构造用例：私聊里提到「机臂 3mm」后，群里发「机臂厚度」不得关联到私聊）。
6. 关闭共享池与决定表：仍能输出结果（`refs` 可能为空），`degraded` 标记正确，信封照常投递。
7. `thread.replay` 重跑同一批消息，`decision` 与 `refs[].id` 完全一致。
8. 单条消息关联耗时 ≤ 300 ms（200 条历史、60 条候选的构造用例）。

---

## 16. 风险与对策

| 风险 | 对策 |
|---|---|
| 2-gram 相似度对短消息误判 | 无实体无引用链强制 0 分；阈值可调，以真实群消息回归后再收紧 |
| 一条热门消息被挂到大量候选 | 分母用新消息实体数 + `max_refs=6` + 分数截断 |
| 跨天窗口导致前后文断开 | 段键跨天保留；R2 召回不受日期文件边界限制（按 DB 索引取） |
| 防抖把 @你 的消息延迟 | @你 不参与 burst，立即入队 |
| 关联包泄露私聊 | 目录白名单硬编码，默认拒绝；配套用例 5 |
| 阈值拍脑袋 | 先按 0.45/0.25 上线，保留 `thread_links` 明细，两周后按真实分布调整（调参需开 v3） |
