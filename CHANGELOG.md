# 更新记录

## 0.4.5

> 稳定性：修掉流式响应中断/空回复被当成「静默完成」的缺陷（界面不再无声卡在「运行中」或空白结束）；模型请求固定 HTTP/1.1、关闭 Expect: 100-continue，瞬断/限流/过载重试升级为 3 次指数退避，报错后一键「继续这一轮」。

### 修复
- **静默卡死**：`Chat.finish` 没有从模块导出，SSE 连接异常进入 `onerror`（`EventSource.CLOSED`，例如流被中断后审批令牌已失效、服务端返回非 SSE 错误）时调用它会抛 `TypeError`，界面永远停在「运行中」且没有任何提示。现在直接调用闭包内的 `finish`，提示「模型流被中断或审批已失效；已完成的步骤都保留」，并给出可点的「继续这一轮」按钮。
- **半截/空流被当成成功**：模型流已经开始但中途被重置（curl 非 0 退出，例如 56 Recv failure / 55 Send failure）时，之前只看有没有收到过 `data:` 行就按成功返回，半截或空内容会以「已完成」收尾（或显示空白）；现在按 `net` 错误上报，且只在尚未向界面输出任何内容时才自动重试。流正常结束但正文/思考/工具调用全为空、整包响应里 `choices[0].message` 为空，也改为明确报「模型返回了空内容」，不再静默。
- **报错后可一键继续**：对话出错卡片下方新增「继续这一轮（已完成的步骤保留）」按钮，点击发送「继续」接着做；`done` 却空回复时也会说明原因。

### 增强
- **模型请求更抗抖动**：流式与普通请求统一加 `--http1.1` 与 `--connect-timeout 20`，并关闭 `Expect: 100-continue`（部分代理/安全软件会重置大请求体）；瞬断自动重试从 2 次提升为 3 次（400ms / 900ms / 1800ms 指数退避），并把上游限流/过载文案（rate limit / too many requests / overloaded / server busy / service unavailable 等）也纳入可重试范围。

### 测试与验收
- `cargo test -- --test-threads=1`：lib 118 + bin 423 + drone 6 = **547 passed / 0 failed**（新增 `truncated_or_empty_stream_is_reported_instead_of_silent_success`：中途断开报 net、空流报 model、限流/过载归类瞬断）。
- `node --test ui/app/*.test.mjs`：13 个文件全过（新增 `Chat.finish` 导出、onerror 走 finish、「继续这一轮」与空回复提示断言）。
- Playwright E2E：流被拒绝/中断时界面不再静默卡死（错误条 + 按钮可用），点「继续这一轮」恢复；0.4.4 的工作区 / 会话 / 团队 / 滚动 26 项回归继续全过。

## 0.4.4

> 日常可用性：工作区与会话可置顶 / 归档 / 删除，会话列表默认收束只显示 5 个；团队模式入口回到玉衡；对话输出不再抢滚动条；模型接口瞬断（Connection reset）自动重试。

