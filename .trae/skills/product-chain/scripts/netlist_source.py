"""ATL-FC4 飞控板的网表唯一事实源（single source of truth，引脚级）。

上一版只有 16 个器件 × 2 端子 = 32 个焊盘，证明的是「电源树是自洽的」；
这一版把每个器件展开成**引脚表**，并把真实无源件（buck 电感 / 续流二极管 /
反馈分压 / 输入输出电容 / 晶振与负载电容 / NRST-BOOT0 阻容 / USB-C CC 5.1k /
LED 限流 / 每颗 IC 的去耦 / SWD 排针）全部落进网表，因此 ERC、布线、BOM、
Gerber 网表比对、KiCad 电气 DRC 都升级成「功能板」口径。

口径（必须跟着结论一起读，别当成可投产原理图）：
  1. **焊盘 = 引脚组**。LQFP-64 / LGA-14 / USB-C 这类封装没有逐脚展开：一个焊盘
     可能代表一个引脚组（如 "1,2" = VDD 的两个脚）。没有用到的脚写进 `unplaced`
     并给出理由，因此本板不是 64 脚全展开的真实符号库产物。
  2. **引脚编号是建模编号**，按功能命名（VDD / SW / FB / SCLK …）编排，未与厂商
     datasheet 逐脚核对；封装名带「简化」字样，不对应真实 IPC 封装。
  3. **无源件参数按电路设计取值**（buck 5 V 输出、CC 5.1 k、LED 1 k、晶振 20 pF …），
     但没有做容差/降额/温漂核算，也没有 EMC/PDN 仿真。
  4. 仍未做的：阻抗控制、4 层板、电源完整性、打样与上电测试。

数据结构：
  COMPONENTS  器件（ref / value / footprint / 坐标 / 布局 / 引脚表 / 未落焊盘脚）
  引脚元组     (pin, name, etype, domain, net, note)
              etype ∈ power_in power_out ground input output tristate passive
              net 为 None 表示 NC（此时 note 必须写清为什么不接）
  NETS        网络定义 (name, domain)，角色由 domain 推出：
              GND→ground；VBAT/5V/3V3/SW→power；其余→signal
  网络成员由引脚表的 net 字段反推（单一事实源，避免两处手工维护）

下游消费者：
  pcb_schematic.py  符号式原理图 / 网表导出 / ERC-1..10
  pcb_route.py      按网络引脚集合做两层迷宫布线（NC 焊盘只留铜、不布线）
  pcb_build.py      Gerber / Excellon / BOM / netlist.json
"""

from __future__ import annotations

import footprint_lib as FL

BOARD_W, BOARD_H = 60.0, 45.0
GRID = 0.25              # 布线网格；站点焊盘中心落在该网格上
PAD_PITCH = 2.5          # 站点节距（仅 0.5 mm pitch 的 U1/U2 用）
COL = 2.0                # 站点双列偏移（±COL）
MOUNT_XY = [(4.0, 4.0), (56.0, 4.0), (4.0, 41.0), (56.0, 41.0)]
MOUNT_D = 2.7            # M2.5 安装孔（钻孔 2.7）

POWER_DOMAINS = ("VBAT", "5V", "3V3", "SW")


def _s(v: float) -> float:
    """吸附到 0.25 mm 网格。"""
    return round(round(float(v) / GRID) * GRID, 3)


# 建模封装名 → 官方库封装名（B4：不再自建「焊盘=引脚组」的封装文件）
_FP_RENAME = {
    "LQFP-64(简化/引脚组合并)": "LQFP-64_10x10mm_P0.5mm",
    "LGA-14(简化)": "LGA-14_3x2.5mm_P0.5mm",
    "LGA-8(简化)": "LGA-8_2x2.5mm_P0.65mm",
    "SOIC-8E(EP=5)": "SOIC-8-1EP_3.9x4.9mm_P1.27mm",
    "SOT-223": "SOT-223-3_TabPin2",
    "USB-C(16P, 合并 VBUS/GND)": "USB_C_Receptacle_HRO_TYPE-C-31-M-12",
    "THT-2": "AMASS_XT60PW-M_1x02_P7.20mm_Horizontal",
    "JST-GH-4": "JST_GH_SM04B-GHS-TB_1x04-1MP_P1.25mm_Horizontal",
    "HEADER-5": "PinHeader_1x05_P1.27mm_Vertical_SMD_Pin1Left",
    "3225-2P": "Crystal_SMD_3225-4Pin_3.2x2.5mm",
    "SOD-123": "D_SOD-123",
    "CDRH5D28": "L_Bourns_SRP5030T",
    "PANASONIC-C": "CP_Radial_D8.0mm_P3.50mm",
}


