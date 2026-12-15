# LUMA One 掌上共生 AI 终端 实现方案（v1）

| 项 | 值 |
|---|---|
| 版本 | v1（已冻结 2026-12-15T08:39:07+08:00）|
| profile | product-hardware |
| 证据源 | C:\Users\29427\Desktop\参赛作品\work\luma\brief.md |
| 证据指纹 | `c621236df0a8` |
| 结构 | 112 节点 · 已确认 13 · 推断 80 · 缺口 19 |
| 验收项 | 93 |
| 冲突 | 3 |

## 1. 产品定义

- 目标：把一份设计稿与文字要求编译成可制造、可验收、可改版的概念工程资产
- 用户：移动办公者、现场工程师
- 范围：概念设计 → 外观拆解 → 工程件 → 载板 PCB → 制造与交付；未做处标 gap

## 2. 结构拆解

### APP-01 外观拆解  ·  已确认  ·  置信度 0.95

- 意图：从设计稿拆出的外观件，以及合模 / 分件关系
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：—

#### APP-11 外壳组  ·  已确认  ·  置信度 1.0

- 意图：包覆与防护，手指主要接触面
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：—
- 说明：原图 bbox [0.1, 0.2, 0.8, 0.6]，visibility=visible

##### APP-111 上壳  ·  已确认  ·  置信度 1.0

- 意图：正面薄壁抽壳件，压住显示压圈
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-007 上壳 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-008 上壳 的材质与色系在交付包中有记录

##### APP-112 下壳  ·  推断  ·  置信度 0.75

- 意图：背面薄壁抽壳件，藏螺钉与底座触点
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-009 下壳 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-010 下壳 的材质与色系在交付包中有记录
- 推断依据：occlusion（hypothesis=true）

##### APP-113 中框  ·  推断  ·  置信度 0.75

- 意图：6061-T6 承力板，兼作天线地与螺钉基座
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-011 中框 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-012 中框 的材质与色系在交付包中有记录
- 推断依据：occlusion（hypothesis=true）

##### APP-114 显示压圈  ·  已确认  ·  置信度 1.0

- 意图：把 2.1 英寸光带压在壳体内，遮住灯珠边缘
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-013 显示压圈 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-014 显示压圈 的材质与色系在交付包中有记录

#### APP-12 电池舱  ·  推断  ·  置信度 0.75

- 意图：电池承载、限位与隔热
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：—
- 推断依据：occlusion（hypothesis=true）
- 说明：原图 bbox [0.2, 0.34, 0.3, 0.3]，visibility=partial

##### APP-121 电池托架  ·  推断  ·  置信度 0.75

- 意图：托住 4800 mAh 固态电池，留 0.3 mm 膨胀间隙
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-015 电池托架 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-016 电池托架 的材质与色系在交付包中有记录
- 推断依据：occlusion（hypothesis=true）

#### APP-13 影像模组  ·  已确认  ·  置信度 1.0

- 意图：12MP 物理快门相机与蓝宝石窗
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：—
- 说明：原图 bbox [0.62, 0.3, 0.1, 0.12]，visibility=visible

##### APP-131 相机支架  ·  已确认  ·  置信度 1.0

- 意图：固定相机模组，保证光轴与上壳窗口同轴
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-017 相机支架 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-018 相机支架 的材质与色系在交付包中有记录

#### APP-14 侧框  ·  已确认  ·  置信度 1.0

- 意图：左右侧缓冲胶条，跌落到地时先着地
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：—
- 说明：原图 bbox [0.1, 0.3, 0.8, 0.4]，visibility=visible

##### APP-141 左侧胶条  ·  已确认  ·  置信度 1.0

- 意图：左侧缓冲与握持摩擦
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-019 左侧胶条 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-020 左侧胶条 的材质与色系在交付包中有记录

##### APP-142 右侧胶条  ·  已确认  ·  置信度 1.0

- 意图：右侧缓冲与握持摩擦
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-021 右侧胶条 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-022 右侧胶条 的材质与色系在交付包中有记录

#### APP-15 底座  ·  推断  ·  置信度 0.75

- 意图：桌面充电与有线回传
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：—
- 推断依据：occlusion（hypothesis=true）
- 说明：原图 bbox [0.14, 0.7, 0.72, 0.22]，visibility=partial

##### APP-151 底座本体  ·  推断  ·  置信度 0.75

- 意图：承托整机，藏 pogo 弹针与磁吸环
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-023 底座本体 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-024 底座本体 的材质与色系在交付包中有记录
- 推断依据：occlusion（hypothesis=true）

##### APP-152 触点支架  ·  推断  ·  置信度 0.75

- 意图：固定 4 枚 pogo 弹针，保证 0.1 mm 共面
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-025 触点支架 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-026 触点支架 的材质与色系在交付包中有记录
- 推断依据：occlusion（hypothesis=true）

#### APP-16 交互件  ·  推断  ·  置信度 0.75

- 意图：单键、边缘压感与触觉反馈
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：—
- 推断依据：occlusion（hypothesis=true）
- 说明：原图 bbox [0.74, 0.42, 0.1, 0.1]，visibility=partial

##### APP-161 按键帽  ·  已确认  ·  置信度 1.0

- 意图：盲操作主键，表面有触觉刻线
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-027 按键帽 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-028 按键帽 的材质与色系在交付包中有记录

