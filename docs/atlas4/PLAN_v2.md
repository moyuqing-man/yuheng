# Atlas-4 四旋翼巡检无人机 实现方案（v2）

| 项 | 值 |
|---|---|
| 版本 | v2（已冻结 2026-12-10T17:42:36+08:00）|
| profile | product-hardware |
| 证据源 | C:\Users\29427\Desktop\参赛作品\work\atlas4\brief.md |
| 证据指纹 | `467a8b101724` |
| 结构 | 107 节点 · 已确认 28 · 推断 65 · 缺口 14 |
| 验收项 | 100 |
| 冲突 | 5 |

## 1. 产品定义

- 目标：把一张产品照片编译成可制造、可验收、可改版的工程资产
- 用户：持证飞手、巡检班组
- 范围：外观拆解 → 工程件 → PCB → 制造与交付；仿真/实测未做处标 gap

## 2. 结构拆解

### APP-01 外观拆解  ·  已确认  ·  置信度 0.95

- 意图：从图像拆出的外观件，以及合模 / 分模关系
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：—

#### APP-11 机身  ·  已确认  ·  置信度 1.0

- 意图：承载电池、飞控与载荷
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）；evidence/flow_handwritten.md（手绘流程：外观拆解件 → 合模部件/模块）
- 依赖：—
- 验收：—
- 说明：原图 bbox [0.21, 0.18, 0.59, 0.45]，visibility=visible

##### APP-111 上壳  ·  已确认  ·  置信度 1.0

- 意图：保护内部电控
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-004 上壳 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-005 上壳 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.28, 0.18, 0.44, 0.22]

##### APP-112 底部电池仓  ·  已确认  ·  置信度 1.0

- 意图：固定电池与散热
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-006 底部电池仓 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-007 底部电池仓 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.36, 0.5, 0.28, 0.12]

#### APP-12 机臂  ·  已确认  ·  置信度 1.0

- 意图：连接机身与动力单元
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）；evidence/flow_handwritten.md（手绘流程：外观拆解件 → 合模部件/模块）
- 依赖：—
- 验收：—
- 说明：原图 bbox [0.1, 0.17, 0.78, 0.42]，visibility=visible

##### APP-121 左机臂  ·  已确认  ·  置信度 1.0

- 意图：支撑左电机
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-008 左机臂 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-009 左机臂 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.13, 0.37, 0.17, 0.09]

##### APP-122 右机臂  ·  已确认  ·  置信度 1.0

- 意图：支撑右电机
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-010 右机臂 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-011 右机臂 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.7, 0.27, 0.14, 0.12]

##### APP-123 后机臂  ·  已确认  ·  置信度 1.0

- 意图：支撑上电机
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-012 后机臂 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-013 后机臂 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.4, 0.17, 0.13, 0.12]

##### APP-124 前机臂  ·  已确认  ·  置信度 1.0

- 意图：支撑下电机
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-014 前机臂 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-015 前机臂 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.45, 0.45, 0.2, 0.14]

#### APP-13 动力单元  ·  已确认  ·  置信度 1.0

- 意图：提供升力与姿态控制
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）；evidence/flow_handwritten.md（手绘流程：外观拆解件 → 合模部件/模块）
- 依赖：—
- 验收：—
- 说明：原图 bbox [0.03, 0.02, 0.94, 0.56]，visibility=visible

##### APP-131 左电机  ·  已确认  ·  置信度 1.0

- 意图：驱动左桨
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-016 左电机 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-017 左电机 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.09, 0.35, 0.06, 0.13]

##### APP-132 左桨叶  ·  已确认  ·  置信度 1.0

- 意图：产生升力
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-018 左桨叶 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-019 左桨叶 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.03, 0.26, 0.19, 0.22]

##### APP-133 右电机  ·  已确认  ·  置信度 1.0

- 意图：驱动右桨
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-020 右电机 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-021 右电机 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.8, 0.24, 0.06, 0.11]

##### APP-134 右桨叶  ·  已确认  ·  置信度 1.0

- 意图：产生升力
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-022 右桨叶 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-023 右桨叶 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.81, 0.19, 0.16, 0.24]

##### APP-135 上电机  ·  已确认  ·  置信度 1.0

- 意图：驱动后桨
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-024 上电机 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-025 上电机 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.42, 0.07, 0.05, 0.1]

##### APP-136 上桨叶  ·  已确认  ·  置信度 1.0

- 意图：产生升力
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-026 上桨叶 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-027 上桨叶 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.26, 0.02, 0.38, 0.13]

#### APP-14 云台相机  ·  已确认  ·  置信度 1.0

- 意图：增稳拍摄
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）；evidence/flow_handwritten.md（手绘流程：外观拆解件 → 合模部件/模块）
- 依赖：—
- 验收：—
- 说明：原图 bbox [0.4, 0.65, 0.15, 0.11]，visibility=visible

##### APP-141 云台支架  ·  已确认  ·  置信度 1.0

- 意图：三轴增稳
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-028 云台支架 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-029 云台支架 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.4, 0.55, 0.15, 0.13]

##### APP-142 镜头  ·  已确认  ·  置信度 1.0

