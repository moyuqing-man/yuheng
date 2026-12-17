# -*- coding: utf-8 -*-
"""fwlab 命令：P1 契约、P2 只读硬件/板级检查与可视化演练。"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Callable, Sequence

if __package__:
    from . import (
        common, hardware, images, package, pcb_check, profiles, report,
        source_hash, tasks,
    )
    from .runners import base as runner_base
    from .runners import (
        build_info, esptool_real, esp32_tools, openocd_real,
        qemu_esp32s3, renode_stm32, visual,
    )
else:  # 允许 python chain/fwlab/cli.py 直接运行
    _ROOT = Path(__file__).resolve().parents[2]
    if str(_ROOT) not in sys.path:
        sys.path.insert(0, str(_ROOT))
    from chain.fwlab import (
        common, hardware, images, package, pcb_check, profiles, report,
        source_hash, tasks,
    )
    from chain.fwlab.runners import base as runner_base
    from chain.fwlab.runners import (
        build_info, esptool_real, esp32_tools, openocd_real,
        qemu_esp32s3, renode_stm32, visual,
    )


def _nonnegative_int(value: str) -> int:
    try:
        parsed = int(value)
    except ValueError as exc:
        raise argparse.ArgumentTypeError("必须是整数") from exc
    if parsed < 0:
        raise argparse.ArgumentTypeError("必须 >= 0")
    return parsed


class _JsonArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> None:  # type: ignore[override]
        raise common.FwlabError("FW_INPUT_INVALID", message, exit_code=2)


def _add_common(parser: argparse.ArgumentParser, *, root_default: Any = None) -> None:
    parser.add_argument("--json", action="store_true", help="输出统一 JSON 信封")
    parser.add_argument(
        "--project-root", dest="project_root", default=root_default,
        help=argparse.SUPPRESS,
    )


def build_parser() -> argparse.ArgumentParser:
    parser = _JsonArgumentParser(prog="python -m chain.fwlab")
    parser.add_argument("--project-root", dest="project_root", default=None,
                        help="隐藏测试参数：项目根")
    sub = parser.add_subparsers(dest="command", required=True)

    doctor = sub.add_parser("doctor", help="只读探测本机工具")
    _add_common(doctor, root_default=argparse.SUPPRESS)

    targets = sub.add_parser("targets", help="列出 target 档案")
    _add_common(targets, root_default=argparse.SUPPRESS)
    targets.add_argument("--work", default=None, help=argparse.SUPPRESS)

    scan = sub.add_parser("scan", help="只读枚举串口/USB/调试器候选")
    _add_common(scan, root_default=argparse.SUPPRESS)

    board_parser = sub.add_parser("board", help="只读检查网表并返回焊盘坐标")
    _add_common(board_parser, root_default=argparse.SUPPRESS)
    board_parser.add_argument("--target", required=True)
    board_parser.add_argument("--work", default=None)
    board_parser.add_argument("--firmware", default=None)
    board_parser.add_argument("--netlist", default=None)

    manifest = sub.add_parser("manifest", help="按固定 outputs 生成镜像清单")
    _add_common(manifest, root_default=argparse.SUPPRESS)
    manifest.add_argument("--target", required=True)
    manifest.add_argument("--firmware", required=True)
    manifest.add_argument("--work", default=None)
    manifest.add_argument("--build-info", default=None,
                         help="本次成功 build 的固定记录路径；缺省读取 target 固定路径")

    build = sub.add_parser("build", help="只执行 target 绑定的项目内固定构建脚本")
    _add_common(build, root_default=argparse.SUPPRESS)
    build.add_argument("--target", required=True)
    build.add_argument("--work", default=None)
    build.add_argument("--firmware", required=True)
    build.add_argument("--timeout", type=int, default=1200, help="构建超时秒数（1..3600）")

    identify = sub.add_parser("identify", help="只读 chip_id/flash_id；可能复位，不写 Flash")
    _add_common(identify, root_default=argparse.SUPPRESS)
    identify.add_argument("--target", required=True)
    identify.add_argument("--work", default=None)
    identify.add_argument("--firmware", default=None)
    identify.add_argument("--port", default=None)
    identify.add_argument("--probe", default=None)

    prepare = sub.add_parser("prepare", help="校验已有清单、源码集和实际镜像")
    _add_common(prepare, root_default=argparse.SUPPRESS)
    prepare.add_argument("--target", required=True)
    prepare.add_argument("--work", default=None)
    prepare.add_argument("--firmware", default=None)
    prepare.add_argument("--netlist", default=None)

    run_parser = sub.add_parser("run", help="创建任务；默认分离后台执行，--wait 等待终态")
    _add_common(run_parser, root_default=argparse.SUPPRESS)
    run_parser.add_argument("--target", required=True)
    run_parser.add_argument("--mode", choices=("visual", "simulate", "flash"), required=True)
    run_parser.add_argument("--wait", action="store_true", help="同步等待终态；visual 也走同一任务路径")
    run_parser.add_argument("--scenario", choices=sorted(visual.SCENARIOS), default=None)
    run_parser.add_argument("--work", default=None)
    run_parser.add_argument("--firmware", default=None)
    run_parser.add_argument("--netlist", default=None)
    run_parser.add_argument("--port", default=None)
    run_parser.add_argument("--probe", default=None)
    run_parser.add_argument("--timeout", type=int, default=None, help="任务总超时秒数（1..3600）")
    run_parser.add_argument("--erase-all", action="store_true",
                            help="危险：允许全片擦除；默认只写清单声明区域")
    run_parser.add_argument("--physical-confirm", action="store_true",
                            help="真实 flash 必须同时提供；仍需一次性审批")
    run_parser.add_argument("--approval-ticket", default=None,
                            help=argparse.SUPPRESS)

    internal = sub.add_parser("_run", help=argparse.SUPPRESS)
    _add_common(internal, root_default=argparse.SUPPRESS)
    internal.add_argument("--task", required=True)
    internal.add_argument("--token", required=True)
    internal.add_argument("--fwlab-root", default=None, help=argparse.SUPPRESS)

    status_parser = sub.add_parser("status", help="读取当前/最近任务状态")
    _add_common(status_parser, root_default=argparse.SUPPRESS)
    status_parser.add_argument("--task-id", default=None)
    status_parser.add_argument("--target", default=None)
    status_parser.add_argument("--work", default=None)
    status_parser.add_argument("--firmware", default=None)

    log_parser = sub.add_parser("log", help="按字节 offset 增量读取主执行日志")
    _add_common(log_parser, root_default=argparse.SUPPRESS)
    log_parser.add_argument("--task-id", required=True)
    log_parser.add_argument("--work", default=None)
    log_parser.add_argument("--firmware", default=None)
    log_parser.add_argument("--offset", type=_nonnegative_int, default=0)
    log_parser.add_argument("--limit", type=int, default=tasks.DEFAULT_LOG_LIMIT)
    log_parser.add_argument("--file", default="worker.log", help="固定日志名，默认 worker.log")

    cancel_parser = sub.add_parser("cancel", help="请求取消任务；5 秒未退出才终止进程树")
    _add_common(cancel_parser, root_default=argparse.SUPPRESS)
    cancel_parser.add_argument("--task-id", required=True)
    cancel_parser.add_argument("--work", default=None)
    cancel_parser.add_argument("--firmware", default=None)

    report_parser = sub.add_parser("report", help="按 task id 或 target 读取完整报告")
    _add_common(report_parser, root_default=argparse.SUPPRESS)
    report_parser.add_argument("--target", default=None)
    report_parser.add_argument("--task-id", default=None)
    report_parser.add_argument("--work", default=None)
    report_parser.add_argument("--firmware", default=None)
    report_parser.add_argument("--netlist", default=None)

    export_parser = sub.add_parser("export", help="同步源码与报告/日志到项目内交付包，不含二进制")
    _add_common(export_parser, root_default=argparse.SUPPRESS)
    export_parser.add_argument("--work", default=None)
    export_parser.add_argument("--firmware", default=None)
    export_parser.add_argument("--package", required=True,
                                help="项目内交付包根目录；仅写入 <package>/firmware")
    export_parser.add_argument("--task-id", default=None)
    export_parser.add_argument("--target", action="append", default=[],
                               help="可重复；缺省导出 latest 中全部 target")
    return parser


def _probe_version(argv: list[str], timeout: float = 5.0) -> tuple[str | None, str | None]:
    try:
        completed = common.run_argv(argv, timeout=timeout)
    except common.FwlabError as exc:
        return None if exc.code == "FW_TOOL_MISSING" else None, exc.message
    output = "\n".join(part for part in (completed.stdout, completed.stderr) if part).strip()
    first = output.splitlines()[0].strip() if output else None
    if completed.returncode != 0:
        return None, first or f"--version 退出码 {completed.returncode}"
    return first or "version command produced no output", None


def _tool_status(executable: str, version_args: list[str] | None = None) -> dict[str, Any]:
    path = shutil.which(executable)
    if not path:
        return {"status": "missing", "path": None, "version": None,
                "target_support_verified": False}
    version, error = _probe_version([path] + (version_args or ["--version"]))
    status = "installed" if version and not error else "supported_version_unknown"
    return {
        "status": status,
        "path": path,
        "version": version,
        "error": error,
        # 能运行 --version 不代表具体 MCU/机器模型已经实测可用。
        "target_support_verified": False,
    }


def doctor(project_root: str | None = None) -> dict[str, Any]:
    del project_root  # 探测不读取项目文件，但保留统一 CLI 参数。
    specs: dict[str, list[str] | None] = {
        "python": None,
        "qemu-system-arm": None,
        "renode": None,
        "openocd": None,
        "arm-none-eabi-gcc": None,
        "pio": None,
    }
    tools: dict[str, Any] = {}
    for name, args in specs.items():
        if name in ("renode", "openocd"):
            continue  # 下方使用支持 YUHENG_*_PATH 的实际 runner finder。
        if name == "python":
            path = sys.executable
            version = sys.version.split()[0]
            tools[name] = {
                "status": "installed", "path": path, "version": version,
                "error": None, "target_support_verified": False,
            }
        else:
            tools[name] = _tool_status(name, args)

    for name, finder in (
        ("esptool", esp32_tools.find_esptool),
        ("qemu-system-xtensa", esp32_tools.find_qemu),
        ("renode", renode_stm32.find_renode),
        ("openocd", openocd_real.find_openocd),
    ):
        try:
            ref = finder()
        except common.FwlabError as exc:
            tools[name] = {
                "status": "missing" if exc.code == "FW_TOOL_MISSING" else "supported_version_unknown",
                "path": None, "version": None, "error": exc.message,
                "target_support_verified": False,
                "source": "PATH/PlatformIO packages/configured user tool directory",
            }
        else:
            tools[name] = {
                "status": "installed", "path": str(ref.path), "version": ref.version,
                "error": None, "path_kind": ref.path_kind,
                "target_support_verified": False,
            }

    arm_gcc = shutil.which("arm-none-eabi-gcc")
    if not arm_gcc and os.environ.get("ARM_GCC_ROOT"):
        arm_root = Path(os.environ["ARM_GCC_ROOT"]).expanduser()
        candidate = arm_root / "bin" / ("arm-none-eabi-gcc.exe" if os.name == "nt" else "arm-none-eabi-gcc")
        if candidate.is_file():
            arm_gcc = str(candidate)
    if arm_gcc:
        version, error = _probe_version([arm_gcc, "--version"])
        tools["arm-none-eabi-gcc"] = {
            "status": "installed" if version and not error else "supported_version_unknown",
            "path": arm_gcc, "version": version, "error": error,
            "path_kind": "PATH" if shutil.which("arm-none-eabi-gcc") else "configured",
            "target_support_verified": False,
        }

    serial: dict[str, Any]
    if importlib.util.find_spec("serial") is None:
        serial = {"status": "missing", "version": None, "optional": True}
    else:
        version = None
        try:
            from importlib.metadata import PackageNotFoundError, version as pkg_version

            try:
                version = pkg_version("pyserial")
            except PackageNotFoundError:
                version = getattr(__import__("serial"), "__version__", None)
        except Exception:
            version = None
        serial = {"status": "installed", "version": version, "optional": True}
    tools["serial"] = serial
    return {
        "checked_at": common.utc_now_iso(),
        "tools": tools,
        "target_support_verified": False,
        "note": "仅探测可执行文件与版本；QEMU/Renode 目标板模型和启动闭环需单独实测。",
    }


def _relative_to_project(path: Path, project_root: Path) -> str:
    try:
        return path.resolve(strict=False).relative_to(project_root).as_posix()
    except ValueError:
        return str(path)


def _resolve_context(args: argparse.Namespace):
    project_root = profiles.resolve_project_root(args.project_root)
    target = profiles.get_target(args.target, project_root=project_root)
    work_root = profiles.resolve_work_root(project_root, args.work) if args.work else None
    firmware_root = profiles.resolve_firmware_root(
        project_root, args.firmware, work_root=work_root
    )
    if work_root is None and firmware_root.name == "firmware":
        candidate_work = firmware_root.parent
        try:
            candidate_work.relative_to(project_root)
            work_root = candidate_work
        except ValueError:
            work_root = None
    return project_root, target, work_root, firmware_root


def command_targets(args: argparse.Namespace) -> dict[str, Any]:
    root = profiles.resolve_project_root(args.project_root)
    items = []
    for target in profiles.list_targets(project_root=root):
        items.append({
            "id": target["id"],
            "label": target["label"],
            "role": target["role"],
            "mcu": target["mcu"]["part"],
            "backend": target["simulation"]["backend"],
            "images_manifest": target["images"]["manifest"],
            "required_role": target["images"]["required_role"],
        })
    return {"project_root": str(root), "targets": items}


def command_manifest(args: argparse.Namespace) -> dict[str, Any]:
    project_root, target, work_root, firmware_root = _resolve_context(args)
    requested = getattr(args, "build_info", None)
    info_path = build_info.requested_build_info_path(
        target=target, firmware_root=firmware_root, value=requested
    ) if requested is not None else build_info.build_info_path(firmware_root, target["id"])
    manifest, _build_info, manifest_path = build_info.finalize_manifest_from_build_info(
        target, firmware_root,
        project_root=project_root, work_root=work_root,
        build_info_path=info_path,
    )
    return {
        "target_id": target["id"],
        "manifest_path": _relative_to_project(manifest_path, project_root),
        "manifest_sha256": common.sha256_file(manifest_path),
        "source_set_sha256": manifest["source_set_sha256"],
        "image_set_sha256": images.image_set_sha256(manifest),
        "images": manifest["images"],
    }


def command_scan(args: argparse.Namespace) -> dict[str, Any]:
    del args
    return hardware.scan_hardware()


def command_build(args: argparse.Namespace) -> dict[str, Any]:
    if not 1 <= int(args.timeout) <= 3600:
        raise common.FwlabError("FW_INPUT_INVALID", "build --timeout 必须在 1..3600 秒")
    project_root, target, work_root, firmware_root = _resolve_context(args)
    if Path(target["build"]["script"]).suffix.lower() != ".ps1":
        raise common.FwlabError(
            "FW_BUILD_SCRIPT_UNSUPPORTED",
            "当前通用 build 适配器仅执行 target 固定绑定的 PowerShell 构建脚本",
        )
    script_rel = target["build"]["script"]
    script_path = common.resolve_inside(project_root, script_rel)
    try:
        script_path.relative_to(firmware_root)
    except ValueError as exc:
        raise common.FwlabError("FW_PATH_UNSAFE", "build.script 必须位于 firmware 根内") from exc
    if not script_path.is_file():
        raise common.FwlabError("FW_INPUT_MISSING", f"固定构建脚本不存在: {script_rel}")
    if os.name != "nt":
        raise common.FwlabError(
            "FW_BUILD_SCRIPT_UNSUPPORTED", "固定构建脚本当前仅提供 Windows PowerShell 版本"
        )
    powershell = shutil.which("powershell.exe") or shutil.which("pwsh")
    if not powershell:
        raise common.FwlabError("FW_TOOL_MISSING", "未找到 Windows PowerShell；未执行构建")

    build_info_path = build_info.build_info_path(firmware_root, target["id"])
    common.ensure_dir(build_info_path.parent)
    before = source_hash.compute_source_set(target, firmware_root)
    argv = [
        powershell, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
        "-File", str(script_path),
        "-ProjectRoot", str(project_root),
        "-FirmwareRoot", str(firmware_root),
        "-BuildInfoPath", str(build_info_path),
    ]
    log_dir = firmware_root / "fwlab" / "build-logs"
    common.ensure_dir(log_dir)
    log_path = log_dir / f"{target['id']}.log"
    started = time.monotonic()
    timed_out = False
    exit_code = -1
    try:
        with open(log_path, "ab") as log_handle:
            process = subprocess.Popen(
                argv, cwd=str(firmware_root), stdin=subprocess.DEVNULL,
                stdout=log_handle, stderr=subprocess.STDOUT, shell=False,
                env=common.subprocess_env(),
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            try:
                exit_code = process.wait(timeout=float(args.timeout))
            except subprocess.TimeoutExpired:
                timed_out = True
                runner_base.kill_process_tree(process.pid)
                try:
                    process.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
                exit_code = process.returncode if process.returncode is not None else -1
            except KeyboardInterrupt:
                runner_base.kill_process_tree(process.pid)
                try:
                    process.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
                raise common.FwlabError(
                    "FW_CANCELLED", "构建已取消并终止进程树；未生成新镜像清单", exit_code=6
                )
    except OSError as exc:
        raise common.FwlabError("FW_EXEC_FAILED", f"无法启动固定构建脚本: {exc}") from exc

    if timed_out:
        raise common.FwlabError(
            "FW_TIMEOUT", f"构建超过 {args.timeout}s，已终止；旧镜像清单未被替换",
            details={"log_path": _relative_to_project(log_path, project_root)},
        )
    if exit_code != 0:
        tail = ""
        try:
            tail = log_path.read_text(encoding="utf-8", errors="replace")[-4000:]
        except OSError:
            pass
        code = "FW_BUILD_FAILED"
        for match in __import__("re").finditer(r"FWLAB_ERROR_CODE=([A-Z0-9_]+)", tail):
            code = match.group(1)
        if code not in common._EXIT_CODES:
            code = "FW_BUILD_FAILED"
        raise common.FwlabError(
            code, f"构建脚本退出码 {exit_code}；未生成新清单，旧清单保留",
            details={
                "exit_code": exit_code,
                "log_path": _relative_to_project(log_path, project_root),
                "tail": tail[-2000:],
            },
        )

    after = source_hash.compute_source_set(target, firmware_root)
    if before["source_set_sha256"] != after["source_set_sha256"]:
        raise common.FwlabError(
            "FW_SOURCE_DIRTY", "构建期间源码集发生变化；拒绝把产物写入新清单，请重新构建"
        )
    script_info = common.read_json(build_info_path)
    # 构建进程刚成功退出；立即把当前源码集与真实 output 绑定到本次记录。
    recorded_info = build_info.record_successful_build(
        target=target,
        firmware_root=firmware_root,
        source_set_sha256=after["source_set_sha256"],
        script_info=script_info,
    )
    manifest, build_section, manifest_path = build_info.finalize_manifest_from_build_info(
        target, firmware_root,
        project_root=project_root, work_root=work_root,
        build_info_path=build_info_path,
    )
    return {
        "target_id": target["id"],
        "built": True,
        "build_seconds": round(time.monotonic() - started, 3),
        "build_info_path": _relative_to_project(build_info_path, project_root),
        "build_log_path": _relative_to_project(log_path, project_root),
        "manifest_path": _relative_to_project(manifest_path, project_root),
        "manifest_sha256": common.sha256_file(manifest_path),
        "source_set_sha256": manifest["source_set_sha256"],
        "image_set_sha256": images.image_set_sha256(manifest),
        "build": build_section,
        "images": manifest["images"],
        "simulation_evidence": None,
        "flash_evidence": None,
        "note": "仅完成构建与镜像清单；不产生 QEMU 仿真或真实烧录证据",
    }


def command_identify(args: argparse.Namespace) -> dict[str, Any]:
    project_root, target, _work_root, firmware_root = _resolve_context(args)
    backend = target["flash"].get("backend")
    if backend == "esptool":
        if not getattr(args, "port", None):
            raise common.FwlabError(
                "FW_PORT_NOT_FOUND",
                "identify 必须显式指定本次选择的 --port；不会自动选择或连接第一个 COM 口",
                exit_code=3,
            )
        if target["mcu"]["part"] != esp32_tools.TARGET_PART:
            raise common.FwlabError("FW_BACKEND_UNAVAILABLE", "esptool identify 仅支持 ESP32-S3")
        return esptool_real.identify(
            target=target, project_root=project_root,
            port=getattr(args, "port", None), probe=getattr(args, "probe", None),
        )
    if backend == "openocd":
        return openocd_real.identify(
            target=target, project_root=project_root, firmware_root=firmware_root,
            port=getattr(args, "port", None), probe=getattr(args, "probe", None),
        )
    raise common.FwlabError("FW_BACKEND_UNAVAILABLE", f"identify 后端尚未实现: {backend}")


def _fwlab_root(project_root: Path, work_root: Path | None, firmware_root: Path) -> Path:
    if work_root is not None:
        candidate = work_root / "firmware" / "fwlab"
    else:
        candidate = firmware_root / "fwlab"
    return common.resolve_inside(project_root, _relative_to_project(candidate, project_root))


def _check_board_context(
    project_root: Path,
    target: dict[str, Any],
    firmware_root: Path,
    netlist_value: str | None,
) -> tuple[dict[str, Any], Path | None]:
    netlist_path = profiles.resolve_netlist_path(
        target, project_root, netlist_value, must_exist=False
    )
    result = pcb_check.check_pcb(target, project_root, firmware_root, netlist_path)
    return result, netlist_path


def command_board(args: argparse.Namespace) -> dict[str, Any]:
    project_root, target, _work_root, firmware_root = _resolve_context(args)
    result, _netlist_path = _check_board_context(
        project_root, target, firmware_root, args.netlist
    )
    # board 是只读查询：返回完整真实焊盘/检查结果；失败由 ok=false 和退出码表达。
    if not result["pass"] and result["status"] != "not_applicable":
        code = next(
            (item for item in result["blocking_codes"] if item != "FW_PCB_CHECK_FAILED"),
            "FW_PCB_CHECK_FAILED",
        )
        error = common.FwlabError(
            code, "板级预检失败", details={"board": result}
        )
        error.details["board_result"] = result
        raise error
    return result


PCB_TRIGGER_FIELDS = (
    "netlist", "required_nets", "required_refs", "board_scope",
    "pinmap", "board_pins_header", "connectors",
)


def _pcb_check_requested(target: dict[str, Any]) -> bool:
    pcb = target.get("pcb") if isinstance(target.get("pcb"), dict) else {}
    return any(field in pcb for field in PCB_TRIGGER_FIELDS)


def command_prepare(args: argparse.Namespace) -> dict[str, Any]:
    project_root, target, work_root, firmware_root = _resolve_context(args)

    netlist_path = profiles.resolve_netlist_path(
        target, project_root, args.netlist, must_exist=False
    )
    netlist = None
    pcb_doc = None
    pcb_ready = True
    if _pcb_check_requested(target):
        pcb_doc = pcb_check.check_pcb(target, project_root, firmware_root, netlist_path)
        pcb_ready = bool(pcb_doc["pass"])
        if pcb_doc.get("netlist"):
            netlist = {
                "path": pcb_doc["netlist"]["path"],
                "sha256": pcb_doc["netlist"]["sha256"],
                "check": "pads_nets_pinmap_header_nc",
            }
        elif netlist_path is not None and netlist_path.is_file():
            netlist = {
                "path": _relative_to_project(netlist_path, project_root),
                "sha256": common.sha256_file(netlist_path),
                "check": "path_and_hash_only",
            }
        if not pcb_ready:
            code = next(
                (item for item in pcb_doc["blocking_codes"] if item != "FW_PCB_CHECK_FAILED"),
                "FW_PCB_CHECK_FAILED",
            )
            raise common.FwlabError(
                code, "PCB/网表预检失败，prepare 未通过",
                details={"pcb": pcb_doc},
            )

    manifest_path = images.resolve_manifest_path(
        target, project_root, work_root, firmware_root, for_write=False
    )
    source_result = source_hash.compute_source_set(target, firmware_root)
    manifest_doc = common.read_json(manifest_path)
    validated = images.validate_manifest(
        target,
        manifest_doc,
        firmware_root,
        check_files=True,
        current_source_hash=source_result["source_set_sha256"],
    )
    manifest_doc = validated["manifest"]
    manifest_hash = common.sha256_file(manifest_path)

    if not _pcb_check_requested(target) and args.netlist and (
        netlist_path is None or not netlist_path.is_file()
    ):
        raise common.FwlabError("FW_INPUT_MISSING", f"指定的网表不存在: {args.netlist}")

    fwlab_root = _fwlab_root(project_root, work_root, firmware_root)
    prepare_path = fwlab_root / "prepare.json"
    prepared = {
        "schema": "yuheng/fw-prepare@1",
        "ready": bool(pcb_ready),
        "prepared_at": common.utc_now_iso(),
        "target_id": target["id"],
        "firmware_root": _relative_to_project(firmware_root, project_root),
        "manifest_path": _relative_to_project(manifest_path, project_root),
        "manifest_sha256": manifest_hash,
        "source_set_sha256": source_result["source_set_sha256"],
        "source_files": source_result["source_files"],
        "image_set_sha256": validated["image_set_sha256"],
        "images": [
            {"role": row["role"], "sha256": row["sha256"], "size_bytes": row["size_bytes"]}
            for row in manifest_doc["images"]
        ],
        "netlist": netlist,
        "pcb_check": pcb_doc if pcb_doc is not None else "not_applicable",
        "package_pin_verified": False,
    }
    common.write_json_atomic(prepare_path, prepared)
    return {
        "ready": True,
        "target_id": target["id"],
        "prepare_path": _relative_to_project(prepare_path, project_root),
        "source_set_sha256": source_result["source_set_sha256"],
        "image_set_sha256": validated["image_set_sha256"],
        "manifest_sha256": manifest_hash,
        "netlist": netlist,
    }


def _empty_manifest_info(
    error: common.FwlabError,
    source_hash_value: str | None = None,
) -> dict[str, Any]:
    return {
        "manifest": {
            "source_set_sha256": source_hash_value,
            "images": [],
        },
        "manifest_sha256": None,
        "image_set_sha256": None,
        "error": error.as_dict(),
    }


def _prepare_for_run(
    project_root: Path,
    target: dict[str, Any],
    work_root: Path | None,
    firmware_root: Path,
    netlist_value: str | None,
) -> dict[str, Any]:
    """visual 使用的非写盘预检；保留首个阻断错误供对应阶段展示。"""
    source_result = None
    try:
        source_result = source_hash.compute_source_set(target, firmware_root)
    except common.FwlabError as exc:
        source_error = exc
    else:
        source_error = None

    manifest_path = None
    validated = None
    manifest_error = None
    try:
        manifest_path = images.resolve_manifest_path(
            target, project_root, work_root, firmware_root, for_write=False
        )
        manifest_doc = common.read_json(manifest_path)
        validated = images.validate_manifest(
            target,
            manifest_doc,
            firmware_root,
            check_files=True,
            current_source_hash=(
                source_result["source_set_sha256"] if source_result is not None else None
            ),
        )
    except common.FwlabError as exc:
        manifest_error = exc

    try:
        pcb_doc, _netlist_path = _check_board_context(
            project_root, target, firmware_root, netlist_value
        )
        pcb_error = None
        if not pcb_doc["pass"]:
            code = next(
                (item for item in pcb_doc["blocking_codes"] if item != "FW_PCB_CHECK_FAILED"),
                "FW_PCB_CHECK_FAILED",
            )
            pcb_error = common.FwlabError(code, "PCB/网表预检失败", details={"pcb": pcb_doc})
    except common.FwlabError as exc:
        pcb_doc = {
            "status": "fail",
            "pass": False,
            "checks": [],
            "blocking_codes": [exc.code],
            "netlist": None,
            "package_pin_verified": False,
        }
        pcb_error = exc

    # 源码缺失优先于清单缺失，便于用户先修 target.source_roots；哈希不一致
    # 则保留真实镜像/源码状态并进入 image 阶段失败。
    first_error = source_error or manifest_error or pcb_error
    ready = first_error is None
    image_failed = manifest_error is not None or source_error is not None
    return {
        "ready": ready,
        "error": first_error.as_dict() if first_error else None,
        "image": {
            "pass": manifest_error is None and source_error is None,
            "error": (manifest_error or source_error).as_dict()
            if image_failed and (manifest_error or source_error) else None,
        },
        "pcb": pcb_doc,
        "source": source_result,
        "manifest_path": manifest_path,
        "manifest_doc": validated["manifest"] if validated else None,
        "manifest_sha256": common.sha256_file(manifest_path) if manifest_path and manifest_path.is_file() else None,
        "image_set_sha256": validated["image_set_sha256"] if validated else None,
        "source_error": source_error,
        "manifest_error": manifest_error,
        "pcb_error": pcb_error,
    }


def _blocked_run_report(
    target: dict[str, Any],
    task_id: str,
    mode: str,
    info: dict[str, Any],
    error: common.FwlabError,
) -> dict[str, Any]:
    backend = target["simulation"]["backend"] if mode == "simulate" else target["flash"]["backend"]
    timeout = target["simulation"].get("timeout_s") if mode == "simulate" else None
    return report.build_report(
        target,
        task_id=task_id,
        mode=mode,
        verdict="blocked",
        executed=False,
        manifest=(info.get("manifest_doc") or {"source_set_sha256": (info.get("source") or {}).get("source_set_sha256"), "images": []}),
        manifest_sha256=info.get("manifest_sha256"),
        image_set_sha256=info.get("image_set_sha256"),
        tool={
            "name": backend,
            "version": None,
            "path_kind": "not_found",
            "command_argv": [],
            "timeout_s": timeout,
        },
        logs=[],
        checks=[],
        error=error.as_dict(),
        hardware={"present": False, "port": None, "probe": None, "chip_id": None},
        evidence_level=report.EVIDENCE_NONE,
        pcb_netlist_sha256=((info.get("pcb") or {}).get("netlist") or {}).get("sha256"),
        scope_simulated=[],
        extra={"g7_eligible": False, "pcb": info.get("pcb")},
    )


def _run_exit_code(doc: dict[str, Any]) -> int:
    if doc["verdict"] == "fail":
        code = (doc.get("error") or {}).get("code", "FW_EXEC_FAILED")
        return common.FwlabError(code, "任务失败").exit_code
    if doc["verdict"] == "blocked":
        code = (doc.get("error") or {}).get("code", "FW_HARDWARE_BLOCKED")
        return common.FwlabError(code, "任务阻断").exit_code
    if doc["verdict"] == "cancelled":
        return 6
    return 0


def _with_task_audit(doc: dict[str, Any], stale_lock: dict[str, Any] | None) -> dict[str, Any]:
    extra = dict(doc.get("extra") or {})
    extra["stale_lock_reclaimed"] = bool(stale_lock)
    if stale_lock:
        extra["stale_lock"] = stale_lock
    doc["extra"] = extra
    return doc


def _complete_run(
    project_root: Path,
    fwlab_root: Path,
    directory: Path,
    doc: dict[str, Any],
    *,
    stale_lock: dict[str, Any] | None = None,
    state: str | None = None,
) -> dict[str, Any]:
    doc = _with_task_audit(doc, stale_lock)
    if stale_lock:
        doc["stale_lock_reclaimed"] = True
    report_path = report.finalize_report(fwlab_root, doc)
    exit_code = _run_exit_code(doc)
    tasks.finish_task(fwlab_root, directory, doc, exit_code=exit_code, state=state)
    task_doc = common.read_json(directory / "task.json")
    task_id = doc["report_id"]
    return {
        "task_id": task_id,
        "state": task_doc["state"],
        "verdict": doc["verdict"],
        "executed": doc["executed"],
        "evidence_level": doc["evidence_level"],
        "g7_eligible": doc.get("g7_eligible", False),
        "report": doc,
        "report_path": report_path.relative_to(fwlab_root).as_posix(),
        "task_path": str(directory.relative_to(project_root).as_posix()),
        "fwlab_root": _relative_to_project(fwlab_root, project_root),
        "exit_code": exit_code,
    }


def _fallback_visual_report(
    target: dict[str, Any], task_id: str, error: common.FwlabError
) -> dict[str, Any]:
    verdict = "blocked" if error.exit_code == 3 else "fail"
    return report.build_report(
        target,
        task_id=task_id,
        mode="visual",
        verdict=verdict,
        executed=False,
        manifest={"source_set_sha256": None, "images": []},
        manifest_sha256=None,
        image_set_sha256=None,
        tool={"name": "visual", "version": "built-in", "path_kind": "configured",
              "command_argv": [], "timeout_s": None},
        checks=[{
            "id": "FW-VIS-INTERNAL",
            "name": "visual 任务异常兜底",
            "pass": False,
            "detail": f"{error.code}: {error.message}",
        }],
        error=error.as_dict(),
        evidence_level=report.EVIDENCE_VISUAL_ONLY,
        scope_simulated=[],
        extra={"g7_eligible": False, "extra": {
            "scenario": None,
            "visual_only": True,
            "demo_completed": False,
            "executed_external_tools": False,
            "physical_actions": False,
            "internal_error_fallback": True,
        }},
    )


def _task_args(doc: dict[str, Any], project_root: Path) -> argparse.Namespace:
    params = doc.get("params") if isinstance(doc.get("params"), dict) else {}
    mode = str(doc["mode"])
    timeout_value = doc.get("timeout_s")
    return argparse.Namespace(
        target=str(doc["target_id"]),
        mode=mode,
        wait=True,
        scenario=params.get("scenario") or doc.get("scenario"),
        work=params.get("work") or doc.get("work"),
        firmware=params.get("firmware") or doc.get("firmware"),
        netlist=params.get("netlist") or doc.get("netlist"),
        port=params.get("port") or doc.get("port"),
        probe=params.get("probe") or doc.get("probe"),
        timeout=timeout_value,
        erase_all=bool(params.get("erase_all", doc.get("erase_all", False))),
        physical_confirm=bool(params.get(
            "physical_confirm", doc.get("physical_confirm", False)
        )),
        approval_ticket=params.get("approval_ticket") or doc.get("approval_ticket"),
        project_root=str(project_root),
    )


def _task_timeout(target: dict[str, Any], mode: str, requested: int | None) -> int:
    if requested is not None:
        if not 1 <= requested <= 3600:
            raise common.FwlabError("FW_INPUT_INVALID", "--timeout 必须在 1..3600 秒")
        return requested
    if mode == "simulate":
        return int((target.get("simulation") or {}).get("timeout_s") or 90)
    if mode == "flash":
        return 120
    return 120


def _write_launch_context(
    directory: Path,
    *,
    project_root: Path,
    fwlab_root: Path,
    work_root: Path | None,
    firmware_root: Path,
) -> dict[str, Any]:
    launch = {
        "schema": "yuheng/fwlab-launch@1",
        "project_root": str(project_root.resolve(strict=True)),
        "fwlab_root": str(fwlab_root.resolve(strict=False)),
        "work_root": str(work_root.resolve(strict=False)) if work_root else None,
        "firmware_root": str(firmware_root.resolve(strict=True)),
        "created_at": common.utc_now_iso(),
    }
    common.write_json_atomic(directory / "queued-launch.json", launch)
    return launch


def _read_launch_context(
    directory: Path, project_root: Path
) -> tuple[Path, Path | None, Path]:
    path = directory / "queued-launch.json"
    launch = common.read_json(path)
    if not isinstance(launch, dict) or launch.get("schema") != "yuheng/fwlab-launch@1":
        raise common.FwlabError("FW_LAUNCH_CONTEXT_INVALID", "queued-launch.json 无效")
    root_real = project_root.resolve(strict=True)

    def checked(value: Any, field: str, *, must_exist: bool) -> Path:
        if not isinstance(value, str) or not value:
            raise common.FwlabError(
                "FW_LAUNCH_CONTEXT_INVALID", f"启动上下文缺少 {field}"
            )
        candidate = Path(value)
        if not candidate.is_absolute():
            candidate = root_real / candidate
        try:
            resolved = candidate.resolve(strict=must_exist)
            resolved.relative_to(root_real)
        except (OSError, ValueError, RuntimeError) as exc:
            raise common.FwlabError(
                "FW_PATH_UNSAFE", f"启动上下文 {field} 越出项目根或不存在"
            ) from exc
        return resolved

    fwlab_root = checked(launch.get("fwlab_root"), "fwlab_root", must_exist=False)
    firmware_root = checked(launch.get("firmware_root"), "firmware_root", must_exist=True)
    work_value = launch.get("work_root")
    work_root = checked(work_value, "work_root", must_exist=True) if work_value else None
    return fwlab_root, work_root, firmware_root


def _spawn_detached_worker(
    project_root: Path,
    fwlab_root: Path,
    task_id: str,
    token: str,
    log_path: Path,
) -> tuple[int, dict[str, Any]]:
    code_root = Path(__file__).resolve().parents[2]
    env = common.subprocess_env()
    old_pythonpath = env.get("PYTHONPATH")
    env["PYTHONPATH"] = str(code_root) + (
        os.pathsep + old_pythonpath if old_pythonpath else ""
    )
    argv = [
        sys.executable, "-u", "-m", "chain.fwlab", "_run",
        "--task", task_id, "--token", token,
        "--fwlab-root", str(fwlab_root),
        "--project-root", str(project_root), "--json",
    ]
    flags = 0
    detach_info: dict[str, Any] = {"shell": False, "argv": [
        "<redacted>" if index > 0 and argv[index - 1] == "--token" else item
        for index, item in enumerate(argv)
    ]}
    if os.name == "nt":
        flags = 0x00000008 | 0x08000000  # DETACHED_PROCESS | CREATE_NO_WINDOW
        breakaway = 0x01000000
    else:
        breakaway = 0
    common.ensure_dir(log_path.parent)
    with open(log_path, "ab") as log_handle:
        def spawn(creation_flags: int) -> subprocess.Popen:
            return subprocess.Popen(
                argv,
                cwd=str(project_root),
                stdin=subprocess.DEVNULL,
                stdout=log_handle,
                stderr=subprocess.STDOUT,
                shell=False,
                close_fds=True,
                env=env,
                creationflags=creation_flags,
                start_new_session=(os.name != "nt"),
            )

        if os.name == "nt":
            try:
                process = spawn(flags | breakaway)
                detach_info["breakaway"] = True
            except OSError as exc:
                detach_info["breakaway"] = False
                detach_info["breakaway_error"] = str(exc)
                process = spawn(flags)
        else:
            process = spawn(0)
    detach_info["fallback_plain_detached"] = bool(
        os.name == "nt" and not detach_info.get("breakaway")
    )
    return int(process.pid), detach_info


def command_run(args: argparse.Namespace) -> dict[str, Any]:
    if args.scenario and args.mode != "visual":
        raise common.FwlabError("FW_INPUT_INVALID", "--scenario 仅允许用于 visual")
    if args.mode == "flash" and not args.physical_confirm:
        raise common.FwlabError(
            "FW_PHYSICAL_CONFIRM_REQUIRED",
            "真实 flash 必须 physical_confirm=true，并通过一次性审批",
            exit_code=2,
        )
    project_root, target, work_root, firmware_root = _resolve_context(args)
    fwlab_root = _fwlab_root(project_root, work_root, firmware_root)
    timeout_s = _task_timeout(target, args.mode, getattr(args, "timeout", None))
    task_id = tasks.new_task_id()
    lock, stale = tasks.acquire_lock(fwlab_root, task_id, pid=os.getpid())
    try:
        params = {
            "work": args.work,
            "firmware": args.firmware,
            "netlist": args.netlist,
            "port": args.port,
            "probe": args.probe,
            "scenario": args.scenario,
            "erase_all": bool(getattr(args, "erase_all", False)),
            "physical_confirm": bool(args.physical_confirm),
            "approval_ticket": getattr(args, "approval_ticket", None),
        }
        task_id, directory, task_doc = tasks.allocate_task(
            fwlab_root, target["id"], args.mode,
            task_id=task_id, params=params, timeout_s=timeout_s,
        )
        if stale:
            task_doc = tasks.update_task(
                directory, stale_lock_reclaimed=True, stale_lock=stale
            )
        tasks.assert_no_active_target(
            fwlab_root, target["id"], exclude_task_id=task_id
        )
        if getattr(args, "wait", False):
            args.wait = True
            return _execute_allocated(
                args,
                project_root=project_root,
                target=target,
                work_root=work_root,
                firmware_root=firmware_root,
                fwlab_root=fwlab_root,
                task_id=task_id,
                directory=directory,
                stale_lock=stale,
            )

        log_path = directory / "logs" / "worker.log"
        try:
            _write_launch_context(
                directory,
                project_root=project_root,
                fwlab_root=fwlab_root,
                work_root=work_root,
                firmware_root=firmware_root,
            )
            pid, detach = _spawn_detached_worker(
                project_root, fwlab_root, task_id,
                task_doc["worker_token"], log_path,
            )
            tasks.update_task(directory, pid=pid, detach=detach)
            tasks.transfer_lock_pid(fwlab_root, task_id, pid)
        except Exception as exc:
            error = exc if isinstance(exc, common.FwlabError) else common.FwlabError(
                "FW_EXEC_FAILED", f"无法启动后台任务: {type(exc).__name__}: {exc}",
                exit_code=5,
            )
            try:
                doc = _fallback_visual_report(target, task_id, error) if args.mode == "visual" \
                    else _blocked_run_report(target, task_id, args.mode, {}, error)
                doc["executed"] = False
                _complete_run(project_root, fwlab_root, directory, doc, stale_lock=stale)
            except Exception:
                tasks.update_task(
                    directory, state="failed", stage="finished",
                    finished_at=common.utc_now_iso(), exit_code=error.exit_code,
                    error=error.as_dict(), progress_note="后台启动失败",
                )
            raise error from exc
        return {
            "task_id": task_id,
            "state": "queued",
            "target_id": target["id"],
            "mode": args.mode,
            "started": True,
            "wait": False,
            "pid": pid,
            "timeout_s": timeout_s,
            "status": f"python -m chain.fwlab status --task-id {task_id} --json",
            "log": f"python -m chain.fwlab log --task-id {task_id} --offset 0 --json",
            "report_path": f"tasks/{task_id}/report.json",
            "stale_lock_reclaimed": bool(stale),
        }
    finally:
        # --wait 在 _execute_allocated 内释放；后台启动成功后锁属于 worker。
        if getattr(args, "wait", False):
            tasks.release_lock(fwlab_root, task_id)
        elif "pid" not in locals():
            tasks.release_lock(fwlab_root, task_id)


def _fail_worker_before_lock(
    project_root: Path,
    fwlab_root: Path,
    directory: Path,
    task_id: str,
    error: common.FwlabError,
) -> dict[str, Any]:
    """worker 在锁前无法解析上下文时，也尽量写 failed 终态和报告。"""
    try:
        doc = common.read_json(directory / "task.json")
        target = profiles.get_target(str(doc["target_id"]), project_root=project_root)
        mode = str(doc.get("mode") or "visual")
        report_doc = _minimal_terminal_report(target, task_id, mode, error, "blocked")
        return _complete_run(
            project_root, fwlab_root, directory, report_doc, state="failed"
        )
    except Exception:
        try:
            tasks.update_task(
                directory, state="failed", stage="finished", progress=100,
                finished_at=common.utc_now_iso(), exit_code=error.exit_code,
                error=error.as_dict(),
                progress_note=f"worker 启动上下文失败: {error.code}",
                pid=os.getpid(),
            )
        except Exception:
            pass
        raise error


def command_run_worker(args: argparse.Namespace) -> dict[str, Any]:
    project_root = profiles.resolve_project_root(args.project_root)
    # _run 的 task id/token 先定位唯一任务根；不接受目标、命令或任意可执行文件。
    task_id = args.task
    if not isinstance(task_id, str) or not task_id.startswith("fw-"):
        raise common.FwlabError("FW_INPUT_INVALID", "非法 task id")
    explicit_root = getattr(args, "fwlab_root", None)
    if explicit_root:
        candidate = Path(explicit_root)
        if not candidate.is_absolute():
            candidate = project_root / candidate
        try:
            fwlab_root = candidate.resolve(strict=True)
            fwlab_root.relative_to(project_root)
            directory = tasks.task_dir(fwlab_root, task_id)
            if not (directory / "task.json").is_file():
                raise common.FwlabError("FW_INPUT_MISSING", "指定任务根中找不到 task.json")
        except (OSError, ValueError, RuntimeError) as exc:
            raise common.FwlabError("FW_PATH_UNSAFE", "fwlab-root 越出项目根或不存在") from exc
    else:
        # 兼容没有启动文件的旧任务；新任务一律使用显式 fwlab_root。
        candidates = _find_task_roots(project_root, task_id)
        if len(candidates) != 1:
            raise common.FwlabError(
                "FW_INPUT_MISSING",
                f"无法唯一定位任务 {task_id}（找到 {len(candidates)} 个 fwlab 根）",
            )
        fwlab_root = candidates[0]
        directory = tasks.task_dir(fwlab_root, task_id)
    doc, directory = tasks.get_task(fwlab_root, task_id)
    if not tasks.worker_token_valid(doc, args.token):
        raise common.FwlabError("FW_LOCKED", "worker token 无效", exit_code=6)
    if tasks.is_terminal(doc):
        return {"task_id": task_id, "state": doc["state"], "already_terminal": True}

    try:
        launch_fwlab_root, launch_work_root, launch_firmware_root = _read_launch_context(
            directory, project_root
        )
        if launch_fwlab_root != fwlab_root.resolve(strict=False):
            raise common.FwlabError("FW_LAUNCH_CONTEXT_INVALID", "fwlab_root 与启动上下文不一致")
        task_args = _task_args(doc, project_root)
        target = profiles.get_target(task_args.target, project_root=project_root)
        # 以启动文件中已解析的路径为准，不再根据原始相对字符串重新猜测。
        work_root = launch_work_root
        firmware_root = launch_firmware_root
        if work_root is not None:
            task_args.work = work_root.as_posix()
        task_args.firmware = firmware_root.as_posix()
    except Exception as exc:
        error = exc if isinstance(exc, common.FwlabError) else common.FwlabError(
            "FW_LAUNCH_CONTEXT_INVALID", f"{type(exc).__name__}: {exc}", exit_code=2
        )
        error.details.setdefault("task_id", task_id)
        return _fail_worker_before_lock(
            project_root, fwlab_root, directory, task_id, error
        )

    lock, stale = tasks.acquire_lock(fwlab_root, task_id, pid=os.getpid())
    if stale is None and doc.get("stale_lock_reclaimed"):
        stale = doc.get("stale_lock")
    elif stale is not None:
        tasks.update_task(directory, stale_lock_reclaimed=True, stale_lock=stale)
    try:
        return _execute_allocated(
            task_args,
            project_root=project_root,
            target=target,
            work_root=work_root,
            firmware_root=firmware_root,
            fwlab_root=fwlab_root,
            task_id=task_id,
            directory=directory,
            stale_lock=stale,
        )
    finally:
        tasks.release_lock(fwlab_root, task_id)


def _find_task_roots(project_root: Path, task_id: str) -> list[Path]:
    roots: list[Path] = []
    work = project_root / "work"
    if work.is_dir():
        for child in work.iterdir():
            candidate = child / "firmware" / "fwlab"
            if child.is_dir() and (candidate / "tasks" / task_id / "task.json").is_file():
                roots.append(candidate.resolve())
    direct = project_root / "firmware" / "fwlab"
    if (direct / "tasks" / task_id / "task.json").is_file():
        roots.append(direct.resolve())
    return sorted(set(roots))


def _minimal_terminal_report(
    target: dict[str, Any],
    task_id: str,
    mode: str,
    error: common.FwlabError,
    verdict: str,
) -> dict[str, Any]:
    backend = "visual" if mode == "visual" else (
        target["simulation"]["backend"] if mode == "simulate"
        else target["flash"]["backend"]
    )
    return report.build_report(
        target,
        task_id=task_id,
        mode=mode,
        verdict=verdict,
        executed=False,
        manifest={"source_set_sha256": None, "images": []},
        manifest_sha256=None,
        image_set_sha256=None,
        tool={
            "name": backend,
            "version": "built-in" if mode == "visual" else None,
            "path_kind": "configured" if mode == "visual" else "not_found",
            "command_argv": [],
            "timeout_s": None,
        },
        checks=[],
        error=error.as_dict(),
        evidence_level=(
            report.EVIDENCE_VISUAL_ONLY if mode == "visual" else report.EVIDENCE_NONE
        ),
        scope_simulated=[],
        extra={
            "g7_eligible": False,
            "extra": {"terminal_fallback": True, "visual_only": mode == "visual"},
        },
    )


def _execute_allocated(
    args: argparse.Namespace,
    *,
    project_root: Path,
    target: dict[str, Any],
    work_root: Path | None,
    firmware_root: Path,
    fwlab_root: Path,
    task_id: str,
    directory: Path,
    stale_lock: dict[str, Any] | None,
    runner_factory: Callable[..., dict[str, Any]] | None = None,
) -> dict[str, Any]:
    """执行已获锁、已分配的任务；任何异常都尽力写终态报告。"""
    timeout_s = _task_timeout(target, args.mode, getattr(args, "timeout", None))
    watcher = runner_base.RunWatcher(directory, timeout_s=timeout_s)
    try:
        if stale_lock is None:
            current_doc = common.read_json(directory / "task.json")
            if current_doc.get("stale_lock_reclaimed"):
                stale_lock = current_doc.get("stale_lock") or {
                    "reclaimed": True,
                    "note": "启动时记录了僵死锁回收",
                }
        tasks.mark_running(directory, stage="prepare", note="准备真实只读预检")
        watcher.start()
        watcher.check_stage()
        if runner_factory is not None:
            doc = runner_factory(
                args=args,
                project_root=project_root,
                target=target,
                work_root=work_root,
                firmware_root=firmware_root,
                fwlab_root=fwlab_root,
                task_id=task_id,
                directory=directory,
                watcher=watcher,
            )
        else:
            doc = _run_allocated(
                args,
                project_root=project_root,
                target=target,
                work_root=work_root,
                firmware_root=firmware_root,
                fwlab_root=fwlab_root,
                task_id=task_id,
                directory=directory,
                watcher=watcher,
            )
        # 即使 runner 正常返回，只要已过截止时间或收到取消，也不能写成 pass。
        watcher.check_stage()
        return _complete_run(
            project_root, fwlab_root, directory, doc, stale_lock=stale_lock
        )
    except Exception as exc:
        watcher._read_requests()
        timed_out = watcher.timed_out.is_set() or isinstance(exc, runner_base.TaskTimeout)
        cancelled = watcher.cancel_event.is_set() or isinstance(exc, runner_base.TaskCancelled)
        if timed_out:
            error = common.FwlabError(
                "FW_TIMEOUT", f"任务超过 {timeout_s} 秒，已终止", exit_code=5,
                details={"kill": watcher.kill_info},
            )
            verdict, state = "fail", "timed_out"
        elif cancelled:
            error = common.FwlabError(
                "FW_CANCELLED", "任务已取消", exit_code=6,
                details={"kill": watcher.kill_info},
            )
            verdict, state = "cancelled", "cancelled"
        else:
            error = exc if isinstance(exc, common.FwlabError) else common.FwlabError(
                "FW_INTERNAL_ERROR", f"{type(exc).__name__}: {exc}", exit_code=5
            )
            verdict = "blocked" if error.exit_code == 3 else "fail"
            state = "failed"
        error.details["task_id"] = task_id
        try:
            if args.mode == "visual" and not timed_out and not cancelled:
                doc = _fallback_visual_report(target, task_id, error)
            else:
                doc = _minimal_terminal_report(target, task_id, args.mode, error, verdict)
            return _complete_run(
                project_root, fwlab_root, directory, doc,
                stale_lock=stale_lock, state=state,
            )
        except Exception as report_exc:
            error.details["report_finalize_error"] = str(report_exc)
            try:
                tasks.update_task(
                    directory, state=state, stage="finished",
                    progress=100, finished_at=common.utc_now_iso(),
                    exit_code=error.exit_code, error=error.as_dict(),
                    progress_note=f"任务终态报告失败: {error.code}",
                )
            except Exception:
                pass
            raise error from exc
    finally:
        watcher.stop()


FLASH_TICKET_PARAM_KEYS = (
    "target", "mode", "work", "firmware", "netlist", "port", "probe",
    "erase_all", "physical_confirm", "_fwlab_image_set",
)


def _canonical_flash_ticket_bytes(ticket_id: str, ticket: dict[str, Any]) -> bytes:
    """Rust/Python 共用的确定性签名编码：排序参数 + 长度前缀字段。"""
    params = ticket.get("params") if isinstance(ticket.get("params"), dict) else {}
    rows = []
    for key in sorted(FLASH_TICKET_PARAM_KEYS):
        value = params.get(key)
        if isinstance(value, bool):
            encoded = "true" if value else "false"
        elif value is None or value == "":
            encoded = "null"
        else:
            encoded = str(value)
        rows.append(f"{key}={encoded}")
    expires_value = ticket.get("expires_at")
    if isinstance(expires_value, float) and expires_value.is_integer():
        expires_value = int(expires_value)
    fields = [
        ("ticket_id", ticket_id),
        ("target_id", ticket.get("target_id")),
        ("mode", ticket.get("mode")),
        ("approval_id", ticket.get("approval_id")),
        ("digest", ticket.get("digest")),
        ("expires_at", expires_value),
        ("params", "\n".join(rows)),
    ]
    parts = []
    for key, value in fields:
        raw = str(value if value is not None else "").encode("utf-8")
        parts.append(key.encode("ascii") + b":" + str(len(raw)).encode("ascii") + b"\n" + raw + b"\n")
    return b"".join(parts)


def _current_validated_image_set(
    project_root: Path,
    target: dict[str, Any],
    fwlab_root: Path,
) -> str:
    """flash 审批/执行前独立重算正式 manifest + 实际镜像，不信 prepare 缓存。"""
    firmware_root = fwlab_root.parent
    manifest_path = images.resolve_manifest_path(
        target, project_root, None, firmware_root, for_write=False
    )
    manifest_doc = common.read_json(manifest_path)
    # 真实烧录要求镜像实际存在且哈希匹配；源码是否变化由后续 prepare/run
    # 再判定，这里只绑定即将写入的镜像集合。
    validated = images.validate_manifest(
        target, manifest_doc, firmware_root, check_files=True
    )
    return str(validated["image_set_sha256"])


def _consume_flash_approval(
    args: argparse.Namespace,
    project_root: Path,
    target: dict[str, Any],
    fwlab_root: Path,
    task_id: str,
    *,
    consume: bool = True,
) -> None:
    """校验并消费内核签发的一次性 flash 授权文件。

    ticket 只能位于 ``<fwlab-root>/approvals/<id>.json``，id 使用严格字符集；
    文件内含 HMAC、过期时间、target/mode/任务参数摘要与 task_id。直接构造
    CLI 参数无法伪造签名，重放会因 consumed_at 已存在而被拒绝。
    """
    ticket_id = getattr(args, "approval_ticket", None)
    if not ticket_id:
        raise common.FwlabError(
            "FW_APPROVAL_REQUIRED",
            "真实 flash 需要内核一次性审批 ticket；仅 physical_confirm 不足",
            exit_code=6,
        )
    import hmac
    import hashlib

    if not isinstance(ticket_id, str) or not all(
        c.isalnum() or c in "._-" for c in ticket_id
    ) or len(ticket_id) > 128 or ".." in ticket_id:
        raise common.FwlabError("FW_APPROVAL_INVALID", "approval ticket id 非法", exit_code=6)
    path = common.resolve_inside(fwlab_root, f"approvals/{ticket_id}.json")
    ticket = common.read_json(path)
    if not isinstance(ticket, dict) or ticket.get("tool") != "fwlab.run":
        raise common.FwlabError("FW_APPROVAL_INVALID", "approval ticket 结构非法", exit_code=6)
    secret_path = project_root / ".yuheng" / "fwlab-approval.key"
    try:
        secret = secret_path.read_bytes()
    except OSError as exc:
        raise common.FwlabError(
            "FW_APPROVAL_INVALID", "本机 fwlab approval 签名密钥不可用", exit_code=6
        ) from exc
    if ticket.get("ticket_id") != ticket_id:
        raise common.FwlabError("FW_APPROVAL_INVALID", "ticket_id 与文件名不一致", exit_code=6)
    expires_value = ticket.get("expires_at")
    if not isinstance(expires_value, (int, float)) or isinstance(expires_value, bool):
        raise common.FwlabError("FW_APPROVAL_INVALID", "approval ticket 过期时间非法", exit_code=6)
    expected = hmac.new(
        secret,
        _canonical_flash_ticket_bytes(ticket_id, ticket),
        hashlib.sha256,
    ).hexdigest()
    if not hmac.compare_digest(expected, str(ticket.get("signature") or "")):
        raise common.FwlabError("FW_APPROVAL_INVALID", "approval ticket 签名无效", exit_code=6)
    if time.time() > float(expires_value):
        raise common.FwlabError("FW_APPROVAL_EXPIRED", "approval ticket 已过期", exit_code=6)
    if ticket.get("consumed_at"):
        raise common.FwlabError("FW_APPROVAL_USED", "approval ticket 已消费，不能重放", exit_code=6)
    if ticket.get("target_id") != target["id"] or ticket.get("mode") != "flash":
        raise common.FwlabError("FW_APPROVAL_MISMATCH", "approval ticket 与 target/mode 不匹配", exit_code=6)
    bound = ticket.get("params") if isinstance(ticket.get("params"), dict) else {}
    current = {
        "target": target["id"],
        "mode": "flash",
        "work": args.work,
        "firmware": args.firmware,
        "netlist": args.netlist,
        "port": args.port,
        "probe": args.probe,
        "erase_all": bool(getattr(args, "erase_all", False)),
        "physical_confirm": True,
    }
    try:
        current_image_set = _current_validated_image_set(project_root, target, fwlab_root)
    except common.FwlabError as exc:
        raise common.FwlabError(
            "FW_APPROVAL_MISMATCH",
            f"flash 审批无法绑定当前有效镜像集合: {exc.code}: {exc.message}",
            exit_code=6,
        ) from exc
    current["_fwlab_image_set"] = current_image_set
    for key, value in current.items():
        expected_value = bound.get(key)
        if isinstance(value, bool):
            same = bool(expected_value) is value
        elif key in ("work", "firmware", "netlist"):
            if not value and not expected_value:
                same = True
            elif not value or not expected_value:
                same = False
            else:
                try:
                    left = Path(str(value))
                    right = Path(str(expected_value))
                    if not left.is_absolute():
                        left = project_root / left
                    if not right.is_absolute():
                        right = project_root / right
                    left_resolved = left.resolve(strict=False)
                    right_resolved = right.resolve(strict=False)
                    left_resolved.relative_to(project_root)
                    right_resolved.relative_to(project_root)
                    same = left_resolved == right_resolved
                except (OSError, ValueError, RuntimeError):
                    same = False
        else:
            same = (expected_value or None) == (value or None)
        if not same:
            raise common.FwlabError(
                "FW_APPROVAL_MISMATCH", f"approval ticket 参数不匹配: {key}", exit_code=6
            )
    if not consume:
        # 只读校验用于“缺少端口/不支持 erase_all”等执行前阻断：参数必须
        # 已获有效审批，但不能让用户为一个根本不会启动的操作损失 ticket。
        return
    # 原子消费：先把 consumed_at 写入独立 claim 文件，再更新 ticket。
    claim = path.with_suffix(".claim")
    try:
        fd = os.open(claim, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(task_id)
    except FileExistsError as exc:
        raise common.FwlabError("FW_APPROVAL_USED", "approval ticket 正在被消费或已使用", exit_code=6) from exc
    ticket["consumed_at"] = common.utc_now_iso()
    ticket["task_id"] = task_id
    common.write_json_atomic(path, ticket)


def _run_allocated(
    args: argparse.Namespace,
    *,
    project_root: Path,
    target: dict[str, Any],
    work_root: Path | None,
    firmware_root: Path,
    fwlab_root: Path,
    task_id: str,
    directory: Path,
    watcher: runner_base.RunWatcher | None = None,
) -> dict[str, Any]:
    if args.mode == "flash":
        if not getattr(args, "physical_confirm", False):
            raise common.FwlabError(
                "FW_PHYSICAL_CONFIRM_REQUIRED",
                "真实 flash 必须显式 physical_confirm=true 且通过一次性审批",
                exit_code=2,
            )
        # 封装脚号/网表/源码/镜像等执行条件先于授权消费检查，避免明显
        # 不可执行的任务白白消耗一次性审批。
        flash_config = target.get("flash") or {}
        if flash_config.get("requires_package_pin_check"):
            if flash_config.get("backend") == "openocd":
                try:
                    pinmap = openocd_real.validate_datasheet_pinmap(target, firmware_root)
                except common.FwlabError as exc:
                    info = _prepare_for_run(
                        project_root, target, work_root, firmware_root, args.netlist
                    )
                    doc = _blocked_run_report(target, task_id, args.mode, info, exc)
                    tasks.set_stage(
                        directory, state="collecting", stage="collect", progress=100,
                        note="datasheet_pinmap 未通过；审批未消费",
                    )
                    return doc
            elif not flash_config.get("package_pin_verified"):
                error = common.FwlabError(
                    "FW_PACKAGE_PIN_UNVERIFIED",
                    "数据手册封装脚号/SWD/USART 复用尚未逐条核对，禁止真实烧录",
                    details={"package_pin_verified": False},
                )
                info = _prepare_for_run(
                    project_root, target, work_root, firmware_root, args.netlist
                )
                doc = _blocked_run_report(target, task_id, args.mode, info, error)
                tasks.set_stage(
                    directory, state="collecting", stage="collect", progress=100,
                    note="保存真实烧录前置阻断",
                )
                return doc
        # 不依赖 UI/Rust 单独把关：直接调用 Python 也必须出示内核签发的
        # 一次性 ticket。ticket 绑定规范化参数，且在任务启动时原子消费。
        # erase_all 在 command_run 入口已被明确拒绝；worker 仍需防止伪造
        # task.json 绕过入口，这里在消费 ticket 前再次阻断。
        if getattr(args, "erase_all", False) and flash_config.get("backend") == "esptool":
            _consume_flash_approval(
                args, project_root, target, fwlab_root, task_id, consume=False
            )
            raise common.FwlabError(
                "FW_TOOL_UNSUPPORTED", "esptool erase_all 未实现；未消费审批或执行擦写"
            )
        if (target["mcu"]["part"] == "ESP32-S3"
                and flash_config.get("backend") == "esptool" and not args.port):
            _consume_flash_approval(
                args, project_root, target, fwlab_root, task_id, consume=False
            )
            info = _prepare_for_run(project_root, target, work_root, firmware_root, args.netlist)
            error = common.FwlabError(
                "FW_PORT_NOT_FOUND",
                "必须显式选择本次扫描得到的 COM 端口；不会自动选第一个端口，未连接硬件或核销审批",
            )
            doc = _blocked_run_report(target, task_id, args.mode, info, error)
            tasks.set_stage(
                directory, state="collecting", stage="collect", progress=100,
                note="缺少显式端口；审批未消费",
            )
            return doc
        if (flash_config.get("backend") == "openocd"
                and flash_config.get("requires_package_pin_check")):
            try:
                openocd_real.validate_probe(target, args.probe)
                esp32_tools.validate_port(args.port)
            except common.FwlabError as exc:
                info = _prepare_for_run(
                    project_root, target, work_root, firmware_root, args.netlist
                )
                doc = _blocked_run_report(target, task_id, args.mode, info, exc)
                tasks.set_stage(
                    directory, state="collecting", stage="collect", progress=100,
                    note="probe/UART 未显式选择；审批未消费",
                )
                return doc
        _consume_flash_approval(args, project_root, target, fwlab_root, task_id)
    tasks.set_stage(
        directory, state="preparing", stage="image", progress=15,
        note="校验已有镜像清单、源码集与实际镜像",
    )
    if watcher:
        watcher.check_stage()
    info = _prepare_for_run(
        project_root, target, work_root, firmware_root, args.netlist
    )
    if watcher:
        watcher.check_stage()

    if args.mode == "visual":
        if info["manifest_doc"] is not None:
            manifest = info["manifest_doc"]
        else:
            manifest = {
                "source_set_sha256": (info.get("source") or {}).get("source_set_sha256"),
                "images": [],
            }
        manifest_sha = info.get("manifest_sha256")
        image_set = info.get("image_set_sha256")
        if manifest_sha is None or image_set is None:
            # 未执行且输入缺失的 blocked visual 允许 null；runner 只在该情形接受。
            if info["manifest_error"] is not None:
                missing = info["manifest_error"]
            elif info["source_error"] is not None:
                missing = info["source_error"]
            else:
                missing = common.FwlabError("FW_IMAGE_MANIFEST_MISSING", "镜像清单不可用")
            manifest_sha = manifest_sha  # remains None
            image_set = image_set
            precheck = dict(info)
            precheck["ready"] = False
            precheck["error"] = missing.as_dict()
            # 使用确定性的 64 位占位会伪造完整性，因此扩展 runner 接受 None；
            # report 构建器仅对 blocked/executed=false 放行。
            doc = visual.run_visual(
                directory, target,
                {"manifest": manifest, "manifest_sha256": manifest_sha,
                 "image_set_sha256": image_set},
                precheck, scenario=args.scenario, allow_missing_hashes=True,
                cancel_event=watcher.cancel_event if watcher else None,
            )
        else:
            doc = visual.run_visual(
                directory,
                target,
                {
                    "manifest": manifest,
                    "manifest_sha256": manifest_sha,
                    "image_set_sha256": image_set,
                },
                info,
                scenario=args.scenario,
                cancel_event=watcher.cancel_event if watcher else None,
            )
        if watcher and watcher.cancel_event.is_set():
            raise runner_base.TaskCancelled("visual 已取消")
        tasks.set_stage(
            directory, state="collecting", stage="collect", progress=100,
            note="收集 visual 日志并写报告",
        )
    else:
        manifest_info = {
            "manifest_doc": info.get("manifest_doc"),
            "manifest_sha256": info.get("manifest_sha256"),
            "image_set_sha256": info.get("image_set_sha256"),
        }
        if args.mode == "flash":
            flash = target.get("flash") or {}
            if flash.get("requires_package_pin_check"):
                if flash.get("backend") == "openocd":
                    try:
                        openocd_real.validate_datasheet_pinmap(target, firmware_root)
                        error = None
                    except common.FwlabError as exc:
                        error = exc
                elif not flash.get("package_pin_verified"):
                    error = common.FwlabError(
                        "FW_PACKAGE_PIN_UNVERIFIED",
                        "数据手册封装脚号/SWD/USART 复用尚未逐条核对，禁止真实烧录",
                        details={"package_pin_verified": False},
                    )
                else:
                    error = None
            else:
                error = None
            if error is not None:
                pass
            elif info["pcb_error"] is not None:
                error = info["pcb_error"]
            elif info["source_error"] is not None:
                error = info["source_error"]
            elif info["manifest_error"] is not None:
                error = info["manifest_error"]
            elif getattr(args, "erase_all", False) and flash.get("backend") == "esptool":
                error = common.FwlabError(
                    "FW_TOOL_UNSUPPORTED", "esptool erase_all 未实现；未执行擦除或写入"
                )
            elif flash.get("backend") == "esptool" and target["mcu"]["part"] == "ESP32-S3":
                tasks.set_stage(
                    directory, state="running", stage="starting", progress=30,
                    note="进入 esptool 真实执行阶段",
                )
                doc = esptool_real.execute_flash(
                    task_dir=directory,
                    target=target,
                    manifest_info=manifest_info,
                    firmware_root=firmware_root,
                    port=args.port,
                    probe=args.probe,
                    erase_all=bool(getattr(args, "erase_all", False)),
                    watcher=watcher or runner_base.RunWatcher(directory, timeout_s=120),
                )
                return doc
            elif flash.get("backend") == "openocd":
                tasks.set_stage(
                    directory, state="running", stage="starting", progress=30,
                    note="进入 OpenOCD STM32F405 真实执行阶段",
                )
                doc = openocd_real.execute_flash(
                    task_dir=directory, target=target, manifest_info=manifest_info,
                    firmware_root=firmware_root, port=args.port, probe=args.probe,
                    erase_all=bool(getattr(args, "erase_all", False)),
                    watcher=watcher or runner_base.RunWatcher(directory, timeout_s=120),
                )
                return doc
            elif not args.port and flash.get("backend") == "esptool":
                error = common.FwlabError("FW_PORT_NOT_FOUND", "真实 esptool 烧录必须显式指定 --port")
            else:
                error = common.FwlabError(
                    "FW_BACKEND_UNAVAILABLE", "该 target 的真实烧录后端尚未实现；未执行任何写入"
                )
        else:
            simulation = target.get("simulation") or {}
            platform_rel = simulation.get("platform")
            if platform_rel:
                platform_path = common.resolve_inside(project_root, platform_rel)
            else:
                platform_path = None
            if (simulation.get("backend") == "renode"
                  and "platform_verified" in simulation
                  and simulation.get("platform_verified") is not True):
                error = common.FwlabError(
                    "FW_PLATFORM_UNVERIFIED",
                    "Renode F405 平台尚未在真实安装版本上验证；不执行未实测脚本，也不以 visual 替代",
                    details={"platform_verified": False},
                )
            elif info["source_error"] is not None:
                error = info["source_error"]
            elif info["manifest_error"] is not None:
                error = info["manifest_error"]
            elif platform_rel and not platform_path.is_file():
                error = common.FwlabError(
                    "FW_TOOL_MISSING", f"仿真平台脚本尚未提供: {platform_rel}"
                )
            elif simulation.get("backend") == "qemu" and target["mcu"]["part"] == "ESP32-S3":
                tasks.set_stage(
                    directory, state="running", stage="starting", progress=30,
                    note="进入 QEMU ESP32-S3 执行阶段",
                )
                active_watcher = watcher or runner_base.RunWatcher(directory, timeout_s=90)
                doc = qemu_esp32s3.execute_qemu(
                    task_dir=directory,
                    target=target,
                    manifest_info=manifest_info,
                    firmware_root=firmware_root,
                    watcher=active_watcher,
                    timeout_s=_task_timeout(target, "simulate", getattr(args, "timeout", None)),
                )
                return doc
            elif simulation.get("backend") == "renode" and target["mcu"]["part"] == "STM32F405RGT6":
                tasks.set_stage(
                    directory, state="running", stage="starting", progress=30,
                    note="进入 Renode STM32F405 执行阶段",
                )
                doc = renode_stm32.execute_renode(
                    task_dir=directory, target=target, manifest_info=manifest_info,
                    firmware_root=firmware_root, project_root=project_root,
                    watcher=watcher or runner_base.RunWatcher(directory, timeout_s=90),
                    timeout_s=_task_timeout(target, "simulate", getattr(args, "timeout", None)),
                )
                return doc
            else:
                error = common.FwlabError(
                    "FW_BACKEND_UNAVAILABLE", "该 target 的指令仿真后端尚未实现；不会 fallback 为 visual"
                )
        doc = _blocked_run_report(target, task_id, args.mode, info, error)
        tasks.set_stage(
            directory, state="collecting", stage="collect", progress=100,
            note="保存阻断原因与报告",
        )

    return doc


def _fwlab_root_for_optional_context(args: argparse.Namespace) -> Path:
    project_root = profiles.resolve_project_root(args.project_root)
    work_value = getattr(args, "work", None)
    firmware_value = getattr(args, "firmware", None)
    work_root = profiles.resolve_work_root(project_root, work_value) if work_value else None
    firmware_root = profiles.resolve_firmware_root(
        project_root, firmware_value, work_root=work_root
    ) if firmware_value or work_root is not None else None
    if work_root is not None:
        candidate = work_root / "firmware" / "fwlab"
    elif firmware_root is not None:
        candidate = firmware_root / "fwlab"
    else:
        work_root = profiles.resolve_work_root(project_root, None)
        candidate = work_root / "firmware" / "fwlab"
    root = candidate.resolve(strict=False)
    try:
        root.relative_to(project_root)
    except ValueError as exc:
        raise common.FwlabError("FW_PATH_UNSAFE", "fwlab 根越出项目根") from exc
    return root


def _public_task_doc(doc: dict[str, Any]) -> dict[str, Any]:
    data = dict(doc)
    # worker_token 只用于分离进程证明 _run 归属；approval_ticket 是敏感
    # 一次性凭证。状态/工具读取不得把它们回传给浏览器或模型。
    data.pop("worker_token", None)
    data.pop("approval_ticket", None)
    params = data.get("params")
    if isinstance(params, dict):
        params = dict(params)
        params.pop("approval_ticket", None)
        data["params"] = params
    detach = data.get("detach")
    if isinstance(detach, dict):
        detach = dict(detach)
        argv = detach.get("argv")
        if isinstance(argv, list):
            # 同时隐藏 --token 标志后的值；标志本身可保留用于审计。
            for index, item in enumerate(argv):
                if index > 0 and argv[index - 1] == "--token":
                    argv[index] = "<redacted>"
            detach["argv"] = argv
        data["detach"] = detach
    return data


def command_status(args: argparse.Namespace) -> dict[str, Any]:
    root = _fwlab_root_for_optional_context(args)
    doc, directory = tasks.latest_task(
        root, task_id=args.task_id, target_id=args.target
    )
    data = _public_task_doc(doc)
    pid = int(doc.get("pid") or 0)
    data["process_alive"] = tasks.pid_alive(pid) if pid else False
    data["stale_active"] = bool(
        doc.get("state") in tasks.ACTIVE_STATES and pid and not data["process_alive"]
    )
    data["task_path"] = f"tasks/{directory.name}"
    data["report_available"] = (directory / "report.json").is_file()
    data["log_available"] = (directory / "logs" / "worker.log").is_file()
    data["fwlab_root"] = _relative_to_project(root, profiles.resolve_project_root(args.project_root))
    return data


def command_log(args: argparse.Namespace) -> dict[str, Any]:
    root = _fwlab_root_for_optional_context(args)
    return tasks.read_log(
        root,
        args.task_id,
        offset=args.offset,
        limit=args.limit,
        name=args.file,
    )


def command_cancel(args: argparse.Namespace) -> dict[str, Any]:
    root = _fwlab_root_for_optional_context(args)
    doc = tasks.request_cancel(root, args.task_id)
    return {
        "task_id": args.task_id,
        "state": doc.get("state"),
        "cancel_requested": doc.get("cancel_requested"),
        "note": "已写取消请求；runner 每 200ms 检查，5 秒未退出才终止保存的进程树根 pid",
    }


def command_report(args: argparse.Namespace) -> dict[str, Any]:
    if not args.target and not args.task_id:
        raise common.FwlabError(
            "FW_INPUT_INVALID", "report 需要 --target 或 --task-id 至少一个"
        )
    project_root = profiles.resolve_project_root(args.project_root)
    work_root = profiles.resolve_work_root(project_root, args.work) if args.work else None
    firmware_root = profiles.resolve_firmware_root(
        project_root, args.firmware, work_root=work_root
    ) if args.firmware or work_root is not None else None

    if work_root is not None:
        fwlab_root = work_root / "firmware" / "fwlab"
    elif firmware_root is not None:
        fwlab_root = firmware_root / "fwlab"
    else:
        # 仅 task-id 时也允许自动发现唯一 work；没有 work 则给出明确缺失错误。
        work_root = profiles.resolve_work_root(project_root, None)
        fwlab_root = work_root / "firmware" / "fwlab"
    fwlab_root = fwlab_root.resolve(strict=False)
    try:
        fwlab_root.relative_to(project_root)
    except ValueError as exc:
        raise common.FwlabError("FW_PATH_UNSAFE", "fwlab 根越出项目根") from exc

    if args.task_id:
        doc, path = report.read_task_report(fwlab_root, args.task_id)
        if args.target and doc["target"]["id"] != args.target:
            raise common.FwlabError(
                "FW_INPUT_INVALID",
                f"--target={args.target!r} 与报告 target={doc['target']['id']!r} 不一致",
            )
        summary = None
    else:
        doc, path, summary = report.read_latest_report(fwlab_root, args.target)

    data = {
        "report": doc,
        "report_path": path.relative_to(fwlab_root).as_posix(),
        "report_sha256": common.sha256_file(path),
        "fwlab_root": _relative_to_project(fwlab_root, project_root),
    }
    if summary is not None:
        data["latest_summary"] = summary
    return data


def command_export(args: argparse.Namespace) -> dict[str, Any]:
    project_root = profiles.resolve_project_root(args.project_root)
    work_root = profiles.resolve_work_root(project_root, args.work) if args.work else None
    firmware_root = profiles.resolve_firmware_root(
        project_root, args.firmware, work_root=work_root
    )
    package_root = Path(args.package)
    if not package_root.is_absolute():
        package_root = project_root / package_root
    package_root = package_root.resolve(strict=False)
    try:
        package_root.relative_to(project_root)
    except ValueError as exc:
        raise common.FwlabError(
            "FW_PATH_UNSAFE", f"package 必须位于当前项目根内: {package_root}"
        ) from exc
    return package.sync(
        firmware_root,
        package_root / "firmware",
        project_root,
        target_ids=args.target or None,
        run_dir=work_root,
        task_id=args.task_id,
    )


def main(argv: Sequence[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    try:
        args = build_parser().parse_args(list(argv) if argv is not None else None)
        if args.command == "doctor":
            data = doctor(args.project_root)
        elif args.command == "targets":
            data = command_targets(args)
        elif args.command == "scan":
            data = command_scan(args)
        elif args.command == "build":
            data = command_build(args)
        elif args.command == "identify":
            data = command_identify(args)
        elif args.command == "board":
            data = command_board(args)
        elif args.command == "run":
            data = command_run(args)
        elif args.command == "_run":
            data = command_run_worker(args)
        elif args.command == "status":
            data = command_status(args)
        elif args.command == "log":
            data = command_log(args)
        elif args.command == "cancel":
            data = command_cancel(args)
        elif args.command == "manifest":
            data = command_manifest(args)
        elif args.command == "prepare":
            data = command_prepare(args)
        elif args.command == "report":
            data = command_report(args)
        elif args.command == "export":
            data = command_export(args)
        else:  # pragma: no cover - argparse 已限制
            raise common.FwlabError("FW_INPUT_INVALID", f"未知命令: {args.command}")
        if args.command in ("run", "_run") and isinstance(data, dict) and data.get("exit_code"):
            report_doc = data.get("report") if isinstance(data.get("report"), dict) else {}
            error = report_doc.get("error") if isinstance(report_doc.get("error"), dict) else {
                "code": "FW_EXEC_FAILED", "message": "任务未通过",
            }
            failure = common.FwlabError(
                str(error.get("code") or "FW_EXEC_FAILED"),
                str(error.get("message") or "任务未通过"),
                exit_code=int(data["exit_code"]),
                details={
                    "task_id": data.get("task_id"),
                    "report_path": data.get("report_path"),
                    "report": report_doc,
                    "verdict": data.get("verdict"),
                    "evidence_level": data.get("evidence_level"),
                    "g7_eligible": data.get("g7_eligible"),
                },
            )
            common.emit_json(common.failure(failure))
            return int(data["exit_code"])
        common.emit_json(common.success(data))
        return 0
    except common.FwlabError as exc:
        common.emit_json(common.failure(exc))
        return exc.exit_code
    except Exception as exc:  # 保证 Rust 桥始终能解析最后一个 JSON
        error = common.FwlabError(
            "FW_INTERNAL_ERROR", f"{type(exc).__name__}: {exc}", exit_code=5
        )
        common.emit_json(common.failure(error))
        return error.exit_code


if __name__ == "__main__":
    raise SystemExit(main())
