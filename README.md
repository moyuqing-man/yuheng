# 玉衡 YUHENG · 属于你自己的工程 Agent

> 属于你自己的工程 Agent——不隶属于任何组织或平台，装在自己电脑上、数据留在本机：
> 把需求与资料编译成**可制造、可验证、可改版**的工程资产；
> 个人助手派活，工程 Agent 执行，所有门禁结论都能回到真实报告文件；不知道的事才联网去查。
>
> 英文名 **YUHENG**，内部标识 `yuheng`。样件名 `Gauss-9`、`Luma`、`bike-hook` 等保留为演示样件，不再充当产品名；已移除的无人机样件不再作为默认演示数据。
>
> 源码仓库：<https://github.com/moyuqing-man/yuheng>

---

## 1. 定位与三条边界

- **单人单机**：所有会话、建议、卡片、产出都落本地（项目目录 + `%LOCALAPPDATA%\yuheng`），无账号、无云同步、无遥测。
- **团队可选**：不假装请了一群员工；「团队」是可选的多种角色/多模型视角（≥2 条模型路由时才启用），单模型默认个人模式。
- **助手只建议**：助手负责建议、提醒、准备路线；**任何写盘 / 执行仍走确认闸门**，不擅自行动。

语言模型 / 语音能力一律外置（HTTP 或 sidecar 插件），内核保持零第三方依赖、零权重；未配置模型时界面进入**只读浏览模式**。
详见 [ADR-模型接入](docs/ADR-模型接入.md)。

## 2. 架构

```
┌──────────────────────────────────────────────────────────────┐
│  ui/app（零依赖前端，内核托管于 http://127.0.0.1:7420/）       │
│  验证台 3D · 门禁看板 · 仿真/实测报告 · 资产库 · 技能 · 对话    │
└───────────────────────────┬──────────────────────────────────┘
                            │ HTTP / JSON / SSE（仅 127.0.0.1）
┌───────────────────────────▼──────────────────────────────────┐
│  yuheng.exe（Rust 内核，零第三方依赖）                         │
│  agent 循环 / 工具注册表 / 技能编排 / SQLite / 审计 / RAG / MCP │
└───────────────┬───────────────────────────┬──────────────────┘
                │ describe + call           │ HTTP / stdio
┌───────────────▼───────────────┐  ┌────────▼─────────────────┐
│ yuheng-drone.exe（领域插件）   │  │ 外部模型（可选，外置）     │
│ 门禁 / 试验台 / 仿真 / 链路审计 │  │ llama-server 或 OpenAI 兼容│
└───────────────┬───────────────┘  └──────────────────────────┘
                │ Python 进程桥（可选，跑链路/重建 3D 时）
┌───────────────▼──────────────────────────────────────────────┐
│ chain/ · engine/skills/ · deliverables/ · output/ · fixtures/ │
└──────────────────────────────────────────────────────────────┘
```

内核只做四件事：agent 循环、工具注册表（内建 + 插件）、HTTP 服务、CLI；领域能力由 `yuheng-*.exe` 插件提供。
内核与插件说明见 [yuheng-daemon/README.md](yuheng-daemon/README.md)。

## 3. 快速开始

### 路线 A：从发布包启动（推荐评委 / 换机器）

1. 解压 `dist/Yuheng-<ver>-win64.zip` 到任意空目录（包内自带 `yuheng.exe`、`yuheng-drone.exe`、`玉衡.exe`、`ui/`、`chain/`、`fixtures/demo/`）。
2. 双击 `玉衡.exe`（无命令行窗口、常驻托盘）或运行 `start.cmd`。
3. 浏览器自动打开 `http://127.0.0.1:7420/`。

> 发布包带有 `fixtures/`：页面回退数据主要来自 `fixtures/demo/`（如 `fixtures/demo/deliverables/bike-hook`），另有少量小型测试/链路夹具（`fixtures/graph/`、`fixtures/intake/`、`fixtures/whole_first/`）；已移除的无人机样件/测试残留不再随包分发。未使用 `pack.ps1 -WithData` 时，不包含开发仓库本地的完整 `deliverables/`、`output/`。页面数据较少不代表开发仓库中的文件丢失；需要完整本地样件时，请使用开发仓库或 `-WithData` 包。
> 不装 Rust / Python 也能浏览当前工作区已有数据；当前工作区没有门禁/资产/仿真报告时，界面会显示“当前工作区暂无…”并提示刷新或切换/新建工作区，**不会悄悄回退到已删除的 fixtures 演示样件**。返回结果里的 `source` 始终标注真实来源（`workspace` / `empty`）。
> 只有「跑链路 / 线稿 / 重建 3D / STEP / 重新审计」这些步骤才需要 Python；门禁、3D 预览和报告浏览不需要。核心标准库脚本可按自身依赖支持 Python 3.10+，但当前完整锁中的 numpy/scipy/shapely 要求 3.11；线稿/建模的轻量锁已在 **64 位 Python 3.11** 做干净 venv 验证，STEP 仅以 3.11 为兼容基线、OCP/STEP 功能未完成干净端到端验证，3.12+ 需逐版本验证，不能笼统视为“3.10+ 全部可用”。