- 意图：成像
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-030 镜头 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-031 镜头 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.44, 0.688, 0.05, 0.062]

#### APP-15 起落架  ·  已确认  ·  置信度 1.0

- 意图：起降支撑与缓冲
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）；evidence/flow_handwritten.md（手绘流程：外观拆解件 → 合模部件/模块）
- 依赖：—
- 验收：—
- 说明：原图 bbox [0.25, 0.47, 0.42, 0.45]，visibility=visible

##### APP-151 左起落架  ·  已确认  ·  置信度 1.0

- 意图：左侧支撑
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-032 左起落架 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-033 左起落架 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.26, 0.48, 0.06, 0.36]

##### APP-152 右起落架  ·  已确认  ·  置信度 1.0

- 意图：右侧支撑
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-034 右起落架 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-035 右起落架 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.58, 0.47, 0.08, 0.44]

##### APP-153 左脚垫  ·  已确认  ·  置信度 1.0

- 意图：缓冲与防滑
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-036 左脚垫 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-037 左脚垫 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.26, 0.8, 0.08, 0.04]

##### APP-154 右脚垫  ·  已确认  ·  置信度 1.0

- 意图：缓冲与防滑
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-038 右脚垫 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-039 右脚垫 的材质与色系在交付包中有记录（不混淆分析色与渲染基色）
- 说明：原图 bbox [0.59, 0.87, 0.1, 0.04]

#### APP-16 合模与分件  ·  推断  ·  置信度 0.55

- 意图：哪些外观件合为一个模具件，分型面放在哪里
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### APP-161 上壳合模件  ·  推断  ·  置信度 0.55

- 意图：上壳与电池仓盖合并为一个注塑件，减少分缝
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-040 分型面沿最大投影轮廓，无侧向倒扣（否则必须写侧抽机构）
- 推断依据：mechanism（hypothesis=true）
- 说明：注塑件，当前只有 SLA/SLS 样件

##### APP-162 机臂合模件  ·  推断  ·  置信度 0.5

- 意图：机臂与电机座一体，减少装配面
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-041 合模后壁厚 ≥ 1.2 mm，且电机座安装面平面度 ≤ 0.1 mm
- 推断依据：mechanism（hypothesis=true）

##### APP-163 起落架一体件  ·  推断  ·  置信度 0.5

- 意图：左右起落架与脚垫一体，弹性缓冲
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-042 落地冲击 2 倍自重下不屈服（见 STR-117/118 校核）
- 推断依据：mechanism（hypothesis=true）

### DLV-01 交付  ·  推断  ·  置信度 0.85

- 意图：数学、图纸、BOM、文档、视频与回执
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### DLV-11 设计与数学  ·  推断  ·  置信度 0.85

- 意图：设计纲领与计算书
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### DLV-111 数学与设计纲领  ·  推断  ·  置信度 0.85

- 意图：把公式、假设与判据写成可复核文档
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-090 公式、输入、结果、假设四项齐全，且与 STR-13 计算一致
- 推断依据：mechanism（hypothesis=true）

#### DLV-12 3D 与工程图  ·  推断  ·  置信度 0.8

- 意图：实体模型与名义尺寸图
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### DLV-121 名义实体 STL  ·  推断  ·  置信度 0.8

- 意图：每个工程件一个可切片实体
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-091 STL 水密、流形、朝向一致（partgate G2 通过）
- 推断依据：mechanism（hypothesis=true）

##### DLV-122 工程图（SVG）  ·  推断  ·  置信度 0.75

- 意图：三视图 + 名义尺寸 + 公差说明
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-092 三视图尺寸与 STL 包围盒一致（脚本比对）
- 推断依据：mechanism（hypothesis=true）
- 说明：非 STEP/GB 标准图框，标注为“名义尺寸草图”

#### DLV-13 BOM 与采购  ·  推断  ·  置信度 0.7

- 意图：件号、数量、价格与交期
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### DLV-131 BOM 与采购清单  ·  推断  ·  置信度 0.7

- 意图：外购件 + 自制件 + 紧固件
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-093 每行有件号、数量、来源；价格标注“参考价/未询价”
- 推断依据：mechanism（hypothesis=true）

#### DLV-14 说明书与视频  ·  推断  ·  置信度 0.7

- 意图：使用、装配与演示
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### DLV-141 使用说明书  ·  推断  ·  置信度 0.7

- 意图：开机、校准、飞行、充电与存放
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-094 按说明可完成一次完整起降，且安全提示在前
- 推断依据：mechanism（hypothesis=true）

##### DLV-142 装配说明与安装动画  ·  推断  ·  置信度 0.65

- 意图：爆炸顺序 + GIF/HTML 动画
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-095 每个装配步骤有顺序号与检查点；动画与爆炸矩阵一致
- 推断依据：mechanism（hypothesis=true）
- 说明：GIF 由脚本绘制，不是实拍视频

#### DLV-15 交付回执  ·  推断  ·  置信度 0.9

- 意图：签收、验收结论与遗留项
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### DLV-151 交付回执  ·  推断  ·  置信度 0.9

- 意图：列出交付物、缺口与签字栏
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-096 回执列出全部交付物与未完成项，签字栏未签则视为未交付
- 推断依据：mechanism（hypothesis=true）

