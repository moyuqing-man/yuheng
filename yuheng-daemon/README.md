# yuheng-daemon（内核 + 插件）

玉衡本地 agent 内核。零第三方依赖，内核只做四件事：

1. **agent 循环**：模型自己挑工具、读结果再回答，写类动作先挂起等确认；
2. **工具注册表**：内建通用工具 + 启动时从 `yuheng-*.exe` 插件加载领域工具；
3. **HTTP/CLI**：同一张注册表同时服务命令行、HTTP 与模型 tool-call；
4. **基础设施**：JSON、Python 进程桥、审计日志、RAG、MCP、会话存储。

领域能力（门禁 / 试验台 / 仿真 / 链路 / 3D 资产 / 交付件）全部在插件 `yuheng-drone` 里，
内核源码不出现任何领域名词。插件是可执行文件，按 git 风格约定自动发现：

```
yuheng.exe（内核）  yuheng-drone.exe（插件）  ← 同一个目录
         │                 ▲
         └── describe ─────┘   启动时读工具表与 HTTP 路由
         └── call <tool> ─────┘   每次调用起一个插件进程，参数走 stdin JSON
```

本机已装 Rust 1.100.1（`x86_64-pc-windows-msvc`）。`cargo` 不在默认 PATH，用自带脚本编译：

```powershell
cd yuheng-daemon
powershell -ExecutionPolicy Bypass -File .\build.ps1   # build --release + test（两个 exe 一起出）
.\target\release\yuheng.exe --root .. doctor            # 会显示已加载的插件
.\target\release\yuheng-drone.exe --root .. gates       # 领域命令直接问插件
```


裸 `cargo` 可用时等价于：

```powershell
cargo build --release ; cargo test
```

如果换机器需要重装：`rustup-init.exe -y --profile minimal --default-host x86_64-pc-windows-msvc`，
国内镜像设 `RUSTUP_DIST_SERVER=https://rsproxy.cn`、`RUSTUP_UPDATE_ROOT=https://rsproxy.cn/rustup`。

---

## 1. CLI 接口

```
yuheng [--root DIR] [--json] <command> [args]          # 内核
yuheng-drone [--root DIR] [--json] <command> [args]    # 领域插件
```

内核命令（与领域无关）：

| 命令 | 作用 | 读/写 |
|---|---|---|
| `doctor` | 内核自检：工具数、插件、Python | 只读 |
| `plugins` | 列出已加载插件（名字/版本/工具数/路径） | 只读 |
| `tools` | 打印注册表（内建 + 插件，带 PLUGIN 列） | 只读 |
| `tool <name> [--arg k=v]` | 调用任意已注册工具 | 取决于工具 |
| `agent config/chat/run/cancel/usage/plan/orchestrate/memory` | 模型配置、工具循环与 token 用量统计 | 写/执行需 `--yes` |
| `rag build/search/stats` | 本机文档检索 | 写需 `--yes` |
| `mcp list/tools/refresh/call/serve` | 外部 MCP server | 执行需 `--yes` |
| `audit [--limit N]` | 审计日志 | 只读 |
| `serve [--port 7420]` | 本地 HTTP/JSON 服务 | 只读 + 受控 POST |
| `version` | 版本号 | 只读 |

插件命令（无人机交付链领域）：

| 命令 | 作用 |
|---|---|
| `gates [--project P]` | 门禁索引与统计 |
| `bench [--case BC-01]` / `bench --scene` | 3D 试验台数据 / 场景 |
| `projects` | 列出 `deliverables/*/chain_report.json` 的项目 |
| `chain run [--mode audit\|all] [--run runs/x] [--wait]` | 起链路（默认独立 worker 立即返回） |
| `chain state` / `chain stream` / `chain cancel` | 真实运行态 / 日志增量 / 取消 |
| `chain audit --run runs/x` | 前台跑一次只读审计 |
| `doctor` | 环境自检：Python、脚本路径、报告 |
| `tools` | 列出领域工具 |
| `describe` / `call <tool>` / `worker` | 内核协议，人工一般不用 |

