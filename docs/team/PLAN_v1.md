# Agent Team 编排 · 执行文档 v1

> 本文件是**唯一执行依据**。代码、接口、字段名、路径一律以此为准。
> 修订规则：本文件冻结，不改；任何变更另开 `PLAN_v2.md`，并在 v2 头部写「相对 v1 的差异表」。
> 冲突判定：以版本号最高的 PLAN 为准。

- 版本：v1.0
- 冻结日期：2026-12-15
- 适用范围：`tuzhu-daemon` 内核 + `ui/app` 前端，随工作区运行，单机单用户
- 前置约束：不改动 G0–G13 交付链路的既有行为；团队层只调用既有工具，不复制链路逻辑

---

## 1. 目标与非目标

### 1.1 目标

1. 任何外部刺激（目标、群消息、定时任务、门禁变红、文件变更）由内核**统一封装成同一格式的事件信封文件**。
2. 信封先交给主策划，主策划再拆成任务交给队员；队员拿不到原始事件。
3. 主策划与队员、队员与队员之间的对话，具象为**类似微信的群聊 / 私聊界面**。
4. 每个 agent 有**自己的信箱**，信封投递到收件人信箱。
5. 主策划可发起**快速征集**或**公开会议**收集意见；交给你裁决的决定卡必须附**各方意见与分歧**。
6. 你重复同一决定 ≥3 次后默认沿用你的选择（带安全阀）。
7. 所有对话、信封、岗位履历、绩效都可记录、可统计、可回看。
8. 定时任务（每日 AI 大事、每日审美调研等）可在前端自由增删。

### 1.2 非目标（明确不做）

- 不做账号体系、云同步、多人协作、多机部署。
- 不做语音 / 视频 / 表情包商店。
- 不替换现有「对话」面板；团队面板是新增一级入口。
- 团队层不得绕过既有的写/执行确认闸门，也不得替代 G7–G13 门禁结论。
- 不做自动发帖、自动下单、自动删除等不可逆外部动作。

---

## 2. 总体结构

```
事件源（目标/群消息/定时/门禁/文件/会议申请/超时）
        │  适配器归一化
        ▼
  事件信封 *.json  ──►  收件人信箱（planner / 指定 agent）
        │                     │
        ▼                     ▼
      内核：去重 · 排队 · 预算 · 权限闸门 · 审计
        │
        ▼
      主策划：读信封 → 拆任务 → 派活 → 汇总 → 征集意见 → 出决定卡 / 直接执行
        │                     │
        ├──► 队员信箱（任务）  ├──► 群聊 room（公开）
        │                     └──► 私聊 dm（双方 + 主策划 + 你可见）
        ▼
   结果回投主策划 → opinions.json → 决定卡 → 授权板 → 你的手机 / 本地决定池
```

### 2.1 双真源边界（重要，避免两处写）

| 内容 | 真源 | 形式 |
|---|---|---|
| 事件信封、任务、结果、意见、决定卡、对话消息 | **文件系统**（可审计、可 diff、可回放） | `.tuzhu/**/*.json(l)` |
| agent 身份、岗位履历、统计指标、决定计数、通道配置、定时任务状态 | **SQLite**（可聚合、可排序） | `tuzhu.db` |

规则：文件写完后**只**更新 DB 索引，不反向用 DB 覆盖文件。

---

## 3. 目录与目录职责

```
<工作区>/
├─ .tuzhu/
│  ├─ events/
│  │   ├─ 20261215/evt_*.json        事件信封（按天分目录）
│  │   └─ goals/goal_*.json          长期目标信封（status 恒为 active）
│  ├─ team/
│  │   ├─ mail/<agent_id>/inbox/     待处理信封
│  │   ├─ mail/<agent_id>/processing/ 已认领
│  │   ├─ mail/<agent_id>/done/      已完成
│  │   ├─ mail/<agent_id>/dead/      重试 3 次仍失败
│  │   ├─ room/20261215.jsonl        全员群消息（追加写）
│  │   ├─ dm/<a>__<b>/20261215.jsonl 双人私聊（追加写，a<b 字典序）
│  │   ├─ avatars/<agent_id>.svg     头像（本地生成，可被同名文件替换）
│  │   ├─ cycles/<cycle_id>/plan.json
│  │   ├─ cycles/<cycle_id>/tasks/<task_id>.json
│  │   ├─ cycles/<cycle_id>/results/<task_id>.json
│  │   ├─ cycles/<cycle_id>/opinions.json
│  │   └─ decisions/<decision_id>.json
│  └─ sessions/                      既有：对话会话
└─ config/
   ├─ team.json                     团队参数（并发、预算、关键词、阈值）
   ├─ schedules.json                定时任务（前端 CRUD 的真源）
   └─ channels.json                 通道配置（不含凭据）
```

凭据单独存 `%LOCALAPPDATA%\tuzhu\channels.json`，与现有 `agent.json` 同级别保护；任何读接口只回掩码。

