---
name: model3d-output
title: 3D 资产输出（续接 lineart-output：可拆合粗模 + 材质资产）
description: 接 lineart-output 的成品线稿/标注/色彩/几何产物，用自建轻量 3D 内核（meshforge）做程序化建模，产出可拆可合的 3D 资产、UV 图集与烘焙贴图（法线/AO/曲率/ORM/高度/厚度），并用"对比自检 → 不足点返工"闭环把关。提供 CLI（高频简单任务）与 MCP server（复杂编排），MIT/Apache 开源件仅作可选加速后端，缺失即回退内置实现。
---

# 3D 资产输出（model3d-output）

本技能是 `lineart-output` 的下游：上游给"结构线稿 + 三级标注 + 色彩 + 几何拆解"，
本技能把它变成**能拆能合、能烘焙、能自检**的 3D 资产与材质资产。

## 何时使用

- 用户说"把线稿做成 3D""出可拆合的模型/材质""烘焙法线贴图""3D 资产输出""拆件/装配图"。
- 已存在 `runs/<name>/annotate|color|geometry|lineart` 产物（见 `lineart-output`）。
- 需要"按原稿一键粗分辨模块/部位/色彩"（本技能自带 `partition`，不依赖上游标注也能起步）。

## 技术路线（先查证、再自建、最后才装依赖）

1. **能用现成 MIT/Apache 件就先用**：`manifold3d`(Apache-2.0，保流形布尔)、`xatlas`(MIT，UV 展开)、
   `trimesh`(MIT)。三者都是**可选加速后端**：`mf doctor` 探测到就用，探测不到自动回退内置实现。
2. **内置内核是默认路径**：`scripts/mf/` 是纯 numpy/scipy 实现（网格/图元/布尔/UV/烘焙/光栅化/自检），
   保证"零额外依赖也能出成品"。**不要因为缺库就停下**。
3. **`pip install` 是最后手段**：只有在内核明确缺失某能力且用户同意时才装；装不上不算失败，
   回退路径必须仍能产出完整交付。

为什么不用 Blender 做主链：Blender 是 GPL 且体量/许可都不适合作为本比赛交付的嵌入依赖；
本技能只做"3D 建模 + 烘焙 + 材质"，不做雕刻/动画/渲染农场，因此自建内核更轻、许可更干净。

## 架构

```
scripts/
  mf.py                 CLI 入口（python scripts/mf.py <cmd>）
  mcp_server.py         MCP stdio server（JSON-RPC 2.0，MCP 2024-11-05）
  mf/
    mesh.py             网格：变换/合并/焊接/流形统计/细分/减面/切线
    mathutil.py         向量/矩阵/Lab/CIEDE2000
    primitives.py       图元：圆角盒/球/椭球/圆柱/管/胶囊/环/旋转体/挤出/翼型桨/螺旋
    csg.py              布尔：manifold3d 优先，回退自研 BSP-CSG
    bvh.py              射线加速：cKDTree 候选 + 精确 Möller–Trumbore
    uv.py               立方/柱/球投影、分岛、货架打包、质量评估（xatlas 可选）
    bake.py             UV 光栅化 + high→low 双向投射烘焙
    raster.py           软件光栅化预览（正交多视图、剪影、线框、对比图）
    asset.py            资产图：构建/拆件/合并/插槽/保存；lineart 产物 → 3D
    partition.py        原稿一键粗分辨（Lab k-means + 连通域 → 模块/部位/色彩）
    selfcheck.py        对比自检 + 返工计划（门禁指标）
    mask.py             主体掩码与轮廓：分级取掩码、显著性、凸包、定向框、容差 IoU
    io_formats.py       GLB/glTF、OBJ+MTL、STL、PLY
    pipeline.py         整链编排：建→UV→烘焙→自检→预览→导出
```

## 命令行（高频、可脚本化）

