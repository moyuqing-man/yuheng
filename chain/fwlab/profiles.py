# -*- coding: utf-8 -*-
"""target JSON 校验、枚举和项目内 work/firmware 路径解析。"""

from __future__ import annotations

import copy
import os
import re
from pathlib import Path
from typing import Any, Iterable

from . import common

TARGET_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{1,63}$")
TARGET_SCHEMA = "yuheng/fw-target@1"
PATH_FIELDS = (
    "pcb.netlist",
    "build.script",
    "images.manifest",
    "simulation.platform",
)
ARRAY_PATH_FIELDS = (
    "build.source_roots",
    "build.source_files",
    "build.excluded_source_files",
)


def default_project_root() -> Path:
    # chain/fwlab/profiles.py -> chain/fwlab -> chain -> repository root
    return Path(__file__).resolve().parents[2]


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _get(doc: Any, dotted: str) -> Any:
    current = doc
    for part in dotted.split("."):
        if not isinstance(current, dict) or part not in current:
            return None
        current = current[part]
    return current


def _safe_relative(value: Any) -> bool:
    if not isinstance(value, str) or not value or "\x00" in value:
        return False
    if value.startswith(("/", "\\")) or value.startswith(("//", "\\\\")):
        return False
    if len(value) >= 2 and value[1] == ":":
        return False
    return ".." not in value.replace("\\", "/").split("/")


def _add(errors: dict[str, str], field: str, message: str) -> None:
    errors.setdefault(field, message)


def _require_object(doc: dict, field: str, errors: dict) -> None:
    value = doc.get(field)
    if not isinstance(value, dict):
        _add(errors, field, "必须是对象")


def _require_string(doc: dict, field: str, errors: dict, *, nonempty: bool = True) -> None:
    value = _get(doc, field)
    if not isinstance(value, str) or (nonempty and not value.strip()):
        _add(errors, field, "必须是非空字符串")


def _require_string_list(doc: dict, field: str, errors: dict, *, path: bool = False) -> None:
    value = _get(doc, field)
    if not isinstance(value, list):
        _add(errors, field, "必须是数组")
        return
    for index, item in enumerate(value):
        item_field = f"{field}[{index}]"
        if path:
            if not _safe_relative(item):
                _add(errors, item_field, "必须是安全相对路径，不得包含绝对路径、UNC、.. 或 NUL")
        elif not isinstance(item, str) or not item.strip():
            _add(errors, item_field, "必须是非空字符串")


def _validate_hex_address(doc: dict, field: str, errors: dict) -> None:
    value = _get(doc, field)
    if not isinstance(value, str) or not common.HEX_INT_RE.match(value):
        _add(errors, field, "必须是 0x 开头的十六进制地址")
        return
    if int(value, 16) > 0xFFFFFFFF:
        _add(errors, field, "地址超出 32 位空间")


