# -*- coding: utf-8 -*-
"""统一 fwlab-report@1、latest.json 与历史证据完整性校验。"""

from __future__ import annotations

import os
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Iterable, Mapping

from . import common, images, profiles, source_hash

REPORT_SCHEMA = "yuheng/fwlab-report@1"
LATEST_SCHEMA = "yuheng/fwlab-latest@1"
EVIDENCE_NONE = "none"
EVIDENCE_VISUAL_ONLY = "visual_only"
EVIDENCE_INSTRUCTION_SIMULATION = "instruction_simulation"
EVIDENCE_REAL_FLASH = "real_flash"
EVIDENCE_HARDWARE_BOOT = "hardware_boot"
EVIDENCE_LEVELS = {
    EVIDENCE_NONE,
    EVIDENCE_VISUAL_ONLY,
    EVIDENCE_INSTRUCTION_SIMULATION,
    EVIDENCE_REAL_FLASH,
    EVIDENCE_HARDWARE_BOOT,
}
# 简短别名，供后续 G7/UI 模块直接引用。
NONE = EVIDENCE_NONE
VISUAL_ONLY = EVIDENCE_VISUAL_ONLY
INSTRUCTION_SIMULATION = EVIDENCE_INSTRUCTION_SIMULATION
REAL_FLASH = EVIDENCE_REAL_FLASH
HARDWARE_BOOT = EVIDENCE_HARDWARE_BOOT
MODES = {"visual", "simulate", "flash"}
VERDICTS = {"pass", "fail", "blocked", "cancelled"}
REPORT_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
ANSI_ESCAPE_RE = re.compile(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07]*(?:\x07|\x1b\\))")
UART_LOG_NAMES = {"uart", "uart0", "serial"}


def normalize_uart_text(raw: bytes | str) -> str:
    if isinstance(raw, bytes):
        text = raw.decode("utf-8", errors="replace")
    else:
        text = raw
    text = ANSI_ESCAPE_RE.sub("", text)
    return text.replace("\r\n", "\n").replace("\r", "\n")


def _uart_evidence_from_disk(
    report: Mapping[str, Any], report_dir: Path
) -> tuple[str, bool, list[str]]:
    """仅读取已通过调用方路径/大小/hash 校验的 UART 日志。"""
    chunks: list[str] = []
    names: list[str] = []
    logs = report.get("logs") if isinstance(report.get("logs"), list) else []
    for index, log in enumerate(logs):
        if not isinstance(log, dict) or str(log.get("name") or "").lower() not in UART_LOG_NAMES:
            continue
        rel = log.get("path")
        if not isinstance(rel, str):
            continue
        path = common.resolve_inside(report_dir, rel)
        if path.is_file():
            chunks.append(normalize_uart_text(path.read_bytes()))
            names.append(rel)
    return "\n".join(chunks), bool("".join(chunks).strip()), names


def _string_list(value: Any) -> bool:
    return isinstance(value, list) and all(isinstance(item, str) for item in value)


def _allows_missing_image_hashes(report: Mapping[str, Any]) -> bool:
    """未执行且非 pass 的报告可缺省尚不可计算的镜像哈希。

    任务可能在定位/读取清单前就被阻断或取消，此时仍必须留下真实终态报告。
    null 不代表镜像通过验证；G7 的 latest 校验会继续拒绝这些报告，任何 pass
    或已执行报告也仍必须提供完整 64 位 hex。
    """
    return bool(
        report.get("executed") is False
        and report.get("verdict") in ("fail", "blocked", "cancelled")
    )


def _safe_report_id(task_id: Any) -> str:
    if not isinstance(task_id, str) or not REPORT_ID_RE.fullmatch(task_id) or ".." in task_id:
        raise common.FwlabError("FW_CONTRACT_INVALID", f"非法 task/report id: {task_id!r}")
    return task_id


