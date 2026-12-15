# 更新记录

## 0.3.0

### 新增
- **token 用量统计**：每次模型调用记录 prompt/completion/total 到 `token_usage` 表，按项目与会话累计；流式与非流式都解析服务端 `usage`，没回就按字符估算并标 `estimate`。新增 `agent.usage` 工具、`tuzhu agent usage`、`GET /agent/usage`，对话结果行显示本轮与会话累计 token。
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
- **桌面启动器** `图铸.exe`：双击即用，无命令行窗口，常驻托盘（打开界面 / 打开数据目录 / 停止退出），带应用图标。
- **界面内一键启用本地模型**：设置里「检测本机模型」扫 llama-server 和 `.gguf`，「一键启用」自动起服务并填好 `base_url` + 模型名。
- **内核托管界面**：`GET /` 直接返回 `ui/app/index.html`，固定 `http://127.0.0.1:7420/`，不再依赖 `file://`。
- **模型列表**：`agent.models` 支持 OpenAI `/models`、`/v1/models`、Ollama `/api/tags`。
- **小模型兼容**：识别模型以文本形式给出的工具调用（```json {"name":...}```），本地 3B 可真正调工具。
- **精简工具集**：本地地址自动收敛到 8 个工具，避免 schema 淹没小模型。
- **`gate.brief`**：门禁结论视图，只回没过/跳过的编号和第一条违规。
- **打包脚本** `pack.ps1`：一键产出 `dist/Tuzhu-ATLAS4-<version>-win64.zip` + SHA256。
- **CI**：GitHub Actions 跑 `cargo test` + 前端脚本语法检查。

### 变更
- 模型配置移出项目目录：`%LOCALAPPDATA%\tuzhu\agent.json` → `%TEMP%\tuzhu\agent.json` → `config/agent.json`（仅兼容读取）。
- 本地地址（127.0.0.1）不再要求 api_key，也不再发送 Authorization 头。
- `start.cmd` 改为纯 ASCII 输出，修掉 936/65001 代码页下中文截断导致 `netstat | findstr` 崩溃的问题。
- 根目录调试脚本收进 `debug/`。

### 移除
- `local-llm.cmd`：本地模型启动已并入界面。

---

## 0.1.0

- 首个可运行版本：门禁看板、3D 试验台、风洞实测、仿真报告中心、实时物理预警、下一步队列、真实链路审计、写操作确认、会话记忆、模型工具循环。
