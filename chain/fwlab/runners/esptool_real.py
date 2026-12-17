# -*- coding: utf-8 -*-
"""ESP32-S3 一次性审批后的只读识别、区域写入、校验、复位与 UART 证据。

本模块不会扫描并自动选择第一个端口，不会执行全片擦除，也不会把写入成功
解释为启动成功。所有 esptool 命令均为 argv 数组且 shell=False。
"""

from __future__ import annotations

import re
import time
from pathlib import Path
from typing import Any, Mapping, Sequence

from .. import common, report as report_mod, tasks
from . import base, esp32_tools

MAC_RE = re.compile(r"MAC:\s*([0-9a-fA-F:]{17})", re.IGNORECASE)
CHIP_RE = re.compile(r"Chip is\s+([^\r\n]+)", re.IGNORECASE)
CHIP_ID_RE = re.compile(r"Chip ID:\s*(0x[0-9a-fA-F]+|\d+)", re.IGNORECASE)
FLASH_ID_RE = re.compile(
    r"(?:Manufacturer:\s*([0-9a-fA-F]+).*?Device:\s*([0-9a-fA-F]+)|"
    r"Flash ID:\s*([0-9a-fA-Fx]+))",
    re.IGNORECASE | re.DOTALL,
)
FLASH_SIZE_RE = re.compile(
    r"(?:Detected flash size|Flash size):\s*([0-9]+\s*(?:KB|MB))", re.IGNORECASE
)
SERIAL_BUSY_MARKERS = (
    "permissionerror(13)", "could not open port", "could not open com",
    "port is busy", "access is denied", "resource busy",
    "device or resource busy", "errno 16", "errno 5",
)


class SerialCapture:
    """可选 pyserial 启动日志捕获；打开失败与写入失败严格区分。"""

    def __init__(self, port: str, serial_config: Mapping[str, Any], path: Path) -> None:
        self.port = port
        self.config = dict(serial_config)
        self.path = path
        self.handle: Any = None
        self.error_code: str | None = None
        self.error_message: str | None = None

    def open(self) -> bool:
        try:
            import serial  # type: ignore
        except ImportError:
            self.error_code = "FW_SERIAL_OPEN_FAILED"
            self.error_message = "pyserial 不可用，无法捕获硬件启动 UART；不影响 write/verify 结论"
            return False
        parity = str(self.config.get("parity") or "N").upper()
        try:
            self.handle = serial.Serial(
                port=self.port,
                baudrate=int(self.config.get("baud") or 115200),
                bytesize=int(self.config.get("data_bits") or 8),
                parity=parity,
                stopbits=float(self.config.get("stop_bits") or 1),
                timeout=0.2,
                write_timeout=1.0,
            )
            common.ensure_dir(self.path.parent)
            self.path.write_bytes(b"")
            return True
        except Exception as exc:
            text = f"{type(exc).__name__}: {exc}".lower()
            self.error_code = (
                "FW_SERIAL_BUSY"
                if any(marker in text for marker in SERIAL_BUSY_MARKERS)
                else "FW_SERIAL_OPEN_FAILED"
            )
            self.error_message = f"{type(exc).__name__}: {exc}"
            return False

    def drain(self, duration_s: float) -> str:
        if self.handle is None:
            return ""
        started = time.monotonic()
        chunks: list[bytes] = []
        while time.monotonic() - started < max(0.2, duration_s):
            try:
                waiting = int(self.handle.in_waiting or 0)
                data = self.handle.read(waiting or 1)
                if data:
                    chunks.append(data)
                    with open(self.path, "ab") as handle:
                        handle.write(data)
            except Exception as exc:
                self.error_code = "FW_SERIAL_OPEN_FAILED"
                self.error_message = f"读取 UART 失败: {type(exc).__name__}: {exc}"
                break
            time.sleep(0.05)
        return b"".join(chunks).decode("utf-8", errors="replace")

    def close(self) -> None:
        if self.handle is not None:
            try:
                self.handle.close()
            except Exception:
                pass
            self.handle = None


def _combined_text(result: base.ProcessResult, task_dir: Path) -> str:
    parts = []
    for name in (result.stdout_path, result.stderr_path):
        try:
            parts.append(name.read_text(encoding="utf-8", errors="replace"))
        except OSError:
            pass
    return "\n".join(parts)


