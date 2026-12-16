# 玉衡 YUHENG · 个人自部署私有化工程 Agent 平台

> 装在自己电脑上、数据留在本机的工程 Agent：把需求与资料编译成**可制造、可验证、可改版**的工程资产；
> 个人助手派活，工程 Agent 执行，所有门禁结论都能回到真实报告文件。
>
> 英文名 **YUHENG**，内部标识 `yuheng`。样件名 `Atlas-4`、`Gauss-9`、`Luma`、`bike-hook` 保留为演示样件，不再充当产品名。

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

> 不装 Rust / Python 也能看验证台 3D、门禁与报告（自动回退到 `fixtures/demo/` 最小演示数据，返回结果里标注 `source: "fixtures/demo"`）。
> 只有「跑链路 / 重建 3D / 重新审计」这些步骤才需要本机 Python 3.10+。

### 路线 B：从仓库构建

前置：Rust stable（`x86_64-pc-windows-msvc`）；可选 Python 3.10+（链路脚本）、Node（前端语法检查）。

```powershell
# 1) 构建内核 + 领域插件（同时跑测试）
cd yuheng-daemon
powershell -ExecutionPolicy Bypass -File .\build.ps1
# 或裸 cargo：cargo build --release --locked ; cargo test --locked

# 2) 回到仓库根，启动（生成 runs\yuheng.db，并打开界面）
cd ..
.\start.cmd
```

命令行直接用：

```powershell
.\yuheng-daemon\target\release\yuheng.exe doctor          # 内核自检：工具数 / 插件 / Python
.\yuheng-daemon\target\release\yuheng.exe tools           # 工具注册表（内建 + 插件）
.\yuheng-daemon\target\release\yuheng.exe tool gate.brief # 领域工具也从同一入口调
.\yuheng-daemon\target\release\yuheng-drone.exe gates --project drone-product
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
python tools/smoke_serve.py               # 启动冒烟：/health + /tools + GET / 200
python tools/gen_status.py                # 重生成 docs/STATUS.md（实时代码/门禁统计）
python tools/export_snapshot.py           # 导出离线演示快照页（无需起服务）
```

## 4. 三分钟演示路径

1. **验证台**（默认页）：3D 试验台按真实 `bench_report.json` + `bench_cases.json` 渲染 7 个算例（桨 / 螺栓 / 弹簧 / 丝杠等），切到「资产库 → drone3d」看整机拆件网格与部位表。
2. **门禁**：在验证台门禁看板（`gates.open` / `gate.brief`）看样件 `drone-product` 的 G8–G13 判定与违规明细；每条结论都能回到 `deliverables/…/gates/G*.json`。
3. **报告**：切到仿真报告中心，看风洞台架实测、气动分级、闭式解强度、实时物理参数（数值全部来自报告文件，前端不重算物理）。
4. **写操作确认**：在对话或技能页触发 `fs.write` 等写/执行工具时先挂起，界面弹「批准执行 / 拒绝」，批准后才执行并写审计。
5. **模型（可选）**：设置里「扫描本机模型」可一键启用 `llama.cpp`，或填云端 `base_url`；不配置则顶栏显示「只读浏览模式」，浏览/验证台/门禁照常可用。
6. **离线快照（可选）**：`python tools/export_snapshot.py` 生成 `dist/snapshot/`，评委双击 `index.html` 即可离线看门禁、结论、边界声明与版本哈希。

## 5. 目录地图

| 路径 | 内容 |
|---|---|
| `yuheng-daemon/` | Rust 内核 `yuheng.exe` + 领域插件 `yuheng-drone.exe`（零第三方依赖） |
| `engine/skills/` | 工程技能脚本（线稿/标注/建模/PCB/结构/工艺/产品链），随仓库提交 |
| `skills/` | 技能编排 JSON（`skills/*.json`，内置技能） |
| `chain/` | 链路审计、一门命令复跑、第三方声明、内容一致性检查 |
| `ui/app/` | 零依赖前端（`index.html` + `app.js`），Three.js 已本地化在 `ui/vendor/` |
| `fixtures/demo/` | 最小演示数据（<20MB）：试验台/仿真 JSON、门禁 JSON、3D 拆件网格、小样资产 |
| `config/` | 术语表、MCP 配置、调度与团队配置 |
| `tools/` | 防回流/权重/冒烟/状态/快照/打包辅助脚本与桌面启动器 |
| `docs/` | 验收清单、ADR、状态页与历史归档 |
| `start.cmd` / `pack.ps1` | 一键启动 / 一键打包 |

仓库边界：只提交源码 + 约定文档 + 最小演示数据；`deliverables/`、`output/`、`work/`、`spec/`、`docs/{luma,gauss,atlas4,team,luma_chk}/` 等产出物与历史样件默认不入库（本地保留）。

## 6. 当前状态

实时统计见 [docs/STATUS.md](docs/STATUS.md)（由 `python tools/gen_status.py` 从真实文件生成）。
当前内核版本 `0.3.0`；CI 见 `.github/workflows/ci.yml`（品牌/权重守卫、Python 编译、前端语法、`cargo test --locked`、`cargo clippy`、release 构建、启动冒烟）。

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

- 内核源码许可：MIT（见 `yuheng-daemon/Cargo.toml`）。
- 前端依赖：`ui/vendor/three/` 为本地化的 three.js（MIT），许可说明见 `engine/skills/model3d-output/references/licenses.md`。
- 第三方技术声明：可用 `python chain/tech_declaration.py --help` 按交付产物生成 `THIRD_PARTY.md`，逐项列出外部技术与用途。
