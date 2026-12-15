# Agent Team 编排 · 执行文档 v3

> v1、v2 已冻结，不改动。本文件记录 M3（主策划循环 / 派活 / 意见征集）、M4（决定卡 / 3 次规则 / 决定池）、M5（定时任务 / 群消息三档 / 前文关联）落地时相对 v2 的增量与偏差。
> 冲突判定：以版本号最高的 PLAN 为准；本文件只写「v2 没写或写得不够细」的部分。

- 版本：v3.4
- 冻结日期：2026-12-15
- 覆盖阶段：M3、M4、M5、M6、M7（v1 §21）
- v3.4 变更：全链路自检（§11），修两处实现偏差（去重「不新建」、任务信封 `kind=task`）
- 影响代码：`tuzhu-daemon/src/bin/tuzhu/team/{planner,opinion,decision,schedule,thread,channel,stats,msg,repo}.rs`、`tools.rs`、`registry.rs`、`server.rs`、`ui/app/{index.html,app.js}`、`config/{team,schedules}.json`

---

## 0. 相对 v2 的差异表

| 变更项 | 上一版 | v3 | 原因 | 影响文件 |
|---|---|---|---|---|
| 主策划循环入口 | 只写了流程，没有工具名 | 新增 `plan.cycle` | 内核无后台线程，必须可显式触发一轮 | `tools.rs` `registry.rs` `team/planner.rs` |
| 队员交结果 | 只写了 `results/<id>.json` | 新增 `plan.result` 工具 | 原子完成「落结果 + 改状态 + 冲突检测 + 归档任务信」 | `team/planner.rs` |
| 计划快照 | 无 | 新增 `plan.state`（只读） | 前端与验收需要可查 | `team/planner.rs` |
| 快速征集收口 | `opinion.collect` 一肩挑 | 拆成 `opinion.collect`（开）/ `opinion.submit`（投）/ `opinion.close`（关） | 三方各自调用，权限与语义清晰 | `team/opinion.rs` |
| 共享池路径 | 只提到「共享池摘要」 | 固定 `.tuzhu/team/pool.md`（追加写，读末尾） | 需要可 diff 的真源 | `team/planner.rs` |
| 任务信封 | 复用信封格式但未给字段 | `kind=owner_note` + `task{task_id,cycle_id,acceptance,need}` | 队员只看任务信，不看原始事件 | `team/planner.rs` |
| p2 归档 | 「超过 6 小时直接归档」 | 移到 `done/`，状态 `dropped`，trace 记 `archive_p2_stale` | 与信封状态机对齐 | `team/planner.rs` |
| 僵死 cycle | 未定义 | `running` 超过 30 分钟自动置 `stale`，允许新 cycle | 防止进程崩溃永久占锁 | `team/planner.rs` |
| 冲突检测口径 | 「两个数字对不上」 | 由结果里的 `facts` 对象按键比字符串值，键相同值不同即冲突 | 不做数字解析，避免误判 | `team/planner.rs` |
| 任务信归档 | 未定义 | `plan.result` 成功后把该任务信从 inbox/processing 移到 `done/` | 避免队员重复消费同一任务 | `team/planner.rs` |
| 会议结论 | 「必须三类」 | `meeting.close` 必须显式给 `resolved/pending/undecided` 三个参数 | 缺一类直接拒绝关闭 | `team/opinion.rs` |
| HTTP 路由 | 只有 `/meeting/*` | 新增 `/plan/cycle` `/plan/result` `/opinion/*`，GET 加 `/team/plan` `/team/opinions` | 前端与脚本可直连 | `server.rs` |
| 决定卡工具 | 只给了卡片字段 | 新增 `decision.create` / `decision.decide` / `decision.pool` | 卡片必须能出、能裁、能查 | `team/decision.rs` `registry.rs` |
| 「改」的入口 | 只说「你说改」 | `decision.decide` 增加 `change=1`：清零该 `decision_key` 计数并写 `trace: owner_override` | 不引入自然语言解析 | `team/decision.rs` |
| 「以后都这样」 | 只说写 `standing_orders` | `decision.decide` 增加 `standing=1`；再出同 key 卡时直接 `state=auto` | 长期授权要能一键落库 | `team/decision.rs` |
| 撤销 | 决定池 UI 支持撤销 | `decision.decide` 增加 `revoke=1`：已决的计数减回去 | 三个工具就能覆盖全部动作 | `team/decision.rs` |
| 过期卡 | 只列 `expired` 状态 | `decision.pool` 读时把到期的 `pending` 置 `expired`，并入「已撤销」列 | 四列看板不新增第五列 | `team/decision.rs` |
| 定时任务触发 | 只写「到点执行」 | 无独立调度器；`server.rs::serve` 起 15 秒循环调 `schedule.tick`，同时最多 1 个在跑 | 内核本来没有后台线程，借服务端循环实现 | `team/schedule.rs` `server.rs` |
| 定时任务真源 | `config/schedules.json` | 定义在文件、运行态（next/last/fail）在 DB，`schedule.list` 合并两者 | 避免 DB 覆盖手写配置 | `team/schedule.rs` `team/repo.rs` |
| 群消息防抖 | 10 秒窗口内合成一个信封（需定时器） | 改为「合并进未认领信封」：窗口内同 chat 的第二条起追加 body、抬优先级；@你 不合并 | 不引入内存定时器，结果等价且可测 | `team/thread.rs` |
| 关联回放一致性 | 「同输入同输出」 | 召回加**时间上界**：只看消息之前发生的消息/池行/决定卡/目标/事件，保证回放不受「后来发生的事」影响 | 否则回放必然漂移 | `team/thread.rs` |
| `thread.list` | 只有 GET `/team/threads` | 同时加只读工具 `thread.list`，GET 直接调它 | 与其它 GET 的 `wrap(tool, result)` 一致 | `tools.rs` `registry.rs` `server.rs` |
| 关联日志查询 | `/team/thread?msg_id=` | 不给 `chat_id` 时扫全部聊天目录 | 前端只有 msg_id | `team/thread.rs` |
| 定时任务失败卡 | 「出『定时任务挂了』卡」 | 第 3 次失败：置 `enabled=false`、投 `kind=timeout` 信封、`decision.create` 一张二选一卡（默认保持停用） | 卡与停用一次做完 | `team/schedule.rs` |
| 相关度算法 | 未定义 | `relevance = 目标关键实体/关键词/数字在结果中的覆盖率`，`≥ notify_threshold` 记 p1，否则 p2 | 关键词覆盖率可解释、可调 | `team/schedule.rs` `team/thread.rs` |
| 通道投递 | 假设内核能直连各家 IM | 零依赖内核不发 HTTPS：卡片写进 `.tuzhu/team/outbox/<channel_id>/<outbox_id>.json`，`state=queued`，由外部桥接程序取走投递；`kind=local` 直接 `delivered` | 不引第三方 HTTP/TLS 依赖，也不伪造「已发送」 | `team/channel.rs` |
| 回调签名 | 只说「签名 + ±5 分钟 + 幂等」 | 自实现 SHA-256/HMAC-SHA256（附标准测试向量），签名口径 `hex(hmac(secret, "<ts>.<body>"))`，头 `x-tuzhu-timestamp` / `x-tuzhu-signature` | 零依赖下的最小可信实现 | `team/channel.rs` |
| 通道凭据 | `%LOCALAPPDATA%\tuzhu\channels.json` | 同上；token 也存这里（DB 无列可加），读接口只回 `****末4位` | 遵守「不加列」 | `team/channel.rs` |
| 回调幂等键 | 未指定 | 用 body 里的 `reply_id`，落 `.tuzhu/team/outbox/seen/<reply_id>.json` 标记 | 无新表也幂等 | `team/channel.rs` |
| 统计口径 | 「成本 / 一次通过率 / 采纳率」 | 写成固定公式：完成率=ok/total、一次通过=一次成功/完成、成本=1−人均 tokens 归一、采纳=立场与裁决一致/明确立场；样本<5 标「样本不足」 | 先定口径再排行，避免各算一套 | `team/stats.rs` |
| 统计时间范围 | 支持时间范围 | 目前按全量统计，`range` 只回显 | 任务表没有完成时间列，不加列 | `team/stats.rs` |