### 新增
- **工作区管理**（`POST /project/manage`，控制面）：置顶 / 取消置顶、归档 / 恢复、删除登记。归档从侧栏与弹窗的日常列表收起、进入「已归档工作区」可恢复；删除只移除玉衡的项目登记与库内会话索引，**不删除磁盘目录与文件**；当前活动工作区不允许归档或删除（前端提示 + 后端 `active` 错误双重保护）。数据库新增 `projects.pinned / archived` 列并自动迁移旧库；项目列表按置顶优先排序。
- **会话管理**（`POST /session/manage`，控制面）：置顶 / 取消置顶、归档 / 恢复、彻底删除。归档把 `<工作区>/.yuheng/sessions/<name>.json` 移入 `sessions/archive/` 并清掉库内索引（`/sessions` 返回 `archived` 列表供恢复 / 删除）；删除同时清理活动区与归档区文件；会话名做单层文件名校验（拒绝路径分隔符、`..`、隐藏名与 `archive`），置顶列表按项目存 `settings`（`pinned_sessions:<slug>`）。`/sessions` 支持 `limit` 参数。
- **会话列表收束**：侧栏「工作区」区块重新显示；「会话 · <当前工作区>」日常只显示 **5 个**（置顶与当前会话始终可见），超出部分用「展开全部 N / 收起 5」切换并记忆偏好；置顶会话排最前并带「顶」标记；行内提供 顶 / 归 / 删 小按钮，已归档会话可展开恢复或彻底删除；归档或删除当前会话会自动切到新会话。
- **团队模式入口回到玉衡**：侧栏「对话」分组下新增 对话 / 团队 子导航，点击即可进入团队页（群聊 / 成员 / 信箱 / 决定池 / 任务 / 定时 / 统计 / 通道）；团队页头部新增「模式设置」按钮，显示当前模式（单模型 / 团队 / 同模型多视角）并可跳到助手页的模式卡切换。
- **对话输出保持滚动位置**：只在用户位于底部附近（48px 内）时自动跟随输出；向上翻看历史或思考过程时，新输出继续追加但滚动条不再被抢走；自己发送新消息 / 批准挂起工具 / 切换会话时恢复跟随底部。
- **模型接口瞬断自动重试**：流式对话、普通补全、团队成员按绑定路由调用与 `image.describe` 视觉请求遇到 `Connection reset` / 空响应等网络瞬断时，同一路由自动重试最多 2 次（退避 300ms / 600ms）；仅限尚未向外输出任何内容的阶段，重试仍失败才计入降级并在错误里注明「已自动重试 N 次仍失败」。已输出内容、取消、鉴权/配置错误不重试。

### 测试与验收
- `node --test ui/app/*.test.mjs`：13 个文件全部通过（新增 `manage_sessions.test.mjs`）。
- `cargo test -- --test-threads=1`：lib 118 + bin 422 + drone 6 = **546 passed / 0 failed**（新增 5 项：工作区管理规则、会话管理归档/置顶/删除、旧 projects 表迁移、置顶会话读写、网络瞬断分类与重试恢复）。
- Playwright 前端 E2E 26 项全过（真实 0.4.4 内核 + 临时工作区 + 代理拦截模型流）：工作区置顶/归档/恢复/删除保留磁盘/当前工作区保护 9 项、会话收束 5 个/展开/置顶/归档/恢复/彻底删除/删除当前会话 10 项、团队入口与模式设置 3 项、输出保持滚动位置与底部自动跟随 4 项。

## 0.4.3

> 审批体验：挂起卡片可一键「自动批准此类」建立自动审批规则；在线体验版对白名单内的写操作自动放行，并收紧审批列表接口。

### 新增
- **一键自动审批**：对话里出现待批准卡片时，新增「自动批准此类」按钮。确认后调用 `POST /approval/rules` 建立一条真实自动审批规则（写入 `.yuheng/approval_rules.json`，带规则 id 与审计，可在「审批中心」停用 / 删除），同时批准本次执行。路径写工具（`fs.write` / `sandbox.write` / `sandbox.rm`）自动取文件所在目录 `**` 作为范围（根级文件精确匹配该文件，缺 `path` 或含通配符则拒绝建规则）；其余工具范围为 `project`。`executes`、`mcp__*`、密钥配置、网络外发、通道发送等红线工具仍禁止自动（前端与内核双重拒绝）；`fs.rm` / `fs.mv` 确认框会额外提示风险。
- **在线体验版自动审批**：网关 `/__demo/quota` 下发 `auto_approve: true` 与白名单（`fs.write` / `fs.edit` / `doc.render` / `code.index` / `rag.build` / `memory.add` / `todo.set`）；前端探测到演示模式后，命中白名单的挂起工具自动批准并续跑（附「演示版自动审批」提示），`fs.rm` / `fs.mv` / `shell` 等仍须手动批准；本地完整版不触发该逻辑。
- 前端单测新增 `ui/app/approval_auto.test.mjs`：按钮与规则载荷断言、`autoRuleScopeFor` 范围推导行为校验、白名单边界、缓存标签与页脚版本。

### 变更
- **审批接口收紧（部署侧）**：公网网关屏蔽 `GET /approvals`、`GET /approval/*`，访客无法读取全站待审批项与规则列表；`POST /approval/issue` 与聊天批准流程保持可用。
- 公示栏文案补充「白名单写操作自动审批」；静态资源缓存标签升级 `m12`。