全局约定：

- `--root` 或环境变量 `YUHENG_ROOT`，默认当前目录；
- 所有路径都限制在项目根内，`..` 越界直接拒绝；
- `--json` 输出单行 JSON，便于前端/管道消费；
- 退出码：`0` 成功，`1` 工具失败，`2` 用法/未确认。

示例：

```powershell
# 内核：自检 / 插件列表 / 工具表 / 统一调用入口
yuheng doctor
yuheng plugins
yuheng tools
yuheng tool fs.read --path deliverables/drone-product/gates/index.json --max_bytes 4096
yuheng tool gate.brief                 # 领域工具也能从内核调：内核转给插件执行
yuheng serve --port 7420

# 插件：领域命令（原 yuheng gates / bench / chain 已迁到这里）
yuheng-drone tools
yuheng-drone doctor
yuheng-drone gates --project drone-product
yuheng-drone bench --case BC-03
yuheng-drone bench --scene --case BC-03
yuheng-drone chain run --mode all --run runs/drone     # 立即返回，独立 worker 后台跑
yuheng-drone chain state --mode all --run runs/drone
yuheng-drone chain cancel
```

新旧命令对照（工具名不变，只是命令归属从内核挪到插件）：

| 旧写法 | 新写法 |
|---|---|
| `yuheng gates` | `yuheng-drone gates` |
| `yuheng bench --case BC-03` | `yuheng-drone bench --case BC-03` |
| `yuheng bench --scene` | `yuheng-drone bench --scene` |
| `yuheng chain audit --run runs/x` | `yuheng-drone chain audit --run runs/x` |
| `yuheng projects`（交付包视角） | `yuheng-drone projects` |
| `yuheng project ls`（工作区项目） | 不变，仍在内核 `yuheng project ls` |
| `yuheng tool gate.brief` | 不变，内核自动转给插件 |

### 输出约定

- CLI 默认输出可读文本；`--json` 直接输出工具的原始 JSON（便于管道）。
- HTTP 统一包一层信封，前端不用为每个工具写解析分支：

```json
{ "ok": true, "tool": "gates.list", "data": { } }
```

失败：

```json
{ "ok": false, "tool": "gate.get", "error": { "code": "not_found", "message": "..." } }
```

错误码：`path` / `io` / `json` / `not_found` / `process` / `safety` / `unknown_tool` / `usage`。

---

## 2. 工具注册表结构

工具描述（spec）定义在 `src/spec.rs`，**内核与插件共用同一套字段**：

```rust
pub enum Safety { ReadOnly, WritesFs, Executes }

pub struct ArgSpec {
    pub name: &'static str,
    pub ty: &'static str,       // string | int | bool | number
    pub required: bool,
    pub default: &'static str,
    pub desc: &'static str,
}

pub struct ToolSpec {
    pub name: &'static str,     // 命名空间.动作，如 gates.list
    pub group: &'static str,    // fs | agent | rag | mcp | chain | bench ...
    pub summary: &'static str,  // 给模型看的一句话
    pub safety: Safety,         // 是否需要 --yes
    pub args: &'static [ArgSpec],
    pub returns: &'static str,  // 返回结构摘要
    pub lite: bool,             // 小模型只给 lite 工具
}
```

内核侧 `src/bin/yuheng/registry.rs` 分两层：

1. `BUILTIN`：编译期常量表（fs / agent / audit / rag / mcp）；
2. 运行时插件表：扫描 `yuheng-*.exe`，读 `describe` 输出，把字符串 `Box::leak`
   成静态串后追加；`tools` / `/tools` / 模型 tool-call 都读同一张合并表。

### 插件协议（`yuheng/plugin@1`）

发现位置（按顺序去重）：内核 exe 同目录的 `yuheng-*.exe` → `<项目根>/plugins/*.exe`
→ 环境变量 `YUHENG_PLUGINS`（分号分隔）。

