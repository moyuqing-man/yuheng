---
name: impl-spec
title: 外观 → 实现方案（spec-infer 的硬件延伸）
description: 把「识图建模的外观拆解 + 文字要求 + 手绘流程」编译成硬件产品 spec 树（产品定义 / 外观 / 结构 / 电气 / 固件 / 制造 / 测试 / 交付），沿用 spec-infer 的 schema、版本链与门禁，只扩展枚举与 profile，不改主干。
---

# 外观 → 实现方案（impl-spec）

spec-infer 是地基：稳定 ID、证据链、单真源 spec.json、冻结不覆盖、CR→diff→impact→patch。
本技能是它的**硬件延伸**，解决一个 spec-infer 原生不覆盖的问题：

> 一张照片只能给一个视角，但硬件方案必须同时说清「外观怎么拆、结构怎么算、板子怎么造、最后怎么交」。

四条原则：

1. **整体先行（PC-08，不可跳过）**：L1 整体形态 → L2 学科评估 → L3 总布局 → L4 模块 → L5 零件 → L6 工艺。
   整机学科评估（`kind: "discipline"` 节点，指标 + 阈值 + 证据 + `truth_level`）通过前不得冻结零件；
   必做学科按品类 domain 查 `profiles/product-hardware.json` 的 `whole_first.required_disciplines`；
   每个 `phase: "part"` 节点的依赖链必须经过 `whole`/`layout`（缺整机评估直接给零件 → G8 fail）。
2. **外观必须有证据**：每个外观件挂主体帧（`kind: image` + bbox），无证据则 `hypothesis: true`。
3. **工程必须有算式**：结构结论必须带公式、输入、结果、假设，能被人复算，不接受「看起来够」。
4. **没做的就写 gap**：仿真、打样、实测、主观反馈在本环境做不了，一律 `status: gap`、`confidence ≤ 0.4`，不得伪装。

## 何时使用

- 已有 `lineart-output` + `model3d-output` 的外观拆解与可拆合资产，要往下走「怎么实现」。
- 用户给一张产品图 + 一段文字要求 + 一张手绘流程图，要一份可执行、可验收、可改版的方案。
- 需要把方案接到制造（`pcb-output` / `manufacturable-part-gate`）与交付（BOM / 图纸 / 说明书）。

不适用：纯软件方案（用 `spec-infer` 原生 profile）、无外观输入的纯需求整理。

## 主链（5 步）

### 1. 写文字要求 `brief.md`

AI 按图像与产品定位编写，必须覆盖：定位、功能、性能指标、结构与外观、约束、验收口径。
每条都要可判定（数字或明确动作），禁止「体验流畅」这类无法验收的表述。
这份 brief 是 spec 的 `evidence` 源之一，段落会被切成 `brief.md#Lx-Ly`。

### 2. 生成 spec 草稿（按整体先行 L1→L6 填节点）

```bash
python engine/skills/impl-spec/scripts/build_spec_visual.py \
  --project deliverables/drone-chain/project.json \
  --image runs/drone/00_selected_frame.jpg \
  --brief work/atlas4/brief.md \
  --flow work/atlas4/evidence/flow_handwritten.md \
  --run work/atlas4 --name "Atlas-4 四旋翼巡检无人机" \
  --goal "把一张产品照片编译成可制造、可验收、可改版的工程资产" \
  --users "持证飞手,巡检班组" --out work/atlas4/spec.draft.json
```

- 外观件（L1/L2）全部 `confirmed` + `inference: front_view`，挂主体帧 bbox；
- 未展示部位（partial/occluded）降为 `inferred`，`inference` 用 `occlusion`；
- 工程件、数学陈述、制造、交付为 `inferred`（mechanism）；
- 仿真 / 打样 / 实测 / 主观反馈为 `gap`（confidence ≤ 0.4）；
- 冲突写进 `conflicts[]`：单视角 vs 结构计算、上游 L3 框不一致、无工厂。

### 3. schema 校验

```bash
python engine/skills/spec-infer/scripts/schema_check.py \
  --spec work/atlas4/spec.draft.json --run work/atlas4 \
  --profile product-hardware --out work/atlas4/schema_check.json
```

