# 开源零件来源与许可

## 首选：step.parts

- 站点：https://www.step.parts　仓库：https://github.com/earthtojake/step.parts
- 规模：16,000+ 条 STEP（站点检索约 16.8k），涵盖紧固件、型材、轴承、齿轮、丝杠、连接器、散热器、电机/舵机。
- 形态：仓库本体 MIT；带 JSON API、OpenAPI 描述、`catalog:add` CLI，以及面向 Agent 的 skill。
- API 示例：
  - `https://api.step.parts/v1/parts?q=M3&tag=screw&page=2`
  - `https://api.step.parts/v1/parts?category=fastener&family=socket-head-cap-screw&standard=ISO%204762`
  - 机器可读：`/v1/openapi.json`、`/v1/catalog/schema`、`/v1/catalog/parts.index.json`
- 用法：先按标准号/尺寸过滤，再拉 canonical STEP；记录 `part_id` 与 checksum，写进 BOM。

## 参数化：cq_warehouse

- 文档：https://cq-warehouse.readthedocs.io/
- 内容：CadQuery 的参数化紧固件（ISO/DIN）、轴承、齿轮、链轮、螺纹、压配孔。
- 优势：尺寸由标准表驱动，可脚本化批量生成，天然适合流水线；轴承外廓精确、内部简化。

## 其他可用来源

| 来源 | 许可 | 适用 |
|---|---|---|
| BOLTS | 开源（GPL 系，需核对） | FreeCAD/OpenSCAD 标准件 |
| FreeCAD Fasteners / OpenSCAD MCAD、BOSL2 | LGPL / BSD 系 | 螺钉、型材、螺纹、圆角件 |
| MIT 2.75 / 2.76 课程讲义（OCW） | 课程公开资料 | 误差预算、exact constraint、结构设计方法论 |
| MIT Media Lab SPRING / SPROUT | 开源硬件 | 完整 CAD + BOM + 装配说明的样板 |
| Fab Academy（MIT CBA） | 公开课程 | 机器搭建与工艺知识库 |
| CERN Open Hardware Repository | CERN-OHL | 科研仪器级机构参考 |
| McMaster-Carr / TraceParts / GrabCAD | 免费但非开源 | 只做参考，不可默认再分发 |

## 许可红线

1. **仓库的 MIT 只覆盖原创材料。** step.parts 明确说明第三方 STEP 不随仓库重新授权；KiCad 派生文件为 CC-BY-SA-4.0 WITH KiCad-libraries-exception。
2. **逐件查 `license` 字段**，不要按仓库整体判断。
3. **交付必须带 attribution 清单**：`part_id / 来源 / 许可 / 是否修改`。
4. **商用/参赛前**确认：CC-BY-SA 衍生物是否要求同许可发布；GPL 件是否触发传染。
5. 硬件本体许可建议 CERN-OHL-P/W/S，文档用 CC-BY；需要认证时按 OSHWA 流程提交。

## 选型纪律

- 优先选**有标准号**的件（ISO 4762、ISO 7089、DIN 625…），不要选"长得像"的。
- 记录库存与交期；`stock <= 0` 在 G5 直接 fail。
- 同一装配内尽量收敛规格（M3 就全用 M3），减少工具与备件。
- 关键配合（轴承座、销孔）不要用打印件直接做，留后加工余量。