# -*- coding: utf-8 -*-
"""只读网表/pinmap/头文件一致性检查，不推断 LQFP 封装脚号。"""

from __future__ import annotations

import os
import re
from pathlib import Path
from typing import Any, Mapping

from . import common, profiles

_SWD_NETS = {"SWDIO", "SWCLK", "NRST", "GND", "VDD33"}
_UART_NETS = {"VTX_TX", "VTX_RX"}


def _number(value: Any) -> int | float | None:
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return value
    return None


def _pin_key(value: Any) -> str:
    return str(value).strip() if value is not None else ""


def _display_path(path: Path | None, project_root: Path | None) -> str | None:
    if path is None:
        return None
    if project_root is not None:
        try:
            return path.resolve(strict=False).relative_to(project_root).as_posix()
        except (ValueError, OSError):
            pass
    return str(path)


def _pad_record(pad: Mapping[str, Any]) -> dict[str, Any]:
    return {
        "ref": pad.get("ref"),
        "name": pad.get("name"),
        "pin": pad.get("pin"),
        "num": pad.get("num"),
        "net": pad.get("net"),
        "etype": pad.get("etype"),
        "note": pad.get("note"),
        # 没有真实几何字段时保持 null，不根据引脚序号推算坐标。
        "x": _number(pad.get("x")),
        "y": _number(pad.get("y")),
        "w": _number(pad.get("w")),
        "h": _number(pad.get("h")),
    }


def _macro_values(header_text: str) -> dict[str, str]:
    pattern = re.compile(
        r"^\s*#\s*define\s+([A-Za-z_][A-Za-z0-9_]*)\s+\"([^\"]*)\"",
        re.MULTILINE,
    )
    return {match.group(1): match.group(2) for match in pattern.finditer(header_text)}


class _Collector:
    def __init__(self) -> None:
        self.checks: list[dict[str, Any]] = []
        self.codes: list[str] = []

    def add(
        self,
        check_id: str,
        name: str,
        passed: bool,
        detail: str,
        *,
        code: str | None = None,
    ) -> None:
        self.checks.append({
            "id": check_id,
            "name": name,
            "pass": bool(passed),
            "detail": detail,
        })
        if not passed and code:
            for value in (code, "FW_PCB_CHECK_FAILED"):
                if value not in self.codes:
                    self.codes.append(value)

    def fail(self, code: str) -> None:
        if code not in self.codes:
            self.codes.append(code)
        if "FW_PCB_CHECK_FAILED" not in self.codes:
            self.codes.append("FW_PCB_CHECK_FAILED")


def _not_applicable(target: Mapping[str, Any]) -> dict[str, Any]:
    return {
        "status": "not_applicable",
        "pass": True,
        "checks": [],
        "board": None,
        "swd": {"status": "not_applicable", "pass": None, "package_pin_verified": False},
        "uart": {"status": "not_applicable", "pass": None},
        "package_pin_verified": False,
        "package_pin_status": "unverified",
        "blocking_codes": [],
        "netlist": None,
        "target_id": target.get("id"),
        "board_scope": (target.get("pcb") or {}).get("board_scope"),
    }


