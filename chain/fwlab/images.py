# -*- coding: utf-8 -*-
"""固定输出镜像清单、大小/哈希/offset 校验与 image_set 确定性哈希。"""

from __future__ import annotations

import os
import re
from pathlib import Path
from typing import Any, Mapping

from . import common, source_hash

MANIFEST_SCHEMA = "yuheng/fw-images@1"
MAX_IMAGE_BYTES = 16 * 1024 * 1024
HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")


def _as_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _safe_record_path(value: Any) -> str:
    if not isinstance(value, str):
        raise common.FwlabError("FW_IMAGE_INVALID", "image.path 必须是字符串")
    # 复用 source_hash 的纯相对路径规范化与错误码。
    return source_hash._normalize_rel(value, "images[].path")


def compute_image_set_hash(target_id: str, images: list[dict[str, Any]]) -> str:
    rows = []
    for image in images:
        sha = image.get("sha256")
        if isinstance(sha, str):
            sha = sha.lower()
        rows.append({
            "role": image.get("role"),
            "format": image.get("format"),
            "flash_offset": image.get("flash_offset"),
            "sha256": sha,
            "size_bytes": image.get("size_bytes"),
        })
    rows.sort(key=lambda row: str(row["role"]))
    # 固定算法：target_id 与按 role 排序的记录组成键排序紧凑 JSON。
    payload = {"target_id": target_id, "images": rows}
    return common.sha256_bytes(common.json_bytes(payload, pretty=False))


def image_set_sha256(
    manifest_or_target_id: Mapping[str, Any] | str,
    images: list[dict[str, Any]] | None = None,
) -> str:
    if isinstance(manifest_or_target_id, str) and images is not None:
        return compute_image_set_hash(manifest_or_target_id, images)
    manifest = manifest_or_target_id
    if not isinstance(manifest, Mapping):
        raise common.FwlabError("FW_IMAGE_INVALID", "image_set_sha256 参数必须是清单或 target_id")
    target_id = manifest.get("target_id")
    image_rows = manifest.get("images")
    if not isinstance(target_id, str) or not isinstance(image_rows, list):
        raise common.FwlabError("FW_IMAGE_INVALID", "无法计算 image_set_sha256：缺少 target_id/images")
    return compute_image_set_hash(target_id, image_rows)


def compare_source(
    manifest: Mapping[str, Any] | str | os.PathLike[str],
    current_source_hash: str,
) -> str:
    """比较清单源码哈希；一致时返回清单中的规范化哈希，否则抛 FW_SOURCE_DIRTY。"""
    doc = common.read_json(manifest) if isinstance(manifest, (str, os.PathLike)) else manifest
    if not isinstance(doc, Mapping):
        raise common.FwlabError("FW_IMAGE_INVALID", "镜像清单必须是对象")
    expected = doc.get("source_set_sha256")
    if not isinstance(expected, str) or not HEX64_RE.match(expected):
        raise common.FwlabError("FW_IMAGE_INVALID", "manifest.source_set_sha256 非法")
    if not isinstance(current_source_hash, str) or not HEX64_RE.match(current_source_hash):
        raise common.FwlabError("FW_SOURCE_DIRTY", "当前 source hash 非法")
    expected = expected.lower()
    if expected != current_source_hash.lower():
        raise common.FwlabError(
            "FW_SOURCE_DIRTY", "源码集已变化，请先重新构建并生成镜像清单",
            details={
                "manifest_source_set_sha256": expected,
                "current_source_set_sha256": current_source_hash.lower(),
            },
        )
    return expected


def manifest_sha256(path: str | os.PathLike[str]) -> str:
    return common.sha256_file(path)


def _infer_project_root(firmware_root: Path) -> Path | None:
    # <project>/work/<name>/firmware -> <project>；临时测试树即使没有 chain/
    # 也可按同样结构注入隐式 project root。
    if firmware_root.name == "firmware" and firmware_root.parent.parent.name == "work":
        candidate = firmware_root.parents[2] if len(firmware_root.parents) >= 3 else None
        if candidate is not None:
            return candidate
    return None