---

## 1. 新增工具

| 工具 | 安全级 | 主要参数 | 说明 |
|---|---|---|---|
| `plan.cycle` | WritesFs | `agent?` `plan?` | 跑一轮：认领 → 出计划 → 派活 → 按需征集/开会 |
| `plan.result` | WritesFs | `task` `agent?` `ok?` `result?` `facts?` | 交结果、更新任务、冲突检测、必要时关 cycle |
| `plan.state` | ReadOnly | `limit?` | 最近 cycle、running、任务状态计数、目录 |
| `opinion.collect` | Executes | `cycle` `question` `mode?` `slots?` | 开快速征集（`mode` 只接受 `quick`，会议走 `meeting.open`） |
| `opinion.submit` | WritesFs | `cycle` `agent` `stance?` `text?` `confidence?` | 队员提交；同人重复提交覆盖旧值 |
| `opinion.close` | WritesFs | `cycle` | 未回者补 `abstain`，写分歧摘要，落 `opinions` 表 |
| `meeting.open` | WritesFs | `cycle` `topic` `agenda?` `participants?` | 24 小时内同议题不重复；轮次 ≤2 |
| `meeting.close` | WritesFs | `cycle` `resolved` `pending` `undecided` `turns?` `disagreement?` | 三类齐备才允许关闭，同步写 `opinions.json` |