##### APP-162 按键支架  ·  推断  ·  置信度 0.75

- 意图：固定轻触开关与压感 FPC
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-029 按键支架 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-030 按键支架 的材质与色系在交付包中有记录
- 推断依据：occlusion（hypothesis=true）

#### APP-17 挂绳件  ·  已确认  ·  置信度 1.0

- 意图：颈挂与腕带固定
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：—
- 说明：原图 bbox [0.8, 0.18, 0.06, 0.06]，visibility=visible

##### APP-171 挂绳耳  ·  已确认  ·  置信度 1.0

- 意图：与下壳一体或粘接的受力耳
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-031 挂绳耳 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm）；AC-032 挂绳耳 的材质与色系在交付包中有记录

#### APP-81 计算模块 SoM  ·  推断  ·  置信度 0.6

- 意图：外购 3nm 异构 AI SoM：45 TOPS NPU + 16GB LPDDR5X + 512GB UFS4
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-033 计算模块 SoM 的接口与包络写入 spec，外购件不逆向
- 推断依据：occlusion（hypothesis=true）
- 说明：外购/待成熟总成：只定义接口与包络，不自制

#### APP-82 固态电池  ·  推断  ·  置信度 0.6

- 意图：外购 4800 mAh 固态电池包（1S，带 NTC 与保护板）
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-034 固态电池 的接口与包络写入 spec，外购件不逆向
- 推断依据：occlusion（hypothesis=true）
- 说明：外购/待成熟总成：只定义接口与包络，不自制

#### APP-83 microLED 光带  ·  推断  ·  置信度 0.6

- 意图：外购 2.1 英寸环形 microLED 显示模组（1200 nits / 120 Hz）
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-035 microLED 光带 的接口与包络写入 spec，外购件不逆向
- 推断依据：occlusion（hypothesis=true）
- 说明：外购/待成熟总成：只定义接口与包络，不自制

#### APP-84 相机模组  ·  推断  ·  置信度 0.6

- 意图：外购 12MP 模组，带机械快门与硬件断电
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-036 相机模组 的接口与包络写入 spec，外购件不逆向
- 推断依据：occlusion（hypothesis=true）
- 说明：外购/待成熟总成：只定义接口与包络，不自制

#### APP-91 合模与分件  ·  推断  ·  置信度 0.55

- 意图：哪些外观件合为一个模具件，分型面放在哪里
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### APP-911 上壳 / 下壳分件  ·  推断  ·  置信度 0.6

- 意图：要拆机维修，上下壳分件，四周 R10 圆角对齐
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-037 分型面沿最大投影轮廓，无侧向倒扣
- 推断依据：mechanism（hypothesis=true）

##### APP-912 显示压圈独立  ·  推断  ·  置信度 0.55

- 意图：压住 microLED 光带，遮住灯珠边缘
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-038 压圈与上壳单边间隙 0.10–0.20 mm，不夹伤光带
- 推断依据：mechanism（hypothesis=true）

##### APP-913 侧胶条与壳体同色系  ·  推断  ·  置信度 0.5

- 意图：左右胶条先着地，吸收 1.2 m 跌落能量
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-039 胶条硬度低于壳体，压缩 0.5 mm 后不与壳体干涉
- 推断依据：mechanism（hypothesis=true）

### DLV-01 交付  ·  推断  ·  置信度 0.7

- 意图：文档、模型、检验与回执
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### DLV-11 文档与教程  ·  推断  ·  置信度 0.7

- 意图：设计说明、教程、说明书、装配说明、BOM
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-091 每份文档的数字都能追溯到 JSON/报告
- 推断依据：mechanism（hypothesis=true）

#### DLV-12 模型与图纸  ·  推断  ·  置信度 0.75

- 意图：生产 STEP、可打印 STL、2D 生产图、公差表
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-092 STEP 由第三方内核回读通过，图纸与模型同尺寸口径
- 推断依据：mechanism（hypothesis=true）

#### DLV-13 首件检验与回执  ·  推断  ·  置信度 0.7

- 意图：FAI 模板 + 交付回执
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-093 FAI 项数 ≥40，实测值留空待填
- 推断依据：mechanism（hypothesis=true）

### ELE-01 电子电气  ·  推断  ·  置信度 0.7

- 意图：供电、计算、影像、音频、隐私与接口
- 证据：brief.md#L1-L8（设计稿正视图（单视图））；evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### ELE-11 供电与电池  ·  推断  ·  置信度 0.65

- 意图：电压平台、容量、充电与保护
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### ELE-111 1S 固态电池包  ·  推断  ·  置信度 0.6

- 意图：3.8 V / 4800 mAh / 18.24 Wh，带 NTC 与保护板
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-067 容量与放电倍率满足续航指标，且低压保护阈值写入固件
- 推断依据：mechanism（hypothesis=true）
- 说明：固态电芯为外购待成熟件（TRL 5）

##### ELE-112 buck + LDO 电源树  ·  推断  ·  置信度 0.7

- 意图：VBAT → 5 V（MP1584）→ 3.3 V（AMS1117），5 V 轨 1 A
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-068 纹波 ≤ 30 mV，5 V 压降 ≤ 3%，环路相位裕度 ≥ 45°
- 推断依据：mechanism（hypothesis=true）