`pass: false` 就回第 2 步改，不许进版本库。硬件扩展的枚举已写进 `lib_spec.py` 与
`references/spec-schema.md`（新增 `appearance/structure/electrical/firmware/manufacturing/test/delivery`
与 `front_view/side_view/top_view/occlusion/symmetry_mirror`）。

### 4. 冻结 v1 并渲染

```bash
python engine/skills/spec-infer/scripts/commit_version.py \
  --spec work/atlas4/spec.draft.json --repo spec/atlas4 --tag v1
python engine/skills/spec-infer/scripts/render_plan.py \
  --spec spec/atlas4/spec.v1.json --out docs/atlas4/PLAN_v1.md
```

同 tag 已存在一律拒绝：**旧版本永不覆盖**，改方案先提 CR。

### 5. 交给制造链

spec 的叶子 ID 是下游的锚点：

| spec 前缀 | 落到哪个技能 | 产物 |
|---|---|---|
| `APP-*` | `model3d-output` | 可拆合 3D / 外观样件 |
| `STR-1xx` | `manufacturable-part-gate` | 名义 STL + 六道门禁报告 |
| `ELE-121` / `MFG-111` | `pcb-output` | Gerber / DFM / fab-package.zip |
| `DLV-*` | `product-chain/docs_build.py` | BOM / 说明书 / 动画 / 回执 |

## 节点契约（在 spec-infer 之上）

```json
{
  "id": "STR-113",
  "parent": "STR-11",
  "level": 3,
  "title": "左前机臂",
  "kind": "structure",
  "intent": "连接机身与左前动力单元",
  "phase": "part",
  "depends_on": ["MOD-01"],
  "status": "inferred",
  "hypothesis": true,
  "inference": "mechanism",
  "confidence": 0.7,
  "evidence": [{"kind": "image", "ref": "evidence/frame.jpg", "note": "主体正视帧 1851×1202"}],
  "acceptance": ["AC-041"]
}
```

学科评估节点（L2，整体先行必填，`phase` 只能是 `whole`/`layout`）：

```json
{
  "id": "STR-01",
  "parent": "MOD-01",
  "level": 2,
  "title": "结构整机评估（safety_factor）",
  "kind": "discipline",
  "phase": "whole",
  "discipline": {
    "category": "structural",
    "metric": "safety_factor",
    "value": 3.2,
    "unit": "",
    "threshold": 2.0,
    "truth_level": "closed_form"
  },
  "intent": "整机承载安全系数评估：指标 + 阈值 + 证据",
  "evidence": [{"kind": "text", "ref": "calc.md#L1-L6", "note": "手算 SF=3.2"}],
  "status": "confirmed",
  "hypothesis": false,
  "inference": "none",
  "confidence": 0.86,
  "depends_on": ["MOD-01"],
  "acceptance": ["AC-001"]
}
```

- `engine/skills/spec-infer/profiles/product-hardware.json` 提供八段骨架、必填字段与 `whole_first.required_disciplines`（按品类 domain 声明必做学科）；
- ID 规则不变：`^[A-Z]{2,4}-\d{2,4}$`，三级 `APP-111` 合法；
- 叶子必须有验收项，否则 schema 直接拦；
- 验收：`fixtures/whole_first/spec_ok.json`（合规）与 `spec_bad.json`（无整机评估直接给零件 → G8 fail 并指出缺哪个学科/顺序）。

## 质量红线

1. 外观件没有 bbox 证据 → 必须 `hypothesis: true`，否则不许 `confirmed`。
2. 结构结论没有公式 → 不许写成结论，只能写 `gap`。
3. 手绘流程里出现的环节（多方案 / 仿真 / 多端反馈 / 量产可行性 / 数学陈述 / 交付）在树里必须有对应节点，
   没实现就标 gap，不能因为「没做」就从树里删掉。
4. 冲突必须留痕（`conflicts[]`），不许静默取舍。
5. 版本冻结后只追加，不改写。

## 依赖

- Python 3.10+，标准库即可；`Pillow` 仅用于读取图像尺寸，缺失时退回 project.json 记录值。
- 复用 `spec-infer/scripts` 的 `lib_spec.py`、`schema_check.py`、`commit_version.py`、`render_plan.py`、`gate.py`。