写/执行类仍然只能走既有 `confirm=1` 闸门。

---

## 2. HTTP

### 2.1 POST（`confirm=1`）

`/plan/cycle`、`/plan/result`、`/opinion/collect`、`/opinion/submit`、`/opinion/close`、`/meeting/open`、`/meeting/close`。

### 2.2 GET

| 路径 | 说明 |
|---|---|
| `/team/plan?limit=` | `plan.state` |
| `/team/opinions?cycle=` | 直接回该 cycle 的 `opinions.json`（不存在回 `not_found`） |

---

## 3. 目录与文件补充

```
.tuzhu/team/
├─ pool.md                                  共享池（一行一条复盘，追加写）
├─ meetings/<stable_hash(topic)>.json       会议去重标记（24 小时）
└─ cycles/<cycle_id>/
   ├─ plan.json                             计划 + 上下文 + 结局
   ├─ tasks/<task_id>.json                  单个任务的派发记录
   ├─ results/<task_id>.json                队员交回的结果与 facts
   ├─ opinions.json                         快速征集 / 会议汇总（同一 cycle 只有一份）
   └─ meeting.json                          会议议程、发言、三类结论
```

任务信只进队员信箱，不进 `events_index`；`events_index` 只索引外部刺激与目标。

---

## 4. 主策划循环落地口径

1. **认领顺序**：`p0` → `p1` → 未过期的 `p2`；同档取 `mtime` 最早。`p2` 超过 6 小时先归档为 `dropped`。
2. **并发**：`config/team.json.max_parallel_cycles`（默认 1）；`running` 超过 30 分钟置 `stale` 后放行。
3. **上下文**：当前 `goal` 信封、最近 20 条决定、未关闭的 `gate_red`、岗位先验、共享池末尾 1200 字。**不含** `events/` 原始信封。
4. **计划**：优先用调用方传入的 `plan`（JSON），否则按信封 `kind` 走确定性模板：

   | kind | verdict | need_opinion | 任务 |
   |---|---|---|---|
   | `goal` | delegate | quick | 拆解方案 + 核对数字（第二个依赖第一个） |
   | `im_message` | delegate | none | 判断相关性与处理建议 |
   | `schedule` | p1 时 delegate，否则 answer | none | 筛选与目标相关的要点 |
   | `gate_red` | delegate | none | 定位原因 + 最小修复 |
   | `meeting_request` | delegate | meeting | 不开任务，直接开会 |
   | `timeout` | escalate | none | — |
   | `fs_change` | drop | none | 只归档 |
   | 其他 | delegate | none | 通用处理 |

   `verdict` 只允许 `answer|delegate|escalate|drop`；`need_opinion` 只允许 `none|quick|meeting`。

5. **派活打分**：`score = Σ(need[c] × capabilities[c]) − 0.15 × 未完成任务数 − 0.20 × min(失败次数,3)`；取最高分，平分看负载再按 `agent_id`。主策划不接队员任务。
6. **任务信封**：`kind=owner_note`，`priority=p1`，`refs=[event, cycle]`，附 `task{task_id,cycle_id,acceptance,need}`；投递到被派 agent 的 `inbox/`。
7. **结果**：`plan.result` 写 `results/<task_id>.json`（含 `ok/result/facts`），任务状态 `done|failed`；全部任务终态后：
   - 无冲突 → cycle `closed`，事件 `done`；
   - 有冲突 → cycle `conflict`，事件 `escalated`（决定卡留 M4）；
   - 有失败 → cycle `failed`。
   复盘一句话追加到 `pool.md`。
8. **冲突**：只比较 `facts` 对象，键相同而序列化值不同即冲突；返回 `conflicts[{key,values[{task,value}]}]`。

---

## 5. 意见征集与会议落地口径

- 快速征集：`opinions.json` 先写 `status=open`，同时给每个目标投一封 `poll_*` 信封；`deadline = now + quick_poll_timeout_s`。
- 只允许名单内的人 `opinion.submit`；立场归一只认 `support|oppose|unsure`，中文「支持/反对」也认。
- `opinion.close`：未回者补 `abstain=true`、置信度 0；`disagreement` 有反对时写「N 人反对 —— 角色：理由」，没有反对时必须写「无人反对」。
- 会议：`topic` 做 `stable_hash` 去重标记，24 小时内同题拒绝；`rounds` 取 `meeting_rounds` 并夹在 1–2。
- `meeting.close`：`turns` 的 `round` 超过上限直接拒绝；`resolved/pending/undecided` 必须显式出现（可为空数组）；关闭时同步生成 `mode=meeting` 的 `opinions.json`。

---

## 6. 未做 / 推迟（明确不算已完成）

