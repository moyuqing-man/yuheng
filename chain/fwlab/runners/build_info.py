# -*- coding: utf-8 -*-
"""Target 无关的成功构建记录、output 哈希绑定与 manifest 收尾。"""

from __future__ import annotations

from pathlib import Path
from typing import Any, Mapping

from .. import common, source_hash


def build_info_path(firmware_root: Path, target_id: str) -> Path:
    import re
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{1,63}", target_id):
        raise common.FwlabError("FW_TARGET_INVALID", "非法 target id")
    return common.resolve_inside(firmware_root, f"fwlab/build-info/{target_id}.json")


def requested_build_info_path(*, target: Mapping[str, Any], firmware_root: Path, value: Any) -> Path:
    rel = f"fwlab/build-info/{target['id']}.json"
    if not isinstance(value, str) or value.replace("\\", "/") != rel:
        raise common.FwlabError(
            "FW_BUILD_INFO_INVALID",
            f"manifest 必须通过 --build-info {rel} 指定本次构建记录，不接受其他路径",
        )
    return build_info_path(firmware_root, str(target["id"]))


def validate_build_info_outputs(
    *,
    target: Mapping[str, Any],
    firmware_root: Path,
    source_set_sha256: str,
    build_info: Mapping[str, Any],
) -> dict[str, Any]:
    if not isinstance(build_info, Mapping):
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info 必须是对象")
    if build_info.get("schema") != "yuheng/fwlab-build-info@1":
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info schema 非法")
    if build_info.get("target_id") != target["id"]:
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info target_id 不匹配")
    recorded_source = build_info.get("source_set_sha256")
    if not isinstance(recorded_source, str) or not common.HEX64_RE.match(recorded_source):
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info.source_set_sha256 非法")
    if recorded_source.lower() != source_set_sha256:
        raise common.FwlabError(
            "FW_SOURCE_DIRTY",
            "当前源码集与本次 build-info 不一致；旧构建已失效，请重新执行成功 build",
            details={
                "build_info_source_set_sha256": recorded_source.lower(),
                "current_source_set_sha256": source_set_sha256,
            },
        )
    finished = build_info.get("build_finished_at") or build_info.get("finished_at")
    try:
        common.parse_iso_datetime(finished)
    except (ValueError, TypeError) as exc:
        raise common.FwlabError(
            "FW_BUILD_INFO_INVALID", "build-info 缺少带时区的 build_finished_at"
        ) from exc

    rows = build_info.get("outputs")
    if not isinstance(rows, list):
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info.outputs 必须是数组")
    by_path: dict[str, Mapping[str, Any]] = {}
    for index, row in enumerate(rows):
        if not isinstance(row, Mapping):
            raise common.FwlabError("FW_BUILD_INFO_INVALID", f"outputs[{index}] 必须是对象")
        rel = source_hash._normalize_rel(row.get("path"), f"build-info.outputs[{index}].path")
        if rel in by_path:
            raise common.FwlabError("FW_BUILD_INFO_INVALID", f"build-info output path 重复: {rel}")
        by_path[rel] = row

    expected_paths: set[str] = set()
    for output in target["build"]["outputs"]:
        rel = source_hash._normalize_rel(output["path"], "build.outputs[].path")
        expected_paths.add(rel)
        row = by_path.get(rel)
        if row is None:
            raise common.FwlabError("FW_BUILD_INFO_INVALID", f"build-info 缺少 output 绑定: {rel}")
        expected_size = row.get("size_bytes")
        expected_hash = row.get("sha256")
        if not isinstance(expected_size, int) or isinstance(expected_size, bool) or expected_size < 0:
            raise common.FwlabError("FW_BUILD_INFO_INVALID", f"{rel}: size_bytes 非法")
        if not isinstance(expected_hash, str) or not common.HEX64_RE.match(expected_hash):
            raise common.FwlabError("FW_BUILD_INFO_INVALID", f"{rel}: sha256 非法")
        path = common.resolve_inside(firmware_root, rel)
        if not path.is_file():
            raise common.FwlabError("FW_IMAGE_MISSING", f"build-info 绑定镜像不存在: {rel}")
        actual_size = path.stat().st_size
        actual_hash = common.sha256_file(path)
        if actual_size != expected_size:
            raise common.FwlabError(
                "FW_BUILD_INFO_INVALID",
                f"{rel}: 当前大小 {actual_size} 与 build-info {expected_size} 不一致",
            )
        if actual_hash != expected_hash.lower():
            raise common.FwlabError(
                "FW_BUILD_INFO_INVALID",
                f"{rel}: 当前 SHA-256 与 build-info 不一致；不能用旧清单冒充新构建",
            )
    extra = set(by_path) - expected_paths
    if extra:
        raise common.FwlabError(
            "FW_BUILD_INFO_INVALID", f"build-info 含 target 未声明 output: {sorted(extra)}"
        )
    return {
        "tool": str(build_info.get("tool") or "unknown"),
        "version": str(build_info.get("version") or ""),
        "build_id": build_info.get("build_id"),
        "pio_version": build_info.get("pio_version"),
        "gcc_version": build_info.get("gcc_version"),
        "flasher_args_path": build_info.get("flasher_args_path"),
        "flash": build_info.get("flash"),
        "elf_checks": build_info.get("elf_checks"),
        "size": build_info.get("size"),
        "build_finished_at": finished,
    }


