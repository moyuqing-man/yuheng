# -*- coding: utf-8 -*-
"""STM32F405 OpenOCD 识别、区域写入、独立校验、复位和 UART 证据。

真实操作前必须通过数据手册封装脚号复核、显式 probe、芯片 ID 与目标电压
检查。测试可注入 runner/identifier/capture，但不得调用真实硬件。
"""

from __future__ import annotations

import os
import re
import shutil
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Sequence

from .. import common, report as report_mod, tasks
from . import base, esp32_tools
from .esptool_real import SerialCapture

PACKAGE_SIGNALS = ("SWDIO", "SWCLK", "NRST", "BOOT0", "USART1_TX", "USART1_RX")
REVIEW_FIELDS = (
    "package_pin", "gpio_port", "gpio_pin", "gpio_af",
    "datasheet_revision", "datasheet_page", "reviewed_by", "reviewed_at", "verified",
)
# DBGMCU_IDCODE.DEV_ID for STM32F405/407; revision bits are deliberately ignored.
STM32F405_DEV_ID = 0x413
MIN_TARGET_VOLTAGE = 2.7
MAX_TARGET_VOLTAGE = 3.65


@dataclass(frozen=True)
class OpenOcdRef:
    path: Path
    path_kind: str
    version: str

    def command_prefix(self) -> list[str]:
        return [str(self.path)]


def pinmap_path(firmware_root: Path, target: Mapping[str, Any]) -> Path:
    rel = str((target.get("flash") or {}).get("datasheet_pinmap") or "datasheet_pinmap.json")
    return common.resolve_inside(firmware_root, rel)


def _as_int(value: Any) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        try:
            return int(value.strip(), 0)
        except ValueError:
            return None
    return None


def _define_int(header: str, name: str) -> int | None:
    match = re.search(rf"^\s*#define\s+{re.escape(name)}\s+([0-9]+)u?\s*$",
                      header, re.MULTILINE)
    return int(match.group(1), 10) if match else None


def _define_string(header: str, name: str) -> str | None:
    match = re.search(rf"^\s*#define\s+{re.escape(name)}\s+'([A-Za-z])'\s*$",
                      header, re.MULTILINE)
    return match.group(1).upper() if match else None


def _reviewed_timestamp(value: Any) -> bool:
    if not isinstance(value, str) or not value.strip():
        return False
    text = value.strip()
    try:
        common.parse_iso_datetime(text)
        return True
    except (ValueError, TypeError):
        pass
    try:
        import datetime as dt
        dt.date.fromisoformat(text[:10])
        return len(text) == 10
    except ValueError:
        return False