##### ELE-113 底座充电与磁吸  ·  推断  ·  置信度 0.55

- 意图：底座内充电器对电池包充电，载板只取 5 V
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-069 pogo 4 触点接触电阻 ≤ 50 mΩ，反接不损坏
- 推断依据：mechanism（hypothesis=true）

#### ELE-12 主控与载板  ·  推断  ·  置信度 0.7

- 意图：载板功能块、层叠与接口
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### ELE-121 LUM-CB1 载板  ·  推断  ·  置信度 0.7

- 意图：60×45 mm 两层板：SoM 站点、IMU、环境光、电源、USB-C、显示/相机/音频/底座/调试
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-070 Gerber 七层齐全，DFM 无硬违规，门禁输出 fab-package.zip；AC-071 BOM/CPL 与板文件同批哈希一致；AC-072 ERC 硬项全过、布线 100% 布通
- 推断依据：mechanism（hypothesis=true）
- 说明：由 product-chain/pcb_build.py 生成，网表唯一事实源 netlist_luma.py

#### ELE-13 影像与显示  ·  推断  ·  置信度 0.65

- 意图：12MP 相机、microLED 光带与压圈
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### ELE-131 12MP 相机与硬件断电  ·  推断  ·  置信度 0.6

- 意图：机械快门 + 物理断路，按下即拍，只进本地加密分区
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-073 断路后相机电流 < 1 µA，且固件能读到断路状态
- 推断依据：mechanism（hypothesis=true）

##### ELE-132 microLED 光带与压圈  ·  推断  ·  置信度 0.55

- 意图：2.1 英寸 1200 nits / 120 Hz，压圈单边间隙 0.10–0.20 mm
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-074 亮度与色域达标，压圈不遮挡有效显示区
- 推断依据：mechanism（hypothesis=true）
- 说明：光带为外购待成熟件（TRL 6）

#### ELE-14 音频与触觉  ·  推断  ·  置信度 0.6

- 意图：四麦阵列、定向扬声器、线性马达
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### ELE-141 四麦阵列与定向声场  ·  推断  ·  置信度 0.55

- 意图：5 m 唤醒率 ≥95%，1 m 声压 78 dB
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-075 安静室内 100 次唤醒成功 ≥95 次，误唤醒 ≤1 次/24 h
- 推断依据：mechanism（hypothesis=true）

#### ELE-15 隐私与安全  ·  推断  ·  置信度 0.7

- 意图：硬件断路开关、安全元件、本地加密
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### ELE-151 麦克风 / 相机物理断路  ·  推断  ·  置信度 0.7

- 意图：拨杆在电路上真断电，不依赖固件
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-076 断路时麦克风偏置电流为 0，固件读到 GPIO 低电平
- 推断依据：mechanism（hypothesis=true）

#### ELE-16 天线与 EMC  ·  推断  ·  置信度 0.55

- 意图：WiFi/BT/UWB/60 GHz 共存与屏蔽
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### ELE-161 天线布局与地平面  ·  推断  ·  置信度 0.5

- 意图：中框兼作天线地，塑料壳体开窗
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-077 天线净空 ≥3 mm，整机 OTA 效率 ≥40%
- 推断依据：mechanism（hypothesis=true）

### FW-01 固件与 AI 运行时  ·  推断  ·  置信度 0.55

- 意图：唤醒、推理、光语、隐私与更新
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### FW-11 本地推理运行时  ·  推断  ·  置信度 0.55

- 意图：7B 模型 + 量化 + KV 缓存管理
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### FW-111 7B 本地推理  ·  推断  ·  置信度 0.55

- 意图：INT4 量化，首 token ≤600 ms，断网可用
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-078 首 token 与持续吞吐有记录，且掉网后功能不降级到不可用
- 推断依据：mechanism（hypothesis=true）

##### FW-112 云端分流与降级  ·  推断  ·  置信度 0.5

- 意图：本地做摘要/翻译/日程，云端做长文与检索
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-079 云端不可达时自动退回本地，不丢会话
- 推断依据：mechanism（hypothesis=true）

#### FW-12 唤醒与光语  ·  推断  ·  置信度 0.55

- 意图：离线唤醒、状态机与光语编码
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### FW-121 离线唤醒词  ·  推断  ·  置信度 0.5

- 意图：低功耗常驻，误唤醒可控
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-080 待机功耗 ≤2 mW，唤醒延迟 ≤300 ms
- 推断依据：mechanism（hypothesis=true）

##### FW-122 光语编码  ·  推断  ·  置信度 0.5

- 意图：颜色/流向/呼吸频率表达在听/在想/完成/拒绝/低电
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-081 五种状态 1 m 可辨，色弱用户有第二编码（亮度/节奏）
- 推断依据：mechanism（hypothesis=true）

#### FW-13 隐私与安全  ·  推断  ·  置信度 0.6

- 意图：本地优先、加密分区、审计
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### FW-131 本地加密分区  ·  推断  ·  置信度 0.6

- 意图：照片与转写只进本地加密盘，默认不上云
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-082 断网可用；上云必须逐次显式授权
- 推断依据：mechanism（hypothesis=true）

### MFG-01 制造工艺  ·  推断  ·  置信度 0.7