def build_report(
    target: Mapping[str, Any],
    *,
    task_id: str,
    mode: str,
    verdict: str,
    executed: bool,
    manifest: Mapping[str, Any],
    manifest_sha256: str,
    image_set_sha256: str,
    tool: Mapping[str, Any],
    markers_found: Iterable[str] | None = None,
    logs: Iterable[Mapping[str, Any]] | None = None,
    checks: Iterable[Mapping[str, Any]] | None = None,
    error: Mapping[str, Any] | None = None,
    hardware: Mapping[str, Any] | None = None,
    evidence_level: str | None = None,
    pcb_netlist_sha256: str | None = None,
    scope_simulated: Iterable[str] | None = None,
    extra: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    """构造计划 5.3 的基本报告；不把 missing markers 伪造成通过。"""
    report_id = _safe_report_id(task_id)
    if mode not in MODES:
        raise common.FwlabError("FW_CONTRACT_INVALID", f"非法 mode: {mode}")
    if verdict not in VERDICTS:
        raise common.FwlabError("FW_CONTRACT_INVALID", f"非法 verdict: {verdict}")
    if not isinstance(executed, bool):
        raise common.FwlabError("FW_CONTRACT_INVALID", "executed 必须是布尔值")

    # 可视化与真实烧录都不把“启动/自测标记”当作自身通过条件；
    # 只有指令仿真绑定 target 成功标记，实物启动另由 hardware_boot 证据记录。
    expected = list(target["simulation"]["success_markers"]) if mode == "simulate" else []
    found = sorted({item for item in (markers_found or []) if isinstance(item, str)})
    missing = [marker for marker in expected if marker not in found]
    if evidence_level is None:
        if verdict in ("blocked", "cancelled") or not executed:
            evidence_level = EVIDENCE_NONE if mode != "visual" else EVIDENCE_VISUAL_ONLY
        else:
            # flash 的真实写入/启动证据必须由 runner 根据 real_flash/hardware_boot
            # 显式提供；构建器不替它推断 real_flash。
            evidence_level = {
                "visual": EVIDENCE_VISUAL_ONLY,
                "simulate": EVIDENCE_INSTRUCTION_SIMULATION,
                "flash": EVIDENCE_NONE,
            }[mode]
    if evidence_level not in EVIDENCE_LEVELS:
        raise common.FwlabError("FW_CONTRACT_INVALID", f"非法 evidence_level: {evidence_level}")

    required_scope = list(target["simulation"]["required_scope"])
    not_covered = list(target["simulation"]["not_covered"])
    if scope_simulated is None:
        simulated = [] if mode == "visual" else list(required_scope)
    else:
        simulated = list(scope_simulated)
    # physical_* 只由 extra 中的实际执行证据在报告生成后校验；构建时保持 false，
    # 避免 blocked/fail 或手工传入 evidence_level 自动获得实物结论。
    physical_flash = False
    physical_power_on = False
    if mode == "flash" and executed and extra:
        real = extra.get("real_flash")
        if isinstance(real, dict) and real.get("write_pass") is True and real.get("verify_pass") is True:
            # 即使随后 hard reset 失败，已经发生的写入/读回也不能被改写成
            # “未烧录”；任务 verdict 仍可因复位失败而是 fail。
            physical_flash = True
        boot = extra.get("hardware_boot")
        if isinstance(boot, dict) and boot.get("pass") is True and physical_flash:
            # 是否确有非空 UART/启动标记最终由 validate/verify 校验。
            physical_power_on = True

    image_rows = [
        {"role": row["role"], "sha256": row["sha256"], "size_bytes": row["size_bytes"]}
        for row in manifest.get("images", [])
        if isinstance(row, dict) and isinstance(row.get("role"), str)
    ]
    source_hash_value = manifest.get("source_set_sha256")
    if source_hash_value is not None and not (
        isinstance(source_hash_value, str) and common.HEX64_RE.match(source_hash_value)
    ):
        raise common.FwlabError("FW_CONTRACT_INVALID", "manifest.source_set_sha256 非法")
    allow_missing_hashes = bool(not executed and verdict != "pass")
    if source_hash_value is None and not allow_missing_hashes:
        raise common.FwlabError("FW_CONTRACT_INVALID", "source_set_sha256 缺失")
    for field_value, field_name in (
        (manifest_sha256, "manifest_sha256"),
        (image_set_sha256, "image_set_sha256"),
    ):
        if field_value is not None and not (
            isinstance(field_value, str) and common.HEX64_RE.match(field_value)
        ):
            raise common.FwlabError("FW_CONTRACT_INVALID", f"{field_name} 非法")
        if allow_missing_hashes and field_value is None:
            continue
        if not isinstance(field_value, str):
            raise common.FwlabError("FW_CONTRACT_INVALID", f"该报告必须有 {field_name}")
    if mode == "visual":
        # visual runner 的 checks 对应六个演练阶段；默认“镜像哈希/真实启动
        # 标记”检查不适用于未执行哈希或目标程序的演示。
        initial_checks: list[dict[str, Any]] = []
    else:
        initial_checks = [
            {
                "id": "FW-IMG-01",
                "name": "镜像记录与哈希",
                "pass": True,
                "detail": f"{len(image_rows)} 条固定镜像记录",
            },
        ]
        if mode == "simulate":
            initial_checks.append({
                "id": "FW-SIM-02",
                "name": "启动与自测标记",
                "pass": not missing,
                "detail": "全部成功标记已出现" if not missing else "缺少: " + ", ".join(missing),
            })
    report: dict[str, Any] = {
        "schema": REPORT_SCHEMA,
        "report_id": report_id,
        "generated_at": common.utc_now_iso(),
        "target": {
            "id": target["id"],
            "mcu": target["mcu"]["part"],
            "role": target["role"],
            "pcb_netlist_sha256": pcb_netlist_sha256,
        },
        "mode": mode,
        "verdict": verdict,
        "executed": executed,
        "evidence_level": evidence_level,
        "g7_eligible": bool(
            mode == "simulate" and verdict == "pass" and executed
            and evidence_level == EVIDENCE_INSTRUCTION_SIMULATION and error is None
        ),
        "image": {
            "manifest_path": f"images/{target['id']}.json",
            "manifest_sha256": manifest_sha256,
            "source_set_sha256": source_hash_value,
            "image_set_sha256": image_set_sha256,
            "images": image_rows,
        },
        "tool": dict(tool),
        "hardware": dict(hardware or {
            "present": False, "port": None, "probe": None, "chip_id": None,
        }),
        "checks": initial_checks + [dict(item) for item in (checks or [])],
        "markers": {"expected": expected, "found": found, "missing": missing},
        "scope": {
            "required": required_scope,
            "required_scope": required_scope,
            "simulated": simulated,
            "not_covered": not_covered,
            "physical_flash": physical_flash,
            "physical_power_on": physical_power_on,
        },
        "logs": [dict(item) for item in (logs or [])],
        "error": dict(error) if error is not None else None,
    }
    if extra:
        for key, value in extra.items():
            if key == "extra" and isinstance(value, Mapping):
                merged = dict(report.get("extra") or {})
                merged.update(value)
                report["extra"] = merged
            elif key not in report:
                report[key] = value
    # 新报告从生成阶段就不持久化本机用户路径；历史报告由交付 sync 脱敏。
    # 仅替换字符串中的路径 token，不改哈希、marker、verdict 等证据字段。
    try:
        from .package import _redact_json_value
        report, _ = _redact_json_value(report, profiles.default_project_root())
    except (ImportError, ValueError, TypeError):
        pass
    return report


def _validate_log_paths(
    report: Mapping[str, Any],
    report_dir: Path,
    *,
    verify_files: bool = False,
) -> list[Path]:
    """校验日志路径/摘要格式；verify_files=True 时重算实际文件哈希。"""
    logs = report.get("logs")
    if not isinstance(logs, list):
        raise common.FwlabError("FW_CONTRACT_INVALID", "logs 必须是数组")
    paths: list[Path] = []
    for index, log in enumerate(logs):
        if not isinstance(log, dict) or not isinstance(log.get("name"), str):
            raise common.FwlabError("FW_CONTRACT_INVALID", f"logs[{index}] 结构非法")
        rel = log.get("path")
        if not isinstance(rel, str):
            raise common.FwlabError("FW_PATH_UNSAFE", f"logs[{index}].path 非法")
        path = common.resolve_inside(report_dir, rel)
        digest = log.get("sha256")
        if not isinstance(digest, str) or not common.HEX64_RE.match(digest):
            raise common.FwlabError("FW_CONTRACT_INVALID", f"logs[{index}].sha256 非法")
        size = log.get("size_bytes")
        if not isinstance(size, int) or isinstance(size, bool) or size < 0:
            raise common.FwlabError("FW_CONTRACT_INVALID", f"logs[{index}].size_bytes 非法")
        if verify_files:
            if not path.is_file():
                raise common.FwlabError(
                    "FW_INPUT_MISSING", f"logs[{index}] 日志文件不存在: {rel}"
                )
            actual_size = path.stat().st_size
            if actual_size != size:
                raise common.FwlabError(
                    "FW_REPORT_INVALID", f"logs[{index}] 日志大小与记录不一致: {rel}",
                    details={"expected_size": size, "actual_size": actual_size},
                )
            actual = common.sha256_file(path)
            if actual != digest.lower():
                raise common.FwlabError(
                    "FW_REPORT_INVALID", f"logs[{index}] 日志 sha256 与正文不一致: {rel}",
                    details={"expected": digest.lower(), "actual": actual},
                )
        paths.append(path)
    return paths


def validate_report_shape(
    report: Mapping[str, Any],
    *,
    report_dir: str | os.PathLike[str] | None = None,
    target_doc: Mapping[str, Any] | None = None,
) -> list[str]:
    """结构/枚举/自洽校验；提供 report_dir 时交叉验证真实 UART 正文。"""
    violations: list[str] = []
    if report.get("schema") != REPORT_SCHEMA:
        violations.append("schema 不是 yuheng/fwlab-report@1")
    try:
        common.parse_iso_datetime(report.get("generated_at"))
    except (ValueError, TypeError):
        violations.append("generated_at 不是带时区 ISO-8601")
    try:
        _safe_report_id(report.get("report_id"))
    except common.FwlabError:
        violations.append("report_id 非法")
    target = report.get("target")
    if not isinstance(target, dict):
        violations.append("target 必须是对象")
    else:
        if not isinstance(target.get("id"), str):
            violations.append("target.id 非法")
        if not isinstance(target.get("mcu"), str) or not target["mcu"]:
            violations.append("target.mcu 非法")
        if not isinstance(target.get("role"), str) or target.get("role") not in ("required", "bringup"):
            violations.append("target.role 非法")
        if "pcb_netlist_sha256" not in target:
            violations.append("target.pcb_netlist_sha256 为必填字段（可为 null）")
        else:
            netlist_hash = target.get("pcb_netlist_sha256")
            if netlist_hash is not None and (
                not isinstance(netlist_hash, str) or not common.HEX64_RE.match(netlist_hash)
            ):
                violations.append("target.pcb_netlist_sha256 必须为 null 或 64 位 hex")

    hardware = report.get("hardware")
    if not isinstance(hardware, dict):
        violations.append("hardware 必须是对象")
    else:
        if not isinstance(hardware.get("present"), bool):
            violations.append("hardware.present 必须是布尔值")
        for field in ("port", "probe", "chip_id"):
            if field not in hardware:
                violations.append(f"hardware.{field} 为必填字段（可为 null）")
                continue
            value = hardware.get(field)
            if value is not None and not isinstance(value, str):
                violations.append(f"hardware.{field} 必须为 null 或字符串")

    checks = report.get("checks")
    if not isinstance(checks, list):
        violations.append("checks 必须是数组")
    else:
        for index, check in enumerate(checks):
            prefix = f"checks[{index}]"
            if not isinstance(check, dict):
                violations.append(f"{prefix} 必须是对象")
                continue
            for field in ("id", "name", "detail"):
                if not isinstance(check.get(field), str) or not check[field].strip():
                    violations.append(f"{prefix}.{field} 必须是非空字符串")
            if not isinstance(check.get("pass"), bool):
                violations.append(f"{prefix}.pass 必须是布尔值")

    mode = report.get("mode")
    verdict = report.get("verdict")
    if not isinstance(mode, str) or mode not in MODES:
        violations.append("mode 非法")
    if not isinstance(verdict, str) or verdict not in VERDICTS:
        violations.append("verdict 非法")
    if not isinstance(report.get("executed"), bool):
        violations.append("executed 必须是布尔值")
    evidence = report.get("evidence_level")
    if not isinstance(evidence, str) or evidence not in EVIDENCE_LEVELS:
        violations.append("evidence_level 非法")
    elif mode == "visual" and evidence != EVIDENCE_VISUAL_ONLY:
        violations.append("visual 模式的 evidence_level 必须为 visual_only")
    elif mode == "simulate" and evidence not in (
        EVIDENCE_NONE, EVIDENCE_INSTRUCTION_SIMULATION
    ):
        violations.append("simulate 模式只能使用 none 或 instruction_simulation 证据")
    elif mode == "flash" and evidence not in (
        EVIDENCE_NONE, EVIDENCE_REAL_FLASH, EVIDENCE_HARDWARE_BOOT
    ):
        violations.append("flash 模式证据等级非法")

    image = report.get("image")
    if not isinstance(image, dict):
        violations.append("image 必须是对象")
    else:
        missing_allowed = _allows_missing_image_hashes(report)
        for field in ("manifest_sha256", "source_set_sha256", "image_set_sha256"):
            value = image.get(field)
            if value is None and missing_allowed:
                continue
            if not isinstance(value, str) or not common.HEX64_RE.match(value):
                violations.append(f"image.{field} 必须是 64 位 hex")
        rows = image.get("images")
        if not isinstance(rows, list):
            violations.append("image.images 必须是数组")
        else:
            roles = set()
            for index, row in enumerate(rows):
                if not isinstance(row, dict):
                    violations.append(f"image.images[{index}] 必须是对象")
                    continue
                role = row.get("role")
                if not isinstance(role, str) or role in roles:
                    violations.append(f"image.images[{index}].role 缺失或重复")
                roles.add(role)
                if not isinstance(row.get("sha256"), str) or not common.HEX64_RE.match(row["sha256"]):
                    violations.append(f"image.images[{index}].sha256 非法")
                size = row.get("size_bytes")
                if not isinstance(size, int) or isinstance(size, bool) or size < 0:
                    violations.append(f"image.images[{index}].size_bytes 非法")

    markers = report.get("markers")
    if not isinstance(markers, dict):
        violations.append("markers 必须是对象")
    else:
        expected = markers.get("expected")
        found = markers.get("found")
        missing = markers.get("missing")
        if not all(_string_list(value) for value in (expected, found, missing)):
            violations.append("markers.expected/found/missing 必须是字符串数组")
        else:
            recomputed = [item for item in expected if item not in found]
            if list(missing) != recomputed:
                violations.append("markers.missing 与 expected/found 不一致")

    scope = report.get("scope")
    if not isinstance(scope, dict):
        violations.append("scope 必须是对象")
    else:
        required = scope.get("required_scope", scope.get("required"))
        simulated = scope.get("simulated")
        not_covered = scope.get("not_covered")
        if not _string_list(required):
            violations.append("scope.required_scope 必须是字符串数组")
        if not _string_list(simulated):
            violations.append("scope.simulated 必须是字符串数组")
        if not _string_list(not_covered):
            violations.append("scope.not_covered 必须是字符串数组")
        if not isinstance(scope.get("physical_flash"), bool):
            violations.append("scope.physical_flash 必须是布尔值")
        if not isinstance(scope.get("physical_power_on"), bool):
            violations.append("scope.physical_power_on 必须是布尔值")
        if mode == "visual" and simulated != []:
            violations.append("visual 报告的 scope.simulated 必须为空")
        if mode in ("visual", "simulate") and scope.get("physical_flash") is not False:
            violations.append(f"{mode} 报告不得标记 physical_flash=true")

    tool = report.get("tool")
    if not isinstance(tool, dict):
        violations.append("tool 必须是对象")
    else:
        if not isinstance(tool.get("name"), str) or not tool["name"]:
            violations.append("tool.name 非法")
        if not isinstance(tool.get("path_kind"), str) or tool.get("path_kind") not in ("PATH", "configured", "not_found"):
            violations.append("tool.path_kind 非法")
        argv = tool.get("command_argv")
        if not _string_list(argv):
            violations.append("tool.command_argv 必须是字符串数组")
        elif not argv and not (
            mode == "visual" and tool.get("name") == "visual"
            and tool.get("path_kind") == "configured"
        ) and tool.get("path_kind") != "not_found":
            violations.append("已找到工具的 command_argv 不得为空")
        timeout = tool.get("timeout_s")
        if timeout is not None and (not isinstance(timeout, (int, float)) or timeout <= 0):
            violations.append("tool.timeout_s 非法")

    error = report.get("error")
    if error is not None and (not isinstance(error, dict) or not isinstance(error.get("code"), str)
                              or not isinstance(error.get("message"), str)):
        violations.append("error 必须为 null 或包含 code/message 的对象")

    check_rows = checks if isinstance(checks, list) else []
    check_by_id = {
        check.get("id"): check for check in check_rows
        if isinstance(check, dict) and isinstance(check.get("id"), str)
    }
    all_checks_pass = (
        all(isinstance(check, dict) and check.get("pass") is True for check in check_rows)
        if mode == "visual" else
        bool(check_rows) and all(
            isinstance(check, dict) and check.get("pass") is True for check in check_rows
        )
    )
    sim01 = check_by_id.get("FW-SIM-01")
    logs = report.get("logs") if isinstance(report.get("logs"), list) else []
    uart_logs = [
        log for log in logs
        if isinstance(log, dict) and isinstance(log.get("name"), str)
        and log["name"].lower() in ("uart", "uart0", "serial")
    ]
    has_nonempty_uart_record = any(
        isinstance(log.get("size_bytes"), int) and not isinstance(log.get("size_bytes"), bool)
        and log["size_bytes"] > 0
        for log in uart_logs
    )
    uart_text: str | None = None
    uart_files: list[str] = []
    if report_dir is not None:
        try:
            uart_text, has_nonempty_uart_record, uart_files = _uart_evidence_from_disk(
                report, Path(report_dir)
            )
        except (common.FwlabError, OSError) as exc:
            violations.append(f"FW_UART_LOG_INVALID: 无法读取 UART 正文: {exc}")
            uart_text = ""
    target_markers = (
        list(target_doc["simulation"]["success_markers"])
        if target_doc and isinstance(target_doc.get("simulation"), dict)
        else list((markers.get("expected") if isinstance(markers, dict) else None) or [])
    )
    actual_found = (
        [marker for marker in target_markers if marker in (uart_text or "")]
        if uart_text is not None else None
    )
    if uart_text is not None and mode == "simulate" and report.get("executed") is True:
        expected = list(markers.get("expected") or []) if isinstance(markers, dict) else []
        missing_actual = [marker for marker in expected if marker not in uart_text]
        declared_missing = list(markers.get("missing") or []) if isinstance(markers, dict) else []
        if uart_files and declared_missing != missing_actual:
            violations.append(
                "FW_SIM_MARKER_MISSING: markers.missing 必须按 UART 正文重算为: "
                + ", ".join(missing_actual)
            )
        if report.get("verdict") == "pass" and missing_actual:
            violations.append(
                "FW_SIM_MARKER_MISSING: UART 正文缺少: " + ", ".join(missing_actual)
            )
        declared_found = list(markers.get("found") or []) if isinstance(markers, dict) else []
        actual_expected_found = [marker for marker in expected if marker in uart_text]
        if uart_files and sorted(set(declared_found)) != sorted(set(actual_expected_found)):
            violations.append(
                "FW_SIM_MARKER_MISSING: markers.found 必须按 UART 正文重算为: "
                + ", ".join(actual_expected_found)
            )
        unsupported = sorted(
            marker for marker in declared_found
            if marker in expected and marker not in uart_text
        )
        if unsupported and uart_files and report.get("executed") is True:
            violations.append(
                "FW_SIM_MARKER_MISSING: markers.found 声称但正文不存在: " + ", ".join(unsupported)
            )

    real_flash = report.get("real_flash")
    if "real_flash" in report and not isinstance(real_flash, dict):
        violations.append("real_flash 必须是对象")
        real_flash = {}
    real_write_verified = bool(
        report.get("executed") is True
        and isinstance(real_flash, dict)
        and real_flash.get("write_pass") is True
        and real_flash.get("verify_pass") is True
    )
    hardware_boot = report.get("hardware_boot")
    if "hardware_boot" in report and not isinstance(hardware_boot, dict):
        violations.append("hardware_boot 必须是对象")
        hardware_boot = {}
    boot_pass = isinstance(hardware_boot, dict) and hardware_boot.get("pass") is True
    boot_markers = hardware_boot.get("markers") if isinstance(hardware_boot, dict) else None
    if boot_markers is not None and not _string_list(boot_markers):
        violations.append("hardware_boot.markers 必须是字符串数组")
        boot_markers = None
    if uart_text is not None and isinstance(hardware_boot, dict):
        required_boot = list(
            hardware_boot.get("expected_markers")
            or (target_doc.get("flash", {}).get("boot_success_markers") if target_doc else None)
            or target_markers
        )
        missing_boot = [marker for marker in required_boot if marker not in uart_text]
        declared_boot = set(boot_markers or [])
        unsupported_boot = sorted(
            marker for marker in declared_boot if marker in required_boot and marker not in uart_text
        )
        if boot_pass and (missing_boot or unsupported_boot):
            violations.append(
                "FW_BOOT_MARKER_MISSING: hardware_boot.pass=true 但 UART 正文缺少: "
                + ", ".join(sorted(set(missing_boot + unsupported_boot)))
            )
        if unsupported_boot:
            violations.append(
                "FW_BOOT_MARKER_MISSING: hardware_boot.markers 声称但正文不存在: "
                + ", ".join(unsupported_boot)
            )
    if boot_pass and not (
        real_write_verified
        and isinstance(real_flash, dict)
        and real_flash.get("reset_pass") is True
        and has_nonempty_uart_record
        and bool(boot_markers)
    ):
        violations.append(
            "hardware_boot.pass=true 缺少 write/verify/reset、非空 UART 与启动标记证据"
        )

    if mode in ("visual", "simulate"):
        if isinstance(scope, dict) and scope.get("physical_power_on") is not False:
            violations.append(f"{mode} 报告不得标记 physical_power_on=true")
    if isinstance(scope, dict):
        physical_flash = scope.get("physical_flash")
        physical_power = scope.get("physical_power_on")
        if physical_flash is True and not (mode == "flash" and real_write_verified):
            violations.append("physical_flash=true 缺少 real_flash.write_pass/verify_pass 证据")
        if physical_power is True:
            boot_marker_set = set(boot_markers or [])
            if not (
                mode == "flash" and real_write_verified and boot_pass
                and has_nonempty_uart_record and boot_marker_set
            ):
                violations.append(
                    "physical_power_on=true 缺少已验证烧录、hardware_boot.pass、"
                    "非空 UART 日志和启动标记"
                )
        if evidence == EVIDENCE_REAL_FLASH and not real_write_verified:
            violations.append("evidence_level=real_flash 缺少写入与读回校验通过证据")
        if evidence == EVIDENCE_HARDWARE_BOOT and not (
            real_write_verified and boot_pass and has_nonempty_uart_record and boot_markers
        ):
            violations.append("evidence_level=hardware_boot 缺少完整烧录与启动证据")
        if evidence == EVIDENCE_NONE and (physical_flash is True or physical_power is True):
            violations.append("evidence_level=none 不得声明真实烧录或上电")

    if "g7_eligible" in report:
        expected_eligible = bool(
            mode == "simulate" and verdict == "pass" and report.get("executed") is True
            and evidence == EVIDENCE_INSTRUCTION_SIMULATION and error is None
            and all_checks_pass and sim01 is not None and sim01.get("pass") is True
            and has_nonempty_uart_record
            and report.get("target_support_verified") is not False
        )
        if report.get("g7_eligible") is not expected_eligible:
            violations.append("g7_eligible 与 mode/verdict/executed/evidence/checks/logs/error 不一致")

    if verdict == "pass":
        if mode in ("simulate", "flash") and report.get("executed") is not True:
            violations.append(f"{mode} pass 报告必须 executed=true")
        if error is not None:
            violations.append("pass 报告不得包含 error")
        if not all_checks_pass:
            violations.append("pass 报告要求 checks 非空且所有 checks[].pass=true")
        if mode == "simulate":
            if sim01 is None or sim01.get("pass") is not True:
                violations.append("simulate pass 必须包含 FW-SIM-01 且 pass=true")
            if not uart_logs or not has_nonempty_uart_record:
                violations.append("simulate pass 必须包含 name=uart 的非空日志")
            if isinstance(markers, dict) and markers.get("missing") != []:
                violations.append("simulate pass 报告不得存在 markers.missing")
            if uart_text is not None and actual_found is not None:
                required = target_markers or list(markers.get("expected") or [])
                if not set(required).issubset(set(actual_found)):
                    violations.append(
                        "FW_SIM_MARKER_MISSING: simulate pass 的 target 标记未全部在 UART 正文出现"
                    )
        if mode == "simulate" and isinstance(scope, dict) and _string_list(scope.get("simulated")):
            required = scope.get("required_scope", scope.get("required")) or []
            if not set(required).issubset(set(scope["simulated"])):
                violations.append("pass 报告未覆盖全部 required_scope")
        if isinstance(tool, dict) and not str(tool.get("version") or "").strip():
            violations.append("pass 报告的 tool.version 不得为空")
        if mode == "simulate" and evidence != EVIDENCE_INSTRUCTION_SIMULATION:
            violations.append("simulate pass 证据等级不匹配")
        if mode == "flash":
            if not real_write_verified:
                violations.append("flash pass 必须有 real_flash.write_pass=true 且 verify_pass=true")
            if not isinstance(real_flash, dict) or real_flash.get("reset_pass") is not True:
                violations.append("flash pass 要求独立 hard reset 成功；启动标记不是 real_flash pass 的替代")
            if evidence == EVIDENCE_HARDWARE_BOOT and not boot_pass:
                violations.append("hardware_boot 证据等级要求 hardware_boot.pass=true")
            if evidence not in (EVIDENCE_REAL_FLASH, EVIDENCE_HARDWARE_BOOT):
                violations.append("flash pass 证据等级必须为 real_flash 或 hardware_boot")
    elif verdict in ("fail", "blocked") and error is None:
        violations.append(f"{verdict} 报告必须记录 error")

    return violations


def evaluate_report_g7_basic(report_doc: Mapping[str, Any]) -> dict[str, Any]:
    """G7 报告级必要条件（不含 latest 哈希/源码/清单/日志文件复验）。

    正式 G7 必须再结合 verify_latest 的完整结果；离线快照只有在
    source_current is True 且完整复验通过时才能标记当前 G7 合格。
    """
    report = report_doc if isinstance(report_doc, Mapping) else {}
    mode = report.get("mode")
    verdict = report.get("verdict")
    executed = report.get("executed") is True
    evidence = report.get("evidence_level")
    markers = report.get("markers") if isinstance(report.get("markers"), Mapping) else {}
    scope = report.get("scope") if isinstance(report.get("scope"), Mapping) else {}
    tool = report.get("tool") if isinstance(report.get("tool"), Mapping) else {}
    support_verified = (
        report.get("target_support_verified") is True
        or tool.get("target_support_verified") is True
    )

    def failure(status: str, reason: str, code: str) -> dict[str, Any]:
        return {"eligible": False, "status": status, "reason": reason, "code": code}

    if mode != "simulate":
        return failure("mode_ineligible", "visual/real_flash 等模式不能替代指令仿真", "FW_SIM_MISSING")
    if verdict != "pass" or not executed:
        return failure("not_passed", "指令仿真未达到 pass 且 executed=true", "FW_SIM_FAILED")
    if evidence != EVIDENCE_INSTRUCTION_SIMULATION:
        return failure("evidence_ineligible", "证据等级不是 instruction_simulation", "FW_SIM_FAILED")
    if report.get("g7_eligible") is not True:
        return failure(
            "report_not_eligible", "报告未标记 g7_eligible=true；检查 checks/UART/平台认证字段",
            "FW_SIM_FAILED",
        )
    if not support_verified:
        return failure(
            "support_unverified",
            "target_support_verified=true 缺失；目标仿真平台/机器未获真实执行认证",
            "FW_SIM_BLOCKED",
        )
    if report.get("error") is not None:
        return failure("report_error", "pass 报告不得包含 error", "FW_SIM_FAILED")
    if markers.get("missing") != []:
        return failure("markers_missing", "markers.missing 非空或缺失，UART 成功标记不完整", "FW_SIM_FAILED")
    if scope.get("physical_flash") is not False or scope.get("physical_power_on") is not False:
        return failure("scope_invalid", "仿真报告不得声明真实烧录或实物上电", "FW_SIM_SCOPE_UNSUPPORTED")
    checks = report.get("checks")
    if not isinstance(checks, list) or not checks or any(
        not isinstance(check, Mapping) or check.get("pass") is not True for check in checks
    ):
        return failure("checks_failed", "checks 必须非空且全部 pass=true", "FW_SIM_FAILED")
    sim01 = next((check for check in checks if check.get("id") == "FW-SIM-01"), None)
    if not isinstance(sim01, Mapping) or sim01.get("pass") is not True:
        return failure("sim01_missing", "缺少通过的 FW-SIM-01（模拟器执行/UART 证据）", "FW_SIM_FAILED")
    return {
        "eligible": True, "status": "report_eligible", "reason": "报告级必要条件满足",
        "code": None, "support_verified": True,
    }


def finalize_report(fwlab_root: str | os.PathLike[str], report_doc: dict[str, Any]) -> Path:
    """原子写报告并更新 latest；无论 pass/fail 都保留该 target 最近摘要。"""
    root_path = Path(fwlab_root)
    common.ensure_dir(root_path)
    root = root_path.resolve(strict=True)
    if isinstance(report_doc, dict) and isinstance(report_doc.get("logs"), list):
        # 目录尚未创建时先做纯词法相对路径校验；realpath containment 在目录创建后再查。
        for index, log in enumerate(report_doc["logs"]):
            if isinstance(log, dict):
                source_hash._normalize_rel(log.get("path"), f"logs[{index}].path")
    report_id = _safe_report_id(report_doc.get("report_id"))
    report_dir = common.resolve_inside(root, f"tasks/{report_id}")
    target_for_markers = None
    try:
        target_for_markers = profiles.get_target(
            str((report_doc.get("target") or {}).get("id")),
            project_root=profiles.default_project_root(),
        )
    except (common.FwlabError, TypeError, ValueError):
        target_for_markers = None
    target_id = (report_doc.get("target") or {}).get("id")
    if not isinstance(target_id, str):
        raise common.FwlabError("FW_REPORT_INVALID", "报告缺少 target.id")
    common.ensure_dir(report_dir)
    # 创建后再次 realpath，防止目录在创建前后被替换为链接。
    report_dir = common.resolve_inside(root, f"tasks/{report_id}")
    report_path = common.resolve_inside(report_dir, "report.json")
    _validate_log_paths(report_doc, report_dir, verify_files=True)
    violations = validate_report_shape(
        report_doc, report_dir=report_dir, target_doc=target_for_markers
    )
    if violations:
        raise common.FwlabError(
            "FW_REPORT_INVALID", "报告结构/日志证据无效", details={"violations": violations}
        )
    common.write_json_atomic(report_path, report_doc)
    report_hash = common.sha256_file(report_path)

    latest_path = common.resolve_inside(root, "latest.json")
    if latest_path.exists():
        latest = common.read_json(latest_path)
        if not isinstance(latest, dict) or not isinstance(latest.get("targets"), dict):
            raise common.FwlabError("FW_REPORT_WRITE", "现有 latest.json 结构损坏，拒绝覆盖")
    else:
        latest = {"schema": LATEST_SCHEMA, "updated_at": None, "targets": {}}
    latest["schema"] = LATEST_SCHEMA
    latest["updated_at"] = common.utc_now_iso()
    summary = {
        "report_path": report_path.relative_to(root).as_posix(),
        "mode": report_doc["mode"],
        "verdict": report_doc["verdict"],
        "source_set_sha256": report_doc["image"]["source_set_sha256"],
        "image_set_sha256": report_doc["image"]["image_set_sha256"],
        "generated_at": report_doc["generated_at"],
        "report_sha256": report_hash,
    }
    if (summary["source_set_sha256"] is None or summary["image_set_sha256"] is None) \
            and not _allows_missing_image_hashes(report_doc):
        raise common.FwlabError("FW_REPORT_INVALID", "该报告的 latest 摘要不得缺少哈希")
    # 尚未生成镜像清单的 blocked/显式故障注入保留 null；G7 回读会因无法验证而拒绝。
    latest.setdefault("targets", {})[target_id] = summary
    common.write_json_atomic(latest_path, latest)
    return report_path


def read_task_report(
    fwlab_root: str | os.PathLike[str],
    task_id: str,
    expected_target_id: str | None = None,
) -> tuple[dict[str, Any], Path]:
    """按 task id 读取完整报告；不需要加载 target 配置。"""
    root = Path(fwlab_root).resolve(strict=False)
    report_id = _safe_report_id(task_id)
    report_path = common.resolve_inside(root, f"tasks/{report_id}/report.json")
    if not report_path.is_file():
        raise common.FwlabError(
            "FW_INPUT_MISSING", f"任务报告不存在: tasks/{report_id}/report.json"
        )
    doc = common.read_json(report_path)
    if not isinstance(doc, dict):
        raise common.FwlabError("FW_REPORT_INVALID", "报告必须是 JSON 对象")
    if doc.get("report_id") != report_id:
        raise common.FwlabError(
            "FW_REPORT_INVALID",
            f"报告 report_id={doc.get('report_id')!r} 与请求 task_id={report_id!r} 不一致",
        )
    actual_target = (doc.get("target") or {}).get("id") if isinstance(doc.get("target"), dict) else None
    if not isinstance(actual_target, str) or not actual_target:
        raise common.FwlabError("FW_REPORT_INVALID", "报告缺少 target.id")
    if expected_target_id is not None and actual_target != expected_target_id:
        raise common.FwlabError(
            "FW_TARGET_MISMATCH",
            f"报告 target={actual_target!r} 与请求 {expected_target_id!r} 不一致",
        )
    return doc, report_path


def read_latest_report(
    fwlab_root: str | os.PathLike[str],
    target_id: str,
) -> tuple[dict[str, Any], Path, dict[str, Any]]:
    """按 latest 摘要定位并回读报告；摘要结论不被信任。"""
    root = Path(fwlab_root).resolve(strict=False)
    latest = common.read_json(common.resolve_inside(root, "latest.json"))
    if not isinstance(latest, dict) or latest.get("schema") != LATEST_SCHEMA:
        raise common.FwlabError("FW_REPORT_INVALID", "latest.json schema 非法")
    entries = latest.get("targets")
    summary = entries.get(target_id) if isinstance(entries, dict) else None
    if not isinstance(summary, dict):
        raise common.FwlabError("FW_INPUT_MISSING", f"latest.json 没有 target {target_id!r}")
    report_path = common.resolve_inside(root, summary.get("report_path"))
    if not report_path.is_file():
        raise common.FwlabError("FW_INPUT_MISSING", "latest 指向的报告不存在")
    doc = common.read_json(report_path)
    if not isinstance(doc, dict):
        raise common.FwlabError("FW_REPORT_INVALID", "报告必须是 JSON 对象")
    actual_target = (doc.get("target") or {}).get("id") if isinstance(doc.get("target"), dict) else None
    if actual_target != target_id:
        raise common.FwlabError("FW_TARGET_MISMATCH", "latest 报告 target 与请求不一致")
    return doc, report_path, summary


def _resolve_firmware_root(fwlab_root: Path, firmware_root: str | os.PathLike[str] | None) -> Path:
    if firmware_root is None:
        return fwlab_root.parent
    candidate = Path(firmware_root)
    return candidate.resolve(strict=False) if candidate.is_absolute() else (fwlab_root.parent / candidate).resolve(strict=False)


def _find_manifest(
    target: dict[str, Any],
    project_root: Path,
    work_root: Path | None,
    firmware_root: Path,
    validation_mode: str = "workspace",
) -> Path:
    """只定位 target 绑定的正式清单，不采用报告中可篡改的路径作为替代。"""
    if validation_mode == "archive":
        # 归档复验不能因 target.images.manifest 仍写着历史 work/<sample>/...
        # 而回读原工作区；项目根候选固定为交付包根，再尝试 firmware 内的
        # 去前缀路径。
        archive_project = firmware_root.parent
        try:
            return images.resolve_manifest_path(
                target, archive_project, None, firmware_root, for_write=False
            )
        except common.FwlabError as archive_exc:
            raw = target["images"]["manifest"].replace("\\", "/")
            marker = "/firmware/"
            if marker in raw:
                suffix = raw.split(marker, 1)[1]
                candidate = common.resolve_inside(firmware_root, suffix)
                if candidate.is_file():
                    return candidate
            raise archive_exc
    try:
        return images.resolve_manifest_path(
            target, project_root, work_root, firmware_root, for_write=False
        )
    except common.FwlabError:
        # 交付目录可能只保留 <package>/firmware/fwlab，而 target 中清单路径
        # 仍是 work/<sample>/firmware/fwlab/...；去掉历史前缀再试一次。
        raw = target["images"]["manifest"].replace("\\", "/")
        marker = "/firmware/"
        if marker in raw:
            suffix = raw.split(marker, 1)[1]
            candidate = common.resolve_inside(firmware_root, suffix)
            if candidate.is_file():
                return candidate
        raise


def _verify_latest_impl(
    fwlab_root: str | os.PathLike[str],
    target_id: str,
    project_root: str | os.PathLike[str],
    firmware_root: str | os.PathLike[str] | None = None,
    current_source_hash: str | None = None,
    current_source_files: list[str] | None = None,
    validation_mode: str = "workspace",
    require_current_source: bool | None = None,
    target_directories: list[str | os.PathLike[str]] | None = None,
    target_document: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    """内部实现；返回 ok/violations/source_current/warnings 与报告快照。"""
    if validation_mode not in ("workspace", "archive"):
        raise common.FwlabError("FW_INPUT_INVALID", "validation_mode 只能是 workspace/archive")
    violations: list[str] = []
    warnings: list[str] = []
    source_current: bool | None = None
    snapshot: dict[str, Any] = {
        "report_id": None, "report_sha256": None, "report_path": None,
        "mode": None, "verdict": None, "executed": None,
        "basic_eligible": False, "report": None,
    }

    def result(ok_value: bool) -> dict[str, Any]:
        return {
            "ok": bool(ok_value and not violations), "violations": violations,
            "source_current": source_current, "warnings": warnings, **snapshot,
        }

    if require_current_source is None:
        require_current_source = validation_mode == "workspace"
    root = Path(fwlab_root).resolve(strict=False)
    project = Path(project_root).resolve(strict=False)
    fw = _resolve_firmware_root(root, firmware_root)
    work = fw.parent if fw.name == "firmware" else None
    try:
        target = (profiles.validate_target(target_document, expected_id=target_id)
                  if target_document is not None else profiles.get_target(
                      target_id, project_root=project,
                      explicit_directories=target_directories,
                  ))
    except common.FwlabError as exc:
        violations.append(f"target: {exc.code}: {exc.message}")
        return result(False)

    try:
        latest = common.read_json(root / "latest.json")
    except common.FwlabError as exc:
        violations.append(f"latest: {exc.code}: {exc.message}")
        return result(False)
    latest_path = root / "latest.json"
    latest_hash_at_start = common.sha256_file(latest_path)
    if not isinstance(latest, dict) or latest.get("schema") != LATEST_SCHEMA:
        violations.append("latest.schema 非法")
        return result(False)
    entries = latest.get("targets")
    if not isinstance(entries, dict) or not isinstance(entries.get(target_id), dict):
        violations.append(f"latest.targets 缺少 {target_id}")
        return result(False)
    summary = entries[target_id]

    report_path_value = summary.get("report_path")
    if not isinstance(report_path_value, str) or not report_path_value.strip():
        violations.append("latest.report_path: 必须是非空字符串")
        return result(False)
    try:
        report_path = common.resolve_inside(root, report_path_value)
    except common.FwlabError as exc:
        violations.append(f"latest.report_path: {exc.message}")
        return result(False)
    if not report_path.is_file():
        violations.append(f"latest.report_path: 报告不存在 {report_path_value}")
        return result(False)
    raw_report_hash = common.sha256_file(report_path)
    if summary.get("report_sha256") != raw_report_hash:
        violations.append("latest.report_sha256 与报告原始字节不一致")
    try:
        report_doc = common.read_json(report_path)
    except common.FwlabError as exc:
        violations.append(f"report: {exc.code}: {exc.message}")
        return result(False)
    if not isinstance(report_doc, dict):
        violations.append("report: 必须是对象")
        return result(False)
    snapshot.update({
        "report_id": report_doc.get("report_id"),
        "report_sha256": raw_report_hash,
        "report_path": report_path_value,
        "mode": report_doc.get("mode"),
        "verdict": report_doc.get("verdict"),
        "executed": report_doc.get("executed") is True,
        "basic_eligible": bool(evaluate_report_g7_basic(report_doc).get("eligible")),
        "report": report_doc,
    })

    logs_verified = True
    try:
        _validate_log_paths(report_doc, report_path.parent, verify_files=True)
    except common.FwlabError as exc:
        logs_verified = False
        violations.append(f"logs: {exc.code}: {exc.message}")
    violations.extend(validate_report_shape(
        report_doc,
        # 哈希/大小未通过的正文不能用于 marker 真实性判定。
        report_dir=report_path.parent if logs_verified else None,
        target_doc=target,
    ))
    target_doc = report_doc.get("target") if isinstance(report_doc.get("target"), dict) else {}
    if target_doc.get("id") != target_id:
        violations.append("report.target.id 与请求 target 不一致")
    if target_doc.get("mcu") != target["mcu"]["part"]:
        violations.append("report.target.mcu 与 target 配置不一致")
    if target_doc.get("role") != target["role"]:
        violations.append("report.target.role 与 target 配置不一致")

    for field in ("mode", "verdict", "generated_at"):
        if summary.get(field) != report_doc.get(field):
            violations.append(f"latest.{field} 与完整报告不一致")
    image = report_doc.get("image") if isinstance(report_doc.get("image"), dict) else {}
    for field in ("source_set_sha256", "image_set_sha256"):
        if summary.get(field) != image.get(field):
            violations.append(f"latest.{field} 与报告不一致")

    markers = report_doc.get("markers") if isinstance(report_doc.get("markers"), dict) else {}
    expected_markers = target["simulation"]["success_markers"]
    if report_doc.get("mode") == "simulate" and isinstance(markers.get("expected"), list):
        if not set(expected_markers).issubset(set(markers["expected"])):
            violations.append("markers.expected 未包含 target 声明的全部成功标记")
    hardware_boot = report_doc.get("hardware_boot") if isinstance(report_doc.get("hardware_boot"), dict) else {}
    report_scope = report_doc.get("scope") if isinstance(report_doc.get("scope"), dict) else {}
    if report_doc.get("evidence_level") == EVIDENCE_HARDWARE_BOOT or report_scope.get("physical_power_on") is True:
        flash_target = target.get("flash") if isinstance(target.get("flash"), dict) else {}
        serial_target = target.get("serial") if isinstance(target.get("serial"), dict) else {}
        required_boot_markers = (
            flash_target.get("boot_success_markers")
            or serial_target.get("boot_success_markers")
            or target["simulation"]["success_markers"]
        )
        declared_boot_markers = set(
            hardware_boot.get("markers") if _string_list(hardware_boot.get("markers")) else []
        )
        if isinstance(markers.get("found"), list) and _string_list(markers["found"]):
            declared_boot_markers.update(markers["found"])
        if not set(required_boot_markers).issubset(declared_boot_markers):
            violations.append("hardware_boot 标记未覆盖 target 声明的实物启动/自测标记")

    scope = report_scope
    required_scope = scope.get("required_scope", scope.get("required"))
    if required_scope != target["simulation"]["required_scope"]:
        violations.append("scope.required_scope 与 target 配置不一致")
    if scope.get("not_covered") != target["simulation"]["not_covered"]:
        violations.append("scope.not_covered 与 target 配置不一致")

    tool = report_doc.get("tool") if isinstance(report_doc.get("tool"), dict) else {}
    expected_backend = target["simulation"]["backend"]
    if report_doc.get("mode") == "simulate" and expected_backend != "none":
        if tool.get("name") != expected_backend:
            violations.append("tool.name 与 target.simulation.backend 不一致")
        if tool.get("timeout_s") != target["simulation"].get("timeout_s"):
            violations.append("tool.timeout_s 与 target 配置不一致")
        if report_doc.get("verdict") == "pass":
            verified_field = {
                "renode": "platform_verified",
                "qemu": "machine_verified",
            }.get(expected_backend)
            if verified_field and target["simulation"].get(verified_field) is not True:
                violations.append(
                    f"FW_TARGET_SUPPORT_UNVERIFIED: 当前 target 配置 "
                    f"simulation.{verified_field}!=true；报告自证不能替代实测认证"
                )
            if tool.get("target_support_verified") is not True:
                violations.append(
                    "FW_TARGET_SUPPORT_UNVERIFIED: report.tool.target_support_verified!=true"
                )
            if report_doc.get("g7_eligible") is not True:
                violations.append("FW_REPORT_NOT_G7_ELIGIBLE: g7_eligible!=true")

    if _allows_missing_image_hashes(report_doc) and (
        image.get("manifest_sha256") is None
        or image.get("source_set_sha256") is None
        or image.get("image_set_sha256") is None
    ):
        # 这是真实的未执行失败/阻断/取消记录，不是可用于 G7 的完整镜像证据。
        # 不进入清单重算，避免把“清单不存在”的 null 当作解析异常重复掩盖；
        # latest/report/log 完整性仍已在上面校验。
        violations.append(
            "未执行非 pass 报告缺少镜像/源码完整性哈希，不能作为已验证镜像证据"
        )
        return result(True)

    try:
        recorded_manifest_path = image.get("manifest_path")
        if recorded_manifest_path is not None and not isinstance(recorded_manifest_path, str):
            violations.append("report.image.manifest_path 必须是字符串")
        manifest_path = _find_manifest(target, project, work, fw, validation_mode)
        manifest_raw_hash = common.sha256_file(manifest_path)
        manifest = common.read_json(manifest_path)
        if image.get("manifest_sha256") != manifest_raw_hash:
            violations.append("report.image.manifest_sha256 与当前清单原始字节不一致")
        expected_files = current_source_files
        computed_source_hash = None
        try:
            source_result = source_hash.compute_source_set(target, fw)
        except common.FwlabError as source_exc:
            source_current = False
            warning = (
                "source_current=false: 归档中源码树不完整或无法重算 "
                f"({source_exc.code}: {source_exc.message})；不得声称当前源码有效"
            )
            warnings.append(warning)
            if require_current_source:
                violations.append(f"FW_SOURCE_CURRENT_REQUIRED: {warning}")
        else:
            computed_source_hash = source_result["source_set_sha256"]
            source_current = True
            if expected_files is None:
                expected_files = source_result["source_files"]
        enforce_source = bool(
            require_current_source or current_source_hash is not None
            or current_source_files is not None
            or report_doc.get("mode") != "flash"
        )
        validation = images.validate_manifest(
            target,
            manifest,
            fw,
            check_files=False,
            # archive 且未显式要求当前源码时，源码漂移只影响 source_current，
            # 不破坏历史报告/日志/实烧证据的完整性验证。
            current_source_hash=computed_source_hash if enforce_source else None,
            expected_source_files=expected_files if enforce_source else None,
            compare_source_files=enforce_source,
        )
        manifest_doc = validation["manifest"]
        actual_image_set = validation["image_set_sha256"]
        if image.get("image_set_sha256") != actual_image_set:
            violations.append("report.image_set_sha256 与 manifest 不一致")
        if summary.get("image_set_sha256") != actual_image_set:
            violations.append("latest.image_set_sha256 与 manifest 不一致")
        if image.get("source_set_sha256") != manifest_doc.get("source_set_sha256"):
            violations.append("report.source_set_sha256 与 manifest 不一致")

        report_rows = {
            row.get("role"): row for row in image.get("images", [])
            if isinstance(row, dict)
        } if isinstance(image.get("images"), list) else {}
        manifest_rows = {row["role"]: row for row in manifest_doc["images"]}
        if set(report_rows) != set(manifest_rows):
            violations.append("report.image.images 的 role 集合与 manifest 不一致")
        for role, manifest_image in manifest_rows.items():
            report_image = report_rows.get(role)
            if not isinstance(report_image, dict):
                continue
            for field in ("sha256", "size_bytes"):
                if report_image.get(field) != manifest_image.get(field):
                    violations.append(f"report image {role}.{field} 与 manifest 不一致")

        if current_source_hash is not None:
            if not isinstance(current_source_hash, str) or not common.HEX64_RE.match(current_source_hash):
                violations.append("current_source_hash 不是 64 位 hex")
            elif image.get("source_set_sha256") != current_source_hash:
                source_current = False
                violations.append("report.source_set_sha256 与当前源码集不一致")
        if computed_source_hash is not None and image.get("source_set_sha256") != computed_source_hash:
            source_current = False
            warning = "source_current=false: 报告绑定的源码哈希与当前源码不一致"
            if warning not in warnings:
                warnings.append(warning)
            if require_current_source:
                violations.append("FW_SOURCE_CURRENT_REQUIRED: 归档源码与报告绑定的 source_set_sha256 不一致")
        elif computed_source_hash is not None and manifest_doc.get("source_set_sha256") != computed_source_hash:
            source_current = False
            if require_current_source:
                violations.append("FW_SOURCE_CURRENT_REQUIRED: 当前源码与 manifest 绑定不一致")

        if validation_mode == "workspace":
            images.validate_manifest(target, manifest_doc, fw, check_files=True)
    except common.FwlabError as exc:
        violations.append(f"manifest/image: {exc.code}: {exc.message}")
        if exc.code in {
            "FW_SOURCE_DIRTY", "FW_SOURCE_MISSING", "FW_PATH_UNSAFE", "FW_INPUT_MISSING"
        }:
            source_current = False
            if (require_current_source and validation_mode == "archive"
                    and exc.code == "FW_SOURCE_DIRTY"):
                violations.append("FW_SOURCE_CURRENT_REQUIRED: 归档源码与构建记录不一致")

    # 验证期间 latest 被其他任务更新或报告被替换时，本次结果不能作为
    # 同一快照的证据。重新计算原始字节哈希，要求调用方重试。
    try:
        latest_hash_at_end = common.sha256_file(latest_path)
        report_hash_at_end = common.sha256_file(report_path)
    except OSError as exc:
        violations.append(f"FW_REPORT_CHANGED_DURING_VERIFICATION: {exc}")
    else:
        if latest_hash_at_end != latest_hash_at_start:
            violations.append(
                "FW_LATEST_CHANGED_DURING_VERIFICATION: latest.json 在验证期间变化，请重试"
            )
        if report_hash_at_end != raw_report_hash:
            violations.append(
                "FW_REPORT_CHANGED_DURING_VERIFICATION: report.json 在验证期间变化，请重试"
            )
    return result(True)


@dataclass
class VerificationResult:
    ok: bool
    violations: list[str]
    mode: str
    image_binaries_included: bool
    rerun_simulation_requires_build: bool
    source_current: bool | None = None
    warnings: list[str] | None = None
    report_id: str | None = None
    report_sha256: str | None = None
    report_path: str | None = None
    report_mode: str | None = None
    verdict: str | None = None
    executed: bool | None = None
    basic_eligible: bool = False
    report: dict[str, Any] | None = None

    def as_dict(self) -> dict[str, Any]:
        return {
            "ok": self.ok,
            "violations": self.violations,
            "mode": self.mode,
            "image_binaries_included": self.image_binaries_included,
            "rerun_simulation_requires_build": self.rerun_simulation_requires_build,
            "source_current": self.source_current,
            "warnings": list(self.warnings or []),
            "report_id": self.report_id,
            "report_sha256": self.report_sha256,
            "report_path": self.report_path,
            "report_mode": self.report_mode,
            "verdict": self.verdict,
            "executed": self.executed,
            "basic_eligible": self.basic_eligible,
        }


def verify_latest(
    fwlab_root: str | os.PathLike[str],
    target_id: str,
    project_root: str | os.PathLike[str],
    firmware_root: str | os.PathLike[str] | None = None,
    current_source_hash: str | None = None,
    current_source_files: list[str] | None = None,
    validation_mode: str = "workspace",
    require_current_source: bool | None = None,
    target_directories: list[str | os.PathLike[str]] | None = None,
    target_document: Mapping[str, Any] | None = None,
) -> VerificationResult:
    """验证 latest 指向的完整报告。

    workspace 默认要求当前源码与实际镜像匹配；archive 默认尽可能重算源码，
    源码树缺失时给出 source_current=false + warning 而不假装已验证。
    require_current_source=true 时，archive 缺源码或不匹配均为违规。
    """
    if validation_mode not in ("workspace", "archive"):
        raise common.FwlabError("FW_INPUT_INVALID", "validation_mode 只能是 workspace/archive")
    snapshot: dict[str, Any] = {}
    try:
        verified = _verify_latest_impl(
            fwlab_root,
            target_id,
            project_root,
            firmware_root,
            current_source_hash=current_source_hash,
            current_source_files=current_source_files,
            validation_mode=validation_mode,
            require_current_source=require_current_source,
            target_directories=target_directories,
            target_document=target_document,
        )
        ok = verified["ok"]
        violations = verified["violations"]
        source_current = verified["source_current"]
        warnings = verified["warnings"]
        snapshot = {key: verified.get(key) for key in (
            "report_id", "report_sha256", "report_path", "mode", "verdict",
            "executed", "basic_eligible", "report",
        )}
    except (common.FwlabError, TypeError, ValueError, OSError) as exc:
        code = getattr(exc, "code", None) or type(exc).__name__
        message = getattr(exc, "message", None) or str(exc)
        ok, violations = False, [f"verify: {code}: {message}"]
        source_current, warnings = None, []

    binaries_included = False
    if validation_mode == "workspace":
        binaries_included = ok
    else:
        # archive 不因缺少 bin 判失败，但如实报告是否带齐实际镜像。
        try:
            fw = _resolve_firmware_root(Path(fwlab_root).resolve(strict=False), firmware_root)
            target = (profiles.validate_target(target_document, expected_id=target_id)
                      if target_document is not None else profiles.get_target(
                          target_id, project_root=project_root,
                          explicit_directories=target_directories,
                      ))
            required_paths = [
                output["path"] for output in target["build"]["outputs"]
                if output.get("required") is True
            ]
            binaries_included = bool(required_paths) and all(
                common.resolve_inside(fw, rel).is_file() for rel in required_paths
            )
        except (common.FwlabError, TypeError, ValueError, OSError):
            binaries_included = False
    return VerificationResult(
        ok=ok,
        violations=violations,
        mode=validation_mode,
        image_binaries_included=binaries_included,
        rerun_simulation_requires_build=validation_mode == "archive",
        source_current=source_current,
        warnings=warnings,
        report_id=snapshot.get("report_id"),
        report_sha256=snapshot.get("report_sha256"),
        report_path=snapshot.get("report_path"),
        report_mode=snapshot.get("mode"),
        verdict=snapshot.get("verdict"),
        executed=snapshot.get("executed"),
        basic_eligible=bool(snapshot.get("basic_eligible")),
        report=snapshot.get("report"),
    )