def validate_target(doc: Any, expected_id: str | None = None) -> dict[str, Any]:
    """返回规范化副本；所有字段错误聚合到 details.fields。"""
    errors: dict[str, str] = {}
    if not isinstance(doc, dict):
        raise common.FwlabError(
            "FW_TARGET_INVALID", "target 必须是 JSON 对象",
            details={"fields": {"$": "必须是对象"}},
        )

    if doc.get("schema") != TARGET_SCHEMA:
        _add(errors, "schema", f"必须为 {TARGET_SCHEMA}")
    target_id = doc.get("id")
    if not isinstance(target_id, str) or not TARGET_ID_RE.match(target_id):
        _add(errors, "id", "必须匹配 ^[a-z0-9][a-z0-9-]{1,63}$")
    elif expected_id is not None and target_id != expected_id:
        _add(errors, "id", f"target id={target_id!r} 与请求的 {expected_id!r} 不一致")
    if not isinstance(doc.get("label"), str) or not doc.get("label", "").strip():
        _add(errors, "label", "必须是非空字符串")
    if doc.get("role") not in ("required", "bringup"):
        _add(errors, "role", "只允许 required 或 bringup")

    for section in ("mcu", "pcb", "build", "images", "simulation", "flash", "serial"):
        _require_object(doc, section, errors)

    if isinstance(doc.get("mcu"), dict):
        _require_string(doc, "mcu.part", errors)
        for field in ("vendor", "arch"):
            if field in doc["mcu"]:
                _require_string(doc, f"mcu.{field}", errors)
        _validate_hex_address(doc, "mcu.flash_base", errors)
        for field in ("flash_bytes", "sram_bytes"):
            value = _get(doc, f"mcu.{field}")
            if not _is_int(value) or value <= 0:
                _add(errors, f"mcu.{field}", "必须是正整数")
        flash_base = _get(doc, "mcu.flash_base")
        flash_bytes = _get(doc, "mcu.flash_bytes")
        if isinstance(flash_base, str) and common.HEX_INT_RE.match(flash_base) and _is_int(flash_bytes):
            if flash_bytes <= 0 or int(flash_base, 16) + flash_bytes > 0x100000000:
                _add(errors, "mcu.flash_bytes", "Flash 范围超出 32 位地址空间")

    if isinstance(doc.get("pcb"), dict):
        pcb = doc["pcb"]
        netlist = pcb.get("netlist")
        required_nets = pcb.get("required_nets")
        if netlist is not None and not _safe_relative(netlist):
            _add(errors, "pcb.netlist", "必须是 null 或安全相对路径")
        _require_string_list(doc, "pcb.required_nets", errors)
        if isinstance(required_nets, list) and required_nets and netlist is None:
            _add(errors, "pcb.netlist", "存在 required_nets 时不得为 null")
        if "board_scope" in pcb:
            _require_string(doc, "pcb.board_scope", errors)
        if "mcu_ref" in pcb:
            _require_string(doc, "pcb.mcu_ref", errors)
        if "required_refs" in pcb:
            _require_string_list(doc, "pcb.required_refs", errors)
        for field in ("pinmap", "board_pins_header"):
            if field in pcb and pcb[field] is not None and not _safe_relative(pcb[field]):
                _add(errors, f"pcb.{field}", "必须是 null 或安全相对路径")
        connectors = pcb.get("connectors")
        if connectors is not None:
            if not isinstance(connectors, dict):
                _add(errors, "pcb.connectors", "必须是 {ref: {pin: net}} 对象")
            else:
                for ref, pins in connectors.items():
                    if not isinstance(ref, str) or not ref.strip():
                        _add(errors, "pcb.connectors", "连接器 ref 必须是非空字符串")
                        continue
                    if not isinstance(pins, dict):
                        _add(errors, f"pcb.connectors.{ref}", "必须是 {pin: net} 对象")
                        continue
                    for pin, net in pins.items():
                        if not isinstance(pin, str) or not pin.strip():
                            _add(errors, f"pcb.connectors.{ref}", "引脚号必须是非空字符串")
                        if not isinstance(net, str) or not net.strip():
                            _add(errors, f"pcb.connectors.{ref}.{pin}", "网络名必须是非空字符串")

    if isinstance(doc.get("build"), dict):
        if not _safe_relative(doc["build"].get("script")):
            _add(errors, "build.script", "必须是安全相对路径")
        for field in ARRAY_PATH_FIELDS:
            _require_string_list(doc, field, errors, path=True)
        outputs = doc["build"].get("outputs")
        if not isinstance(outputs, list) or not outputs:
            _add(errors, "build.outputs", "必须是非空数组")
        else:
            roles: set[str] = set()
            for index, output in enumerate(outputs):
                prefix = f"build.outputs[{index}]"
                if not isinstance(output, dict):
                    _add(errors, prefix, "必须是对象")
                    continue
                role = output.get("role")
                if not isinstance(role, str) or not role.strip():
                    _add(errors, f"{prefix}.role", "必须是非空字符串")
                elif role in roles:
                    _add(errors, f"{prefix}.role", f"重复 role: {role}")
                else:
                    roles.add(role)
                if output.get("format") not in ("elf", "bin", "hex"):
                    _add(errors, f"{prefix}.format", "只允许 elf/bin/hex")
                if not _safe_relative(output.get("path")):
                    _add(errors, f"{prefix}.path", "必须是安全相对路径")
                for field in ("load_base", "flash_offset"):
                    value = output.get(field)
                    if not isinstance(value, str) or not common.HEX_INT_RE.match(value):
                        _add(errors, f"{prefix}.{field}", "必须是 0x 开头的十六进制地址")
                    elif int(value, 16) > 0xFFFFFFFF:
                        _add(errors, f"{prefix}.{field}", "地址超出 32 位空间")
                if not isinstance(output.get("required"), bool):
                    _add(errors, f"{prefix}.required", "必须是布尔值")

    if isinstance(doc.get("images"), dict):
        if not _safe_relative(doc["images"].get("manifest")):
            _add(errors, "images.manifest", "必须是安全相对路径")
        required_role = doc["images"].get("required_role")
        if not isinstance(required_role, str) or not required_role.strip():
            _add(errors, "images.required_role", "必须是非空字符串")
        elif isinstance(doc.get("build"), dict) and isinstance(doc["build"].get("outputs"), list):
            matching = [
                item for item in doc["build"]["outputs"]
                if isinstance(item, dict) and item.get("role") == required_role
            ]
            if not matching:
                _add(errors, "images.required_role", "必须对应 build.outputs 中的 role")
            elif matching[0].get("required") is not True:
                _add(errors, "images.required_role", "对应 output 必须 required=true")

    if isinstance(doc.get("simulation"), dict):
        if doc["simulation"].get("backend") not in ("renode", "qemu", "none"):
            _add(errors, "simulation.backend", "只允许 renode/qemu/none")
        backend = doc["simulation"].get("backend")
        platform = doc["simulation"].get("platform")
        if backend == "renode" and not _safe_relative(platform):
            _add(errors, "simulation.platform", "renode 必须提供安全相对路径")
        elif platform is not None and not _safe_relative(platform):
            _add(errors, "simulation.platform", "必须是 null 或安全相对路径")
        if backend == "qemu" and not _safe_relative(platform):
            machine = doc["simulation"].get("machine")
            if not isinstance(machine, str) or not machine.strip():
                _add(errors, "simulation.machine", "qemu 无 platform 时必须提供非空 machine")
        if "machine" in doc["simulation"]:
            _require_string(doc, "simulation.machine", errors)
        if "platform_description" in doc["simulation"] and doc["simulation"]["platform_description"] is not None:
            if not _safe_relative(doc["simulation"]["platform_description"]):
                _add(errors, "simulation.platform_description", "必须是安全相对路径或 null")
        for verified_field in ("platform_verified", "machine_verified"):
            if verified_field in doc["simulation"] and not isinstance(
                doc["simulation"][verified_field], bool
            ):
                _add(errors, f"simulation.{verified_field}", "必须是布尔值")
        timeout = doc["simulation"].get("timeout_s")
        if timeout is not None and (not _is_int(timeout) or timeout <= 0 or timeout > 3600):
            _add(errors, "simulation.timeout_s", "必须是 1..3600 的整数")
        for field in ("success_markers", "required_scope", "not_covered"):
            _require_string_list(doc, f"simulation.{field}", errors)

    if isinstance(doc.get("flash"), dict):
        if not isinstance(doc["flash"].get("backend"), str) or not doc["flash"]["backend"].strip():
            _add(errors, "flash.backend", "必须是非空字符串")
        for field in ("interface", "target_config"):
            if field in doc["flash"]:
                _require_string(doc, f"flash.{field}", errors)
        if "requires_package_pin_check" in doc["flash"] and not isinstance(
            doc["flash"]["requires_package_pin_check"], bool
        ):
            _add(errors, "flash.requires_package_pin_check", "必须是布尔值")
        if "package_pin_verified" in doc["flash"] and not isinstance(
            doc["flash"]["package_pin_verified"], bool
        ):
            _add(errors, "flash.package_pin_verified", "必须是布尔值")
        if "boot_success_markers" in doc["flash"]:
            _require_string_list(doc, "flash.boot_success_markers", errors)
        if "datasheet_pinmap" in doc["flash"] and doc["flash"]["datasheet_pinmap"] is not None:
            if not _safe_relative(doc["flash"]["datasheet_pinmap"]):
                _add(errors, "flash.datasheet_pinmap", "必须是安全相对路径或 null")

    if isinstance(doc.get("serial"), dict):
        baud = doc["serial"].get("baud")
        if not _is_int(baud) or baud <= 0:
            _add(errors, "serial.baud", "必须是正整数")
        data_bits = doc["serial"].get("data_bits")
        if data_bits not in (7, 8):
            _add(errors, "serial.data_bits", "只允许 7 或 8")
        if doc["serial"].get("parity") not in ("N", "E", "O"):
            _add(errors, "serial.parity", "只允许 N/E/O")
        if doc["serial"].get("stop_bits") not in (1, 2):
            _add(errors, "serial.stop_bits", "只允许 1 或 2")

    if errors:
        raise common.FwlabError(
            "FW_TARGET_INVALID", f"target 契约校验失败（{len(errors)} 项）",
            details={"fields": errors},
        )

    normalized = copy.deepcopy(doc)
    for field in PATH_FIELDS:
        value = _get(normalized, field)
        if isinstance(value, str):
            _set(normalized, field, value.replace("\\", "/"))
    for field in ARRAY_PATH_FIELDS:
        value = _get(normalized, field)
        if isinstance(value, list):
            _set(normalized, field, [item.replace("\\", "/") for item in value])
    outputs = _get(normalized, "build.outputs")
    for output in outputs:
        output["path"] = output["path"].replace("\\", "/")
    return normalized