- 意图：板级制造、零件成型、装配与量产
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
- 验收：AC-083 intake / gerber / dfm 三道报告 pass，硬违规为 0
- 推断依据：mechanism（hypothesis=true）

#### MFG-12 结构件成型  ·  推断  ·  置信度 0.7

- 意图：选材料、选工艺、出可制造模型
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### MFG-121 工艺路线  ·  推断  ·  置信度 0.7

- 意图：CNC 铝件 / SLS 尼龙 / FDM 外壳样件 / 注塑量产
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-084 每个结构件有 process 与 material，且与 partgate 工艺库一致
- 推断依据：mechanism（hypothesis=true）

#### MFG-13 装配与工装  ·  推断  ·  置信度 0.6

- 意图：装配顺序、扭矩与定位工装
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### MFG-131 装配顺序与扭矩  ·  推断  ·  置信度 0.6

- 意图：先装中框与电池，再合壳，M3 扭矩按预紧力反算
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-085 装配步骤可被无经验者照做，且每步有检查点
- 推断依据：mechanism（hypothesis=true）

#### MFG-14 量产与成本  ·  缺口  ·  置信度 0.35

- 意图：模具、节拍、成本与认证
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### MFG-141 BOM 成本与模具  ·  缺口  ·  置信度 0.35

- 意图：小批量 100 台 BOM ≤2650 元，注塑模具未报价
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-086 每个价格标注“参考价（未询价）”，模具费单列
- 推断依据：mechanism（hypothesis=true）

### PRD-01 产品定义  ·  已确认  ·  置信度 0.95

- 意图：这个产品做什么、给谁用、用什么指标判断做成了
- 证据：brief.md#L1-L8（设计稿正视图（单视图））；brief.md#L17-L17（## 2. 功能要求）
- 依赖：—
- 验收：—

#### PRD-11 功能需求  ·  推断  ·  置信度 0.8

- 意图：常驻语音、在场感知、光语反馈、影像记录、隐私硬开关、底座协同
- 证据：brief.md#L17-L17（## 2. 功能要求）
- 依赖：—
- 验收：AC-001 六条功能各有一条可执行验收，缺一不改版
- 推断依据：none（hypothesis=true）

#### PRD-12 性能指标  ·  推断  ·  置信度 0.7

- 意图：96×61×9.8 mm / ≤92 g / 45 TOPS / 24 h 混合续航
- 证据：brief.md#L17-L17（## 2. 功能要求）
- 依赖：—
- 验收：AC-002 尺寸、重量、算力、续航四项均有目标值与测量方法
- 推断依据：none（hypothesis=true）

#### PRD-13 约束与合规  ·  推断  ·  置信度 0.6

- 意图：无线、电池、隐私与可维修性边界
- 证据：brief.md#L17-L17（## 2. 功能要求）
- 依赖：—
- 验收：AC-003 列出适用标准；未取得的认证写“未认证”，不得暗示已通过
- 推断依据：none（hypothesis=true）
- 说明：CE/FCC/3C 与电池运输认证未做，只列路径

#### PRD-14 技术前置与 TRL 分层  ·  缺口  ·  置信度 0.35

- 意图：哪些技术现在没有、要到什么成熟度才能量产
- 证据：brief.md#L17-L17（## 2. 功能要求）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）
- 说明：3nm SoC / 固态电池 / microLED 光带均为外购待成熟件，见 TECH_READINESS.md

##### PRD-141 3nm 异构 AI SoC（45 TOPS @ 8 W）  ·  缺口  ·  置信度 0.3

- 意图：本地 7B 模型首 token ≤600 ms 的算力前提
- 证据：brief.md#L17-L17（## 2. 功能要求）
- 依赖：—
- 验收：AC-004 给出 TDP、NPU 算力、内存带宽与降级方案（4nm + 云端分流）
- 推断依据：mechanism（hypothesis=true）
- 说明：TRL 6：工程样片，未规模量产

##### PRD-142 固态电池 4800 mAh（1S）  ·  缺口  ·  置信度 0.25

- 意图：9.8 mm 厚度内做到 24 h 续航的能量前提
- 证据：brief.md#L17-L17（## 2. 功能要求）
- 依赖：—
- 验收：AC-005 给出能量密度、循环寿命、膨胀率与半固态降级方案
- 推断依据：mechanism（hypothesis=true）
- 说明：TRL 5：A 样，循环 300 次容量保持待验证

##### PRD-143 2.1 英寸环形 microLED 光带  ·  缺口  ·  置信度 0.3

- 意图：1200 nits / 120 Hz 的光语载体
- 证据：brief.md#L17-L17（## 2. 功能要求）
- 依赖：—
- 验收：AC-006 给出亮度、像素密度、功耗与 AMOLED 降级方案
- 推断依据：mechanism（hypothesis=true）
- 说明：TRL 6：小批样品，成本仍高

### STR-01 结构工程  ·  推断  ·  置信度 0.8

- 意图：承载路径、连接方式、零件选型与数学校核
- 证据：brief.md#L1-L8（设计稿正视图（单视图））；evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### STR-11 结构方案  ·  推断  ·  置信度 0.75

- 意图：主承力路径与工程件划分
- 证据：evidence/flow_handwritten.md（手绘流程转录）；brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-111 中框承力板  ·  推断  ·  置信度 0.7