### ELE-01 电子电气  ·  推断  ·  置信度 0.7

- 意图：供电、控制、驱动与接口
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）；evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### ELE-11 供电与电池  ·  推断  ·  置信度 0.65

- 意图：电压平台、容量与保护
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### ELE-111 4S 动力电池  ·  推断  ·  置信度 0.65

- 意图：14.8V 锂聚合物，带 XT60 与平衡头
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-075 电池容量与放电倍率满足续航指标，且低压保护阈值写入固件
- 推断依据：mechanism（hypothesis=true）

##### ELE-112 分电与保护  ·  推断  ·  置信度 0.55

- 意图：分电板、保险与反接保护
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-076 任一路短路时保险先断，不烧主控
- 推断依据：mechanism（hypothesis=true）

#### ELE-12 主控板  ·  推断  ·  置信度 0.7

- 意图：飞控 PCB 的功能块、层叠与接口
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### ELE-121 ATL-FC4 飞控板  ·  推断  ·  置信度 0.7

- 意图：60×45mm 两层板，含 IMU、气压计、四路电调接口、图传接口
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-077 Gerber 七层齐全，DFM 无硬违规，门禁输出 fab-package.zip；AC-078 BOM/CPL 与板文件同批哈希一致
- 推断依据：mechanism（hypothesis=true）
- 说明：由 product-chain/pcb_build.py 生成并由 pcb-output 门禁判定

### FW-01 固件算法  ·  推断  ·  置信度 0.55

- 意图：控制律、状态机与通信
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### FW-11 姿态控制  ·  推断  ·  置信度 0.55

- 意图：串级 PID 与失效保护
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### FW-111 姿态控制回路  ·  推断  ·  置信度 0.65

- 意图：角度外环 P + 角速度内环 PID，400 Hz 调度；增益与主机测试见固件仓
- 证据：evidence/flow_handwritten.md（手绘流程转录）；work/atlas4/firmware/include/flight_config.h（增益与调度常量）；work/atlas4/firmware/test_results.json（主机阶跃测试）
- 依赖：—
- 验收：AC-079 阶跃响应超调 ≤ 20%，且参数有记录可复现
- 推断依据：mechanism（hypothesis=true）
- 实现步骤：400 Hz 读 IMU 角速度与姿态 → 角度外环输出角速度设定，限幅 ±2 rad/s → 角速度 PID：Kp 2.5 / Ki 12.0 / 积分限幅 0.5 → 输出到四路混控 → 主机阶跃：0.2 rad 超调 0.84%，稳定 0.52 s
- 说明：主机参考模型验证；实机未飞，台架项见 TST-111 与 functional_test

##### FW-112 失效保护  ·  推断  ·  置信度 0.6

- 意图：低电、失联、姿态发散三类保护，阈值写入 flight_config.h
- 证据：evidence/flow_handwritten.md（手绘流程转录）；work/atlas4/firmware/include/flight_config.h（失效保护阈值）；work/atlas4/firmware/test_results.json（失效保护单元测试）
- 依赖：—
- 验收：AC-080 三类保护各有触发阈值与动作，可在台架复现
- 推断依据：mechanism（hypothesis=true）
- 实现步骤：低电：单体 <3.50 V 持续 2 s → 油门上限 0.45；<3.20 V → 0.25 → 失联：链路超时 0.5 s → 返航，油门上限 0.50 → 姿态发散：倾角 >45° 或角速度 >500 dps 持续 1 s → 姿态保护，油门 0 → 三类状态写入遥测 flags
- 说明：主机单元测试覆盖阈值与动作；台架复现未做

##### FW-113 引脚映射与接口定义  ·  已确认  ·  置信度 0.85

- 意图：把 ATL-FC4 网表映射为 SPI1/TIM1/USART1/SWD/USB 固件接口，并与 netlist.json 逐网核对
- 证据：work/atlas4/firmware/pinmap.json（机器可读引脚映射）；work/atlas4/firmware/WIRING.md（接线表）
- 依赖：FW-11
- 验收：AC-097 引脚映射与接线表与 netlist.json 逐网一致：22 焊盘 / 8 连接器 / 35 脚位 / 8 NC 有理由，不一致即阻断
- 实现步骤：22 个 MCU 焊盘按网络建立信号表 → 连接器 J1–J8 脚位与 NC 理由落表 → 固件头文件与网表逐项比对
- 说明：网络/外设级 confirmed；LQFP-64 封装脚号未核对，见 CF-03

##### FW-114 固件实现与主机测试  ·  推断  ·  置信度 0.65

- 意图：400 Hz 串级控制、混控、失效保护、遥测帧的可移植实现，主机编译并跑单元测试
- 证据：work/atlas4/firmware/test_results.json（MSVC 主机 13/13）；work/atlas4/firmware/firmware_check.json（固件与接线校验 6/6）
- 依赖：FW-111、FW-112、FW-113
- 验收：AC-098 固件核心主机编译通过；阶跃超调 ≤20%、稳定 ≤1 s，混控/失效保护/解锁/遥测测试全过
- 推断依据：mechanism（hypothesis=true）
- 实现步骤：实现串级 PID 与混控 → 实现失效保护与解锁互锁 → 实现 CRC16 遥测帧 → MSVC 主机编译 → 13 例单元测试
- 说明：主机测试通过；目标机未交叉编译、未烧录

