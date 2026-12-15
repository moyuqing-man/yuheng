# 功能与验证台账

> executed = 脚本已执行；pending = 阈值与步骤已写，实物未执行。

| 编号 | 项目 | 方法 | 判据 | 状态 | 备注 |
|---|---|---|---|---|---|
| FT-01 | 网表自检 | netlist_luma.self_check | 0 problems | executed | pass |
| FT-02 | 原理图 ERC | pcb_schematic | 10 hard 全过 | executed | pass |
| FT-03 | 布线连通 | pcb_route | 35/35 网、0 短路、0 孤立 | executed | pass |
| FT-04 | Gerber 连通 | gerber_netcheck | NET-2/6/7/8 pass | executed | pass |
| FT-05 | SI/PI | pcb_si | 12/12 hard | executed | pass |
| FT-06 | DFM | sim_dfm | 4/4 hard | executed | pass |
| FT-07 | 工程件门禁 | engineering_gate | 6/6 PASS | executed | pass |
| FT-08 | 生产 STEP 回读 | cad_verify | 7/7 有效实体 | executed | pass |
| FT-09 | 打印件 FDM 门禁 | print_shell | 6/6 PASS | executed | pass |
| FT-10 | 热/跌落/电池/EMC | sim_luma | hard 全过 | executed | pass |
| FT-11 | buck 环路 | sim_loop_spice | 16/16 hard | executed | pass |
| FT-12 | spec 版本锁 | commit_version | v1 冻结、sha256 一致 | executed | pass |
| FT-13 | 上电与纹波 | 示波器 + 限流源 | 5 V ≤30 mV / 3.3 V ≤15 mV | pending | 未打样 |
| FT-14 | 1.2 m 六面跌落 | 跌落台 | 裂纹 ≤0.2 mm | pending | 无跌落台 |
| FT-15 | 高低温循环 | -10~45 ℃ ×20 | 光带无坏点、间隙合格 | pending | 无试验箱 |
| FT-16 | 四麦唤醒率 | 消声室/安静室内 100 次 | ≥95%，误唤醒 ≤1/24h | pending | 无声学环境 |
| FT-17 | 续航与充电 | 电池模拟器 + 功率计 | 8 h / 35 min | pending | 无实物 |
| FT-18 | 整机 OTA | 暗室 | 效率 ≥40% | pending | 无暗室 |
