# 第三方组件与许可声明（THIRD_PARTY）

本文件按仓库实际使用的依赖清单整理，区分「随发布包分发」与「可选外部依赖」。若依赖未随包分发，仅作为开发/可选运行环境使用，不声称已打包。

## 随发布包分发

| 组件 | 版本 | 来源 | 许可证 | 用途 | 随包路径 |
|---|---|---|---|---|---|
| three.js | r160（本地化） | https://threejs.org / https://github.com/mrdoob/three.js | MIT | 验证台/资产 3D 预览（离线） | `ui/vendor/three/three.module.min.js`、`ui/vendor/three/addons/`、`ui/vendor/three/LICENSE` |
| 玉衡前端与内核 | 0.4.0 | 本仓库 | MIT（见根 `LICENSE`） | 主程序 | `yuheng.exe`、`yuheng-drone.exe`、`ui/` 等 |

Rust 内核为**零第三方 crate 依赖**（仅使用 Rust 标准库与 Windows 自带 `winsqlite3.dll`）。`winsqlite3.dll` 是 Windows 10 1803+ 系统组件，不随本仓库分发。

## 可选外部依赖（不随发布包分发）

以下 Python 包只在运行线稿/建模/STEP/图像链或自动化测试时需要；**默认程序包不包含它们**，也不包含任何模型权重（`*.gguf` 等）。

| 组件 | 锁定/已验证版本 | 来源 | 许可证 | 用途 | 分发状态 |
|---|---|---|---|---|---|
| NumPy | 2.3.4 | https://numpy.org | BSD-3-Clause | 图像/几何/数值计算 | 可选外部依赖，不随包 |
| opencv-contrib-python | 5.1.0.95 | https://github.com/opencv/opencv-python | Apache-2.0（OpenCV 为 Apache-2.0；打包脚本另有 MIT） | 线稿链（`cv2.ximgproc.thinning` 等 contrib API） | 可选外部依赖，不随包 |
| Pillow | 10.4.0 | https://python-pillow.org | HPND | 图像读写、手机页重排 | 可选外部依赖，不随包 |
| SciPy | 1.17.1 | https://scipy.org | BSD-3-Clause | 3D 内核最近邻/稀疏计算 | 可选外部依赖，不随包 |
| cadquery-ocp | 8.0.1.1.0 | https://github.com/CadQuery/OCP | Apache-2.0 | 生产 STEP 导出/回读/PMI（OpenCASCADE 绑定） | 可选外部依赖，不随包 |
| cadquery-ocp-proxy | 8.0.1.1.0 | https://github.com/CadQuery/OCP | Apache-2.0 | OCP 导入代理 | 可选外部依赖，不随包 |
| NetworkX | 3.6.1 | https://networkx.org | BSD-3-Clause | PCB 几何/网络辅助（可选） | 可选外部依赖，不随包 |
| Shapely | 2.2.0 | https://github.com/shapely/shapely | BSD-3-Clause | CAM/几何复核辅助（可选） | 可选外部依赖，不随包 |
| pyserial | 3.5 | https://github.com/pyserial/pyserial | BSD-3-Clause | 固件实验台串口通信（CI/硬件测试可选） | 可选外部依赖，不随包 |
| PyYAML | 6.0.3 | https://pyyaml.org | MIT | CI 静态测试解析 YAML（仅开发/CI） | 可选外部依赖，不随包 |
| pytest | 9.x（临时 venv 验证） | https://pytest.org | MIT | Python 测试运行器（仅开发/CI） | 可选外部依赖，不随包 |

## 开发/测试工具（不随发布包分发）

| 组件 | 版本 | 来源 | 许可证 | 用途 | 分发状态 |
|---|---|---|---|---|---|
| Playwright / @playwright/test | ^1.66.0 | https://playwright.dev | Apache-2.0 | 浏览器端 e2e 冒烟（`tests/e2e/`） | 不随包；浏览器二进制不打包 |
| Node.js | 18+（本机 24.22 验证） | https://nodejs.org | MIT | 运行前端测试与 Playwright（仅开发） | 不随包 |

## 口径说明

- 本清单依据仓库实际 `import` / `requirements.lock` / `package.json` / `ui/vendor` 整理；未实际使用的依赖不列入。
- OpenCV 在锁文件中只保留 `opencv-contrib-python` 一个发行版；`opencv-python`、`opencv-python-headless`、`opencv-contrib-python-headless` 与它共享 `cv2`，同时安装会产生覆盖冲突，详见 `chain/env_lock.py`。
- OCP/STEP 目前仅完成全局 Python 3.11 可导入与安装/导入冒烟口径；**未完成干净环境 OCP 安装与真实 STEP 导出/回读/PMI 端到端验证**，不得据此声称 STEP 功能已验收。
- 可选外部依赖的许可证以各自发行包内 `LICENSE`/元数据为准；升级依赖时需同步更新本文件与 `chain/requirements.lock`。
- `pack.ps1` 会将根 `LICENSE`、`THIRD_PARTY.md`、`ui/vendor/three/LICENSE` 复制到发布包 `dist/stage`，使 zip 根目录可见。