```powershell
# 1) 描述：内核启动时调用一次，超时 8 秒
yuheng-drone describe --json
# {"schema":"yuheng/plugin@1","name":"drone","version":"0.3.0",
#  "system_hint":"领域默认值…",
#  "tools":[{ "name":"gates.list","group":"chain","safety":"read_only","lite":false, "args":[…], … }],
#  "http":[{ "method":"GET","path":"/gates","tool":"gates.list","params":["project"] }, …]}

# 2) 调用：内核每次工具调用起一个插件进程，参数 JSON 从 stdin 进
echo '{"project":"drone-product"}' | yuheng-drone call gates.list --root ..
# {"ok":true,"data":{…}}   或   {"ok":false,"error":{"code":"…","message":"…"}}
```

插件声明的 `http` 路由由内核直接映射成漂亮的 GET/POST 入口；
`if_param` / `if_tool` 用来表达「同一路径按参数选不同工具」（如 `/sim?name=`）。

### 工具分布

- **内核内建**：`fs.*`、`sandbox.*`、`agent.*`（含 `agent.plan` / `agent.orchestrate`）、
  `project.*` / `model.route*` / `setup.*` / `session.list`、`audit.list`、`rag.*`、`mcp.*`；
- **drone 插件**：`project.status`、`gates.*` / `gate.*`、`bench.*`、`model.*`、
  `sim.*` / `rig.report` / `aero.levels` / `sim.physics`、`chain.*` / `task.history`、
  `deliverable.bom`、`env.doctor`。

完整列表以 `yuheng tools`（带 PLUGIN 列）或 `yuheng tools --json` 为准。

### Python 接入方式

只在 `lib` 的 `src/py.rs` 里实现一次「起进程 + 超时 + 收 stdout/stderr + 取最后一个 JSON 对象」，
插件和内核共用：

```rust
py::run_script(root, script_path, &["--check"], 180)
```

| 工具 | 实际脚本 | 参数 |
|---|---|---|
| `chain.audit` | `chain/run_chain.py` | `--run <dir> [--out <dir>] [--fast]`，回读 `<out>/chain_report.json` |
| `bench.check` | `engine/skills/product-chain/scripts/bench_run.py` | `--check` |
| `bench.run` | 同上 | `--out <dir>` |
| `model.doctor` | `engine/skills/model3d-output/scripts/mf/cli.py` | `doctor` |

脚本先打印日志再打印 JSON 是常见行为，所以用 `py::last_json` 从尾部配对花括号取最后一个对象，不依赖固定行号。

---

## 3. HTTP 接口（`yuheng serve`）

只绑定 `127.0.0.1`。GET 只放只读工具；**写/执行类只能走 POST，且必须带 `confirm=1`**
（和 CLI 的 `--yes` 是同一个闸门）。参数可以放 query，也可以放 JSON body。

内核固定路由：

| 路由 | 返回 |
|---|---|
| `GET /health` | `{ok,name,version,root,tool_count,builtin_count,plugins}` |
| `GET /tools` | 工具注册表（带 `plugin` 字段） |
| `GET /agent/config` | 模型配置（key 掩码） |
| `GET /agent/local` | 本机模型体检 |
| `GET /rag/*` `GET /mcp/*` | 检索与 MCP |
| `GET /audit?limit=&action=` | 审计日志 |
| `GET /exec?tool=fs.list&path=deliverables` | 任意 `read_only` 工具 |
| `GET /events?tool=<只读工具>&…` | 通用 SSE：每 600ms 调一次工具，把 `lines` 增量推送 |

插件路由（内核按 `describe` 里的 `http` 表自动挂载）：

