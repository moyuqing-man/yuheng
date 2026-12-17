# -*- coding: utf-8 -*-
"""纯可视化流程演练：不调用任何外部工具，不连接或操作硬件。"""

from __future__ import annotations

import threading
from pathlib import Path
from typing import Any, Mapping

from .. import common, report as report_mod

SCENARIOS = {"wrong_chip", "hash_mismatch", "missing_swd"}
SCENARIO_STAGE = {
    "wrong_chip": "prepare",
    "hash_mismatch": "image",
    "missing_swd": "pcb",
}
STAGES = ("prepare", "image", "pcb", "erase", "write", "verify")
_DEMO_STAGES = {"erase", "write", "verify"}
_STAGE_NAMES = {
    "prepare": "准备与目标芯片核对（演练）",
    "image": "镜像记录核对（演练）",
    "pcb": "网表/SWD 预检（真实只读结果 + 演练）",
    "erase": "擦除流程（假设性演示）",
    "write": "写入流程（假设性演示）",
    "verify": "读回校验流程（假设性演示）",
}
_STAGE_IDS = {
    "prepare": "FW-VIS-PREPARE",
    "image": "FW-VIS-IMAGE",
    "pcb": "FW-VIS-PCB",
    "erase": "FW-VIS-ERASE",
    "write": "FW-VIS-WRITE",
    "verify": "FW-VIS-VERIFY",
}
_BLOCKED_CODES = {
    "FW_IMAGE_MISSING", "FW_IMAGE_MANIFEST_MISSING", "FW_INPUT_MISSING",
    "FW_SOURCE_MISSING", "FW_NETLIST_MISSING", "FW_PINMAP_MISSING",
    "FW_BOARD_PINS_MISSING", "FW_PCB_CHECK_MISSING",
}


def _manifest_parts(
    manifest_info: Mapping[str, Any], *, allow_missing: bool = False
) -> tuple[dict[str, Any], str | None, str | None]:
    """读取清单摘要；null 是否可接受最终由 report builder 按 verdict 校验。"""
    del allow_missing  # 保留 P2 调用兼容；规则统一在 report 层执行。
    if isinstance(manifest_info.get("manifest"), Mapping):
        manifest = dict(manifest_info["manifest"])
        manifest_hash = manifest_info.get("manifest_sha256")
        image_set_hash = manifest_info.get("image_set_sha256")
    else:
        manifest = dict(manifest_info)
        manifest_hash = manifest_info.get("manifest_sha256")
        image_set_hash = manifest_info.get("image_set_sha256")
    for value, field in (
        (manifest_hash, "manifest_sha256"),
        (image_set_hash, "image_set_sha256"),
    ):
        if value is not None and (
            not isinstance(value, str) or not common.HEX64_RE.match(value)
        ):
            raise common.FwlabError("FW_CONTRACT_INVALID", f"visual {field} 非法")
    source_hash = manifest.get("source_set_sha256")
    if source_hash is not None and (
        not isinstance(source_hash, str) or not common.HEX64_RE.match(source_hash)
    ):
        raise common.FwlabError("FW_CONTRACT_INVALID", "visual source_set_sha256 非法")
    if not isinstance(manifest.get("images"), list):
        raise common.FwlabError("FW_CONTRACT_INVALID", "visual manifest 缺少 images")
    return manifest, manifest_hash, image_set_hash