```bash
python scripts/mf.py doctor                      # 环境与可选后端自检
python scripts/mf.py prim --shape rounded_box --size 1,0.6,0.2 --out out/box.glb
python scripts/mf.py partition --image in.png --out out/partition --annotations out/ann.json
python scripts/mf.py build --run runs/x --out out/x/asset.json [--fit auto|mask|oriented|primitive]
python scripts/mf.py inspect  --asset out/x/asset.json
python scripts/mf.py unwrap   --asset out/x/asset.json --mode smart --padding 0.01
python scripts/mf.py bake     --asset out/x/asset.json --high out/x/high.json --size 1024 --out out/x/tex
python scripts/mf.py render   --asset out/x/asset.json --view front|left|iso|top|sheet --out out/x.png
python scripts/mf.py split    --asset out/x/asset.json --factor 0.35
python scripts/mf.py merge    --asset out/x/asset.json --ids M1,M2 --op join|union
python scripts/mf.py sockets  --asset out/x/asset.json
python scripts/mf.py selfcheck --asset out/x/asset.json --run runs/x --out out/x/selfcheck.json
python scripts/mf.py export   --asset out/x/asset.json --out out/x --textures out/x/tex --formats glb,obj,stl
python scripts/mf.py pipeline --run runs/x --out output/x --size 1024 --fit auto
```

- `--fit auto`：`02_mask`/alpha 有效 → **浮雕基体 + 表面壳片**（见"主链 1"）；掩码不可用时才退回 `oriented`（细长件按掩码主轴定向框）或 `primitive`。
- 简单重复动作（图元、渲染、拆件、导出）走 CLI；跨步骤、需要判断与返工的编排走 MCP。

## MCP server（复杂编排）

```bash
python scripts/mcp_server.py            # stdio，逐行 JSON-RPC 2.0
```

工具：`mf_full_pipeline`、`mf_build_asset`、`mf_auto_partition`、`mf_unwrap`、`mf_bake_maps`、
`mf_boolean`、`mf_merge_parts`、`mf_disassemble`、`mf_assemble`、`mf_selfcheck`、
`mf_export_asset`、`mf_render_preview`、`mf_inspect_asset`、`mf_primitive`。

典型编排：`mf_auto_partition` → `mf_build_asset` → `mf_bake_maps` → `mf_selfcheck` →
（不合格）按 `deficiencies[].fix` 调整参数 → 重跑 `mf_build_asset` → 通过后 `mf_export_asset`。

## 主链（5 步）

### 1. 构建（粗模 = 可拆合模块）

```bash
python scripts/mf.py build --run runs/<name> --out out/<name>/asset.json --fit auto
```

- 读 `annotations.enriched.json`（层级/标签/bbox/visibility）、`geometry_params.json`（primitive/center/size/angle）、
  `color_report.json`（color_hex/family）与 `01_original_subject.png` 实际尺寸。
- 坐标：右手系，**+Y 上、+Z 朝观察者**，前视正交 = 原稿图像；`height_units`（默认 2.0）映射图像高度。
- 分组节点识别：子件包围框并集在两轴都覆盖父框 ≥85% 时，父节点判为"分组"（不建实体），
  避免"机臂""动力单元"这类节点变成盖住所有子件的大板。
- **浮雕主体（默认路径，`02_mask` 有效时）**：先用主体剪影 + 距离变换做一张**浅浮雕基体**
  （生命体深度约 8% 画幅，人造物更薄），面片颜色逐面取自原稿。这样形变不会丢五官/涂装，
  也不会出现"每个部位各挤出一块方板"的拼贴感。
- **部位 = 基体表面裁下的壳片**：每个标注框在基体表面圈出一片子面片作为独立零件
  （与基体共面，装配态被基体遮住，拆解时才展开）。壳片是开口面片，不做流形门禁。
- 无掩码时才回退图元：桨→翼型 `blade`、螺丝→`screw`、圆→`cylinder`、椭圆→`ellipsoid`、
  多边形→`extrude`、其余→`rounded_box`；细化到实体，Z 向按层级微移避免共面闪烁。
