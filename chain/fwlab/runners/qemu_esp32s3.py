# -*- coding: utf-8 -*-
"""Espressif QEMU ESP32-S3：合并 Flash、执行、UART 标记与证据报告。"""

from __future__ import annotations

import os
import subprocess
import time
from pathlib import Path
from typing import Any, Callable, Mapping, Sequence

from .. import common, report as report_mod, tasks
from . import base, esp32_tools

POLL_INTERVAL = 0.1


def _log_record(path: Path, name: str) -> dict[str, Any]:
    if not path.is_file():
        path.touch()
    return {
        "name": name,
        "path": f"logs/{path.name}" if path.parent.name == "logs" else path.name,
        "sha256": common.sha256_file(path),
        "size_bytes": path.stat().st_size,
    }


def _manifest_parts(info: Mapping[str, Any]) -> tuple[dict[str, Any], str | None, str | None]:
    manifest = info.get("manifest_doc") or info.get("manifest")
    if not isinstance(manifest, Mapping):
        raise common.FwlabError("FW_IMAGE_INVALID", "QEMU 缺少已验证 manifest")
    return (
        dict(manifest),
        info.get("manifest_sha256"),
        info.get("image_set_sha256"),
    )


def _report(
    target: dict[str, Any],
    *,
    task_id: str,
    manifest_info: Mapping[str, Any],
    verdict: str,
    executed: bool,
    tool: dict[str, Any],
    checks: list[dict[str, Any]],
    found: Sequence[str],
    logs: Sequence[Mapping[str, Any]],
    error: Mapping[str, Any] | None,
    merge_info: Mapping[str, Any] | None = None,
    scope: Sequence[str] | None = None,
) -> dict[str, Any]:
    manifest, manifest_sha, image_set = _manifest_parts(manifest_info)
    doc = report_mod.build_report(
        target,
        task_id=task_id,
        mode="simulate",
        verdict=verdict,
        executed=executed,
        manifest=manifest,
        manifest_sha256=manifest_sha,
        image_set_sha256=image_set,
        tool=tool,
        markers_found=found,
        logs=logs,
        checks=checks,
        error=error,
        hardware={"present": False, "port": None, "probe": None, "chip_id": None},
        evidence_level=(
            report_mod.EVIDENCE_INSTRUCTION_SIMULATION if executed
            else report_mod.EVIDENCE_NONE
        ),
        scope_simulated=list(scope or []),
        extra={
            "firmware_variant": "arduino_full",
            "target_support_verified": bool(
                executed and target["simulation"].get("machine_verified") is True
            ),
            "qemu_flash": dict(merge_info or {}),
            "physical_actions": False,
        },
    )
    # machine_verified 只能在真实 P0/P4 目标启动实测后人工/受控工具开启；
    # fake/命令行成功不会修改 target，也不会自动获得 G7 资格。
    doc["tool"]["target_support_verified"] = bool(doc["target_support_verified"])
    doc["g7_eligible"] = bool(
        doc["verdict"] == "pass" and executed and doc["target_support_verified"]
        and doc["error"] is None
    )
    return doc


def _base_tool(target: Mapping[str, Any], timeout_s: int, ref: esp32_tools.ToolRef | None = None,
               argv: list[str] | None = None) -> dict[str, Any]:
    return {
        "name": str(target["simulation"]["backend"]),
        "executable": "qemu-system-xtensa",
        "version": ref.version if ref else None,
        "path_kind": ref.path_kind if ref else "not_found",
        "command_argv": argv or [],
        "timeout_s": timeout_s,
    }


