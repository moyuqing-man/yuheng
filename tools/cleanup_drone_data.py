#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""安全清理仓库内的无人机样件数据、测试残留与历史中间产物。

设计原则：
1. 默认 dry-run：只生成 JSON/CSV 清单，不删除任何文件；
2. --apply 必须先完整备份（保留相对路径 + 每个文件 SHA256）并写入 manifest.json，
   备份校验通过后才删除；任何失败都可按 manifest 恢复；
3. 只处理白名单路径模式，根目录由脚本位置或 --root 决定，拒绝整盘/根外/路径穿越；
4. 不跟随符号链接 / Windows 目录联接，遇到数据库文件、正在写入标记或无法识别目录跳过并报错；
5. 明确禁止命中 `yuheng_drone`、`yuheng-drone`、`docs/archive`，避免误删插件与历史档案；
6. 宣传素材（promo/vibemotion）默认不删，只有显式 --include-promotion 才纳入。

用法：
  python tools/cleanup_drone_data.py --scope app --dry-run
  python tools/cleanup_drone_data.py --scope app --apply --backup runs/cleanup-backup
  python tools/cleanup_drone_data.py --scope all-generated --include-work --dry-run
  python tools/cleanup_drone_data.py --scope all-generated --include-work --apply --backup runs/cleanup-backup
  python tools/cleanup_drone_data.py --restore runs/cleanup-backup/manifest.json
