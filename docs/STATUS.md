<!-- 本文件由 tools/gen_status.py 自动生成，请勿手改；重生成：python tools/gen_status.py -->
# 玉衡 YUHENG · 仓库状态

> 生成时间：2026-12-18 01:37:09　｜　生成命令：`python tools/gen_status.py`

## 版本与提交

| 项 | 值 |
|---|---|
| 内核版本 | `0.3.0`（`yuheng-daemon/Cargo.toml`） |
| 分支 | `main` |
| 最近提交 | `cd5e1b7` |
| 提交时间 | 2026-12-16T13:34:37+08:00 |
| 已跟踪文件 | 553 个 |

## 代码规模

| 层 | 文件数 | 行数 |
|---|---|---|
| Rust 内核与插件（`yuheng-daemon/src`） | 87 | 85424 |
| Python（`chain/` + `tools/` + `engine/skills/product-chain/scripts`） | 161 | 66198 |
| 前端（`ui/app/main.js` + core/templates/styles + `index.html`） | 16 | 12228 |

## 测试

- Rust 源码中 `#[test]` 用例：**400** 个（`cargo test --locked` 运行）
- 品牌防回流：`python tools/check_brand.py --tracked`
- 权重/内核体积守卫：`python tools/check_weights.py`
- 启动冒烟：`python tools/smoke_serve.py`

## 技能

- 正式技能 `skills/*.json`：**12** 个（`assistant.proactive.json`、`core.advise.json`、`core.dispatch.json`、`core.think_ahead.json`、`design.whole-first.json`、`doc.plain.json`、`firmware.verify.json`、`generic.build.json`、`generic.intake.json`、`generic.verify.json`、`guard.plan.json`、`physics.verify.json`）
- 草稿 `skills/_draft/*.json`：0 个

## 演示数据（fixtures/demo）

- 文件 **10** 个，合计 **0.05 MB**（预算 < 20MB）
- daemon 只读当前工作区 `output/…` / `deliverables/…`；缺失时返回空状态并标注 `source`，**不再自动回退**到 `fixtures/demo/`（该目录仅作离线夹具随包提供）

## 门禁与交付包结论

| 交付目录 | 样件 | 总判定 | 门禁通过/总数 | 未关闭缺口 |
|---|---|---|---|---|
| `deliverables/bike-hook` | - | pass | 0/0 | - |
| `deliverables/enclosure-demo` | - | pass | 0/0 | - |
| `deliverables/gauss-product` | Gauss-9 磁轨手持电磁投射样机 | pass | 7/7 | 5 |
| `deliverables/luma-chk` | LUMA One 掌上共生 AI 终端 | pass | 7/7 | 10 |
| `deliverables/luma-product` | - | pass | 6/6 | - |
| `deliverables/person-chain` | person | fail | 5/8 | - |

> 门禁结论读自各交付目录的 `chain_report.json`；本地 `deliverables/` 是未入库产出物，干净 checkout 只含 `fixtures/demo/` 的最小通用夹具（不含无人机样件）。

## 边界

- 本仓库只提交源码 + 约定文档 + 最小演示数据；`deliverables/`、`output/`、`work/`、`spec/` 等产出物不入库。
- 样件结论仅供演示与评审复核：未打样、未实测的项目均按原报告 `pending` / `measured` 字段为准。
- 模型 / 语音一律外置，内核零依赖零权重；无模型时界面进入只读浏览模式。详见 `docs/ADR-模型接入.md`。