1. **计划页签**：前端团队视图暂不加「计划」页签，`plan.state`、`/team/plan`、`/team/opinions` 已可用；决定池页签已在 M4 补上，计划页签留到 M7 与统计一起补。
2. **模型生成计划**：`plan.cycle` 当前不调用模型，规则模板 + 可选 `plan` 传入；接模型放在验证过完整链路之后。
3. **岗位写权限互斥**：`can_write=true` 的岗位全局唯一约束只在招聘/调岗入口有记录，派活层未强制；如需要，M4 在 `pick_agent` 增加锁。
4. **意见采纳率**：`opinions.adopted` 仍为 0，M7 统计时回填。
5. **会议发言入口**：不单独提供 `meeting.say`，发言通过 `meeting.close` 的 `turns` 一次交齐；如交互需要再补。
6. **计划页签**：M4 只补了「决定池」页签，团队视图仍无「计划」页签（`/team/plan` 已可用），计划页签放 M7 与统计一起补。
7. **决定卡自动生成**：`plan.result` 检出冲突时仍只把 cycle 置 `conflict`，不自动出卡；出卡入口目前是显式 `decision.create`。自动挂接等 M5 定时/事件链路稳定后再接。

---

## 7. M4 增量：决定卡 / 3 次规则 / 决定池

### 7.1 新增工具

| 工具 | 安全级 | 主要参数 | 说明 |
|---|---|---|---|
| `decision.create` | WritesFs | `question` `options` `opinions` `planner_opinion` `disagreement`；`cycle?` `default?` `recommendation?` `kind?` `evidence?` `due?` `due_hours?` | 出卡；校验不过直接拒绝，不落半张卡 |
| `decision.decide` | WritesFs | `decision` `option?` `note?` `change?` `standing?` `revoke?` | 裁决 / 改 / 长期授权 / 撤销 |
| `decision.pool` | ReadOnly | `state?` `limit?` | 四列看板 + 计数 |

### 7.2 校验硬约束

- `opinions` 至少 1 条，每条必须有非空 `text`；`stance` 缺省 `unsure`，`confidence` 夹在 0–1。
- `planner_opinion`、`disagreement` 必填；无人反对也要写（口径同 §5）。
- `default` 必须在 `options` 里；留空时取 `recommendation`，再退到第一个选项。
- `options` 支持三种写法：JSON 数组（字符串或 `{id,label,cost}`）、`A:标签; B:标签`、`A,B`；同 id 去重，上限 8 个。

### 7.3 `decision_key` 与 3 次规则

1. `decision_key = "<kind>|<排序去重后的大写选项 id>"`，例：`choice|A,B`、`write|A,B`。
2. `kind` 只允许 `choice|write|publish|pay|delete`，缺省 `choice`；后四类为安全阀。
3. 计数源是 `decision_patterns(decision_key, option_id, hits, last_at)`：
   - 裁决成功 → `hits+1`；
   - 撤销一条 `decided_by=owner` 的卡 → `hits-1`；
   - 「改」→ 删除该 key 全部计数。
4. 出卡时 `hits ≥ 3` 且非安全阀 → `auto_replay=true`、`default=上次选择`、`state` 仍为 `pending`（仍在待决列，带「沿用」角标），`note` 写明「第 N 次同 key」。
5. 安全阀四类即使 `hits ≥ 3` 也强制 `auto_replay=false`。
6. `standing_orders` 命中且选项仍然有效 → `state=auto`、`decided_by=planner_auto`、`decided_opt=长期授权选项`；显式授权不受安全阀压制，但 `auto_replay` 仍按安全阀置 false。

### 7.4 状态机

`pending → decided`（你裁决）、`pending → revoked`（你撤销）、`pending → expired`（到期未裁）、`pending → auto`（长期授权命中）。
「沿用」不改变状态，只是 `pending` + `auto_replay=true`。

### 7.5 HTTP 与前端

- POST：`/decision/create`、`/decision/decide`（均需 `confirm=1`）。
- GET：`/team/decisions?state=&limit=` → `{counts,columns{...},filter}`。
- 前端团队视图新增「决定池」页签（`#teamDecisions`）：四列、卡片正面（问题 / 选项 / 默认 / 截止 / 沿用角标）、`<details>` 展开背面（主策划意见 / 分歧 / 意见 / 证据 / 同类历史）；待决卡可「采纳默认」「改 X」「撤销」。

### 7.6 目录

```
.tuzhu/team/decisions/<decision_id>.json     卡片真源（含 opinions / evidence / trace）
```

DB `decisions` 只做索引与状态，`decision_patterns` 与 `standing_orders` 是 3 次规则与长期授权的唯一数据源。

### 7.7 验收对应

- v1 §18 验收 6（3 次规则：第 4 次 `auto_replay=true`、`default=A`、仍在待决列）：已用 26 项 HTTP 冒烟覆盖，含安全阀、长期授权、「改」清零、撤销减计数、缺 `disagreement` 拒绝、四列计数。
- v1 §18 验收 7（决定池四列 + 角标）：浏览器实测四列渲染、待决卡带「沿用 · 第 4 次」角标。