### 依赖获取：llama.cpp 与 GGUF 模型（可选）

玉衡**默认不自动下载任何东西**：装好就能浏览工作区已有数据。想用本机模型时，有两条路：

1. **用你自己已经装好的**（推荐）：设置 `YUHENG_LLAMA` 指向 `llama-server.exe`，把 `.gguf` 放进 `<项目>/models`，界面「模型」→「添加本地模型」会自动扫到；也可以用 `MODELS_DIR` 指定别的模型目录。
2. **让玉衡帮你下**：界面上点「添加本地模型」→「找不到依赖？自动获取」，或在命令行执行：

```powershell
.\yuheng-daemon\target\release\yuheng.exe tool deps.catalog                 # 只读：本机现状 + 可下载清单
.\yuheng-daemon\target\release\yuheng.exe tool deps.fetch --id llama-win-vulkan --yes
.\yuheng-daemon\target\release\yuheng.exe tool deps.fetch --id gguf-qwen25-coder-3b --yes
```

`deps.fetch` 是执行类工具，**永远需要人工批准**，并且：

- **多源兜底**：每个条目带多个下载源（GitHub 官方 → `gh-proxy` 代理；模型走 `hf-mirror` → `huggingface`），前一个失败自动换下一个，返回里如实写明每个源的成败与最终用了哪个。
- **不静默落盘**：先下到 `.part`，完整后再改名；llama 包用 `tar -tf` 验证可读再解压，GGUF 校验文件头必须是 `GGUF` 且体积合理，坏包不会留在目录里。
- **不谎报校验**：当前只做「包可读 / 文件头正确」级校验，返回固定标 `sha256_verified=false`，需要逐字节复核请自己跑 `certutil -hashfile <file> SHA256`。
- **只写项目目录**：落到 `<项目>/tools/llama` 与 `<项目>/models`，不改系统 `PATH`、不装全局环境、不碰注册表。
- 日志在 `%LOCALAPPDATA%\yuheng\logs\deps-fetch.log`（只记 id / 源 / 字节数 / 目标路径）。

实测参考（本机 AMD Radeon RX 7600M XT + Vulkan 预编译包）：`Qwen2.5-Coder-3B-Instruct Q4_K_M` 约 48 tok/s，`-7B Q4_K_M` 约 9 tok/s（CPU 仅 4.4 tok/s，说明 Vulkan 确实生效，只是 8GB 移动卡上 7B 偏慢）。

### Python 可选环境（WP12）

唯一引导入口是 `scripts/setup_py_env.ps1`。它优先用 `py -3.11` 创建项目 `.venv`，不会自动下载 Python，也不会卸载或升级系统 Python 包：

```powershell
# 只跑线稿/图像：numpy + opencv-contrib-python + pillow，避免 OCP/VTK
powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Scenario lineart

# 3D 网格：numpy + pillow + scipy（OpenCV 仅可选增强）
powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Scenario model3d

# 生产 STEP：额外安装 OCP，依赖较大；full = lineart + model3d + step
powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Scenario full

# 只跑标准库脚本；3.10+ 可用于 core，不安装第三方包
powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Scenario core -Python 3.10

# 已有解释器/自定义 venv；3.12+ 信息性检查必须显式允许，不代表已验证支持
powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Interpreter D:\Python311\python.exe
powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1 -Scenario lineart -AllowUnverified
```

daemon、`start.cmd` 与 doctor 的解释器顺序为 `YUHENG_PYTHON` → 当前项目根 `.venv` → `python` / `py -3` / `python3`。也可直接运行：

```powershell
.venv\Scripts\python -m pip check
.venv\Scripts\python chain\env_lock.py --strict --profile lineart
.venv\Scripts\python chain\env_lock.py --profile full --skip-import  # 元数据报告，不冒充 import 验证
```