### 测试与验收
- `node --test ui/app/*.test.mjs`：12 个文件全部通过（新增 `approval_auto.test.mjs`）。
- `cargo test -- --test-threads=1`：lib 118 + bin 417 + drone 6 = 541 passed / 0 failed。
- 公网网关（部署件，不入库）本地联调：脱敏 14 项 + 访客记录与清理 30 项 + 自动审批与审批接口屏蔽 11 项全过。

## 0.4.2

> 行为收口：新增「落点与所有权」约定 `guard.scope`（软纪律），把新建产物的硬拦改成 `scope_note` 提醒；公网网关补访客记录与临时会话清理，并对上游模型错误统一脱敏。

### 新增
- **行为约定技能 `guard.scope`**（`skills/guard.scope.json`，`kind=policy`，第 16 个内置技能，已纳入 `skills.lock.json`）：新东西默认放 `labs/<主题>/`；落在 `docs/`、`tools/`、`sandbox/`、仓库根或新开顶层目录不禁止，但 `fs.write` / `fs.mkdir` 会返回一条 `scope_note`，要求在汇报里交代理由。细则还覆盖：分清自己的 / 项目的 / 别人的东西，别人的不碰；覆盖、移动、删除既有文件要在回复里单列「动了什么」；借用外部内容要标来源、不冒名；临时文件用完要还；拿不准就问一句。
- **`allow_scope` 工具参数**：`fs.write`、`fs.mkdir` 增加 `allow_scope`（schema 同步），用于显式声明"已知悉落点提醒"，不再附带 `scope_note`。

### 变更
- 落点守卫从「拒绝并报 `scope_violation`」改为「不拦、只提醒」：提醒写入工具返回值与审计日志；落点在 `labs/` 等自有目录时不产生提醒；修改已有文件永远不提醒。

### 部署
- **上游模型错误脱敏**：SSE 的 `error` 事件、JSON 的 `{code,message}`、`resume_code/resume_error`、`/exec` 错误统一改写为「演示模型暂时不可用…请稍后再试」；原始错误（供应商域名、余额状态、`request_id`）只写服务端日志。
- **访客记录（仅业主可见）**：每位访客的 IP、UA、自报称呼（我叫 X / 叫我 X / 昵称：X / name: X，启发式提取）、首尾消息摘要、用量与时间。读取入口只有服务器本机直连 + 0600 管理员口令（`/__demo/admin/visitors`，公网请求带反代头或口令不对一律 404）；服务器上用 `yuheng-visitors` 查看。
- **访客会话是临时会话**：网关在配额耗尽时记 `exhaustedAt`；systemd 定时器每 15 分钟运行清理器，配额耗尽满 24 小时后只删除 `v_<访客短ID>.json`，不碰业主会话；账本里的访客记录保留。
- 公网体验版同步升级 0.4.2（公示栏版本与 Release 链接）。

### 测试与验收
- `cargo test -- --test-threads=1`：lib 118 + bin 417 + drone 6 = **541 passed / 0 failed**（新增 `scope_note_asks_for_explanation_instead_of_blocking`、`fs_mkdir_records_scope_note_but_still_creates`，并按新语义更新旧 `mkdir` 用例）。
- 公网网关（部署件，不入库）本地联调 44 项全过：脱敏 14 项（SSE / JSON / `resume_error` / `/exec` / 正常响应字节不变 / 日志留原文）+ 访客记录与清理 30 项（记录字段、管理员接口隔离、耗尽计时、清理器到期才删且幂等、`DRY_RUN`、CLI 表格与 `--json`）。

### 已知边界
- 访客记录里的「名字」是启发式提取，认不出时留空，不猜。
- 清理器只看配额是否耗尽：未耗尽配额的访客会话暂时保留；会话文件删除后，账本里的访客记录（地址 / 名字 / 用量）仍保留供业主查看。

## 0.4.1

> 稳定性与行为收口：修掉一个会让会话直接卡死的 wire 缺陷，补两条每轮注入的行为约定，并给部署脚本加产物类型闸门。

