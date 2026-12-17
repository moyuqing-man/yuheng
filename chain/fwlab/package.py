# -*- coding: utf-8 -*-
"""把固件源码与 fwlab 证据同步到交付包；默认不复制任何镜像二进制。

chain.py、g7_gate.py --rebuild 与 fwlab export 必须复用本模块，避免出现两套
文件白名单或哈希处理。报告和日志按原始字节复制，latest 中的相对路径保持有效。
"""

from __future__ import annotations

import json
import os
import re
import shutil
from pathlib import Path
from typing import Any, Iterable, Mapping

from . import common, profiles, source_hash

DISTRIBUTION_SCHEMA = "yuheng/fw-distribution@1"
POLICY = "source_and_evidence_no_binaries"
BINARY_SUFFIXES = {
    ".bin", ".elf", ".o", ".obj", ".hex", ".uf2", ".pyc", ".pyo",
    ".exe", ".dll", ".so", ".dylib", ".a", ".lib", ".zip", ".7z",
    ".rar", ".img", ".iso", ".core", ".dmp",
}
EXCLUDED_PARTS = {
    "approvals", "keys", "tokens", "queue", "queued-launch", "queued_launch",
    "worker.pid", "__pycache__", ".pio", ".git", "build", "esp32s3_build",
}
# task.json 只保留排障所需状态；args 中可能有本机绝对路径或票据，不整体复制。
TASK_COPY_FIELDS = (
    "schema", "id", "target_id", "mode", "state", "stage", "progress",
    "progress_note", "created_at", "updated_at", "started_at", "finished_at",
    "exit_code", "cancel_requested", "error", "report_path",
)
ROOT_TEXT_FILES = (
    "README.md", "WIRING.md", "FIRMWARE.md", "firmware_check.json",
    "test_results.json", "pinmap.json", "datasheet_pinmap.json",
    "platformio.ini", "build_host.ps1", "build_stm32.ps1",
    "build_esp32s3.ps1", "esp32s3_capture.py",
)
# 本机生成的 PlatformIO 覆盖配置不进入发布包；正式 platformio.ini 才复制。
EXCLUDED_ROOT_FILES = {"pio-local.ini"}
# 这些是证据/元数据，不参与 target source_set_sha256；可以在包内脱敏。
REDACTABLE_ROOT_FILES = {
    "pinmap.json", "firmware_check.json", "test_results.json",
    "datasheet_pinmap.json", "README.md", "WIRING.md", "FIRMWARE.md",
}
ABS_PATH_RE = re.compile(
    r'(?i)(?:[a-z]:[\\/]+(?:users|documents and settings)[\\/]+[^\s"\'<>]+'
    r'|/(?:home|Users)/[^\s"\'<>]+)'
)


def _redact_text(text: str, project_root: Path) -> tuple[str, bool]:
    """只替换项目根和用户目录 token，不触碰结论/哈希/标记语义。"""
    original = text
    root = project_root.resolve(strict=False)
    replacements = []
    home = Path(os.path.expanduser("~")).resolve(strict=False)
    for value, token in ((str(root), "<PROJECT_ROOT>"), (str(home), "<USER_HOME>")):
        replacements.append((value.replace("\\", "/"), token))
        replacements.append((value, token))
    # 正则覆盖历史报告中已不存在的其他用户目录（例如 C:\Users\alice）。
    for raw, token in replacements:
        if raw:
            text = text.replace(raw, token)
            text = text.replace(raw.replace("/", "\\"), token)

    def _user_repl(match: re.Match[str]) -> str:
        value = match.group(0)
        normalized = value.replace("\\", "/")
        lowered = normalized.lower()
        root_posix = root.as_posix()
        home_posix = home.as_posix()
        if root_posix.lower().startswith(lowered) and len(lowered) <= len(root_posix):
            return value
        if lowered.startswith(root_posix.lower()):
            return "<PROJECT_ROOT>" + normalized[len(root_posix):]
        if lowered.startswith(home_posix.lower()):
            return "<USER_HOME>" + normalized[len(home_posix):]
        if "/work/" in normalized:
            # 历史路径来自另一用户，但 work/<product>/... 是项目内相对结构；
            # 去掉用户名和机器前缀，不把未知绝对根带入包内。
            return "<PROJECT_ROOT>" + normalized[normalized.find("/work/"):]
        # 其他历史用户路径只保留 <USER_HOME>，丢弃具体用户名与本机目录。
        return "<USER_HOME>"

    text = ABS_PATH_RE.sub(_user_repl, text)
    # 去掉被正则整体替换后可能残留的尾随 JSON 标点不属于这里处理；递归
    # JSON 路径会在字符串值层面再次清理。
    return text, text != original