OpenCV 只保留 `opencv-contrib-python`：`abstract_lineart.py` 使用 `cv2.ximgproc.thinning`，不能直接换成 headless；现有脚本主要用 `imread/imwrite`，没有依赖 `imshow`，如以后需要 highgui 窗口再单独评估 GUI 分发。`opencv-python`、`opencv-python-headless`、`opencv-contrib-python-headless` 与 contrib GUI 版共享 `cv2`，若 doctor/env_lock 报告多个分发，请新建或重建 venv，不要在原环境逐个覆盖。项目不会擅自卸载全局冲突包。`--profile` 可选 `full|lineart|model3d|step|core`，默认 `full`；`--strict` 只阻塞所选场景，JSON 同时列出其他场景的 `unmet` / `not_checked` / `unverified`。所有 profile（含 `core`）的 strict 都要求锁文件可读且无损坏行；`core` 不要求第三方包条目，其余场景还要求所选场景每个依赖都有精确 `==` 条目，不会再用内置版本掩盖缺锁。

**验证边界：** Python 3.11 是线稿/建模/STEP 锁的版本兼容基线，不等于所有功能均完成端到端验证。OCP/STEP 目前只做包版本和 `import OCP` 级检查，报告固定标记 `functional_verified=false`、`validation=import-only/not-clean-verified`；尚未在干净 venv 验证 OCP/VTK 安装，也未在本轮执行并核对真实 STEP 导出、回读、圆角或 AP242 PMI。当前全局 Python 3.11 曾确认可导入 OCP，但该证据不能外推为干净环境或 STEP 生产链通过。CI 的 OCP 可选作业也只做安装/导入 smoke，不声称 STEP E2E。

### 路线 B：从仓库构建

前置：Rust stable（`x86_64-pc-windows-msvc`）；Python 仅高级链路脚本需要（核心标准库脚本可按依赖使用 3.10+，线稿/建模推荐并已在 3.11 验证轻量锁；STEP 的 Python 3.11 仅为兼容基线，OCP/STEP 功能尚未做干净端到端验证），Node（前端语法检查）。

```powershell
# 1) 构建内核 + 领域插件（同时跑测试）
cd yuheng-daemon
powershell -ExecutionPolicy Bypass -File .\build.ps1
# 或裸 cargo：cargo build --release --locked ; cargo test --locked

# 2) 回到仓库根，启动（生成 runs\yuheng.db，并打开界面）
cd ..
.\start.cmd
```

### 启动 root、数据库与数据口径