def resolve_manifest_path(
    target: dict[str, Any],
    project_root: str | os.PathLike[str] | None = None,
    work_root: str | os.PathLike[str] | None = None,
    firmware_root: str | os.PathLike[str] | None = None,
    *,
    for_write: bool = False,
) -> Path:
    """解析 target.images.manifest。

    project root、work root、firmware root 的顺序解析。读取时选择第一个已存在
    文件；写入时使用第一个可用 root（通常为 project root）。因此
    ``work/atlas4/firmware/fwlab/images/x.json`` 会稳定落到项目根下，而
    ``fwlab/images/x.json`` 在仅注入 firmware root 时落到该固件根内。
    """
    rel = (target.get("images") or {}).get("manifest")
    rel = _safe_record_path(rel)
    fw = Path(firmware_root).resolve(strict=False) if firmware_root is not None else None
    inferred = _infer_project_root(fw) if fw is not None else None
    project = Path(project_root).resolve(strict=False) if project_root is not None else inferred
    work = Path(work_root).resolve(strict=False) if work_root is not None else None

    candidates: list[Path] = []
    if project is not None:
        candidates.append(common.resolve_inside(project, rel))
    if work is not None:
        candidates.append(common.resolve_inside(work, rel))
    if fw is not None:
        candidates.append(common.resolve_inside(fw, rel))
    if not candidates:
        raise common.FwlabError("FW_INPUT_INVALID", "至少需要 project_root/work_root/firmware_root 之一")

    if not for_write:
        for candidate in candidates:
            if candidate.is_file():
                return candidate
        raise common.FwlabError(
            "FW_IMAGE_MANIFEST_MISSING", f"镜像清单不存在: {rel}",
            details={"attempted": [str(path) for path in candidates]},
        )

    return candidates[0]


def build_manifest(
    target: dict[str, Any],
    firmware_root: str | os.PathLike[str],
    build_info: Mapping[str, Any] | None = None,
    *,
    project_root: str | os.PathLike[str] | None = None,
    work_root: str | os.PathLike[str] | None = None,
) -> dict[str, Any]:
    """只根据 target.build.outputs 中固定的 path/role 等字段生成清单。"""
    fw = Path(firmware_root).resolve(strict=True)
    if not fw.is_dir():
        raise common.FwlabError("FW_INPUT_MISSING", f"firmware 目录不存在: {fw}")
    source_result = source_hash.compute_source_set(target, fw)
    records: list[dict[str, Any]] = []
    outputs = target["build"]["outputs"]
    for output in outputs:
        rel = _safe_record_path(output["path"])
        path = common.resolve_inside(fw, rel)
        required = bool(output["required"])
        if not path.is_file():
            if required:
                raise common.FwlabError(
                    "FW_IMAGE_MISSING", f"必需镜像不存在: {rel}", details={"path": rel}
                )
            continue
        try:
            size = path.stat().st_size
        except OSError as exc:
            raise common.FwlabError("FW_IMAGE_MISSING", f"无法读取镜像状态: {rel}: {exc}") from exc
        if size > MAX_IMAGE_BYTES:
            raise common.FwlabError(
                "FW_IMAGE_TOO_LARGE", f"镜像超过 16 MiB: {rel} ({size} bytes)",
                details={"path": rel, "size_bytes": size, "max_bytes": MAX_IMAGE_BYTES},
            )
        if required and size == 0:
            raise common.FwlabError("FW_IMAGE_INVALID", f"必需镜像为 0 字节: {rel}")
        digest = common.sha256_file(path)
        records.append({
            "role": output["role"],
            "format": output["format"],
            "path": rel,
            "sha256": digest,
            "size_bytes": size,
            "load_base": output["load_base"],
            "flash_offset": output["flash_offset"],
            "required": required,
        })

    manifest = {
        "schema": MANIFEST_SCHEMA,
        "generated_at": common.utc_now_iso(),
        "target_id": target["id"],
        "source_set_sha256": source_result["source_set_sha256"],
        "source_files": source_result["source_files"],
        "build": dict(build_info or {}),
        "images": records,
    }
    destination = resolve_manifest_path(
        target, project_root, work_root, fw, for_write=True
    )
    common.write_json_atomic(destination, manifest)
    return manifest


def _validate_hex(value: Any, field: str, errors: list[str]) -> None:
    if not isinstance(value, str) or not common.HEX_INT_RE.match(value):
        errors.append(f"{field}: 必须是 0x 开头的十六进制")
        return
    if int(value, 16) > 0xFFFFFFFF:
        errors.append(f"{field}: 超出 32 位地址空间")