### MFG-01 制造工艺  ·  推断  ·  置信度 0.7

- 意图：板级制造、零件成型、装配与量产可行性
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### MFG-11 PCB 制造  ·  推断  ·  置信度 0.75

- 意图：Gerber → DFM → 打样
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### MFG-111 Gerber 与 DFM  ·  推断  ·  置信度 0.8

- 意图：七层制造文件 + 厂家能力基线比对
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-081 intake / gerber / dfm 三道报告 pass，硬违规为 0
- 推断依据：mechanism（hypothesis=true）

#### MFG-12 结构件成型  ·  推断  ·  置信度 0.7

- 意图：选材料、选工艺、出可制造模型
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### MFG-121 工艺路线  ·  推断  ·  置信度 0.7

- 意图：CNC 铝件 / SLS 尼龙 / 注塑外观件的分工
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-082 每个结构件有 process 与 material，且与 partgate 工艺库一致
- 推断依据：mechanism（hypothesis=true）

#### MFG-13 装配与工装  ·  推断  ·  置信度 0.6

- 意图：装配顺序、扭矩与定位工装
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### MFG-131 装配顺序与扭矩  ·  推断  ·  置信度 0.6

- 意图：先装起落架再合壳，M3 扭矩按预紧力反算
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-083 装配步骤可被无经验者照做，且每步有检查点
- 推断依据：mechanism（hypothesis=true）

#### MFG-14 量产可行性  ·  缺口  ·  置信度 0.35

- 意图：模具、节拍、成本与认证
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### MFG-141 量产门槛  ·  缺口  ·  置信度 0.35

- 意图：注塑模具、SMT 产线、认证与良率
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-084 列出模具费、起订量、认证项与良率假设，未取得的必须写“未取得”
- 推断依据：mechanism（hypothesis=true）
- 说明：无工厂报价与认证记录：只给假设区间，不当作结论

### PRD-01 产品定义  ·  已确认  ·  置信度 0.95

- 意图：这个产品做什么、给谁用、用什么指标判断做成了
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）；brief.md#L3-L4（本文件是「识图建模 → 实现方案 → 制造与交付」链路的文字输入。外观以主体帧为准，功能与指标以本文件为准；
两者冲突时以图像为准，并在 spec 的 conf）
- 依赖：—
- 验收：—

#### PRD-11 功能需求  ·  推断  ·  置信度 0.8

- 意图：必须完成的功能与优先级
- 证据：brief.md#L3-L4（本文件是「识图建模 → 实现方案 → 制造与交付」链路的文字输入。外观以主体帧为准，功能与指标以本文件为准；
两者冲突时以图像为准，并在 spec 的 conf）
- 依赖：—
- 验收：AC-001 三条核心功能各有一条可执行验收，缺一不改版
- 推断依据：none（hypothesis=true）

#### PRD-12 性能指标  ·  推断  ·  置信度 0.7

- 意图：可测量的指标与目标值
- 证据：brief.md#L3-L4（本文件是「识图建模 → 实现方案 → 制造与交付」链路的文字输入。外观以主体帧为准，功能与指标以本文件为准；
两者冲突时以图像为准，并在 spec 的 conf）；evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-002 续航、载重、图传距离三项均有目标值与测量方法
- 推断依据：none（hypothesis=true）

#### PRD-13 约束与合规  ·  推断  ·  置信度 0.6

- 意图：尺寸、重量、成本与认证边界
- 证据：brief.md#L3-L4（本文件是「识图建模 → 实现方案 → 制造与交付」链路的文字输入。外观以主体帧为准，功能与指标以本文件为准；
两者冲突时以图像为准，并在 spec 的 conf）
- 依赖：—
- 验收：AC-003 列出适用标准；未取得的认证必须写“未认证”，不得暗示已通过
- 推断依据：none（hypothesis=true）
- 说明：安规/EMC/无线电认证未做，只列清单

### STR-01 结构工程  ·  推断  ·  置信度 0.8

- 意图：承载路径、连接方式、零件选型与数学校核
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）；evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### STR-11 结构方案  ·  推断  ·  置信度 0.75

- 意图：主承力路径与工程件划分（从零件库选型或自定义）
- 证据：evidence/flow_handwritten.md（手绘流程转录）；evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-111 底盘承接板  ·  推断  ·  置信度 0.7

- 意图：承飞控、电池与四臂根
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-043 底盘承接板 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-044 底盘承接板 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 M1；尺寸按名义假设，见 STR-13

##### STR-112 电池仓框  ·  推断  ·  置信度 0.7

- 意图：电池定位与插拔导向
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-045 电池仓框 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-046 电池仓框 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 M1.2；尺寸按名义假设，见 STR-13

##### STR-113 左前机臂  ·  推断  ·  置信度 0.7

- 意图：连接机身与左前动力单元
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-047 左前机臂 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-048 左前机臂 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 M2.1；尺寸按名义假设，见 STR-13

##### STR-114 右前机臂  ·  推断  ·  置信度 0.7