---

## 4. 事件信封规范（v1）

### 4.1 字段

```json
{
  "v": 1,
  "id": "evt_20261215T093012_a1b2c3",
  "kind": "goal | im_message | schedule | gate_red | fs_change | meeting_request | timeout | owner_note",
  "title": "≤40 字",
  "body": "≤2000 字，超长截断并置 truncated=true",
  "source": {
    "type": "owner | im | scheduler | chain | fs | team",
    "ref": "feishu:oc_xxx:om_yyy",
    "actor": "你 / 3D打印交流群 / 每日AI大事",
    "trust": "owner | internal | external"
  },
  "received_at": "2026-12-15T09:30:12+08:00",
  "scope": { "project": "参赛作品", "goal_id": "goal_001", "tags": ["ai-news"] },
  "priority": "p0 | p1 | p2",
  "attachments": [{ "path": "attachments/x.png", "sha256": "...", "mime": "image/png" }],
  "refs": [{ "type": "msg | task | decision | file | goal", "id": "..." }],
  "dedupe_key": "sha256(kind|source.ref|body)",
  "budget": { "tokens": 20000, "wall_ms": 120000, "max_turns": 6 },
  "status": "new | claimed | planned | running | done | escalated | dropped | active",
  "delivered_to": "agent_planner",
  "truncated": false,
  "trace": [{ "at": "2026-12-15T09:30:12+08:00", "by": "kernel", "act": "ingest" }]
}
```

### 4.2 强制校验

| 规则 | 违反时 |
|---|---|
| 必填：v/id/kind/title/source/dedupe_key/priority/status | 拒绝写入，回 400，错误码 `envelope_invalid` |
| `kind` 必须在枚举内 | 同上 |
| `body` ≤2000 字 | 截断并置 `truncated=true` |
| `source.trust=external` | 禁止直接触达写/执行工具，只能被引用 |
| `dedupe_key` 在 10 分钟窗口内重复 | 不新建，写入 `trace: duplicate_of`，状态 `dropped` |
| `id` 冲突 | 追加 4 位随机后缀重写 id |

### 4.3 信封来源与去向

| 来源 | kind | 投递到 | 默认优先级 |
|---|---|---|---|
| 你在 UI/对话里下目标 | `goal` | planner 信箱 | p0，`status=active`，永不归档 |
| 飞书/企微/抖音群消息 | `im_message` | planner 信箱 | @我 p0 / 关键词 p1 / 其他 p2 |
| 定时任务产出 | `schedule` | planner 信箱 | p2，相关才升级 |
| 门禁变红、链路失败 | `gate_red` | planner 信箱 | p0 |
| 你改了 profile/skills | `fs_change` | planner 信箱 | p2 |
| 队员申请开会 | `meeting_request` | planner 信箱 | p1 |
| 决定过期未回、任务卡住 | `timeout` | planner 信箱 | p1 |
| 你手写的任意信封 | `owner_note` | 默认 planner，可指定 | p1 |
| 主策划派活 | `task`（复用同一信封格式，`kind=owner_note` 除外见 6.2） | 队员信箱 | 随任务 |

> 手写投放是允许的（你的决策 1）。投放接口 `POST /event/push`，带 `confirm=1`。

---

## 5. 信箱与状态机

### 5.1 生命周期

```
写入 inbox/<event_id>.json
   ↓ claim（原子改名，失败则跳过）
processing/<event_id>.json
   ↓ 成功                      ↓ 异常
done/<event_id>.json      回到 inbox，attempts+1
                              ↓ attempts ≥ 3
                          dead/<event_id>.json + 升级你一张决定卡
```

### 5.2 恢复规则

- 进程重启：扫描 `processing/`，`mtime` 超过 `config/team.json.claim_timeout_s`（默认 180）的，退回 `inbox`。
- `attempts ≥ 3`：不再重试，写 `dead/`，生成 `kind=timeout` 的信封投 planner，并在决定池出一张「这封信处理不了」的卡片。
- 认领使用「改名 + 已存在则不覆盖」实现幂等，不引入锁文件。

### 5.3 谁的信箱谁处理

- planner 信箱：只有 planner 循环消费。
- 队员信箱：只有该 agent 的任务循环消费。
- 主策划可**读**所有信箱（只读），你可在 UI 里读所有信箱。

---

## 6. 身份、岗位与头像

### 6.1 身份字段

| 字段 | 说明 |
|---|---|
| `agent_id` | 稳定 id，`agent_` + 6 位，创建后不变 |
| `name` | 昵称，2–4 字，由该 agent 首次上岗时自取；`name_source=self` |
| `role_title` | 职务，取自当前 slot 的 `title`，如「主策划」「搜索」「核对」「建模」「苦力」 |
| `avatar` | 本地生成 SVG 路径；可被同名上传文件覆盖 |
| `model_route_id` | 绑定现有 `model_routes.id` |
| `capabilities` | `{search,build,verify,model,doc}` 各 0–1 |
| `status` | `active | idle | retired` |

