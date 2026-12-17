# -*- coding: utf-8 -*-
"""参与构建的源码/配置集合与确定性 source_set_sha256。"""

from __future__ import annotations

import os
from pathlib import Path
from typing import Any, Iterable

from . import common

# source_roots 递归时只收代码、汇编、链接和构建脚本文本。
# 普通 JSON 不自动递归，避免把镜像清单、网表或生成物混入源码哈希；
# 确需参与的构建配置 JSON 可列入 build.source_files。
SOURCE_SUFFIXES = {
    ".c", ".h", ".cpp", ".hpp", ".cc", ".s", ".ld",
    ".ps1", ".py", ".ini",
}
IGNORED_DIRS = {"build", "__pycache__", ".git", "fwlab", ".pio"}
IGNORED_SUFFIXES = {
    ".bin", ".elf", ".obj", ".o", ".log", ".hex", ".uf2", ".map",
    ".pyc", ".pyo", ".tmp",
}


def _normalize_rel(value: Any, field: str) -> str:
    if not isinstance(value, str) or not value or "\x00" in value:
        raise common.FwlabError("FW_TARGET_INVALID", f"{field} 含非法路径", details={"field": field})
    if value.startswith(("/", "\\")) or value.startswith(("//", "\\\\")):
        raise common.FwlabError("FW_PATH_UNSAFE", f"{field} 必须是相对路径: {value}")
    if len(value) >= 2 and value[1] == ":":
        raise common.FwlabError("FW_PATH_UNSAFE", f"{field} 不得使用盘符: {value}")
    normalized = value.replace("\\", "/")
    parts: list[str] = []
    for part in normalized.split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            raise common.FwlabError("FW_PATH_UNSAFE", f"{field} 不得越界: {value}")
        parts.append(part)
    if normalized == ".":
        return "."
    if not parts:
        raise common.FwlabError("FW_PATH_UNSAFE", f"{field} 不得为空路径: {value}")
    return "/".join(parts)


def _as_list(value: Any, field: str) -> list[str]:
    if value is None:
        return []
    if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
        raise common.FwlabError("FW_TARGET_INVALID", f"{field} 必须是字符串数组")
    return value


def _is_ignored(rel: str) -> bool:
    parts = rel.split("/")
    if any(part in IGNORED_DIRS for part in parts[:-1]):
        return True
    lower = rel.lower()
    if any(lower.endswith(suffix) for suffix in IGNORED_SUFFIXES):
        return True
    name = parts[-1].lower()
    if name.startswith(("runner.stdout", "uart")) and name.endswith(".log"):
        return True
    return False


def _collect_root(firmware_root: Path, root_rel: str) -> set[str]:
    root_path = common.resolve_inside(firmware_root, root_rel)
    if not root_path.is_dir():
        raise common.FwlabError(
            "FW_SOURCE_MISSING", f"source_roots 声明的目录不存在: {root_rel}",
            details={"path": root_rel},
        )
    found: set[str] = set()
    for dirpath, dirnames, filenames in os.walk(root_path, followlinks=False):
        current = Path(dirpath)
        kept_dirs = []
        for dirname in sorted(dirnames):
            if dirname in IGNORED_DIRS:
                continue
            child = current / dirname
            # junction/symlink 即使未被 os.walk 跟随，也不允许真实目录逃逸。
            if child.is_symlink():
                continue
            try:
                child.resolve(strict=True).relative_to(firmware_root)
            except (ValueError, OSError):
                continue
            kept_dirs.append(dirname)
        dirnames[:] = kept_dirs
        for filename in sorted(filenames):
            path = current / filename
            if path.suffix.lower() not in SOURCE_SUFFIXES:
                continue
            if path.is_symlink():
                try:
                    path.resolve(strict=True).relative_to(firmware_root)
                except (ValueError, OSError) as exc:
                    raise common.FwlabError("FW_PATH_UNSAFE", f"源码符号链接逃逸: {path}") from exc
            rel = path.relative_to(firmware_root).as_posix()
            if not _is_ignored(rel) and path.is_file():
                found.add(rel)
    return found


def compute_source_set(
    target: dict[str, Any],
    firmware_root: str | os.PathLike[str],
) -> dict[str, Any]:
    """返回 source_set_sha256 与排序后的 source_files。

    source_roots/source_files 均相对 firmware_root；excluded_source_files
    优先于两种收集方式。缺失的非排除显式文件抛 FW_SOURCE_MISSING。
    """
    root = Path(firmware_root)
    try:
        root_real = root.resolve(strict=True)
    except OSError as exc:
        raise common.FwlabError("FW_INPUT_MISSING", f"firmware 根不存在: {root}") from exc
    build = target.get("build")
    if not isinstance(build, dict):
        raise common.FwlabError("FW_TARGET_INVALID", "缺少 build 对象")

    roots = [
        _normalize_rel(item, f"build.source_roots[{index}]")
        for index, item in enumerate(_as_list(build.get("source_roots"), "build.source_roots"))
    ]
    explicit = [
        _normalize_rel(item, f"build.source_files[{index}]")
        for index, item in enumerate(_as_list(build.get("source_files"), "build.source_files"))
    ]
    excluded = {
        _normalize_rel(item, f"build.excluded_source_files[{index}]")
        for index, item in enumerate(
            _as_list(build.get("excluded_source_files"), "build.excluded_source_files")
        )
    }

    collected: set[str] = set()
    for root_rel in roots:
        collected.update(_collect_root(root_real, root_rel))

    for rel in explicit:
        if rel in excluded:
            continue
        path = common.resolve_inside(root_real, rel)
        if not path.is_file():
            raise common.FwlabError(
                "FW_SOURCE_MISSING", f"显式源码/构建文件不存在: {rel}",
                details={"path": rel},
            )
        if not _is_ignored(rel):
            collected.add(rel)

    final_files = sorted(
        rel for rel in collected
        if rel not in excluded and not _is_ignored(rel)
    )
    digest = __import__("hashlib").sha256()
    for rel in final_files:
        path = common.resolve_inside(root_real, rel)
        try:
            data = path.read_bytes()
        except OSError as exc:
            raise common.FwlabError("FW_SOURCE_MISSING", f"无法读取源码文件: {rel}: {exc}") from exc
        rel_bytes = rel.encode("utf-8")
        digest.update(rel_bytes + b"\0")
        digest.update(str(len(data)).encode("ascii") + b"\0")
        digest.update(data + b"\0")
    return {"source_set_sha256": digest.hexdigest(), "source_files": final_files}