def _set(doc: dict, dotted: str, value: Any) -> None:
    parts = dotted.split(".")
    current = doc
    for part in parts[:-1]:
        current = current[part]
    current[parts[-1]] = value


def target_directories(
    project_root: str | os.PathLike[str] | None = None,
    explicit_directories: Iterable[str | os.PathLike[str]] | None = None,
) -> list[Path]:
    """按优先级返回 target 目录：调用方显式目录 > 环境目录 > 项目/随包目录。

    explicit_directories 只允许来自 G7/export 已确定的 fwlab/targets 等固定
    快照目录；get_target 仍只读取其中严格命名的 ``<target-id>.json``。
    """
    directories: list[Path] = []
    for raw in explicit_directories or []:
        if raw is not None and str(raw).strip():
            directories.append(Path(raw).expanduser().resolve(strict=False))
    # 仅接受进程级显式配置的测试/部署附加目录，不接受 CLI 任意目录。
    extra = os.environ.get("YUHENG_FWLAB_TARGETS", "")
    for raw in extra.split(os.pathsep):
        if raw.strip():
            directories.append(Path(raw).expanduser())
    if project_root is not None:
        root = Path(project_root).resolve(strict=False)
        directories.append(root / "chain" / "fwlab" / "targets")
    directories.append(Path(__file__).resolve().parent / "targets")
    return directories