def check_pcb(
    target: dict[str, Any],
    project_root: str | Path | None,
    firmware_root: str | Path | None,
    netlist_path: str | Path | None = None,
) -> dict[str, Any]:
    """检查 target 声明的网络与固件元数据；绝不据此放行真实烧录。

    ``netlist_path`` 若是相对路径，按项目根解析；通常由 CLI 调用
    profiles.resolve_netlist_path 后传入。ESP32 bring-up 没有自有板级网表，
    只有 ``required_nets=[]`` 且未显式提供网表时才返回 not_applicable。
    """
    pcb = target.get("pcb") if isinstance(target.get("pcb"), dict) else {}
    required_nets = list(pcb.get("required_nets") or [])
    board_scope = pcb.get("board_scope")
    explicit_netlist = netlist_path not in (None, "")
    raw_default = pcb.get("netlist")

    esp_na_scope = (
        board_scope == "esp32s3_bringup_only"
        and raw_default is None
        and not required_nets
    )
    if esp_na_scope:
        if explicit_netlist:
            collector = _Collector()
            collector.add(
                "FW-PCB-SCOPE-01", "ESP32-S3 不得套用其他板级网表", False,
                "esp32s3_bringup_only 没有 ATL/STM32 板级映射；拒绝使用所给网表",
                code="FW_TARGET_MISMATCH",
            )
            return {
                "status": "fail",
                "pass": False,
                "checks": collector.checks,
                "board": None,
                "swd": {"status": "not_applicable", "pass": None,
                        "package_pin_verified": False},
                "uart": {"status": "not_applicable", "pass": None},
                "package_pin_verified": False,
                "package_pin_status": "unverified",
                "blocking_codes": collector.codes,
                "netlist": None,
                "target_id": target.get("id"),
                "board_scope": board_scope,
            }
        return _not_applicable(target)

    project = profiles.resolve_project_root(project_root) if project_root is not None else None
    fw = Path(firmware_root).resolve(strict=False) if firmware_root is not None else None
    if netlist_path is not None:
        if project is None:
            candidate = Path(netlist_path)
            if not candidate.is_absolute():
                raise common.FwlabError("FW_PATH_UNSAFE", "相对 netlist_path 需要 project_root")
            net_path = candidate.resolve(strict=False)
        else:
            # 与 CLI 相同的项目内 containment；缺失文件留给下面生成结构化 fail。
            net_path = profiles._resolve_project_path(
                project, os.fspath(netlist_path), "netlist", must_exist=False
            )
    else:
        net_path = profiles.resolve_netlist_path(target, project) if project is not None else None
        if net_path is None and raw_default:
            raise common.FwlabError("FW_INPUT_MISSING", "解析默认网表需要 project_root")

    collector = _Collector()
    netlist_doc: dict[str, Any] | None = None
    netlist_hash: str | None = None
    if net_path is None or not net_path.is_file():
        collector.add(
            "FW-PCB-NETLIST-01", "必需网表存在", False,
            f"网表不存在: {_display_path(net_path, project) or raw_default}",
            code="FW_NETLIST_MISSING",
        )
    else:
        try:
            loaded = common.read_json(net_path)
            if not isinstance(loaded, dict) or not isinstance(loaded.get("pads"), list):
                raise common.FwlabError("FW_NETLIST_INVALID", "网表必须包含 pads 数组")
            netlist_doc = loaded
            netlist_hash = common.sha256_file(net_path)
            collector.add(
                "FW-PCB-NETLIST-01", "网表可读取", True,
                f"{len(loaded['pads'])} 个 pads；sha256={netlist_hash[:12]}…",
            )
        except common.FwlabError as exc:
            if exc.code == "FW_PATH_UNSAFE":
                raise
            collector.add(
                "FW-PCB-NETLIST-01", "网表可读取", False,
                f"{exc.code}: {exc.message}", code=exc.code,
            )

    pads: list[dict[str, Any]] = []
    by_ref_pin: dict[tuple[str, str], dict[str, Any]] = {}
    by_ref_net: dict[str, dict[str, dict[str, Any]]] = {}
    if netlist_doc is not None:
        for raw in netlist_doc.get("pads", []):
            if not isinstance(raw, dict):
                continue
            record = _pad_record(raw)
            pads.append(record)
            ref = str(record.get("ref") or "")
            pin = _pin_key(record.get("pin"))
            if ref and pin:
                by_ref_pin[(ref, pin)] = record
            net = record.get("net")
            if ref and isinstance(net, str) and net:
                by_ref_net.setdefault(ref, {})[net] = record

    mcu_ref = str(pcb.get("mcu_ref") or "U1")
    required_refs = list(pcb.get("required_refs") or [mcu_ref])
    missing_refs = [
        ref for ref in required_refs
        if not any(str(pad.get("ref")) == ref for pad in pads)
    ] if netlist_doc is not None else required_refs
    if netlist_doc is not None:
        collector.add(
            "FW-PCB-REFS-01", "必需元件/连接器存在", not missing_refs,
            "存在: " + ", ".join(required_refs) if not missing_refs
            else "缺少 ref: " + ", ".join(missing_refs),
            code="FW_COMPONENT_MISSING",
        )

    if netlist_doc is not None:
        # NC 理由既可能只写在 nc[]，也可能只写在对应 pad.note；两处都有时
        # 必须指向同一个非空说明，避免清单与焊盘注释漂移。
        nc_entries = netlist_doc.get("nc") if isinstance(netlist_doc.get("nc"), list) else []
        nc_by_ref_pin: dict[tuple[str, str], list[Mapping[str, Any]]] = {}
        for entry in nc_entries:
            if not isinstance(entry, dict):
                collector.add(
                    "FW-PCB-NC-01", "NC 记录结构", False,
                    "nc[] 含非对象记录", code="FW_NC_REASON_MISSING",
                )
                continue
            ref = str(entry.get("ref") or "")
            if ref not in required_refs:
                continue
            key = (ref, _pin_key(entry.get("pin")))
            nc_by_ref_pin.setdefault(key, []).append(entry)

        nc_problems: list[str] = []
        checked_nc_keys: set[tuple[str, str]] = set()
        for key, entries in sorted(nc_by_ref_pin.items()):
            ref, pin = key
            checked_nc_keys.add(key)
            pad = by_ref_pin.get(key)
            if pad is None:
                nc_problems.append(f"{ref}.{pin}:nc 记录找不到对应焊盘")
                continue
            if pad.get("net") is not None:
                nc_problems.append(f"{ref}.{pin}:标记 NC 但焊盘有网络 {pad.get('net')!r}")
            reasons = [str(entry.get("reason") or "").strip() for entry in entries]
            reason = next((value for value in reasons if value), "")
            note = str(pad.get("note") or "").strip()
            if not reason and not note:
                nc_problems.append(f"{ref}.{pin}:缺少 NC reason/pad note")
            elif reason and note and reason != note:
                nc_problems.append(f"{ref}.{pin}:nc reason 与 pad note 不一致")

        # required_refs 上的每个 null-net 焊盘也必须有理由；即使它漏写在 nc[]
        # 中，也不能被静默当作“已豁免 NC”。
        for pad in pads:
            ref = str(pad.get("ref") or "")
            if ref not in required_refs or pad.get("net") is not None:
                continue
            key = (ref, _pin_key(pad.get("pin")))
            if key in checked_nc_keys:
                continue
            note = str(pad.get("note") or "").strip()
            if not note:
                nc_problems.append(f"{ref}.{pad.get('pin')}:null-net 焊盘缺少 NC 理由且未列入 nc[]")

        collector.add(
            "FW-PCB-NC-01", "必需元件/连接器 NC 理由", not nc_problems,
            "nc[] 与 required_refs 的 null-net 焊盘均有理由"
            if not nc_problems else "; ".join(nc_problems),
            code="FW_NC_REASON_MISSING" if nc_problems else None,
        )

    u1_net_pins = by_ref_net.get(mcu_ref, {})
    for net in required_nets:
        pad = u1_net_pins.get(net)
        specific = (
            "FW_SWD_MISSING" if net in _SWD_NETS
            else "FW_UART_MISMATCH" if net in _UART_NETS
            else "FW_NETLIST_NET_MISSING"
        )
        collector.add(
            f"FW-PCB-MCU-{net}", f"{mcu_ref} 网络 {net}", pad is not None,
            f"{mcu_ref}.{pad.get('pin')} 连接 {net}" if pad is not None
            else f"{mcu_ref} 缺少网络 {net}",
            code=specific,
        )

    connector_expectations = pcb.get("connectors") if isinstance(pcb.get("connectors"), dict) else {}
    connector_summary: dict[str, Any] = {}
    for ref, pin_map in connector_expectations.items():
        if not isinstance(pin_map, dict):
            continue
        rows: dict[str, Any] = {}
        bad_pins: list[str] = []
        for pin, expected_net in pin_map.items():
            actual = by_ref_pin.get((ref, str(pin)))
            actual_net = actual.get("net") if actual else None
            ok = actual_net == expected_net
            rows[str(pin)] = {
                "expected_net": expected_net,
                "actual_net": actual_net,
                "pass": ok,
            }
            if not ok:
                bad_pins.append(str(pin))
        is_swd = ref == "J8" or set(pin_map.values()) & {"SWDIO", "SWCLK", "NRST"}
        is_uart = ref == "J7" or set(pin_map.values()) & {"VTX_TX", "VTX_RX"}
        code = "FW_SWD_MISSING" if is_swd else "FW_UART_MISMATCH" if is_uart else "FW_CONNECTOR_MISMATCH"
        collector.add(
            f"FW-PCB-CONN-{ref}", f"{ref} 连接器网络", not bad_pins,
            f"{ref} 指定引脚网络一致" if not bad_pins
            else f"{ref} 引脚不一致: " + ", ".join(
                f"{pin}(期望 {pin_map[pin]}, 实际 {rows[pin]['actual_net']})"
                for pin in bad_pins
            ),
            code=code,
        )
        connector_summary[ref] = {"pass": not bad_pins, "pins": rows}

    pinmap_rel = pcb.get("pinmap")
    pinmap_doc: dict[str, Any] | None = None
    pinmap_signals: dict[str, dict[str, Any]] = {}
    if pinmap_rel:
        pinmap_path = common.resolve_inside(fw, pinmap_rel) if fw is not None else None
        if pinmap_path is None or not pinmap_path.is_file():
            collector.add(
                "FW-PCB-PINMAP-01", "pinmap.json 存在", False,
                f"缺少 pinmap: {pinmap_rel}", code="FW_PINMAP_MISSING",
            )
        else:
            try:
                loaded = common.read_json(pinmap_path)
                if not isinstance(loaded, dict) or not isinstance(loaded.get("signals"), list):
                    raise common.FwlabError("FW_PINMAP_INVALID", "pinmap signals 必须是数组")
                pinmap_doc = loaded
                wrong_mcu = loaded.get("mcu") != target["mcu"]["part"]
                collector.add(
                    "FW-PCB-PINMAP-MCU", "pinmap MCU 精确匹配", not wrong_mcu,
                    f"pinmap.mcu={loaded.get('mcu')!r}, target={target['mcu']['part']!r}",
                    code="FW_MCU_MISMATCH" if wrong_mcu else None,
                )
                for signal in loaded["signals"]:
                    if isinstance(signal, dict) and isinstance(signal.get("net"), str):
                        pinmap_signals[signal["net"]] = signal
                drift: list[str] = []
                for net in required_nets:
                    signal = pinmap_signals.get(net)
                    pad = u1_net_pins.get(net)
                    if signal is None:
                        drift.append(f"{net}:pinmap 缺失")
                        continue
                    if pad is not None and _pin_key(signal.get("mcu_pin")) != _pin_key(pad.get("pin")):
                        drift.append(
                            f"{net}:mcu_pin {signal.get('mcu_pin')!r}!={pad.get('pin')!r}"
                        )
                    if (pad is not None and signal.get("pin_name") is not None
                            and pad.get("name") is not None):
                        if signal.get("pin_name") != pad.get("name"):
                            drift.append(
                                f"{net}:pin_name {signal.get('pin_name')!r}!={pad.get('name')!r}"
                            )
                    if (pad is not None and signal.get("etype") is not None
                            and pad.get("etype") is not None):
                        if signal.get("etype") != pad.get("etype"):
                            drift.append(
                                f"{net}:etype {signal.get('etype')!r}!={pad.get('etype')!r}"
                            )
                    if signal.get("net") != net:
                        drift.append(f"{net}:网络名漂移")
                collector.add(
                    "FW-PCB-PINMAP-NETS", "pinmap 与网表网络/原理图脚位一致", not drift,
                    "required_nets 一致" if not drift else "; ".join(drift),
                    code="FW_PINMAP_NET_MISMATCH" if drift else None,
                )
            except common.FwlabError as exc:
                if exc.code == "FW_PATH_UNSAFE":
                    raise
                collector.add(
                    "FW-PCB-PINMAP-01", "pinmap.json 可读取", False,
                    f"{exc.code}: {exc.message}", code=exc.code,
                )

    header_rel = pcb.get("board_pins_header")
    if header_rel:
        header_path = common.resolve_inside(fw, header_rel) if fw is not None else None
        if header_path is None or not header_path.is_file():
            collector.add(
                "FW-PCB-HEADER-01", "board_pins.h 存在", False,
                f"缺少头文件: {header_rel}", code="FW_BOARD_PINS_MISSING",
            )
        else:
            try:
                header_text = header_path.read_text(encoding="utf-8-sig")
            except (OSError, UnicodeDecodeError) as exc:
                collector.add(
                    "FW-PCB-HEADER-01", "board_pins.h 可读取", False,
                    str(exc), code="FW_BOARD_PINS_INVALID",
                )
            else:
                macros = _macro_values(header_text)
                expected_mcu = target["mcu"]["part"]
                mcu_ok = macros.get("FC_MCU_NAME") == expected_mcu
                collector.add(
                    "FW-PCB-HEADER-MCU", "board_pins.h MCU 精确匹配", mcu_ok,
                    f"FC_MCU_NAME={macros.get('FC_MCU_NAME')!r}, target={expected_mcu!r}",
                    code="FW_BOARD_PINS_MISMATCH" if not mcu_ok else None,
                )
                drift = []
                for net in required_nets:
                    macro = f"FC_PIN_{net}_NET"
                    if macros.get(macro) != net:
                        drift.append(f"{macro}={macros.get(macro)!r}")
                        continue
                    # _MCU_PIN 不是本任务强制宏；存在时顺带检测漂移。
                    pin_macro = f"FC_PIN_{net}_MCU_PIN"
                    if pin_macro in macros and net in pinmap_signals:
                        expected_pin = _pin_key(pinmap_signals[net].get("mcu_pin"))
                        if macros[pin_macro] != expected_pin:
                            drift.append(f"{pin_macro} 与 pinmap 不一致")
                collector.add(
                    "FW-PCB-HEADER-NETS", "board_pins.h 网络宏一致", not drift,
                    "required_nets 宏一致" if not drift else "; ".join(drift),
                    code="FW_BOARD_PINS_MISMATCH" if drift else None,
                )

    board = None
    if netlist_doc is not None:
        refs = sorted({str(pad["ref"]) for pad in pads if pad.get("ref")})
        board = {
            "board_mm": netlist_doc.get("board_mm"),
            "pads": pads,
            "components": refs,
            "required_refs": required_refs,
            "name": netlist_doc.get("name"),
        }

    swd_nets = {net: u1_net_pins.get(net) for net in ("SWDIO", "SWCLK", "NRST", "GND", "VDD33")}
    swd_ok = all(pad is not None for pad in swd_nets.values())
    if "J8" in connector_summary:
        swd_ok = swd_ok and connector_summary["J8"]["pass"]
    uart_nets = {net: u1_net_pins.get(net) for net in _UART_NETS}
    uart_ok = all(pad is not None for pad in uart_nets.values())
    if "J7" in connector_summary:
        uart_ok = uart_ok and connector_summary["J7"]["pass"]

    return {
        "status": "pass" if not collector.codes else "fail",
        "pass": not collector.codes,
        "checks": collector.checks,
        "board": board,
        "swd": {
            "pass": swd_ok if netlist_doc is not None else False,
            "mcu_ref": mcu_ref,
            "connector_ref": "J8" if "J8" in connector_summary else None,
            "nets": swd_nets,
            "connectors": {key: value for key, value in connector_summary.items()
                           if key == "J8"},
            "package_pin_verified": False,
        },
        "uart": {
            "pass": uart_ok if netlist_doc is not None else False,
            "mcu_ref": mcu_ref,
            "connector_ref": "J7" if "J7" in connector_summary else None,
            "nets": uart_nets,
            "connectors": {key: value for key, value in connector_summary.items()
                           if key == "J7"},
        },
        "connectors": connector_summary,
        # 网络检查通过不等于数据手册封装脚号、SWD 实际接线或 USART1 复用已核对。
        "package_pin_verified": False,
        "package_pin_status": "unverified",
        "package_pin_blocking_code": "FW_PACKAGE_PIN_UNVERIFIED",
        "blocking_codes": collector.codes,
        "netlist": {
            "path": _display_path(net_path, project),
            "sha256": netlist_hash,
        } if net_path is not None else None,
        "target_id": target.get("id"),
        "board_scope": board_scope,
        "pinmap_mcu": pinmap_doc.get("mcu") if pinmap_doc else None,
    }


def board(
    target: dict[str, Any],
    project_root: str | Path | None,
    firmware_root: str | Path | None,
    netlist_path: str | Path | None = None,
) -> dict[str, Any]:
    """供 CLI/UI 复用的同一份板级检查与真实坐标数据。"""
    return check_pcb(target, project_root, firmware_root, netlist_path)