def validate_datasheet_pinmap(
    target: Mapping[str, Any], firmware_root: str | os.PathLike[str]
) -> dict[str, Any]:
    """逐项核验封装/AF/数据手册出处/复核人；不信 target.package_pin_verified。"""
    firmware = Path(firmware_root).resolve(strict=True)
    path = pinmap_path(firmware, target)
    if not path.is_file():
        raise common.FwlabError(
            "FW_PACKAGE_PIN_UNVERIFIED",
            "缺少 datasheet_pinmap.json；禁止真实 SWD/烧录",
            details={"path": path.name, "missing": list(PACKAGE_SIGNALS)},
        )
    doc = common.read_json(path)
    problems: list[str] = []
    if not isinstance(doc, dict):
        raise common.FwlabError("FW_PACKAGE_PIN_UNVERIFIED", "datasheet_pinmap 必须是对象")
    if doc.get("target_id") != target["id"] or doc.get("mcu") != target["mcu"]["part"]:
        problems.append("target_id/mcu 与当前 target 不一致")
    if doc.get("package") != "LQFP64":
        problems.append("package 必须为 STM32F405RGT6 LQFP64")
    if doc.get("verified") is not True:
        problems.append("顶层 verified 不是 true")
    signals = doc.get("signals")
    if not isinstance(signals, dict):
        problems.append("signals 必须是对象")
        signals = {}
    rows: dict[str, Any] = {}
    for name in PACKAGE_SIGNALS:
        row = signals.get(name)
        prefix = f"signals.{name}"
        if not isinstance(row, dict):
            problems.append(f"{prefix}: missing")
            continue
        missing: list[str] = []
        for field in REVIEW_FIELDS:
            if field not in row:
                missing.append(field)
        if missing:
            problems.append(f"{prefix}: 缺字段 {','.join(missing)}")
        package_pin = row.get("package_pin")
        if not isinstance(package_pin, (str, int)) or isinstance(package_pin, bool) or str(package_pin).strip() == "":
            problems.append(f"{prefix}.package_pin 未核对")
        if name not in ("NRST", "BOOT0") and row.get("gpio_af") in (None, ""):
            problems.append(f"{prefix}.gpio_af 未核对")
        if name not in ("NRST", "BOOT0"):
            if row.get("gpio_port") in (None, "") or row.get("gpio_pin") in (None, ""):
                problems.append(f"{prefix}.gpio_port/gpio_pin 未核对")
        for field in ("datasheet_revision", "datasheet_page", "reviewed_by"):
            if not isinstance(row.get(field), (str, int)) or str(row.get(field)).strip() == "":
                problems.append(f"{prefix}.{field} 为空")
        if not _reviewed_timestamp(row.get("reviewed_at")):
            problems.append(f"{prefix}.reviewed_at 必须为 YYYY-MM-DD 或带时区 ISO 时间")
        if row.get("verified") is not True:
            problems.append(f"{prefix}.verified 不是 true")
        rows[name] = {
            "package_pin": package_pin,
            "gpio_af": row.get("gpio_af"),
            "verified": row.get("verified") is True,
        }
    board_header = firmware / "target/stm32f405/board.h"
    if board_header.is_file():
        text = board_header.read_text(encoding="utf-8", errors="replace")
        expected = {
            "USART1_TX": (
                _define_string(text, "BOARD_USART1_TX_GPIO_PORT"),
                _define_int(text, "BOARD_USART1_TX_PIN"),
                _define_int(text, "BOARD_USART1_GPIO_AF"),
            ),
            "USART1_RX": (
                _define_string(text, "BOARD_USART1_RX_GPIO_PORT"),
                _define_int(text, "BOARD_USART1_RX_PIN"),
                _define_int(text, "BOARD_USART1_GPIO_AF"),
            ),
        }
        for signal, (port, pin, af) in expected.items():
            row = signals.get(signal) if isinstance(signals, dict) else None
            if not isinstance(row, dict):
                continue
            actual_port = str(row.get("gpio_port") or "").upper().removeprefix("GPIO")
            actual_pin = _as_int(row.get("gpio_pin"))
            actual_af = _as_int(str(row.get("gpio_af") or "").upper().removeprefix("AF"))
            if (port is None or pin is None or af is None
                    or actual_port != str(port).upper()
                    or actual_pin != pin or actual_af != af):
                problems.append(
                    f"signals.{signal}: datasheet GPIO {actual_port or '?'}"
                    f"{actual_pin if actual_pin is not None else '?'}/AF{actual_af if actual_af is not None else '?'}"
                    f" 与编译期 board.h {port}{pin}/AF{af} 不一致"
                )
    if problems:
        raise common.FwlabError(
            "FW_PACKAGE_PIN_UNVERIFIED",
            "LQFP64/SWD/USART1 封装、数据手册复核或固件引脚一致性未通过，禁止真实烧录",
            details={"path": path.relative_to(firmware).as_posix(), "problems": problems[:24]},
        )
    return {
        "path": path.relative_to(firmware).as_posix(),
        "sha256": common.sha256_file(path),
        "verified": True,
        "signals": rows,
    }