def _failure_for_tool_output(code: str, text: str) -> common.FwlabError:
    lower = text.lower()
    if any(marker in lower for marker in SERIAL_BUSY_MARKERS):
        code = "FW_SERIAL_BUSY"
    elif "no such file or directory" in lower and "port" in lower:
        code = "FW_PORT_NOT_FOUND"
    return common.FwlabError(code, text.strip()[-900:] or f"esptool 失败: {code}")


def _run_esptool(
    ref: esp32_tools.ToolRef,
    arguments: Sequence[str],
    task_dir: Path,
    watcher: base.RunWatcher,
    *,
    cwd: Path,
) -> tuple[base.ProcessResult, str]:
    argv = ref.command_prefix() + list(arguments)
    result = base.run_managed_process(argv, task_dir, watcher, cwd=str(cwd))
    return result, _combined_text(result, task_dir)


def identify(
    *,
    target: dict[str, Any],
    project_root: Path,
    port: str | None,
    probe: str | None = None,
    esptool_ref: esp32_tools.ToolRef | None = None,
    runner: Any = None,
) -> dict[str, Any]:
    """只读 chip_id/flash_id；probe 不适用于 UART esptool，明确拒绝而非忽略。"""
    del project_root
    if probe:
        raise common.FwlabError(
            "FW_INPUT_INVALID", "ESP32-S3 UART/USB 烧录不接受 ST-Link/J-Link probe"
        )
    selected_port = esp32_tools.validate_port(port)
    ref = esptool_ref or esp32_tools.find_esptool()
    # CLI identify 是短命令，不创建任务；使用独立临时证据目录由调用方指定
    # runner 时注入。生产路径采用 common.run_argv，不操作任何其他端口。
    base_args = ["--chip", "esp32s3", "--port", selected_port, "--connect-attempts", "3"]
    outputs: list[dict[str, Any]] = []
    combined: list[str] = []
    for command, code in (("chip_id", "FW_CHIP_ID_FAILED"), ("flash_id", "FW_FLASH_ID_FAILED")):
        argv = ref.command_prefix(public=False) + base_args + [command]
        try:
            completed = common.run_argv(argv, timeout=45)
        except common.FwlabError as exc:
            if exc.code == "FW_TOOL_MISSING":
                raise
            raise common.FwlabError(code, exc.message) from exc
        text = "\n".join(part for part in (completed.stdout, completed.stderr) if part)
        combined.append(text)
        outputs.append({
            "command": command,
            "argv_public": ["python", "esptool.py"] + base_args + [command]
            if ref.python_script else [ref.public_name] + base_args + [command],
            "exit_code": completed.returncode,
        })
        if completed.returncode != 0:
            raise _failure_for_tool_output(code, text)

    text = "\n".join(combined)
    chip_match = CHIP_RE.search(text)
    chip = (chip_match.group(1).strip() if chip_match else "").lower()
    if "esp32-s3" not in chip and "esp32s3" not in chip.replace(" ", ""):
        raise common.FwlabError(
            "FW_CHIP_MISMATCH",
            f"目标要求 ESP32-S3，实际识别为 {chip or '未知芯片'}；禁止写入",
            details={"detected_chip": chip or None, "port": selected_port},
        )
    mac_match = MAC_RE.search(text)
    chip_id_match = CHIP_ID_RE.search(text)
    flash_size_match = FLASH_SIZE_RE.search(text)
    flash_id_match = FLASH_ID_RE.search(text)
    flash_id = None
    if flash_id_match:
        flash_id = next((group for group in flash_id_match.groups() if group), None)
    expected_size = int(target["mcu"]["flash_bytes"])
    actual_size = esp32_tools._flash_bytes(flash_size_match.group(1)) if flash_size_match else None
    if actual_size is not None and actual_size != expected_size:
        raise common.FwlabError(
            "FW_FLASH_SIZE_MISMATCH",
            f"实际 Flash {actual_size} bytes 与 target {expected_size} bytes 不一致",
        )
    return {
        "target_id": target["id"],
        "mcu": target["mcu"]["part"],
        "port": selected_port,
        "probe": None,
        "chip": chip_match.group(1).strip() if chip_match else target["mcu"]["part"],
        "chip_id": chip_id_match.group(1) if chip_id_match else None,
        "mac": mac_match.group(1).lower() if mac_match else None,
        "flash_id": flash_id,
        "flash_size_bytes": actual_size,
        "flash_size_verified_equals_target": actual_size == expected_size if actual_size else False,
        "tool": {"name": "esptool", "version": ref.version, "path_kind": ref.path_kind},
        "commands": outputs,
        "identification_performed": True,
        "port_opened": True,
        "write_performed": False,
        "erase_performed": False,
        "reset_performed": False,
        "note": "chip_id/flash_id 为只读识别；esptool 连接可能复位目标，不代表启动日志已验证",
        "raw_output_tail": text[-4000:],
    }