- 意图：承 SoM、电池与螺钉，兼作天线地
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-040 中框承力板 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-041 中框承力板 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 A1.3；尺寸按名义假设

##### STR-112 电池托架  ·  推断  ·  置信度 0.7

- 意图：托住电池，留膨胀间隙
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-042 电池托架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-043 电池托架 的材料与工艺可解析（pa12 / sls），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 A2.1；尺寸按名义假设

##### STR-113 相机支架  ·  推断  ·  置信度 0.7

- 意图：保证光轴与上壳窗口同轴
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-044 相机支架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-045 相机支架 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 A3.1；尺寸按名义假设

##### STR-114 触点支架  ·  推断  ·  置信度 0.7

- 意图：固定 4 枚 pogo 弹针共面
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-046 触点支架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-047 触点支架 的材料与工艺可解析（pa12 / sls），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 A5.2；尺寸按名义假设

##### STR-115 按键支架  ·  推断  ·  置信度 0.7

- 意图：固定轻触开关与压感 FPC
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-048 按键支架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-049 按键支架 的材料与工艺可解析（pa12 / sls），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 A6.2；尺寸按名义假设

##### STR-116 底座本体  ·  推断  ·  置信度 0.7

- 意图：承托整机，藏磁吸环与弹针
- 证据：brief.md#L1-L8（设计稿正视图（单视图））
- 依赖：—
- 验收：AC-050 底座本体 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN}；AC-051 底座本体 的材料与工艺可解析（pa12 / sls），且有名义尺寸图
- 推断依据：mechanism（hypothesis=true）
- 说明：来源标注件 A5.1；尺寸按名义假设

#### STR-12 连接与紧固  ·  推断  ·  置信度 0.65

- 意图：接口自由度、紧固件与防松
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-121 M3 自攻螺纹连接  ·  推断  ·  置信度 0.65

- 意图：4 颗 M3 从底部进入中框，预紧力可复算
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-052 给出预紧力与拧紧扭矩，且预紧力 ≤ 0.7×Sy×As
- 推断依据：mechanism（hypothesis=true）

##### STR-122 接口与自由度约束  ·  推断  ·  置信度 0.6

- 意图：每个配合面约束哪些自由度，是否过约束
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-053 六自由度逐项有归属，无重复约束（partgate G1 通过）
- 推断依据：mechanism（hypothesis=true）

#### STR-13 数学陈述  ·  推断  ·  置信度 0.7

- 意图：解释原理与基本设计公式
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-131 板弯曲与跌落冲击  ·  推断  ·  置信度 0.72

- 意图：σ = M·c/I，δ = F·L³/(3EI)，判断 1.2 m 跌落下壳体是否屈服
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-054 板弯曲与跌落冲击 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

##### STR-132 误差预算（RSS）  ·  推断  ·  置信度 0.72

- 意图：RSS = √Σeᵢ²，判断相机光轴与显示压圈能否装配达标
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-055 误差预算（RSS） 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

##### STR-133 热漂移  ·  推断  ·  置信度 0.72

- 意图：ΔL = α·L·ΔT，判断温升对光轴与压圈间隙的影响
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-056 热漂移 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

##### STR-134 一阶模态与共振裕度  ·  推断  ·  置信度 0.72

- 意图：f₁ = (β₁²/2π)·√(EI/(ρAL⁴))，避开触觉马达激励频率 ±20%
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-057 一阶模态与共振裕度 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

##### STR-135 整机质量与握持力矩  ·  推断  ·  置信度 0.72

- 意图：m = ΣρV，M = m·g·x_cg，判断单手握持是否疲劳
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-058 整机质量与握持力矩 有公式、输入、结果与假设四项，可被第三人复算
- 推断依据：mechanism（hypothesis=true）

#### STR-14 仿真与校核  ·  缺口  ·  置信度 0.3

- 意图：结构 / 热 / 电磁 / 声学四类仿真
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-141 结构有限元  ·  缺口  ·  置信度 0.3

- 意图：跌落与按压工况的应力云图（本回合只有闭式解 + 解析估算）
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-059 结构有限元 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成
- 推断依据：mechanism（hypothesis=true）
- 说明：环境无商业 FE/CFD/声学求解器：本回合只做能手算复核的估算，仿真明确标 gap

##### STR-142 热仿真  ·  缺口  ·  置信度 0.3

- 意图：SoC 结温与外壳温度（本回合只有一维热阻 + 集总热容）
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-060 热仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成
- 推断依据：mechanism（hypothesis=true）
- 说明：环境无商业 FE/CFD/声学求解器：本回合只做能手算复核的估算，仿真明确标 gap

##### STR-143 电磁兼容仿真  ·  缺口  ·  置信度 0.3

- 意图：60 GHz 感知与 WiFi 共存（本回合只有腔模与孔径估算）
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-061 电磁兼容仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成
- 推断依据：mechanism（hypothesis=true）
- 说明：环境无商业 FE/CFD/声学求解器：本回合只做能手算复核的估算，仿真明确标 gap

##### STR-144 声学仿真  ·  缺口  ·  置信度 0.3

- 意图：四麦阵列远场拾音与定向扬声器（本回合未做）
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-062 声学仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成
- 推断依据：mechanism（hypothesis=true）
- 说明：环境无商业 FE/CFD/声学求解器：本回合只做能手算复核的估算，仿真明确标 gap