def _merge_flash(
    *,
    esptool: esp32_tools.ToolRef,
    task_dir: Path,
    firmware_root: Path,
    manifest: Mapping[str, Any],
    target: dict[str, Any],
    watcher: base.RunWatcher,
) -> tuple[Path, dict[str, str], dict[str, Any], list[str]]:
    settings, layout = esp32_tools.load_flasher_layout(firmware_root, target, manifest)
    images = esp32_tools.manifest_image_files(firmware_root, manifest)
    output = task_dir / "qemu_flash.bin"
    argv = esptool.command_prefix() + [
        "--chip", "esp32s3", "merge_bin",
        "-o", str(output),
        "--flash_mode", settings["flash_mode"],
        "--flash_freq", settings["flash_freq"],
        "--flash_size", settings["flash_size"],
        "--fill-flash-size", settings["flash_size"],
    ]
    for row in images:
        argv.extend([row["flash_offset"], str(row["path"])])
    tasks.set_stage(
        task_dir, state="preparing", stage="image", progress=15,
        note="使用真实 flasher 参数合成任务目录 Flash 镜像",
    )
    result = base.run_managed_process(argv, task_dir, watcher, cwd=str(firmware_root))
    if result.exit_code != 0:
        tail = _tail(result.stderr_path) or _tail(result.stdout_path)
        raise common.FwlabError(
            "FW_MERGE_FAILED", f"esptool merge_bin 退出码 {result.exit_code}: {tail[-500:]}",
            details={"exit_code": result.exit_code},
        )
    if not output.is_file() or output.stat().st_size == 0:
        raise common.FwlabError("FW_MERGE_FAILED", "merge_bin 成功但未生成 qemu_flash.bin")
    size = output.stat().st_size
    expected_size = int(target["mcu"]["flash_bytes"])
    if size > esp32_tools.MAX_MERGED_BYTES or size > expected_size:
        raise common.FwlabError(
            "FW_IMAGE_TOO_LARGE",
            f"合成 Flash 大小 {size} 超过 target/16MiB 上限",
            details={"size_bytes": size, "max_bytes": min(expected_size, esp32_tools.MAX_MERGED_BYTES)},
        )
    merge_info = {
        "path": output.name,
        "size_bytes": size,
        "sha256": common.sha256_file(output),
        "flash_settings": settings,
        "offsets": [
            {"role": row["role"], "offset": row["flash_offset"], "source": row["relative_path"]}
            for row in images
        ],
        **layout,
    }
    return output, settings, merge_info, argv


def _tail(path: Path, max_bytes: int = 12000) -> str:
    try:
        with open(path, "rb") as handle:
            handle.seek(0, os.SEEK_END)
            size = handle.tell()
            handle.seek(max(0, size - max_bytes))
            return handle.read().decode("utf-8", errors="replace")[-4000:]
    except OSError:
        return ""


