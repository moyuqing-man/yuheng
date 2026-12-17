# -*- coding: utf-8 -*-
"""STM32F405 Renode 入口。

平台只有在真实安装版本上完成启动/UART 闭环并人工将
simulation.platform_verified 置 true 后才可执行。此标志不能由 fake 测试、
--version 或“同属 F4 系列”推断。
"""

from __future__ import annotations

import os
import shutil
import subprocess
import time
from pathlib import Path
from typing import Any, Callable, Mapping

from .. import common, report as report_mod, tasks
from . import base, esp32_tools

POLL_INTERVAL = 0.1
FAILURE_MARKER = "FW_SELFTEST_FAIL"


def find_renode(*, verify_version: bool = True) -> esp32_tools.ToolRef:
    configured = os.environ.get("YUHENG_RENODE_PATH")
    exe_names = ("renode.exe", "Renode.exe") if os.name == "nt" else ("renode", "Renode")
    candidates: list[tuple[Path, str]] = []
    if configured:
        raw = Path(configured).expanduser()
        if raw.is_dir():
            for name in exe_names:
                if (raw / name).is_file():
                    candidates.append((raw / name, "configured"))
        elif raw.is_file():
            candidates.append((raw, "configured"))
        if not candidates:
            raise common.FwlabError(
                "FW_TOOL_MISSING", "YUHENG_RENODE_PATH 未指向已安装的 renode 可执行文件或目录"
            )
    else:
        for name in ("renode", "Renode", *exe_names):
            found = shutil.which(name)
            if found:
                candidates.append((Path(found), "PATH"))
        home = Path.home()
        program_files = Path(os.environ.get("ProgramFiles", "C:/Program Files"))
        local_app = home / "AppData/Local"
        bases = [
            program_files / "Renode",
            local_app / "Programs/Renode",
            home / "scoop/apps/renode/current",
            Path("C:/Renode"),
        ]
        for base in bases:
            if not base.is_dir():
                continue
            for name in exe_names:
                direct = base / name
                if direct.is_file():
                    candidates.append((direct, "configured"))
            try:
                for path in sorted(base.glob(f"**/{exe_names[0]}")):
                    if path.is_file():
                        candidates.append((path, "configured"))
            except OSError:
                continue
    unique: dict[str, tuple[Path, str]] = {}
    for path, kind in candidates:
        try:
            unique.setdefault(str(path.resolve(strict=True)), (path.resolve(strict=True), kind))
        except OSError:
            continue
    if not unique:
        raise common.FwlabError(
            "FW_TOOL_MISSING",
            "未找到 Renode；请安装后加入 PATH 或配置 YUHENG_RENODE_PATH；不会自动下载",
        )
    errors: list[str] = []
    for path, kind in unique.values():
        if not verify_version:
            return esp32_tools.ToolRef(path, kind, "unknown", False)
        try:
            completed = common.run_argv([str(path), "--version"], timeout=8)
        except common.FwlabError as exc:
            errors.append(exc.message)
            continue
        output = "\n".join(part for part in (completed.stdout, completed.stderr) if part).strip()
        first = output.splitlines()[0].strip() if output else ""
        if completed.returncode == 0 and first:
            return esp32_tools.ToolRef(path, kind, first[:300], False)
        errors.append(first or f"exit={completed.returncode}")
    raise common.FwlabError(
        "FW_TOOL_UNSUPPORTED", "Renode 候选无法执行 --version", details={"errors": errors[:4]}
    )


def _manifest_parts(info: Mapping[str, Any]) -> tuple[dict[str, Any], Any, Any]:
    manifest = info.get("manifest_doc") or info.get("manifest")
    if not isinstance(manifest, Mapping):
        raise common.FwlabError("FW_IMAGE_INVALID", "Renode 缺少已验证 manifest")
    return dict(manifest), info.get("manifest_sha256"), info.get("image_set_sha256")