"""
from __future__ import annotations

import argparse
import csv
import datetime as _dt
import fnmatch
import hashlib
import io
import json
import os
import shutil
import sys
from pathlib import Path, PurePosixPath
from typing import Any

MANIFEST_SCHEMA = "yuheng/cleanup-manifest@1"
DEFAULT_BACKUP = "runs/cleanup-backup"

# (相对路径, 分类, 类型)
APP_TARGETS: list[tuple[str, str, str]] = [
    ("fixtures/demo/deliverables/drone-product", "fixture", "dir"),
    ("fixtures/demo/deliverables/drone3d", "fixture", "dir"),
    ("fixtures/demo/output/drone-full", "fixture", "dir"),
    ("fixtures/graph/drone3d.model.graph.json", "fixture", "file"),
    ("deliverables/drone-chain", "deliverable", "dir"),
    ("deliverables/drone-product", "deliverable", "dir"),
    ("deliverables/drone3d", "deliverable", "dir"),
    ("output/drone", "output", "dir"),
    ("output/drone-full", "output", "dir"),
    ("runs/drone", "run", "dir"),
]

# (父目录, 名称 glob, 分类)
WORK_PATTERNS: list[tuple[str, str, str]] = [
    ("work/_prev", "drone*", "work"),
    ("labs/mvbuild/out", "drone*", "labs"),
]

PROMOTION_PATTERNS: list[tuple[str, str, str]] = [
    ("promo/assets", "drone*", "promotion"),
    ("vibemotion/assets", "drone*", "promotion"),
]

FORBIDDEN_TOKENS = ("yuheng_drone", "yuheng-drone", "docs/archive")
DB_SUFFIXES = (".db", ".sqlite", ".sqlite3", ".db-wal", ".db-shm", ".db-journal")
WRITE_MARKER_SUFFIXES = (".lck", ".tmp", ".part", ".partial", ".swp", ".writing")
WRITE_MARKER_PREFIXES = ("~$",)


class CleanupError(RuntimeError):
    """致命错误：参数/根目录/路径安全校验失败。"""


class SkipCandidate(RuntimeError):
    """单个候选需要跳过（不删除），记录原因。"""


def now_iso() -> str:
    return _dt.datetime.now().astimezone().isoformat(timespec="seconds")


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def is_link(path: Path) -> bool:
    """判断符号链接 / Windows 目录联接（reparse point），不跟随。"""
    try:
        if path.is_symlink():
            return True
    except OSError:
        return True
    try:
        st = os.lstat(path)
    except OSError:
        return False
    attrs = getattr(st, "st_file_attributes", 0)
    if attrs & 0x400:  # FILE_ATTRIBUTE_REPARSE_POINT
        return True
    is_junction = getattr(path, "is_junction", None)
    if callable(is_junction):
        try:
            if is_junction():
                return True
        except OSError:
            return True
    return False


def normalize_rel(rel: str) -> PurePosixPath:
    if not isinstance(rel, str) or not rel.strip() or "\x00" in rel:
        raise CleanupError("空路径或含 NUL，拒绝")
    raw = rel.replace("\\", "/").strip()
    if raw.startswith("/") or (len(raw) >= 2 and raw[1] == ":"):
        raise CleanupError(f"拒绝绝对路径/盘符路径：{rel!r}")
    p = PurePosixPath(raw)
    if p.is_absolute() or any(part in ("", ".", "..") for part in p.parts):
        raise CleanupError(f"拒绝路径穿越或非法片段：{rel!r}")
    low = raw.lower()
    for token in FORBIDDEN_TOKENS:
        if token in low:
            raise CleanupError(f"命中禁止匹配 {token}，拒绝：{rel!r}")
    return p


def is_within(child: Path, root: Path) -> bool:
    try:
        child.resolve(strict=False).relative_to(root)
        return True
    except (ValueError, OSError):
        return False


def check_root(root: Path) -> Path:
    """根目录必须是明确存在的本地目录，禁止整盘/文件系统根。"""
    try:
        resolved = root.expanduser().resolve(strict=True)
    except OSError as exc:
        raise CleanupError(f"根目录不存在或不可访问：{root}（{exc}）") from exc
    if not resolved.is_dir():
        raise CleanupError(f"根目录不是目录：{resolved}")
    if resolved.parent == resolved:
        raise CleanupError(f"拒绝使用文件系统根作为仓库根：{resolved}")
    if len(resolved.parts) <= 1:
        raise CleanupError(f"根目录过于宽泛，拒绝扫描整盘：{resolved}")
    return resolved


def resolve_candidate(root: Path, rel: str) -> Path:
    """把相对路径安全解析到 root 内；拒绝穿越、根外、链接祖先与禁止匹配。"""
    p = normalize_rel(rel)
    cur = root
    for part in p.parts:
        cur = cur / part
        if is_link(cur):
            raise SkipCandidate(f"符号链接/目录联接，跳过：{rel}")
    if cur.exists():
        try:
            canon = cur.resolve(strict=True)
        except OSError as exc:
            raise SkipCandidate(f"无法解析候选路径：{rel}（{exc}）") from exc
        try:
            canon.relative_to(root)
        except ValueError as exc:
            raise CleanupError(f"候选 canonical 路径位于仓库根之外：{rel} -> {canon}") from exc
    return cur


def _walk_entries(root: Path, base: Path) -> list[tuple[Path, str]]:
    """遍历候选目录（不跟随链接），返回 (绝对路径, 相对 root 的 posix 路径)。"""
    out: list[tuple[Path, str]] = []
    stack = [base]
    while stack:
        cur = stack.pop()
        try:
            entries = list(os.scandir(cur))
        except OSError as exc:
            raise SkipCandidate(f"无法读取目录 {cur}：{exc}") from exc
        entries.sort(key=lambda e: e.name.lower())
        for ent in entries:
            p = Path(ent.path)
            if is_link(p):
                raise SkipCandidate(f"目录内包含符号链接/联接，跳过：{p.relative_to(root)}")
            if ent.is_dir(follow_symlinks=False):
                stack.append(p)
            elif ent.is_file(follow_symlinks=False):
                out.append((p, p.relative_to(root).as_posix()))
            else:
                raise SkipCandidate(f"无法识别的文件类型，跳过：{p.relative_to(root)}")
    out.sort(key=lambda x: x[1])
    return out


def _is_artifact_lock(path: Path) -> bool:
    """区分数据产物（如 spec.lock 的 JSON 版本锁）与真正的写入锁文件。"""
    try:
        if path.stat().st_size > 65536:
            return False
        data = json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError, UnicodeDecodeError):
        return False
    return isinstance(data, dict) and any(k in data for k in ("lock_version", "versions", "schema"))


def _is_db_or_writing(path: Path) -> str | None:
    low = path.name.lower()
    for suffix in DB_SUFFIXES:
        if low.endswith(suffix):
            return f"数据库文件（{suffix}），跳过"
    for suffix in WRITE_MARKER_SUFFIXES:
        if low.endswith(suffix):
            return f"正在写入/临时标记（{suffix}），跳过"
    if low.endswith(".lock") and not _is_artifact_lock(path):
        return "正在写入/临时标记（.lock），跳过"
    for prefix in WRITE_MARKER_PREFIXES:
        if low.startswith(prefix):
            return "Office 临时写入文件，跳过"
    if low in (".git", ".hg", ".svn"):
        return "版本控制目录，跳过"
    return None


def inspect_candidate(root: Path, rel: str, category: str, expected_type: str) -> dict[str, Any]:
    path = resolve_candidate(root, rel)
    item: dict[str, Any] = {
        "path": rel,
        "original_path": rel,
        "category": category,
        "expected_type": expected_type,
        "type": "",
        "size_bytes": 0,
        "file_count": 0,
        "action": "delete",
        "result": "dry_run",
        "error": "",
        "backup_path": "",
        "files": [],
    }
    if not path.exists():
        item["result"] = "missing"
        item["action"] = "skip"
        return item
    if is_link(path):
        item["result"] = "skipped"
        item["action"] = "skip"
        item["error"] = "符号链接/目录联接，跳过"
        return item
    if path.is_file():
        item["type"] = "file"
        reason = _is_db_or_writing(path)
        if reason:
            item["result"] = "skipped"
            item["action"] = "skip"
            item["error"] = reason
            return item
        files = [(path, rel)]
    elif path.is_dir():
        item["type"] = "dir"
        try:
            files = _walk_entries(root, path)
        except SkipCandidate as exc:
            item["result"] = "skipped"
            item["action"] = "skip"
            item["error"] = str(exc)
            return item
        for p, _rel in files:
            reason = _is_db_or_writing(p)
            if reason:
                item["result"] = "skipped"
                item["action"] = "skip"
                item["error"] = f"{reason}：{p.relative_to(root).as_posix()}"
                return item
    else:
        item["result"] = "skipped"
        item["action"] = "skip"
        item["error"] = "无法识别的目录/文件类型，跳过"
        return item

    file_rows = []
    total = 0
    for p, frel in files:
        try:
            size = p.stat().st_size
        except OSError as exc:
            item["result"] = "skipped"
            item["action"] = "skip"
            item["error"] = f"无法读取文件大小：{frel}（{exc}）"
            return item
        total += size
        file_rows.append({"path": frel, "size_bytes": size, "sha256": ""})
    item["file_count"] = len(file_rows)
    item["size_bytes"] = total
    item["files"] = file_rows
    return item


def discover_candidates(
    root: Path, scope: str, include_work: bool, include_promotion: bool
) -> tuple[list[dict[str, Any]], list[str]]:
    """返回候选条目与预检错误（不删除）。"""
    specs: list[tuple[str, str, str, bool]] = []
    for rel, category, typ in APP_TARGETS:
        specs.append((rel, category, typ, False))
    if include_work or scope == "all-generated":
        for parent, pat, category in WORK_PATTERNS:
            specs.append((f"{parent}/{pat}", category, "any", True))
    if include_promotion:
        for parent, pat, category in PROMOTION_PATTERNS:
            specs.append((f"{parent}/{pat}", category, "any", True))

    items: list[dict[str, Any]] = []
    errors: list[str] = []
    seen: set[str] = set()

    def add_exact(rel: str, category: str, typ: str) -> None:
        if rel in seen:
            return
        seen.add(rel)
        try:
            items.append(inspect_candidate(root, rel, category, typ))
        except CleanupError as exc:
            errors.append(str(exc))
            items.append({
                "path": rel, "original_path": rel, "category": category,
                "expected_type": typ, "type": "", "size_bytes": 0, "file_count": 0,
                "action": "skip", "result": "error", "error": str(exc),
                "backup_path": "", "files": [],
            })
        except SkipCandidate as exc:
            items.append({
                "path": rel, "original_path": rel, "category": category,
                "expected_type": typ, "type": "", "size_bytes": 0, "file_count": 0,
                "action": "skip", "result": "skipped", "error": str(exc),
                "backup_path": "", "files": [],
            })

    for rel, category, typ, is_glob in specs:
        if not is_glob:
            add_exact(rel, category, typ)
            continue
        parent_rel, pattern = rel.rsplit("/", 1)
        try:
            parent = resolve_candidate(root, parent_rel)
        except CleanupError as exc:
            errors.append(str(exc))
            continue
        except SkipCandidate as exc:
            items.append({
                "path": parent_rel, "original_path": parent_rel, "category": category,
                "expected_type": "dir", "type": "", "size_bytes": 0, "file_count": 0,
                "action": "skip", "result": "skipped", "error": str(exc),
                "backup_path": "", "files": [],
            })
            continue
        if not parent.is_dir():
            continue
        try:
            entries = sorted(parent.iterdir(), key=lambda p: p.name.lower())
        except OSError as exc:
            errors.append(f"无法读取目录 {parent_rel}：{exc}")
            continue
        for ent in entries:
            if not fnmatch.fnmatch(ent.name.lower(), pattern.lower()):
                continue
            child_rel = f"{parent_rel}/{ent.name}"
            low = child_rel.lower()
            if any(tok in low for tok in FORBIDDEN_TOKENS):
                errors.append(f"命中禁止匹配，跳过：{child_rel}")
                continue
            add_exact(child_rel, category, "any")
    return items, errors


def ensure_inside_root(root: Path, rel_or_path: str, *, label: str) -> Path:
    raw = str(rel_or_path).replace("\\", "/")
    if raw.startswith("/") or (len(raw) >= 2 and raw[1] == ":"):
        p = Path(rel_or_path).expanduser()
        if not p.is_absolute():
            raise CleanupError(f"{label} 路径非法：{rel_or_path}")
    else:
        p = root / Path(*PurePosixPath(raw).parts)
    # 允许路径尚不存在：用父目录 canonical 判断是否仍在 root 内
    if not is_within(p, root):
        raise CleanupError(f"{label} 必须位于仓库根内：{rel_or_path} -> {p}")
    return p


def backup_candidate(root: Path, backup_root: Path, item: dict[str, Any]) -> None:
    """把候选完整复制到备份目录并校验每个文件 SHA256；失败抛异常。"""
    rel = item["path"]
    src_base = root / Path(*PurePosixPath(rel).parts)
    dst_base = backup_root / "files" / Path(*PurePosixPath(rel).parts)
    if dst_base.exists() or is_link(dst_base):
        raise CleanupError(f"备份目标已存在，拒绝覆盖：{dst_base}")
    dst_base.parent.mkdir(parents=True, exist_ok=True)
    if item["type"] == "file":
        src = src_base
        if is_link(src) or not src.is_file():
            raise CleanupError(f"源文件不可备份：{src}")
        digest = sha256_file(src)
        dst_base.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst_base)
        if sha256_file(dst_base) != digest:
            raise CleanupError(f"备份校验失败（SHA256 不一致）：{rel}")
        item["files"] = [{
            "path": rel,
            "original_path": rel,
            "backup_path": dst_base.relative_to(backup_root).as_posix(),
            "size_bytes": src.stat().st_size,
            "sha256": digest,
        }]
    else:
        if not src_base.is_dir() or is_link(src_base):
            raise CleanupError(f"源目录不可备份：{src_base}")
        dst_base.mkdir(parents=True, exist_ok=True)
        files = []
        for p, frel in _walk_entries(root, src_base):
            inner = Path(*PurePosixPath(frel).parts).relative_to(Path(*PurePosixPath(rel).parts))
            dst = dst_base / inner
            dst.parent.mkdir(parents=True, exist_ok=True)
            digest = sha256_file(p)
            shutil.copy2(p, dst)
            if sha256_file(dst) != digest:
                raise CleanupError(f"备份校验失败（SHA256 不一致）：{frel}")
            files.append({
                "path": frel,
                "original_path": frel,
                "backup_path": dst.relative_to(backup_root).as_posix(),
                "size_bytes": p.stat().st_size,
                "sha256": digest,
            })
        item["files"] = files
    item["backup_path"] = (Path("files") / Path(*PurePosixPath(rel).parts)).as_posix()
    item["file_count"] = len(item["files"])
    item["size_bytes"] = sum(f["size_bytes"] for f in item["files"])


def delete_candidate(root: Path, item: dict[str, Any]) -> None:
    rel = item["path"]
    target = resolve_candidate(root, rel)
    if is_link(target):
        raise SkipCandidate("删除前发现符号链接/目录联接，跳过")
    if item["type"] == "file":
        if target.is_file():
            target.unlink()
    elif item["type"] == "dir":
        if target.is_dir():
            shutil.rmtree(target)
    else:
        raise CleanupError(f"未知类型，拒绝删除：{rel}")


def write_manifest(path: Path, manifest: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, path)


def manifest_csv(manifest: dict[str, Any]) -> str:
    buf = io.StringIO()
    writer = csv.writer(buf, lineterminator="\n")
    writer.writerow([
        "path", "category", "type", "size_bytes", "file_count",
        "action", "result", "backup_path", "error",
    ])
    for it in manifest.get("items", []):
        writer.writerow([
            it.get("path", ""), it.get("category", ""), it.get("type", ""),
            it.get("size_bytes", 0), it.get("file_count", 0),
            it.get("action", ""), it.get("result", ""),
            it.get("backup_path", ""), it.get("error", ""),
        ])
    return buf.getvalue()


def run_cleanup(args: argparse.Namespace) -> int:
    root = check_root(Path(args.root) if args.root else Path(__file__).resolve().parents[1])
    scope = args.scope
    include_work = bool(args.include_work) or scope == "all-generated"
    include_promotion = bool(args.include_promotion)
    dry_run = not bool(args.apply)

    backup_arg = args.backup or DEFAULT_BACKUP
    backup_root = ensure_inside_root(root, backup_arg, label="备份目录")
    if backup_root.exists() and not backup_root.is_dir():
        raise CleanupError(f"备份路径不是目录：{backup_root}")
    manifest_out = (
        ensure_inside_root(root, args.manifest_out, label="清单路径")
        if args.manifest_out
        else (backup_root / ("manifest-dryrun.json" if dry_run else "manifest.json"))
    )
    if dry_run and args.manifest_out is None and backup_arg == DEFAULT_BACKUP:
        manifest_out = backup_root / "manifest-dryrun.json"

    items, errors = discover_candidates(root, scope, include_work, include_promotion)
    for it in items:
        if it["result"] == "missing":
            continue
        if not dry_run and it["result"] == "dry_run":
            try:
                backup_candidate(root, backup_root, it)
            except (CleanupError, OSError, SkipCandidate) as exc:
                it["result"] = "error"
                it["action"] = "skip"
                it["error"] = f"备份失败：{exc}"
                continue
            try:
                delete_candidate(root, it)
                it["result"] = "deleted"
            except (CleanupError, OSError, SkipCandidate) as exc:
                it["result"] = "error"
                it["error"] = f"删除失败（备份已保留，可按 manifest 恢复）：{exc}"

    total_bytes = sum(it["size_bytes"] for it in items if it["result"] in ("dry_run", "deleted", "error"))
    total_files = sum(it["file_count"] for it in items if it["result"] in ("dry_run", "deleted", "error"))
    manifest: dict[str, Any] = {
        "schema": MANIFEST_SCHEMA,
        "created_at": now_iso(),
        "root": str(root),
        "scope": scope,
        "dry_run": dry_run,
        "include_work": include_work,
        "include_promotion": include_promotion,
        "backup_dir": str(backup_root) if not dry_run else "",
        "backup_dir_rel": backup_root.relative_to(root).as_posix(),
        "totals": {
            "items": len(items),
            "present_items": sum(1 for it in items if it["result"] not in ("missing",)),
            "deleted_items": sum(1 for it in items if it["result"] == "deleted"),
            "planned_items": sum(1 for it in items if it["result"] == "dry_run"),
            "skipped_items": sum(1 for it in items if it["result"] == "skipped"),
            "error_items": sum(1 for it in items if it["result"] == "error"),
            "bytes": total_bytes,
            "files": total_files,
        },
        "errors": errors,
        "items": items,
    }
    write_manifest(manifest_out, manifest)
    csv_text = manifest_csv(manifest)
    csv_path = manifest_out.with_suffix(".csv")
    csv_path.write_text(csv_text, encoding="utf-8-sig")

    print(csv_text, end="")
    for line in errors:
        print(f"[error] {line}", file=sys.stderr)
    for it in items:
        if it["result"] in ("skipped", "error") and it.get("error"):
            print(f"[skip] {it['path']}: {it['error']}", file=sys.stderr)
    mode = "DRY-RUN（未删除）" if dry_run else "APPLY（已备份后删除）"
    print(
        f"[cleanup] mode={mode} scope={scope} items={len(items)} "
        f"bytes={total_bytes} manifest={manifest_out} csv={csv_path}",
        file=sys.stderr,
    )
    fatal = any(it["result"] == "error" for it in items) or bool(errors)
    return 1 if fatal else 0


def restore_from_manifest(manifest_path: Path, root: Path) -> dict[str, Any]:
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    if data.get("schema") != MANIFEST_SCHEMA:
        raise CleanupError("manifest schema 不匹配，拒绝恢复")
    backup_root = manifest_path.parent
    restored_files = 0
    restored_items = 0
    errors: list[str] = []
    for it in data.get("items", []):
        if it.get("result") not in ("deleted", "error"):
            continue
        if not it.get("files"):
            continue
        rel = it.get("path", "")
        try:
            target_base = resolve_candidate(root, rel)
        except (CleanupError, SkipCandidate) as exc:
            errors.append(f"{rel}: {exc}")
            continue
        item_ok = True
        for f in it["files"]:
            frel = f.get("path") or f.get("original_path") or ""
            try:
                target = resolve_candidate(root, frel)
            except (CleanupError, SkipCandidate) as exc:
                errors.append(f"{frel}: {exc}")
                item_ok = False
                continue
            bpath = backup_root / Path(*PurePosixPath(f["backup_path"]).parts)
            if not bpath.is_file() or is_link(bpath):
                errors.append(f"{frel}: 备份文件缺失或为链接：{bpath}")
                item_ok = False
                continue
            digest = sha256_file(bpath)
            if f.get("sha256") and digest != f["sha256"]:
                errors.append(f"{frel}: 备份 SHA256 与 manifest 不一致")
                item_ok = False
                continue
            try:
                target.parent.mkdir(parents=True, exist_ok=True)
                if target.exists() and not target.is_file():
                    raise CleanupError(f"恢复目标不是普通文件：{target}")
                shutil.copy2(bpath, target)
                if sha256_file(target) != digest:
                    raise CleanupError("恢复后 SHA256 校验失败")
                restored_files += 1
            except (CleanupError, OSError) as exc:
                errors.append(f"{frel}: 恢复失败：{exc}")
                item_ok = False
        if item_ok:
            restored_items += 1
    return {"items": restored_items, "files": restored_files, "errors": errors}


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--root", help="仓库/数据根目录；默认脚本所在仓库根")
    p.add_argument("--scope", choices=("app", "all-generated"), default="app",
                   help="app=应用交付数据；all-generated=app+work/labs 中间产物（宣传素材仍需 --include-promotion）")
    p.add_argument("--dry-run", action="store_true", help="只生成清单，不删除（默认行为）")
    p.add_argument("--apply", action="store_true", help="备份校验后真正删除")
    p.add_argument("--backup", help=f"备份目录（仓库根内相对路径）；默认 {DEFAULT_BACKUP}")
    p.add_argument("--manifest-out", help="清单 JSON 输出路径（仓库根内）；默认写到备份目录")
    p.add_argument("--include-work", action="store_true", help="纳入 work/_prev/drone* 与 labs/mvbuild/out/drone*")
    p.add_argument("--include-promotion", action="store_true", help="显式确认纳入 promo/vibemotion 宣传素材（默认不删）")
    p.add_argument("--restore", help="按 manifest.json 恢复已删除文件")
    return p


def main(argv: list[str] | None = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass
    args = build_parser().parse_args(argv)
    try:
        if args.restore:
            root = check_root(Path(args.root) if args.root else Path(__file__).resolve().parents[1])
            manifest_path = Path(args.restore)
            if not manifest_path.is_absolute():
                manifest_path = root / manifest_path
            manifest_path = manifest_path.expanduser().resolve(strict=True)
            result = restore_from_manifest(manifest_path, root)
            print(json.dumps(result, ensure_ascii=False, indent=2))
            for err in result["errors"]:
                print(f"[restore-error] {err}", file=sys.stderr)
            return 1 if result["errors"] else 0
        if args.apply and args.dry_run:
            raise CleanupError("--apply 与 --dry-run 不能同时使用")
        return run_cleanup(args)
    except CleanupError as exc:
        print(f"[cleanup-error] {exc}", file=sys.stderr)
        return 2
    except OSError as exc:
        print(f"[cleanup-error] {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
