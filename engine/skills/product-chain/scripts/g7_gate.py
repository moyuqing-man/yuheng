"""G7 闭合判定：固件与接线 + 功能测试记录 + spec v1→v2 改版闭环。

读取 work/firmware、work/test、spec/atlas4 的产物，写 gates/G7.json；
带 --package 时把固件/测试/spec v2 同步进交付包，刷新 MANIFEST、G13 统计、
gates/index.json 与 chain_report.json。不改写旧链 deliverables/*-chain/。
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
from datetime import datetime

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
# 同目录的 chain.py 是产品链编排脚本，而仓库根 chain/ 是 fwlab 命名空间。
# 脚本启动时 sys.path[0]=HERE，普通 import chain 会拿到编排脚本；这里为根
# chain 建立明确的 namespace package 路径，rebuild 仍可按文件位置加载编排器。
import types  # noqa: E402
_root_chain = sys.modules.get("chain")
if _root_chain is None or not hasattr(_root_chain, "__path__"):
    _root_chain = types.ModuleType("chain")
    _root_chain.__path__ = [os.path.join(ROOT, "chain")]
    _root_chain.__package__ = "chain"
    sys.modules["chain"] = _root_chain
if ROOT not in sys.path:
    sys.path.insert(0, ROOT)
if HERE not in sys.path:
    sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, save_json, utf8_stdout
from chain.fwlab import common as fw_common, profiles as fw_profiles
from chain.fwlab import report as fw_report, source_hash as fw_source_hash


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def count_files(root: str):
    n = 0
    size = 0
    for base, _, files in os.walk(root):
        for fn in files:
            n += 1
            try:
                size += os.path.getsize(os.path.join(base, fn))
            except OSError:
                pass
    return n, size


def copy_file(src: str, dst: str) -> None:
    ensure_dir(os.path.dirname(dst))
    shutil.copy2(src, dst)


FW_NA_VALUES = {"none", "off", "na"}
STALE_MARKERS = (
    "source_set_sha256", "manifest_sha256", "image_set_sha256",
    "report_sha256", "image hash", "镜像 sha-256", "镜像大小",
    "与当前源码", "与 manifest 绑定不一致", "与清单不一致",
    "与报告不一致", "latest.", "FW_SOURCE_CURRENT_REQUIRED",
)
BLOCKED_MARKERS = (
    "FW_TOOL_MISSING", "FW_PLATFORM_UNVERIFIED", "FW_IMAGE_MANIFEST_MISSING",
    "FW_IMAGE_MISSING", "FW_INPUT_MISSING", "工具", "平台", "无法加载",
)


def _json_file(path: str) -> tuple[dict, str | None]:
    if not os.path.isfile(path):
        return {}, None
    try:
        doc = load_json(path)
    except Exception as exc:  # 损坏的输入不能被当成“未配置”而悄悄跳过。
        return {}, f"{os.path.basename(path)} 无法解析: {exc}"
    if not isinstance(doc, dict):
        return {}, f"{os.path.basename(path)} 必须是 JSON 对象"
    return doc, None


def _normalize_target_ids(value) -> list[str] | None:
    if value is None or value == "":
        return None
    if isinstance(value, str):
        text = value.strip()
        if not text:
            return None
        if text.startswith("["):
            try:
                value = json.loads(text)
            except json.JSONDecodeError:
                value = None
        else:
            value = [part.strip() for part in text.split(",") if part.strip()]
    if not isinstance(value, list) or not all(
        isinstance(item, str) and item.strip() for item in value
    ):
        raise ValueError("required_targets 必须是 target id 字符串数组或逗号分隔字符串")
    return [item.strip() for item in value]


def _required_from_document(doc: dict):
    candidates = [
        doc.get("firmware_simulation"),
        (doc.get("capabilities") or {}).get("firmware_simulation")
        if isinstance(doc.get("capabilities"), dict) else None,
        (doc.get("product") or {}).get("capabilities", {}).get("firmware_simulation")
        if isinstance(doc.get("product"), dict)
        and isinstance(doc["product"].get("capabilities"), dict) else None,
    ]
    for section in candidates:
        if isinstance(section, dict) and "required_targets" in section:
            return _normalize_target_ids(section.get("required_targets"))
        if isinstance(section, list):
            return _normalize_target_ids(section)
    if "required_targets" in doc:
        return _normalize_target_ids(doc.get("required_targets"))
    return None


def _profile_path(env: dict, project_root: str | None) -> str:
    profile_path = env.get("PRODUCTCHAIN_PROFILE", "").strip()
    if profile_path and not os.path.isabs(profile_path):
        profile_path = os.path.join(project_root or ROOT, profile_path)
    return profile_path


def product_firmware_na(
    work_dir: str, env: dict, project_root: str | None = None
) -> bool:
    """env 显式值优先；否则直接读产品档案，不能依赖 chain 进程注入。"""
    raw = env.get("PRODUCTCHAIN_FIRMWARE", "").strip().lower()
    if raw:
        return raw in FW_NA_VALUES
    profile_path = _profile_path(env, project_root)
    candidates = []
    if profile_path:
        candidates.append(profile_path)
    candidates.append(os.path.join(work_dir, "profile.json"))
    for path in candidates:
        doc, _ = _json_file(path)
        value = (doc.get("capabilities") or {}).get("firmware") \
            if isinstance(doc.get("capabilities"), dict) else None
        if isinstance(value, str) and value.strip():
            return value.strip().lower() in FW_NA_VALUES
    return False


def _target_mcu_map(doc: dict) -> dict[str, str]:
    section = doc.get("firmware_simulation")
    if not isinstance(section, dict):
        capabilities = doc.get("capabilities")
        section = capabilities.get("firmware_simulation") \
            if isinstance(capabilities, dict) else None
    raw = section.get("target_mcus") if isinstance(section, dict) else None
    if not isinstance(raw, dict):
        return {}
    return {str(key): str(value).strip() for key, value in raw.items()
            if isinstance(value, str) and value.strip()}


def resolve_required_targets(
    work_dir: str,
    spec_repo: str = "",
    env: dict | None = None,
    project_root: str | None = None,
) -> tuple[list[str] | None, str, str | None]:
    """返回 (ids, source, error)；ids=None 表示未显式配置，交给 MCU 匹配。"""
    env = os.environ if env is None else env
    raw = env.get("PRODUCTCHAIN_FW_SIM_TARGETS", "")
    if raw and raw.strip():
        try:
            ids = _normalize_target_ids(raw)
        except ValueError as exc:
            return None, "env:PRODUCTCHAIN_FW_SIM_TARGETS", str(exc)
        if ids is None:
            return None, "env:PRODUCTCHAIN_FW_SIM_TARGETS", "值不能为空"
        return ids, "env:PRODUCTCHAIN_FW_SIM_TARGETS", None

    profile_path = env.get("PRODUCTCHAIN_PROFILE", "").strip()
    if profile_path:
        if not os.path.isabs(profile_path):
            profile_path = os.path.join(project_root or ROOT, profile_path)
        profile, error = _json_file(profile_path)
        if error:
            return None, "profile", error
        try:
            ids = _required_from_document(profile)
        except ValueError as exc:
            return None, "profile", str(exc)
        if ids is not None:
            return ids, f"profile:{profile_path}", None

    work_profile = os.path.join(work_dir, "profile.json")
    profile, error = _json_file(work_profile)
    if error:
        return None, "work/profile.json", error
    if profile:
        try:
            ids = _required_from_document(profile)
        except ValueError as exc:
            return None, "work/profile.json", str(exc)
        if ids is not None:
            return ids, "work/profile.json", None

    if spec_repo:
        spec, error = _json_file(os.path.join(spec_repo, "spec.v2.json"))
        if error:
            return None, "spec.v2.json", error
        if spec:
            try:
                ids = _required_from_document(spec)
            except ValueError as exc:
                return None, "spec.v2.json", str(exc)
            if ids is not None:
                return ids, "spec.v2.json", None
    return None, "mcu-match", None


def product_target_mcus(
    work_dir: str,
    spec_repo: str,
    env: dict,
    project_root: str | None,
) -> dict[str, str]:
    """读取产品档案为多 MCU 必需 target 提供的显式映射。"""
    profile_path = _profile_path(env, project_root)
    paths = []
    if profile_path:
        paths.append(profile_path)
    paths.append(os.path.join(work_dir, "profile.json"))
    if spec_repo:
        paths.append(os.path.join(spec_repo, "spec.v2.json"))
    for path in paths:
        doc, error = _json_file(path)
        if not error and doc:
            mapping = _target_mcu_map(doc)
            if mapping:
                return mapping
    return {}


def read_firmware_mcu(firmware_dir: str) -> tuple[str | None, str, str | None]:
    values: list[tuple[str, str]] = []
    pinmap_path = os.path.join(firmware_dir, "pinmap.json")
    pinmap, error = _json_file(pinmap_path)
    if error:
        return None, "pinmap.json", error
    mcu = pinmap.get("mcu")
    if isinstance(mcu, dict):
        mcu = mcu.get("part")
    if isinstance(mcu, str) and mcu.strip():
        values.append((mcu.strip(), "pinmap.json"))

    header = os.path.join(firmware_dir, "include", "board_pins.h")
    if os.path.isfile(header):
        try:
            text = open(header, "r", encoding="utf-8", errors="replace").read()
        except OSError as exc:
            return None, "board_pins.h", f"无法读取: {exc}"
        import re
        match = re.search(r'^\s*#\s*define\s+FC_MCU_NAME\s+"([^"]+)"', text, re.M)
        if match:
            values.append((match.group(1).strip(), "board_pins.h:FC_MCU_NAME"))
    distinct = {value for value, _ in values}
    if len(distinct) > 1:
        return None, "pinmap+board_pins.h", "MCU 声明不一致: " + ", ".join(
            f"{value}({source})" for value, source in values
        )
    if values:
        return values[0][0], values[0][1], None
    return None, "pinmap+board_pins.h", "未找到可确认的 MCU 字符串"


def _target_snapshot_dirs(fwlab_root: str, archive: bool) -> list[str]:
    # 显式目录只包含 G7/export 生成的固定 targets 快照；不会接受任意 CLI 目录。
    return [os.path.join(fwlab_root, "targets")] if archive else []


def _load_target(target_id: str, project_root: str, fwlab_root: str, archive: bool):
    if archive:
        single = os.path.join(fwlab_root, "target.json")
        if os.path.isfile(single):
            doc, error = _json_file(single)
            if error:
                raise fw_common.FwlabError("FW_TARGET_INVALID", error)
            if doc.get("id") == target_id:
                return fw_profiles.validate_target(doc, expected_id=target_id)
    return fw_profiles.get_target(
        target_id,
        project_root=project_root,
        explicit_directories=_target_snapshot_dirs(fwlab_root, archive),
    )


def _read_latest_summary(fwlab_root: str, target_id: str):
    latest_path = os.path.join(fwlab_root, "latest.json")
    latest, error = _json_file(latest_path)
    if error:
        return None, None, None, error
    entries = latest.get("targets") if isinstance(latest.get("targets"), dict) else {}
    summary = entries.get(target_id)
    return latest, summary if isinstance(summary, dict) else None, entries, None


def _read_report_from_summary(fwlab_root: str, summary):
    if not isinstance(summary, dict) or not isinstance(summary.get("report_path"), str):
        return None, None
    try:
        path = fw_common.resolve_inside(fwlab_root, summary["report_path"])
        if not path.is_file():
            return None, path
        doc = fw_common.read_json(path)
        return (doc if isinstance(doc, dict) else None), path
    except (fw_common.FwlabError, OSError, ValueError):
        return None, None


def _violation(code: str, target_id: str, detail: str, **values) -> dict:
    row = {"code": code, "target": target_id, "detail": detail[:900]}
    for key in ("expected", "actual", "report_id"):
        if values.get(key) is not None:
            row[key] = str(values[key])[:300]
    return row


def _classify_verify_failure(
    target_id: str,
    target: dict,
    report_doc: dict | None,
    result: fw_report.VerificationResult,
    current_source_hash: str | None,
) -> tuple[str, str, dict]:
    violations = list(result.violations)
    joined = "\n".join(violations)
    error = report_doc.get("error") if isinstance(report_doc, dict) else None
    error_code = error.get("code") if isinstance(error, dict) else ""
    error_message = error.get("message") if isinstance(error, dict) else ""
    report_target = (report_doc.get("target") or {}) if isinstance(report_doc, dict) else {}
    verdict = report_doc.get("verdict") if isinstance(report_doc, dict) else None
    executed = report_doc.get("executed") is True if isinstance(report_doc, dict) else False
    expected_mcu = target.get("mcu", {}).get("part")
    if report_target.get("id") not in (None, target_id) or (
        report_target.get("mcu") not in (None, expected_mcu)
    ) or "FW_TARGET_MISMATCH" in joined or "target.id" in joined or "target.mcu" in joined:
        return "FW_SIM_TARGET_MISMATCH", (
            f"必需 target={target_id}, MCU={expected_mcu}; "
            f"报告 target={report_target.get('id')!r}, MCU={report_target.get('mcu')!r}"
        ), {"expected": f"{target_id}/{expected_mcu}",
            "actual": f"{report_target.get('id')}/{report_target.get('mcu')}"}

    # 独立重算当前源码。blocked 报告本身尚未执行，主因仍是环境/条件阻断；
    # 源码漂移作为 expected/actual 上下文保留。pass/fail 报告的过期则以
    # STALE 为主，避免拿旧执行结果冒充当前源码证据。
    report_source = ((report_doc.get("image") or {}).get("source_set_sha256")
                     if isinstance(report_doc, dict) else None)
    source_changed = bool(
        current_source_hash and report_source and report_source != current_source_hash
    )
    source_values = {
        "expected": report_source, "actual": current_source_hash,
    } if source_changed else {}
    if source_changed and verdict != "blocked":
        return "FW_SIM_STALE", (
            f"source_set_sha256 不一致；expected(报告绑定)={report_source}, "
            f"actual(当前源码)={current_source_hash}"
        ), source_values

    if verdict != "blocked" and (
        any(marker in joined for marker in STALE_MARKERS)
        or result.source_current is False
    ):
        context = ""
        if isinstance(report_doc, dict):
            context = (
                f"；报告原始 verdict={report_doc.get('verdict')}, "
                f"executed={report_doc.get('executed')}, error={error_code or 'none'}"
                + (f": {error_message[:240]}" if error_message else "")
            )
        return "FW_SIM_STALE", (
            "当前源码/镜像或报告哈希与报告绑定不一致: " + joined[:500] + context
        )[:900], {}

    scope = (report_doc.get("scope") or {}) if isinstance(report_doc, dict) else {}
    required_scope = target.get("simulation", {}).get("required_scope") or []
    simulated = scope.get("simulated") if isinstance(scope, dict) else None
    if (verdict == "pass" or executed) and (
        "scope.required_scope" in joined or "required_scope" in joined or (
            isinstance(simulated, list)
            and not set(required_scope).issubset(set(simulated))
        )
    ):
        return "FW_SIM_SCOPE_UNSUPPORTED", (
            f"required_scope={required_scope}, simulated={simulated}; "
            "指令仿真范围未覆盖必需项"
        ), {"expected": ",".join(required_scope),
            "actual": ",".join(str(x) for x in (simulated or []))}

    # 已执行的 fail/超时/标记缺失属于 FW_SIM_FAILED；platform_verified=false
    # 只在没有真实执行或明确阻断错误时作为环境阻断证据。
    if verdict != "fail" and (
        (not executed and target.get("simulation", {}).get("platform_verified") is False)
        or error_code in {"FW_TOOL_MISSING", "FW_PLATFORM_UNVERIFIED", "FW_IMAGE_UNLOADABLE"}
        or verdict == "blocked" or (executed is False and verdict != "fail")
        or any(marker in joined for marker in BLOCKED_MARKERS)
    ):
        hash_context = ""
        if source_changed:
            hash_context = (
                f"；source expected={report_source}, actual={current_source_hash}"
            )
        return "FW_SIM_BLOCKED", (
            f"verdict={verdict}, executed={executed}, error={error_code or 'none'}: "
            f"{error_message or joined[:400]}{hash_context}"
        )[:900], source_values

    return "FW_SIM_FAILED", (
        f"verdict={verdict}, executed={executed}, error={error_code or 'none'}: "
        f"{error_message or joined[:650] or '报告未满足 G7 指令仿真条件'}"
    )[:900], {}


def _real_flash_stats(
    fwlab_root: str,
    entries: dict,
    *,
    fw_dir: str,
    project_root: str,
    validation_mode: str,
    require_current_source: bool,
) -> tuple[dict, list[str]]:
    attempted = passed = boot = False
    flash_failed = False
    flash_targets, boot_targets, invalid_targets = [], [], []
    warnings: list[str] = []
    for target_id in sorted(entries):
        _, summary, _, _ = _read_latest_summary(fwlab_root, target_id)
        doc, _ = _read_report_from_summary(fwlab_root, summary)
        if not isinstance(doc, dict) or doc.get("mode") != "flash":
            continue
        try:
            target = _load_target(
                target_id, project_root, fwlab_root, validation_mode == "archive"
            )
            result = fw_report.verify_latest(
                fwlab_root, target_id, project_root,
                firmware_root=fw_dir,
                validation_mode=validation_mode,
                require_current_source=require_current_source,
                target_document=target,
            )
        except (fw_common.FwlabError, ValueError, OSError) as exc:
            result = None
            message = getattr(exc, "message", str(exc))
            warnings.append(f"real_flash {target_id} 无法加载 target/验证: {message}")
        if result is None or not result.ok:
            invalid_targets.append(target_id)
            detail = "; ".join((result.violations if result else [])[:4])
            warnings.append(
                f"real_flash {target_id} 报告未通过完整验真，不计入 attempted/passed/"
                f"hardware_boot: {detail[:500]}"
            )
            continue

        # verify_latest 已验证 latest/report hash、日志大小与正文、target 绑定、
        # real_flash write/verify/reset 与 hardware_boot 标记。这里读取的是
        # 通过验真的同一份报告，而不是单独信任原始 JSON。
        real = doc.get("real_flash") if isinstance(doc.get("real_flash"), dict) else {}
        boot_doc = doc.get("hardware_boot") if isinstance(doc.get("hardware_boot"), dict) else {}
        executed = doc.get("executed") is True
        write_verified = real.get("write_pass") is True and real.get("verify_pass") is True
        if executed:
            attempted = True
            if not write_verified:
                flash_failed = True
        if executed and write_verified:
            passed = True
            flash_targets.append(target_id)
        markers = boot_doc.get("markers")
        if (executed and write_verified and real.get("reset_pass") is True
                and boot_doc.get("pass") is True and isinstance(markers, list)
                and bool(markers)
                and (doc.get("scope") or {}).get("physical_power_on") is True):
            boot = True
            boot_targets.append(target_id)
    return {
        "attempted": attempted,
        "passed": passed,
        "failed": flash_failed,
        "hardware_boot": boot,
        "passed_targets": flash_targets,
        "hardware_boot_targets": boot_targets,
        "invalid_targets": invalid_targets,
    }, warnings


def evaluate_firmware_simulation(
    *,
    work_dir: str,
    firmware_dir: str | None = None,
    spec_repo: str = "",
    project_root: str | None = None,
    env: dict | None = None,
    validation_mode: str = "workspace",
    require_current_source: bool = True,
) -> dict:
    """纯函数式评估 fwlab 证据；不写门禁，不执行构建/模拟器/烧录。"""
    env = os.environ if env is None else env
    fw_dir = os.path.abspath(firmware_dir or os.path.join(work_dir, "firmware"))
    fwlab_root = os.path.join(fw_dir, "fwlab")
    na = product_firmware_na(work_dir, env, project_root)
    base_stats = {
        "required": False,
        "required_targets": [],
        "passed_targets": [],
        "failed_targets": [],
        "evidence_level": fw_report.EVIDENCE_INSTRUCTION_SIMULATION,
        "all_required_pass": False,
        "status": "not_applicable" if na else "not_evaluated",
    }
    if na:
        return {
            "violations": [],
            "stats": {"firmware_simulation": base_stats,
                      "real_flash": {"attempted": False, "passed": False,
                                     "hardware_boot": False}},
            "scope_detail": {
                "simulation": "不适用：产品档案声明无自制固件",
                "physical": "不适用：无本产品自制固件烧录/上电证据；不得据此声称已试飞",
            },
        }

    violations: list[dict] = []
    required_ids, source, resolve_error = resolve_required_targets(
        work_dir, spec_repo, env, project_root
    )
    mcu = None
    if required_ids is None:
        mcu, mcu_source, mcu_error = read_firmware_mcu(fw_dir)
        if resolve_error:
            violations.append(_violation(
                "FW_SIM_TARGET_MISSING", "<unresolved>",
                f"产品档案/spec 的 required_targets 无法读取: {resolve_error}"
            ))
            required_ids = []
        elif mcu_error or not mcu:
            violations.append(_violation(
                "FW_SIM_TARGET_MISSING", "<unresolved>",
                "未显式配置 required_targets，且无法唯一确认 MCU: "
                f"{mcu_error or 'unknown'}; source={mcu_source}"
            ))
            required_ids = []
        else:
            matches = []
            match_errors = []
            directories = _target_snapshot_dirs(
                fwlab_root, validation_mode == "archive"
            )
            try:
                available = fw_profiles.list_targets(
                    project_root=project_root or ROOT,
                    explicit_directories=directories,
                )
                single = os.path.join(fwlab_root, "target.json")
                if validation_mode == "archive" and os.path.isfile(single):
                    doc, err = _json_file(single)
                    if not err and doc.get("id"):
                        try:
                            single_target = fw_profiles.validate_target(doc)
                            available = [x for x in available
                                         if x.get("id") != single_target["id"]]
                            available.append(single_target)
                        except fw_common.FwlabError as exc:
                            match_errors.append(exc.message)
                if validation_mode == "archive":
                    # 归档自动匹配只信任随包 target 快照，仓库内置同名档案
                    # 不能改变交付包所需 MCU/role 集合。
                    snapshot_dir = os.path.join(fwlab_root, "targets")
                    snapshot_ids = set()
                    if os.path.isdir(snapshot_dir):
                        snapshot_ids = {name[:-5] for name in os.listdir(snapshot_dir)
                                        if name.endswith(".json")}
                    if os.path.isfile(single):
                        doc, _ = _json_file(single)
                        if doc.get("id"):
                            snapshot_ids.add(doc["id"])
                    available = [item for item in available if item["id"] in snapshot_ids]
                by_id = {item["id"]: item for item in available}
                matches = [
                    item for item in by_id.values()
                    if item.get("role") == "required"
                    and str(item.get("mcu", {}).get("part", "")).strip() == mcu
                ]
            except (fw_common.FwlabError, OSError, ValueError) as exc:
                match_errors.append(str(exc))
            if len(matches) != 1:
                violations.append(_violation(
                    "FW_SIM_TARGET_MISSING", "<unresolved>",
                    f"MCU={mcu} ({mcu_source}) 精确匹配到 {len(matches)} 个 "
                    f"role=required target；bringup 不自动入选。"
                    + ("; ".join(match_errors)[:400] if match_errors else
                       "请在产品档案 firmware_simulation.required_targets 显式声明"),
                    expected="exactly one required mcu.part match",
                    actual=[item["id"] for item in matches],
                ))
                required_ids = []
            else:
                required_ids = [matches[0]["id"]]
                source = f"mcu-match:{mcu_source}"
    elif resolve_error:
        violations.append(_violation(
            "FW_SIM_TARGET_MISSING", "<unresolved>", resolve_error
        ))
        required_ids = []

    if required_ids == [] and not violations:
        violations.append(_violation(
            "FW_SIM_TARGET_MISSING", "<unresolved>",
            f"{source} 显式给出的 required_targets 为空；固件=on 时至少声明一个 target"
        ))

    # 显式列表不是绕过产品硬件绑定的通道：role 必须 required；单 MCU
    # pinmap/header 可直接核对全部 target。多 MCU 必须另有 target_mcus，
    # 因为一个 pinmap 无法证明其他芯片，缺失映射时不猜。
    explicit_targets = bool(required_ids) and not source.startswith("mcu-match:")
    if explicit_targets:
        declared_mcu, mcu_source, mcu_error = read_firmware_mcu(fw_dir)
        target_mcus = product_target_mcus(work_dir, spec_repo, env, project_root)
        missing_mapping = [tid for tid in required_ids if not target_mcus.get(tid)]
        if len(required_ids) > 1 and missing_mapping:
            violations.append(_violation(
                "FW_SIM_TARGET_MISSING", "<unresolved>",
                "多 MCU 必需 target 必须在产品档案 firmware_simulation.target_mcus "
                "提供逐 target MCU 映射；缺少: " + ", ".join(missing_mapping)
                + "。单一 pinmap 无法确认其他芯片，拒绝猜测"
            ))
            required_ids = []
        elif len(required_ids) == 1 and not declared_mcu \
                and not target_mcus.get(required_ids[0]):
            violations.append(_violation(
                "FW_SIM_TARGET_MISSING", "<unresolved>",
                f"pinmap/header 未确认 MCU，且 spec/profile 未提供 target_mcus: "
                f"{mcu_error or 'missing'}"
            ))
            required_ids = []

    passed_targets, failed_targets, target_rows = [], [], []
    warnings: list[str] = []
    archive = validation_mode == "archive"
    for target_id in required_ids or []:
        target = None
        try:
            target = _load_target(
                target_id, project_root or ROOT, fwlab_root, archive
            )
        except (fw_common.FwlabError, ValueError, OSError) as exc:
            message = getattr(exc, "message", str(exc))
            violations.append(_violation(
                "FW_SIM_TARGET_MISSING", target_id,
                f"正式 target 配置不存在/无效: {message}"
            ))
            failed_targets.append(target_id)
            target_rows.append({"id": target_id, "code": "FW_SIM_TARGET_MISSING"})
            continue

        if explicit_targets:
            expected_mcu = target_mcus.get(target_id) or declared_mcu
            if target.get("role") != "required" or not expected_mcu:
                code = "FW_SIM_TARGET_MISMATCH" if target.get("role") != "required" \
                    else "FW_SIM_TARGET_MISSING"
                detail = (
                    f"显式必需 target={target_id} role={target.get('role')}, "
                    f"mcu.part={target['mcu']['part']}, 产品期望 MCU={expected_mcu!r}; "
                    "bringup 不能进入 required_targets"
                    if target.get("role") != "required" else
                    f"target {target_id} 缺少 target_mcus 映射，无法确认其 MCU"
                )
                violations.append(_violation(
                    code, target_id, detail,
                    expected=expected_mcu or "required + confirmed MCU",
                    actual=f"{target.get('role')}/{target['mcu']['part']}",
                ))
                failed_targets.append(target_id)
                target_rows.append({"id": target_id, "code": code})
                continue
            if target["mcu"]["part"] != expected_mcu or (
                len(required_ids) == 1 and declared_mcu
                and expected_mcu != declared_mcu
            ):
                violations.append(_violation(
                    "FW_SIM_TARGET_MISMATCH", target_id,
                    f"target MCU 与产品声明不一致；expected={expected_mcu}, "
                    f"actual={target['mcu']['part']}, pinmap/header={declared_mcu}",
                    expected=expected_mcu, actual=target["mcu"]["part"],
                ))
                failed_targets.append(target_id)
                target_rows.append({"id": target_id, "code": "FW_SIM_TARGET_MISMATCH"})
                continue

        latest, summary, entries, latest_error = _read_latest_summary(fwlab_root, target_id)
        report_doc, report_path = _read_report_from_summary(fwlab_root, summary)
        report_id = (report_doc or {}).get("report_id") if report_doc else None
        if not isinstance(summary, dict) or report_doc is None:
            # 没有该 target 的 latest，但其他 target 的报告不能冒充必需目标。
            other_ids = []
            for other_id in sorted(entries or {}):
                other_doc, _ = _read_report_from_summary(
                    fwlab_root, (entries or {}).get(other_id)
                )
                if isinstance(other_doc, dict):
                    other_ids.append(
                        f"{other_id}-> {(other_doc.get('target') or {}).get('id')}/"
                        f"{(other_doc.get('target') or {}).get('mcu')}"
                    )
            if other_ids:
                code = "FW_SIM_TARGET_MISMATCH"
                detail = (
                    f"必需 target={target_id}, MCU={target['mcu']['part']}；"
                    f"latest 只有其他报告: {'; '.join(other_ids)}"
                )
            else:
                code = "FW_SIM_MISSING"
                detail = (
                    f"fwlab latest 无可用报告: {latest_error or ('缺少 ' + target_id)}; "
                    f"expected report under {fwlab_root}/tasks/<id>/report.json"
                )
            violations.append(_violation(code, target_id, detail, report_id=report_id))
            failed_targets.append(target_id)
            target_rows.append({"id": target_id, "code": code, "report_id": report_id})
            continue

        current_hash = None
        try:
            current_hash = fw_source_hash.compute_source_set(target, fw_dir)["source_set_sha256"]
        except (fw_common.FwlabError, OSError, ValueError):
            current_hash = None

        result = fw_report.verify_latest(
            fwlab_root,
            target_id,
            project_root or ROOT,
            firmware_root=fw_dir,
            validation_mode=validation_mode,
            require_current_source=require_current_source,
            target_document=target,
        )
        # 只使用 verify_latest 实际读取并校验的同一报告快照，避免验证后
        # latest/report 被并发更新造成统计混用。
        report_doc = result.report or report_doc
        report_id = result.report_id or report_id
        mode = result.report_mode
        verdict = result.verdict
        executed = bool(result.executed)
        evidence = report_doc.get("evidence_level")
        basic = fw_report.evaluate_report_g7_basic(report_doc)
        support_verified = basic.get("status") != "support_unverified"
        basic_eligible = bool(result.basic_eligible and basic["eligible"])
        if result.ok and basic_eligible:
            passed_targets.append(target_id)
            target_rows.append({
                "id": target_id, "code": None, "report_id": report_id,
                "source_current": result.source_current,
                "image_binaries_included": result.image_binaries_included,
            })
            continue

        if mode != "simulate":
            code = "FW_SIM_MISSING"
            detail = (
                f"latest 最近报告 mode={mode}, evidence={evidence}；"
                "visual/real_flash 均不能替代 instruction_simulation"
            )
            extra = {}
        elif verdict == "pass" and report_doc.get("g7_eligible") is not True:
            code = "FW_SIM_FAILED"
            detail = (
                "报告未标记 g7_eligible=true；即使 verdict=pass，也不能作为 G7 "
                "当前指令仿真证据（检查 checks/UART/平台认证字段）"
            )
            extra = {}
        elif any("FW_REPORT_CHANGED_DURING_VERIFICATION" in item
                 or "FW_LATEST_CHANGED_DURING_VERIFICATION" in item
                 for item in result.violations):
            code = "FW_SIM_STALE"
            detail = "latest/report 在验证期间发生变化，无法形成同一证据快照；请重试 G7"
            extra = {}
        elif verdict == "pass" and (
            not support_verified
            or any("FW_TARGET_SUPPORT_UNVERIFIED" in item for item in result.violations)
        ):
            code = "FW_SIM_BLOCKED"
            detail = (
                "target/报告的仿真支持认证缺失或当前 target 未实测认证；"
                "Renode 需 platform_verified=true，QEMU 需 machine_verified=true，"
                "且该次报告必须真实执行。fake/visual 不得开启。"
                + ("; ".join(result.violations[:2])[:400])
            )
            extra = {}
        else:
            code, detail, extra = _classify_verify_failure(
                target_id, target, report_doc, result, current_hash
            )
        violations.append(_violation(
            code, target_id, detail, report_id=report_id, **extra
        ))
        failed_targets.append(target_id)
        target_rows.append({
            "id": target_id, "code": code, "report_id": report_id,
            "verdict": verdict, "executed": executed,
            "source_current": result.source_current,
            "warnings": result.warnings[:3],
        })

    sim_stats = {
        "required": True,
        "required_targets": required_ids or [],
        "passed_targets": sorted(passed_targets),
        "failed_targets": failed_targets,
        "evidence_level": fw_report.EVIDENCE_INSTRUCTION_SIMULATION,
        "all_required_pass": bool(required_ids) and not failed_targets
        and len(passed_targets) == len(required_ids),
        "status": "pass" if passed_targets and not failed_targets else "fail",
        "resolution": source,
        "validation_mode": validation_mode,
        "require_current_source": bool(require_current_source),
        "targets": target_rows,
    }

    _, _, entries, _ = _read_latest_summary(fwlab_root, "")
    # 上一行 target_id="" 仍会返回完整 entries；无 latest 时为空。
    real_flash, flash_warnings = _real_flash_stats(
        fwlab_root, entries or {}, fw_dir=fw_dir,
        project_root=project_root or ROOT,
        validation_mode=validation_mode,
        require_current_source=require_current_source,
    )
    warnings.extend(flash_warnings)
    if real_flash["hardware_boot"]:
        physical = (
            "已有真实烧录并校验及实物启动日志证据"
            f"（{', '.join(real_flash['hardware_boot_targets'])}）；"
            "不代表全部外设、供电、IMU、PWM 或试飞已通过，未执行项仍 pending"
        )
    elif real_flash["passed"]:
        physical = (
            "已有真实烧录并读回校验证据"
            f"（{', '.join(real_flash['passed_targets'])}）；"
            "未取得实物启动/自检日志，未据此认定上电、IMU、PWM 或试飞通过"
        )
    elif real_flash["attempted"]:
        physical = (
            "有真实烧录执行记录但未全部通过写入/读回校验；"
            "不得称为已烧录并校验，也未确认硬件启动、上电、IMU、PWM 或试飞"
        )
    else:
        physical = "未烧录、未上电、未试飞；无真实烧录校验或硬件启动通过证据"
    simulation = (
        "仅覆盖 target 声明的 CPU/内存/UART 与核心自测，不代表 IMU、电源、PWM、USB 或试飞"
        if sim_stats["all_required_pass"] else
        "尚无全部必需 target 的当前源码+镜像绑定指令仿真通过证据；visual/real_flash 不替代"
    )
    return {
        "violations": violations,
        "stats": {"firmware_simulation": sim_stats, "real_flash": real_flash},
        "warnings": warnings,
        "scope_detail": {"simulation": simulation, "physical": physical},
    }


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="G7 闭合判定")
    ap.add_argument("--work", required=True)
    ap.add_argument("--spec-repo", required=True)
    ap.add_argument("--gates", required=True, help="deliverables/drone-product/gates")
    ap.add_argument("--old-gates", required=True, help="deliverables/drone-chain/gates")
    ap.add_argument("--out", required=True)
    ap.add_argument("--refresh-out", default="",
                    help="只把本次复评写到新文件；拒绝与 --out 相同，且不触发 rebuild")
    ap.add_argument("--package", default="")
    ap.add_argument("--docs", default="")
    ap.add_argument("--chain-report", default="")
    ap.add_argument("--rebuild", action="store_true")
    ap.add_argument("--archive", action="store_true",
                    help="按无二进制交付包复验：仍要求完整源码与报告/清单哈希")
    ap.add_argument("--package-fwlab", default="",
                    help="明确指定交付包的 firmware/fwlab 目录，配合 --archive")
    ap.add_argument("--project-root", default=ROOT, help=argparse.SUPPRESS)
    args = ap.parse_args()

    work = os.path.abspath(args.work)
    spec_repo = os.path.abspath(args.spec_repo)
    gates_dir = os.path.abspath(args.gates)
    fw_dir = os.path.join(work, "firmware")
    test_dir = os.path.join(work, "test")

    fw_check_path = os.path.join(fw_dir, "firmware_check.json")
    ft_path = os.path.join(test_dir, "functional_test.json")
    spec_gate_path = os.path.join(spec_repo, "gate.v2.json")
    fw_check = load_json(fw_check_path) if os.path.exists(fw_check_path) else {}
    ft = load_json(ft_path) if os.path.exists(ft_path) else {}
    spec_gate = load_json(spec_gate_path) if os.path.exists(spec_gate_path) else {}
    lock = load_json(os.path.join(spec_repo, "spec.lock")) if os.path.exists(os.path.join(spec_repo, "spec.lock")) else {}
    diff = load_json(os.path.join(spec_repo, "diffs", "v1-v2.json")) if os.path.exists(os.path.join(spec_repo, "diffs", "v1-v2.json")) else {}
    impact = load_json(os.path.join(spec_repo, "impact", "v1-v2.json")) if os.path.exists(os.path.join(spec_repo, "impact", "v1-v2.json")) else {}
    g10 = load_json(os.path.join(gates_dir, "G10.json")) if os.path.exists(os.path.join(gates_dir, "G10.json")) else {}

    fw_required = [
        "include/board_pins.h", "include/flight_config.h", "include/flight_core.h",
        "include/telemetry.h", "src/flight_core.c", "src/telemetry.c",
        "target/main_stm32f405.c", "tests/host_tests.c", "build_host.ps1",
        "pinmap.json", "WIRING.md", "firmware_check.json", "test_results.json",
    ]
    spec_required = [
        "spec.v2.json", "spec.lock", "gate.v2.json", "diffs/v1-v2.json",
        "impact/v1-v2.json", "patches/v1-v2.patch.json", "changes/CR-001.json",
    ]
    fw_missing = [p for p in fw_required if not os.path.exists(os.path.join(fw_dir, p))]
    spec_missing = [p for p in spec_required if not os.path.exists(os.path.join(spec_repo, p))]

    versions = [v.get("version") for v in (lock.get("versions") or [])]
    host = (fw_check.get("summary") or {}).get("host_cases", 0)
    host_pass = (fw_check.get("summary") or {}).get("host_pass", 0)
    ft_sum = ft.get("summary") or {}

    # 产品可能没有自制固件（SoM/整机外购），也可能只到首版、不做 v1→v2 变更；
    # 这两种情况由产品档案显式声明为 N/A（PRODUCTCHAIN_FIRMWARE / PRODUCTCHAIN_SPEC_CHANGE），
    # 报告里留痕，不静默放行。Atlas-4 不设这两个变量，判定强度不变。
    fw_na = product_firmware_na(work, os.environ, os.path.abspath(args.project_root))
    spec_change_na = (os.environ.get("PRODUCTCHAIN_SPEC_CHANGE", "").strip().lower()
                      in ("none", "off", "na"))
    ft_na = (os.environ.get("PRODUCTCHAIN_FUNCTIONAL_TEST", "").strip().lower()
             in ("none", "off", "na"))
    violations = []
    if not g10.get("pass"):
        violations.append({"code": "ELECTRICAL_CHAIN_MISSING",
                           "detail": "G10 未通过，固件/接线没有可追溯的 PCB 网表"})
    if not fw_na and (fw_missing or not fw_check.get("pass")):
        violations.append({"code": "FIRMWARE_MISSING",
                           "detail": f"固件缺件 {fw_missing[:6]}；firmware_check.pass={fw_check.get('pass')}"})

    simulation_fw_dir = fw_dir
    validation_mode = "workspace"
    require_current_source = True
    if (args.archive or args.package_fwlab) and not fw_na:
        validation_mode = "archive"
        if args.package_fwlab:
            package_fwlab = os.path.abspath(args.package_fwlab)
            if os.path.basename(package_fwlab) != "fwlab":
                violations.append({
                    "code": "FW_SIM_TARGET_MISSING",
                    "detail": "--package-fwlab 必须直接指向 firmware/fwlab 目录",
                })
            simulation_fw_dir = os.path.dirname(package_fwlab)
        elif args.package:
            simulation_fw_dir = os.path.join(os.path.abspath(args.package), "firmware")
        else:
            violations.append({
                "code": "FW_SIM_TARGET_MISSING",
                "detail": "--archive 需要 --package 或 --package-fwlab 指定交付包 firmware 根",
            })
    fw_eval = evaluate_firmware_simulation(
        work_dir=work,
        firmware_dir=simulation_fw_dir,
        spec_repo=spec_repo,
        project_root=os.path.abspath(args.project_root),
        validation_mode=validation_mode,
        require_current_source=require_current_source,
    )
    violations.extend(fw_eval["violations"])
    ft_ok = bool(ft.get("pass", ft_sum.get("pass")))
    ft_sum["pass"] = ft_ok
    if not ft_na and not ft_ok:
        violations.append({"code": "FUNCTIONAL_TEST_MISSING",
                           "detail": f"功能测试未过：fail={ft_sum.get('fail')}，"
                                     f"coverage={ft_sum.get('coverage_covered')}/{ft_sum.get('coverage_required')}"})
    if not spec_change_na and (spec_missing or not spec_gate.get("pass") or len(versions) < 2):
        violations.append({"code": "SPEC_VERSIONING_MISSING",
                           "detail": f"spec 缺件 {spec_missing[:6]}；gate.pass={spec_gate.get('pass')}；"
                                     f"versions={versions}"})

    passed = not violations
    stats = {
        "electrical_chain": bool(g10.get("pass")),
        "firmware": "n/a" if fw_na else "checked",
        "functional_test": "n/a" if ft_na else "checked",
        "spec_change": "n/a" if spec_change_na else "checked",
        "firmware_files": count_files(fw_dir)[0] if os.path.isdir(fw_dir) else 0,
        "firmware_simulation": fw_eval["stats"]["firmware_simulation"],
        "real_flash": fw_eval["stats"]["real_flash"],
        "mcu_signals": (fw_check.get("summary") or {}).get("mcu_signals"),
        "connectors": 8,
        "connector_pins": (fw_check.get("summary") or {}).get("connector_pins"),
        "host_tests": {"cases": host, "pass": host_pass, "fail": max(0, host - host_pass)},
        "functional_tests": {
            "executed": ft_sum.get("executed"),
            "pass": ft_sum.get("pass"),
            "fail": ft_sum.get("fail"),
            "pending": ft_sum.get("pending"),
            "coverage": f'{ft_sum.get("coverage_covered")}/{ft_sum.get("coverage_required")}',
        },
        "spec": {
            "versions": len(versions),
            "changed": len((diff.get("changed_ids") or [])),
            "added": (diff.get("summary") or {}).get("added"),
            "modified": (diff.get("summary") or {}).get("modified"),
            "downstream": len((impact.get("direct") or [])) + len((impact.get("transitive") or [])),
            "regression": (impact.get("counts") or {}).get("regression"),
            "gate_pass": bool(spec_gate.get("pass")),
        },
    }

    _na_labels = [lab for lab, flag in (("固件", fw_na), ("功能测试", ft_na),
                                        ("spec 改版", spec_change_na)) if flag]
    gate = {
        "schema": "designchain/gate@1",
        "gate": "G7",
        "name": "功能闭环与变更（固件/接线/功能测试/spec 改版）"
                + (f'｜不适用：{"/".join(_na_labels)}' if _na_labels else ""),
        "pass": passed,
        "status": "pass" if passed else "fail",
        "severity": "hard",
        "rule_set": "designchain/functional+change@firmware-wiring-tests-spec-v2",
        "stats": stats,
        "violations": violations,
        "artifacts": [
            fw_dir, test_dir, os.path.join(spec_repo, "spec.v2.json"),
            os.path.join(spec_repo, "gate.v2.json"),
            os.path.join(spec_repo, "diffs", "v1-v2.json"),
            os.path.join(spec_repo, "impact", "v1-v2.json"),
            os.path.join(spec_repo, "patches", "v1-v2.patch.json"),
        ],
        "scope": (
            "引脚/外设级固件、接线表、主机单元测试与脚本功能测试；"
            + fw_eval["scope_detail"]["simulation"] + "；"
            + fw_eval["scope_detail"]["physical"]
        ),
        "scope_detail": fw_eval["scope_detail"],
        "warnings": fw_eval.get("warnings") or [],
        "checked_at": now_iso(),
    }
    out_path = os.path.abspath(args.out)
    refresh_path = os.path.abspath(args.refresh_out) if args.refresh_out else ""
    if refresh_path and refresh_path == out_path:
        raise ValueError("--refresh-out 不得覆盖 --out；请指定独立的新文件")
    if refresh_path:
        # 安全复评：--out 指向的历史 G7 完全不写，也不更新 index/MANIFEST。
        save_json(refresh_path, gate)
        print(json.dumps({"pass": passed, "violations": violations, "stats": stats,
                          "out": out_path, "refresh_out": refresh_path,
                          "historical_gate_untouched": True}, ensure_ascii=False))
        return 0 if passed else 1
    save_json(out_path, gate)
    print(json.dumps({"pass": passed, "violations": violations, "stats": stats,
                      "out": out_path}, ensure_ascii=False))

    if args.rebuild:
        rebuild(args, work, spec_repo, gates_dir, gate)
    return 0 if passed else 1


def rebuild(args, work: str, spec_repo: str, gates_dir: str, gate: dict) -> None:
    pkg = os.path.abspath(args.package)
    docs_src = os.path.abspath(args.docs) if args.docs else os.path.join(work, "..", "..", "docs", "atlas4")
    fw_dir = os.path.join(work, "firmware")
    test_dir = os.path.join(work, "test")

    # 与 chain.py / fwlab export 共用同一白名单：源码、正式 target 快照、
    # latest 指向的报告/日志；默认不带 .bin/.elf，不复制审批/队列秘密。
    from chain.fwlab import package as fw_package
    env_targets = os.environ.get("PRODUCTCHAIN_FW_SIM_TARGETS", "").strip()
    target_ids = None
    if env_targets:
        try:
            parsed = json.loads(env_targets) if env_targets.startswith("[") \
                else [x.strip() for x in env_targets.split(",") if x.strip()]
            target_ids = [str(x).strip() for x in parsed if str(x).strip()]
        except (ValueError, TypeError):
            target_ids = None
    fw_package.sync(
        fw_dir, os.path.join(pkg, "firmware"), ROOT,
        target_ids=target_ids, run_dir=work,
    )
    copy_file(os.path.join(fw_dir, "README.md"), os.path.join(pkg, "docs", "FIRMWARE.md"))
    copy_file(os.path.join(fw_dir, "WIRING.md"), os.path.join(pkg, "docs", "WIRING.md"))
    shutil.copytree(test_dir, os.path.join(pkg, "test"), dirs_exist_ok=True)
    copy_file(os.path.join(test_dir, "FUNCTIONAL_TEST.md"), os.path.join(pkg, "docs", "FUNCTIONAL_TEST.md"))

    spec_pkg = os.path.join(pkg, "spec")
    for fn in ("spec.v2.json", "spec.lock", "gate.v2.json"):
        copy_file(os.path.join(spec_repo, fn), os.path.join(spec_pkg, fn))
    for sub, fn in (("diffs", "v1-v2.json"), ("impact", "v1-v2.json"),
                    ("patches", "v1-v2.patch.json"), ("changes", "CR-001.json"),
                    ("history", "v1-v2.json")):
        src = os.path.join(spec_repo, sub, fn)
        if os.path.exists(src):
            copy_file(src, os.path.join(spec_pkg, sub, fn))
    for fn in ("PLAN_v2.md", "CHANGE_CR-001.md"):
        src = os.path.join(docs_src, fn)
        if os.path.exists(src):
            copy_file(src, os.path.join(pkg, "docs", fn))
            copy_file(src, os.path.join(spec_pkg, fn))

    manifest_path = os.path.join(pkg, "MANIFEST.json")
    if os.path.exists(manifest_path):
        man = load_json(manifest_path)
        docs = set(man.get("docs") or [])
        docs.update({"FIRMWARE.md", "WIRING.md", "FUNCTIONAL_TEST.md",
                     "PLAN_v2.md", "CHANGE_CR-001.md", "firmware", "test"})
        man["docs"] = sorted(docs)
        man["generated_at"] = now_iso()
        man["firmware"] = True
        man["functional_test"] = True
        man["spec_version"] = "v2"
        items = list(man.get("open_items") or [])
        for extra in (
            "固件功能测试仍有 5 项 pending：上电/纹波、IMU 零偏、悬停与返航、同层 3D 间隙、台架频响；阈值与步骤已写，实物未执行",
            "LQFP-64 封装脚号未与 datasheet 逐脚核对；固件 pinmap 只到网络/外设级",
        ):
            if extra not in items:
                items.append(extra)
        man["open_items"] = items
        save_json(manifest_path, man)

    files, size = count_files(pkg)
    g13_path = os.path.join(gates_dir, "G13.json")
    if os.path.exists(g13_path):
        g13 = load_json(g13_path)
        g13.setdefault("stats", {})["files"] = files
        g13["stats"]["package_bytes"] = size
        g13["checked_at"] = now_iso()
        save_json(g13_path, g13)

    sys.path.insert(0, HERE)
    import chain
    new_gates = []
    for gid in ("G8", "G9", "G10", "G11", "G12", "G13", "G7"):
        p = os.path.join(gates_dir, gid + ".json")
        if os.path.exists(p):
            new_gates.append(load_json(p))
    idx = chain.link_upstream(args.old_gates, new_gates)
    index_path = os.path.join(gates_dir, "index.json")
    save_json(index_path, idx)

    if args.chain_report and os.path.exists(args.chain_report):
        rep = load_json(args.chain_report)
        rep["generated_at"] = now_iso()
        rep["pass"] = bool(rep.get("pass"))
        rep["gate_index"] = {
            "path": index_path, "span": idx.get("span"), "pass": idx.get("pass"),
            "hard_blocking": idx.get("hard_blocking"), "resolved": idx.get("resolved"),
            "counts": idx.get("counts"),
        }
        stats = rep.setdefault("stats", {})
        stats["package_files"] = files
        stats["package_bytes"] = size
        stats["spec_nodes"] = len((load_json(os.path.join(spec_repo, "spec.v2.json")).get("nodes") or []))
        stats["spec_versions"] = 2
        stats["spec_change_pass"] = True
        stats["firmware_tests"] = gate["stats"]["host_tests"]["cases"]
        stats["functional_tests"] = gate["stats"]["functional_tests"]["executed"]
        stats["functional_pending"] = gate["stats"]["functional_tests"]["pending"]
        gates = [g for g in (rep.get("gates") or []) if g.get("gate") != "G7"]
        gates.insert(0, {"gate": "G7", "name": gate["name"], "pass": gate["pass"],
                         "status": gate["status"], "severity": gate["severity"]})
        rep["gates"] = gates
        items = list(rep.get("open_items") or [])
        for extra in (
            "固件功能测试仍有 5 项 pending：上电/纹波、IMU 零偏、悬停与返航、同层 3D 间隙、台架频响；阈值与步骤已写，实物未执行",
            "LQFP-64 封装脚号未与 datasheet 逐脚核对；固件 pinmap 只到网络/外设级",
        ):
            if extra not in items:
                items.append(extra)
        rep["open_items"] = items
        save_json(args.chain_report, rep)

    print(json.dumps({"package_files": files, "package_bytes": size,
                      "index_pass": idx.get("pass"), "hard_blocking": idx.get("hard_blocking")},
                     ensure_ascii=False))


if __name__ == "__main__":
    raise SystemExit(main())