| 路由 | 工具 |
|---|---|
| `GET /gates?project=` / `GET /bench?case=` / `GET /scene?case=` | `gates.list` / `bench.report` / `bench.scene` |
| `GET /sim[?name=rig_report]` / `GET /rig` / `GET /aero` / `GET /physics` | 仿真与实测 |
| `GET /model?name=drone3d` | `model.asset` |
| `GET /chain/state?mode=audit` | `chain.state` |
| `POST /chain/run?confirm=1` | `chain.run`（独立 worker，立即返回） |
| `POST /chain/cancel?confirm=1` | `chain.cancel` |
| `POST /deliverable/bom?confirm=1` | `deliverable.bom` |

内核固定 POST：`/agent/run`、`/agent/stream`（SSE）、`/agent/orchestrate`、`/agent/cancel`、
`/agent/config`、`/agent/memory`、`/agent/local/start`、`/rag/build`、`/mcp/refresh`、`/fs/write`。

链路进度流：前端用

```js
const es = new EventSource("http://127.0.0.1:7420/events?tool=chain.stream&mode=all&run=runs/drone");
es.onmessage = e => renderLine(e.data);          // 日志行
es.addEventListener("done", () => pollOnce());   // 跑完再拉一次 chain.state
```

`chain.stream` 的契约是 `{offset, lines:[...], running}`：内核只推完整行，
`running=false` 时发 `event: done`。

前端接法（`ui/app/index.html` 已接入，未连上时回退到内联快照）：

```js
const r = await fetch("http://127.0.0.1:7420/bench?case=BC-03");
const { ok, data } = await r.json();
```

已用无头 Edge 实测 `file://` 页面跨源读取 `http://127.0.0.1:7420`：`/health`、`/gates`、`/bench`、`/scene`、`/exec` 全部 200。
状态栏会显示「内核 · 62 工具」（37 内建 + 25 插件）；连不上就显示「内核 · 未连接」，界面继续用内联快照，不阻塞。

---

## 3.5 agent 运行时（模型 + 工具循环）

### 配置

模型配置**不放在项目里**，按优先级落到：

1. `%LOCALAPPDATA%\yuheng\agent.json`（正常运行时）
2. `%TEMP%\yuheng\agent.json`（用户目录没权限时）
3. `config/agent.json`（老版本位置，只兼容读取）

```json
{ "base_url": "http://127.0.0.1:8090/v1",
  "model": "coder3b", "max_tokens": 512 }
```

- 本地地址（127.0.0.1 / localhost）**不需要 api_key**，也不会发 Authorization 头；
- 云端 key 只存上面这个文件，读接口一律回掩码（`sk-…1234`），日志不打印；
- 前端不再把 key 写 localStorage，输入框保存后立即清空。

### 模型列表

`agent.models` 依次试 `{base}/models`、`{base}/v1/models`、`{base}/api/tags`，
返回 `{base_url,local,source,count,models:[{id}]}`。设置弹窗里的「刷新模型列表」
就是拉它，填进 `datalist`，也能手填。

### 本地模型（实测）

本机 `D:\AI` 有 llama.cpp + gguf，直接用：

```bat
D:\AI\tools\llama-vulkan\llama-server.exe ^
  -m D:\AI\models\llm\coder3b\qwen2.5-coder-3b-instruct-q4_k_m.gguf ^
  -ngl 0 -c 8192 --host 127.0.0.1 --port 8090 --jinja --alias coder3b
```

然后在设置里填 `http://127.0.0.1:8090/v1` + `coder3b` 即可。也可以填
`http://127.0.0.1:8080/v1` + `auto` 接 Ling Router（它没有 `/models`，列表要手填）。

小模型兼容（3B / 0.6B）：

- 它们不会按 OpenAI 的 `tool_calls` 回，而是把调用写成 ```json {"name":...}``` 文本，
  内核会把这种文本解析成真正的工具调用再执行；
- 本地地址自动切**精简工具集**（内建 + 插件共 8 个 lite 工具），否则几十个工具的 schema 会把 3B 淹掉；
- 提供结论级的 `gate.brief`（只回哪几道没过），3B 实测 11s 正确答出「G6 没过」；
- 模型没调任何工具就下结论时，返回 `verified:false`，前端在气泡下标「这句没调工具，没有文件依据」。