### 修复
- **续聊 400（空 assistant 消息）**：模型偶尔把正文全写进 `reasoning_content`、`content` 为空，这一轮会被存成 `{"role":"assistant","content":null}`。下一轮 history 里 `reasoning` 按设计被剥掉，这条就成了「三无消息」，服务端返回 `400 Invalid assistant message: content, tool_calls or reasoning_content must be set`，整段会话从此不可用。现在：正文空且无 `tool_calls` 的一轮不再写入历史；发送前的 `wire_messages` 也会过滤历史里的空 assistant（旧会话自动自愈，无需改数据）。
- **空回答兜底**：正文为空而只有思考时，把思考回显为回答，避免用户看到一片空白。

### 新增
- **行为约定技能 `guard.layer`**：报「显示/输出不对」先分层（渲染层 / 内容层 / 数据层）再动手，禁止用改提示词或新写规范代替修缺陷；新建文档要过产物门槛；规则必须可被脚本断言，纯形容词不算判据。
- **行为约定技能 `guard.act`**：愿望式请求（「帮我做个 X」「想要一个 X」）默认等于交付可运行产物——一句话说方案后同一轮立刻动手，跑通再汇报，不允许把方案当回答或停在骨架。
- 两者均为 `kind=policy`，无工具步骤，通过 `policy_prompt` 每轮注入系统提示，并纳入 `skills.lock.json` 哈希锁。

### 部署
- `workspace/online_deploy/setup.sh` 增加 ELF 魔数闸门：非 ELF（例如误传 Windows `yuheng.exe`）直接拒绝安装。此前这种误操作只会表现为 systemd `203/EXEC` 与公网 502，根因很难第一眼看出。

## 0.4.0

> 平台化收口：从「能演示」升级为「属于自己的工程 Agent」——核心手脚常驻、领域工具按需发现、自扩展可验收可回滚、文档/代码/多模态/环境/评测闭环，提示词与 wire schema 同步瘦身。