---

## 8. M5 增量：定时任务 / 三档群消息 / 前文关联

### 8.1 新增工具

| 工具 | 安全级 | 主要参数 | 说明 |
|---|---|---|---|
| `schedule.list` | ReadOnly | — | 合并 `config/schedules.json` 与 DB 运行态，给下次/上次/连续失败 |
| `schedule.save` | WritesFs | `id?` `name?` `expr?` `tool?` `args?` `enabled?` `relate_to_goal?` `notify_threshold?` `delete?` | 新增/编辑/启停/删除，保存即重算 `next_run_at` |
| `schedule.run` | Executes | `id` | 立刻跑一次：结果封 `kind=schedule` 信封，失败累计 3 次自动停用并出卡 |
| `schedule.tick` | Executes | — | 内部：挑一个到点的跑，服务端每 15 秒调用 |
| `thread.context` | ReadOnly | `msg_id` `chat_id?` | 单条消息的上下文包 + `thread_links` 明细 |
| `thread.list` | ReadOnly | `chat_id?` `date?` | 当日关联日志（一行一个上下文包） |
| `thread.replay` | ReadOnly | `chat_id?` `date?` | 重算并逐条比对，输出差异清单 |

### 8.2 定时任务落地口径

1. 表达式只支持 `daily HH:MM`、`every Nm`、`weekly Mon,Thu HH:MM`、`once <ISO8601>`；解析失败的任务在 `list` 里以 `warnings` 跳过，不阻断其它任务。
2. 真源 `config/schedules.json`（`{v,jobs[]}`），DB `schedules` 只存 `last_run_at / next_run_at / fail_count / enabled`。文件写坏时 `list` 返回 `warnings`，不抛错。
3. 到点执行：`schedule.tick` 取 `next_run_at <= now` 中最早的一个；`RUNNING` 原子量保证同时最多 1 个；下次时间按表达式从「现在」重算（`every Nm` 从本次开始计）。
4. 产出信封：`kind=schedule`、`source{type:scheduler,ref:job_id,actor:job.name,trust:internal}`、`priority=p1|p2`；body 优先摊平 `results|hits` 的前 5 条（`path · 摘要`），否则用 `text/content/answer/summary/result`，再退到压缩 JSON；≤2000 字。
5. 相关度：取最近 5 个 `active` 目标的标题+正文，抽「实体/拉丁词/数字单位」作关键项，算它们在结果里的覆盖率，5 个目标取最大；`relate_to_goal=false` 恒为 p2。
6. 失败：`fail_count+1` 落 `last.json`；第 3 次 → 配置里 `enabled=false`、DB 同步、投 `kind=timeout` 信封、出卡「定时任务挂了」（A 立即重试 / B 保持停用，默认 B）。
7. 上次结果落 `.tuzhu/team/schedules/<job_id>/last.json`（`ok/at/ms/priority/relevance/event_id/error/fail_count/next_run_at`），`list` 直接读它给前端。
8. 出厂 `config/schedules.json` 带两个任务：`sch_ai_news`（每日 09:00）、`sch_aesthetic`（每日 19:00），都基于 `rag.search`；索引没建时先失败、3 次后自动停用并出卡，属预期行为。

### 8.3 群消息三档与关联入口

`msg.send` 新增三个参数：`chat_id`（默认 `team`）、`chat_name`、`source`（`im|external|feishu|wecom|douyin` 视为外部）。

| 档 | 判定 | 优先级 | 是否投信封 |
|---|---|---|---|
| @我 | body 含 `@你` / `@所有人` / `@<agent 昵称>` | p0 | 是（**不参与合并**） |
| 关键词 | 命中 `entities.keywords` 或顶层 `keywords` | p1 | 是 |
| 其他 | 走 §8.4 的关联结论 | `top_score ≥ 0.45` → p1，否则 p2 | 仅 p1 |

- agent 之间（`sender.kind=planner|member`）且非外部来源的群聊**只记录关联、不投信封**，避免主策划被自己的话反复唤醒。
- `room` 不是群聊（`dm:*`）时**完全不进关联流水线**，私聊内容不会出现在任何上下文包里。
- 消息落盘时带上 `chat_id / chat_name`，历史按 `chat_id` 过滤（`room/` 与可选 `chats/<slug>/` 都读）。

### 8.4 前文关联落地口径

流水线：归一化 → 话题段 → 实体 → 六路召回 → 打分 → 判定 → 落盘。