def _redact_json_value(value: Any, project_root: Path) -> tuple[Any, bool]:
    if isinstance(value, str):
        return _redact_text(value, project_root)
    if isinstance(value, list):
        changed_any = False
        rows = []
        for item in value:
            row, changed = _redact_json_value(item, project_root)
            rows.append(row)
            changed_any = changed_any or changed
        return rows, changed_any
    if isinstance(value, dict):
        changed_any = False
        row = {}
        for key, item in value.items():
            new_item, changed = _redact_json_value(item, project_root)
            row[key] = new_item
            changed_any = changed_any or changed
        return row, changed_any
    return value, False


def _copy_redacted_text(
    src: Path,
    dst: Path,
    project_root: Path,
    *,
    redact: bool,
) -> tuple[bool, str | None, str | None]:
    """返回 (copied/changed, original_sha, redacted_sha)。"""
    if not src.is_file() or src.is_symlink():
        return False, None, None
    raw = src.read_bytes()
    original_hash = common.sha256_bytes(raw)
    if not redact:
        _copy_bytes(src, dst)
        return True, original_hash, original_hash
    try:
        text = raw.decode("utf-8-sig")
    except UnicodeDecodeError:
        _copy_bytes(src, dst)
        return True, original_hash, original_hash
    if src.suffix.lower() == ".json":
        try:
            doc = json.loads(text)
            redacted_doc, changed = _redact_json_value(doc, project_root)
            output = (json.dumps(redacted_doc, ensure_ascii=False, indent=2) + "\n") \
                if changed else text
        except (json.JSONDecodeError, TypeError, ValueError):
            output, changed = _redact_text(text, project_root)
    else:
        output, changed = _redact_text(text, project_root)
    dst.parent.mkdir(parents=True, exist_ok=True)
    if changed:
        dst.write_bytes(output.encode("utf-8"))
    else:
        shutil.copyfile(src, dst)
    return changed, original_hash, common.sha256_file(dst)


def _inside_project(project_root: Path, path: Path, field: str) -> Path:
    root = project_root.resolve(strict=True)
    resolved = path.resolve(strict=False)
    try:
        resolved.relative_to(root)
    except ValueError as exc:
        raise common.FwlabError(
            "FW_PATH_UNSAFE", f"{field} 必须位于 project_root 内: {resolved}"
        ) from exc
    return resolved


def _copy_bytes(src: Path, dst: Path, *, exclude_binaries: bool = True) -> bool:
    if not src.is_file() or src.is_symlink():
        return False
    if exclude_binaries and src.suffix.lower() in BINARY_SUFFIXES:
        return False
    dst.parent.mkdir(parents=True, exist_ok=True)
    # 报告/日志必须逐字节一致，不能经过 JSON 重写。
    shutil.copyfile(src, dst)
    try:
        shutil.copystat(src, dst)
    except OSError:
        pass
    return True


def _reset_managed_tree(path: Path) -> None:
    """删除交付包内上一轮受管源码/任务树，避免陈旧文件污染源码集。"""
    if path.is_symlink():
        raise common.FwlabError("FW_PATH_UNSAFE", f"交付路径不得为符号链接: {path}")
    if path.is_dir():
        shutil.rmtree(path)


def _copy_tree_text(src: Path, dst: Path) -> list[str]:
    copied: list[str] = []
    if not src.is_dir() or src.is_symlink():
        return copied
    for dirpath, dirnames, filenames in os.walk(src, followlinks=False):
        current = Path(dirpath)
        dirnames[:] = sorted(
            name for name in dirnames
            if name not in EXCLUDED_PARTS and not (current / name).is_symlink()
        )
        for filename in sorted(filenames):
            path = current / filename
            rel = path.relative_to(src).as_posix()
            if path.suffix.lower() in BINARY_SUFFIXES:
                continue
            if filename.lower().endswith((".log", ".txt", ".md", ".json", ".csv")):
                if _copy_bytes(path, dst / rel):
                    copied.append(rel)
    return copied


def _safe_task_id(task_id: str) -> str:
    # 复用报告模块的严格 ID 规则，防止 task_id 变成路径穿越。
    from .report import _safe_report_id
    return _safe_report_id(task_id)