### 新增
- **核心手脚与领域工具延迟发现（M1/M2）**：常驻 core schema 固定为 44 个工具；新增 `fs.edit / fs.grep / fs.glob / fs.mv / fs.rm / fs.mkdir`、`shell.run`（`background=1` + `shell.status` 轮询，默认断网、超时杀进程树）、`todo.set/get`、`memory.add/read`、`ask.user` 选项卡；领域工具默认不进 schema，改用 `tool.search → tool.load/unload → 直接调用` 或 `tool.call`（写/执行类不可经 `tool.call` 绕过审批，单会话最多挂载 12 个）。插件元数据升级为 manifest v2（分类排序、依赖/触发探测、挂载后才注入插件提示），新增内置插件锁 `yuheng-daemon/plugins.lock.json`（`yuheng plugins lock --write` 重算）。
- **代码导航与测试闭环**：`code.index / code.search / code.outline`（符号索引落 `.yuheng/index/code-index.json`）；`code.diagnostics`（Rust 优先 rust-analyzer、Python 优先 pylsp，LSP 不可用自动兜底 `cargo check` / `python ast` / `node --check`）；`test.run`（自动识别 cargo / pytest / unittest / node / go，返回 passed/failed/skipped、failed_tests 与 output_tail）；写类工具改完源码后内核自动快检，把 `[auto_check]` 与 SSE `diagnostics` 事件附在结果里。
- **文档读写与输出规范**：`doc.read` 支持 md/txt/html/json/csv/xml/docx/xlsx/pptx（内置 ZIP+DEFLATE 解包）与 PDF 文本抽取；`doc.render` 把 Markdown 渲染为 md / html / txt / pdf（PDF 用标准中文 CID 字体 STSong-Light，不嵌入字体、体积小）；新增 `docs/输出规范.md`（机器标识 `yuheng/doc-spec@1`）。
- **多模态**：`image.info`（零依赖读 PNG/JPEG/GIF/WEBP/BMP 头）；`image.describe`（OCR / 视觉描述代理：`mode=auto/describe/ocr`，优先 `YUHENG_VISION_BASE_URL/API_KEY/MODEL`，否则自动选已启用的视觉模型路由，走 OpenAI 兼容 `POST {base}/chat/completions`；无视觉配置返回 `code=config` 并给配置指引）。聊天附件对视觉模型组装 `image_url` data URL，纯文本模型得到明确说明与 `image.describe` 指引。
- **自动环境配置**：`env.check`（探测 python/pytest/pylsp/node/cargo/rustc/rust-analyzer/go，给出代码诊断与测试就绪度及可安装动作）与 `env.setup`（写 `.yuheng/env.json`，`install=1` 时安装缺失组件：rust-analyzer 走 rustup，pytest / python-lsp-server 装进项目 `.venv`）；代码诊断 / 测试自动使用解析到的可执行文件，`doctor` 增加代码环境检查。
- **自扩展体系（造工具 / 技能 / 插件）**：
  - `tool.create / tool.list / tool.rate`：入库标准强校验（description/when/not_for/outputs/params/examples 必填）；写入后自动按 `examples` 逐条试跑并把结果写进清单 `validation`；同名再建先归档旧清单+脚本到 `.yuheng/tools/.history/<name>/<ts>/` 并递增 `revision`，`tool.create name=<name> rollback=1|prev|<ts>` 可回滚（回滚前状态也先归档，再 `rollback=1` 即撤回）；均分 <2.5 且评价 ≥2 次标 `low_score`，在 `tool.list`、wire 工具描述与运行结果里给「慎用」提示。
  - `skill.create`：按标准强校验（id/name/summary/when/not_for/steps/expects），自动从 `${占位符}` 推断 inputs、按步骤工具声明风险并跑审计；新增 `docs/技能入库规范.md`。
  - `plugin.create / plugin.self`：把工具+技能打成自制插件（`.yuheng/selfplugins/<id>.json`），清单记录 `revision` 与 `definitions`，覆盖前归档旧清单，`plugin.create id=<id> rollback=1|prev|<ts>` 按归档定义重新入库并恢复清单；新增 `docs/插件入库规范.md`。
  - 新增 `docs/工具入库规范.md`，三个规范均可通过 `template=1` 取到机器可读标准与模板。
- **本地评测 / 回放基准**：`eval.run`（不调用大模型）：内置 8 条用例在隔离临时目录执行（图片元信息、HTML 渲染、PDF 中文往返、代码大纲/索引、路径越界守卫、环境就绪、可选 Python 诊断）；支持自定义套件 `[{id,title?,tool,args,expect{ok,contains,not_contains,error_code,keys,equals}}]`；写报告 `.yuheng/eval/last-report.json` 并与上次对比输出 `previous / delta_pass_rate / trend`。文档见 `docs/评测基准.md`，示例见 `tests/eval/sample-suite.json`。
- **联网检索（web 插件）**：`web.search / web.fetch`——系统自带 curl 走 HTTPS，自带必应 / DuckDuckGo 结果页解析与 HTML 转正文；抓取前拦截本机与内网地址（含重定向），只查东西、不登录、不写入外部服务。
- **PCB 原生链路（hardware.pcb）**：`pcb.lib / pcb.sch / pcb.route / pcb.dfm / pcb.pack`（器件库 → 原理图/网表/BOM/ERC → 布局 + 两层 A* 布线 Gerber/钻孔 → DFM → 制造包 zip+sha256），配套内置技能 `skills/pcb.design.json`。
- **对话体验**：可见思考（CoT）折叠块、每轮 token 用量（本轮输入/输出/调用次数与计费口径）、上下文用量百分比与上下文上限滑杆、立即压缩、`agent.context` 支持 `session` 估算已用 token；模型中心与引导页同步更新。