def _read_uart(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def execute_qemu(
    *,
    task_dir: str | Path,
    target: dict[str, Any],
    manifest_info: Mapping[str, Any],
    firmware_root: str | Path,
    watcher: base.RunWatcher,
    timeout_s: int,
    qemu_ref: esp32_tools.ToolRef | None = None,
    esptool_ref: esp32_tools.ToolRef | None = None,
    process_starter: Callable[..., subprocess.Popen] | None = None,
) -> dict[str, Any]:
    """执行 QEMU；依赖可注入仅用于 fake 测试，生产路径不接受外部 argv。"""
    directory = Path(task_dir).resolve(strict=True)
    firmware = Path(firmware_root).resolve(strict=True)
    log_dir = common.ensure_dir(directory / "logs")
    uart_path = log_dir / "uart.log"
    uart_path.write_bytes(b"")
    stdout_path = log_dir / "runner.stdout.log"
    stderr_path = log_dir / "runner.stderr.log"
    stdout_path.touch()
    stderr_path.touch()
    expected_markers = list(target["simulation"]["success_markers"])
    checks: list[dict[str, Any]] = []
    merge_info: dict[str, Any] = {}
    merge_argv: list[str] = []
    qemu_argv: list[str] = []
    ref = qemu_ref
    executed = False
    scope: list[str] = []

    def check(check_id: str, name: str, passed: bool, detail: str) -> None:
        checks.append({"id": check_id, "name": name, "pass": bool(passed), "detail": detail})

    try:
        watcher.check_stage()
        if ref is None:
            ref = esp32_tools.find_qemu()
        if esptool_ref is None:
            esptool_ref = esp32_tools.find_esptool()
        output, settings, merge_info, merge_argv = _merge_flash(
            esptool=esptool_ref,
            task_dir=directory,
            firmware_root=firmware,
            manifest=dict(_manifest_parts(manifest_info)[0]),
            target=target,
            watcher=watcher,
        )
        check("FW-QEMU-MERGE", "按真实偏移合成 Flash", True,
              f"{len(merge_info['offsets'])} 个固定区域，{merge_info['size_bytes']} bytes")
        executed = True

        machine = str(target["simulation"].get("machine") or "esp32s3")
        if machine != "esp32s3":
            raise common.FwlabError("FW_TARGET_MISMATCH", f"ESP32-S3 QEMU machine 不支持: {machine}")
        qemu_argv = ref.command_prefix() + [
            "-machine", machine,
            "-nographic",
            "-monitor", "none",
            "-drive", f"file={output},if=mtd,format=raw",
            "-chardev", f"file,id=fwlab_uart,path={uart_path}",
            "-serial", "chardev:fwlab_uart",
            "-no-reboot",
        ]
        tasks.set_stage(
            directory, state="running", stage="starting", progress=30,
            note="启动 QEMU ESP32-S3 并捕获 UART0",
        )
        starter = process_starter or subprocess.Popen
        env = common.subprocess_env()
        with open(stdout_path, "ab") as stdout_handle, open(stderr_path, "ab") as stderr_handle:
            process = starter(
                [os.fspath(arg) for arg in qemu_argv],
                cwd=str(directory),
                stdin=subprocess.DEVNULL,
                stdout=stdout_handle,
                stderr=stderr_handle,
                shell=False,
                env=env,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0) if os.name == "nt" else 0,
            )
            watcher.set_process(process)
            started = time.monotonic()
            stop_info: dict[str, Any] | None = None
            exit_code: int | None = None
            timed_out = False
            try:
                while True:
                    uart_text = _read_uart(uart_path)
                    if all(marker in uart_text for marker in expected_markers):
                        # 标记齐全后只终止本任务启动的 QEMU 进程树；QEMU 没有
                        # 在本配置中开放 monitor，因此不向串口发送命令。
                        stop_info = base.kill_process_tree(int(process.pid))
                        try:
                            process.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait(timeout=5)
                        exit_code = int(process.returncode if process.returncode is not None else -1)
                        break
                    exit_code = process.poll()
                    if exit_code is not None:
                        break
                    if watcher.timed_out.is_set() or time.monotonic() - started > timeout_s:
                        timed_out = True
                        watcher.timed_out.set()
                        stop_info = base.kill_process_tree(int(process.pid))
                        try:
                            process.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait(timeout=5)
                        exit_code = int(process.returncode if process.returncode is not None else -1)
                        break
                    if watcher.cancel_event.is_set():
                        stop_info = base.kill_process_tree(int(process.pid))
                        process.wait(timeout=5)
                        raise base.TaskCancelled("QEMU 任务已取消")
                    time.sleep(POLL_INTERVAL)
            finally:
                watcher.clear_process(process)

        tasks.set_stage(
            directory, state="verifying", stage="verify", progress=90,
            note="核对 UART 非空、成功标记和进程停止原因",
        )
        uart_text = _read_uart(uart_path)
        found = [marker for marker in expected_markers if marker in uart_text]
        missing = [marker for marker in expected_markers if marker not in found]
        nonempty = bool(uart_text.strip())
        marker_stop = stop_info is not None and not timed_out and not missing
        scope = ["cpu", "flash", "sram", "uart0"]

        if watcher.cancel_event.is_set() and not missing and nonempty and stop_info is not None:
            error = None
            verdict = "pass"
            sim01_pass = True
        elif timed_out or watcher.timed_out.is_set():
            error = {"code": "FW_TIMEOUT", "message": f"QEMU 超过 {timeout_s}s，未找齐成功标记"}
            verdict = "fail"
            sim01_pass = False
        elif exit_code == 0 and not marker_stop:
            error = {
                "code": "FW_SIM_EARLY_EXIT",
                "message": f"QEMU 正常退出但未按成功标记停止，exit=0，缺少: {', '.join(missing) or '停止证据'}",
            }
            verdict = "fail"
            sim01_pass = False
        elif exit_code != 0 and not missing and nonempty and stop_info is not None:
            # 成功标记齐全后由本任务主动终止；Windows/Linux 的信号退出码
            # 可能非 0，不能覆盖“按标记停止”的事实。
            error = None
            verdict = "pass"
            sim01_pass = True
        elif exit_code != 0 and not marker_stop:
            error = {
                "code": "FW_SIM_EARLY_EXIT",
                "message": f"QEMU 提前退出 exit={exit_code}；{_tail(stderr_path)[-500:]}",
                "exit_code": exit_code,
            }
            verdict = "fail"
            sim01_pass = False
        elif not nonempty:
            error = {"code": "FW_SIM_NO_UART", "message": "QEMU UART 日志为空，不能判定启动成功"}
            verdict = "fail"
            sim01_pass = bool(marker_stop)
        elif missing:
            error = {
                "code": "FW_SIM_MARKER_MISSING",
                "message": "UART 缺少成功标记: " + ", ".join(missing),
                "missing": missing,
            }
            verdict = "fail"
            sim01_pass = False
        else:
            error = None
            verdict = "pass"
            sim01_pass = True

        check(
            "FW-SIM-01", "进程/标记停止", sim01_pass,
            (
                f"两个标记齐全后停止 QEMU，exit={exit_code}，stop={bool(stop_info)}"
                if marker_stop else
                f"未形成标记停止闭环，exit={exit_code}, timed_out={timed_out}"
            ),
        )
        check(
            "FW-QEMU-UART", "UART0 非空日志", nonempty,
            f"uart.log {uart_path.stat().st_size} bytes" if nonempty else "uart.log 为空",
        )
        if missing:
            check("FW-QEMU-MARKERS", "目标成功标记", False, "缺少: " + ", ".join(missing))
        else:
            check("FW-QEMU-MARKERS", "目标成功标记", True, "；".join(expected_markers))

        logs = [
            _log_record(uart_path, "uart"),
            _log_record(stdout_path, "runner.stdout"),
            _log_record(stderr_path, "runner.stderr"),
        ]
        # 合并主日志仅供 CLI 增量查看；报告仍引用独立且可校验的原始日志。
        worker = directory / "logs" / "worker.log"
        esp32_tools.append_text(worker, _tail(stdout_path))
        esp32_tools.append_text(worker, _tail(stderr_path))
        tool = _base_tool(
            target, timeout_s, ref,
            esp32_tools.public_argv(qemu_argv, task_dir=directory),
        )
        tool["merge_command_argv"] = esp32_tools.public_argv(merge_argv, task_dir=directory)
        tool["merge_tool_version"] = esptool_ref.version
        tasks.set_stage(
            directory, state="collecting", stage="collect", progress=100,
            note="保存 QEMU UART 与命令证据",
        )
        return _report(
            target, task_id=directory.name, manifest_info=manifest_info,
            verdict=verdict, executed=executed, tool=tool, checks=checks,
            found=found, logs=logs, error=error, merge_info=merge_info, scope=scope,
        )
    except common.FwlabError as exc:
        blocked = exc.exit_code == 3
        check("FW-QEMU-SETUP", "QEMU 前置工具与镜像准备", False, f"{exc.code}: {exc.message}")
        logs = []
        for path, name in ((uart_path, "uart"), (stdout_path, "runner.stdout"), (stderr_path, "runner.stderr")):
            if path.is_file() and path.stat().st_size:
                logs.append(_log_record(path, name))
        tool = _base_tool(target, timeout_s, ref)
        if merge_argv and esptool_ref is not None:
            tool["merge_command_argv"] = esp32_tools.public_argv(merge_argv, task_dir=directory)
            tool["merge_tool_version"] = esptool_ref.version
        tasks.set_stage(
            directory, state="collecting", stage="collect", progress=100,
            note=f"QEMU 未执行/未完成: {exc.code}",
        )
        return _report(
            target, task_id=directory.name, manifest_info=manifest_info,
            verdict="blocked" if blocked else "fail", executed=executed,
            tool=tool, checks=checks, found=[], logs=logs,
            error=exc.as_dict(), merge_info=merge_info, scope=[],
        )