def _log_record(path: Path, name: str) -> dict[str, Any]:
    if not path.is_file():
        path.touch()
    return {
        "name": name,
        "path": f"logs/{path.name}",
        "sha256": common.sha256_file(path),
        "size_bytes": path.stat().st_size,
    }


def _read(path: Path) -> str:
    try:
        return report_mod.normalize_uart_text(path.read_bytes())
    except OSError:
        return ""


def _preflight(
    target: Mapping[str, Any], project_root: Path
) -> tuple[Path, Path | None]:
    simulation = target["simulation"]
    if simulation.get("platform_verified") is not True:
        raise common.FwlabError(
            "FW_PLATFORM_UNVERIFIED",
            "Renode F405 平台/脚本尚未在真实安装版本上验证；拒绝把未实测 .resc/.repl 当作可用后端",
            details={"platform_verified": False},
        )
    platform_rel = simulation.get("platform")
    if not isinstance(platform_rel, str):
        raise common.FwlabError("FW_PLATFORM_UNVERIFIED", "simulation.platform 未配置")
    platform = common.resolve_inside(project_root, platform_rel)
    if not platform.is_file():
        raise common.FwlabError("FW_PLATFORM_UNVERIFIED", f"Renode 平台文件缺失: {platform_rel}")
    description_rel = simulation.get("platform_description")
    description = None
    if description_rel:
        description = common.resolve_inside(project_root, description_rel)
        if not description.is_file():
            raise common.FwlabError(
                "FW_PLATFORM_UNVERIFIED", f"Renode platform_description 缺失: {description_rel}"
            )
    return platform, description