- 意图：连接机身与右前动力单元
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-049 右前机臂 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-050 右前机臂 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 M2.2；尺寸按名义假设，见 STR-13

##### STR-115 左后机臂  ·  推断  ·  置信度 0.7

- 意图：连接机身与左后动力单元
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-051 左后机臂 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-052 左后机臂 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 M2.3；尺寸按名义假设，见 STR-13

##### STR-116 右后机臂  ·  推断  ·  置信度 0.7

- 意图：连接机身与右后动力单元
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-053 右后机臂 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-054 右后机臂 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 M2.4；尺寸按名义假设，见 STR-13

##### STR-117 左起落架腿  ·  推断  ·  置信度 0.7

- 意图：起降支撑与落地缓冲
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-055 左起落架腿 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-056 左起落架腿 的材料与工艺可解析（pa12 / sls），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 M5.1；尺寸按名义假设，见 STR-13

##### STR-118 右起落架腿  ·  推断  ·  置信度 0.7

- 意图：起降支撑与落地缓冲
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-057 右起落架腿 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-058 右起落架腿 的材料与工艺可解析（pa12 / sls），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 M5.2；尺寸按名义假设，见 STR-13

##### STR-119 云台支架  ·  推断  ·  置信度 0.7

- 意图：相机三轴增稳的固定基座
- 证据：evidence/frame.jpg（主体正视帧 2240×1680）
- 依赖：—
- 验收：AC-059 云台支架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-060 云台支架 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 M4.1；尺寸按名义假设，见 STR-13

#### STR-12 连接与紧固  ·  推断  ·  置信度 0.65

- 意图：接口自由度、紧固件与防松
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-121 螺纹连接与预紧  ·  推断  ·  置信度 0.65

- 意图：M3 螺钉把机臂压紧在底盘上，预紧力可复算
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-061 给出预紧力与拧紧扭矩，且预紧力 ≤ 0.7×Sy×As
- 推断依据：mechanism（hypothesis=true）

##### STR-122 接口与自由度约束  ·  推断  ·  置信度 0.6

- 意图：每个配合面约束哪些自由度，是否过约束
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-062 六自由度逐项有归属，无重复约束（partgate G1 通过）
- 推断依据：mechanism（hypothesis=true）

#### STR-13 数学陈述  ·  推断  ·  置信度 0.7

- 意图：解释原理与基本设计公式，既是计算书也是设计纲领
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-131 悬臂梁弯曲校核  ·  推断  ·  置信度 0.72

- 意图：σ = M·c/I，δ = F·L³/(3EI)，判断机臂与起落架是否屈服/超差
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-063 悬臂梁弯曲校核 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

##### STR-132 误差预算（RSS）  ·  推断  ·  置信度 0.72

- 意图：RSS = √Σeᵢ²，与允许偏差比较，判断装配后能否达标
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-064 误差预算（RSS） 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

##### STR-133 热漂移  ·  推断  ·  置信度 0.72

- 意图：ΔL = α·L·ΔT，判断温升对相机基线的影响
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-065 热漂移 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

##### STR-134 一阶模态与共振裕度  ·  推断  ·  置信度 0.72

- 意图：f₁ = (β₁²/2π)·√(EI/(ρAL⁴))，避开电机激励频率 ±20%
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-066 一阶模态与共振裕度 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

##### STR-135 质量与推重比  ·  推断  ·  置信度 0.72

- 意图：T/W = Σ推力 / (m·g)，判断能否悬停与机动
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-067 质量与推重比 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

#### STR-14 仿真与校核  ·  缺口  ·  置信度 0.3

- 意图：结构 / 热 / 电磁 / 运动四类仿真
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-141 结构仿真  ·  缺口  ·  置信度 0.3

- 意图：FEA 求应力云图与变形（当前只有梁理论手算）
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-068 结构仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成
- 推断依据：mechanism（hypothesis=true）
- 说明：环境无 FEA/CFD 求解器：本回合只做闭式手算，仿真明确标 gap

##### STR-142 热仿真  ·  缺口  ·  置信度 0.3

- 意图：芯片结温与舱内温升（当前只有一维热阻估算）
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-069 热仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成
- 推断依据：mechanism（hypothesis=true）
- 说明：环境无 FEA/CFD 求解器：本回合只做闭式手算，仿真明确标 gap

##### STR-143 电磁兼容仿真  ·  缺口  ·  置信度 0.3

- 意图：辐射发射与线束串扰（当前未做）
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-070 电磁兼容仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成
- 推断依据：mechanism（hypothesis=true）
- 说明：环境无 FEA/CFD 求解器：本回合只做闭式手算，仿真明确标 gap

##### STR-144 运动 / 气动仿真  ·  缺口  ·  置信度 0.3

- 意图：桨盘载荷与姿态响应（当前未做）
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-071 运动 / 气动仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成
- 推断依据：mechanism（hypothesis=true）
- 说明：环境无 FEA/CFD 求解器：本回合只做闭式手算，仿真明确标 gap

#### STR-15 零件库与选型  ·  推断  ·  置信度 0.75

- 意图：现成件优先：电机、桨、紧固件、轴承
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-151 电机与桨叶选型  ·  推断  ·  置信度 0.7

