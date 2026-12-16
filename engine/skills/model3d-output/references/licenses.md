# 许可与来源（licenses）

本技能默认**零外部 3D 依赖**即可工作；下列开源件仅作为"存在即加速"的可选后端，
`mf doctor` 负责探测，缺失时自动回退到 `mf/` 内置实现。

| 组件 | 许可 | 用途 | 在本技能中的用法 | 来源 |
|---|---|---|---|---|
| manifold3d | Apache-2.0 | 保流形网格布尔 | `mf/csg.py` 首选后端；缺失回退自研 BSP-CSG | https://github.com/elalish/manifold |
| xatlas | MIT | UV 展开（分岛/打包） | `mf/uv.py::smart_unwrap` 首选后端；缺失回退立方投影+货架打包 | https://github.com/jpcy/xatlas |
| trimesh | MIT | 网格 IO/工具 | 可选：交叉校验导出结果 | https://github.com/mikedh/trimesh |
| OpenCV | Apache-2.0 | 图像处理 | 可选：上游线稿链已在用；本技能仅用于可选轮廓工具 | https://opencv.org |
| NumPy / SciPy / Pillow | BSD-3 / BSD-3 / HPND | 数值/图像 | 必需依赖 | — |

法线烘焙流程参考（不含代码复制）：

- Blender Manual — *Bake*（cage / ray distance、selected-to-active）: https://docs.blender.org/manual/en/latest/render/cycles/baking.html
- Autodesk 3ds Max — *Render To Texture / Projection*（push/cage 距离）: https://help.autodesk.com
- glTF 2.0 规范（切线空间法线、ORM 约定、KHR_materials_*）: https://registry.khronos.org/glTF/
- NACA 四位翼型厚度分布（桨叶截面）: Abbott & von Doenhoff, *Theory of Wing Sections*, 1949.

自建代码（`mf/`、`mcp_server.py`、`mf.py`）为本作品原创实现，随本作品许可发布，不包含上述项目的源码。
若用户环境已安装上述库，调用只发生在运行时 API 层，不改变其许可归属。