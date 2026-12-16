"""Gauss-9 控制板（GS-CB1）网表唯一事实源：60×45 两层低压板。

与同平台 LUMA 载板（LUM-CB1）的关系：
  复用同一套**已验证可布通**的官方封装、摆件坐标与布线规则（那套几何在 60×45 双层板上
  实测能 100% 布通），但**网络与引脚功能全部换成电磁投射样机的低压控制板**：
  MCU / IMU（后坐与姿态记录）/ 环境光（屏亮度自适应）/ 5 V buck / 3.3 V LDO /
  USB-C（配置与日志）/ 6S 电池 / 1.3 英寸屏 / 红点使能 / 6 路栅驱接口 / 蜂鸣 / 调试。

口径（必须跟着结论一起读）：
  1. 450 V 高压**不在本板**：功率级是外购 IGBT 模块与独立母排，本板只发 DRV_LAT
     锁存脉冲、回读 DRV_FAULT。理由写在 docs/gauss/docs/ARCHITECTURE.md 的"高低压分板"。
  2. IG_EN（总使能）不进 MCU：由硬件互锁回路直接驱动栅驱，断固件也能断功率——
     这是安全设计，不是漏连，见 unplaced/NC 逐条理由。
  3. 6 通道的级选通由驱动模块内部移位寄存器与光电触发完成，本板只给锁存与故障回读。
  4. MCU 用 LQFP-64 站点建模 24 个功能脚；其余脚（GPIO/USB/电源）不在 60×45 双层板上
     复现，理由写在 unplaced。
  5. 仍未做的：4 层板、阻抗控制、BGA 扇出、PDN 与打样实测。
"""

from __future__ import annotations

import netlist_source as base
import footprint_lib as FL

# 本板新增的 0603（扳机上拉）需要补充引脚→焊盘映射
FL.PINMAP.update({
    "R_TRIG": {"1": ["1"], "2": ["2"], "P1": ["1"], "P2": ["2"]},
})

BOARD_W, BOARD_H = base.BOARD_W, base.BOARD_H
GRID = base.GRID
PAD_PITCH = base.PAD_PITCH
COL = base.COL
MOUNT_XY = base.MOUNT_XY
MOUNT_D = base.MOUNT_D
POWER_DOMAINS = base.POWER_DOMAINS
role_of = base.role_of

P = base.P
NC = base.NC
_c = base._c