- 意图：按推重比与桨盘载荷选现成电机/桨，不自定义
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-072 电机与桨叶选型 的每个外购件都有料号、许可、库存与来源
- 推断依据：mechanism（hypothesis=true）

##### STR-152 紧固件与轴承选型  ·  推断  ·  置信度 0.7

- 意图：M3 内六角 + 法兰轴承，记录料号与许可
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-073 紧固件与轴承选型 的每个外购件都有料号、许可、库存与来源
- 推断依据：mechanism（hypothesis=true）

##### STR-153 材料与工艺选型  ·  推断  ·  置信度 0.7

- 意图：承力件用 6061-T6，缓冲件用 PA12，外观件注塑
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-074 材料与工艺选型 的每个外购件都有料号、许可、库存与来源
- 推断依据：mechanism（hypothesis=true）

### TST-01 测试验证  ·  推断  ·  置信度 0.55

- 意图：板级、结构、功能与反馈
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### TST-11 板级测试  ·  缺口  ·  置信度 0.3

- 意图：上电、ICT 与功能测试
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### TST-111 上电与功能测试  ·  缺口  ·  置信度 0.3

- 意图：限流上电、各电源轨电压、IMU 自检
- 证据：evidence/flow_handwritten.md（手绘流程转录）；work/atlas4/test/functional_test.json（FT-P01 / FT-P02 阈值与步骤）
- 依赖：—
- 验收：AC-085 各电源轨电压在 ±5% 内，IMU 静止零偏在数据手册范围内
- 推断依据：mechanism（hypothesis=true）
- 实现步骤：限流 100 mA 上电 → 测 +5V / VDD33，判 ±5% → 测 3V3 纹波，判 ≤50 mV → 板静止 60 s，读 IMU 零偏 → 记录原始数据并判定
- 说明：无实物板与治具，测试未执行；阈值见 functional_test.json FT-P01/P02

##### TST-112 静态一致性与接口测试  ·  已确认  ·  置信度 0.9

- 意图：引脚映射、连接器接线、电源轨、CRC 的脚本一致性测试
- 证据：work/atlas4/firmware/firmware_check.json（6/6 pass）
- 依赖：FW-113
- 验收：AC-099 静态一致性测试 6/6 通过，记录阈值与实测值
- 实现步骤：网表→引脚映射逐网比对 → 连接器脚位与 NC 比对 → 5V/3V3 工作点算术 → CRC 已知向量
- 说明：脚本执行，非上电实测

##### TST-113 固件主机单元测试  ·  已确认  ·  置信度 0.85

- 意图：控制回路、混控、失效保护、解锁、遥测的主机编译与单元测试
- 证据：work/atlas4/firmware/test_results.json（13/13）
- 依赖：FW-114
- 验收：AC-100 主机单元测试 ≥10 例且 0 失败，失败即阻断
- 实现步骤：MSVC /std:c11 编译 → 13 例测试 → 失败即非零退出
- 说明：不是目标机在环；无硬件

#### TST-12 结构与装配测试  ·  推断  ·  置信度 0.5

- 意图：尺寸、干涉与振动
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### TST-121 尺寸与干涉检查  ·  推断  ·  置信度 0.5

- 意图：包围盒间隙与装配干涉粗筛
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-086 同层零件 AABB 间隙 ≥ 0.5 mm，或写明允许接触
- 推断依据：mechanism（hypothesis=true）
- 说明：AABB 粗筛，不等同于真实干涉分析

#### TST-13 多端反馈与监测  ·  缺口  ·  置信度 0.3

- 意图：主观反馈与客观监测各自怎么采、怎么判
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### TST-131 主观反馈采集  ·  缺口  ·  置信度 0.3

- 意图：试飞员对抖动、噪声、手感的评分表
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-087 ≥5 名试飞员按 5 级量表评分，且记录机型/电池/风速
- 推断依据：mechanism（hypothesis=true）
- 说明：无试飞数据，只给采集表模板

##### TST-132 客观监测指标  ·  缺口  ·  置信度 0.3

- 意图：日志里的振动 RMS、温升、电流峰值
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-088 每架次日志落盘，指标超阈值自动标记
- 推断依据：mechanism（hypothesis=true）
- 说明：无实机日志

#### TST-14 飞行与功能测试  ·  缺口  ·  置信度 0.3

- 意图：整机功能闭环与失效保护
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### TST-141 悬停与失效保护测试  ·  缺口  ·  置信度 0.3

- 意图：悬停 5 分钟、低电返航、失控保护
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-089 三项测试各有通过判据与原始记录
- 推断依据：mechanism（hypothesis=true）
- 说明：未试飞

## 3. 验收清单

