# 对比自检规范（selfcheck-spec）

自检的目的不是"证明做对了"，而是**用可量化的证据找出还差什么**，并给出可直接执行的返工参数。
报告落在 `<out>/selfcheck.json`：`pass` / `metrics` / `deficiencies[]` / `rework[]`。

## 1. 参考数据分级

| 来源 | 可靠性 | 用法 |
|---|---|---|
| `02_mask.png`（有效） | 高 | 剪影硬门禁（tolerant IoU、precision） |
| `01_original_subject.png` alpha | 高 | 同上 |
| `02_lineart.png` 墨线 | 高（结构） | `ink_coverage` 硬门禁，与掩码无关 |
| 线稿膨胀填洞 / 背景显著性推导掩码 | 低 | 只作提示，报 `MASK_APPROXIMATE` |

浅色主体（白机身、肤色）在浅背景下，`02_mask` 若失效，推导掩码会缺失主体内部；
这时**不允许**用低 IoU 判 3D 不合格，而应回上游重做分割。这是上游返工项，不是 3D 返工项。

## 2. 指标定义

- `ink_coverage`：渲染剪影膨胀 3px 后覆盖原稿墨线的比例。**模型必须盖住所有画到的结构**。
- `silhouette_iou` / `silhouette_iou_tolerant`：严格 IoU；容差 IoU 为双方各膨胀 `0.008×对角线` 后再 IoU
  （轮廓对比常规做法，抵消描边/抗锯齿/阴影造成的系统性偏差）。
- `silhouette_recall` / `silhouette_precision`：掩码被覆盖比例 / 渲染落在掩码内比例。
- `part_center_err` / `part_size_err`：逐件前视投影框中心与尺寸相对原稿框的偏差。
- `color_delta_e_*`：材质基色 vs `color_hex` 的 CIEDE2000。
- `manifold_ratio`：封闭流形边占比（每件取最小值）。
- `uv_overlap`：多写的纹素占比（统计前每三角形向重心收缩 3 纹素，消除共享边假重叠）。
- `socket_coverage`：有父级的件中带插槽的比例。
- `texture_coverage`：烘焙有效纹素占比。

## 3. 阈值

```python
THRESHOLDS = {
  "silhouette_iou": 0.75, "silhouette_recall": 0.88, "silhouette_precision": 0.55,
  "part_center_err": 0.045, "part_size_err": 0.35,
  "color_delta_e_mean": 10.0, "color_delta_e_max": 18.0,
  "manifold_ratio": 0.98, "uv_overlap": 0.02, "uv_ratio_cv": 1.5,
  "max_triangles": 400000, "socket_coverage": 0.9, "texture_coverage": 0.35,
}
```

## 4. 不足点 → 返工动作

| code | 严重度 | 含义 | 返工 |
|---|---|---|---|
| `SILHOUETTE_MISS` | high/medium | 原稿结构线没被覆盖（缺件/偏移） | 降 `--min-part-px`、按 `PART_FRAME_MISMATCH` 修框、斜置件改 `--fit oriented` |
| `SILHOUETTE_IOU_LOW` | high/medium | 容差 IoU 不足（仅掩码有效时） | `build --fit mask` 用原稿轮廓 |
| `SILHOUETTE_OVERFLOW` | medium | 模型外溢主体 | 收窄细长件、减 `--depth-scale`、别给分组节点建实体 |
| `MASK_APPROXIMATE` / `MASK_MISSING` | medium/high | 掩码失效/缺失 | **回上游**重跑主体分割，产出有效 `02_mask.png` |
| `PART_FRAME_MISMATCH` | medium/high | 单件中心/尺寸偏差 | 按 `fix` 里的目标尺寸修 geometry 参数 |
| `COLOR_DELTA_E_HIGH` | medium | 材质基色偏差 | 用原稿 `color_hex` 覆盖 |
| `NON_MANIFOLD` / `DEGENERATE_FACES` | high/medium | 网格不封闭/退化面 | 提高细分、避免零厚度、布尔后重展 |
| `UV_OVERLAP` | high | UV 重叠 | `unwrap --mode smart`，必要时加大 padding |
| `OVER_BUDGET` | medium | 面数超预算 | 降细分或 `decimate` |
| `MISSING_PARTS` | high | 标注件没建出来 | 降 `--min-part-px` 或补 annotations |
| `VISIBILITY_UNMARKED` | low | 没声明可见性 | 上游补 `visibility/inference/confidence` |
| `SOURCE_INCONSISTENT` | medium | geometry 与 annotations 不是同一张图 | 用当前 `01_original_subject.png` 重跑上游 `geometry.py` |
| `SOCKET_MISSING` | medium | 插槽缺失 | `sockets` 重建 |
| `TEXTURE_COVERAGE_LOW` / `BAKE_MISS` | high/medium | 纹理覆盖/命中不足 | 提 `--size`、加大 `--ray-dist` |

## 5. 交付判据

- `deficiencies` 中不得有 `severity: high`；`medium` 必须在报告里写明"已知偏差 + 原因 + 责任环节"。
- 上游数据问题（掩码/可见性/坐标系）只能标为上游返工项，不得通过下调阈值"通过"。
- 每次返工把参数与结果追加到 `pipeline_report.json.rounds`，保留可追溯记录。