### 循环

```
user → 模型（带 tools schema）→ tool_calls → 执行 tools::call → 结果回灌 → 再问 → 文字结论
```

- `tools schema` 直接从动态注册表（内建 + 插件）生成，不需要另写一份 prompt；
  小模型（本地 3B 及以下）只给 `lite` 工具；
- 每轮最多 `max_steps` 次工具调用（默认 6，上限 12）；
- 只读工具直接跑；`writes_fs` / `executes` **先挂起**，返回 `status:"need_confirm"` +
  `pending:{name,args,safety,reason}`，前端弹确认卡；
- 批准后同一会话内同名工具不再重复询问，拒绝则把「用户拒绝」写回对话让模型换方案；
- 会话落盘 `runs/agent/<session>.json`（完整 messages + approved + pending），
  这就是多轮上下文与记忆；`runs/agent/trace.jsonl` 追加每次工具结果；
- token 用量：每次模型调用写一条 `token_usage`（项目 / 会话 / 模型 / 路由 / prompt / completion），
  服务端回了 `usage` 就直接采信，没回就按字符估算并标 `estimate`；
  单轮结果里带 `usage:{turn,session,model}`，历史汇总用 `yuheng agent usage [--session main]`
  或 `GET /agent/usage`；
- `agent.memory` 另存不随会话滚动的长期笔记。

### 前端闸门

`ui/app/index.html` 的对话框走 `POST /agent/run`，把 `steps` 逐条列出来（工具名 + 结果摘要），
`need_confirm` 时渲染「批准执行 / 拒绝」按钮。内核没连上才退回关键词回复，并明确标注没查文件。

---

## 4. 3D 试验台设计

目标：不只显示一个转动的模型，而是把**可 3D 化的链路**放进同一个三维场景里跑，并把数据落到可读的探针上。

### 4.1 场景数据契约（`bench.scene`，已实现）

`yuheng-drone bench --scene` / `GET /scene` 把 `bench_report.json`（判据、残差、预测值）与
`bench_cases.json`（公开几何参数 + 出处）按 `id` 关联，输出 7 个场景：

```json
{
  "schema": "yuheng/bench-scene@1",
  "source": { "bench_report": "...", "bench_cases": "..." },
  "count": 7,
  "scenes": [
    {
      "id": "BC-01",
      "title": "APC 10x4.7SF 两叶慢飞桨",
      "kind": "rotor",
      "model": "bemt_static",
      "tier": "validation",
      "max_abs_residual_pct": 38.69,
      "units": "mm",
      "geometry_note": "几何尺寸仅用于可视化；受力与判据全部来自 bench_report/reference，未在此重算",
      "camera": { "yaw": 0.62, "pitch": 0.3, "distance": 0.5334 },
      "params": [
        { "key": "diameter_in", "value": 10, "unit": "in", "source": "桨型命名 10x4.7（UIUC PropDB）" }
      ],
      "nodes": [
        { "id": "prop", "label": "10.0x4.7", "primitive": "blade_set", "blades": 2,
          "radius_mm": 127, "pitch_in": 4.7, "pitch_mm": 119.38,
          "transform": { "pos": [0, 9, 0] }, "material": { "base_color": "#8ed2f0" } }
      ],
      "motion": [ { "node": "prop", "channel": "spin", "axis": "y", "rpm": 4029 } ],
      "probes": [ { "id": "meas_thrust_n", "label": "推力", "unit": "N", "value": 2.6624 } ],
      "checks": [ { "id": "BC-01-ct-nominal", "status": "fail", "residual_pct": -22.96, "tol_pct": 15 } ]
    }
  ]
}
```

四种 `kind` 的节点与运动：

