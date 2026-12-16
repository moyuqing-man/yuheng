# 开源工具与元件：许可证台账

本文件是 `references` 中的法务依据。**结论先行**：工具的许可证约束工具本身，不约束你的设计文件；
但 AGPL、把工具嵌进闭源产品、以及元件库（文件级许可）需要单独处理。

## 1. 许可证类型与义务

| 类型 | 代表 | 商用/闭源分发 | 主要义务 |
|---|---|---|---|
| MIT | SKiDL、KiKit、tscircuit、PyGerber | 可以 | 保留版权与许可声明 |
| Apache-2.0 | gerbonara | 可以 | 声明 + 专利授权 + NOTICE |
| BSD-3 | ngspice | 可以 | 保留声明，不得用作者名背书 |
| GPL-3.0 | KiCad、FreeRouting、LibrePCB、OpenSCAD | 可以（设计不受影响） | 分发修改版软件时须开源该软件 |
| LGPL | FreeCAD | 可以 | 动态链接可闭源，改库本身需开源 |
| AGPL-3.0 | gerbolyze | 谨慎 | 网络服务使用也可能触发开源义务 |
| CC-BY-SA 4.0 | KiCad 官方库、Digi-Key 库 | 可以（含例外） | 修改库文件需同许可共享；设计本身有豁免 |

## 2. MIT 工具清单

| 项目 | 形态 | 流水线位置 | 用途 |
|---|---|---|---|
| SKiDL | Python | 原理图即代码 | 描述连接、ERC、出网表 |
| atopile | Python DSL | 声明式硬件 | 编译到网表/PCB |
| tscircuit | TS/React | 代码化 EDA | 生成原理图/2D/3D/制造文件 |
| KiKit | Python CLI | 拼板 | 工艺边、Mark 点、V-CUT/邮票孔 |
| InteractiveHtmlBom | Python 插件 | 装配文档 | 交互式 BOM/装配图 |
| KiCanvas | TS | 评审 | 浏览器渲染 KiCad 文件 |
| PyGerber | Python | 制造文件自检 | Gerber X3 解析与 2D/3D 渲染 |
| tracespace | JS | 可视化审图 | Gerber/钻孔 → SVG |
| kicad-jlcpcb-tools | Python | 下单映射 | BOM/CPL → 可买料号 |
| JLC2KiCadLib | Python | 库生成 | 料号 → 符号/封装/3D |
| JLCPCB-KiCad-Library | 数据 | 元件基线 | 可采购元件的符号/封装/3D |

许可证请以仓库 `LICENSE` 与包元数据为准；引用前重新核对一次版本。

## 3. 非 MIT 但绕不开

| 项目 | 许可证 | 为什么需要 |
|---|---|---|
| KiCad | GPL-3.0 | 生态、库、`kicad-cli` 自动化接口 |
| FreeRouting | GPL-3.0 | 开源自动布线 |
| FreeCAD | LGPL-2.1+ | 结构与 PCB 装配干涉 |
| OpenSCAD | GPL-2.0 | 参数化结构件 |
| ngspice | BSD-3 | SPICE 仿真 |
| gerbonara | Apache-2.0 | Gerber/Excellon 几何运算 |

## 4. 关于元件库的一个常见误解

业内真正 MIT 的是**生成工具**与**厂商原子库**；主流符号/封装库是 **CC-BY-SA 4.0**，
因为库被视为文档型数据。KiCad 官方库附带例外条款：用库做出的**设计本身**不被视为改编，
因此可以闭源商用；但你**修改库文件**并分发时，仍需按 CC-BY-SA 共享。

务实做法：工具用 MIT，库用 CC-BY-SA + 自建一致性校验。

## 5. 法务上必须做的三件事

1. **隔离调用方式**：GPL 工具以独立进程/容器调用，不链接进闭源产品。
2. **留痕**：仓库维护 `THIRD_PARTY_LICENSES.md`，记录名称、版本、许可证、来源 commit。
3. **区分数据与代码**：元件库、3D 模型按文件级许可单独管理。

## 6. 台账模板

```markdown
| 依赖 | 版本 | 许可证 | 使用方式 | 来源 | 备注 |
|---|---|---|---|---|---|
| kicad-cli | 9.0 | GPL-3.0 | 独立进程调用 | kicad.org | 不链接进产品 |
| PyGerber | 3.x | MIT | Python 依赖 | pypi | 保留 LICENSE |
| JLCPCB-KiCad-Library | commit | MIT | vendor 进 lib/ | github | 记录 commit |
```