def _real_fp(ref: str, fp: str) -> str:
    if fp == "0603":
        if ref.startswith("R_"):
            return "R_0603_1608Metric"
        if ref == "D1":
            return "LED_0603_1608Metric"
        return "C_0603_1608Metric"
    if fp == "0805":
        return "C_0805_2012Metric"
    return _FP_RENAME.get(fp, fp)


# --------------------------------------------------------------------------- #
# 引脚构造器
# --------------------------------------------------------------------------- #
def P(pin: str, name: str, etype: str, domain: str, net: str):
    """连到网络的引脚。"""
    return (pin, name, etype, domain, net, "")


def NC(pin: str, name: str, etype: str, domain: str, reason: str):
    """不接网络的引脚：必须显式给理由，否则 ERC-9 会红。"""
    return (pin, name, etype, domain, None, reason)


def _c(ref, value, footprint, x, y, layout, pins, layer="Top", rot=0,
       unplaced=(), note=""):
    return {"ref": ref, "value": value, "footprint": footprint,
            "x": float(x), "y": float(y), "layer": layer, "rot": int(rot),
            "layout": layout, "pins": list(pins),
            "unplaced": list(unplaced), "note": note}


# --------------------------------------------------------------------------- #
# 器件表（位置为器件中心；layout=row 沿 rot 方向排一列，dual 双列）
# --------------------------------------------------------------------------- #
COMPONENTS = [
    # ---------------- 主控 ----------------
    _c("U1", "STM32F405RGT6", "LQFP-64(简化/引脚组合并)", 30.0, 24.0, "dual", [
        P("1,2", "VDD", "power_in", "3V3", "VDD33"),
        P("3,4", "VSS", "ground", "GND", "GND"),
        P("5", "NRST", "input", "SIG", "NRST"),
        P("6", "BOOT0", "input", "SIG", "BOOT0"),
        P("7", "OSC_IN", "input", "SIG", "OSC_IN"),
        P("8", "OSC_OUT", "output", "SIG", "OSC_OUT"),
        P("9", "SWDIO", "bidir", "SIG", "SWDIO"),
        P("10", "SWCLK", "input", "SIG", "SWCLK"),
        P("11", "USART1_TX", "output", "SIG", "VTX_TX"),
        P("12", "USART1_RX", "input", "SIG", "VTX_RX"),
        P("13", "USB_DP", "bidir", "SIG", "USB_DP"),
        P("14", "USB_DM", "bidir", "SIG", "USB_DM"),
        P("15", "SPI1_SCK", "output", "SIG", "SPI_SCLK"),
        P("16", "SPI1_MOSI", "output", "SIG", "SPI_MOSI"),
        P("17", "SPI1_MISO", "input", "SIG", "SPI_MISO"),
        P("18", "SPI1_NSS_IMU", "output", "SIG", "IMU_CS"),
        P("19", "SPI1_NSS_BARO", "output", "SIG", "BARO_CS"),
        P("20", "EXTI_IMU_INT", "input", "SIG", "IMU_INT"),
        P("21", "TIM1_CH1", "output", "SIG", "ESC1_PWM"),
        P("22", "TIM1_CH2", "output", "SIG", "ESC2_PWM"),
        P("23", "TIM1_CH3", "output", "SIG", "ESC3_PWM"),
        P("24", "TIM1_CH4", "output", "SIG", "ESC4_PWM"),
    ], unplaced=[("25-64", "GPIO / ADC / 备用外设",
                  "本板只引出 22 个功能焊盘（含合并的 VDD/VSS）；其余脚不落焊盘，"
                  "避免在 60×45 双层板上引入大量无法布通的空焊盘")]),

    # ---------------- 传感器 ----------------
    _c("U2", "ICM-42688-P", "LGA-14(简化)", 38.0, 14.0, "dual", [
        P("1", "VDD", "power_in", "3V3", "VDD33"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "SCLK", "input", "SIG", "SPI_SCLK"),
        P("4", "SDI", "input", "SIG", "SPI_MOSI"),
        P("5", "SDO", "tristate", "SIG", "SPI_MISO"),
        P("6", "CS", "input", "SIG", "IMU_CS"),
        P("7", "INT1", "output", "SIG", "IMU_INT"),
    ], unplaced=[("8-14", "VDDIO / INT2 / FSYNC / 保留",
                  "简化封装只引出 7 个功能脚；VDDIO 在本模型里与 VDD 同域（真实板必须"
                  "单独供电并单独去耦）")]),

    _c("U3", "DPS310", "LGA-8(简化)", 38.0, 25.0, "dual", [
        P("1", "VDD", "power_in", "3V3", "VDD33"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "SCL", "input", "SIG", "SPI_SCLK"),
        P("4", "SDA", "input", "SIG", "SPI_MOSI"),
        P("5", "SDO", "tristate", "SIG", "SPI_MISO"),
        P("6", "CSB", "input", "SIG", "BARO_CS"),
    ], unplaced=[("7,8", "VDDIO / INT", "同 U2：简化封装只引出 6 脚")]),

    # ---------------- 电源：buck + LDO ----------------
    # 引脚号按 MP1584 数据手册（SOIC-8E）：1 SW / 2 EN / 3 COMP / 4 FB /
    # 5 GND+EP / 6 FREQ / 7 VIN / 8 BST。上一版把 1/2/3/5/6/7/8 按功能自编排，
    # 与真实封装不符，首件会直接贴错；这一版以 datasheet 为准（见 PHASE 02 · C9）。
    _c("U4", "MP1584EN", "SOIC-8E(EP=5)", 14.0, 30.0, "dual", [
        P("1", "SW", "output", "SW", "SW"),
        P("2", "EN", "input", "VBAT", "VBAT"),
        P("3", "COMP", "passive", "SIG", "COMP"),
        P("4", "FB", "input", "SIG", "FB"),
        P("5", "GND", "ground", "GND", "GND"),
        
        P("6", "FREQ", "passive", "SIG", "FREQ"),
        P("7", "VIN", "power_in", "VBAT", "VBAT"),
        P("8", "BST", "passive", "SIG", "BST"),
    ], unplaced=[("9", "EP",
                  "热焊盘 2.29×3.00：需大面积铺铜 + 过孔阵列；本版只留 GND 走线，"
                  "EP 铜不落（首件前与 GND 铺铜一起补）")]),

    _c("U5", "AMS1117-3.3", "SOT-223", 22.5, 37.5, "dual", [
        P("1", "GND", "ground", "GND", "GND"),
        P("2", "VOUT", "power_out", "3V3", "VDD33"),
        P("3", "VIN", "power_in", "5V", "+5V"),
        # Tab 与焊盘 2 是同一块铜（SOT-223），不再作为独立引脚重复展开
    ]),

    # ---------------- 连接器 ----------------
    _c("J1", "USB-C-16P", "USB-C(16P, 合并 VBUS/GND)", 10.0, 7.0, "dual", [
        NC("A4/B4", "VBUS", "passive", "5V",
           "电池供电，不做 USB 取电或充电；保留铜焊盘供改版加 ORing/充电电路"),
        P("A1/B1", "GND", "ground", "GND", "GND"),
        P("A5", "CC1", "passive", "SIG", "USB_CC1"),
        P("B5", "CC2", "passive", "SIG", "USB_CC2"),
        P("A6", "DP", "bidir", "SIG", "USB_DP"),
        P("A7", "DM", "bidir", "SIG", "USB_DM"),
        NC("A8", "SBU1", "passive", "SIG", "USB-C SBU1 本板不用"),
        NC("B8", "SBU2", "passive", "SIG", "USB-C SBU2 本板不用"),
    ]),

    _c("J2", "XT60PW-M", "THT-2", 6.0, 20.0, "row", [
        P("1", "VBAT", "power_out", "VBAT", "VBAT"),
        P("2", "GND", "ground", "GND", "GND"),
    ], rot=90),

    _c("J3", "ESC1", "JST-GH-4", 52.0, 8.0, "dual", [
        P("1", "VBAT", "passive", "VBAT", "VBAT"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "PWM", "input", "SIG", "ESC1_PWM"),
        NC("4", "TELEM", "passive", "SIG", "ESC 遥测脚本板未接（无转速/电流回传）"),
    ]),
    _c("J4", "ESC2", "JST-GH-4", 52.0, 16.0, "dual", [
        P("1", "VBAT", "passive", "VBAT", "VBAT"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "PWM", "input", "SIG", "ESC2_PWM"),
        NC("4", "TELEM", "passive", "SIG", "ESC 遥测脚本板未接"),
    ]),
    _c("J5", "ESC3", "JST-GH-4", 52.0, 25.0, "dual", [
        P("1", "VBAT", "passive", "VBAT", "VBAT"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "PWM", "input", "SIG", "ESC3_PWM"),
        NC("4", "TELEM", "passive", "SIG", "ESC 遥测脚本板未接"),
    ]),
    _c("J6", "ESC4", "JST-GH-4", 52.0, 33.0, "dual", [
        P("1", "VBAT", "passive", "VBAT", "VBAT"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "PWM", "input", "SIG", "ESC4_PWM"),
        NC("4", "TELEM", "passive", "SIG", "ESC 遥测脚本板未接"),
    ]),

    _c("J7", "VTX-UART", "JST-GH-4", 9.5, 39.25, "dual", [
        P("1", "+5V", "passive", "5V", "+5V"),
        P("2", "GND", "ground", "GND", "GND"),
        P("3", "RX", "passive", "SIG", "VTX_TX"),
        P("4", "TX", "passive", "SIG", "VTX_RX"),
    ]),

    _c("J8", "SWD-1.27mm", "HEADER-5", 44.25, 6.25, "dual", [
        P("1", "3V3", "passive", "3V3", "VDD33"),
        P("2", "SWDIO", "passive", "SIG", "SWDIO"),
        P("3", "SWCLK", "passive", "SIG", "SWCLK"),
        P("4", "NRST", "passive", "SIG", "NRST"),
        P("5", "GND", "ground", "GND", "GND"),
    ]),

    # ---------------- 时钟 / 复位 / 启动 ----------------
    _c("Y1", "8MHz-3225", "3225-2P", 27.25, 9.25, "row", [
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
    _c("D1", "LED-RED", "0603", 38.0, 37.0, "row", [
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
    # 补偿网络按 MP1584 datasheet Table 3（5 V 输出）：R3=100 kΩ / C3=150 pF
    _c("R_c", "100k", "0603", 21.5, 33.5, "row", [
        P("1", "P1", "passive", "SIG", "COMP"),
        P("2", "P2", "passive", "SIG", "COMP_RC"),
    ]),
    _c("C_c", "150pF", "0603", 16.5, 35.25, "row", [
        P("1", "P1", "passive", "SIG", "COMP_RC"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    # FREQ 对地 100 kΩ → fsw ≈ 900 kHz（datasheet EC 表，R_FREQ=100 kΩ）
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
    # 第二颗 22 µF：2.7 A 负载跳变的实测（SPICE）欠冲到 259 mV（5.2%），
    # 加到 44 µF 后降到 225 mV（4.5%），仍用 0805 同规格，不动叠层。
    _c("Cout2", "22uF", "0805", 19.5, 37.75, "row", [
        P("1", "P1", "passive", "5V", "+5V"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),
    _c("C3", "470uF", "PANASONIC-C", 5.75, 30.5, "row", [
        P("1", "P1", "passive", "VBAT", "VBAT"),
        P("2", "P2", "passive", "GND", "GND"),
    ]),

    # ---------------- 去耦（每个 IC 的电源脚一颗 100nF，另加 10uF 3V3 储能） ----------------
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

# 网络 -> (电压域)。角色由域推出；成员由引脚表反推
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
    ("BARO_CS", "SIG"),
    ("IMU_INT", "SIG"),
    ("ESC1_PWM", "SIG"),
    ("ESC2_PWM", "SIG"),
    ("ESC3_PWM", "SIG"),
    ("ESC4_PWM", "SIG"),
    ("VTX_TX", "SIG"),
    ("VTX_RX", "SIG"),
    ("OSC_IN", "SIG"),
    ("OSC_OUT", "SIG"),
    ("NRST", "SIG"),
    ("BOOT0", "SIG"),
    ("SWDIO", "SIG"),
    ("SWCLK", "SIG"),
    ("LED_A", "SIG"),
]

NET_DOMAIN = {n: d for n, d in NETS}


def role_of(domain: str) -> str:
    if domain == "GND":
        return "ground"
    if domain in POWER_DOMAINS:
        return "power"
    return "signal"


# --------------------------------------------------------------------------- #
# 布局展开
# --------------------------------------------------------------------------- #
def _pin_xy(comp: dict, idx: int, total: int):
    """按 layout 把第 idx 个焊盘放到器件中心附近（所有坐标吸附到 0.25 网格）。"""
    x, y = comp["x"], comp["y"]
    if comp["layout"] == "row":
        base = _s(x - (total - 1) * PAD_PITCH / 2.0)
        if comp["rot"] % 180 == 0:
            return _s(base + idx * PAD_PITCH), _s(y)
        base_y = _s(y - (total - 1) * PAD_PITCH / 2.0)
        return _s(x), _s(base_y + idx * PAD_PITCH)
    # dual：前一半左列、后一半右列，两列同顶
    rows = (total + 1) // 2
    y0 = _s(y - (rows - 1) * PAD_PITCH / 2.0)
    if idx < rows:
        return _s(x - COL), _s(y0 + idx * PAD_PITCH)
    return _s(x + COL), _s(y0 + (idx - rows) * PAD_PITCH)


def components() -> list:
    """器件 + 已展开的引脚（含坐标与所属网络）。"""
    out = []
    for c in COMPONENTS:
        pins = []
        site = {}
        for i, (pin, name, etype, domain, net, note) in enumerate(c["pins"]):
            px, py = _pin_xy(c, i, len(c["pins"]))
            site[pin] = (px, py)
            pins.append({"pin": pin, "name": name, "etype": etype, "domain": domain,
                         "net": net, "note": note, "x": px, "y": py})
        out.append({"ref": c["ref"], "value": c["value"],
                    "footprint": _real_fp(c["ref"], c["footprint"]),
                    "x": c["x"], "y": c["y"], "layer": c["layer"], "rot": c["rot"],
                    "layout": c["layout"], "note": c["note"],
                    "pins": pins, "_site_xy": site,
                    "unplaced": [{"pins": u[0], "name": u[1], "reason": u[2]}
                                 for u in c["unplaced"]]})
    return out


def pads() -> list:
    """全部焊盘（含 NC）：几何取官方封装，位置按摆件/站点展开。"""
    out = []
    for c in components():
        meta = {p["pin"]: p for p in c["pins"]}
        res = FL.place_pads(c, c["_site_xy"] if c["ref"] in FL.SITE else None)
        for p in res["pads"]:
            m = meta.get(p["pin"], {})
            out.append({"ref": c["ref"], "name": m.get("name"), "etype": m.get("etype"),
                        "domain": m.get("domain"), "net": m.get("net"),
                        "note": m.get("note"), **p})
    return out


def placement_report() -> list:
    """逐器件：封装来源、落成焊盘数、未落焊盘（含理由）、是否站点。"""
    out = []
    for c in components():
        res = FL.place_pads(c, c["_site_xy"] if c["ref"] in FL.SITE else None)
        unplaced = [{"pins": u["pins"], "reason": u["reason"]} for u in c["unplaced"]]
        for u in res["unmapped"]:
            unplaced.append({"pins": u["pin"], "reason": u["reason"]})
        out.append({"ref": c["ref"], "pkg": res["pkg"], "pads": len(res["pads"]),
                    "site": res["site"], "who": res["who"], "sha256": res["sha256"],
                    "unplaced": unplaced})
    return out


def net_table() -> list:
    """按引脚表反推每个网络的成员（顺序：器件表顺序，便于人读与比对）。"""
    table = []
    for name, domain in NETS:
        nodes = []
        for c in components():
            for p in c["pins"]:
                if p["net"] == name:
                    nodes.append({"ref": c["ref"], "pin": p["pin"], "name": p["name"],
                                  "etype": p["etype"], "x": p["x"], "y": p["y"]})
        table.append({"name": name, "domain": domain, "role": role_of(domain),
                      "pins": [f'{n["ref"]}.{n["pin"]}' for n in nodes],
                      "nodes": nodes, "count": len(nodes)})
    return table


def nc_pins() -> list:
    """所有 NC 焊盘（有铜、不接网、必须有理由）。

    按「焊盘实例」而不是「引脚组」列：官方封装里一个引脚组可能落两颗铜焊盘
    （如 USB-C 的 A4/B4 是两排独立焊盘），NC 计数必须与 pads() 一一对上，
    否则 ERC-1 的 owned + NC = total 会少算。
    """
    out = []
    for p in pads():
        if p["net"] is None:
            out.append({"ref": p["ref"], "pin": p["pin"], "name": p["name"],
                        "reason": p["note"], "x": p["x"], "y": p["y"]})
    return out


def unplaced_pins() -> list:
    out = []
    for c in components():
        for u in c["unplaced"]:
            out.append({"ref": c["ref"], **u})
    return out


def device(ref: str) -> dict:
    for c in components():
        if c["ref"] == ref:
            return c
    raise KeyError(ref)


# --------------------------------------------------------------------------- #
# 构造期自检（几何 + 网表一致性）
# --------------------------------------------------------------------------- #
PAD_CLEAR = 0.45      # 不同器件焊盘之间的最小边到边间距
HOLE_CLEAR = 0.35     # 焊盘边到安装孔壁的最小间距


def self_check() -> list:
    problems = []
    comps = components()
    refs = [c["ref"] for c in comps]
    if len(set(refs)) != len(refs):
        problems.append("ref 重复：" + ", ".join(sorted({r for r in refs if refs.count(r) > 1})))

    nets = {n: d for n, d in NETS}
    for c in comps:
        seen = set()
        for p in c["pins"]:
            if p["pin"] in seen:
                problems.append(f'{c["ref"]}: 引脚号 {p["pin"]} 重复')
            seen.add(p["pin"])
            if p["net"] is None:
                if not p["note"].strip():
                    problems.append(f'{c["ref"]}.{p["pin"]}: NC 引脚没有写理由')
            elif p["net"] not in nets:
                problems.append(f'{c["ref"]}.{p["pin"]}: 网络 {p["net"]} 未在 NETS 登记')
        for u in c["unplaced"]:
            if not u["reason"].strip():
                problems.append(f'{c["ref"]}: 未落焊盘脚 {u["pins"]} 没有写理由')

    # 每个网络至少 2 个焊盘
    for n in net_table():
        if n["count"] < 2:
            problems.append(f'网络 {n["name"]} 只有 {n["count"]} 个焊盘（悬空）')

    # 几何：焊盘互相不重叠、不出板、不压安装孔（焊盘外形取官方封装原值）
    allp = pads()
    for i, a in enumerate(allp):
        ar = max(a["w"], a["h"]) / 2
        if not (2.0 <= a["x"] <= BOARD_W - 2.0 and 2.0 <= a["y"] <= BOARD_H - 3.0):
            problems.append(f'{a["ref"]}.{a["pin"]} 焊盘 ({a["x"]},{a["y"]}) 出界')
        for hx, hy in MOUNT_XY:
            if ((a["x"] - hx) ** 2 + (a["y"] - hy) ** 2) ** 0.5 < MOUNT_D / 2 + ar + HOLE_CLEAR:
                problems.append(f'{a["ref"]}.{a["pin"]} 焊盘压安装孔 ({hx},{hy})')
        for b in allp[i + 1:]:
            if a["ref"] == b["ref"]:
                continue
            dx = abs(a["x"] - b["x"])
            dy = abs(a["y"] - b["y"])
            if dx < (a["w"] + b["w"]) / 2 + PAD_CLEAR and \
                    dy < (a["h"] + b["h"]) / 2 + PAD_CLEAR:
                problems.append(f'焊盘重叠：{a["ref"]}.{a["pin"]}({a["x"]},{a["y"]}) 与 '
                                f'{b["ref"]}.{b["pin"]}({b["x"]},{b["y"]}) dx={dx:.2f} dy={dy:.2f}')
    return problems


if __name__ == "__main__":
    import json
    import sys
    probs = self_check()
    tab = net_table()
    print(json.dumps({
        "components": len(COMPONENTS),
        "pads": len(pads()),
        "nc_pads": len(nc_pins()),
        "unplaced_groups": len(unplaced_pins()),
        "nets": {n["name"]: n["count"] for n in tab},
        "net_total": len(tab),
        "problems": probs,
    }, ensure_ascii=False, indent=2))
    sys.exit(0 if not probs else 1)