def _openocd_candidates() -> list[tuple[Path, str]]:
    exe = "openocd.exe" if os.name == "nt" else "openocd"
    configured = os.environ.get("YUHENG_OPENOCD_PATH")
    if configured:
        raw = Path(configured).expanduser()
        candidate = raw / exe if raw.is_dir() else raw
        if not candidate.is_file():
            raise common.FwlabError(
                "FW_TOOL_MISSING", "YUHENG_OPENOCD_PATH 未指向已安装的 openocd 可执行文件/目录"
            )
        return [(candidate, "configured")]
    found = shutil.which("openocd") or shutil.which(exe)
    rows: list[tuple[Path, str]] = [(Path(found), "PATH")] if found else []
    home = Path.home()
    program_files = Path(os.environ.get("ProgramFiles", "C:/Program Files"))
    bases = [
        program_files / "OpenOCD" / "bin",
        program_files / "xPack OpenOCD" / "bin",
        home / "scoop/apps/openocd/current/bin",
        home / ".local/xPacks",
        Path("C:/OpenOCD/bin"),
    ]
    for base in bases:
        if not base.is_dir():
            continue
        if (base / exe).is_file():
            rows.append((base / exe, "configured"))
        for pattern in (f"openocd*/**/{exe}", f"xpack-openocd*/**/{exe}", f"**/bin/{exe}"):
            try:
                for path in sorted(base.glob(pattern)):
                    if path.is_file():
                        rows.append((path, "configured"))
            except OSError:
                continue
    unique: dict[str, tuple[Path, str]] = {}
    for path, kind in rows:
        try:
            unique.setdefault(str(path.resolve(strict=True)), (path.resolve(strict=True), kind))
        except OSError:
            continue
    return list(unique.values())


def find_openocd(*, verify_version: bool = True) -> OpenOcdRef:
    candidates = _openocd_candidates()
    if not candidates:
        raise common.FwlabError(
            "FW_TOOL_MISSING",
            "未找到 OpenOCD；请由用户安装并加入 PATH 或配置 YUHENG_OPENOCD_PATH；不会自动下载",
        )
    errors: list[str] = []
    for path, kind in candidates:
        if not verify_version:
            return OpenOcdRef(path, kind, "unknown")
        try:
            completed = common.run_argv([str(path), "--version"], timeout=8)
        except common.FwlabError as exc:
            errors.append(exc.message)
            continue
        text = "\n".join(part for part in (completed.stdout, completed.stderr) if part).strip()
        first = text.splitlines()[0].strip() if text else ""
        if completed.returncode == 0 and first:
            return OpenOcdRef(path, kind, first[:300])
        errors.append(first or f"exit={completed.returncode}")
    raise common.FwlabError(
        "FW_TOOL_UNSUPPORTED", "OpenOCD 候选无法执行 --version", details={"errors": errors[:4]}
    )


def validate_probe(target: Mapping[str, Any], probe: str | None) -> str:
    if not isinstance(probe, str) or not probe.strip():
        raise common.FwlabError(
            "FW_PROBE_NOT_FOUND",
            "STM32 SWD identify/flash 必须显式指定 --probe stlink；不会自动选择探针",
            exit_code=3,
        )
    value = probe.strip().lower()
    expected = str((target.get("flash") or {}).get("interface") or "stlink").lower()
    aliases = {expected, expected.replace("-", ""), "st-link", "stlink"}
    if value not in aliases:
        raise common.FwlabError(
            "FW_PROBE_UNSUPPORTED", f"probe={probe!r} 与 target 固定接口 {expected!r} 不匹配"
        )
    return expected


def _controller_argv(target: Mapping[str, Any], commands: Sequence[str]) -> list[str]:
    flash = target["flash"]
    argv = [
        "openocd",
        "-f", f"interface/{flash.get('interface', 'stlink')}.cfg",
        "-f", f"target/{flash.get('target_config', 'stm32f4x')}.cfg",
    ]
    for command in commands:
        argv.extend(["-c", command])
    return argv


def _run_openocd(
    ref: OpenOcdRef,
    target: Mapping[str, Any],
    commands: Sequence[str],
    task_dir: Path,
    watcher: base.RunWatcher,
    *,
    cwd: Path,
) -> tuple[base.ProcessResult, str, list[str]]:
    public = _controller_argv(target, commands)
    argv = ref.command_prefix() + public[1:]
    result = base.run_managed_process(argv, task_dir, watcher, cwd=str(cwd))
    text_parts = []
    for path in (result.stdout_path, result.stderr_path):
        try:
            text_parts.append(path.read_text(encoding="utf-8", errors="replace"))
        except OSError:
            pass
    return result, "\n".join(text_parts), public