- `start.cmd` 和桌面启动器都优先把 `YUHENG_DB` 设为**所选项目根**下的 `runs\yuheng.db`，不是只写 `%LOCALAPPDATA%\yuheng`。启动前会实际测试目录可写性；项目 `runs\` 不可写时，依次回退到 `%LOCALAPPDATA%\yuheng\yuheng.db`、`%TEMP%\yuheng\yuheng.db`，并显示/提示实际回退路径。`start.cmd` 通过唯一临时探测目录及其中文件验证可写性，Launcher 通过唯一临时探测文件验证；二者都不移动、删除或合并现有数据库。
- 直接运行 `yuheng.exe` 而未设置 `YUHENG_DB` 时，内核只按环境变量选择一次默认位置：通常为 `%LOCALAPPDATA%\yuheng\yuheng.db`，该变量缺失时才改用 `%TEMP%\yuheng\yuheng.db`。**这不是“先尝试打开 LOCALAPPDATA，失败后自动重试 TEMP”**；若选定路径存在但数据库无法创建/打开，会返回数据库错误，不会自动换路径。要让命令行与启动器完全一致，请自行设置 `YUHENG_DB=<项目根>\runs\yuheng.db`。
- 桌面启动器从 exe 目录向上收集含 `ui\app\index.html` 的候选：普通目录中，在最近的**任一已标记候选**（标记为 `.git`、`yuheng-daemon`、`deliverables/`、`output/`）处停止，不让更远的高分祖先越过它；所有候选都无标记时保留最近 UI 回退。候选位于 `yuheng-daemon\target` 等构建输出内时会被降级，优先**最近的已标记非构建开发祖先**，不让更外层仓库的更高评分越过嵌套源码根。`dist\stage` 与近层 `start.cmd` 仍构成发布硬边界，不会因父目录是开发仓库而跳回仓库根。
- 启动后可匿名读取 `http://127.0.0.1:7420/health`，核对 `root`、`server_root`、`project_root`、`ui_root`、`db_path`。`db`/`db_available` 表示当前 SQLite 能打开并开启短暂写事务（不修改业务数据），`db_sqlite_available` 仅表示系统 SQLite 库可加载；`schema_version` 是 SQLite `PRAGMA user_version`，当前未设置迁移版本时如实为 `0`，不是伪造的应用 schema 版本；读取失败时为 `null` 并另给 `schema_version_error`，不会折叠成 0。`active_project` 为含 `slug/name/root/root_exists/root_missing` 的对象或 `null`，并保留 `project`/`project_name` 旧字段；活动根目录不存在时顶层与对象内的 `root_missing=true`、`root_exists=false`。数据库查询失败时另给 `degraded=true` 和脱敏 `storage_error`（不含连接串、Key 或完整 SQL）；此时空数组不代表“没有项目/模型”。数据库路径仍可从 `project.list`（HTTP `/projects`）的 `data.db_path` 与 `setup.state`（HTTP `/setup`）的 `data.db.path` 读取；旧版本文档中的“当前 `/health` 尚未提供 `db_path`”仅适用于 WP0.F 之前，现已由 `/health.db_path` 提供。`project.current`（HTTP `/project`）也返回根状态、可选 `projects` 列表；`project.list`、`setup.state`、`model.routes` 与 `agent.config` 以 `degraded`、`projects_known`、`routes_known` 或明确 `db` 错误区分空数据和存储故障。
- `YUHENG_CONFIG_DIR`（等价 `YUHENG_USER_DIR`，前者优先）统一覆盖 `agent.json`、`channels.json`、`secrets.dat`、panic 日志等用户配置/凭据目录；`YUHENG_SECRETS_PATH` 仍可单独覆盖密钥文件，`YUHENG_DB` **只隔离数据库**。显式配置覆盖后不会读取真实 `%LOCALAPPDATA%\yuheng` 或旧品牌用户目录，也不回退项目内 `config/agent.json`；旧用户目录迁移会跳过用户配置复制，但项目旧状态目录/项目内旧库迁移仍执行。此变量只做路径隔离，不绕过 OS 文件权限，也不是加密；`secrets.dat` 仍使用 Windows DPAPI。测试/e2e 应同时设置 `YUHENG_CONFIG_DIR` 与临时 `YUHENG_DB`（现有隔离启动器还会设置临时 `LOCALAPPDATA`/`TEMP` 和 `YUHENG_SECRETS_PATH`）。
- 数据库维护使用标准库工具（不会读取/打印消息正文或 API Key）：

```powershell
python tools/db_maintenance.py --db runs/yuheng.db --list
python tools/db_maintenance.py --db runs/yuheng.db --check
python tools/db_maintenance.py --db runs/yuheng.db --backup --out runs/db-backup/manual
python tools/db_maintenance.py --db runs/yuheng.db --cleanup-test-projects            # dry-run
python tools/db_maintenance.py --db runs/yuheng.db --cleanup-test-projects --apply    # 先强制备份，再事务删除
```

  未传 `--db` 时依次使用 `YUHENG_DB`、`%LOCALAPPDATA%\yuheng\yuheng.db`、`%TEMP%\yuheng\yuheng.db`。`--list` 统计各项目 sessions/messages/tool_runs/token_usage 和根目录是否存在，可用 `--project-root` 限定、`--json` 输出；缺表显示 `unknown`/跳过。`--backup` 使用 Python sqlite3 Backup API（WAL 安全），默认写到 `runs/db-backup/<timestamp>/yuheng.db` 并执行 `PRAGMA integrity_check`。清理仅允许 slug `drone-a`、`shell`，默认只打印待删表和行数；`--apply` 没有跳过备份选项，按已核实的项目关联表先子后父在一个事务中删除并保留 `workspace` 及其他项目；默认发现其他项目存在 sessions/messages/其他真实活动时会中止，核对后如确认只删白名单，可显式加 `--confirm-other-activity`（其他项目数据仍保留）。发现未知 `project_slug` 表、孤儿项目数据、无法确认的关联，或 outbox 的 decision/channel 任一端为孤儿、两端项目不一致/非本次白名单时，即使加确认参数也会停止。存在 `workspace` 时把 `active_project` 设为它；不存在时不凭空创建，保留原值并报告需人工切换。**只删除数据库记录，不删除项目目录文件，也不删除/重建整个数据库。** 真实库清理前应停止正在写入的玉衡进程并先单独备份。

命令行直接用：

```powershell
.\yuheng-daemon\target\release\yuheng.exe doctor          # 内核自检：工具数 / 插件 / Python
.\yuheng-daemon\target\release\yuheng.exe tools           # 工具注册表（内建 + 插件）
.\yuheng-daemon\target\release\yuheng.exe tool gate.brief # 领域工具也从同一入口调
.\yuheng-daemon\target\release\yuheng-drone.exe projects    # 列出当前工作区 deliverables 下的交付包
.\yuheng-daemon\target\release\yuheng-drone.exe gates --project <交付包名>
```