显示名统一渲染为 `昵称 · 职务`（如「墨丘 · 主策划」）。

### 6.2 取名与头像（离线可复现）

1. 新 agent 上岗：调用一次模型，要求输出 `{name, avatar_style}`；校验 2–4 字、不与现有重名，不通过则重试 1 次。
2. 模型不可用：用确定性回退（`slot.title` 前 2 字 + 序号）并把 `name_source` 记为 `fallback`。
3. 头像：按 `sha256(agent_id + avatar_style)` 生成确定性 SVG（同心圆 / 圆角方块 / 花瓣三类），写 `avatars/<agent_id>.svg`。**不联网、不下载图片。**
4. 你改名字或头像：允许；`name_source=owner`，旧名进 `team_assignments` 同表的历史记录（`kind=rename`）。

### 6.3 岗位（slot）与动态调配

```json
// .tuzhu/team/slots 落 DB：team_slots
{ "slot_key": "planner", "title": "主策划", "concurrency": 1, "can_write": true,
  "need": { "search": 0.3, "verify": 0.4, "build": 0.3 } }
```

- 岗位不是固定编制：`slot_key` 决定「要什么能力」，不决定「谁是那个人」。
- 派活打分：
  `score = Σ(need[c] × capabilities[c]) − 上下文长度惩罚 − 并发占用惩罚 − 近 3 次失败惩罚`
  取 top1；只读任务允许并行 top2；`can_write=true` 的岗位全局同时只允许 1 个 agent 持有。
- 主策划也是岗位：可轮换、可临时移交（`planner_handoff`），移交写 `team_assignments`，理由进共享池。
- 每次上岗/下岗都写 `team_assignments`，构成「谁当过什么职位」的履历。

---

## 7. 对话模型（群聊 / 私聊 / 你的发言）

### 7.1 消息格式（群聊与私聊共用）

```json
{
  "v": 1,
  "msg_id": "msg_20261215T101500_x9",
  "room": "team | dm:agent_a__agent_b",
  "at": "2026-12-15T10:15:00+08:00",
  "sender": { "kind": "owner | planner | member", "agent_id": "agent_x", "name": "墨丘", "role": "主策划" },
  "body": "≤1500 字",
  "reply_to": "msg_...",
  "refs": [{ "type": "event|task|result|decision|file", "id": "..." }],
  "visibility": "public | pair | planner_eye",
  "tokens": 0
}
```

存储：追加写 JSONL，按天分片；DB 只写索引（`msg_id/room/at/sender/refs`）供统计。

### 7.2 可见性矩阵（内核强制，不靠提示词）

| 流 | 可读 | 可写 | 你的能力 |
|---|---|---|---|
| 全员群 `team` | 全部 agent + 你 | 全部 agent + 你 | 发言、@某个 agent |
| 队员私聊 `dm:a__b` | a、b、主策划、你 | a、b | **只读旁听**，不能插话 |
| 你与某 agent 私聊 `dm:owner__x` | x、主策划、你 | 你、x | 发言 |
| 信箱 | 该 agent、主策划、你 | 投递方 | 读取、投放 |

落地要求：

- 所有 `team.msg.*` 读取接口先过 `can_read(reader, msg)` 过滤。
- `fs.read` / `fs.list` 作用于 `.tuzhu/team/dm/` 时，增加路径守卫：调用者不是线程参与者 / 不是 planner / 不是 owner，直接返回 `forbidden`（不能只靠提示词约束）。
- 群聊不出现私聊内容；私聊内容只能从「旁听」入口查看，该入口在 UI 上独立分组。

### 7.3 对话约束

- 每对私聊每小时 ≤ 20 条；群聊每轮每位 ≤ 3 条，防止刷屏。
- agent 发言必须带 `refs`（引用事件/任务/结果），无引用的话术按 `chitchat` 归档不计数。
- 你的消息 `sender.kind=owner`，视觉上与 agent 区分（徽章 + 对齐方向），但平级进入同一条时间线。

---

## 8. 主策划循环

```
1. 从 planner 信箱 claim 最早的一封信封（p0 优先，其次 p1，p2 超过 6 小时直接归档）
2. 组装上下文：当前 goals + 共享池摘要 + 最近 20 条决定 + 门禁状态 + 相关历史消息
3. 输出 plan.json：
   { cycle_id, event_id, verdict: "answer|delegate|escalate|drop",
     tasks:[{task_id, goal, need:{...}, acceptance, deps[]}],
     need_opinion: none|quick|meeting, question? }
4. need_opinion != none → 走第 9 章征集
5. 按打分派活：写 tasks/<id>.json → 投队员信箱
6. 收结果：results/<id>.json，做冲突检测（两个数字对不上 → 出卡片）
7. 能定就走既有闸门执行；定不了 → 生成决定卡（第 10 章）
8. 结局写回信封 status + trace；复盘一句话进共享池
```