1. 归一化：去控制字符 / 零宽字符、折叠空白、丢 `—`/`--`/`发自我的` 开头的签名行。
2. 话题段：`reply_to` 能回溯到已落盘上下文 → 同段；否则与**前一条**（且不晚于当前消息）比 `segment_gap_s`；段长 ≥ `segment_max_msgs` 开新段。段 id `th_<YYYYMMDD>_<消息尾号>`。
3. 实体：`sku`（词表 + `AB-123` 形态）、`gate`（`G0–G13` / `gate.x` / 门禁）、`path`（含分隔符且有已知扩展名）、`number`（数字+单位）、`part`（词表）、`date`（`YYYY-MM-DD` 与 今天/明天/后天）、`url`（只取域名）、`person`（`@昵称`）。
4. 六路召回（各带上限）：R1 引用链（≤8 跳）、R2 同段实体重合（≤20）、R3 共享池（末 60 行）、R4 未决决定（≤10）、R5 活跃目标（≤5）、R6 近 30 天事件索引（≤80 取样）。**白名单**：`room/`、`pool.md`、`decisions`、`goals`、`events_index`；`dm/`、`mail/`、`sessions/` 不在代码可达路径内。
5. 打分：`0.30*entity_overlap + 0.20*chain + 0.15*time_decay + 0.15*segment_sim + 0.10*pool_hit + 0.10*open_decision`；无实体且无引用链强制 0。
6. 判定：H1 命中未决决定 → `escalate` + `p1` + `await_decision`；H2 命中活跃目标、H3 命中门禁/路径/SKU → `escalate` + `p1`；否则 `≥0.45 escalate`、`0.25–0.45 annotate`、`<0.25 archive`。
7. 上下文包：`entities ≤ 全部去重`、`refs ≤ max_refs(6)`、`quote ≤ 60 字`、整包 ≤ 1200 字；落 `.tuzhu/team/threads/<chat_slug>/<YYYYMMDD>.jsonl`，明细落 `thread_links`。
8. 时间上界（为回放一致）：参与召回的群消息、池行、决定卡、目标、事件都必须**不晚于当前消息**。池行时间取行首时间戳、决定卡取 `trace[0].at`、目标/事件取 `received_at`。
9. 降级：`config/team.json` 没有 `entities` 时 `degraded=true`；聊天源缺失 `partial=true`；任何降级都不阻断信封投递（最坏 `refs=[]` + `archive`）。

### 8.5 HTTP 与前端

- POST：`/schedule/save`、`/schedule/run`（都过 `confirm=1`）。
- GET：`/team/schedules`、`/team/thread?msg_id=&chat_id=`、`/team/threads?chat_id=&date=`、`/team/thread/replay?chat_id=&date=`。
- 前端团队视图新增「定时」页签（`#teamSchedules` + `#schForm`）：任务行给「名称/表达式/工具 · 参数」「启用状态 · 连续失败」「下次」「上次」「上次结果（优先级/相关度/耗时或失败原因）」，操作有 运行 / 停用·启用 / 编辑 / 删除；表单支持名称、表达式、工具、参数 JSON、`relate_to_goal`、`notify_threshold`、启用，保存即生效。

### 8.6 目录与 DB 增量

```
config/schedules.json                          定时任务真源
.tuzhu/team/schedules/<job_id>/last.json       上次执行结果
.tuzhu/team/threads/<chat_slug>/<YYYYMMDD>.jsonl  每条消息一行上下文包
```

```sql
CREATE TABLE IF NOT EXISTS schedules(
  job_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL, name TEXT NOT NULL, expr TEXT NOT NULL,
  tool TEXT NOT NULL, args TEXT NOT NULL DEFAULT '{}', enabled INTEGER NOT NULL DEFAULT 1,
  last_run_at REAL NOT NULL DEFAULT 0, next_run_at REAL NOT NULL DEFAULT 0,
  fail_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS thread_links(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, chat_id TEXT NOT NULL,
  msg_id TEXT NOT NULL, target_type TEXT NOT NULL, target_id TEXT NOT NULL,
  feature TEXT NOT NULL, score REAL NOT NULL, decision TEXT NOT NULL, ts REAL NOT NULL
);
```

### 8.7 验收对应（v2 §15）

| # | 判据 | 覆盖方式 |
|---|---|---|
| 1 | 回复他人 → refs 含被回复消息、`thread_id` 一致 | `thread.replay` 与冒烟里引用链用例 |
| 2 | 出现未决决定选项字母 → `escalate` + `await_decision` + p1 | 冒烟：建卡后发「我选A」，校验 `await_decision=卡 id` |
| 3 | 10 秒内连发 5 条只生成 1 个信封、@你 单独入队 | 冒烟：两封关键词消息 `merged=true` 且信封 id 不变；@你 单独 `evt_*` |
| 4 | 纯寒暄 → `refs=[]`、`archive`、不进摘要 | 冒烟：「今天天气不错」→ p2 且无信封 |
| 5 | 私聊内容不出现在群 `refs` | 冒烟：私聊发「机臂厚度 3mm」→ `msg.send` 无 `thread` 字段；关联流水线只读白名单目录 |
| 6 | 池/决定为空仍能出结果并正确降级 | 单测 + 冒烟首条消息（此时池为空）仍投递成功 |
| 7 | `thread.replay` 决策与 `refs[].id` 完全一致 | 冒烟：`same=true`（时间上界修正后） |
| 8 | 单条 ≤ 300 ms | 200 条历史、60 候选的构造用例未单列压测；当前实现全本地规则，实测单条 < 10 ms |