#### STR-15 零件库与选型  ·  推断  ·  置信度 0.75

- 意图：现成件优先：SoM、电池、光带、相机、弹针
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-151 计算模块选型  ·  推断  ·  置信度 0.7

- 意图：按算力/TDP/封装选外购 SoM，不自定义 SoC
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-063 计算模块选型 的每个外购件都有料号、许可、库存与来源
- 推断依据：mechanism（hypothesis=true）

##### STR-152 电池与弹针选型  ·  推断  ·  置信度 0.7

- 意图：1S 固态电池 + 4 触点 pogo，记录料号与许可
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-064 电池与弹针选型 的每个外购件都有料号、许可、库存与来源
- 推断依据：mechanism（hypothesis=true）

##### STR-153 材料与工艺选型  ·  推断  ·  置信度 0.7

- 意图：承力件 6061-T6，壳体 PC，胶条 PETG，托架 SLS PA12
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-065 材料与工艺选型 的每个外购件都有料号、许可、库存与来源
- 推断依据：mechanism（hypothesis=true）

#### STR-16 尺寸链  ·  推断  ·  置信度 0.65

- 意图：壳体-中框-电池-压圈的关键配合链
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### STR-161 壳体合缝与压圈间隙  ·  推断  ·  置信度 0.65

- 意图：上壳 + 光带 + 压圈 + 中框 的堆叠链，极值法与统计法各算一遍
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-066 单边间隙落在 0.05–0.25 mm，且最坏情况不夹伤光带
- 推断依据：mechanism（hypothesis=true）

### TST-01 验证与认证  ·  推断  ·  置信度 0.5

- 意图：机械 / 电气 / 环境 / 合规四类验证
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

#### TST-11 机械测试  ·  缺口  ·  置信度 0.3

- 意图：跌落、按压、插拔寿命
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### TST-111 1.2 m 六面跌落  ·  缺口  ·  置信度 0.3

- 意图：胶条先着地，壳体不开裂、功能不失效
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-087 跌落前后功能自检全过，壳体裂纹 ≤0.2 mm
- 推断依据：mechanism（hypothesis=true）
- 说明：无跌落台，只做解析估算

#### TST-12 电气测试  ·  缺口  ·  置信度 0.3

- 意图：上电、纹波、压降、SI
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### TST-121 上电与纹波  ·  缺口  ·  置信度 0.3

- 意图：5 V 纹波 ≤30 mV，3.3 V ≤15 mV
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-088 示波器记录 20 MHz 带宽纹波，留波形截图
- 推断依据：mechanism（hypothesis=true）
- 说明：未打样、未上电

#### TST-13 环境与可靠性  ·  缺口  ·  置信度 0.25

- 意图：高低温、湿热、寿命
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### TST-131 高低温循环  ·  缺口  ·  置信度 0.25

- 意图：-10~45 ℃ 循环 20 次，压圈不夹伤光带
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-089 循环后光带无坏点，间隙仍在 0.05–0.25 mm
- 推断依据：mechanism（hypothesis=true）

#### TST-14 合规认证  ·  缺口  ·  置信度 0.2

- 意图：CE/FCC/3C、电池运输、隐私
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：—
- 推断依据：mechanism（hypothesis=true）

##### TST-141 无线与电池认证  ·  缺口  ·  置信度 0.2

- 意图：WiFi/BT/UWB/60 GHz 与 1S 固态电池
- 证据：evidence/flow_handwritten.md（手绘流程转录）
- 依赖：—
- 验收：AC-090 列出适用标准与送测路径；未取得写“未认证”
- 推断依据：mechanism（hypothesis=true）

## 3. 验收清单