### 变更
- 系统提示词改为手册式 v2（身份 / 工作方式 / 示例 / 输出），点名的工具必须在当轮 core schema 内（C2 单测守卫）；本地小模型仍走 lite 工具集与文字 JSON 协议。
- **上下文与 schema 瘦身**：wire 工具描述不再拼接 `返回：…`，summary 截断 110 字、参数说明截断 60 字、空 `required` 省略；完整 summary / returns 改由 `tool.search` 返回。实测空项目 wire schema 23248 → 18765 字符（−19.3%），主提示词 3638 → 2735 字符（−24.8%）。
- `lite` 工具集按当前首选路由 `base_url` 判断（修正云端路由误发 lite schema 的问题）；出站历史消息剥离 `reasoning*` 字段，避免服务商拒绝。
- 工具实现拆分为独立模块：`coretools / fsops / shellrun / codeindex / lsp / testrun / doc / envsetup / vision / localtools / selfplugin / pluginmeta / evalbench / pcbgen / websearch`。
- **Linux 兼容与公网沙箱**：内核支持 Linux 构建运行——`db.rs` 在 Unix 动态加载 `libsqlite3.so.0`（Windows 仍加载 `winsqlite3.dll`）、插件发现兼容无 `.exe` 后缀的 `yuheng-*` 可执行文件、`/dev/urandom` 作为 Unix 随机源；新增 `YUHENG_MOBILE_PORT=off` 可关闭独立局域网监听（只经反向代理走主端口，便于公网部署）。

### 测试与验收
- `cargo test`：lib 118 + bin 413 + drone 6 = **537 passed / 0 failed**；`node --test ui/app/*.test.mjs` **11/11**。
- 临时项目 CLI 验收 54 项全过：工具自动验收/失败提示/回滚与撤回、低分 `low_score` 提示、插件归档与回滚、mock 视觉端点（校验 `data:image/png;base64`、OCR 提示词、Bearer 头）+ 无配置 `[config]` + 越界 `[path]`、`eval.run` 内置 8/8 与自定义 2/2、报告对比、`tool.search` 可发现 `eval.run` / `image.describe`。
- daemon `/health`：`tool_count=238`（常驻核心 44 个）。

### 已知边界
- `image.describe` 依赖视觉端点（环境变量或已启用的视觉模型路由），没有配置时只报 `config` 不伪造结果；`eval.run` 的自定义套件在项目根真实执行写类工具，写出的文件会保留；工具/插件归档各保留最近 10 份历史。
- PDF 文本抽取为尽力而为（扫描件 / 特殊字体可能缺字或乱序）；`doc.render` 的 PDF 使用标准中文字体名，阅读器需自备中文字体。
- CLI 全局参数解析会把任意位置的 `--version` 当版本旗标（给工具传 `version` 参数请走 HTTP/界面）。

---

## Unreleased · 玉衡 YUHENG（S1 基座与发布）

### 变更
- **全仓更名 玉衡 / YUHENG / `yuheng`**：`yuheng.exe`、`yuheng-drone.exe`、`yuheng-daemon` / `yuheng_daemon`、`%LOCALAPPDATA%\yuheng`、`.yuheng/`、`yuheng.db`、`YUHENG_*`、`yuheng/skill@1`、`x-yuheng-*`、`Yuheng-<ver>-win64.zip`；样件名 Atlas-4 / Gauss-9 / Luma / bike-hook 保留。旧环境变量、旧技能/插件协议、旧回调头与旧资产 `meshes.js` 读端兼容 1 个版本；首启把旧目录/旧库/旧配置复制到新位置且不删旧数据（`yuheng-daemon/src/legacy.rs`）。新增 `tools/check_brand.py` 防回流。
- **仓库边界清理**：`deliverables/`、`spec/`、`vibemotion/`、`labs/mvbuild/out/`、`ui/app/_restore/`、历史样件 `docs/{luma,gauss,atlas4,team,luma_chk}/` 取消跟踪并加入 `.gitignore`；删除根目录调试载荷；`.trae/skills` 迁至 `engine/skills` 并同步脚本路径；MCP 配置统一到 `config/mcp.json`（`.trae/mcp.json` 同步镜像）。
- **fixtures/demo 最小演示数据**（约 3MB）：daemon 的 `deliverables/…` 与 `output/…` 读取在本地缺失时回退 `fixtures/demo/…` 并标注 `source`；静态资源同样回退；发布包内置。

