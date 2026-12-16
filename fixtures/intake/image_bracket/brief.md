# 需求简报 · 壁挂支架（参考图引导）

## 输入

- 参考图：`fixtures/intake/reference_bracket.png`（存在：True；像素：1×1）
- 提示：壁挂支架参考图
- 品类模板：`bracket`
- 置信度：0.36（G0 状态：**degraded**）

## assumed[]（全部尺寸均为假设，需标定）

| 字段 | 假设值 | 原因 |
|---|---|---|
| scale_mm | 160.0 | 参考图无比例尺/参照物：按常见尺寸假设长边基准 160 mm，需实测标定 |
| wall_width_mm | 120.0 | 墙板宽（按图像轮廓比例推算） |
| wall_height_mm | 88.0 | 墙板高（按图像轮廓比例推算） |
| wall_thickness_mm | 8.0 | 板厚（单图无法判厚度，工艺假设） |
| arm_length_mm | 160.0 | 挂臂长（缩放自图像长边） |
| arm_width_mm | 80.0 | 挂臂宽（假设） |
| arm_height_mm | 40.0 | 挂臂高（假设） |
| hook_width_mm | 90.0 | 挂钩宽（假设） |
| hook_height_mm | 80.0 | 挂钩高（假设） |
| hook_depth_mm | 50.0 | 挂钩深（单图不可测，假设） |
| load_kg | 15.0 | 设计载荷（假设） |

## 边界

- 单图只能引导参数化整体；缺尺寸/比例尺/视角已记入 assumed[] 与 G0，不假装精确；
- 真实可制造几何需多视图或实测尺寸（PC-23）。