def _manifest_for_report(manifest_info: Mapping[str, Any]) -> dict[str, Any]:
    manifest = manifest_info.get("manifest_doc") or manifest_info.get("manifest")
    if not isinstance(manifest, Mapping):
        raise common.FwlabError("FW_IMAGE_INVALID", "flash 缺少已验证 manifest")
    return dict(manifest)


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
    esptool_ref: esp32_tools.ToolRef | None = None,
    identifier: Any = None,
    capture_factory: Any = None,
    reset_wait_s: float = 4.0,
) -> dict[str, Any]:
    """调用前必须已经消费一次性 ticket；本函数只执行显式 port 的区域操作。"""
    directory = Path(task_dir).resolve(strict=True)
    firmware = Path(firmware_root).resolve(strict=True)
    manifest = _manifest_for_report(manifest_info)
    selected_port = esp32_tools.validate_port(port)
    if probe:
        raise common.FwlabError("FW_INPUT_INVALID", "esptool 不接受此 probe 参数")
    if erase_all:
        checks: list[dict[str, Any]] = []
        real_flash: dict[str, Any] = {
            "write_pass": False, "verify_pass": False, "reset_pass": False,
            "chip_id": None, "erase_scope": "not_supported",
            "erase_performed": False, "backup_path": None,
        }
        boot_doc: dict[str, Any] = {
            "pass": False, "reason": "erase_all 未实现，未执行烧录或启动检查",
            "markers": [], "missing": [],
        }
        error = common.FwlabError(
            "FW_TOOL_UNSUPPORTED",
            "首版 esptool 后端未实现独立危险审批的 erase_all；未执行擦除或写入",
            details={"erase_scope": "not_supported", "write_performed": False},
        ).as_dict()
        checks.append({
            "id": "FW-ERASE-ALL-UNSUPPORTED",
            "name": "全片擦除独立危险审批",
            "pass": False,
            "detail": "后端明确不支持 erase_all；未静默改写为区域擦除，未连接芯片",
        })
        return report_mod.build_report(
            target, task_id=directory.name, mode="flash", verdict="blocked",
            executed=False, manifest=manifest,
            manifest_sha256=manifest_info.get("manifest_sha256"),
            image_set_sha256=manifest_info.get("image_set_sha256"),
            tool={"name": "esptool", "version": None, "path_kind": "not_found",
                  "command_argv": [], "timeout_s": None},
            checks=checks, error=error,
            hardware={"present": False, "port": selected_port, "probe": None, "chip_id": None},
            evidence_level=report_mod.EVIDENCE_NONE, scope_simulated=[],
            extra={"g7_eligible": False, "real_flash": real_flash,
                   "hardware_boot": boot_doc, "physical_actions": False},
        )
    ref = esptool_ref or esp32_tools.find_esptool()
    settings, layout = esp32_tools.load_flasher_layout(firmware, target, manifest)
    images = esp32_tools.manifest_image_files(firmware, manifest)
    serial_config = target.get("serial") if isinstance(target.get("serial"), dict) else {}
    checks: list[dict[str, Any]] = []
    commands: list[dict[str, Any]] = []
    real_flash: dict[str, Any] = {
        "write_pass": False,
        "verify_pass": False,
        "reset_pass": False,
        "chip_id": None,
        "mac": None,
        "flash_id": None,
        "erase_scope": "written_regions_only",
        "erase_performed": False,
        "backup_path": None,
        "regions": [
            {"role": row["role"], "offset": row["flash_offset"], "path": row["relative_path"]}
            for row in images
        ],
    }
    hardware_doc = {"present": True, "port": selected_port, "probe": None, "chip_id": None}
    boot_doc: dict[str, Any] = {
        "pass": False,
        "reason": "尚未执行 hard reset/UART 启动标记检查",
        "markers": [],
        "missing": list(target.get("flash", {}).get("boot_success_markers") or target["simulation"]["success_markers"]),
    }
    logs: list[dict[str, Any]] = []
    verdict = "fail"
    executed = False
    evidence = report_mod.EVIDENCE_NONE
    error: dict[str, Any] | None = None
    uart_path = directory / "logs" / "uart.log"
    capture: SerialCapture | None = None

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
        nonlocal verdict, evidence, error
        record_logs()
        if error is None and real_flash.get("reset_pass") is not True:
            if real_flash.get("write_pass") and real_flash.get("verify_pass"):
                error = {
                    "code": "FW_RESET_FAILED",
                    "message": "写入与校验已完成，但 hard reset 未成功；real_flash 写入证据保留，任务不判 pass",
                }
        write_ok = real_flash["write_pass"]
        verify_ok = real_flash["verify_pass"]
        boot_ok = bool(boot_doc.get("pass"))
        if write_ok and verify_ok:
            # 写入+校验证据独立于任务 verdict：后续 reset/UART 失败时仍保留
            # real_flash 证据等级，但整个任务不能 pass。
            evidence = report_mod.EVIDENCE_HARDWARE_BOOT if boot_ok else report_mod.EVIDENCE_REAL_FLASH
            verdict = "pass" if real_flash.get("reset_pass") is True and error is None else "fail"
        else:
            verdict = "fail"
            evidence = report_mod.EVIDENCE_NONE
        tasks.set_stage(
            directory, state="collecting", stage="collect", progress=100,
            note="保存真实写入/校验/复位/UART 独立证据",
        )
        return report_mod.build_report(
            target,
            task_id=directory.name,
            mode="flash",
            verdict=verdict,
            executed=executed,
            manifest=manifest,
            manifest_sha256=manifest_info.get("manifest_sha256"),
            image_set_sha256=manifest_info.get("image_set_sha256"),
            tool={
                "name": "esptool",
                "version": ref.version,
                "path_kind": ref.path_kind,
                "command_argv": commands[-1]["argv"] if commands else [],
                "timeout_s": None,
            },
            logs=logs,
            checks=checks,
            error=error,
            hardware=hardware_doc,
            evidence_level=evidence,
            scope_simulated=[],
            extra={
                "g7_eligible": False,
                "real_flash": real_flash,
                "hardware_boot": boot_doc,
                "flash_commands": commands,
                "flash_settings": settings,
                "flasher_layout": layout,
                "physical_actions": True,
            },
        )

    try:
        watcher.check_stage()
        tasks.set_stage(
            directory, state="running", stage="starting", progress=30,
            note="读取并核对 ESP32-S3 芯片 ID",
        )
        if identifier is not None:
            identified = identifier(port=selected_port)
        else:
            identified = identify(
                target=target, project_root=firmware.parent, port=selected_port,
                esptool_ref=ref,
            )
        real_flash["chip_id"] = identified.get("chip_id") or identified.get("mac")
        real_flash["mac"] = identified.get("mac")
        real_flash["flash_id"] = identified.get("flash_id")
        hardware_doc["chip_id"] = real_flash["chip_id"]
        hardware_doc["mac"] = identified.get("mac")
        add_check("FW-CHIP-01", "目标芯片识别", True,
                  f"{identified.get('chip')} @ {selected_port}；未自动选择其他端口")
        executed = True

        watcher.check_stage()
        tasks.set_stage(
            directory, state="running", stage="write", progress=40,
            note="仅写入 manifest 声明的 bootloader/partitions/app 区域",
        )
        write_argv = ["--chip", "esp32s3", "--port", selected_port, "--baud", "921600",
                      "--before", "default_reset", "--after", "no_reset",
                      "write_flash", "--no-progress",
                      "--flash_mode", settings["flash_mode"],
                      "--flash_freq", settings["flash_freq"],
                      "--flash_size", settings["flash_size"]]
        for row in images:
            write_argv.extend([row["flash_offset"], str(row["path"])])
        result, text = _run_esptool(ref, write_argv, directory, watcher, cwd=firmware)
        commands.append({
            "stage": "write_flash",
            "argv": esp32_tools.public_argv(result.argv, task_dir=directory),
            "exit_code": result.exit_code,
        })
        if result.exit_code != 0:
            add_check("FW-WRITE-01", "声明区域写入", False, f"write_flash exit={result.exit_code}")
            error = _failure_for_tool_output("FW_WRITE_FAILED", text).as_dict()
            return finish()
        real_flash["write_pass"] = True
        add_check("FW-WRITE-01", "声明区域写入", True,
                  f"3 个区域；未 erase_flash/--erase-all；exit={result.exit_code}")

        watcher.check_stage()
        tasks.set_stage(
            directory, state="verifying", stage="verify", progress=90,
            note="对相同文件和偏移执行独立 verify_flash",
        )
        verify_argv = ["--chip", "esp32s3", "--port", selected_port, "--baud", "921600",
                       "--before", "default_reset", "--after", "no_reset",
                       "verify_flash", "--diff=yes"]
        for row in images:
            verify_argv.extend([row["flash_offset"], str(row["path"])])
        result, text = _run_esptool(ref, verify_argv, directory, watcher, cwd=firmware)
        commands.append({
            "stage": "verify_flash",
            "argv": esp32_tools.public_argv(result.argv, task_dir=directory),
            "exit_code": result.exit_code,
        })
        if result.exit_code != 0:
            add_check("FW-VERIFY-01", "相同区域读回校验", False,
                      f"verify_flash exit={result.exit_code}；不得判定 real_flash pass")
            error = _failure_for_tool_output("FW_VERIFY_FAILED", text).as_dict()
            return finish()
        real_flash["verify_pass"] = True
        add_check("FW-VERIFY-01", "相同区域读回校验", True, "write_flash 后独立 verify_flash 退出码 0")

        watcher.check_stage()
        tasks.set_stage(
            directory, state="verifying", stage="verify", progress=90,
            note="hard reset 并独立捕获真实 UART 启动日志",
        )
        reset_argv = ["--chip", "esp32s3", "--port", selected_port,
                      "--before", "default_reset", "--after", "hard_reset", "run"]
        result, text = _run_esptool(ref, reset_argv, directory, watcher, cwd=firmware)
        commands.append({
            "stage": "hard_reset",
            "argv": esp32_tools.public_argv(result.argv, task_dir=directory),
            "exit_code": result.exit_code,
        })
        real_flash["reset_pass"] = result.exit_code == 0
        add_check("FW-RESET-01", "hard reset", real_flash["reset_pass"],
                  f"esptool run --after hard_reset exit={result.exit_code}")
        if not real_flash["reset_pass"]:
            error = _failure_for_tool_output("FW_RESET_FAILED", text).as_dict()
            boot_doc["reason"] = "hard reset 命令失败，未宣称 hardware_boot"
            return finish()

        factory = capture_factory or SerialCapture
        capture = factory(selected_port, serial_config, uart_path)
        opened = capture.open()
        if not opened:
            boot_doc["reason"] = f"{capture.error_code}: {capture.error_message}"
            error = common.FwlabError(
                capture.error_code or "FW_SERIAL_OPEN_FAILED",
                f"hard reset 已完成，但 UART 启动日志捕获失败: {capture.error_message}",
            ).as_dict()
            # 已完成的 write/verify/reset 保留真实结果，但默认要求启动日志，
            # 因此整个任务 fail；不得降级为 overall pass。
            return finish()
        if capture.error_code:
            error = common.FwlabError(
                capture.error_code,
                f"读取 UART 启动日志失败: {capture.error_message}",
            ).as_dict()
            boot_doc["reason"] = error["message"]
            return finish()
        uart_text = capture.drain(reset_wait_s)
        capture.close()
        required = list(target.get("flash", {}).get("boot_success_markers")
                        or target["simulation"]["success_markers"])
        found = [marker for marker in required if marker in uart_text]
        missing = [marker for marker in required if marker not in found]
        boot_doc.update({
            "pass": bool(uart_text.strip()) and not missing,
            "markers": found,
            "missing": missing,
            "uart_nonempty": bool(uart_text.strip()),
            "reason": "全部启动/自测标记已出现" if not missing and uart_text.strip()
                      else ("UART 为空" if not uart_text.strip() else "缺少: " + ", ".join(missing)),
            "capture_window_s": reset_wait_s,
        })
        if boot_doc["pass"]:
            add_check("FW-BOOT-01", "实物启动与自测标记", True, boot_doc["reason"])
        else:
            code = "FW_BOOT_MARKER_MISSING" if uart_text.strip() else "FW_SIM_NO_UART"
            error = common.FwlabError(
                code,
                f"实物启动未通过日志验收: {boot_doc['reason']}",
                details={"missing": missing},
            ).as_dict()
        # 写入/校验/复位结果仍独立保留；启动验收失败使整个任务 fail。
        return finish()
    except common.FwlabError as exc:
        if error is None:
            error = exc.as_dict()
        add_check("FW-FLASH-ABORT", "真实烧录阶段中止", False, f"{exc.code}: {exc.message}")
        return finish()
    finally:
        if capture is not None:
            capture.close()
