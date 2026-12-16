# 烘焙规范（bake-spec）

## 1. 流程（业界 high→low 的等价实现）

1. **低模 UV 光栅化**：把低模每个三角形按其 UV 画进 `size×size` 纹素图，记录每纹素命中的三角形与重心坐标。
2. **表面点与切框架**：用重心坐标插值得到纹素的世界位置 `P`、法线 `N`，并取该面切/副切线 `T/B`。
3. **双向投射**：从 `P + N·ray_dist` 沿 `-N`、以及从 `P - N·ray_dist` 沿 `+N` 各打一条射线，
   取更近的命中（`ray_dist` 默认 = 资产对角线的 6%）。这等价于 Blender/3ds Max 的 cage + ray distance。
4. **法线转切线空间**：命中高模法线 `n_high` → `(n·T, n·B, n·N)` → 归一化 → 编码 `*0.5+0.5`（OpenGL 约定，+Y 朝上）。
5. **未命中处理**：保持低模法线 `(0.5,0.5,1)`；其余图用中性值，最后统一做 `_dilate` 外扩 4 纹素填缝，
   避免 UV 缝隙出现黑边。

## 2. 各图定义

| 图 | 通道 | 语义 | 备注 |
|---|---|---|---|
| `normal` | RGB | 切线空间法线 | 低模法线为底，高模细节叠加 |
| `ao` | R | 半球采样可见率 | 高模优先；无高模时用低模自遮挡 |
| `curvature` | R | 角度亏损法曲率（归一化到 0.5±） | 做磨损/高光遮罩 |
| `albedo` | RGB | 材质基色（线性） | 按面材质索引取色 |
| `orm` | R/G/B | AO / Roughness / Metallic | glTF ORM 打包约定 |
| `height` | R | 高模相对低模的高度 | `0.5 - t/(2·ray_dist)` |
| `thickness` | R | 向内命中距离 / ao_dist | 做次表面/薄处透光 |
| `roughness` / `metallic` | R | 单通道材质参数 | 供引擎单独取用 |

## 3. 材质与图集

- 每件一个材质槽，图集里按 sqrt 网格分配到独立 tile；`fmat` 记录每面材质索引，
  材质列表由 `combine_for_bake` 输出，顺序与 `assembly.json` 的 `parts[].material` 一致。
- 图集化前**强制重展 UV**（xatlas → 立方投影+打包回退），保证无自重叠；
  `padding=0.004`、tile padding 1%。
- 纹理覆盖率 `texture_coverage = 有效纹素 / size²`，低于 0.35 报 `TEXTURE_COVERAGE_LOW`。

## 4. 质量门禁

- `hit_ratio`（高模命中率）< 0.90 → `BAKE_MISS`：增大 `--ray-dist` 或检查高/低模对齐。
- `uv_overlap` > 0.02 → `UV_OVERLAP`：重跑 `unwrap --mode smart`。
- `texture_coverage` < 0.35 → 提高 `--size` 或减小 padding。
- 分辨率：预览 512；交付 1024（大件 2048 时按部件拆图集，不要单图塞满）。