def run_visual(
    task_dir: str | Path,
    target: dict[str, Any],
    manifest_info: Mapping[str, Any],
    precheck: Mapping[str, Any] | None,
    scenario: str | None = None,
    cancel_event: threading.Event | None = None,
    allow_missing_hashes: bool = False,
    pcb_result: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    """写 logs/visual.log 并返回 fwlab-report@1；绝不执行外部命令。

    真实预检失败会留在对应阶段的 false 检查中，但后续 erase/write/verify 仍可
    作为“假设性演示”播完；这些阶段的 true 只表示演示步骤完成，不表示预检通过
    或执行过硬件操作。visual pass 仅表示完整演练且预检通过，G7 始终无资格。
    """
    if scenario not in (None, *SCENARIOS):
        raise common.FwlabError(
            "FW_INPUT_INVALID", f"未知演练故障场景: {scenario}",
            details={"allowed": sorted(SCENARIOS)},
        )
    directory = Path(task_dir).resolve(strict=True)
    log_dir = common.ensure_dir(directory / "logs")
    log_path = log_dir / "visual.log"
    manifest, manifest_hash, image_set_hash = _manifest_parts(
        manifest_info, allow_missing=allow_missing_hashes
    )
    pre = dict(precheck or {})
    raw_pcb = pcb_result if pcb_result is not None else pre.get("pcb")
    if raw_pcb is None:
        raw_pcb = pre.get("pcb_check")
    if raw_pcb is None and any(key in pre for key in ("blocking_codes", "board", "swd")):
        raw_pcb = pre
    pcb = raw_pcb if isinstance(raw_pcb, Mapping) else {}
    image_pre = pre.get("image") if isinstance(pre.get("image"), Mapping) else {}
    top_error = pre.get("error") if isinstance(pre.get("error"), Mapping) else {}
    top_code = str(top_error.get("code") or "")
    pcb_codes = {
        "FW_PCB_CHECK_FAILED", "FW_SWD_MISSING", "FW_UART_MISMATCH",
        "FW_NETLIST_MISSING", "FW_NETLIST_INVALID", "FW_NETLIST_NET_MISSING",
        "FW_COMPONENT_MISSING", "FW_CONNECTOR_MISMATCH", "FW_PINMAP_MISSING",
        "FW_PINMAP_INVALID", "FW_PINMAP_NET_MISMATCH", "FW_BOARD_PINS_MISSING",
        "FW_BOARD_PINS_INVALID", "FW_BOARD_PINS_MISMATCH", "FW_MCU_MISMATCH",
        "FW_TARGET_MISMATCH", "FW_NC_REASON_MISSING",
    }
    image_codes = {
        "FW_IMAGE_MISSING", "FW_IMAGE_MANIFEST_MISSING", "FW_IMAGE_HASH_MISMATCH",
        "FW_IMAGE_INVALID", "FW_IMAGE_TOO_LARGE", "FW_SOURCE_DIRTY",
        "FW_SOURCE_MISSING", "FW_MANIFEST_HASH_MISMATCH", "FW_IMAGE_SET_MISMATCH",
    }
    pcb_failed = bool(
        pcb.get("pass") is False
        or pcb.get("status") in ("fail", "blocked")
        or (pre.get("ready") is False and top_code in pcb_codes)
    )
    image_failed = bool(
        image_pre.get("pass") is False
        or (pre.get("ready") is False and top_code in image_codes)
    )

    lines: list[str] = []
    checks: list[dict[str, Any]] = []
    failures: list[dict[str, Any]] = []
    cancelled = False

    def log(stage: str, message: str) -> None:
        lines.append(
            f"[VISUAL-ONLY] {common.utc_now_iso()} stage={stage} {message}；"
            "演练，未操作硬件"
        )

    def add(stage: str, passed: bool, detail: str) -> None:
        checks.append({
            "id": _STAGE_IDS[stage],
            "name": _STAGE_NAMES[stage],
            "pass": bool(passed),
            "detail": detail,
        })

    def record_failure(
        stage: str, code: str, message: str, *, injected: bool = False
    ) -> None:
        failures.append({
            "stage": stage,
            "code": code,
            "message": message,
            "injected": injected,
            "verdict": "blocked" if code in _BLOCKED_CODES else "fail",
        })
        log(stage, f"记录{'注入故障' if injected else '真实预检失败'}：{code}: {message}")

    log("prepare", "开始可视化演练；不调用 QEMU/Renode/esptool/OpenOCD，不打开串口")

    for stage in STAGES:
        if cancel_event is not None and cancel_event.is_set():
            cancelled = True
            add(stage, False, "已取消；未完成该演练步骤，未操作硬件")
            log(stage, "收到取消请求，停止后续演练")
            continue
        if cancelled:
            add(stage, False, "前序已取消；未操作硬件")
            continue

        if stage == "prepare":
            details: list[str] = []
            if pre.get("ready") is False and not pcb_failed and not image_failed:
                code = top_code or "FW_PRECHECK_FAILED"
                message = str(top_error.get("message") or "prepare 预检未通过")
                detail = f"真实 prepare 预检失败：{message}"
                record_failure(stage, code, detail)
                details.append(detail)
            if scenario == "wrong_chip":
                detail = "故障注入：模拟识别到错误芯片；未连接或读取真实芯片"
                record_failure(stage, "FW_CHIP_MISMATCH", detail, injected=True)
                details.append(detail)
            if details:
                add(stage, False, "；".join(details) + "；未操作硬件")
            else:
                expected = target["mcu"]["part"]
                add(stage, True, f"目标档案为 {expected}；仅核对配置，未识别真实芯片")
                log(stage, f"目标配置 {expected}；真实芯片识别未执行")
            continue

        if stage == "image":
            details = []
            if image_failed:
                error = image_pre.get("error") if isinstance(image_pre.get("error"), Mapping) else {}
                if not error and top_code in image_codes:
                    error = top_error
                code = str(error.get("code") or "FW_IMAGE_HASH_MISMATCH")
                message = str(error.get("message") or "镜像/源码预检失败")
                detail = f"真实镜像/源码预检失败：{message}"
                record_failure(stage, code, detail)
                details.append(detail)
            if scenario == "hash_mismatch":
                detail = "故障注入：模拟镜像 SHA-256 不匹配；未修改镜像或执行烧录"
                record_failure(stage, "FW_IMAGE_HASH_MISMATCH", detail, injected=True)
                details.append(detail)
            if details:
                add(stage, False, "；".join(details) + "；后续仍以假设性演示播完，未操作硬件")
            else:
                count = len(manifest.get("images") or [])
                add(stage, True, f"复用已有 prepare 结果：{count} 条镜像记录；visual 本身未重算哈希")
                log(stage, "镜像记录来自已有清单/prepare 校验；本步骤不执行真实写入")
            continue

        if stage == "pcb":
            details = []
            if not pcb:
                code = "FW_PCB_CHECK_MISSING"
                detail = "未提供真实 PCB 预检结果；不得把未检查冒充通过"
                record_failure(stage, code, detail)
                details.append(detail)
            elif pcb.get("pass") is not True and pcb.get("status") != "not_applicable":
                codes = pcb.get("blocking_codes") if isinstance(pcb.get("blocking_codes"), list) else []
                code = next(
                    (item for item in codes if item != "FW_PCB_CHECK_FAILED"),
                    "FW_PCB_CHECK_FAILED",
                )
                failed = [
                    check for check in pcb.get("checks", [])
                    if isinstance(check, dict) and check.get("pass") is False
                ]
                pcb_detail = failed[0].get("detail") if failed else "PCB/网表预检失败"
                detail = f"真实只读预检失败：{pcb_detail}"
                record_failure(stage, code, detail)
                details.append(detail)
            if scenario == "missing_swd":
                detail = "故障注入：模拟缺少 SWDIO/SWCLK/NRST/GND 连接；未测量真实电路"
                record_failure(stage, "FW_SWD_MISSING", detail, injected=True)
                details.append(detail)
            if details:
                add(stage, False, "；".join(details) + "；不推断封装脚号，未操作硬件")
            elif pcb.get("status") == "not_applicable":
                add(stage, True, "ESP32-S3 bring-up 无板级网表：not_applicable；未套用 STM32 网表")
                log(stage, "板级网表检查 not_applicable；封装脚号结论不适用")
            else:
                add(stage, True, "真实只读网表/pinmap/头文件/NC 检查通过；不代表封装脚号已核对")
                log(stage, "网络级检查通过；package_pin_verified=false，真实烧录仍阻断")
            continue

        verbs = {
            "erase": "假设性演示：仅展示清单声明区域的擦除流程；未发送擦除命令",
            "write": "假设性演示：按 manifest offsets 展示写入流程；未发送写 Flash 命令",
            "verify": "假设性演示：展示读回比对流程；未读取、校验或修改真实芯片",
        }
        # 即使真实预检失败，这里也只表示演示步骤本身已播完，绝不表示预检通过。
        add(stage, True, verbs[stage] + "；演示步骤完成，未操作硬件")
        log(stage, verbs[stage])

    primary = None
    if failures:
        if scenario in SCENARIO_STAGE:
            wanted = SCENARIO_STAGE[scenario]
            primary = next((item for item in failures if item["stage"] == wanted and item["injected"]), None)
        primary = primary or failures[0]
    demo_completed = not cancelled
    if cancelled:
        verdict = "cancelled"
        error = {"code": "FW_CANCELLED", "message": "可视化演练被取消"}
        failed_stage = None
    elif primary is not None:
        verdict = primary["verdict"]
        error = {"code": primary["code"], "message": primary["message"]}
        failed_stage = primary["stage"]
    else:
        verdict = "pass"
        error = None
        failed_stage = None
        log("verify", "演示流程完成且所提供的真实预检通过；没有真实擦除、写入、读回或上电")
    if primary is not None:
        log("verify", "假设性后续演示已播完；真实预检失败仍保留，不能视为通过")

    log_text = "\n".join(lines) + "\n"
    log_path.write_text(log_text, encoding="utf-8")
    # 同步到主执行日志，CLI/UI 用默认 offset 即可增量读取；visual.log 仍保留
    # 为报告引用的独立证据文件。
    with open(directory / "logs" / "worker.log", "a", encoding="utf-8", newline="") as worker:
        worker.write(log_text)
    log_size = log_path.stat().st_size
    log_record = {
        "name": "visual",
        "path": "logs/visual.log",
        "sha256": common.sha256_file(log_path),
        "size_bytes": log_size,
    }
    netlist_hash = None
    if isinstance(pcb.get("netlist"), Mapping):
        value = pcb["netlist"].get("sha256")
        if isinstance(value, str) and common.HEX64_RE.match(value):
            netlist_hash = value

    doc = report_mod.build_report(
        target,
        task_id=directory.name,
        mode="visual",
        verdict=verdict,
        executed=False,
        manifest=manifest,
        manifest_sha256=manifest_hash,
        image_set_sha256=image_set_hash,
        tool={
            "name": "visual",
            "version": "built-in",
            "path_kind": "configured",
            "command_argv": [],
            "timeout_s": None,
        },
        markers_found=[],
        logs=[log_record],
        checks=checks,
        error=error,
        hardware={"present": False, "port": None, "probe": None, "chip_id": None},
        evidence_level=report_mod.EVIDENCE_VISUAL_ONLY,
        pcb_netlist_sha256=netlist_hash,
        scope_simulated=[],
        extra={
            "g7_eligible": False,
            "extra": {
                "scenario": scenario,
                "injected_failure": scenario,
                "visual_only": True,
                "executed_external_tools": False,
                "physical_actions": False,
                "stage_order": list(STAGES),
                "failed_stage": failed_stage,
                "failed_stages": sorted({item["stage"] for item in failures}),
                "precheck_failures": failures,
                "demo_completed": demo_completed,
                "pcb_status": pcb.get("status", "not_run"),
                "package_pin_verified": False,
            },
            "pcb": {
                "status": pcb.get("status"),
                "pass": pcb.get("pass"),
                "blocking_codes": pcb.get("blocking_codes", []),
                "package_pin_verified": False,
            } if pcb else None,
        },
    )
    doc["checks"] = list(checks)
    doc["g7_eligible"] = False
    return doc