硬规则：

- planner 每 cycle 最多 `max_turns`（默认 6）轮工具循环；超限必须 `escalate`。
- planner 不能代替队员直接读原始事件；队员不能读 `events/` 原始信封。
- 同一时刻只允许 1 个 cycle 处于 `running`（`config/team.json.max_parallel_cycles=1`），避免抢资源。

---

## 9. 意见征集（两档）

### 9.1 快速征集（轻）

- 适用：有明确选项、要多方判断。
- 规则：同一问题发给 N 个 slot，每人 ≤200 字 + 立场 `support|oppose|unsure` + 置信度 0–1；1 轮；彼此不可见。
- 时限：`quick_poll_timeout_s`（默认 90 秒），超时未回的 agent 记 `abstain`。
- 产出：`opinions.json`。

### 9.2 公开会议（重）

- 适用：需要互相反驳、信息互补。
- 规则：有议程；`rounds ≤ 2`；可见讨论；必须产出「决议 / 待决 / 待定」三类，缺一类不允许关闭。
- 发起：主策划；队员可 `meeting_request` 申请（带议题 + ≥1 条证据），主策划批准或否决，**否决必须写理由**并进共享池。
- 去重：同一议题 24 小时内不重复开；一轮内无新增信息立即终止并写「无新增」。

### 9.3 opinions.json

```json
{
  "v": 1,
  "cycle_id": "cy_001",
  "question": "...",
  "mode": "quick|meeting",
  "items": [
    { "agent_id": "agent_s1", "role": "搜索", "stance": "oppose", "text": "...", "confidence": 0.6, "abstain": false }
  ],
  "disagreement": "搜索岗位认为成本被低估，见 results/t3.json",
  "collected_at": "..."
}
```

规则：非匿名（你的决策 4），但对队员不可见；`disagreement` 为空时必须是「无人反对」，不能留空。

---

## 10. 决定卡与 3 次规则

### 10.1 卡片格式

```json
{
  "v": 1,
  "id": "dec_20261215_001",
  "cycle_id": "cy_001",
  "question": "...",
  "options": [{ "id": "A", "label": "...", "cost": "2 小时 / 0 元" }],
  "opinions": [
    { "agent_id": "agent_planner", "role": "主策划", "stance": "A", "text": "...", "confidence": 0.7 }
  ],
  "disagreement": "...",
  "planner_recommendation": "A",
  "planner_opinion": "我倾向 A，因为 ...",
  "evidence": [{ "path": "results/t3.json", "quote": "..." }],
  "default": "A",
  "due": "2026-12-16T12:00:00+08:00",
  "decision_key": "gate_choice|A,B,C",
  "auto_replay": false,
  "state": "pending | decided | auto | revoked | expired",
  "decided_by": "owner | planner_auto",
  "decided_opt": "A",
  "decided_at": "..."
}
```

硬约束：`opinions` 至少 1 条；`planner_opinion` 与 `disagreement` 必填；`default` 必须是 options 之一；缺任一字段不允许推送到通道。

### 10.2 3 次规则

1. `decision_key = 归一化问题类型 + 排序后的选项集合`，**不使用语义相似度**。
2. 只统计 `decided_by=owner` 且未被撤销的记录。
3. 第 4 次出现同 key：`auto_replay=true`，`default` = 你上次选择，卡片仍生成、仍推送，但标「沿用」并降为 p2。
4. 安全阀：`write | publish | pay | delete` 四类**永不自动执行**，`auto_replay` 强制置 false。
5. 你说「以后都这样」→ 写 `standing_orders`，该 key 不再计数、直接按长期授权处理。
6. 你说「改」→ 计数清零，写 `trace: owner_override`。

### 10.3 决定池 UI

- 四列：待决 / 已决 / 自动沿用 / 已撤销。
- 卡片正面：问题、选项、主策划推荐、分歧摘要、截止时间。
- 卡片背面：全部意见、证据链接、影响面、历史同类决定。
- 支持：改选项、加批注、批量批准、拖拽排序、撤销。
- 自动沿用的卡片必须用**角标 + 独立列**区分，不能只靠颜色。

---

## 11. 通道与通用授权板

### 11.1 接口抽象

```
Channel::send(card) -> outbox_id
Channel::poll() -> Vec<reply>
Channel::ack(reply) -> ()
Channel::capabilities() -> { can_reply, can_exec, max_len }
```

### 11.2 通道配置

| 字段 | 说明 |
|---|---|
| kind | `feishu | wecom | douyin | webhook | email | local` |
| label | 显示名 |
| target | 群 id / 你的 user_id / 邮箱 |
| secret_ref | 指向 `%LOCALAPPDATA%\tuzhu\channels.json` 的键名 |
| caps | 只发卡 / 可收回复 / 可触发执行（三档） |
| callback | `/channel/callback/<random_token>` |