def _parse_voltage(text: str) -> float | None:
    patterns = (
        r"target\s+voltage\s*[:=]\s*([0-9]+(?:\.[0-9]+)?)\s*v?",
        r"vtref\s*[:=]\s*([0-9]+(?:\.[0-9]+)?)\s*v?",
        r"vtarget\s*[:=]\s*([0-9]+(?:\.[0-9]+)?)\s*v?",
    )
    for pattern in patterns:
        match = re.search(pattern, text, re.IGNORECASE)
        if match:
            return float(match.group(1))
    return None


def _parse_dev_id(text: str) -> int | None:
    patterns = (
        r"dbgmcu_idcode\s*[:=]?\s*(0x[0-9a-fA-F]+)",
        r"(?:tap|dp|target)?\s*idcode\s*[:=]\s*(0x[0-9a-fA-F]+)",
    )
    for pattern in patterns:
        for match in re.finditer(pattern, text, re.IGNORECASE):
            value = int(match.group(1), 16)
            if value & 0xFFF == STM32F405_DEV_ID:
                return value & 0xFFF
    # Some OpenOCD versions print the memory word without a label near the
    # mdw address. Only accept a full word whose DEV_ID bits are 0x413.
    # mdw prints: 0xE0042000: 10006413
    for line in text.splitlines():
        match = re.search(
            r"0xE0042000\s*:\s*([0-9a-fA-F]{8})(?:\s|$)", line, re.IGNORECASE
        )
        if match:
            value = int(match.group(1), 16)
            if value & 0xFFF == STM32F405_DEV_ID:
                return value & 0xFFF
    return None


def identify(
    *,
    target: dict[str, Any],
    project_root: Path,
    firmware_root: Path,
    port: str | None = None,
    probe: str | None = None,
    openocd_ref: OpenOcdRef | None = None,
    runner: Any = None,
    voltage: float | None = None,
) -> dict[str, Any]:
    """显式 probe + 封装复核 + halt/flash probe + IDCODE/Vtarget。"""
    del project_root, port
    pinmap = validate_datasheet_pinmap(target, firmware_root)
    interface = validate_probe(target, probe)
    ref = openocd_ref or find_openocd()
    commands = ["init", "halt", "flash probe 0", "mdw 0xE0042000", "shutdown"]
    public = _controller_argv(target, commands)
    if runner is not None:
        completed = runner(public)
        exit_code = int(getattr(completed, "returncode", 0))
        text = "\n".join(str(getattr(completed, name, "") or "") for name in ("stdout", "stderr"))
    else:
        completed = common.run_argv(ref.command_prefix() + public[1:], timeout=45)
        exit_code = completed.returncode
        text = "\n".join(part for part in (completed.stdout, completed.stderr) if part)
    if exit_code != 0:
        raise common.FwlabError("FW_CHIP_ID_FAILED", text.strip()[-900:] or f"OpenOCD exit={exit_code}")
    actual_voltage = voltage if voltage is not None else _parse_voltage(text)
    if actual_voltage is None:
        raise common.FwlabError(
            "FW_VOLTAGE_CHECK_FAILED",
            "OpenOCD 输出缺少 Target/VTref 电压；不能凭成功退出码宣称供电正常",
        )
    if not MIN_TARGET_VOLTAGE <= actual_voltage <= MAX_TARGET_VOLTAGE:
        raise common.FwlabError(
            "FW_VOLTAGE_CHECK_FAILED",
            f"目标电压 {actual_voltage:.3f} V 超出允许范围 {MIN_TARGET_VOLTAGE}..{MAX_TARGET_VOLTAGE} V",
            details={"voltage_v": actual_voltage},
        )
    dev_id = _parse_dev_id(text)
    if dev_id != STM32F405_DEV_ID:
        raise common.FwlabError(
            "FW_CHIP_MISMATCH",
            f"未读到 STM32F405 DBGMCU DEV_ID=0x{STM32F405_DEV_ID:03x}；禁止写入",
            details={"detected_dev_id": dev_id, "raw_output_tail": text[-1200:]},
        )
    return {
        "target_id": target["id"],
        "mcu": target["mcu"]["part"],
        "port": None,
        "probe": interface,
        "chip": target["mcu"]["part"],
        "chip_id": f"0x{dev_id:03x}",
        "dev_id": f"0x{dev_id:03x}",
        "voltage_v": actual_voltage,
        "voltage_checked": True,
        "package_pinmap": pinmap,
        "tool": {"name": "openocd", "version": ref.version, "path_kind": ref.path_kind},
        "command_argv": public,
        "identification_performed": True,
        "write_performed": False,
        "erase_performed": False,
        "reset_performed": False,
        "raw_output_tail": text[-4000:],
    }


