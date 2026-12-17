# -*- coding: utf-8 -*-
"""只读硬件枚举：不打开串口、不复位、不连接或识别目标芯片。"""

from __future__ import annotations

import importlib.util
import json
import re
import sys
from typing import Any

from . import common

_VID_PID_RE = re.compile(r"VID_([0-9A-Fa-f]{4})&PID_([0-9A-Fa-f]{4})", re.IGNORECASE)
_COM_RE = re.compile(r"\((COM\d+)\)", re.IGNORECASE)
_KNOWN_PROBES = {
    ("0483", "3744"): "stlink",
    ("0483", "3748"): "stlink",
    ("0483", "374B"): "stlink",
    ("0483", "374E"): "stlink",
    ("0483", "374F"): "stlink",
    ("0483", "3752"): "stlink",
    ("1366", "0101"): "jlink",
    ("1366", "0102"): "jlink",
    ("1366", "0105"): "jlink",
    ("1366", "0107"): "jlink",
    ("1366", "0108"): "jlink",
    ("1366", "1015"): "jlink",
    ("303A", "1001"): "esp_usb",
    ("303A", "1002"): "esp_usb",
    ("303A", "4001"): "esp_usb",
}


def _hex_id(value: Any) -> str | None:
    if value is None or value == "":
        return None
    if isinstance(value, int) and not isinstance(value, bool):
        return f"{value & 0xFFFF:04X}"
    text = str(value).strip()
    if text.lower().startswith("0x"):
        text = text[2:]
    if not re.fullmatch(r"[0-9A-Fa-f]{1,4}", text):
        return None
    return text.upper().zfill(4)


def _candidate(
    *,
    kind: str,
    port: str | None,
    description: str | None,
    vid: Any = None,
    pid: Any = None,
    probe: str | None = None,
) -> dict[str, Any]:
    vid_hex = _hex_id(vid)
    pid_hex = _hex_id(pid)
    if probe is None and "ST-LINK" in str(description or "").upper():
        probe = "stlink"
    if probe is None and vid_hex and pid_hex:
        probe = _KNOWN_PROBES.get((vid_hex, pid_hex))
    return {
        "kind": kind,
        "port": port,
        "description": description or "unknown",
        "vid": vid_hex,
        "pid": pid_hex,
        "probe": probe,
        # 有序列号/VID/PID 只提高枚举置信度，不代表芯片或目标板已识别。
        "confidence": "vid_pid" if vid_hex and pid_hex else "guess",
    }


def _list_pyserial_ports() -> list[dict[str, Any]]:
    from serial.tools import list_ports  # type: ignore

    rows: list[dict[str, Any]] = []
    for info in list_ports.comports():
        rows.append(_candidate(
            kind="serial",
            port=getattr(info, "device", None),
            description=getattr(info, "description", None),
            vid=getattr(info, "vid", None),
            pid=getattr(info, "pid", None),
            probe=None,
        ))
    return rows


def _list_winreg_ports() -> list[dict[str, Any]]:
    if not sys.platform.startswith("win"):
        return []
    import winreg  # 仅 Windows 存在；延迟导入便于非 Windows 测试。

    rows: list[dict[str, Any]] = []
    try:
        key = winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"HARDWARE\DEVICEMAP\SERIALCOMM")
    except OSError:
        return []
    try:
        index = 0
        while True:
            try:
                _name, value, _value_type = winreg.EnumValue(key, index)
            except OSError:
                break
            if isinstance(value, str) and re.fullmatch(r"COM\d+", value, re.IGNORECASE):
                rows.append(_candidate(
                    kind="serial", port=value.upper(), description="unknown"
                ))
            index += 1
    finally:
        try:
            winreg.CloseKey(key)
        except OSError:
            pass
    return rows