def record_successful_build(
    *,
    target: Mapping[str, Any],
    firmware_root: Path,
    source_set_sha256: str,
    script_info: Mapping[str, Any],
) -> dict[str, Any]:
    if not isinstance(script_info, Mapping) or script_info.get("target_id") != target["id"]:
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "构建脚本未返回匹配 target 的 build-info")
    info = dict(script_info)
    info.update({
        "schema": "yuheng/fwlab-build-info@1",
        "target_id": target["id"],
        "source_set_sha256": source_set_sha256,
        "build_finished_at": common.utc_now_iso(),
        "outputs": [],
    })
    for output in target["build"]["outputs"]:
        rel = source_hash._normalize_rel(output["path"], "build.outputs[].path")
        path = common.resolve_inside(firmware_root, rel)
        if not path.is_file():
            raise common.FwlabError("FW_IMAGE_MISSING", f"构建成功但 output 不存在: {rel}")
        size = path.stat().st_size
        if size <= 0:
            raise common.FwlabError("FW_IMAGE_INVALID", f"构建 output 为 0 字节: {rel}")
        info["outputs"].append({
            "path": rel,
            "size_bytes": size,
            "sha256": common.sha256_file(path),
        })
    path = build_info_path(firmware_root, str(target["id"]))
    common.write_json_atomic(path, info)
    return info


def finalize_manifest_from_build_info(
    target: Mapping[str, Any],
    firmware_root: Path,
    *,
    project_root: Path,
    work_root: Path | None,
    build_info_path: Path | None = None,
) -> tuple[dict[str, Any], dict[str, Any], Path]:
    from .. import images

    info_path = build_info_path or globals()["build_info_path"](firmware_root, str(target["id"]))
    fixed = globals()["build_info_path"](firmware_root, str(target["id"]))
    if Path(info_path).resolve(strict=False) != fixed.resolve(strict=False):
        raise common.FwlabError("FW_PATH_UNSAFE", "只允许 target 固定的 fwlab/build-info 路径")
    if not info_path.is_file():
        raise common.FwlabError(
            "FW_BUILD_INFO_INVALID",
            "缺少成功 build 生成的 build-info；请先执行 fwlab build，不能仅凭现有 bin/elf 生成清单",
        )
    build_info = common.read_json(info_path)
    current = source_hash.compute_source_set(target, firmware_root)
    build_section = validate_build_info_outputs(
        target=target,
        firmware_root=firmware_root,
        source_set_sha256=current["source_set_sha256"],
        build_info=build_info,
    )
    manifest = images.build_manifest(
        target, firmware_root, build_section,
        project_root=project_root, work_root=work_root,
    )
    destination = images.resolve_manifest_path(
        target, project_root, work_root, firmware_root, for_write=True
    )
    return manifest, build_info, destination
