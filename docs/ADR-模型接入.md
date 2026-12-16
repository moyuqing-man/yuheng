# ADR · 模型接入边界与轻量内核守卫（PC-35）

- 状态：已生效
- 日期：2026-12-16
- 关联：`docs/总策划案_v3.md` §2.6、PC-35；`yuheng-daemon/src/bin/yuheng/agent.rs`；`.github/workflows/ci.yml`；`pack.ps1`；`tools/check_weights.py`

## 1. 背景

玉衡的内核是零第三方依赖的 Rust 可执行文件（`yuheng.exe` + 领域插件 `yuheng-drone.exe`）。
接入语言模型不会让内核变重，前提是把边界守住：模型能力永远在进程外。

## 2. 决策

1. **LLM / ASR / TTS / embedding 一律外置**：
   - 形式一：HTTP 服务（本机 `llama.cpp` 的 `llama-server` 或 OpenAI 兼容云端 API）；
   - 形式二：`yuheng-*.exe` sidecar 插件（如 `yuheng-asr.exe`），按需单独安装，不随内核发布。
2. **内核零依赖、零权重**：
   - `yuheng.exe` 不链接任何模型运行时，不打包任何权重文件；
   - 不引入 C++ 渲染层，不把 Python 运行时编进内核；需要时以插件/sidecar 形式提供。
3. **模型与 sidecar 只在用户启用时启动**：内存/CPU 由模型本身决定，与内核无关。
4. **无模型只读浏览模式**：未配置模型或停用后，界面明确显示「只读浏览模式」，
   浏览资产 / 门禁 / 仿真报告 / 验证台可用；对话、总结与工具循环提示不可用，不报错、不假装可用。
5. **模型配置与密钥**：模型配置落在 `%LOCALAPPDATA%\yuheng\agent.json`（或 `config/agent.json`），
   读接口只回掩码；旧名目录由首启迁移复制，旧环境变量只读兼容 1 个版本。
6. **一键本地模型**：沿用 `agent.local`（扫描 `llama-server.exe` 与 `.gguf` 并一键启用），
   `%LOCALAPPDATA%\yuheng\docs` 之外不默认携带模型；推荐配置见 `yuheng-daemon/README.md`。

## 3. 守卫（CI 与打包）

| 守卫 | 位置 | 规则 |
|---|---|---|
| 权重文件扫描 | `tools/check_weights.py`（CI + `pack.ps1`） | 仓库与发布包禁止 `*.gguf`、`*.bin`、`*.onnx`、`*.pt`、`*.pth`、`*.safetensors`、`*.ggml`、`*.tflite` 等权重文件；命中数必须为 0 |
| 内核体积预算 | CI + `pack.ps1` | `yuheng.exe ≤ 5MB`（release 构建，当前约 2.9MB） |
| 依赖说明 | CI `cargo tree` 提示 + PR 说明 | 内核不得新增第三方 crate；确需新增必须在 PR 说明理由并更新本 ADR |
| 发布包体积清单 | `pack.ps1` | 输出 `dist/Yuheng-<ver>-win64.sizes.txt`：各 exe 体积、各目录体积、zip 体积与 SHA256 |
| 无模型降级 | `ui/app/app.js` + `agent.config` | `configured=false` → 顶栏与对话头部显示「只读浏览模式」；发送消息时给出模式说明而非报错 |

本地自查命令：

```powershell
python tools/check_weights.py --exe yuheng-daemon/target/release/yuheng.exe --max-mb 5
python tools/check_brand.py --tracked
```

## 4. 后果

- 内核保持轻量、可离线、可单 exe 分发；模型能力通过配置或 sidecar 外挂，升级模型无需重编内核。
- 干净机器没有模型时仍可完整查看门禁、验证台与报告；需要对话时再在设置里启用本机或云端模型。
- 发布包中不出现任何模型权重；如果有人误把 `.gguf` 等文件放入仓库或打进 zip，CI 与打包脚本会直接失败。