| ID | 节点 | 判据 | 方式 |
|---|---|---|---|
| AC-001 | PRD-11 | 三条核心功能各有一条可执行验收，缺一不改版 | 脚本 |
| AC-002 | PRD-12 | 续航、载重、图传距离三项均有目标值与测量方法 | 脚本 |
| AC-003 | PRD-13 | 列出适用标准；未取得的认证必须写“未认证”，不得暗示已通过 | 脚本 |
| AC-004 | APP-111 | 上壳 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-005 | APP-111 | 上壳 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-006 | APP-112 | 底部电池仓 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-007 | APP-112 | 底部电池仓 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-008 | APP-121 | 左机臂 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-009 | APP-121 | 左机臂 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-010 | APP-122 | 右机臂 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-011 | APP-122 | 右机臂 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-012 | APP-123 | 后机臂 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-013 | APP-123 | 后机臂 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-014 | APP-124 | 前机臂 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-015 | APP-124 | 前机臂 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-016 | APP-131 | 左电机 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-017 | APP-131 | 左电机 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-018 | APP-132 | 左桨叶 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-019 | APP-132 | 左桨叶 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-020 | APP-133 | 右电机 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-021 | APP-133 | 右电机 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-022 | APP-134 | 右桨叶 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-023 | APP-134 | 右桨叶 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-024 | APP-135 | 上电机 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-025 | APP-135 | 上电机 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-026 | APP-136 | 上桨叶 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-027 | APP-136 | 上桨叶 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-028 | APP-141 | 云台支架 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-029 | APP-141 | 云台支架 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-030 | APP-142 | 镜头 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-031 | APP-142 | 镜头 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-032 | APP-151 | 左起落架 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-033 | APP-151 | 左起落架 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-034 | APP-152 | 右起落架 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-035 | APP-152 | 右起落架 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-036 | APP-153 | 左脚垫 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-037 | APP-153 | 左脚垫 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-038 | APP-154 | 右脚垫 的轮廓与图像 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-039 | APP-154 | 右脚垫 的材质与色系在交付包中有记录（不混淆分析色与渲染基色） | 脚本 |
| AC-040 | APP-161 | 分型面沿最大投影轮廓，无侧向倒扣（否则必须写侧抽机构） | 脚本 |
| AC-041 | APP-162 | 合模后壁厚 ≥ 1.2 mm，且电机座安装面平面度 ≤ 0.1 mm | 脚本 |
| AC-042 | APP-163 | 落地冲击 2 倍自重下不屈服（见 STR-117/118 校核） | 脚本 |
| AC-043 | STR-111 | 底盘承接板 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-044 | STR-111 | 底盘承接板 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图 | 脚本 |
| AC-045 | STR-112 | 电池仓框 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-046 | STR-112 | 电池仓框 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图 | 脚本 |
| AC-047 | STR-113 | 左前机臂 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-048 | STR-113 | 左前机臂 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图 | 脚本 |
| AC-049 | STR-114 | 右前机臂 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-050 | STR-114 | 右前机臂 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图 | 脚本 |
| AC-051 | STR-115 | 左后机臂 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-052 | STR-115 | 左后机臂 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图 | 脚本 |
| AC-053 | STR-116 | 右后机臂 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-054 | STR-116 | 右后机臂 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图 | 脚本 |
| AC-055 | STR-117 | 左起落架腿 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-056 | STR-117 | 左起落架腿 的材料与工艺可解析（pa12 / sls），且有名义尺寸图 | 脚本 |
| AC-057 | STR-118 | 右起落架腿 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-058 | STR-118 | 右起落架腿 的材料与工艺可解析（pa12 / sls），且有名义尺寸图 | 脚本 |
| AC-059 | STR-119 | 云台支架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-060 | STR-119 | 云台支架 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图 | 脚本 |
| AC-061 | STR-121 | 给出预紧力与拧紧扭矩，且预紧力 ≤ 0.7×Sy×As | 脚本 |
| AC-062 | STR-122 | 六自由度逐项有归属，无重复约束（partgate G1 通过） | 脚本 |
| AC-063 | STR-131 | 悬臂梁弯曲校核 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-064 | STR-132 | 误差预算（RSS） 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-065 | STR-133 | 热漂移 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-066 | STR-134 | 一阶模态与共振裕度 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-067 | STR-135 | 质量与推重比 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-068 | STR-141 | 结构仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成 | 脚本 |
| AC-069 | STR-142 | 热仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成 | 脚本 |
| AC-070 | STR-143 | 电磁兼容仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成 | 脚本 |
| AC-071 | STR-144 | 运动 / 气动仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成 | 脚本 |
| AC-072 | STR-151 | 电机与桨叶选型 的每个外购件都有料号、许可、库存与来源 | 脚本 |
| AC-073 | STR-152 | 紧固件与轴承选型 的每个外购件都有料号、许可、库存与来源 | 脚本 |
| AC-074 | STR-153 | 材料与工艺选型 的每个外购件都有料号、许可、库存与来源 | 脚本 |
| AC-075 | ELE-111 | 电池容量与放电倍率满足续航指标，且低压保护阈值写入固件 | 脚本 |
| AC-076 | ELE-112 | 任一路短路时保险先断，不烧主控 | 脚本 |
| AC-077 | ELE-121 | Gerber 七层齐全，DFM 无硬违规，门禁输出 fab-package.zip | 脚本 |
| AC-078 | ELE-121 | BOM/CPL 与板文件同批哈希一致 | 脚本 |
| AC-079 | FW-111 | 阶跃响应超调 ≤ 20%，且参数有记录可复现 | 脚本 |
| AC-080 | FW-112 | 三类保护各有触发阈值与动作，可在台架复现 | 脚本 |
| AC-081 | MFG-111 | intake / gerber / dfm 三道报告 pass，硬违规为 0 | 脚本 |
| AC-082 | MFG-121 | 每个结构件有 process 与 material，且与 partgate 工艺库一致 | 脚本 |
| AC-083 | MFG-131 | 装配步骤可被无经验者照做，且每步有检查点 | 脚本 |
| AC-084 | MFG-141 | 列出模具费、起订量、认证项与良率假设，未取得的必须写“未取得” | 脚本 |
| AC-085 | TST-111 | 各电源轨电压在 ±5% 内，IMU 静止零偏在数据手册范围内 | 脚本 |
| AC-086 | TST-121 | 同层零件 AABB 间隙 ≥ 0.5 mm，或写明允许接触 | 脚本 |
| AC-087 | TST-131 | ≥5 名试飞员按 5 级量表评分，且记录机型/电池/风速 | 脚本 |
| AC-088 | TST-132 | 每架次日志落盘，指标超阈值自动标记 | 脚本 |
| AC-089 | TST-141 | 三项测试各有通过判据与原始记录 | 脚本 |
| AC-090 | DLV-111 | 公式、输入、结果、假设四项齐全，且与 STR-13 计算一致 | 脚本 |
| AC-091 | DLV-121 | STL 水密、流形、朝向一致（partgate G2 通过） | 脚本 |
| AC-092 | DLV-122 | 三视图尺寸与 STL 包围盒一致（脚本比对） | 脚本 |
| AC-093 | DLV-131 | 每行有件号、数量、来源；价格标注“参考价/未询价” | 脚本 |
| AC-094 | DLV-141 | 按说明可完成一次完整起降，且安全提示在前 | 脚本 |
| AC-095 | DLV-142 | 每个装配步骤有顺序号与检查点；动画与爆炸矩阵一致 | 脚本 |
| AC-096 | DLV-151 | 回执列出全部交付物与未完成项，签字栏未签则视为未交付 | 脚本 |
| AC-097 | FW-113 | 引脚映射与接线表与 netlist.json 逐网一致：22 焊盘 / 8 连接器 / 35 脚位 / 8 NC 有理由，不一致即阻断 | 脚本 |
| AC-098 | FW-114 | 固件核心主机编译通过；阶跃超调 ≤20%、稳定 ≤1 s，混控/失效保护/解锁/遥测测试全过 | 脚本 |
| AC-099 | TST-112 | 静态一致性测试 6/6 通过，记录阈值与实测值 | 脚本 |
| AC-100 | TST-113 | 主机单元测试 ≥10 例且 0 失败，失败即阻断 | 脚本 |

