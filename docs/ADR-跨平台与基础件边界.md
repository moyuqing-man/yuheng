# ADR：跨平台、存储与自研基础件边界（WP13）

- 状态：已提议（2026-12-17）
- 范围：`yuheng-daemon` 内核、SQLite/DPAPI、启动器、自研 JSON/ZIP/GLB/STEP 解析与 FEA 边界

## 1. 功能矩阵（当前真实状态）

| 能力 | Windows 10 1803+ | Linux | macOS |
|---|---|---|---|
| `yuheng serve` + HTTP/JSON + 静态 UI | ✅ 支持（`winsqlite3.dll`） | ⚠️ 未完整验证（依赖系统 `libsqlite3` 的适配尚未落地） | ⚠️ 未验证 |
| 项目/会话/路由 SQLite 存储 | ✅ | ❌ 当前 `db.rs` 直接 `LoadLibraryA("winsqlite3.dll")` | ❌ 同上 |
| DPAPI 凭据（`secrets.dat`） | ✅ | ❌ 需系统钥匙串或显式本地权限方案，不能静默退化成明文 | ❌ 同上 |
| `start.cmd` / 托盘启动器（`csc.exe`） | ✅ | ❌ Windows-only 可选能力 | ❌ Windows-only |
| CLI `yuheng tool ...`、插件 `yuheng-*.exe` | ✅ | ⚠️ 需重新编译插件 | ⚠️ 需重新编译插件 |
| Python 链路 | ✅ Python 3.11 已验证（线稿/3D；STEP 仅基线） | ⚠️ 未验证 | ⚠️ 未验证 |

结论：**当前正式支持平台为 Windows**；Linux/macOS 为后续目标，不宣称已支持。

## 2. 存储抽象与 SQLite

- 计划将 `winsqlite3.dll` 动态加载隔离到 `SqliteBackend` 实现：Windows 保留现有系统 DLL 路径；Linux/macOS 优先系统 `libsqlite3`，或经本 ADR 评审后引入固定版本依赖。
- 任何第三方 crate 引入必须评估：许可证、内核 5MB 体积预算、攻击面、跨平台收益，并更新本 ADR；不绕过体积评审。
- 数据库打开、备份、忙锁、损坏恢复与迁移测试继续由 `tools/db_maintenance.py` 与 Rust 测试覆盖；列表读取区分“真空”和“查询失败”（WP0.F 已落地）。

## 3. Windows 专属能力分层

- DPAPI 计划隔离到 `SecretStore` trait；非 Windows 使用系统钥匙串或明确的本地文件权限方案，**不得静默退化为明文**。
- `csc.exe`、`.ps1`、托盘启动器标记为 Windows-only 可选能力；核心 serve/CLI/HTTP/静态 UI 提供跨平台启动方式。
- CI 增加 Ubuntu 编译/核心测试 job 前，先完成 `db.rs`/`secrets.rs` 的 `#[cfg]` 分层；暂不能跨平台的模块显式标注，不假装支持。

## 4. 自研 JSON / ZIP / GLB / STEP 与 FEA

- 自研 JSON（`yuheng-daemon/src/json.rs`）已增加嵌套深度 128 与 100,000 节点预算、RFC 8259 数字语法；ZIP/GLB/STEP 解析在替换或扩展前必须先补畸形输入、大文件、路径穿越、NaN/Infinity、截断与版本兼容测试。
- 本轮决定：**继续维护自研 JSON/ZIP/GLB/STEP 解析，限制在已验证的输入范围**，不一次性替换为第三方 crate；后续如需替换，按第 2 节 ADR 流程评审。
- FEA 继续明确静态载荷、薄壁近似、缺少实测等边界；报告与 UI 不得把估算写成实测；优先补输入校验与适用范围提示，不承诺通用商业求解器能力。
- 每项自研基础件的后续决定（继续维护 / 替换 / 限制范围）需在变更时更新本文件。