COMPONENTS = [
    # ---------------- 主控（LQFP-64 站点建模） ----------------
    _c("U1", "GS-MCU STM32F405", "LQFP-64(简化/引脚组合并)", 30.0, 24.0, "dual", [
        P("1,2", "VDD", "power_in", "3V3", "VDD33"),
        P("3,4", "VSS", "ground", "GND", "GND"),
        P("5", "NRST", "input", "SIG", "NRST"),
        P("6", "BOOT", "input", "SIG", "BOOT0"),
        P("7", "OSC_IN", "input", "SIG", "OSC_IN"),
        P("8", "OSC_OUT", "output", "SIG", "OSC_OUT"),
        P("9", "SWDIO", "bidir", "SIG", "SWDIO"),
        P("10", "SWCLK", "input", "SIG", "SWCLK"),
        P("11", "USB_DP", "bidir", "SIG", "USB_DP"),
        P("12", "USB_DM", "bidir", "SIG", "USB_DM"),
        P("13", "SPI_SCLK", "output", "SIG", "SPI_SCLK"),
        P("14", "SPI_MOSI", "output", "SIG", "SPI_MOSI"),
        P("15", "SPI_MISO", "input", "SIG", "SPI_MISO"),
        P("16", "IMU_CS", "output", "SIG", "IMU_CS"),
        P("17", "ALS_CS", "output", "SIG", "ALS_CS"),
        P("18", "SCR_CS", "output", "SIG", "SCR_CS"),
        P("19", "SCR_DC", "output", "SIG", "SCR_DC"),
        P("20", "RD_EN", "output", "SIG", "RD_EN"),
        P("21", "RD_PWR", "output", "SIG", "RD_PWR"),
        P("22", "DRV_LAT", "output", "SIG", "DRV_LAT"),
        P("23", "DRV_FAULT", "input", "SIG", "DRV_FAULT"),
        P("24", "BUZ_PWM", "output", "SIG", "BUZ_PWM"),
    ], unplaced=[("25-64", "GPIO / USB HS / 备份域 / 电源",
                  "站点建模只引出 24 个功能脚；6 级选通与光电触发在驱动模块内部完成，"
                  "不在本板复现，避免 60×45 双层板上做不可布通的全引脚")]),

    # ---------------- 传感器 ----------------
    _c("U2", "ICM-42688-P", "LGA-14(简化)", 38.0, 14.0, "dual", [
        P("1", "VDD", "power_in", "3V3", "VDD33"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "SCLK", "input", "SIG", "SPI_SCLK"),
        P("4", "SDI", "input", "SIG", "SPI_MOSI"),
        P("5", "SDO", "tristate", "SIG", "SPI_MISO"),
        P("6", "CS", "input", "SIG", "IMU_CS"),
        NC("7", "INT1", "output", "SIG",
           "后坐/姿态中断未引出：固件按 200 Hz 轮询即可，节省一根走线；下一版加 GPIO"),
    ], unplaced=[("8-14", "VDDIO / INT2 / FSYNC / 保留",
                  "简化封装只引出 7 个功能脚；VDDIO 在本模型里与 VDD 同域")]),

    _c("U3", "LTR-308ALS", "LGA-8(简化)", 38.0, 25.0, "dual", [
        P("1", "VDD", "power_in", "3V3", "VDD33"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "SCLK", "input", "SIG", "SPI_SCLK"),
        P("4", "SDI", "input", "SIG", "SPI_MOSI"),
        P("5", "SDO", "tristate", "SIG", "SPI_MISO"),
        P("6", "CSB", "input", "SIG", "ALS_CS"),
    ], unplaced=[("7,8", "INT / 保留", "环境光中断未引出：按 1 Hz 轮询做屏亮度自适应")]),

    # ---------------- 电源：6S(25.2 V) → 5 V → 3.3 V ----------------
    _c("U4", "MP1584EN", "SOIC-8E(EP=5)", 14.0, 30.0, "dual", [
        P("1", "SW", "output", "SW", "SW"),
        NC("2", "EN", "input", "SIG",
           "EN 内部上拉即使能；本版不引 RC 延时，下一版加 100k+100nF 软启动"),
        P("3", "COMP", "passive", "SIG", "COMP"),
        P("4", "FB", "input", "SIG", "FB"),
        P("5", "GND", "ground", "GND", "GND"),
        P("6", "FREQ", "passive", "SIG", "FREQ"),
        P("7", "VIN", "power_in", "VBAT", "VBAT"),
        P("8", "BST", "passive", "SIG", "BST"),
    ], unplaced=[("9", "EP",
                  "热焊盘 2.29×3.00：需铺铜 + 过孔阵列；本版只留 GND 走线，"
                  "EP 铜不落（首件前与 GND 铺铜一起补）")]),

    _c("U5", "AMS1117-3.3", "SOT-223", 22.5, 37.5, "dual", [
        P("1", "GND", "ground", "GND", "GND"),
        P("2", "VOUT", "power_out", "3V3", "VDD33"),
        P("3", "VIN", "power_in", "5V", "+5V"),
    ]),

    # ---------------- 连接器 ----------------
    _c("J1", "USB-C-16P", "USB-C(16P, 合并 VBUS/GND)", 10.0, 7.0, "dual", [
        NC("A4/B4", "VBUS", "passive", "5V",
           "配置/日志口不取电；本板由 6S 电池包供电，VBUS 保留铜焊盘供改版加 PD 受电"),
        P("A1/B1", "GND", "ground", "GND", "GND"),
        P("A5", "CC1", "passive", "SIG", "USB_CC1"),
        P("B5", "CC2", "passive", "SIG", "USB_CC2"),
        P("A6", "DP", "bidir", "SIG", "USB_DP"),
        P("A7", "DM", "bidir", "SIG", "USB_DM"),
        NC("A8", "SBU1", "passive", "SIG", "USB-C SBU1 本板不用"),
        NC("B8", "SBU2", "passive", "SIG", "USB-C SBU2 本板不用"),
    ]),

    _c("J2", "BAT-6S", "THT-2", 6.0, 20.0, "row", [
        P("1", "VBAT", "power_out", "VBAT", "VBAT"),
        P("2", "GND", "ground", "GND", "GND"),
    ], rot=90),

    _c("J3", "LCD-13", "JST-GH-4", 52.0, 8.0, "dual", [
        P("1", "+5V", "passive", "5V", "+5V"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "CS", "passive", "SIG", "SCR_CS"),
        P("4", "DC", "passive", "SIG", "SCR_DC"),
    ]),
    _c("J4", "REDDOT", "JST-GH-4", 52.0, 16.0, "dual", [
        P("1", "3V3", "passive", "3V3", "VDD33"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "RD_EN", "passive", "SIG", "RD_EN"),
        P("4", "RD_PWR", "passive", "SIG", "RD_PWR"),
    ]),
    _c("J5", "HARNESS-A", "JST-GH-4", 52.0, 25.0, "dual", [
        P("1", "3V3", "passive", "3V3", "VDD33"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "DRV_LAT", "passive", "SIG", "DRV_LAT"),
        P("4", "BUZ_PWM", "passive", "SIG", "BUZ_PWM"),
    ]),
    _c("J6", "CTRL", "JST-GH-4", 52.0, 33.0, "dual", [
        P("1", "+5V", "passive", "5V", "+5V"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "TRIG", "passive", "SIG", "TRIG"),
        NC("4", "IG_EN", "passive", "SIG",
           "总使能由硬件互锁回路直接驱动栅驱，不经 MCU：断固件也能断功率。"
           "保留焊盘供改版做软使能"),
    ]),
    _c("J7", "HARNESS-B", "JST-GH-4", 9.5, 39.25, "dual", [
        P("1", "3V3", "passive", "3V3", "VDD33"),
        P("2", "GND", "ground", "GND", "GND"),
        NC("3", "BUZ_EN", "passive", "SIG", "蜂鸣器常开，由 BUZ_PWM 直接调制；本脚作备份"),
        P("4", "DRV_FAULT", "passive", "SIG", "DRV_FAULT"),
    ]),

    _c("J8", "SWD-1.27mm", "HEADER-5", 44.25, 6.25, "dual", [
        P("1", "3V3", "passive", "3V3", "VDD33"),
        P("2", "SWDIO", "passive", "SIG", "SWDIO"),
        P("3", "SWCLK", "passive", "SIG", "SWCLK"),
        P("4", "NRST", "passive", "SIG", "NRST"),
        P("5", "GND", "ground", "GND", "GND"),
    ]),

    # ---------------- 时钟 / 复位 / 启动 ----------------
    _c("Y1", "32.768kHz-3225", "3225-2P", 27.25, 9.25, "row", [
        P("1", "XIN", "passive", "SIG", "OSC_IN"),
        P("3", "XOUT", "passive", "SIG", "OSC_OUT"),
        P("2", "CASE1", "passive", "GND", "GND"),
        P("4", "CASE2", "passive", "GND", "GND"),
    ]),
    _c("C_Y1a", "20pF", "0603", 27.5, 6.0, "row", [
        P("1", "P1", "passive", "SIG", "OSC_IN"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("C_Y1b", "20pF", "0603", 31.5, 9.5, "row", [
        P("1", "P1", "passive", "SIG", "OSC_OUT"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("R_NRST", "10k", "0603", 23.5, 6.0, "row", [
        P("1", "P1", "passive", "3V3", "VDD33"),
        P("2", "P2", "passive", "SIG", "NRST"),
    ]),
    _c("C_NRST", "100nF", "0603", 23.5, 9.5, "row", [
        P("1", "P1", "passive", "SIG", "NRST"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("R_BOOT", "10k", "0603", 19.0, 13.0, "row", [
        P("1", "P1", "passive", "SIG", "BOOT0"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),

    # ---------------- USB / 指示 ----------------
    _c("R_CC1", "5.1k", "0603", 15.5, 6.0, "row", [
        P("1", "P1", "passive", "SIG", "USB_CC1"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("R_CC2", "5.1k", "0603", 15.5, 9.5, "row", [
        P("1", "P1", "passive", "SIG", "USB_CC2"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("R_LED", "1k", "0603", 38.0, 34.0, "row", [
        P("1", "P1", "passive", "5V", "+5V"),
        P("2", "P2", "passive", "SIG", "LED_A"),
    ]),
    _c("D1", "LED-WHITE", "0603", 38.0, 37.0, "row", [
        P("1", "A", "passive", "SIG", "LED_A"),
        P("2", "K", "passive", "GND", "GND"),
    ]),

    # ---------------- buck 功率级 ----------------
    _c("L1", "15uH", "CDRH5D28", 11.25, 23.5, "row", [
        P("1", "L1", "passive", "SW", "SW"),
        P("2", "L2", "passive", "5V", "+5V"),
    ]),
    _c("D2", "B5819W", "SOD-123", 11.0, 19.0, "row", [
        P("1", "K", "passive", "SW", "SW"),
        P("2", "A", "passive", "GND", "GND"),
    ], rot=90),
    _c("R1", "75k", "0603", 16.0, 20.0, "row", [
        P("1", "P1", "passive", "5V", "+5V"),
        P("2", "P2", "passive", "SIG", "FB"),
    ]),
    _c("R2", "14.3k", "0603", 16.0, 17.0, "row", [
        P("1", "P1", "passive", "SIG", "FB"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("C_bst", "100nF", "0603", 21.0, 28.5, "row", [
        P("1", "P1", "passive", "SIG", "BST"),
        P("2", "P2", "passive", "SW", "SW"),
    ], rot=90),
    _c("R_c", "100k", "0603", 21.5, 33.5, "row", [
        P("1", "P1", "passive", "SIG", "COMP"),
        P("2", "P2", "passive", "SIG", "COMP_RC"),
    ]),
    _c("C_c", "150pF", "0603", 16.5, 35.25, "row", [
        P("1", "P1", "passive", "SIG", "COMP_RC"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("R_FREQ", "100k", "0603", 24.0, 31.0, "row", [
        P("1", "P1", "passive", "SIG", "FREQ"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("Cin", "10uF", "0805", 5.75, 23.75, "row", [
        P("1", "P1", "passive", "VBAT", "VBAT"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("Cout", "22uF", "0805", 14.0, 37.0, "row", [
        P("1", "P1", "passive", "5V", "+5V"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("Cout2", "22uF", "0805", 19.5, 37.75, "row", [
        P("1", "P1", "passive", "5V", "+5V"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("C3", "470uF", "PANASONIC-C", 5.75, 30.5, "row", [
        P("1", "P1", "passive", "VBAT", "VBAT"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),

    # ---------------- 扳机上拉 ----------------
    _c("R_TRIG", "100k", "0603", 24.0, 17.0, "row", [
        P("1", "P1", "passive", "3V3", "VDD33"),
        P("2", "P2", "passive", "SIG", "TRIG"),
    ]),

    # ---------------- 去耦 ----------------
    _c("C_d1", "100nF", "0603", 33.5, 8.0, "row", [
        P("1", "P1", "passive", "3V3", "VDD33"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("C_d2", "100nF", "0603", 44.0, 10.5, "row", [
        P("1", "P1", "passive", "3V3", "VDD33"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("C_d3", "100nF", "0603", 44.0, 21.5, "row", [
        P("1", "P1", "passive", "3V3", "VDD33"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("C_d4", "100nF", "0603", 19.0, 26.0, "row", [
        P("1", "P1", "passive", "VBAT", "VBAT"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("C_d5", "100nF", "0603", 26.25, 40.5, "row", [
        P("1", "P1", "passive", "5V", "+5V"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("C_d6", "10uF", "0805", 30.0, 39.5, "row", [
        P("1", "P1", "passive", "3V3", "VDD33"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
]

NETS = [
    ("VBAT", "VBAT"),
    ("GND", "GND"),
    ("+5V", "5V"),
    ("VDD33", "3V3"),
    ("SW", "SW"),
    ("FREQ", "SIG"),
    ("FB", "SIG"),
    ("BST", "SIG"),
    ("COMP", "SIG"),
    ("COMP_RC", "SIG"),
    ("USB_DP", "SIG"),
    ("USB_DM", "SIG"),
    ("USB_CC1", "SIG"),
    ("USB_CC2", "SIG"),
    ("SPI_SCLK", "SIG"),
    ("SPI_MOSI", "SIG"),
    ("SPI_MISO", "SIG"),
    ("IMU_CS", "SIG"),
    ("ALS_CS", "SIG"),
    ("SCR_CS", "SIG"),
    ("SCR_DC", "SIG"),
    ("RD_EN", "SIG"),
    ("RD_PWR", "SIG"),
    ("DRV_LAT", "SIG"),
    ("DRV_FAULT", "SIG"),
    ("BUZ_PWM", "SIG"),
    ("TRIG", "SIG"),
    ("OSC_IN", "SIG"),
    ("OSC_OUT", "SIG"),
    ("NRST", "SIG"),
    ("BOOT0", "SIG"),
    ("SWDIO", "SIG"),
    ("SWCLK", "SIG"),
    ("LED_A", "SIG"),
]

# 把 base 模块的表换成 Gauss-9 的表：复用其 components()/pads()/net_table()/self_check()
NET_DOMAIN = {n: d for n, d in NETS}
base.COMPONENTS = COMPONENTS
base.NETS = NETS
base.NET_DOMAIN = NET_DOMAIN

components = base.components
pads = base.pads
placement_report = base.placement_report
net_table = base.net_table
nc_pins = base.nc_pins
unplaced_pins = base.unplaced_pins
device = base.device
self_check = base.self_check

# 其余私有助手（_real_fp / _pin_xy / _s 等）原样转发，保持与 netlist_source 同接口
for _name in dir(base):
    if not _name.startswith("__") and _name not in globals():
        globals()[_name] = getattr(base, _name)


if __name__ == "__main__":
    import json
    import sys

    probs = self_check()
    tab = net_table()
    print(json.dumps({
        "board": "GS-CB1",
        "components": len(COMPONENTS),
        "pads": len(pads()),
        "nc_pads": len(nc_pins()),
        "nets": len(tab),
        "pins_per_net": {n["name"]: n["count"] for n in tab},
        "problems": probs,
    }, ensure_ascii=False, indent=2))
    sys.exit(0 if not probs else 1)