def execute_renode(
    *,
    task_dir: str | Path,
    target: dict[str, Any],
    manifest_info: Mapping[str, Any],
    firmware_root: str | Path,
    project_root: str | Path,
    watcher: base.RunWatcher,
    timeout_s: int,
    renode_ref: esp32_tools.ToolRef | None = None,
    process_starter: Callable[..., subprocess.Popen] | None = None,
) -> dict[str, Any]:
    directory = Path(task_dir).resolve(strict=True)
    firmware = Path(firmware_root).resolve(strict=True)
    root = Path(project_root).resolve(strict=True)
    manifest, manifest_sha, image_set = _manifest_parts(manifest_info)
    log_dir = common.ensure_dir(directory / "logs")
    uart_path = log_dir / "uart.log"
    stdout_path = log_dir / "runner.stdout.log"
    stderr_path = log_dir / "runner.stderr.log"
    uart_path.write_bytes(b"")
    stdout_path.touch()
    stderr_path.touch()
    expected = list(target["simulation"]["success_markers"])
    checks: list[dict[str, Any]] = []
    argv: list[str] = []
    ref = renode_ref
    executed = False
    scope: list[str] = []
    error: dict[str, Any] | None = None

    def check(check_id: str, name: str, passed: bool, detail: str) -> None:
        checks.append({"id": check_id, "name": name, "pass": bool(passed), "detail": detail})

    def finish(verdict: str, evidence: str, found: list[str]) -> dict[str, Any]:
        tasks.set_stage(directory, state="collecting", stage="collect", progress=100,
                        note="保存 Renode USART1 正文、退出码和平台范围")
        logs = []
        for path, name in ((uart_path, "uart"), (stdout_path, "runner.stdout"),
                           (stderr_path, "runner.stderr")):
            if path.is_file() and (name == "uart" and path.stat().st_size > 0 or name != "uart"):
                logs.append(_log_record(path, name))
        doc = report_mod.build_report(
            target, task_id=directory.name, mode="simulate", verdict=verdict,
            executed=executed, manifest=manifest, manifest_sha256=manifest_sha,
            image_set_sha256=image_set,
            tool={"name": "renode", "version": ref.version if ref else None,
                  "path_kind": ref.path_kind if ref else "not_found",
                  "command_argv": esp32_tools.public_argv(argv, task_dir=directory),
                  "timeout_s": timeout_s},
            markers_found=found, logs=logs, checks=checks, error=error,
            hardware={"present": False, "port": None, "probe": None, "chip_id": None},
            evidence_level=evidence, scope_simulated=scope,
            extra={"target_support_verified": bool(
                       executed and target["simulation"].get("platform_verified") is True
                   ),
                   "firmware_variant": "stm32f405_bringup",
                   "platform_verified": bool(target["simulation"].get("platform_verified")),
                   "physical_actions": False},
        )
        # 认证只来自 target 档案中经真实 P0/P5 实测后显式开启的
        # platform_verified；fake 测试若临时置 true 可以执行，但不会自动改档。
        doc["tool"]["target_support_verified"] = bool(doc["target_support_verified"])
        doc["g7_eligible"] = bool(
            doc["verdict"] == "pass" and doc["executed"]
            and doc["target_support_verified"] and doc["error"] is None
        )
        return doc

    try:
        watcher.check_stage()
        platform, description = _preflight(target, root)
        if ref is None:
            ref = find_renode()
        row = next(
            (item for item in manifest.get("images", [])
             if isinstance(item, dict) and item.get("role") == target["images"]["required_role"]),
            None,
        )
        if row is None or row.get("format") != "elf":
            raise common.FwlabError("FW_IMAGE_INVALID", "Renode 缺少固定 bringup ELF")
        elf = common.resolve_inside(firmware, str(row["path"]))
        if not elf.is_file():
            raise common.FwlabError("FW_IMAGE_MISSING", f"ELF 不存在: {row['path']}")

        # Append explicit per-task runtime commands to the reviewed platform
        # script. Paths come from fixed target outputs/task directories, never
        # from arbitrary CLI strings. This syntax remains UNVERIFIED until P0/P5
        # runs it on the installed Renode; platform_verified gates execution.
        base_script = platform.read_text(encoding="utf-8", errors="replace")
        elf_posix = elf.resolve().as_posix()
        uart_posix = uart_path.resolve().as_posix()
        runtime_script = directory / "atl_fc405_runtime.resc"
        runtime_script.write_text(
            base_script.rstrip() + "\n\n"
            + "# fwlab-generated per-task ELF/UART binding (unverified until real run)\n"
            + f'sysbus LoadELF @"{elf_posix}"\n'
            + f'sysbus.usart1 CreateFileBackend @"{uart_posix}"\n'
            + "start\n",
            encoding="utf-8",
        )
        argv = [str(ref.path), "--disable-xwt", str(runtime_script)]
        tasks.set_stage(directory, state="running", stage="starting", progress=30,
                        note="启动经实测标记为 verified 的 Renode 平台并捕获 USART1")
        starter = process_starter or subprocess.Popen
        with open(stdout_path, "ab") as out, open(stderr_path, "ab") as err:
            process = starter(
                [os.fspath(item) for item in argv], cwd=str(directory),
                stdin=subprocess.DEVNULL, stdout=out, stderr=err, shell=False,
                env=common.subprocess_env(),
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0) if os.name == "nt" else 0,
            )
            watcher.set_process(process)
            started = time.monotonic()
            exit_code: int | None = None
            stopped_by_markers = False
            timed_out = False
            try:
                while True:
                    text = _read(uart_path) + _read(stdout_path)
                    if FAILURE_MARKER in text and not all(marker in text for marker in expected):
                        # Let the failure line flush, then stop the finite bringup;
                        # missing BOOT_LOG_OK remains an explicit failure.
                        time.sleep(0.2)
                        base.kill_process_tree(int(process.pid))
                        try:
                            process.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait(timeout=5)
                        exit_code = process.returncode if process.returncode is not None else -1
                        break
                    if all(marker in text for marker in expected):
                        stopped_by_markers = True
                        # A verified resc should quit itself. Give it a short
                        # chance, then terminate only this process tree.
                        try:
                            exit_code = process.wait(timeout=2)
                        except subprocess.TimeoutExpired:
                            base.kill_process_tree(int(process.pid))
                            try:
                                process.wait(timeout=5)
                            except subprocess.TimeoutExpired:
                                process.kill()
                                process.wait(timeout=5)
                            exit_code = process.returncode if process.returncode is not None else -1
                        break
                    exit_code = process.poll()
                    if exit_code is not None:
                        break
                    if watcher.timed_out.is_set() or time.monotonic() - started > timeout_s:
                        timed_out = True
                        watcher.timed_out.set()
                        base.kill_process_tree(int(process.pid))
                        try:
                            process.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait(timeout=5)
                        exit_code = process.returncode if process.returncode is not None else -1
                        break
                    if watcher.cancel_event.is_set():
                        base.kill_process_tree(int(process.pid))
                        process.wait(timeout=5)
                        raise base.TaskCancelled("Renode 任务已取消")
                    time.sleep(POLL_INTERVAL)
            finally:
                watcher.clear_process(process)
        executed = True
        tasks.set_stage(directory, state="verifying", stage="verify", progress=90,
                        note="核对 USART1 非空、6/6 与 BOOT_LOG_OK 正文")
        uart_text = _read(uart_path)
        found = [marker for marker in expected if marker in uart_text]
        missing = [marker for marker in expected if marker not in found]
        nonempty = bool(uart_text.strip())
        # Scope is intentionally the minimum model; never infer IMU/ESC/USB.
        scope = ["cpu", "flash", "sram", "usart1"] if nonempty else []
        sim01_pass = bool(
            not missing and nonempty and (stopped_by_markers or exit_code == 0)
        )
        check("FW-SIM-01", "Renode 执行与标记停止", sim01_pass,
              f"exit={exit_code}, marker_stop={stopped_by_markers}, timed_out={timed_out}")
        check("FW-SIM-UART1", "USART1 非空正文", nonempty,
              f"uart.log {uart_path.stat().st_size} bytes" if nonempty else "uart.log 为空")
        check("FW-SIM-02", "启动与自测标记", not missing,
              "；".join(found) if not missing else "缺少: " + ", ".join(missing))
        check("FW-SIM-SCOPE", "最小模型范围", True,
              "仅 cpu/flash/sram/usart1；未建模外设不加入 simulated")
        if timed_out or watcher.timed_out.is_set():
            verdict = "fail"
            error = {"code": "FW_TIMEOUT", "message": f"Renode 超过 {timeout_s}s，未找齐成功标记"}
        elif not nonempty:
            verdict = "fail"
            error = {"code": "FW_SIM_NO_UART", "message": "Renode USART1 日志为空"}
        elif FAILURE_MARKER in uart_text:
            verdict = "fail"
            error = {"code": "FW_SELFTEST_FAILED", "message": uart_text[-1200:]}
        elif missing:
            verdict = "fail"
            error = {"code": "FW_SIM_MARKER_MISSING",
                     "message": "USART1 缺少成功标记: " + ", ".join(missing),
                     "missing": missing}
        elif not sim01_pass:
            verdict = "fail"
            error = {"code": "FW_SIM_EARLY_EXIT",
                     "message": f"标记未形成正常停止闭环，exit={exit_code}"}
        else:
            verdict = "pass"
        # A real verified run may set this field explicitly in target config;
        # this implementation still keeps G7 disabled until P0/P6 acceptance.
        return finish(verdict, report_mod.EVIDENCE_INSTRUCTION_SIMULATION, found)
    except common.FwlabError as exc:
        check("FW-RENODE-SETUP", "Renode 工具/平台前置条件", False, f"{exc.code}: {exc.message}")
        error = exc.as_dict()
        return finish("blocked" if exc.exit_code == 3 else "fail",
                      report_mod.EVIDENCE_NONE, [])
