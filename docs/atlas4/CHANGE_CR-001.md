# 变更方案 CR-001：补齐 ATL-FC4 固件引脚映射与接线定义、可主机编译验证的固件核心与功能测试记录，并把固件/测试节点从方案层落到可追溯实现

| 项 | 值 |
|---|---|
| 变更编号 | CR-001 |
| 版本 | v1 → v2 |
| 来源 | bug · deliverables/drone-chain/gates/G7.json#FIRMWARE_MISSING+FUNCTIONAL_TEST_MISSING+SPEC_VERSIONING_MISSING |
| 改动 | 修改 3 · 新增 4 · 删除 0 |
| 验收变动 | +4 / -0 / ~0 |
| 影响 | 直接 0 · 传递 0 · 回归 7 |

## 1. 变更摘要

- 请求：补齐 ATL-FC4 固件引脚映射与接线定义、可主机编译验证的固件核心与功能测试记录，并把固件/测试节点从方案层落到可追溯实现
- 原因：G7 是旧链唯一硬缺口；固件、接线与测试必须与 PCB 网表同源，才能证明功能闭环不是文档闭环
- 预估影响：FW-111、FW-112、TST-111
- 实际改动节点：7 个

## 2. 逐条变更

### FW-111 姿态控制回路（修改）

| 字段 | 变更前 | 变更后 |
|---|---|---|
| confidence | 0.55 | 0.65 |
| evidence | [{"kind":"text","ref":"evidence/flow_handwritten.md","note":"手绘流程转录"}] | [{"kind":"text","ref":"evidence/flow_handwritten.md","note":"手绘流程转录"},{"kind":"text","ref":"work/atlas4/firmware/include/flight_config.h","note":"增益与调度常量"},{"kind":"text","ref":"work/atlas4/firmware/test_results.json","note":"主机阶跃测试"}] |
| intent | 角速度内环 + 角度外环，400Hz | 角度外环 P + 角速度内环 PID，400 Hz 调度；增益与主机测试见固件仓 |
| note | — | 主机参考模型验证；实机未飞，台架项见 TST-111 与 functional_test |
| spec | {"inputs":[],"outputs":[],"steps":[]} | {"inputs":[],"outputs":[],"steps":["400 Hz 读 IMU 角速度与姿态","角度外环输出角速度设定，限幅 ±2 rad/s","角速度 PID：Kp 2.5 / Ki 12.0 / 积分限幅 0.5","输出到四路混控","主机阶跃：0.2 rad 超调 0.84%，稳定 0.52 s"]} |

### FW-112 失效保护（修改）

| 字段 | 变更前 | 变更后 |
|---|---|---|
| confidence | 0.5 | 0.6 |
| evidence | [{"kind":"text","ref":"evidence/flow_handwritten.md","note":"手绘流程转录"}] | [{"kind":"text","ref":"evidence/flow_handwritten.md","note":"手绘流程转录"},{"kind":"text","ref":"work/atlas4/firmware/include/flight_config.h","note":"失效保护阈值"},{"kind":"text","ref":"work/atlas4/firmware/test_results.json","note":"失效保护单元测试"}] |
| intent | 低电、失控、姿态发散三类保护 | 低电、失联、姿态发散三类保护，阈值写入 flight_config.h |
| note | — | 主机单元测试覆盖阈值与动作；台架复现未做 |
| spec | {"inputs":[],"outputs":[],"steps":[]} | {"inputs":[],"outputs":[],"steps":["低电：单体 <3.50 V 持续 2 s → 油门上限 0.45；<3.20 V → 0.25","失联：链路超时 0.5 s → 返航，油门上限 0.50","姿态发散：倾角 >45° 或角速度 >500 dps 持续 1 s → 姿态保护，油门 0","三类状态写入遥测 flags"]} |

### TST-111 上电与功能测试（修改）

| 字段 | 变更前 | 变更后 |
|---|---|---|
| evidence | [{"kind":"text","ref":"evidence/flow_handwritten.md","note":"手绘流程转录"}] | [{"kind":"text","ref":"evidence/flow_handwritten.md","note":"手绘流程转录"},{"kind":"text","ref":"work/atlas4/test/functional_test.json","note":"FT-P01 / FT-P02 阈值与步骤"}] |
| note | 无实物板与治具，测试未执行 | 无实物板与治具，测试未执行；阈值见 functional_test.json FT-P01/P02 |
| spec | {"inputs":[],"outputs":[],"steps":[]} | {"inputs":[],"outputs":[],"steps":["限流 100 mA 上电","测 +5V / VDD33，判 ±5%","测 3V3 纹波，判 ≤50 mV","板静止 60 s，读 IMU 零偏","记录原始数据并判定"]} |

### FW-113 引脚映射与接口定义（新增）

- 意图：把 ATL-FC4 网表映射为 SPI1/TIM1/USART1/SWD/USB 固件接口，并与 netlist.json 逐网核对
- 证据：work/atlas4/firmware/pinmap.json（机器可读引脚映射）；work/atlas4/firmware/WIRING.md（接线表）

### FW-114 固件实现与主机测试（新增）

- 意图：400 Hz 串级控制、混控、失效保护、遥测帧的可移植实现，主机编译并跑单元测试
- 证据：work/atlas4/firmware/test_results.json（MSVC 主机 13/13）；work/atlas4/firmware/firmware_check.json（固件与接线校验 6/6）

### TST-112 静态一致性与接口测试（新增）

- 意图：引脚映射、连接器接线、电源轨、CRC 的脚本一致性测试
- 证据：work/atlas4/firmware/firmware_check.json（6/6 pass）

### TST-113 固件主机单元测试（新增）

- 意图：控制回路、混控、失效保护、解锁、遥测的主机编译与单元测试
- 证据：work/atlas4/firmware/test_results.json（13/13）

## 3. 影响面

### 直接下游

- 无

### 传递下游

- 无

## 4. 回归验收

| 验收项 | 节点 | 判据 | 方式 | 原因 |
|---|---|---|---|---|
| AC-079 | FW-111 | 阶跃响应超调 ≤ 20%，且参数有记录可复现 | 脚本 | 改动节点自身 |
| AC-080 | FW-112 | 三类保护各有触发阈值与动作，可在台架复现 | 脚本 | 改动节点自身 |
| AC-085 | TST-111 | 各电源轨电压在 ±5% 内，IMU 静止零偏在数据手册范围内 | 脚本 | 改动节点自身 |
| AC-097 | FW-113 | 引脚映射与接线表与 netlist.json 逐网一致：22 焊盘 / 8 连接器 / 35 脚位 / 8 NC 有理由，不一致即阻断 | 脚本 | 改动节点自身 |
| AC-098 | FW-114 | 固件核心主机编译通过；阶跃超调 ≤20%、稳定 ≤1 s，混控/失效保护/解锁/遥测测试全过 | 脚本 | 改动节点自身 |
| AC-099 | TST-112 | 静态一致性测试 6/6 通过，记录阈值与实测值 | 脚本 | 改动节点自身 |
| AC-100 | TST-113 | 主机单元测试 ≥10 例且 0 失败，失败即阻断 | 脚本 | 改动节点自身 |

## 5. 风险与未决

- TST-111: 改动依据置信度偏低（0.3）
- TST-111: 仍标记为假设，改动后需要补齐证据或降级为 inferred

---

_本文档由 diff 与影响面渲染生成，请勿手改。_