### 11.3 投递规则

- 卡片只发摘要 + 本地短链，正文留在本地，避免长消息被截断。
- 回调必须校验签名 + 时间窗（±5 分钟）+ **幂等**（同一 reply 的 `msg_id` 只生效一次）。
- IM 不可用时降级到本地决定池，不阻塞裁决。
- 抖音仅作通知通道（`can_reply=false`），裁决入口优先飞书 / 企微 / 本地。

---

## 12. 定时任务

### 12.1 配置（`config/schedules.json`）

```json
{
  "v": 1,
  "jobs": [{
    "id": "sch_ai_news",
    "name": "每日 AI 大事",
    "expr": "daily 09:00",
    "tool": "rag.search",
    "args": { "q": "AI 行业 大事 今天" },
    "yield_kind": "schedule",
    "relate_to_goal": true,
    "notify_threshold": 0.6,
    "enabled": true
  }]
}
```

支持的表达式（最小集，不引第三方 cron 库）：
`daily HH:MM`、`every Nm`、`weekly Mon,Thu HH:MM`、`once <ISO8601>`。`next_run_at` 由内核计算并落 DB。

### 12.2 执行语义

1. 到点 → 跑 `tool` → 结果封装成 `kind=schedule` 信封 → 投 planner 信箱。
2. `relate_to_goal=true` 时，planner 先算与当前 goal 的相关度：
   - `≥ notify_threshold` → p1，可升级成卡片；
   - `< notify_threshold` → p2，只归档，不打扰你。
3. 单任务连续失败 3 次 → 自动 `enabled=false` 并出一张「定时任务挂了」卡片。
4. 同一时刻最多 1 个定时任务在跑。

### 12.3 前端

- 位置：团队视图 → 「定时」页签。
- 功能：新增 / 编辑 / 启用停用 / 立即执行一次 / 删除 / 查看上次结果与下次时间。
- 保存即生效，无需重启；`next_run_at` 立刻刷新。

---

## 13. 群消息三档接入

| 档 | 触发条件 | 优先级 | 处理 |
|---|---|---|---|
| `mention` | @你 或 @任一 agent 昵称 | p0 | 立即进 planner，优先回 |
| `keyword` | 命中 `config/team.json.keywords` | p1 | 进 planner，带上下文 |
| `thread_context` | 其他所有新消息 | p2 | **先做前文关联检索**：同群最近 200 条 + 共享池 + 未决决定；关联到未决问题/目标 → 升 p1；否则归档不打扰 |

规则：

- 三档可同时开启，取最高优先级，不重复入队（`dedupe_key` 兜底）。
- 任何进 planner 的群消息信封，`refs` 必须带原消息 id，`body` 保留原话，禁止二手转述替代原文。
- 外部内容 `trust=external`：可读、可引用，不可直接触达写/执行。

---

## 14. 记录与统计

### 14.1 必须记录的

| 类别 | 记录内容 |
|---|---|
| 信封 | id、kind、来源、优先级、状态、处理时长、是否被丢弃、关联 cycle |
| 对话 | 群/私聊消息数、每个 agent 发言数、被 `refs` 引用次数 |
| 岗位履历 | 谁在什么时间担任什么 slot、时长、原因、移交记录 |
| 任务 | 指派对象、尝试次数、耗时、tokens、是否返工 |
| 意见 | 每人立场、置信度、是否被采纳 |
| 决定 | 出卡数、平均等待时长、自动沿用数、你的推翻次数 |
| 成本 | 按 agent / 按岗位的 token 消耗 |

### 14.2 指标定义（写死，避免口径漂移）

- 完成率 = `ok_tasks / claimed_tasks`
- 一次通过率 = `attempts=1 的完成任务 / 全部完成任务`
- 成本分 = `1 − (该岗位人均 tokens − 全局最小) / (全局最大 − 全局最小)`，区间 [0,1]
- 意见采纳率 = `该 agent 的 stance 与最终 decide_opt 一致的次数 / 该 agent 出过意见的次数`
- 绩效分 = `0.35×完成率 + 0.25×一次通过率 + 0.20×成本分 + 0.20×采纳率`
- 样本 `< 5` 时页面显示「样本不足」，不参与排名

### 14.3 「哪个职位当得最好」

按 `slot_key` 聚合绩效分排序，展开后显示每个 agent 在该岗位的任职时段、周期数、绩效分与样本量。回答的是「这个岗位表现如何」，同时给出「谁在这个岗位表现最好」。

---

## 15. 数据库表（追加到既有 `tuzhu.db`）