- 部件 Z 向按层级微移，避免共面闪烁；需要单独导出/替换时每个壳片/实体都能独立成件。

### 2. UV 与图集

```bash
python scripts/mf.py unwrap --asset out/<name>/asset.json --mode smart --padding 0.01
```

- 每个部件先独立展开（xatlas → 立方投影+货架打包回退），再按 sqrt 网格拼成统一图集；
  图集化之前会**强制重展**，杜绝"正面/背面共用一张平面投影"的 UV 重叠。
- 打包用"面积预算 + 迭代回退"，保证所有岛都放得下（旧式一步缩放会留下未放置岛 → 重叠）。

### 3. 烘焙（法线 / AO / 曲率 / ORM / 高度 / 厚度）

```bash
python scripts/mf.py bake --asset out/<name>/asset.json --high out/<name>/high.json \
  --size 1024 --maps normal,ao,curvature,albedo,orm,height,thickness --out out/<name>/textures
```

- 遵循业界 high→low 流程：低模 UV 光栅化 → 每纹素表面点与切线框架 → 沿法线**双向**投射
  （cage / ray distance 思路）命中高模 → 命中点法线转切线空间；未命中回退 `(0.5,0.5,1)`，不出黑缝。
- 高模由同一份标注以更高细分重建（`detail=high`），保证与低模对齐。
- 细节规范见 `references/bake-spec.md`。

### 4. 对比自检（不合格必须退回返工）

```bash
python scripts/mf.py selfcheck --asset out/<name>/asset.json --run runs/<name> --out out/<name>/selfcheck.json
```

指标与门禁（`mf/selfcheck.py::THRESHOLDS`）：

| 指标 | 阈值 | 判据 |
|---|---|---|
| `ink_coverage` 结构线覆盖率 | ≥ 0.88 | 原稿画到的线必须被模型覆盖（缺件/偏移） |
| `silhouette_iou_tolerant` 容差 IoU | ≥ 0.75 | 仅在掩码有效（`02_mask`/alpha）时作为硬门禁 |
| `silhouette_precision` | ≥ 0.55 | 模型不得大幅外溢主体 |
| `part_center_err` / `part_size_err` | ≤ 0.045 / 0.35 | 逐件投影框与原稿框对齐 |
| `color_delta_e_mean/max` | ≤ 10 / 18 | 材质基色 vs 原稿色（CIEDE2000） |
| `manifold_ratio` | ≥ 0.98 | 流形率，保证可布尔/可 3D 打印 |
| `uv_overlap` | ≤ 0.02 | UV 重叠率 |
| `uv_ratio_cv` | ≤ 1.5 | UV 拉伸离散度 |
| `socket_coverage` | ≥ 0.90 | 子件插槽覆盖率 |
| `texture_coverage` | ≥ 0.35 | 烘焙纹素覆盖率 |

- 报告结构：`pass`、`metrics`、`deficiencies[]`（`code/severity/part_id/detail/fix`）、`rework[]`。
- **只要出现 `severity: high` 的 deficiency，就不得交付**，必须按 `fix` 重跑，直到 high 清零。
- 掩码是兜底推导的（`02_mask` 失效）时，报 `MASK_APPROXIMATE` 并要求回 `lineart-output` 重做分割，
  而不是降低标准让 3D 通过。
- 完整判据与返工表见 `references/selfcheck-spec.md`。

### 5. 导出与交付

```bash
python scripts/mf.py export --asset out/<name>/asset.json --out out/<name> \
  --textures out/<name>/textures --formats glb,obj,stl
```

产物：`<name>_assembled.glb`（带材质与内嵌贴图）、`<name>_assembled_exploded.glb`（爆炸图）、
`.obj`+`.mtl`、`.stl`、`assembly.json`（层级/材质/插槽/拆卸矩阵）、`textures/*.png`、
`preview/3d_front.png`、`3d_iso.png`、`3d_sheet.png`、`3d_vs_artwork.png`、`selfcheck.json`、`pipeline_report.json`。