### 新增
- `README.md` + `docs/STATUS.md`（`tools/gen_status.py` 从真实文件重生成）。
- `.github/workflows/ci.yml`：品牌守卫、权重守卫、Python 编译、`node --check ui/app/app.js`、`cargo test --locked`、`cargo clippy`、release 构建、内核体积预算、启动冒烟 `tools/smoke_serve.py`。
- `docs/ADR-模型接入.md` 与 `tools/check_weights.py`（禁权重入仓/入包，`yuheng.exe ≤ 5MB`）；`pack.ps1` 输出体积清单；未配置模型时 UI 进入只读浏览模式。
- `tools/export_snapshot.py`：导出离线只读快照页 `dist/snapshot/index.html`（门禁、资产摘要、报告清单、边界声明、版本与哈希）。
- `docs/演示脚本.md`（3 分钟演示脚本）。

---

## 0.3.0

### 新增
- **token 用量统计**：每次模型调用记录 prompt/completion/total 到 `token_usage` 表，按项目与会话累计；流式与非流式都解析服务端 `usage`，没回就按字符估算并标 `estimate`。新增 `agent.usage` 工具、`yuheng agent usage`、`GET /agent/usage`，对话结果行显示本轮与会话累计 token。
- **任务可取消**：`chain.cancel` + `POST /chain/cancel?confirm=1`，`taskkill /F /T` 杀整棵进程树，状态立刻写「已取消」。界面点运行条或按 Esc 即可停。
- **真流式进度**：`GET /chain/stream`（SSE）每 600ms 推日志增量，跑完发 `done` 事件；`EventSource` 断开自动退回轮询。
- **运行历史**：`task.history` 按时间倒序列出每次运行的模式、耗时、退出码、门禁通过/失败/跳过数；链路结束自动推一条摘要。
- **G6 交付物补齐**：真实 STEP（`atlas4_assembly.step` + `step_parts/` 11 件）、`user_manual.md`、`assembly_guide.md`、`delivery_receipt.md`（由 `tools/gen_delivery_docs.py` 读真实产物生成）。
- G6 违规从 5 条降到 1 条，仅剩安装视频。

### 变更
- 任务历史兼容 `gates` 的数组与字典两种结构。

---

## 0.2.0

### 新增
- **桌面启动器** `玉衡.exe`：双击即用，无命令行窗口，常驻托盘（打开界面 / 打开数据目录 / 停止退出），带应用图标。
- **界面内一键启用本地模型**：设置里「检测本机模型」扫 llama-server 和 `.gguf`，「一键启用」自动起服务并填好 `base_url` + 模型名。
- **内核托管界面**：`GET /` 直接返回 `ui/app/index.html`，固定 `http://127.0.0.1:7420/`，不再依赖 `file://`。
- **模型列表**：`agent.models` 支持 OpenAI `/models`、`/v1/models`、Ollama `/api/tags`。
- **小模型兼容**：识别模型以文本形式给出的工具调用（```json {"name":...}```），本地 3B 可真正调工具。
- **精简工具集**：本地地址自动收敛到 8 个工具，避免 schema 淹没小模型。
- **`gate.brief`**：门禁结论视图，只回没过/跳过的编号和第一条违规。
- **打包脚本** `pack.ps1`：一键产出 `dist/Yuheng-<version>-win64.zip` + SHA256。
- **CI**：GitHub Actions 跑 `cargo test` + 前端脚本语法检查。

### 变更
- 模型配置移出项目目录：`%LOCALAPPDATA%\yuheng\agent.json` → `%TEMP%\yuheng\agent.json` → `config/agent.json`（仅兼容读取）。
- 本地地址（127.0.0.1）不再要求 api_key，也不再发送 Authorization 头。
- `start.cmd` 改为纯 ASCII 输出，修掉 936/65001 代码页下中文截断导致 `netstat | findstr` 崩溃的问题。
- 根目录调试脚本收进 `debug/`。

### 移除
- `local-llm.cmd`：本地模型启动已并入界面。

---

## 0.1.0

- 首个可运行版本：门禁看板、3D 试验台、风洞实测、仿真报告中心、实时物理预警、下一步队列、真实链路审计、写操作确认、会话记忆、模型工具循环。