> 清理已移除的无人机样件/测试残留（默认 dry-run，`--apply` 先备份并写 manifest，可按 manifest 恢复）：

```powershell
python tools/cleanup_drone_data.py --scope app --dry-run
python tools/cleanup_drone_data.py --scope app --apply --backup runs/cleanup-backup
python tools/cleanup_drone_data.py --scope all-generated --include-work --dry-run
python tools/cleanup_drone_data.py --restore runs/cleanup-backup/manifest.json
```

### 打包发布

```powershell
powershell -ExecutionPolicy Bypass -File pack.ps1            # 程序包 + fixtures 演示数据
powershell -ExecutionPolicy Bypass -File pack.ps1 -WithData  # 额外带上本地 deliverables/output
```

产物：`dist/Yuheng-<ver>-win64.zip`、`.sha256`、`.sizes.txt`（体积清单与内核 ≤5MB 预算校验）。

### 自检命令

```powershell
python tools/check_brand.py --tracked     # 旧品牌防回流
python tools/check_weights.py             # 无模型权重入仓 / 内核体积守卫
python tools/smoke_serve.py               # 启动冒烟：仅公开 /health + GET /
python tools/http_security_smoke.py       # 隔离真实 exe：有效路由双向鉴权 + 默认拒绝矩阵
python tools/http_security_smoke.py --base-url http://127.0.0.1:PORT  # 默认只读/非拥有模式
python tools/http_security_smoke.py --base-url http://127.0.0.1:PORT --allow-nonisolated-writes  # 仅限已确认隔离实例的完整检查
python -m pytest tools/tests/test_http_security.py -q  # 离线 Python 分类/桩测试，不替代真实 exe 冒烟
python tools/gen_status.py                # 重生成 docs/STATUS.md（实时代码/门禁统计）
python tools/export_snapshot.py           # 导出离线演示快照页（无需起服务）
```

### 本地 HTTP 授权边界

主端口只监听 `127.0.0.1`。GET 采用**默认需会话**，不再因为工具标记为 ReadOnly 就允许匿名 HTTP 读取。浏览器首次打开同源 `GET /` 后，服务端通过 `HttpOnly; SameSite=Strict` Cookie 下发随机会话令牌；同源 `fetch`、下载和 EventSource 会自动携带。**需会话的 API 同时校验同源 Origin / Sec-Fetch-Site**，跨源只读 API 请求与所有跨源 POST 均拒绝；公开 `/health`、`/tools` 和静态 UI 为允许匿名探测/加载，不做 Origin 拦截。POST 仍需独立的一次性审批令牌或命中显式自动审批规则，外部通道回调和签名 Webhook 继续使用各自的签名、时间窗、状态与幂等校验。

匿名公开的 GET **仅限**以下不包含当前工作区工程数据、会话、配置或审计内容的入口：

| 路径 | 理由 |
|---|---|
| `/` | 主 UI 入口，同时负责下发会话 Cookie |
| `/health` | 存活检查；含版本、工具数量、启动 root、活动项目标识/名称等本机运行元信息，但不返回工程内容、会话消息或密钥 |
| `/tools` | 工具名称、参数与安全级别的注册表元信息，不执行工具、不读取工程文件；可能暴露已安装插件名称 |
| `/favicon.ico`、`/manifest.webmanifest`、`/sw.js`、`/icon.svg` | 明确的浏览器/PWA 外壳；文件不存在时按原逻辑返回 404/204 |
| `/m`、`/m/`、`/m/*`（不含 `/m/api/*`） | 手机 PWA 静态页面与图标；`/m/api/*` 不属于公开项。独立手机 LAN 端口的 `/m/api/ping` 仅返回服务名，卡片仍需设备令牌 |
| `/ui/*` | 主 UI 脚本、样式和本地化 three.js 等静态资源；不含 `deliverables/`、`output/` 或项目源码目录 |

其余 GET 均需会话，包括但不限于：`/exec`（含 `fs.read/list/search`）、`/audit*`、`/sessions*`、`/agent/config`、`/rag/*`、`/mailbox*`、`/msg.list`、`/team*`、`/project*`、`/backup*`、`/approvals*`、`/doctor`、`/model/routes`、`/models/routes`、`/setup`、`/skills`、`/plugin/*`、`/assets`、`/asset*`、`/gates*`、`/bench*`、`/scene*`、`/chain/*`、`/connectors*`、`/pricing/*`、`/notifications*`、`/m/api/*`，以及 `/deliverables/*`、`/output/*`、`/fixtures/*` 等工程数据静态文件。`asset.list`、`gates.open`、`bench.report` 即使只读取 fixtures 也不单独匿名开放，因为它们同样可指向当前工作区；没有匿名的工程数据例外。