def _pnp_rows() -> list[dict[str, Any]]:
    """固定只读 PowerShell 查询；命令中没有任何调用方输入。"""
    if not sys.platform.startswith("win"):
        return []
    script = (
        "Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | "
        "Where-Object { $_.FriendlyName -match 'ST-Link|STM32|J-Link|Espressif|ESP32' "
        "-or $_.InstanceId -match 'VID_0483|VID_1366|VID_303A' } | "
        "Select-Object FriendlyName,InstanceId,Status,Class | "
        "ConvertTo-Json -Compress"
    )
    completed = common.run_argv(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
        timeout=10,
    )
    if completed.returncode != 0:
        raise RuntimeError(f"Get-PnpDevice exit {completed.returncode}")
    text = (completed.stdout or "").strip()
    if not text:
        return []
    try:
        payload = json.loads(text)
    except json.JSONDecodeError:
        start = min([pos for pos in (text.find("["), text.find("{")) if pos >= 0], default=-1)
        if start < 0:
            return []
        payload, _end = json.JSONDecoder().raw_decode(text[start:])
    if isinstance(payload, dict):
        payload = [payload]
    if not isinstance(payload, list):
        return []

    rows: list[dict[str, Any]] = []
    for item in payload:
        if not isinstance(item, dict):
            continue
        name = str(item.get("FriendlyName") or item.get("friendlyName") or "unknown")
        instance_id = str(item.get("InstanceId") or item.get("instanceId") or "")
        match = _VID_PID_RE.search(instance_id)
        vid, pid = (match.group(1), match.group(2)) if match else (None, None)
        name_upper = name.upper()
        known_probe = _KNOWN_PROBES.get(((vid or "").upper(), (pid or "").upper()))
        probe = None
        if "ST-LINK" in name_upper or known_probe == "stlink":
            probe = "stlink"
        elif "J-LINK" in name_upper or known_probe == "jlink":
            probe = "jlink"
        elif "ESP32" in name_upper or "ESPRESSIF" in name_upper or known_probe == "esp_usb":
            probe = "esp_usb"
        if probe is None and not match:
            continue
        com = _COM_RE.search(name)
        port = com.group(1).upper() if com else None
        kind = "serial" if port else ("probe" if probe in ("stlink", "jlink") else "usb")
        rows.append(_candidate(
            kind=kind, port=port, description=name, vid=vid, pid=pid, probe=probe
        ))
    return rows


def _dedupe(candidates: list[dict[str, Any]]) -> list[dict[str, Any]]:
    unique: dict[tuple[Any, ...], dict[str, Any]] = {}
    for row in candidates:
        key = (
            row.get("kind"), row.get("port"), row.get("description"),
            row.get("vid"), row.get("pid"), row.get("probe"),
        )
        if key not in unique:
            unique[key] = row
            continue
        # 同一 COM 口由 PnP 补充 VID/PID/probe 时，保留信息更多的一条。
        old = unique[key]
        for field in ("vid", "pid", "probe"):
            if old.get(field) is None and row.get(field) is not None:
                old[field] = row[field]
    # 同一端口的 serial 记录优先保留 VID/PID 更完整者；不猜测合并不同设备。
    by_port: dict[str, dict[str, Any]] = {}
    result: list[dict[str, Any]] = []
    for row in unique.values():
        port = row.get("port")
        if port:
            previous = by_port.get(port)
            if previous is not None:
                for field in ("vid", "pid", "probe", "description"):
                    if previous.get(field) in (None, "unknown") and row.get(field) not in (None, "unknown"):
                        previous[field] = row[field]
                previous["confidence"] = (
                    "vid_pid" if previous.get("vid") and previous.get("pid") else "guess"
                )
                continue
            by_port[port] = row
        result.append(row)
    return sorted(result, key=lambda row: (str(row.get("port") or ""), row["kind"], row["description"]))


def scan_hardware() -> dict[str, Any]:
    """枚举候选硬件；任何可选后端失败都只产生 warnings，不抛出异常。"""
    warnings: list[str] = []
    candidates: list[dict[str, Any]] = []
    tools: dict[str, Any] = {"pyserial": False, "winreg": False, "pnp": "skipped"}

    if importlib.util.find_spec("serial") is not None:
        tools["pyserial"] = True
        try:
            candidates.extend(_list_pyserial_ports())
        except Exception as exc:  # 第三方枚举异常不应让 scan 失败
            warnings.append(f"pyserial 枚举失败: {type(exc).__name__}: {exc}")
    elif sys.platform.startswith("win"):
        try:
            registry_rows = _list_winreg_ports()
            candidates.extend(registry_rows)
            tools["winreg"] = True
        except Exception as exc:
            warnings.append(f"winreg SERIALCOMM 枚举失败: {type(exc).__name__}: {exc}")

    if sys.platform.startswith("win"):
        try:
            candidates.extend(_pnp_rows())
            tools["pnp"] = "ok"
        except Exception as exc:
            tools["pnp"] = "unavailable"
            message = getattr(exc, "message", None) or str(exc)
            warnings.append(f"PnP 只读查询不可用: {message}")

    return {
        "scanned_at": common.utc_now_iso(),
        "candidates": _dedupe(candidates),
        "tools": tools,
        "warnings": warnings,
        "identification_performed": False,
        "port_opened": False,
        "note": "仅枚举；VID/PID 和描述不能替代目标芯片识别，不会自动连接或烧录。",
    }