def _load_target_file(path: Path, target_id: str) -> dict[str, Any]:
    doc = common.read_json(path)
    try:
        return validate_target(doc, expected_id=target_id)
    except common.FwlabError as exc:
        exc.details.setdefault("path", str(path))
        raise


def get_target(
    target_id: str,
    project_root: str | os.PathLike[str] | None = None,
    *,
    explicit_directories: Iterable[str | os.PathLike[str]] | None = None,
) -> dict[str, Any]:
    if not isinstance(target_id, str) or not TARGET_ID_RE.match(target_id):
        raise common.FwlabError("FW_TARGET_INVALID", f"非法 target id: {target_id!r}")
    last_not_found: Path | None = None
    for directory in target_directories(project_root, explicit_directories):
        if not directory.is_dir():
            continue
        # id 已通过严格正则；仍通过安全路径函数限制在该 target 目录。
        path = common.resolve_inside(directory, f"{target_id}.json")
        if not path.is_file():
            last_not_found = path
            continue
        return _load_target_file(path, target_id)
    raise common.FwlabError(
        "FW_TARGET_NOT_FOUND", f"找不到 target: {target_id}",
        details={"path": str(last_not_found) if last_not_found else None},
    )


def list_targets(
    project_root: str | os.PathLike[str] | None = None,
    *,
    explicit_directories: Iterable[str | os.PathLike[str]] | None = None,
) -> list[dict[str, Any]]:
    by_id: dict[str, dict[str, Any]] = {}
    for directory in target_directories(project_root, explicit_directories):
        if not directory.is_dir():
            continue
        for path in sorted(directory.glob("*.json")):
            if not TARGET_ID_RE.match(path.stem):
                continue
            target = _load_target_file(path, path.stem)
            # target_directories 按高优先级到低优先级排列；重复 id 不覆盖
            # 前面的显式快照/测试目录。
            by_id.setdefault(target["id"], target)
    return [by_id[key] for key in sorted(by_id)]


def resolve_project_root(project_root: str | os.PathLike[str] | None = None) -> Path:
    path = Path(project_root) if project_root is not None else default_project_root()
    try:
        resolved = path.resolve(strict=True)
    except OSError as exc:
        raise common.FwlabError("FW_INPUT_MISSING", f"项目根不存在: {path}") from exc
    if not resolved.is_dir():
        raise common.FwlabError("FW_PATH_UNSAFE", f"项目根不是目录: {resolved}")
    return resolved


def _is_relative_to_either(path: Path, first: Path, second: Path) -> bool:
    for root in (first, second):
        try:
            path.relative_to(root)
            return True
        except ValueError:
            continue
    return False