def _copy_tasks(
    source_fwlab: Path,
    dest_fwlab: Path,
    *,
    task_id: str | None,
    selected_entries: dict[str, Any],
    project_root: Path,
    redactions: list[dict[str, Any]],
) -> list[str]:
    tasks_root = source_fwlab / "tasks"
    if not tasks_root.is_dir():
        return []
    task_ids = [task_id] if task_id else sorted({
        str(summary.get("report_path", "")).split("/")[1]
        for summary in selected_entries.values()
        if isinstance(summary, dict)
        and len(str(summary.get("report_path", "")).split("/")) >= 2
        and str(summary.get("report_path", "")).split("/")[0] == "tasks"
    })
    copied: list[str] = []
    for raw_id in task_ids:
        if not raw_id:
            continue
        safe_id = _safe_task_id(raw_id)
        src_dir = common.resolve_inside(tasks_root, safe_id)
        if not src_dir.is_dir():
            continue
        dst_dir = dest_fwlab / "tasks" / safe_id
        for filename in ("report.json", "report.md", "README.md"):
            changed, old_sha, new_sha = _copy_redacted_text(
                src_dir / filename, dst_dir / filename, project_root, redact=True
            )
            if old_sha:
                rel = f"tasks/{safe_id}/{filename}"
                copied.append(rel)
                if changed:
                    redactions.append({"path": rel, "original_sha256": old_sha,
                                       "redacted_sha256": new_sha})
        task_path = src_dir / "task.json"
        if task_path.is_file():
            try:
                task_doc = common.read_json(task_path)
            except common.FwlabError:
                task_doc = None
            if isinstance(task_doc, dict):
                clean = {key: task_doc[key] for key in TASK_COPY_FIELDS
                         if key in task_doc}
                clean, changed = _redact_json_value(clean, project_root)
                common.write_json_atomic(dst_dir / "task.json", clean)
                copied.append(f"tasks/{safe_id}/task.json")
                if changed:
                    redactions.append({
                        "path": f"tasks/{safe_id}/task.json",
                        "original_sha256": common.sha256_file(task_path),
                        "redacted_sha256": common.sha256_file(dst_dir / "task.json"),
                    })
        # 日志逐个脱敏；报告中的 logs[].sha256/size 稍后按包内实际字节更新。
        logs_src = src_dir / "logs"
        if logs_src.is_dir():
            for log_path in sorted(logs_src.rglob("*")):
                if not log_path.is_file() or log_path.is_symlink():
                    continue
                if log_path.suffix.lower() in BINARY_SUFFIXES:
                    continue
                rel_log = log_path.relative_to(logs_src).as_posix()
                dst_log = dst_dir / "logs" / rel_log
                changed, old_sha, new_sha = _copy_redacted_text(
                    log_path, dst_log, project_root, redact=True
                )
                if old_sha:
                    rel = f"tasks/{safe_id}/logs/{rel_log}"
                    copied.append(rel)
                    if changed:
                        redactions.append({"path": rel, "original_sha256": old_sha,
                                           "redacted_sha256": new_sha})
    return copied


def _manifest_summary(
    fw: Path,
    target_ids: list[str],
    project_root: Path,
    target_docs: dict[str, dict[str, Any]],
) -> list[dict[str, Any]]:
    rows = []
    for target_id in target_ids:
        target = target_docs[target_id]
        try:
            manifest_path = None
            from . import images
            manifest_path = images.resolve_manifest_path(
                target, project_root, None, fw, for_write=False
            )
            manifest = common.read_json(manifest_path)
        except (common.FwlabError, OSError, ValueError):
            continue
        rows.append({
            "target_id": target_id,
            "manifest": f"images/{target_id}.json",
            "source_set_sha256": manifest.get("source_set_sha256"),
            "source_files": manifest.get("source_files") or [],
            # 镜像 role/path/sha256/size 只保留在供 G7 复验的正式 manifest
            # 原始字节中；distribution 摘要不复制这些字段。
        })
    return rows