def _elf_output(target: Mapping[str, Any], manifest: Mapping[str, Any]) -> dict[str, Any]:
    row = next(
        (item for item in manifest.get("images", [])
         if isinstance(item, dict) and item.get("role") == target["images"]["required_role"]),
        None,
    )
    if row is None:
        raise common.FwlabError("FW_IMAGE_INVALID", "manifest 缺少 STM32 ELF bringup 镜像")
    if row.get("format") != "elf":
        raise common.FwlabError("FW_IMAGE_INVALID", "STM32 OpenOCD 需要 ELF output")
    return row


def execute_flash(
    *,
    task_dir: str | Path,
    target: dict[str, Any],
    manifest_info: Mapping[str, Any],
    firmware_root: str | Path,
    port: str | None,
    probe: str | None,
    erase_all: bool,
    watcher: base.RunWatcher,
    openocd_ref: OpenOcdRef | None = None,
    identifier: Any = None,
    capture_factory: Any = None,
    reset_wait_s: float = 4.0,
) -> dict[str, Any]:
    """调用前必须已消费一次性 ticket；函数内再次验证封装/工具/芯片。"""
    directory = Path(task_dir).resolve(strict=True)
    firmware = Path(firmware_root).resolve(strict=True)
    manifest = dict(manifest_info.get("manifest_doc") or manifest_info.get("manifest") or {})
    if not manifest:
        raise common.FwlabError("FW_IMAGE_INVALID", "flash 缺少已验证 manifest")
    pinmap = validate_datasheet_pinmap(target, firmware)
    interface = validate_probe(target, probe)
    selected_port = esp32_tools.validate_port(port)
    if erase_all:
        raise common.FwlabError(
            "FW_TOOL_UNSUPPORTED", "首版 OpenOCD 后端未实现 erase_all；不会执行全片擦除"
        )
    ref = openocd_ref or find_openocd()
    image = _elf_output(target, manifest)
    elf_rel = str(image["path"]).replace("\\", "/")
    serial_config = target.get("serial") if isinstance(target.get("serial"), dict) else {}
    expected_boot = list(
        target.get("flash", {}).get("boot_success_markers")
        or target["simulation"]["success_markers"]
    )
    checks: list[dict[str, Any]] = []
    commands: list[dict[str, Any]] = []
    real_flash: dict[str, Any] = {
        "write_pass": False, "verify_pass": False, "reset_pass": False,
        "chip_id": None, "voltage_v": None, "erase_scope": "written_regions_only",
        "erase_performed": False, "backup_path": None,
        "package_pinmap_sha256": pinmap["sha256"],
        "regions": [{"role": image["role"], "offset": image["flash_offset"], "path": elf_rel}],
    }
    hardware_doc = {"present": False, "port": selected_port, "probe": interface, "chip_id": None}
    boot_doc: dict[str, Any] = {
        "pass": False,
        "reason": "尚未执行 reset/UART 启动标记检查",
        "expected_markers": expected_boot,
        "markers": [],
        "missing": list(expected_boot),
    }
    logs: list[dict[str, Any]] = []
    executed = False
    error: dict[str, Any] | None = None
    capture: Any = None
    uart_path = directory / "logs" / "uart.log"

    def add_check(check_id: str, name: str, passed: bool, detail: str) -> None:
        checks.append({"id": check_id, "name": name, "pass": bool(passed), "detail": detail})

    def record_logs() -> None:
        logs.clear()
        for name in ("runner.stdout.log", "runner.stderr.log", "uart.log"):
            path = directory / "logs" / name
            if path.is_file() and (name != "uart.log" or path.stat().st_size > 0):
                logs.append({
                    "name": "uart" if name == "uart.log" else name.replace(".log", ""),
                    "path": f"logs/{name}",
                    "sha256": common.sha256_file(path),
                    "size_bytes": path.stat().st_size,
                })

    def finish() -> dict[str, Any]:
        nonlocal error
        record_logs()
        write_ok = real_flash["write_pass"]
        verify_ok = real_flash["verify_pass"]
        boot_ok = bool(boot_doc.get("pass"))
        if write_ok and verify_ok and real_flash["reset_pass"] and error is None:
            verdict = "pass"
        else:
            verdict = "fail"
        evidence = (
            report_mod.EVIDENCE_HARDWARE_BOOT if boot_ok and write_ok and verify_ok
            else report_mod.EVIDENCE_REAL_FLASH if write_ok and verify_ok
            else report_mod.EVIDENCE_NONE
        )
        tasks.set_stage(
            directory, state="collecting", stage="collect", progress=100,
            note="独立保存 OpenOCD write/verify/reset 与 UART 证据",
        )
        return report_mod.build_report(
            target, task_id=directory.name, mode="flash", verdict=verdict,
            executed=executed, manifest=manifest,
            manifest_sha256=manifest_info.get("manifest_sha256"),
            image_set_sha256=manifest_info.get("image_set_sha256"),
            tool={"name": "openocd", "version": ref.version, "path_kind": ref.path_kind,
                  "command_argv": commands[-1]["argv"] if commands else [], "timeout_s": None},
            logs=logs, checks=checks, error=error, hardware=hardware_doc,
            evidence_level=evidence, scope_simulated=[],
            extra={"g7_eligible": False, "real_flash": real_flash,
                   "hardware_boot": boot_doc, "flash_commands": commands,
                   "physical_actions": True},
        )

    try:
        watcher.check_stage()
        tasks.set_stage(directory, state="running", stage="starting", progress=30,
                        note="核验封装脚号、probe、电压和 STM32F405 ID")
        if identifier is not None:
            identified = identifier(probe=interface, port=None)
        else:
            identified = identify(
                target=target, project_root=firmware.parent.parent,
                firmware_root=firmware, probe=interface, openocd_ref=ref,
            )
        real_flash["chip_id"] = identified.get("chip_id")
        real_flash["voltage_v"] = identified.get("voltage_v")
        hardware_doc.update({
            "present": True, "chip_id": identified.get("chip_id"),
            "voltage_v": identified.get("voltage_v"),
        })
        add_check("FW-CHIP-01", "STM32F405 ID/电压/封装复核", True,
                  f"DEV_ID={identified.get('chip_id')}, Vtarget={identified.get('voltage_v')} V")
        executed = True

        stages: list[tuple[str, list[str], str]] = [
            ("write", ["init", "halt", "flash probe 0", f'program "{elf_rel}"', "shutdown"],
             "FW_WRITE_FAILED"),
            ("verify", ["init", "halt", "flash probe 0", f'verify_image "{elf_rel}"', "shutdown"],
             "FW_VERIFY_FAILED"),
            ("reset", ["init", "reset run", "shutdown"], "FW_RESET_FAILED"),
        ]
        for stage, oc_commands, failure_code in stages:
            watcher.check_stage()
            if stage == "write":
                tasks.set_stage(directory, state="running", stage="write", progress=40,
                                note="OpenOCD 仅写入 manifest 声明的 ELF 区域")
            elif stage == "verify":
                tasks.set_stage(directory, state="verifying", stage="verify", progress=90,
                                note="独立 verify_image；退出码 0 且必须有 verified 正文")
            else:
                tasks.set_stage(directory, state="verifying", stage="verify", progress=90,
                                note="独立 reset run")
            result, text, public = _run_openocd(
                ref, target, oc_commands, directory, watcher, cwd=firmware
            )
            commands.append({"stage": stage, "argv": esp32_tools.public_argv(result.argv, task_dir=directory),
                             "exit_code": result.exit_code})
            lower = text.lower()
            if stage == "write":
                passed = result.exit_code == 0 and "error" not in lower
                real_flash["write_pass"] = passed
                add_check("FW-WRITE-01", "ELF 区域写入", passed, f"program exit={result.exit_code}")
                if not passed:
                    error = common.FwlabError(failure_code, text.strip()[-900:] or "OpenOCD program 失败").as_dict()
                    return finish()
            elif stage == "verify":
                mismatch = any(marker in lower for marker in (
                    "mismatch", "verification failed", "verify failed", "not verified",
                    "verification error", "error: verification",
                ))
                explicit_verify = (
                    not mismatch
                    and bool(re.search(r"\*\*\s*verified\s+ok\s*\*\*|verified ok|verification (?:successful|ok)", lower))
                )
                passed = result.exit_code == 0 and explicit_verify and not mismatch
                real_flash["verify_pass"] = passed
                add_check("FW-VERIFY-01", "独立读回校验", passed,
                          "verify_image 输出 verified" if explicit_verify and not mismatch
                          else f"exit={result.exit_code}，但缺少明确 verified 成功正文")
                if not passed:
                    error = common.FwlabError(
                        "FW_VERIFY_FAILED",
                        "OpenOCD verify_image 未形成明确成功证据；不得仅凭进程退出码判定校验通过",
                        details={"exit_code": result.exit_code, "explicit_verified": explicit_verify},
                    ).as_dict()
                    return finish()
            else:
                real_flash["reset_pass"] = result.exit_code == 0
                add_check("FW-RESET-01", "独立 reset run", real_flash["reset_pass"],
                          f"reset exit={result.exit_code}")
                if not real_flash["reset_pass"]:
                    error = common.FwlabError("FW_RESET_FAILED", text.strip()[-900:] or "reset 失败").as_dict()
                    return finish()

        tasks.set_stage(directory, state="verifying", stage="verify", progress=90,
                        note="通过独立 USART1 串口捕获实物启动日志")
        factory = capture_factory or SerialCapture
        capture = factory(selected_port, serial_config, uart_path)
        if not capture.open():
            boot_doc["reason"] = f"{capture.error_code}: {capture.error_message}"
            error = common.FwlabError(
                capture.error_code or "FW_SERIAL_OPEN_FAILED",
                f"reset 完成但 UART 捕获失败: {capture.error_message}",
            ).as_dict()
            return finish()
        uart_text = capture.drain(reset_wait_s)
        capture.close()
        found = [marker for marker in expected_boot if marker in uart_text]
        missing = [marker for marker in expected_boot if marker not in found]
        boot_doc.update({
            "pass": bool(uart_text.strip()) and not missing,
            "markers": found,
            "missing": missing,
            "uart_nonempty": bool(uart_text.strip()),
            "reason": "全部启动/自测标记已出现" if not missing and uart_text.strip()
                      else ("UART 为空" if not uart_text.strip() else "缺少: " + ", ".join(missing)),
            "capture_window_s": reset_wait_s,
        })
        add_check("FW-BOOT-01", "实物 USART1 启动/自测标记", boot_doc["pass"], boot_doc["reason"])
        if not boot_doc["pass"]:
            code = "FW_BOOT_MARKER_MISSING" if uart_text.strip() else "FW_SIM_NO_UART"
            error = common.FwlabError(
                code, f"实物启动未通过日志验收: {boot_doc['reason']}",
                details={"missing": missing},
            ).as_dict()
        return finish()
    except common.FwlabError as exc:
        if error is None:
            error = exc.as_dict()
        add_check("FW-FLASH-ABORT", "OpenOCD 阶段中止", False, f"{exc.code}: {exc.message}")
        if not executed and not checks[:-1]:
            verdict = "blocked" if exc.exit_code == 3 else "fail"
            record_logs()
            return report_mod.build_report(
                target, task_id=directory.name, mode="flash", verdict=verdict,
                executed=False, manifest=manifest,
                manifest_sha256=manifest_info.get("manifest_sha256"),
                image_set_sha256=manifest_info.get("image_set_sha256"),
                tool={"name": "openocd", "version": ref.version if ref else None,
                      "path_kind": ref.path_kind if ref else "not_found",
                      "command_argv": [], "timeout_s": None},
                logs=logs, checks=checks, error=error, hardware=hardware_doc,
                evidence_level=report_mod.EVIDENCE_NONE, scope_simulated=[],
                extra={"g7_eligible": False, "real_flash": real_flash,
                       "hardware_boot": boot_doc, "physical_actions": False},
            )
        return finish()
    finally:
        if capture is not None:
            try:
                capture.close()
            except Exception:
                pass