## 4. 冲突与缺口

- CF-01（待判定）：输入只有单张正视照片，无侧视/俯视；手绘流程要求结构计算与验证 → 厚度/深度按名义假设补齐，相关节点标 inferred，禁止写 confirmed
- CF-02（待判定）：上游 G4 软失败：L3 基元 M1.2.1 / M2.1.1 / M3.2.1 与拟合几何不一致 → L3 只作为建模基元，不进入采购 BOM；工程件按父件轴向尺寸取名
- CF-03（待判定）：手绘流程要求 PCB 打样与板级物理测试，本环境无 kicad-cli 与工厂 → 生成可被 DFM 校验的 Gerber/BOM，打样与实测标 gap
- CF-03（待判定）：netlist 的 pin 是原理图级编号，未与 STM32F405 LQFP-64 datasheet 逐脚核对；固件 pinmap 只到网络/外设级 → FW-113 按网络/外设级 confirmed；package_pin=null，上板前逐脚核对
- CF-04（待判定）：功能测试只执行了脚本与主机单元测试；上电、台架频响、试飞未执行 → executed/pending 分开记录；pending 给阈值与步骤，不写实测通过

未解决缺口：
- MFG-14 量产可行性：—
- MFG-141 量产门槛：无工厂报价与认证记录：只给假设区间，不当作结论
- STR-14 仿真与校核：—
- STR-141 结构仿真：环境无 FEA/CFD 求解器：本回合只做闭式手算，仿真明确标 gap
- STR-142 热仿真：环境无 FEA/CFD 求解器：本回合只做闭式手算，仿真明确标 gap
- STR-143 电磁兼容仿真：环境无 FEA/CFD 求解器：本回合只做闭式手算，仿真明确标 gap
- STR-144 运动 / 气动仿真：环境无 FEA/CFD 求解器：本回合只做闭式手算，仿真明确标 gap
- TST-11 板级测试：—
- TST-111 上电与功能测试：无实物板与治具，测试未执行；阈值见 functional_test.json FT-P01/P02
- TST-13 多端反馈与监测：—
- TST-131 主观反馈采集：无试飞数据，只给采集表模板
- TST-132 客观监测指标：无实机日志
- TST-14 飞行与功能测试：—
- TST-141 悬停与失效保护测试：未试飞

## 5. 版本谱系

- 版本链：v1 → v2
- 来源变更：CR-001

---

_本文档由 spec 渲染生成，请勿手改；改方案请改 spec 或提 CR。_
