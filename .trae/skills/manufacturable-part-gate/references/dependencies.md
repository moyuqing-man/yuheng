# 依赖矩阵与降级行为

## Python

| 依赖 | 级别 | 用途 | 缺失时行为 |
|---|---|---|---|
| Python ≥ 3.9 | 阻断 | 运行时 | `env_check` 返回 2，停止 |
| numpy | 阻断 | 几何、射线、体积 | 同上 |
| scipy | 可选 | 连通分量加速（连通域计数） | 回退纯 Python 并查集，大网格变慢 |
| trimesh | 可选 | 读取 STEP/GLB/PLY；快速射线 | 仅支持 STL/OBJ；其他格式报错并提示安装 |
| jsonschema | 可选 | Schema 校验 | 走内置手写校验（字段/类型/范围） |

安装：

```bash
pip install -r requirements.txt
```

离线环境只需 `numpy` 即可跑通 STL 全链路。

## 外部二进制（非必需，用于升级判定精度）

| 工具 | 用途 | 缺失影响 |
|---|---|---|
| FreeCADCmd（FreeCAD） | STEP/B-rep 读取、BRepCheck、TechDraw 出图、拔模/内圆角实测 | 只能用网格代理；G3 的拔模/内圆角记 `na` |
| ccx（CalculiX） | 线弹性/模态/热 FEA | 只能做闭式估算，复杂件无法给出应力云图 |
| prusa-slicer / OrcaSlicer CLI | 切片复核、支撑面积、打印时间 | 跳过切片验证 |
| openscad | 参数化 CSG 备用建模 | 不影响门禁 |

这些工具不阻塞主链：缺了就降级，并在报告里注明"该结论来自网格代理/闭式公式"。

## 数据资产

| 文件 | 作用 | 覆盖方式 |
|---|---|---|
| `assets/materials.json` | 材料 E / ρ / Sy / CTE / 耐温 | 按材料证书或手册追加条目 |
| `assets/process-profiles.json` | 工艺阈值与公差能力 | 按供应商能力表覆盖，保留来源与日期 |
| `assets/spec-card.example.json` | 规格卡模板 | `init` 时复制 |
| `assets/calc.example.json` | 计算模板 | `init` 时复制 |

## 端口与网络

- 读取 step.parts API 需要外网；无网络时改用 cq_warehouse 本地参数化生成，或手工录入标准件尺寸并标 `na`。
- 本技能其余部分完全离线。

## 自检与回归

```bash
python scripts/env_check.py --out runs/<name>/env.json
python scripts/selftest.py
```

`selftest.py` 覆盖：水密/不水密判定、体积、壁厚分位、FDM 与 CNC 阈值差异、热漂移、悬臂频率、误差预算 RSS、螺栓预紧、轴承 L10、未知计算类型拒绝。修改任何脚本后必须重跑并全绿。