def _resolve_project_path(
    project_root: Path,
    value: str | os.PathLike[str],
    field: str,
    *,
    must_exist: bool = False,
) -> Path:
    text = os.fspath(value)
    if "\x00" in text:
        raise common.FwlabError("FW_PATH_UNSAFE", f"{field} 包含 NUL")
    if Path(text).is_absolute() or text.startswith(("/", "\\")) or (len(text) > 1 and text[1] == ":"):
        candidate = Path(text)
        try:
            # 绝对路径允许指向项目内位置，但必须完整规范化后再 containment；
            # 不能因尾部不存在而保留未归一化的 `..`。
            root_real = project_root.resolve(strict=True)
            root_realpath = Path(os.path.realpath(project_root))
            resolved = candidate.resolve(strict=False)
            realpath = Path(os.path.realpath(candidate))
            inside_resolved = _is_relative_to_either(resolved, root_real, root_realpath)
            inside_real = _is_relative_to_either(realpath, root_real, root_realpath)
            if not inside_resolved or not inside_real:
                raise ValueError("absolute path escapes project root")
        except (ValueError, OSError, RuntimeError) as exc:
            raise common.FwlabError(
                "FW_PATH_UNSAFE", f"{field} 必须位于项目根内: {text}",
                details={"field": field, "path": text},
            ) from exc
    else:
        resolved = common.resolve_inside(project_root, text)
    if must_exist and not resolved.exists():
        raise common.FwlabError("FW_INPUT_MISSING", f"{field} 不存在: {resolved}")
    return resolved


def discover_work_root(project_root: Path) -> Path:
    work_base = project_root / "work"
    candidates: list[Path] = []
    if work_base.is_dir():
        for child in sorted(work_base.iterdir()):
            if child.is_dir() and (child / "firmware").is_dir():
                candidates.append(child.resolve())
    if len(candidates) == 1:
        return candidates[0]
    if not candidates:
        raise common.FwlabError(
            "FW_INPUT_MISSING", "未找到唯一 work/<name>/firmware，请显式传入 --work/--firmware"
        )
    raise common.FwlabError(
        "FW_INPUT_INVALID", "发现多个 work 固件目录，请显式指定 --work",
        details={"candidates": [str(path) for path in candidates]},
    )


def resolve_work_root(
    project_root: str | os.PathLike[str] | None,
    work: str | os.PathLike[str] | None = None,
) -> Path:
    root = resolve_project_root(project_root)
    if work is None or work == "":
        return discover_work_root(root)
    resolved = _resolve_project_path(root, work, "work")
    if not resolved.is_dir():
        raise common.FwlabError("FW_INPUT_MISSING", f"work 目录不存在: {resolved}")
    return resolved


def resolve_firmware_root(
    project_root: str | os.PathLike[str] | None,
    firmware: str | os.PathLike[str] | None = None,
    work_root: str | os.PathLike[str] | None = None,
) -> Path:
    root = resolve_project_root(project_root)
    if firmware in (None, ""):
        work_path = Path(work_root) if work_root is not None else resolve_work_root(root)
        candidate = work_path / "firmware"
        # work_root 已校验时，仍需保证拼出的 firmware 不越界。
        return common.resolve_inside(root, candidate.relative_to(root).as_posix()) if candidate.is_relative_to(root) else _resolve_project_path(root, candidate, "work")
    text = os.fspath(firmware)
    if Path(text).is_absolute() or text.startswith(("/", "\\")) or (len(text) > 1 and text[1] == ":"):
        resolved = _resolve_project_path(root, text, "firmware")
    else:
        project_candidate = common.resolve_inside(root, text)
        if project_candidate.exists():
            resolved = project_candidate
        elif work_root is not None:
            work_path = Path(work_root).resolve(strict=False)
            work_candidate = common.resolve_inside(work_path, text)
            try:
                work_candidate.relative_to(root)
            except ValueError as exc:
                raise common.FwlabError("FW_PATH_UNSAFE", "firmware 越出项目根") from exc
            resolved = work_candidate
        else:
            resolved = project_candidate
    if not resolved.is_dir():
        raise common.FwlabError("FW_INPUT_MISSING", f"firmware 目录不存在: {resolved}")
    return resolved


def resolve_netlist_path(
    target: dict[str, Any],
    project_root: str | os.PathLike[str] | None,
    netlist: str | os.PathLike[str] | None = None,
    *,
    must_exist: bool | None = None,
) -> Path | None:
    root = resolve_project_root(project_root)
    explicit = netlist not in (None, "")
    raw = netlist if explicit else (target.get("pcb") or {}).get("netlist")
    if not raw:
        return None
    # 默认网表可能属于尚未导入的本地 work 数据；是否必须存在由调用方按
    # target.pcb 规则决定。显式路径默认保持 P1 的立即缺失错误。
    if must_exist is None:
        must_exist = explicit
    return _resolve_project_path(root, raw, "netlist", must_exist=must_exist)