| 类别 | 接口与凭证 |
|---|---|
| 公开 | 仅上表的健康检查、工具元信息和静态 UI 外壳 |
| 需会话 | 其余 GET，以及 `/approval/issue`、通知已读/设置、审批规则、连接器/采购管理等 POST；统一校验同源与 HttpOnly Cookie |
| 需一次性审批 | `/agent/stream?approve=1` 及所有写/执行工具 POST（如 `/fs/write`、`/backup/restore`）；会话之外还必须提交绑定工具和参数摘要、短期一次性的 approval id，或命中显式自动审批规则。`confirm=1` 不是审批凭证 |

本机脚本若使用 HTTP，应先 GET `/` 并把 Cookie 保存在内存或权限受限的 cookie jar（例如 curl `-c/-b`），不要把长期会话 token 放进 URL query、命令行参数或日志：

```powershell
$jar = Join-Path $env:TEMP "yuheng-http.cookies"
curl.exe -sS -c $jar http://127.0.0.1:7420/ -o NUL
curl.exe -sS -b $jar "http://127.0.0.1:7420/sessions"
Remove-Item $jar
```

cookie jar 等同于本机会话凭证，应放在临时目录并在用完后删除。现有 CLI（如 `yuheng tool fs.list ...`、`yuheng tool session.list`、`yuheng projects`）是进程内直接调用工具，不需要 HTTP token，也不要为此把 token 写入命令行。手机独立 LAN 端口的 `/m/api/cards` 要求配对后的设备令牌，令牌只接受 `X-Device-Token` 请求头；6 位配对码和一次性签名链接继续走独立的一次性流程。

`serve --ui-root DIR`（或仅用于测试/便携模式的 `YUHENG_UI_ROOT`）可把静态 UI 根与 `--root` 项目/工具根分开；`/health` 的 `root`、`server_root`/`ui_root` 分别报告二者。`tools/smoke_serve.py` 使用该参数加载仓库 UI，同时把项目根、DB、配置/用户目录、TEMP 和密钥路径全部隔离到临时目录。Python `tools/tests/test_http_security.py` 只验证分类镜像和脚本 CookieJar 流程；真实 Rust 路由的双向验证以 `tools/http_security_smoke.py` 对实际 exe 的检查为准，其中不存在路径的匿名 403 仅属于默认拒绝矩阵，不算有效接口验证。`--base-url` 默认是非拥有只读模式：跳过可能自动刷新的 `/mcp/servers`、可能检查外部状态的 `/doctor`、连接器/采购管理 GET 以及所有 POST 负例，只保留匿名 GET、Cookie GET 和无状态畸形解析；完整检查需使用自有 `--exe` 临时实例，或对已确认隔离的外部实例显式传 `--allow-nonisolated-writes`。连接器坏 JSON 负例只使用不存在的 id。`--port` 被占用时会直接失败，且临时实例只有在 `/health` 的 root/project_root/server_root/ui_root 全部匹配本次临时目录时才会开始检查，避免误测已有 daemon。

### HTTP  framing、大小与 panic 日志

主端口和独立手机 LAN 端口共用严格请求解析：请求行与全部 header 合计最多 **64KiB**，整个请求 body 最多 **48MiB**；请求行/header 的 I/O 超时与阶段截止时间为 **15 秒**，body 读取为 **60 秒**（兼容手机慢网音频上传），响应写入超时 30 秒。格式错误、非法 UTF-8、重复/负数 Content-Length、提前 EOF 返回 **400**；body 超限返回 **413**；header/请求行超限返回 **431**；读取超时返回 **408**，所有错误响应均带 `Connection: close`。deadline 在每次读取完成及 header/body 阶段结束时都会检查。body 缓冲区初始最多 8KiB，之后只随实际读取增长，**不会按 Content-Length 预先分配最多 48MiB**，因此只声明大长度而不发送 body 的空头连接不会直接放大内存。当前不支持 chunked，`Transfer-Encoding` 与 `Content-Length` 同时出现也直接拒绝，不接受模糊 framing。非空的核心管理/工具 POST body 必须是完整 JSON；连接器 `connect/test/revoke` 与 pricing 管理 POST 的非法 JSON 返回 400 `invalid_json` 且不进入业务；OAuth `callback` 和原始连接器 webhook 仍按各自协议处理。手机 LAN 端口同样校验 query 的百分号解码与 UTF-8。