| kind | 节点 | motion |
|---|---|---|
| `rotor` | 桨毂（圆柱）、桨叶组（`blade_set`，半径来自型号英寸）、电机轴 | `spin`，rpm 取 `predicted.rpm` |
| `bolt` | 六角头（`hex_prism`，对边 1.5d）、螺杆、螺母 | `screw`，pitch 取 `pitch_mm` |
| `spring` | 簧身（`helix`，线径/中径/圈数/压并长度）、上下座 | `compress`，20% 行程，上限压并长度 |
| `leadscrew` | 丝杠（`thread`，lead/头数）、螺母环 | `spin` + `advance_mm_per_rev` |

`checks` 只保留 id 以案例号为前缀的判据，字段与报告一致（`value/limit/status/residual_pct/tol_pct/source`），
所以 3D 里的每个数字都能追到 `bench_report` 与 `bench_cases` 的出处，前端不自己算物理。

### 4.2 哪些链路可以进 3D

| 链路 | 3D 表达 | 数据来源 | 探针 |
|---|---|---|---|
| 气动 / 螺旋桨（BC-01/02/03） | 桨叶旋转、转速与推力联动 | `bench_report.cases[].predicted` | CT / CP / FM / 残差 |
| 紧固件（BC-04） | 螺栓拉伸、预紧位移 | `predicted.as_mm2/fp_kn/fm_kn` | 应力面积 / 保证载荷 |
| 弹簧（BC-05） | 螺旋压缩、压并长度 | `predicted.k_n_per_mm/index` | 刚度 / 旋绕比 / 残差 |
| 丝杠（BC-06/07） | 丝杠旋转 + 螺母平移 | `predicted.torque_nm` | 扭矩 / 效率 |
| 整机装配 | 29 部位按 `asset.json` 摆放，可爆炸 | `deliverables/drone3d/asset.json` | 部位数 / 三角面 |
| 模态 / FEA | 色带位移场 | `fea_report.json` / `fem_report.json` | 一阶频率 / 最大应力 |
| CFD | 流线粒子 | `cfd_report.json` | 压差 / 升阻比 |

### 4.3 渲染侧约定（前端 canvas）

- 场景投影继续用现有 `project()`，单位统一为「模型单位」，探针只用数值，不参与投影；
- `motion` 只驱动变换，不改变探针数值，避免「动画把数据带跑」；
- 每个 `check` 在 HUD 上给出 `value / limit / pass`，并标注 `measured=false`；
- 场景切换只换 `nodes/motion/probes`，渲染循环不重建。

### 4.4 链路进度条数据契约

`chain_report.json` + `gates/index.json` 已经足够，不需要新造状态：

```json
{
  "chain": [
    { "id": "G7", "name": "功能闭环与变更", "status": "pass", "severity": "hard" },
    { "id": "G8", "name": "实现方案", "status": "pass", "severity": "hard" }
  ],
  "progress": { "done": 7, "total": 7, "percent": 100 },
  "current": null,
  "counts": { "gates": 14, "pass": 14, "fail": 0 }
}
```

运行中时由 agent 循环推送事件：

```json
{ "event": "gate.start", "gate": "G10", "tool": "chain.audit", "at": 1765... }
{ "event": "gate.log",   "gate": "G10", "line": "route coverage 133/141" }
{ "event": "gate.end",   "gate": "G10", "status": "pass", "elapsed_ms": 18240 }
```

进度条不自己算百分比，只消费 `gate.end` 计数；断线重连时用 `/gates` 拉一次全量快照。

---

## 5. 还没做的

1. 事件流式：`agent.run` 现在是「跑完才回」，长任务应改成 SSE 逐条推 `step`；
2. 上下文压缩：会话 messages 一直涨，还没做按 token 截断或摘要；
3. STEP 导出：`step_export.py` 需要 `split/`、`spec`、`engineering` 上游输入，本项目还没有；
4. SQLite 会话与工具调用索引；
5. Tauri 壳：`invoke` 直连 Rust，不再走 HTTP。