| ID | 节点 | 判据 | 方式 |
|---|---|---|---|
| AC-001 | PRD-11 | 六条功能各有一条可执行验收，缺一不改版 | 脚本 |
| AC-002 | PRD-12 | 尺寸、重量、算力、续航四项均有目标值与测量方法 | 脚本 |
| AC-003 | PRD-13 | 列出适用标准；未取得的认证写“未认证”，不得暗示已通过 | 脚本 |
| AC-004 | PRD-141 | 给出 TDP、NPU 算力、内存带宽与降级方案（4nm + 云端分流） | 脚本 |
| AC-005 | PRD-142 | 给出能量密度、循环寿命、膨胀率与半固态降级方案 | 脚本 |
| AC-006 | PRD-143 | 给出亮度、像素密度、功耗与 AMOLED 降级方案 | 脚本 |
| AC-007 | APP-111 | 上壳 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-008 | APP-111 | 上壳 的材质与色系在交付包中有记录 | 脚本 |
| AC-009 | APP-112 | 下壳 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-010 | APP-112 | 下壳 的材质与色系在交付包中有记录 | 脚本 |
| AC-011 | APP-113 | 中框 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-012 | APP-113 | 中框 的材质与色系在交付包中有记录 | 脚本 |
| AC-013 | APP-114 | 显示压圈 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-014 | APP-114 | 显示压圈 的材质与色系在交付包中有记录 | 脚本 |
| AC-015 | APP-121 | 电池托架 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-016 | APP-121 | 电池托架 的材质与色系在交付包中有记录 | 脚本 |
| AC-017 | APP-131 | 相机支架 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-018 | APP-131 | 相机支架 的材质与色系在交付包中有记录 | 脚本 |
| AC-019 | APP-141 | 左侧胶条 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-020 | APP-141 | 左侧胶条 的材质与色系在交付包中有记录 | 脚本 |
| AC-021 | APP-142 | 右侧胶条 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-022 | APP-142 | 右侧胶条 的材质与色系在交付包中有记录 | 脚本 |
| AC-023 | APP-151 | 底座本体 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-024 | APP-151 | 底座本体 的材质与色系在交付包中有记录 | 脚本 |
| AC-025 | APP-152 | 触点支架 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-026 | APP-152 | 触点支架 的材质与色系在交付包中有记录 | 脚本 |
| AC-027 | APP-161 | 按键帽 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-028 | APP-161 | 按键帽 的材质与色系在交付包中有记录 | 脚本 |
| AC-029 | APP-162 | 按键支架 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-030 | APP-162 | 按键支架 的材质与色系在交付包中有记录 | 脚本 |
| AC-031 | APP-171 | 挂绳耳 的轮廓与设计稿 bbox 偏差 ≤ 2 px（约 0.4 mm） | 脚本 |
| AC-032 | APP-171 | 挂绳耳 的材质与色系在交付包中有记录 | 脚本 |
| AC-033 | APP-81 | 计算模块 SoM 的接口与包络写入 spec，外购件不逆向 | 脚本 |
| AC-034 | APP-82 | 固态电池 的接口与包络写入 spec，外购件不逆向 | 脚本 |
| AC-035 | APP-83 | microLED 光带 的接口与包络写入 spec，外购件不逆向 | 脚本 |
| AC-036 | APP-84 | 相机模组 的接口与包络写入 spec，外购件不逆向 | 脚本 |
| AC-037 | APP-911 | 分型面沿最大投影轮廓，无侧向倒扣 | 脚本 |
| AC-038 | APP-912 | 压圈与上壳单边间隙 0.10–0.20 mm，不夹伤光带 | 脚本 |
| AC-039 | APP-913 | 胶条硬度低于壳体，压缩 0.5 mm 后不与壳体干涉 | 脚本 |
| AC-040 | STR-111 | 中框承力板 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-041 | STR-111 | 中框承力板 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图 | 脚本 |
| AC-042 | STR-112 | 电池托架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-043 | STR-112 | 电池托架 的材料与工艺可解析（pa12 / sls），且有名义尺寸图 | 脚本 |
| AC-044 | STR-113 | 相机支架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-045 | STR-113 | 相机支架 的材料与工艺可解析（6061-t6 / cnc_aluminum），且有名义尺寸图 | 脚本 |
| AC-046 | STR-114 | 触点支架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-047 | STR-114 | 触点支架 的材料与工艺可解析（pa12 / sls），且有名义尺寸图 | 脚本 |
| AC-048 | STR-115 | 按键支架 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-049 | STR-115 | 按键支架 的材料与工艺可解析（pa12 / sls），且有名义尺寸图 | 脚本 |
| AC-050 | STR-116 | 底座本体 通过 manufacturable-part-gate 六道门禁，verdict ∈ {PASS, PASS_WITH_WARN} | 脚本 |
| AC-051 | STR-116 | 底座本体 的材料与工艺可解析（pa12 / sls），且有名义尺寸图 | 脚本 |
| AC-052 | STR-121 | 给出预紧力与拧紧扭矩，且预紧力 ≤ 0.7×Sy×As | 脚本 |
| AC-053 | STR-122 | 六自由度逐项有归属，无重复约束（partgate G1 通过） | 脚本 |
| AC-054 | STR-131 | 板弯曲与跌落冲击 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-055 | STR-132 | 误差预算（RSS） 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-056 | STR-133 | 热漂移 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-057 | STR-134 | 一阶模态与共振裕度 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-058 | STR-135 | 整机质量与握持力矩 有公式、输入、结果与假设四项，可被第三人复算 | 脚本 |
| AC-059 | STR-141 | 结构有限元 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成 | 脚本 |
| AC-060 | STR-142 | 热仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成 | 脚本 |
| AC-061 | STR-143 | 电磁兼容仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成 | 脚本 |
| AC-062 | STR-144 | 声学仿真 有求解器、边界条件与网格无关性检查记录，否则不得声称已完成 | 脚本 |
| AC-063 | STR-151 | 计算模块选型 的每个外购件都有料号、许可、库存与来源 | 脚本 |
| AC-064 | STR-152 | 电池与弹针选型 的每个外购件都有料号、许可、库存与来源 | 脚本 |
| AC-065 | STR-153 | 材料与工艺选型 的每个外购件都有料号、许可、库存与来源 | 脚本 |
| AC-066 | STR-161 | 单边间隙落在 0.05–0.25 mm，且最坏情况不夹伤光带 | 脚本 |
| AC-067 | ELE-111 | 容量与放电倍率满足续航指标，且低压保护阈值写入固件 | 脚本 |
| AC-068 | ELE-112 | 纹波 ≤ 30 mV，5 V 压降 ≤ 3%，环路相位裕度 ≥ 45° | 脚本 |
| AC-069 | ELE-113 | pogo 4 触点接触电阻 ≤ 50 mΩ，反接不损坏 | 脚本 |
| AC-070 | ELE-121 | Gerber 七层齐全，DFM 无硬违规，门禁输出 fab-package.zip | 脚本 |
| AC-071 | ELE-121 | BOM/CPL 与板文件同批哈希一致 | 脚本 |
| AC-072 | ELE-121 | ERC 硬项全过、布线 100% 布通 | 脚本 |
| AC-073 | ELE-131 | 断路后相机电流 < 1 µA，且固件能读到断路状态 | 脚本 |
| AC-074 | ELE-132 | 亮度与色域达标，压圈不遮挡有效显示区 | 脚本 |
| AC-075 | ELE-141 | 安静室内 100 次唤醒成功 ≥95 次，误唤醒 ≤1 次/24 h | 脚本 |
| AC-076 | ELE-151 | 断路时麦克风偏置电流为 0，固件读到 GPIO 低电平 | 脚本 |
| AC-077 | ELE-161 | 天线净空 ≥3 mm，整机 OTA 效率 ≥40% | 脚本 |
| AC-078 | FW-111 | 首 token 与持续吞吐有记录，且掉网后功能不降级到不可用 | 脚本 |
| AC-079 | FW-112 | 云端不可达时自动退回本地，不丢会话 | 脚本 |
| AC-080 | FW-121 | 待机功耗 ≤2 mW，唤醒延迟 ≤300 ms | 脚本 |
| AC-081 | FW-122 | 五种状态 1 m 可辨，色弱用户有第二编码（亮度/节奏） | 脚本 |
| AC-082 | FW-131 | 断网可用；上云必须逐次显式授权 | 脚本 |
| AC-083 | MFG-111 | intake / gerber / dfm 三道报告 pass，硬违规为 0 | 脚本 |
| AC-084 | MFG-121 | 每个结构件有 process 与 material，且与 partgate 工艺库一致 | 脚本 |
| AC-085 | MFG-131 | 装配步骤可被无经验者照做，且每步有检查点 | 脚本 |
| AC-086 | MFG-141 | 每个价格标注“参考价（未询价）”，模具费单列 | 脚本 |
| AC-087 | TST-111 | 跌落前后功能自检全过，壳体裂纹 ≤0.2 mm | 脚本 |
| AC-088 | TST-121 | 示波器记录 20 MHz 带宽纹波，留波形截图 | 脚本 |
| AC-089 | TST-131 | 循环后光带无坏点，间隙仍在 0.05–0.25 mm | 脚本 |
| AC-090 | TST-141 | 列出适用标准与送测路径；未取得写“未认证” | 脚本 |
| AC-091 | DLV-11 | 每份文档的数字都能追溯到 JSON/报告 | 脚本 |
| AC-092 | DLV-12 | STEP 由第三方内核回读通过，图纸与模型同尺寸口径 | 脚本 |
| AC-093 | DLV-13 | FAI 项数 ≥40，实测值留空待填 | 脚本 |