```sql
CREATE TABLE IF NOT EXISTS team_agents(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_slug TEXT NOT NULL, agent_id TEXT NOT NULL, name TEXT NOT NULL,
  role_title TEXT NOT NULL DEFAULT '', name_source TEXT NOT NULL DEFAULT 'self',
  avatar_path TEXT NOT NULL DEFAULT '', model_route_id INTEGER NOT NULL DEFAULT 0,
  capabilities TEXT NOT NULL DEFAULT '{}', status TEXT NOT NULL DEFAULT 'active',
  created_at REAL NOT NULL, updated_at REAL NOT NULL,
  UNIQUE(project_slug, agent_id)
);
CREATE TABLE IF NOT EXISTS team_slots(
  slot_key TEXT PRIMARY KEY, title TEXT NOT NULL, concurrency INTEGER NOT NULL DEFAULT 1,
  can_write INTEGER NOT NULL DEFAULT 0, need TEXT NOT NULL DEFAULT '{}'
);
CREATE TABLE IF NOT EXISTS team_assignments(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, agent_id TEXT NOT NULL,
  slot_key TEXT NOT NULL, from_ts REAL NOT NULL, to_ts REAL NOT NULL DEFAULT 0,
  reason TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL DEFAULT 'assign'
);
CREATE TABLE IF NOT EXISTS events_index(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, event_id TEXT NOT NULL,
  kind TEXT NOT NULL, source_type TEXT NOT NULL, source_ref TEXT NOT NULL DEFAULT '',
  priority TEXT NOT NULL DEFAULT 'p2', status TEXT NOT NULL DEFAULT 'new',
  path TEXT NOT NULL, dedupe_key TEXT NOT NULL, received_at REAL NOT NULL,
  closed_at REAL NOT NULL DEFAULT 0, cycle_id TEXT NOT NULL DEFAULT '',
  UNIQUE(project_slug, event_id)
);
CREATE TABLE IF NOT EXISTS msg_index(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, msg_id TEXT NOT NULL,
  room TEXT NOT NULL, at REAL NOT NULL, sender TEXT NOT NULL, role TEXT NOT NULL DEFAULT '',
  refs TEXT NOT NULL DEFAULT '[]',
  UNIQUE(project_slug, msg_id)
);
CREATE TABLE IF NOT EXISTS cycles(
  cycle_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL, event_id TEXT NOT NULL,
  goal_id TEXT NOT NULL DEFAULT '', state TEXT NOT NULL DEFAULT 'running',
  opened_at REAL NOT NULL, closed_at REAL NOT NULL DEFAULT 0, tokens INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS tasks(
  task_id TEXT PRIMARY KEY, cycle_id TEXT NOT NULL, agent_id TEXT NOT NULL,
  slot_key TEXT NOT NULL, goal TEXT NOT NULL, acceptance TEXT NOT NULL DEFAULT '',
  state TEXT NOT NULL DEFAULT 'open', attempts INTEGER NOT NULL DEFAULT 0,
  tokens INTEGER NOT NULL DEFAULT 0, created_at REAL NOT NULL, done_at REAL NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS opinions(
  id INTEGER PRIMARY KEY AUTOINCREMENT, cycle_id TEXT NOT NULL, question_id TEXT NOT NULL,
  agent_id TEXT NOT NULL, slot_key TEXT NOT NULL DEFAULT '', stance TEXT NOT NULL,
  text TEXT NOT NULL, confidence REAL NOT NULL DEFAULT 0.5, adopted INTEGER NOT NULL DEFAULT 0, ts REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS decisions(
  decision_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL, cycle_id TEXT NOT NULL DEFAULT '',
  question TEXT NOT NULL, options TEXT NOT NULL, opinions TEXT NOT NULL DEFAULT '[]',
  planner_opinion TEXT NOT NULL DEFAULT '', disagreement TEXT NOT NULL DEFAULT '',
  default_opt TEXT NOT NULL DEFAULT '', due_at REAL NOT NULL DEFAULT 0,
  decision_key TEXT NOT NULL, auto_replay INTEGER NOT NULL DEFAULT 0,
  state TEXT NOT NULL DEFAULT 'pending', decided_by TEXT NOT NULL DEFAULT '',
  decided_opt TEXT NOT NULL DEFAULT '', decided_at REAL NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS decision_patterns(
  decision_key TEXT NOT NULL, option_id TEXT NOT NULL, hits INTEGER NOT NULL DEFAULT 0,
  last_at REAL NOT NULL DEFAULT 0, PRIMARY KEY(decision_key, option_id)
);
CREATE TABLE IF NOT EXISTS standing_orders(
  id INTEGER PRIMARY KEY AUTOINCREMENT, decision_key TEXT NOT NULL UNIQUE,
  option_id TEXT NOT NULL, note TEXT NOT NULL DEFAULT '', created_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS schedules(
  job_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL, name TEXT NOT NULL, expr TEXT NOT NULL,
  tool TEXT NOT NULL, args TEXT NOT NULL DEFAULT '{}', enabled INTEGER NOT NULL DEFAULT 1,
  last_run_at REAL NOT NULL DEFAULT 0, next_run_at REAL NOT NULL DEFAULT 0,
  fail_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS channels(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, kind TEXT NOT NULL,
  label TEXT NOT NULL, target TEXT NOT NULL DEFAULT '', secret_ref TEXT NOT NULL DEFAULT '',
  caps TEXT NOT NULL DEFAULT '{}', enabled INTEGER NOT NULL DEFAULT 1,
  last_ok_at REAL NOT NULL DEFAULT 0, fail_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS channel_outbox(
  id INTEGER PRIMARY KEY AUTOINCREMENT, decision_id TEXT NOT NULL, channel_id INTEGER NOT NULL,
  state TEXT NOT NULL DEFAULT 'pending', retry INTEGER NOT NULL DEFAULT 0,
  next_at REAL NOT NULL DEFAULT 0, error TEXT NOT NULL DEFAULT ''
);
```