48MiB 是 HTTP 传输总上限，不放宽业务限制：普通附件解码后 **24MiB**（base64 JSON 约 32MiB），语音解码后 **20MiB / 5 分钟**，插件 zip 解码后 **32MiB**（base64 JSON 约 42.7MiB）。query 中完整 `%xx` 解码后必须是合法 UTF-8；裸 `%` 保留为字面量。该上限已在错误响应与本文说明，避免把正常插件包或语音误杀。

全局 panic hook 依次尝试：

1. `YUHENG_CONFIG_DIR`（其次 `YUHENG_USER_DIR`）下 `logs/panic.log`；未设置覆盖时为 `%LOCALAPPDATA%\yuheng\logs\panic.log`；
2. 当前登记项目根的 `runs/panic.log`；
3. `%TEMP%\yuheng\panic.log`。

设置配置目录覆盖后，**不会**再尝试真实 `%LOCALAPPDATA%\yuheng`，因此隔离测试不会写真实用户目录。记录包含时间、线程名、源码位置，以及有限的静态 panic 类别和消息字符数；**不复制任何动态消息正文**，统一标记 `[panic message omitted: potentially sensitive]`，因此 query、Cookie、独立 token、x-api-key、Authorization、任意 JSON/请求 body 或恰好形似普通文本的 secret 都不会进入日志。每次写入后 flush + sync。release 继续保留 `panic = "abort"`：当前约 2.71MB，明显低于 5MB 预算，切到 unwind 可能增加体积且 `catch_unwind` 在 abort 下无效，因此不做无收益的大型实验；debug/unwind 下连接线程仍有 `catch_unwind` 最后边界，但不替代显式输入校验。

## 4. 三分钟演示路径

> 说明：仓库已移除无人机样件、测试残留与硬编码默认值；若当前工作区没有可用交付包/资产/仿真报告，界面按真实情况显示“当前工作区暂无…”，不虚构通过结论，也不回退到已删除的 fixtures。

1. **空状态与刷新/切换工作区**（默认页）：打开验证台/门禁/资产库，若当前工作区没有数据，会看到“当前工作区暂无…”提示与刷新/切换工作区入口；在设置或工作区弹窗可新建/切换工作区。
2. **通用验证台**：`engine/skills/product-chain/scripts/bench_cases.json` 保留通用公开物理基准（BC-01…BC-07：桨 / 螺栓 / 弹簧 / 丝杠）；在新工作区运行 `bench.check` / `bench.run` 生成真实 `bench_report.json` 后，验证台按报告文件渲染算例与判据（界面不重算物理）。
3. **门禁与报告**：当前工作区有唯一交付包时，`gate.brief` / `gates.open` 自动读取 `deliverables/<name>/gates/*.json`；有多个交付包时需显式指定 `project`，没有时返回明确 `no_project` 空结果。
4. **写操作确认**：在对话或技能页触发 `fs.write` 等写/执行工具时先挂起，界面弹「批准执行 / 拒绝」，批准后才执行并写审计。
5. **模型（可选）**：顶栏/对话区的「模型」按钮打开统一模型中心：本地模型可选 GGUF、GPU 设备与端口启动并检查；云端模型可选服务商、填 API Key、获取模型列表并添加；每个模型可配置上下文窗口/最大输出/自动上下文。不配置模型时顶部显示只读横幅，验证台/门禁/报告仍可浏览；模型配置、切换工作区、打开日志与只读导出始终可用。
6. **新手引导与评委模式**：首次打开会显示四步引导（可跳过，设置里可“重新打开新手引导”）；`?tour=judge` 打开“评委 3 分钟路径”（只跳转页面，不自动执行写操作）；`?demo=readonly` 启用只读演示模式（禁用写/执行与配置修改）。
7. **团队页与单模型多视角**：团队导航始终可见，零模型也可查看真实空状态与历史；执行类操作在零模型时被拒绝。两个不同模型（按 provider + model 去重，同模型换端口不算）可开启团队模式；单模型确认后可开启“同一模型多视角”（所有角色共用同一模型，能力有限）。
8. **离线快照（可选）**：`python tools/export_snapshot.py` 生成 `dist/snapshot/`；无数据时生成明确空状态快照，评委双击 `index.html` 即可离线看当前工作区门禁、固件证据、边界声明与版本哈希。

## 5. 目录地图

