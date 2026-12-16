"""ATL-FC4 固件与接线校验：网表 → 引脚映射 / 接线表 → 与固件头文件逐项对账。

确定性工具，只读网表与固件源码，输出：
  firmware/pinmap.json          机器可读引脚映射
  firmware/WIRING.md            接线表（电源树 / MCU 信号 / 连接器 / NC）
  firmware/firmware_check.json  校验结论

不做：目标机编译、烧录、上电、试飞。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from datetime import datetime

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, save_json, utf8_stdout

PERIPHERAL = {
    "VDD33": "PWR",
    "GND": "PWR",
    "NRST": "NRST",
    "BOOT0": "BOOT",
    "OSC_IN": "HSE",
    "OSC_OUT": "HSE",
    "SWDIO": "SWD",
    "SWCLK": "SWD",
    "VTX_TX": "USART1_TX",
    "VTX_RX": "USART1_RX",
    "USB_DP": "USB_OTG_FS",
    "USB_DM": "USB_OTG_FS",
    "SPI_SCLK": "SPI1",
    "SPI_MOSI": "SPI1",
    "SPI_MISO": "SPI1",
    "IMU_CS": "SPI1_NSS",
    "BARO_CS": "SPI1_NSS",
    "IMU_INT": "EXTI",
    "ESC1_PWM": "TIM1_CH1",
    "ESC2_PWM": "TIM1_CH2",
    "ESC3_PWM": "TIM1_CH3",
    "ESC4_PWM": "TIM1_CH4",
}

CONNECTOR_NAMES = {
    "J1": "USB-C 16P（调试/日志）",
    "J2": "XT60PW-M（4S 电池输入）",
    "J3": "ESC1（JST-GH-4）",
    "J4": "ESC2（JST-GH-4）",
    "J5": "ESC3（JST-GH-4）",
    "J6": "ESC4（JST-GH-4）",
    "J7": "VTX-UART（JST-GH-4）",
    "J8": "SWD-1.27mm（5P）",
}

CONFIG_EXPECTED = {
    "FC_LOOP_HZ": 400.0,
    "FC_BATTERY_CELLS": 4.0,
    "FC_ANGLE_KP": 6.0,
    "FC_RATE_KP": 2.5,
    "FC_RATE_KI": 12.0,
    "FC_CELL_LOW_V": 3.50,
    "FC_CELL_CRIT_V": 3.20,
    "FC_LOW_BATT_DEBOUNCE_S": 2.00,
    "FC_LINK_TIMEOUT_S": 0.50,
    "FC_TILT_LIMIT_RAD": 0.7853982,
    "FC_GYRO_LIMIT_RAD_S": 8.726646,
    "FC_ATT_DEBOUNCE_S": 1.00,
    "FC_ARM_CELL_MIN_V": 3.60,
}


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def check(cid: str, name: str, passed: bool, value, limit, unit: str, detail: str) -> dict:
    return {"id": cid, "name": name, "pass": bool(passed), "value": value,
            "limit": limit, "unit": unit, "detail": detail}


def build_pinmap(netlist: dict) -> tuple:
    mcu = {}
    for pad in netlist.get("pads") or []:
        if pad.get("ref") == "U1" and pad.get("net"):
            mcu[pad["net"]] = {
                "net": pad["net"],
                "mcu_pin": str(pad.get("pin")),
                "pin_name": pad.get("name"),
                "etype": pad.get("etype"),
                "peripheral": PERIPHERAL.get(pad["net"]),
                "package_pin": None,
                "status": "confirmed_net_level",
            }
    signals = sorted(mcu.values(), key=lambda x: _pin_key(x["mcu_pin"]))

    conn_pins: dict = {}
    for net in netlist.get("nets") or []:
        for pad in net.get("nodes") or []:
            ref = pad.get("ref")
            if ref in CONNECTOR_NAMES:
                conn_pins.setdefault(ref, {})[str(pad.get("pin"))] = {
                    "pin": str(pad.get("pin")),
                    "pad_name": pad.get("name"),
                    "net": net.get("name"),
                    "etype": pad.get("etype"),
                }
    nc = [dict(x) for x in (netlist.get("nc") or [])]
    for item in nc:
        ref = item.get("ref")
        if ref in conn_pins:
            conn_pins[ref].setdefault(str(item.get("pin")), {
                "pin": str(item.get("pin")),
                "pad_name": item.get("name"),
                "net": None,
                "etype": "nc",
                "nc_reason": item.get("reason"),
            })
            conn_pins[ref][str(item.get("pin"))]["nc_reason"] = item.get("reason")

    connectors = []
    for ref in sorted(CONNECTOR_NAMES):
        pins = sorted(conn_pins.get(ref, {}).values(), key=lambda x: _pin_key(x["pin"]))
        connectors.append({"ref": ref, "name": CONNECTOR_NAMES[ref], "pins": pins})
    return signals, connectors, nc


def _pin_key(pin: str):
    return [int(p) if p.isdigit() else 999 for p in re.split(r"[^0-9]+", pin) if p != ""] or [999]


def parse_header(text: str) -> dict:
    out: dict = {}
    for sig, kind, value in re.findall(
            r"#define\s+FC_PIN_(.+?)_(NET|MCU_PIN|PERIPH)\s+\"([^\"]*)\"", text):
        out.setdefault(sig, {})[kind] = value
    return out


def parse_config(text: str) -> dict:
    out = {}
    for key, raw in re.findall(
            r"#define\s+(FC_[A-Z0-9_]+)\s+([-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?)f?", text):
        out[key] = float(raw)
    return out


def wiring_md(pinmap: dict) -> str:
    lines = [
        "# ATL-FC4 接线表",
        "",
        "> 由 `firmware_check.py` 从 `work/atlas4/pcb/netlist.json` 生成。",
        "> 网表 `pin` 是原理图级编号，不是 LQFP-64 封装脚号；封装脚号待 datasheet 逐脚核对。",
        "> 本表是电气连接定义，不代表已打样、已上电。",
        "",
        "## 1. 电源树",
        "",
        "| 级 | 器件 | 输入 | 输出 | 依据 |",
        "|---|---|---|---|---|",
        "| 电池 | BAT-4S5200 / J2 XT60 | 14.8 V（4S，10.0–16.8 V） | VBAT | BOM + netlist `VBAT` |",
        "| 一级降压 | U4 MP1584EN（buck） | VBAT | +5V / 3 A | netlist `SW/FB/BST/COMP`；R1 75k / R2 14.3k |",
        "| 二级降压 | U5 AMS1117-3.3（LDO） | +5V | VDD33 / 3.3 V | netlist `VDD33`；U1/U2/U3/J8 去耦 |",
        "| 指示 | R_LED 1k + D1 红 LED | +5V | — | 电源指示，非 MCU 控制 |",
        "",
        "## 2. MCU 信号（U1 STM32F405RGT6）",
        "",
        "| 网名 | 网表脚号 | 引脚名 | 类型 | 外设 |",
        "|---|---|---|---|---|",
    ]
    for s in pinmap["signals"]:
        lines.append(f'| `{s["net"]}` | {s["mcu_pin"]} | {s["pin_name"]} | {s["etype"]} | {s["peripheral"]} |')
    lines += ["", "## 3. 连接器", ""]
    for c in pinmap["connectors"]:
        lines += [f'### {c["ref"]} · {c["name"]}', "", "| 脚 | 焊盘名 | 网络 | 类型 | 备注 |", "|---|---|---|---|---|"]
        for p in c["pins"]:
            net = f'`{p["net"]}`' if p.get("net") else "—"
            note = p.get("nc_reason") or ""
            lines.append(f'| {p["pin"]} | {p.get("pad_name") or "—"} | {net} | {p.get("etype")} | {note} |')
        lines.append("")
    lines += ["## 4. NC 脚（不连接，必须有理由）", "", "| 器件 | 脚 | 名称 | 理由 |", "|---|---|---|---|"]
    for n in pinmap["nc"]:
        lines.append(f'| {n.get("ref")} | {n.get("pin")} | {n.get("name")} | {n.get("reason")} |')
    lines += ["", "## 5. 未落焊盘的 MCU 脚", "", "| 器件 | 脚 | 名称 | 理由 |", "|---|---|---|---|"]
    for u in pinmap["unplaced"]:
        lines.append(f'| {u.get("ref")} | {u.get("pins")} | {u.get("name")} | {u.get("reason")} |')
    lines += [
        "",
        "## 6. 固件对应",
        "",
        "- 头文件：`work/atlas4/firmware/include/board_pins.h`",
        "- 机器可读：`work/atlas4/firmware/pinmap.json`",
        "- 目标机入口：`work/atlas4/firmware/target/main_stm32f405.c`（未交叉编译）",
        "- 控制核心：`work/atlas4/firmware/src/flight_core.c`（主机 13 例单元测试通过）",
        "",
    ]
    return "\n".join(lines)


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="ATL-FC4 固件与接线校验")
    ap.add_argument("--netlist", required=True)
    ap.add_argument("--firmware", required=True)
    ap.add_argument("--loop", required=True)
    ap.add_argument("--sim", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    netlist = load_json(args.netlist)
    loop = load_json(args.loop)
    sim = load_json(args.sim)
    fw = os.path.abspath(args.firmware)
    out_dir = ensure_dir(args.out)

    signals, connectors, nc = build_pinmap(netlist)
    pinmap = {
        "schema": "productchain/pinmap@1",
        "generated_at": now_iso(),
        "source": os.path.abspath(args.netlist),
        "mcu": "STM32F405RGT6",
        "pin_number_scope": "netlist pin ids are schematic-level ids, not LQFP-64 package pins",
        "package_pin": "null: datasheet pin-by-pin cross-check still open",
        "signals": signals,
        "connectors": connectors,
        "nc": nc,
        "unplaced": netlist.get("unplaced") or [],
        "counts": {
            "mcu_signals": len(signals),
            "connectors": len(connectors),
            "connector_pins": sum(len(c["pins"]) for c in connectors),
            "nc": len(nc),
        },
    }
    save_json(os.path.join(out_dir, "pinmap.json"), pinmap)
    with open(os.path.join(out_dir, "WIRING.md"), "w", encoding="utf-8") as f:
        f.write(wiring_md(pinmap))

    header_text = open(os.path.join(fw, "include", "board_pins.h"), encoding="utf-8").read()
    config_text = open(os.path.join(fw, "include", "flight_config.h"), encoding="utf-8").read()
    header = parse_header(header_text)
    config = parse_config(config_text)

    checks = []
    missing = [s["net"] for s in signals
               if s["net"] not in header
               or header[s["net"]].get("NET") != s["net"]
               or header[s["net"]].get("MCU_PIN") != s["mcu_pin"]
               or header[s["net"]].get("PERIPH") != s["peripheral"]]
    extra = sorted(set(header) - {s["net"] for s in signals})
    checks.append(check(
        "FC-01", "MCU 引脚映射与网表一致", not missing and not extra,
        len(signals) - len(missing), len(signals), "signal",
        f"missing/mismatch={missing[:6]}, extra={extra[:6]}"))

    bad_conn = [c["ref"] for c in connectors
                if not c["pins"] or any(not p.get("net") and not p.get("nc_reason") for p in c["pins"])]
    checks.append(check(
        "FC-02", "连接器接线完整（含 NC 理由）", not bad_conn,
        len(connectors) - len(bad_conn), len(connectors), "connector",
        f"bad={bad_conn}; pin rows={pinmap['counts']['connector_pins']}, nc={len(nc)}"))

    cfg_bad = [k for k, v in CONFIG_EXPECTED.items()
               if k not in config or abs(config[k] - v) > 1e-6]
    checks.append(check(
        "FC-03", "固件配置常量与方案阈值一致", not cfg_bad,
        len(CONFIG_EXPECTED) - len(cfg_bad), len(CONFIG_EXPECTED), "const",
        f"bad={cfg_bad}"))

    vout = (loop.get("derived") or {}).get("vout_setpoint_v")
    duty = (loop.get("derived") or {}).get("duty")
    headroom = None if vout is None else vout - 3.3
    rails_ok = (vout is not None and 4.85 <= vout <= 5.15
                and duty is not None and duty <= 0.85
                and headroom is not None and headroom >= 1.3)
    checks.append(check(
        "FC-04", "电源轨工作点（5V 反馈 / 3V3 裕量）", rails_ok,
        round(vout, 4) if vout is not None else None, "4.85–5.15 V", "V",
        f"duty={duty}, 3V3 headroom={headroom:.3f} V vs 1.3 V（AMS1117 1 A 最大压差，手册量级）"))

    derived = sim.get("derived") or {}
    mass = (sim.get("inputs") or {}).get("mass_kg", {}).get("value")
    endur = derived.get("endurance_min")
    weight = derived.get("weight_n")
    tw = derived.get("tw")
    tj = derived.get("tj_c")
    sys_ok = (endur is not None and endur >= 25.0
              and mass is not None and mass <= 1.35 + 1e-9
              and tw is not None and tw >= 2.0
              and tj is not None and tj <= 85.0)
    checks.append(check(
        "FC-05", "整机指标与方案目标一致（续航/重量/推重/结温）", sys_ok,
        round(endur, 2) if endur is not None else None, ">=25 min", "min",
        f"mass={mass} kg, weight={weight if weight is not None else 0:.2f} N, "
        f"T/W={tw if tw is not None else 0:.2f}, Tj={tj if tj is not None else 0:.2f} °C（解析估算）"))

    host_path = os.path.join(fw, "test_results.json")
    host = load_json(host_path) if os.path.exists(host_path) else {}
    host_sum = host.get("summary") or {}
    host_ok = bool(host_sum.get("pass_all")) and host_sum.get("cases", 0) >= 10
    checks.append(check(
        "FC-06", "固件主机单元测试", host_ok,
        f'{host_sum.get("pass", 0)}/{host_sum.get("cases", 0)}',
        "全部通过", "case",
        f"fail={host_sum.get('fail')}, source={os.path.abspath(host_path)}"))

    passed = all(c["pass"] for c in checks)
    report = {
        "schema": "productchain/firmware-check@1",
        "generated_at": now_iso(),
        "pass": passed,
        "firmware": fw,
        "pinmap": os.path.join(out_dir, "pinmap.json"),
        "wiring": os.path.join(out_dir, "WIRING.md"),
        "host_test": os.path.abspath(host_path),
        "summary": {
            "checks": len(checks),
            "pass": sum(1 for c in checks if c["pass"]),
            "fail": sum(1 for c in checks if not c["pass"]),
            "mcu_signals": len(signals),
            "connector_pins": pinmap["counts"]["connector_pins"],
            "host_cases": host_sum.get("cases", 0),
            "host_pass": host_sum.get("pass", 0),
        },
        "checks": checks,
        "scope": "net/peripheral level + host tests; no target build, flashing, power-up or flight",
    }
    save_json(os.path.join(out_dir, "firmware_check.json"), report)
    print(json.dumps({"pass": passed, "summary": report["summary"],
                      "out": os.path.abspath(os.path.join(out_dir, "firmware_check.json"))},
                     ensure_ascii=False))
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())