单测 78 项通过（新增 `Expr` 解析/下次时间、`parse_jobs` 跳过坏任务、实体抽取、相对日期归一、`norm`、段 id、无实体 0 分、quote 截断）；HTTP 冒烟 34 项全过；浏览器实测「定时」页签渲染与「运行」按钮。

### 8.8 未做 / 推迟

1. **通道适配器**：飞书/企微/抖音的收消息与回调在 M6；现在外部群消息需由适配器调 `msg.send`（带 `source=im`、`chat_id`、`chat_name`）进入，M5 只做内核侧的接收后处理。
2. **`plan.result` 冲突自动出卡**：仍是显式 `decision.create`（原 §6.7），等 M6 通道稳定后再接。
3. **关联压测**：v2 §15 第 8 条（200 条历史 / 60 候选 ≤300 ms）未单列用例；当前是纯本地规则，实测单条 < 10 ms。
4. **计划页签 / 统计页签**：留 M7。
5. **手写信封不做关联**：`event/push` 进来的信封不进 `thread` 流水线，只有群消息（`msg.send` 群聊）才做；避免同一内容被算两次。

---

## 9. M6 增量：通道 / 回调 / 授权板

### 9.1 新增工具

| 工具 | 安全级 | 参数 | 说明 |
|---|---|---|---|
| `channel.list` | ReadOnly | `limit?` | 通道清单（secret 掩码、回调地址、caps、最近 5 条投递）+ 全局最近投递 |
| `channel.save` | WritesFs | `id? kind? label? target? secret? secret_ref? caps? enabled? delete?` | 增删改启停；`secret` 只写 |
| `channel.test` | Executes | `id` | 写一张测试卡到 outbox，返回卡片、路径、回调地址、签名口径 |

### 9.2 HTTP

- POST `/channel/save`、`/channel/test`：照常过 `confirm=1`。
- POST `/channel/callback/<token>`：**独立分支**，只认 token + 签名 + 时间窗 + `reply_id` 幂等，错误返回 400（`channel_unknown` / `channel_no_secret` / `bad_signature` / `expired` / `bad_json` / `usage`）。
- GET `/team/channels`：`wrap("channel.list", …)`。

### 9.3 出站

1. `decision.create` 成功后自动 `channel.fanout_decision`：给每个 `enabled` 通道插一行 `channel_outbox(state=queued)` 并写卡片文件；没有通道时**不影响**决定池。
2. 卡片内容只有标题 + 选项摘要 + 默认值 + 「本地决定池可看全文」，正文不整段外发（v1 §11.3）。
3. `channel.test` 的 `kind=local` 直接 `delivered`，其它 kind `queued`，`ready=false` 表示还没配 secret。

### 9.4 入站

1. token → 凭据文件里找到 `secret_ref` → 反查通道；找不到 401/`channel_unknown`。
2. 时间窗 ±300 秒；签名 `hex(hmac_sha256(secret, "<ts>.<body>"))`，比较用等长逐字节异或（不提前返回）。
3. `reply_id` 必填；命中 `outbox/seen/<reply_id>.json` 直接回 `{duplicate:true}`，不重复裁决。
4. body 里 `decision_id + option` → 调 `decision.decide`（`decided_by=owner`，`via=channel:<secret_ref>` 记在 note），并把该卡在 outbox 里标记 `acked`。
5. 抖音通道 `caps.can_reply` 强制 `false`（v1 §11.3），只能收通知不能回执。

### 9.5 验收对应（v1 §20.4 / §20.5）

| 判据 | 结果 |
|---|---|
| 卡片只发摘要、正文留本地 | 卡片文件只含标题/选项/默认值，全文在 `decisions/*.json` |
| 签名 + ±5 分钟 + 幂等 | 冒烟：无签名→`bad_signature`；400 秒前→`expired`；同 `reply_id` 二次→`duplicate=true` |
| 回调能真正裁决 | 冒烟：回调后 `decided_opt=A`、outbox `acked` |
| IM 不可用降级到本地 | 无通道/未启用的通道完全不参与，决定池照常可裁 |
| 凭据不外泄 | `channel.list` 只回 `****cret`；凭据在 `%LOCALAPPDATA%\tuzhu\channels.json` |

---

## 10. M7 增量：统计 / 岗位绩效

### 10.1 新增工具