def validate_manifest(
    target: dict[str, Any],
    manifest: Mapping[str, Any] | str | os.PathLike[str],
    firmware_root: str | os.PathLike[str],
    check_files: bool = True,
    current_source_hash: str | None = None,
    expected_source_files: list[str] | None = None,
    compare_source_files: bool = True,
) -> dict[str, Any]:
    """验证清单结构和镜像；成功返回含规范化 manifest 与 image_set 哈希的结果。"""
    if isinstance(manifest, (str, os.PathLike)):
        manifest_doc = common.read_json(manifest)
        manifest_path = Path(manifest)
    else:
        manifest_doc = dict(manifest)
        manifest_path = None
    if not isinstance(manifest_doc, dict):
        raise common.FwlabError("FW_IMAGE_INVALID", "镜像清单必须是对象")

    errors: list[str] = []
    if manifest_doc.get("schema") != MANIFEST_SCHEMA:
        errors.append(f"schema: 必须为 {MANIFEST_SCHEMA}")
    if manifest_doc.get("target_id") != target.get("id"):
        raise common.FwlabError(
            "FW_TARGET_MISMATCH",
            f"清单 target={manifest_doc.get('target_id')!r} 与 {target.get('id')!r} 不一致",
        )
    generated_at = manifest_doc.get("generated_at")
    try:
        common.parse_iso_datetime(generated_at)
    except (ValueError, TypeError):
        errors.append("generated_at: 必须是带时区的 ISO-8601")
    source_hash_value = manifest_doc.get("source_set_sha256")
    if not isinstance(source_hash_value, str) or not HEX64_RE.match(source_hash_value):
        errors.append("source_set_sha256: 必须是 64 位 hex")
    elif source_hash_value.lower() != source_hash_value:
        manifest_doc["source_set_sha256"] = source_hash_value.lower()
    if not isinstance(manifest_doc.get("build"), dict):
        errors.append("build: 必须是对象")
    source_files = manifest_doc.get("source_files")
    if not isinstance(source_files, list) or not all(isinstance(x, str) for x in source_files):
        errors.append("source_files: 必须是字符串数组")
    elif source_files != sorted(source_files):
        errors.append("source_files: 必须排序")
    elif len(set(source_files)) != len(source_files):
        errors.append("source_files: 不得重复")

    images = manifest_doc.get("images")
    if not isinstance(images, list):
        errors.append("images: 必须是数组")
        images = []
    outputs = {item["role"]: item for item in target["build"]["outputs"]}
    required_roles = {item["role"] for item in target["build"]["outputs"] if item["required"]}
    seen_roles: set[str] = set()
    fixed_path_mismatches: set[str] = set()
    normalized_images: list[dict[str, Any]] = []

    fw = Path(firmware_root).resolve(strict=False)
    fw_exists = fw.exists() and fw.is_dir()
    if check_files and not fw_exists:
        raise common.FwlabError("FW_INPUT_MISSING", f"firmware 根不存在: {fw}")

    for index, raw in enumerate(images):
        prefix = f"images[{index}]"
        if not isinstance(raw, dict):
            errors.append(f"{prefix}: 必须是对象")
            continue
        image = dict(raw)
        role = image.get("role")
        if not isinstance(role, str) or not role:
            errors.append(f"{prefix}.role: 必须是非空字符串")
        elif role in seen_roles:
            errors.append(f"{prefix}.role: duplicate role {role}")
        else:
            seen_roles.add(role)
        if not isinstance(role, str) or role not in outputs:
            errors.append(f"{prefix}.role: 不在 target.build.outputs 中: {role}")
        elif isinstance(role, str):
            expected = outputs[role]
            for field in ("format", "load_base", "flash_offset", "required"):
                if field in expected and image.get(field) != expected.get(field):
                    errors.append(f"{prefix}.{field}: 与 target 固定输出不一致")

        try:
            rel = _safe_record_path(image.get("path"))
            image["path"] = rel
            if isinstance(role, str) and role in outputs:
                expected_rel = source_hash._normalize_rel(
                    outputs[role]["path"], f"build.outputs[{role}].path"
                )
                if rel != expected_rel:
                    fixed_path_mismatches.add(role)
                    errors.append(
                        f"{prefix}.path: 必须等于 target 固定输出 {expected_rel!r}，"
                        f"实际为 {rel!r}"
                    )
            if fw_exists:
                path = common.resolve_inside(fw, rel)
            else:
                path = fw / rel
        except common.FwlabError:
            raise
        image["path"] = rel
        if image.get("format") not in ("elf", "bin", "hex"):
            errors.append(f"{prefix}.format: 非法格式")
        _validate_hex(image.get("load_base"), f"{prefix}.load_base", errors)
        _validate_hex(image.get("flash_offset"), f"{prefix}.flash_offset", errors)

        size = image.get("size_bytes")
        if not _as_int(size) or size < 0:
            errors.append(f"{prefix}.size_bytes: 必须是非负整数")
        else:
            if size > MAX_IMAGE_BYTES:
                raise common.FwlabError(
                    "FW_IMAGE_TOO_LARGE",
                    f"镜像 {role} 超过 16 MiB: {size} bytes",
                    details={"role": role, "size_bytes": size},
                )
            if size == 0 and image.get("required") is True:
                errors.append(f"{prefix}: required image is empty")
        sha = image.get("sha256")
        if not isinstance(sha, str) or not HEX64_RE.match(sha):
            errors.append(f"{prefix}.sha256: 必须是 64 位 hex")
        else:
            image["sha256"] = sha.lower()
        if not isinstance(image.get("required"), bool):
            errors.append(f"{prefix}.required: 必须是布尔值")

        if (check_files and isinstance(role, str) and role in outputs
                and role not in fixed_path_mismatches):
            if not path.is_file():
                raise common.FwlabError(
                    "FW_IMAGE_MISSING", f"镜像文件不存在: {rel}",
                    details={"role": role, "path": rel},
                )
            actual_size = path.stat().st_size
            if actual_size > MAX_IMAGE_BYTES:
                raise common.FwlabError(
                    "FW_IMAGE_TOO_LARGE",
                    f"实际镜像文件超过 16 MiB: {rel} ({actual_size} bytes)",
                    details={"role": role, "size_bytes": actual_size},
                )
            if _as_int(size) and actual_size != size:
                raise common.FwlabError(
                    "FW_IMAGE_HASH_MISMATCH",
                    f"镜像大小与清单不一致: {rel}",
                    details={"role": role, "expected_size": size, "actual_size": actual_size},
                )
            actual_sha = common.sha256_file(path)
            if isinstance(image.get("sha256"), str) and HEX64_RE.match(image["sha256"]):
                if actual_sha != image["sha256"]:
                    raise common.FwlabError(
                        "FW_IMAGE_HASH_MISMATCH", f"镜像 SHA-256 不匹配: {rel}",
                        details={"role": role, "expected": image["sha256"], "actual": actual_sha},
                    )
            image["size_bytes"] = actual_size
            image["sha256"] = actual_sha
        normalized_images.append(image)

    missing_roles = sorted(required_roles - seen_roles)
    if missing_roles:
        errors.append(f"images: 缺少必需 role: {', '.join(missing_roles)}")
    required_role = (target.get("images") or {}).get("required_role")
    if required_role not in seen_roles:
        errors.append(f"images.required_role: 缺少 {required_role}")

    if check_files and fw_exists and expected_source_files is None:
        expected_source_files = source_hash.compute_source_set(target, fw)["source_files"]
    if expected_source_files is not None and compare_source_files:
        if (not isinstance(expected_source_files, list)
                or not all(isinstance(item, str) for item in expected_source_files)):
            errors.append("expected_source_files: 必须是字符串数组")
        elif isinstance(source_files, list) and source_files != sorted(expected_source_files):
            errors.append("source_files: 与当前 target/源码树计算结果不一致")

    if current_source_hash is not None:
        compare_source(manifest_doc, current_source_hash)

    if errors:
        detail_text = "; ".join(errors[:12])
        raise common.FwlabError(
            "FW_IMAGE_INVALID",
            f"镜像清单契约校验失败（{len(errors)} 项）: {detail_text}",
            details={"fields": errors},
        )

    manifest_doc["images"] = normalized_images
    result = {
        "manifest": manifest_doc,
        "image_set_sha256": compute_image_set_hash(target["id"], normalized_images),
    }
    if manifest_path is not None:
        result["manifest_sha256"] = common.sha256_file(manifest_path)
    return result