def sync(
    work_fw_dir: str | os.PathLike[str],
    package_fw_dir: str | os.PathLike[str],
    project_root: str | os.PathLike[str],
    target_ids: Iterable[str] | None = None,
    run_dir: str | os.PathLike[str] | None = None,
    *,
    task_id: str | None = None,
) -> dict[str, Any]:
    """同步源码/证据并写 distribution.json；返回计数与相对文件列表。

    run_dir 仅用于兼容 chain 调用和定位可选的 test 结果；实际源目录由
    work_fw_dir 决定。target_ids 为空时复制 latest 中全部 target 的快照。
    """
    del run_dir  # 目前没有需要从 work 根额外复制的固件文件；保留统一签名。
    fw = Path(work_fw_dir).resolve(strict=True)
    if not fw.is_dir():
        raise common.FwlabError("FW_INPUT_MISSING", f"firmware 目录不存在: {fw}")
    root = Path(project_root).resolve(strict=True)
    pkg_fw = _inside_project(root, Path(package_fw_dir), "package_fw_dir")
    # 只允许 <project>/<package>/firmware 这一目标形态，避免误写任意源码目录。
    if pkg_fw.name != "firmware":
        raise common.FwlabError("FW_PATH_UNSAFE", "package_fw_dir 必须以 firmware 结尾")
    pkg_root = pkg_fw.parent
    if pkg_root == root or pkg_fw == fw:
        raise common.FwlabError("FW_PATH_UNSAFE", "拒绝同步到项目根或源 firmware 自身")
    source_fwlab = fw / "fwlab"
    dest_fwlab = pkg_fw / "fwlab"
    redactions: list[dict[str, Any]] = []
    # 仅清理本同步器拥有的固定目录；根 README/WIRING/报告 JSON 由白名单覆盖。
    for sub in ("include", "src", "tests", "target", "linker"):
        _reset_managed_tree(pkg_fw / sub)
    _reset_managed_tree(dest_fwlab / "targets")
    _reset_managed_tree(dest_fwlab / "images")
    _reset_managed_tree(dest_fwlab / "tasks")
    _reset_managed_tree(dest_fwlab / "build-logs")
    dest_fwlab.mkdir(parents=True, exist_ok=True)

    latest: dict[str, Any] = {}
    entries: dict[str, Any] = {}
    if (source_fwlab / "latest.json").is_file():
        latest = common.read_json(source_fwlab / "latest.json")
        if isinstance(latest, dict) and isinstance(latest.get("targets"), dict):
            entries = latest["targets"]
    ids = list(target_ids or [])
    if not ids:
        ids = sorted(entries)
    if task_id:
        safe_task = _safe_task_id(task_id)
        # 按 task 导出是显式历史证据入口，不要求该 task 仍是 target latest。
        task_report = source_fwlab / "tasks" / safe_task / "report.json"
        if not task_report.is_file():
            raise common.FwlabError(
                "FW_INPUT_MISSING", f"任务报告不存在: tasks/{safe_task}/report.json"
            )
        task_doc = common.read_json(task_report)
        requested = (task_doc.get("target") or {}).get("id") if isinstance(task_doc, dict) else None
        if not isinstance(requested, str) or not requested:
            raise common.FwlabError("FW_REPORT_INVALID", "历史任务报告缺少 target.id")
        ids = [requested]

    target_docs: dict[str, dict[str, Any]] = {}
    for target_id in ids:
        target = profiles.get_target(target_id, project_root=root)
        target_docs[target_id] = target
        # 每个 target 固定快照；单 target 另写 target.json 供 G7 archive 使用。
        common.write_json_atomic(dest_fwlab / "targets" / f"{target_id}.json", target)
        source_files = source_hash.compute_source_set(target, fw)["source_files"]
        for rel in source_files:
            src = fw / rel
            try:
                source_text = src.read_text(encoding="utf-8-sig")
            except (UnicodeDecodeError, OSError):
                source_text = ""
            if source_text and _redact_text(source_text, root)[1]:
                raise common.FwlabError(
                    "FW_SOURCE_PATH_UNREDACTABLE",
                    f"参与 source_set 的 {rel} 含本机绝对路径；为避免改变源码哈希，"
                    "交付同步拒绝脱敏该文件。请先改为项目相对路径并重新构建/生成清单",
                    details={"path": rel},
                )
            _copy_bytes(src, pkg_fw / rel)
        manifest_src = None
        try:
            from . import images
            manifest_src = images.resolve_manifest_path(
                target, root, None, fw, for_write=False
            )
        except common.FwlabError:
            manifest_src = None
        if manifest_src is not None and manifest_src.is_file():
            manifest_dst = dest_fwlab / "images" / f"{target_id}.json"
            changed, old_sha, new_sha = _copy_redacted_text(
                manifest_src, manifest_dst, root, redact=True
            )
            if changed and old_sha:
                redactions.append({"path": f"images/{target_id}.json",
                                   "original_sha256": old_sha,
                                   "redacted_sha256": new_sha})

    single_snapshot = dest_fwlab / "target.json"
    if len(target_docs) == 1:
        only_target = next(iter(target_docs.values()))
        common.write_json_atomic(single_snapshot, only_target)
    elif single_snapshot.is_file():
        # 单 target 包改为多 target 时，旧单文件不能继续参与自动匹配。
        single_snapshot.unlink()

    for filename in ROOT_TEXT_FILES:
        if filename in EXCLUDED_ROOT_FILES:
            continue
        changed, old_sha, new_sha = _copy_redacted_text(
            fw / filename, pkg_fw / filename, root, redact=True,
        )
        if changed and old_sha:
            redactions.append({"path": filename, "original_sha256": old_sha,
                               "redacted_sha256": new_sha})
    # 白名单根文件若已从源端删除，也不能在旧包中残留。
    current_root_names = (set(ROOT_TEXT_FILES) | {"README.md", "WIRING.md"}) \
        - EXCLUDED_ROOT_FILES
    for filename in current_root_names:
        destination = pkg_fw / filename
        if not (fw / filename).is_file() and destination.is_file():
            destination.unlink()
    # include/src/tests/target/stm32f405/linker 的额外文本也统一脱敏；
    # 属于 source_set 的文件已在上面经过“会改变 source hash 则拒绝”检查。
    for sub in ("include", "src", "tests", "target", "linker"):
        tree_src = fw / sub
        if not tree_src.is_dir():
            continue
        for path in sorted(tree_src.rglob("*")):
            if not path.is_file() or path.is_symlink():
                continue
            rel = path.relative_to(tree_src).as_posix()
            if path.suffix.lower() in BINARY_SUFFIXES:
                continue
            if path.suffix.lower() not in {".log", ".txt", ".md", ".json", ".csv",
                                           ".c", ".h", ".cpp", ".hpp", ".s", ".ld",
                                           ".ps1", ".py", ".ini"}:
                continue
            _copy_redacted_text(path, pkg_fw / sub / rel, root, redact=True)
    if (source_fwlab / "build-logs").is_dir():
        for log_path in sorted((source_fwlab / "build-logs").rglob("*")):
            if not log_path.is_file() or log_path.is_symlink():
                continue
            if log_path.suffix.lower() in BINARY_SUFFIXES:
                continue
            rel = log_path.relative_to(source_fwlab / "build-logs").as_posix()
            changed, old_sha, new_sha = _copy_redacted_text(
                log_path, dest_fwlab / "build-logs" / rel, root, redact=True
            )
            if changed and old_sha:
                redactions.append({"path": f"build-logs/{rel}",
                                   "original_sha256": old_sha,
                                   "redacted_sha256": new_sha})

    selected_entries = {target_id: entries[target_id] for target_id in ids
                        if target_id in entries}
    if task_id:
        safe_task = _safe_task_id(task_id)
        task_report_path = source_fwlab / "tasks" / safe_task / "report.json"
        image = task_doc.get("image") if isinstance(task_doc.get("image"), dict) else {}
        selected_entries = {requested: {
            "report_path": f"tasks/{safe_task}/report.json",
            "mode": task_doc.get("mode"),
            "verdict": task_doc.get("verdict"),
            "source_set_sha256": image.get("source_set_sha256"),
            "image_set_sha256": image.get("image_set_sha256"),
            "generated_at": task_doc.get("generated_at"),
            "report_sha256": common.sha256_file(task_report_path),
        }}
    if latest or task_id:
        archived_latest = dict(latest)
        archived_latest.setdefault("schema", "yuheng/fwlab-latest@1")
        archived_latest["targets"] = selected_entries
        if task_id and not latest:
            archived_latest["updated_at"] = task_doc.get("generated_at")
        common.write_json_atomic(dest_fwlab / "latest.json", archived_latest)
    else:
        common.write_json_atomic(dest_fwlab / "latest.json", {
            "schema": "yuheng/fwlab-latest@1",
            "updated_at": None, "targets": {},
        })
    copied_tasks = _copy_tasks(
        source_fwlab, dest_fwlab, task_id=task_id,
        selected_entries=selected_entries, project_root=root,
        redactions=redactions,
    )

    # 日志脱敏后字节数/哈希会变化；只更新包内报告的 logs[].size_bytes/sha256，
    # 以及 latest.report_sha256。其他报告字段（含 marker/结论/source hash）
    # 完全不动，因此包内 verify_latest 以脱敏后的自洽哈希复验。
    for target_id, summary in selected_entries.items():
        if not isinstance(summary, dict):
            continue
        rel_report = summary.get("report_path")
        if not isinstance(rel_report, str):
            continue
        report_path = common.resolve_inside(dest_fwlab, rel_report)
        if not report_path.is_file():
            continue
        report_doc = common.read_json(report_path)
        changed_report = False
        image = report_doc.get("image") if isinstance(report_doc.get("image"), dict) else {}
        manifest_rel = image.get("manifest_path")
        if isinstance(manifest_rel, str):
            archived_manifest = common.resolve_inside(dest_fwlab, manifest_rel)
            if archived_manifest.is_file():
                actual_manifest_sha = common.sha256_file(archived_manifest)
                if image.get("manifest_sha256") != actual_manifest_sha:
                    image["manifest_sha256"] = actual_manifest_sha
                    changed_report = True
        report_dir = report_path.parent
        for log in report_doc.get("logs") or []:
            if not isinstance(log, dict) or not isinstance(log.get("path"), str):
                continue
            log_path = common.resolve_inside(report_dir, log["path"])
            if log_path.is_file():
                actual_sha = common.sha256_file(log_path)
                actual_size = log_path.stat().st_size
                if log.get("sha256") != actual_sha or log.get("size_bytes") != actual_size:
                    log["sha256"] = actual_sha
                    log["size_bytes"] = actual_size
                    changed_report = True
        if changed_report:
            common.write_json_atomic(report_path, report_doc)
        new_hash = common.sha256_file(report_path)
        if latest:
            latest["targets"][target_id]["report_sha256"] = new_hash
        elif task_id:
            # task 导出的 selected_entries 是独立字典，下面统一构造 latest。
            pass
        if task_id and target_id in selected_entries:
            selected_entries[target_id]["report_sha256"] = new_hash
    if latest or task_id:
        common.write_json_atomic(dest_fwlab / "latest.json", latest if latest else {
            "schema": "yuheng/fwlab-latest@1",
            "updated_at": task_doc.get("generated_at"),
            "targets": selected_entries,
        })

    reports_redacted = any(
        item["path"].endswith("report.json") or "/logs/" in item["path"]
        for item in redactions
    )
    common.write_json_atomic(dest_fwlab / "redactions.json", {
        "schema": "yuheng/fw-redactions@1",
        "policy": "paths_only_rehash_archived_evidence",
        "reports_redacted": reports_redacted,
        "files": redactions,
        "note": "original_sha256 仅用于来源核对；包内报告以 redacted_sha256 和重算后的 "
                "latest/log hash 复验。未修改原始 work 证据。",
    })

    distribution = {
        "schema": DISTRIBUTION_SCHEMA,
        "policy": POLICY,
        "generated_at": common.utc_now_iso(),
        "image_binaries_included": False,
        "rerun_simulation_requires_build": True,
        "reports_redacted": reports_redacted,
        "redactions_manifest": "redactions.json",
        "targets": ids,
        "task_id": task_id,
        "rebuild": {
            "firmware_root": "..",
            "steps": [
                "安装 target 所需 Arm GCC/PlatformIO 与 Renode/QEMU；先运行对应 build 脚本",
                "构建后执行 python -m chain.fwlab manifest --target <id> --firmware <firmware-root>",
                "执行 python -m chain.fwlab prepare --target <id> --firmware <firmware-root>",
                "执行 python -m chain.fwlab run --target <id> --mode simulate --wait",
            ],
            "note": "未携带 .bin/.elf；历史报告有效不等于现在无需构建即可复跑。",
        },
        "images": _manifest_summary(fw, ids, root, target_docs),
        "evidence": {
            "latest": "latest.json",
            "target_snapshots": [f"targets/{target_id}.json" for target_id in ids],
            "tasks": copied_tasks,
        },
    }
    common.write_json_atomic(dest_fwlab / "distribution.json", distribution)
    files = [
        path.relative_to(pkg_fw).as_posix()
        for path in pkg_fw.rglob("*") if path.is_file()
    ]
    return {
        "ok": True,
        "policy": POLICY,
        "package_firmware": str(pkg_fw),
        "fwlab_root": str(dest_fwlab),
        "target_ids": ids,
        "task_id": task_id,
        "files_copied": len(files),
        "files": sorted(files),
        "image_binaries_included": False,
        "rerun_simulation_requires_build": True,
    }