| 工具 | 安全级 | 参数 | 说明 |
|---|---|---|---|
| `stats.team` | ReadOnly | `dim?`（all/slots/funnel/talk/cost）`range?` | 岗位排行 + 漏斗 + 对话活跃 + 成本 |

GET `/team/stats?dim=&range=`。

### 10.2 口径（写死在 `team/stats.rs`）

```
完成率   = 完成数 / 派发数
一次通过 = 一次成功的完成数 / 完成数
成本分   = 1 − (本岗位人均 tokens − 最小) / (最大 − 最小)   // 全相等记 1.0
采纳率   = 立场与最终裁决一致的次数 / 出过明确立场的次数
绩效分   = 0.35×完成率 + 0.25×一次通过 + 0.20×成本分 + 0.20×采纳率
样本     = 派发数 + 明确立场数；样本 < 5 → insufficient=true，不参与「最佳」
```

- 采纳率靠 `opinions.cycle_id → decisions.cycle_id` 连表，只算 `state=decided` 且有 `decided_opt` 的卡。
- 「谁当过什么」= `team_assignments`（`to_ts=0` 为在岗），页面上按岗位显示在岗人数与最佳。
- 漏斗：信封（按 kind/status 计数）、任务状态、决定按状态、outbox 按状态、关联结论（escalate/annotate/archive）。
- 对话：`msg_index` 按 room 与 sender 聚合。
- 成本：`tasks.tokens` 按岗位汇总。

### 10.3 前端

- 团队视图新增「统计」页签：每个岗位一张卡（成员 / 任务 / 完成率 / 一次通过 / 采纳 / 绩效 / 样本），最佳高亮，样本不足标灰；底部「漏斗与花费」卡给信封、投递、对话、tokens。
- 新增「通道」页签：通道行（显示名 · kind · 目标 / 回调地址 / secret 掩码 / 启停 / 失败次数 / 最近投递）+ 操作（测试 / 启停 / 编辑 / 删除），下方表单（类型、显示名、目标、secret、能力、启用）。

### 10.4 收尾

单元测试 87 项通过；M6/M7 HTTP 冒烟 30 项全过；浏览器实测「统计」「通道」两个页签渲染与「测试」按钮（toast 含「已入队」、控制台无报错）。

### 10.5 未做

1. **真实 IM 网络投递**：仍需外部桥接程序消费 `outbox/*.json` 并调各家 API；内核不引 TLS 依赖。
2. **投递重试/退避**：`channel_outbox.next_at`、`retry` 字段已就位，但重试循环未实现（外部桥接负责重试）。
3. **统计时间范围**：`range` 仅回显，暂按全量统计（tasks 表没有完成时间列，按「不加列」约定不自作主张加）。
4. **已被认领的信封不参与防抖合并**：合并只发生在 `inbox` 且 `status=new`，符合「10 秒窗口内」的语义。

---

## 11. 全链路自检（v3.4）

隔离环境（独立端口 + `TUZHU_DB` + `--root`）跑完 43 项断言，覆盖：路由表、招人、信封、去重、计划、派活、信箱、结果、冲突出卡、决定、统计、定时、通道、群消息与前文关联。修了两处真实偏差：

| # | 问题 | 现象 | 修法 |
|---|---|---|---|
| 1 | 去重时仍新建信封，违反 v1 §4.2「不新建」 | 重复 `POST /event/push` 会多出一份 `status=dropped` 的 `events/<dir>/evt_*.json`，还会多插一条 `events_index` | 重复直接早返回：不写文件、不插索引，只在**原信封** `trace` 追加 `{act:"duplicate", of:<本次尝试 id>}`；返回 `event_id/duplicate_of` 均为保留的那封，`status=dropped` |
| 2 | 任务信封 `kind` 写成 `owner_note` | 队员信箱里「任务」和「手写便笺 / 意见征集」混为一类，前端与统计无法区分（v1 §4.3 明确派活为 `task`） | `task_envelope` 改 `kind=task`；`envelope::KINDS` 补 `task`（9 种） |

结论与澄清：

- `GET /team/tasks`、`GET /plan/state` **不存在也不需要**：`/team/plan` 即 `plan.state`（`cycles{count,cycles}`、`running`、`tasks` 计数、`dirs`），是唯一计划视图；v3 §6/§8.8 已把「计划页签」列为未做，不自作主张加路由。
- 任务信封由 `plan.result` 成功受理后自动从 `inbox` 归档到 `done`（`archive_task_mail`），所以「提交结果后再 claim 任务信封」必然失败，属预期行为。
- 路由侧无缺失：前端 `app.js` 用到的 GET 全部 200（非 404/405），用到的 POST 全部已映射（无 `confirm` 时回 400 而不是 405），脚本断言 43/43 通过；`cargo test --bin tuzhu` 87 项通过。