---

## 16. 工具清单（接入 `registry.rs` + `tools.rs`）

| 工具 | 安全级 | 主要参数 | 说明 |
|---|---|---|---|
| `team.state` | ReadOnly | — | 团队成员、在线状态、当前岗位 |
| `team.agent.hire` | WritesFs | `slot_key` | 招聘并发起取名/头像 |
| `team.slot.assign` | WritesFs | `agent_id, slot_key, reason` | 调岗，写履历 |
| `event.push` | WritesFs | `envelope(json)` | 手写信封投放 |
| `event.list` | ReadOnly | `kind,status,limit` | 信封索引 |
| `mailbox.list` | ReadOnly | `agent_id,state` | 信箱内容 |
| `mailbox.claim` | WritesFs | `agent_id,event_id` | 认领（改名） |
| `mailbox.done` | WritesFs | `agent_id,event_id,result` | 完成并归档 |
| `msg.send` | WritesFs | `room,body,refs,reply_to` | 发群/私聊，带可见性校验 |
| `msg.list` | ReadOnly | `room,limit,before` | 按可见性过滤 |
| `opinion.collect` | Executes | `cycle_id,question,mode` | 快速征集/会议 |
| `meeting.open` / `meeting.close` | WritesFs | `cycle_id,topic` | 会议生命周期 |
| `decision.create` | WritesFs | `cycle_id,question,options,opinions` | 出卡（校验必填） |
| `decision.decide` | WritesFs | `decision_id,option,note` | 你的裁决回写 |
| `decision.pool` | ReadOnly | `state` | 决定池 |
| `schedule.list` / `schedule.save` | ReadOnly / WritesFs | `job(json)` | 定时 CRUD |
| `schedule.run` | Executes | `job_id` | 立即跑一次 |
| `channel.list` / `channel.save` | ReadOnly / WritesFs | `channel(json)` | 授权板 |
| `channel.test` | Executes | `channel_id` | 发一张测试卡 |
| `channel.callback` | ReadOnly | `token,payload` | 外部回调（内核内部调用） |
| `stats.team` | ReadOnly | `dim,range` | 统计与排行 |

写/执行类沿用现有 `confirm=1` 闸门，不新增绕过路径。

---

## 17. HTTP 接口

### 17.1 GET

| 路径 | 说明 |
|---|---|
| `/team/state` | 团队快照（成员、岗位、邮箱积压） |
| `/team/agents` | 成员与履历 |
| `/team/msg?room=&limit=&before=` | 消息（按可见性过滤） |
| `/team/mail?agent=&state=` | 信箱 |
| `/team/decisions?state=` | 决定池 |
| `/team/schedules` | 定时任务 |
| `/team/stats?dim=` | 统计与岗位排行 |
| `/team/channels` | 通道（密钥掩码） |

### 17.2 POST（必须带 `confirm=1`）

`/event/push`、`/msg/send`、`/mailbox/claim`、`/decision/create`、`/decision/decide`、`/meeting/open`、`/meeting/close`、`/schedule/save`、`/schedule/run`、`/channel/save`、`/channel/test`、`/agent/hire`、`/slot/assign`

### 17.3 外部回调

`POST /channel/callback/<token>`：不要求 `confirm=1`，改为签名 + 时间窗 + 幂等校验。必须挂在独立分支，不能复用确认闸门的判定。

---

## 18. 前端

新增两个一级入口：**团队**、**决定池**。

### 18.1 团队

页签：`群聊 / 成员 / 信箱 / 定时 / 统计 / 通道`

- **群聊**：微信式气泡。他人消息左对齐（头像 + `昵称 · 职务`），你的消息右对齐并带 `owner` 徽章；支持 @成员、引用消息、展开 `refs`。底部输入框可发言。
- **私聊**：从成员卡点开，同一套气泡组件。队员之间的私聊以「旁听」只读打开，输入框禁用并提示「仅可查看」。
- **成员**：卡片展示头像、昵称、当前职务、能力画像、任职履历、绩效分。
- **信箱**：按 agent 分组，显示 inbox/processing/done/dead 四态与积压时长。
- **定时**：表格 + 表单，增删改停、立即执行、查看下次时间。
- **统计**：岗位绩效排行、信封漏斗、对话活跃度、成本分布。
- **通道**：授权板表单 + 测试发送 + 最近投递状态。