| 路径 | 内容 |
|---|---|
| `yuheng-daemon/` | Rust 内核 `yuheng.exe` + 领域插件 `yuheng-drone.exe`（零第三方依赖） |
| `engine/skills/` | 工程技能脚本（线稿/标注/建模/PCB/结构/工艺/产品链），随仓库提交 |
| `skills/` | 技能编排 JSON（`skills/*.json`，内置技能） |
| `chain/` | 链路审计、一门命令复跑、第三方声明、内容一致性检查 |
| `ui/app/` | 零构建原生 ES Modules 前端：`main.js` + `core/`（api/store/dom/format）+ `views/`（model-center）+ `templates/` + 外链 `styles/`；`app.js` 仅保留兼容 shim；Three.js 已本地化在 `ui/vendor/` |
| `fixtures/demo/` | 最小通用演示夹具（bike-hook 小样资产等；无人机样件与测试残留已移除，缺失时界面显示空状态） |
| `config/` | 术语表、MCP 配置、调度与团队配置 |
| `tools/` | 防回流/权重/冒烟/状态/快照/打包辅助脚本与桌面启动器 |
| `docs/` | 验收清单、ADR、状态页与历史归档 |
| `start.cmd` / `pack.ps1` | 一键启动 / 一键打包 |

仓库边界：只提交源码 + 约定文档 + 最小演示数据；`deliverables/`、`output/`、`work/`、`spec/`、`docs/{luma,gauss,atlas4,team,luma_chk}/` 等产出物与历史样件默认不入库（本地保留）。

## 6. 当前状态

实时统计见 [docs/STATUS.md](docs/STATUS.md)（由 `python tools/gen_status.py` 从真实文件生成）。
当前内核版本 `0.4.0`；CI 见 `.github/workflows/ci.yml`（品牌/权重守卫、Python 编译、前端语法、`cargo test --locked`、`cargo clippy`、release 构建、启动冒烟）。

## 7. 品牌迁移（玉衡 YUHENG）

- 产品与内部标识统一为 `玉衡 / YUHENG / yuheng`：`yuheng.exe`、`yuheng-drone.exe`、`yuheng-daemon`、`%LOCALAPPDATA%\yuheng`、`.yuheng/`、`yuheng.db`、`YUHENG_*`、`yuheng/skill@1`、`x-yuheng-*`、发布包 `Yuheng-<ver>-win64.zip`。
- **读端兼容 1 个版本**：旧环境变量、旧技能/插件协议、旧回调头、旧资产 `meshes.js` 全局名仍可读；**写端只写新值**。
- **首启迁移**：发现旧用户目录 / 旧状态目录 / 旧项目标记 / 旧数据库名时复制到新位置，旧数据不删。
- 旧字面量集中在 `yuheng-daemon/src/legacy.rs`；`python tools/check_brand.py --tracked` 防止旧名回流（白名单：`docs/总策划案_v1.md`、`docs/archive/` 历史归档、迁移 shim）。

## 8. 明确边界与声明

- 所有样件结论均为**工程估算与门禁复核**，未打样、未实测的项目按原报告 `pending` / `measured=false` 为准；不承诺可直接投产。
- 本项目不是武器系统，不提供任何武器设计、制造或使用指导；演示样件仅用于工程方法验证。
- 实验台只覆盖可通过标准基准、解析计算、公开数据复算验证的领域，不含 RANS/LES 全流场、全波电磁、暗室/风洞实测或商业求解器。
- 未配置模型时不发起任何网络请求；配置云端模型/通道后才会出网，密钥仅存本机、读接口只回掩码。

## 9. 许可与第三方

- 根 `LICENSE`：MIT；版权行 `Copyright (c) 2026 moyuqing-man`（GitHub 账号 `moyuqing-man`）。
- 根 `THIRD_PARTY.md`：按实际依赖列出随包分发（three.js r160 MIT 等）与可选外部依赖（numpy、opencv-contrib-python、Pillow、SciPy、cadquery-ocp、NetworkX、Shapely、Playwright 等），并说明未随包分发。
- 前端依赖：`ui/vendor/three/` 为本地化的 three.js（MIT），保留 `ui/vendor/three/LICENSE`；`pack.ps1` 会把 `LICENSE`、`THIRD_PARTY.md` 与 three.js 许可证复制到发布包根目录。
- 第三方技术声明：仍可用 `python chain/tech_declaration.py --help` 按交付产物生成声明；与 `THIRD_PARTY.md` 同步维护。
- 测试与自动化：`tests/contract/run_contract_snapshots.py` 校验 API schema 与脱敏快照；`npx playwright test` 运行隔离 e2e（浏览器二进制不随包）。