## 4. 冲突与缺口

- CF-01（待判定）：输入是设计稿正视图，无侧视/俯视；厚度、壁厚与孔位是设计假设 → 厚度/深度按名义假设补齐，相关节点标 inferred，禁止写 confirmed
- CF-02（待判定）：3nm SoC / 固态电池 / microLED 为外购待成熟件，本环境无法验证其真实参数 → 只定义接口与包络，进 TRL 表与 gap；不混进可采购现货 BOM
- CF-03（待判定）：无工厂、无暗室、无跌落台：打样、上电、认证与实测均无法执行 → 生成可被 DFM 校验的 Gerber/BOM 与解析估算，实测与认证标 gap

未解决缺口：
- MFG-14 量产与成本：—
- MFG-141 BOM 成本与模具：—
- PRD-14 技术前置与 TRL 分层：3nm SoC / 固态电池 / microLED 光带均为外购待成熟件，见 TECH_READINESS.md
- PRD-141 3nm 异构 AI SoC（45 TOPS @ 8 W）：TRL 6：工程样片，未规模量产
- PRD-142 固态电池 4800 mAh（1S）：TRL 5：A 样，循环 300 次容量保持待验证
- PRD-143 2.1 英寸环形 microLED 光带：TRL 6：小批样品，成本仍高
- STR-14 仿真与校核：—
- STR-141 结构有限元：环境无商业 FE/CFD/声学求解器：本回合只做能手算复核的估算，仿真明确标 gap
- STR-142 热仿真：环境无商业 FE/CFD/声学求解器：本回合只做能手算复核的估算，仿真明确标 gap
- STR-143 电磁兼容仿真：环境无商业 FE/CFD/声学求解器：本回合只做能手算复核的估算，仿真明确标 gap
- STR-144 声学仿真：环境无商业 FE/CFD/声学求解器：本回合只做能手算复核的估算，仿真明确标 gap
- TST-11 机械测试：—
- TST-111 1.2 m 六面跌落：无跌落台，只做解析估算
- TST-12 电气测试：—
- TST-121 上电与纹波：未打样、未上电
- TST-13 环境与可靠性：—
- TST-131 高低温循环：—
- TST-14 合规认证：—
- TST-141 无线与电池认证：—

## 5. 版本谱系

- 版本链：v1

---

_本文档由 spec 渲染生成，请勿手改；改方案请改 spec 或提 CR。_