### 18.2 决定池

四列看板；卡片正反面如 10.3；批量批准与撤销。

---

## 19. 配置项（`config/team.json`）

```json
{
  "v": 1,
  "max_parallel_cycles": 1,
  "claim_timeout_s": 180,
  "max_attempts": 3,
  "quick_poll_timeout_s": 90,
  "meeting_rounds": 2,
  "dm_per_hour": 20,
  "room_turns_per_agent": 3,
  "keywords": ["@我", "报价", "链接", "评审"],
  "notify_threshold": 0.6,
  "budget": { "cycle_tokens": 60000, "daily_tokens": 400000 }
}
```

---

## 20. 验收判据（逐条可测）

1. 手写信封通过 `/event/push` 投放，60 秒内被 planner 认领并产出 `plan.json`。
2. 同一信封投放 3 次，只产生 1 次处理（另外 2 次 `status=dropped` 且有 `duplicate_of`）。
3. 队员 A 私聊队员 B 后，队员 C 调 `msg.list` 返回不含该消息；planner 与你的接口能读到。
4. `fs.read` 读取 `.tuzhu/team/dm/` 下非本人会话，返回 `forbidden`。
5. 你在群聊发言后，消息按时间线出现，且 agent 回复的 `reply_to` 指向你的 `msg_id`。
6. 同一 `decision_key` 你选 A 四次：第 4 次 `auto_replay=true`、`default=A`、仍在待决列且标「沿用」。
7. 把某卡片问题标记为 `delete` 类，重复 4 次后 `auto_replay` 仍为 false。
8. 新建一个 `daily 09:00` 定时任务，保存后 `next_run_at` 立刻为次日 09:00；停用后不再入队。
9. 定时任务产出的事件与 goal 相关度为 0.3（阈值 0.6）时，只归档，不生成卡片、不推送。
10. 群消息三种情形分别验证：@我 → p0；命中关键词 → p1；普通消息 → 先关联检索，无关联则归档。
11. 统计页按 `slot_key` 排序可见绩效分；样本 <5 显示「样本不足」。
12. 重启内核后：`processing/` 中超时信封回到 `inbox`；已发送未裁决的卡片仍在决定池。

---

## 21. 实施顺序

| 阶段 | 内容 | 完成判据 |
|---|---|---|
| M1 | `envelope.rs` + 信箱 + `event.push` + 身份/岗位表 | 验收 1、2、12 通过 |
| M2 | 群聊/私聊消息层 + 可见性守卫 + 团队 UI 气泡 | 验收 3、4、5 通过 |
| M3 | 主策划循环 + 任务派发 + 快速征集/会议 | 能跑通一次完整 cycle 并产出 opinions.json |
| M4 | 决定卡 + 3 次规则 + 决定池 UI | 验收 6、7 通过 |
| M5 | 定时引擎 + 前端 CRUD + 三档群消息接入 | 验收 8、9、10 通过 |
| M6 | 授权板 + 飞书/企微适配器 + 回调幂等 | 手机能收到卡并把结果写回 |
| M7 | 统计与履历 + 岗位排行 + 导出 | 验收 11 通过 |

每阶段结束需：`cargo build` 通过、既有 `agent.*` / `fs.*` / `lab.*` 接口回归无变化、`/tools` 数量只增不减。

---

## 22. 边界与风险

| 风险 | 处置 |
|---|---|
| 私聊被其他队员读到 | 内核路径守卫 + 读取过滤，双保险；不依赖提示词 |
| 群消息噪音淹没你 | 三档接入 + 相关度阈值 + 每日摘要，默认不打扰 |
| 3 次规则误触发 | 结构化 `decision_key`；安全阀四类永不自动 |
| 模型自称昵称不稳定 | 首次落库，之后不再重生成；改名留历史 |
| 定时任务与链路抢资源 | `max_parallel_cycles=1`；定时与 cycle 互斥 |
| JSONL 越写越大 | 按天分片；列表接口默认最近 80 条 + `before` 翻页 |
| 通道密钥泄露 | 密钥不进项目目录；读接口只回掩码 |
| 主策划长期卡死 | `planner_handoff` 移交 + 轮次/token 上限 + 超时升级 |

---

## 23. 变更流程

1. 本文件（v1）冻结，**不再修改**。
2. 任何字段、路径、接口、口径的变更 → 新建 `docs/team/PLAN_v2.md`。
3. v2 头部必须包含「相对 v1 的差异表」：`变更项 | v1 | v2 | 原因 | 影响文件`。
4. 代码注释与提交说明引用对应版本号；实现与文档不一致时，先修文档版本，再改代码。
5. 未在最新版 PLAN 中出现的功能，不视为已批准。