`pipeline` 一条命令完成 1–5 步并落盘上述全部产物。

## 拆合与"一键粗分辨"

- **插槽**：`sockets` 按"子件中心在父件包围盒上的投影点 + 法线 + 半径"生成插槽，`assembly.json` 里可直读；
  `attach` 可把子件按插槽对位拼回父件（拆的是同一套数据，保证可逆）。
- **拆件**：`split` 沿"资产中心 → 部件中心"方向外扩生成爆炸图与每件位移矩阵；
  层级越深位移越大（`depth_boost`），导出 `<name>_assembled_exploded.glb`。
- **合并**：`merge --op join` 保留材质分区合并；`--op union` 走布尔并（manifold3d 优先，回退 BSP-CSG），
  合并后自动重展 UV。
- **一键粗分辨**：`partition --image <原稿>` 用 Lab 空间 k-means + 连通域 + 层级合并，
  直接给出模块/部位候选、色系与图元建议，并落 `coarse_partition.json` / `coarse_partition_overlay.png`；
  `--annotations` 可直接产出 annotations 草案（可再人工修正后交给 `build`）。

## 与 lineart-output 的接口

| 上游产物 | 用途 |
|---|---|
| `lineart/01_original_subject.png` | 图像尺寸基准、材质取色、对比图 |
| `lineart/02_lineart.png` | 结构线覆盖率（ink_coverage）参照 |
| `lineart/02_mask.png` | 剪影硬门禁；**必须有效**，失效时报 `MASK_APPROXIMATE` 回上游 |
| `annotate/annotations.enriched.json` | 层级、bbox、标签、`visibility/inference/confidence/hypothesis` |
| `geometry/geometry_params.json` | primitive / center / size / angle |
| `color/color_report.json` | `color_hex` / `family` → 材质基色与粗糙度/金属度先验 |

上游必须补齐"图片未展示区域"（`visibility`/`inference`/`confidence`），规范见
`lineart-output/references/occlusion-spec.md`；缺失时自检报 `VISIBILITY_UNMARKED`。

## 上下文与边界

- **输入视角假设**：本技能默认原稿是**正交前视**（前视投影 = 原稿图像），深度沿 +Z 挤出。
  若原稿是 3/4 视角或透视，压扁后的前视投影必然盖不住原稿线条，自检会报 `SILHOUETTE_MISS`，
  正确做法是先做视角归一（改投影方向 / 补前视+侧视两张图），而不是硬调参数。当前不内置视角估计。
- 只做 3D 粗模 + 材质资产：**不做雕刻、动画帧、绑定、渲染农场**。
- 轻量但不低精度：图元解析法线 + 真实倒角 + 高模烘焙，精度靠"高模烘焙到低模"来保；
  面数预算默认 40 万三角面，超出报 `OVER_BUDGET` 并建议 `decimate`。
- 虚幻作品（unreal 风格/引擎内资产规范：LOD 链、Nanite 兼容、材质实例、碰撞体、单位与枢轴约定）
  是更深一级的模式，**本轮不实现**，仅保留接口位：`subject_type` 预留 `unreal`，
  进入该模式前必须先完成本节所列的 LOD/碰撞/材质实例规范文档。

## 依赖

- 必需：Python 3.10–3.12、`numpy`、`scipy`、`Pillow`。
- 可选（有则更快/更好，无则回退）：`manifold3d`(Apache-2.0)、`xatlas`(MIT)、`trimesh`(MIT)、`opencv-python`。
- 许可与来源见 `references/licenses.md`。

## 交付纪律

- 数字进报告：`selfcheck.json` 的 `metrics` 与 `deficiencies` 是唯一"是否通过"的依据，不口述"看起来没问题"。
- 高严重度不足点未清零不得交付；返工记录写进 `pipeline_report.json`。
- 产物全部落在 `output/<name>/`（`pipeline --out` 指到该目录）。