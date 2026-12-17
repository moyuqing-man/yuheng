# -*- coding: utf-8 -*-
"""fwlab 任务状态机、跨进程全局锁、增量日志与取消请求。

锁文件位于 ``<fwlab-root>/global.lock.json``。同一时刻只允许一个任务访问
硬件/仿真器；锁的所有者是任务 worker 的根 pid。进程消失后允许回收，但会把
回收事实写入新旧任务记录，并由下一份报告继续携带。
"""

from __future__ import annotations

import json
import os
import secrets
import sys
import time
from datetime import datetime
from pathlib import Path
from typing import Any, Mapping

from . import common

TASK_SCHEMA = "yuheng/fw-task@1"
ACTIVE_STATES = {"queued", "preparing", "running", "verifying", "collecting"}
TERMINAL_STATES = {"succeeded", "failed", "cancelled", "timed_out"}
STAGE_PROGRESS = {
    "prepare": 5,
    "image": 15,
    "starting": 30,
    "run": 30,
    "write": 30,
    "verify": 90,
    "collect": 100,
    "finished": 100,
}
MAX_LOG_LIMIT = 262144
DEFAULT_LOG_LIMIT = 65536


def new_task_id(now: datetime | None = None) -> str:
    stamp = (now or datetime.now()).strftime("%Y%m%d-%H%M%S")
    return f"fw-{stamp}-{secrets.token_hex(3)}"


def task_dir(fwlab_root: str | Path, task_id: str) -> Path:
    root = Path(fwlab_root).resolve(strict=False)
    return common.resolve_inside(root, f"tasks/{task_id}")


def _initial_task(
    task_id: str,
    target_id: str,
    mode: str,
    *,
    params: Mapping[str, Any] | None = None,
    timeout_s: int | float | None = None,
) -> dict[str, Any]:
    now = common.utc_now_iso()
    return {
        "schema": TASK_SCHEMA,
        "id": task_id,
        "target_id": target_id,
        "mode": mode,
        "state": "queued",
        "stage": "prepare",
        "progress": None,
        "progress_note": "等待执行；真实阶段开始前不伪造百分比",
        "created_at": now,
        "updated_at": now,
        "started_at": None,
        "finished_at": None,
        "pid": 0,
        "runner_pid": 0,
        "last_pid": 0,
        "last_runner_pid": 0,
        "exit_code": None,
        "cancel_requested": False,
        "error": None,
        "report_path": None,
        "timeout_s": timeout_s,
        "params": dict(params or {}),
        "stale_lock_reclaimed": False,
        "stale_lock": None,
        "detach": None,
        "work": params.get("work") if params else None,
        "firmware": params.get("firmware") if params else None,
        "netlist": params.get("netlist") if params else None,
        "port": params.get("port") if params else None,
        "probe": params.get("probe") if params else None,
        "scenario": params.get("scenario") if params else None,
        "erase_all": bool(params.get("erase_all")) if params else False,
        "physical_confirm": bool(params.get("physical_confirm")) if params else False,
        "approval_ticket": params.get("approval_ticket") if params else None,
        "worker_token": secrets.token_urlsafe(24),
    }


def allocate_task(
    fwlab_root: str | Path,
    target_id: str,
    mode: str,
    *,
    task_id: str | None = None,
    params: Mapping[str, Any] | None = None,
    timeout_s: int | float | None = None,
) -> tuple[str, Path, dict[str, Any]]:
    """原子创建新任务目录；调用方应先持有全局锁。"""
    root = Path(fwlab_root)
    common.ensure_dir(root)
    for _attempt in range(20):
        candidate_id = task_id or new_task_id()
        directory = task_dir(root, candidate_id)
        try:
            directory.mkdir(parents=True, exist_ok=False)
            break
        except FileExistsError:
            if task_id is not None:
                raise common.FwlabError("FW_LOCKED", f"任务目录已存在: {candidate_id}")
            continue
        except OSError as exc:
            raise common.FwlabError("FW_REPORT_WRITE", f"无法创建任务目录: {exc}") from exc
    else:
        raise common.FwlabError("FW_LOCKED", "无法分配唯一任务 id")
    common.ensure_dir(directory / "logs")
    doc = _initial_task(
        candidate_id, target_id, mode, params=params, timeout_s=timeout_s
    )
    common.write_json_atomic(directory / "task.json", doc)
    return candidate_id, directory, doc


def _allowed_fields(doc: Mapping[str, Any]) -> set[str]:
    allowed = set(_initial_task(
        str(doc.get("id")), str(doc.get("target_id")), str(doc.get("mode"))
    ))
    # 旧版本 task.json 没有新字段；允许补写这些前向兼容字段。
    allowed.update({"runner_pid", "last_pid", "last_runner_pid", "timeout_s", "params", "stale_lock_reclaimed",
                    "stale_lock", "detach", "worker_token", "work", "firmware",
                    "netlist", "port", "probe", "scenario", "erase_all",
                    "physical_confirm", "approval_ticket"})
    return allowed


def update_task(directory: str | Path, **changes: Any) -> dict[str, Any]:
    path = Path(directory) / "task.json"
    doc = common.read_json(path)
    if not isinstance(doc, dict):
        raise common.FwlabError("FW_REPORT_INVALID", "task.json 必须是对象")
    allowed = _allowed_fields(doc)
    for key, value in changes.items():
        if key not in allowed or key in ("schema", "id", "target_id", "mode", "created_at"):
            raise common.FwlabError("FW_CONTRACT_INVALID", f"不可更新的任务字段: {key}")
        doc[key] = value
    doc["updated_at"] = common.utc_now_iso()
    common.write_json_atomic(path, doc)
    return doc


def get_task(fwlab_root: str | Path, task_id: str) -> tuple[dict[str, Any], Path]:
    directory = task_dir(fwlab_root, task_id)
    path = directory / "task.json"
    doc = common.read_json(path)
    if not isinstance(doc, dict) or doc.get("id") != task_id:
        raise common.FwlabError("FW_REPORT_INVALID", f"task.json 无效: {task_id}")
    return doc, directory


def mark_running(directory: str | Path, stage: str = "prepare", note: str | None = None) -> dict[str, Any]:
    return set_stage(
        directory,
        state="preparing",
        stage=stage,
        progress=STAGE_PROGRESS["prepare"],
        note=note or "准备任务与真实只读预检",
        started_at=common.utc_now_iso(),
        pid=os.getpid(),
    )


def set_stage(
    directory: str | Path,
    *,
    state: str,
    stage: str,
    progress: int | None,
    note: str,
    **extra: Any,
) -> dict[str, Any]:
    """只接受计划定义的真实阶段权重；调用方不能用定时器任意增加进度。"""
    if state not in ACTIVE_STATES:
        raise common.FwlabError("FW_CONTRACT_INVALID", f"非法活动状态: {state}")
    expected = STAGE_PROGRESS.get(stage)
    if expected is None:
        raise common.FwlabError("FW_CONTRACT_INVALID", f"未知任务阶段: {stage}")
    if stage in ("run", "write"):
        if progress is None or not (30 <= progress <= 80):
            raise common.FwlabError("FW_CONTRACT_INVALID", "执行阶段进度必须位于 30–80")
        previous_path = Path(directory) / "task.json"
        try:
            previous = common.read_json(previous_path)
        except common.FwlabError:
            previous = {}
        previous_progress = previous.get("progress") if isinstance(previous, dict) else None
        if isinstance(previous_progress, int) and progress < previous_progress:
            raise common.FwlabError("FW_CONTRACT_INVALID", "任务阶段进度不得回退")
    elif progress != expected:
        raise common.FwlabError(
            "FW_CONTRACT_INVALID", f"阶段 {stage} 的真实权重必须为 {expected}"
        )
    if progress is not None and not (0 <= int(progress) <= 100):
        raise common.FwlabError("FW_CONTRACT_INVALID", "progress 必须为 null 或 0–100")
    return update_task(
        directory,
        state=state,
        stage=stage,
        progress=progress,
        progress_note=note,
        **extra,
    )


def finish_task(
    fwlab_root: str | Path,
    directory: str | Path,
    report_doc: Mapping[str, Any],
    *,
    exit_code: int,
    state: str | None = None,
) -> dict[str, Any]:
    """报告落盘后更新 task 终态；report_path 相对 fwlab 根。"""
    root = Path(fwlab_root).resolve(strict=True)
    path = Path(directory).resolve(strict=True)
    report_path = common.resolve_inside(path, "report.json")
    relative = report_path.relative_to(root).as_posix()
    verdict = report_doc.get("verdict")
    if state is None:
        state = {
            "pass": "succeeded",
            "fail": "failed",
            "blocked": "failed",
            "cancelled": "cancelled",
        }.get(str(verdict), "failed")
        if (report_doc.get("error") or {}).get("code") == "FW_TIMEOUT":
            state = "timed_out"
    if state not in TERMINAL_STATES:
        raise common.FwlabError("FW_CONTRACT_INVALID", f"非法终态: {state}")
    current = common.read_json(path / "task.json")
    detach = current.get("detach") if isinstance(current, dict) else None
    if isinstance(detach, dict) and isinstance(detach.get("argv"), list):
        argv = list(detach["argv"])
        for index, item in enumerate(argv):
            if index > 0 and argv[index - 1] == "--token":
                argv[index] = "<consumed>"
        detach = dict(detach)
        detach["argv"] = argv
    previous_pid = int(current.get("pid") or 0)
    previous_runner = int(current.get("runner_pid") or 0)
    return update_task(
        path,
        state=state,
        stage="finished",
        progress=100,
        progress_note=f"任务结束: {state}/{verdict}",
        finished_at=common.utc_now_iso(),
        exit_code=exit_code,
        error=report_doc.get("error"),
        report_path=relative,
        pid=0,
        runner_pid=0,
        last_pid=previous_pid or int(os.getpid()),
        last_runner_pid=previous_runner,
        worker_token=None,
        approval_ticket=None,
        detach=detach,
    )


def is_terminal(doc: Mapping[str, Any]) -> bool:
    return doc.get("state") in TERMINAL_STATES


def pid_alive(pid: int) -> bool:
    """检测进程是否存在；Windows 不使用 ``os.kill(pid, 0)``（可能终止进程）。"""
    if not isinstance(pid, int) or pid <= 0:
        return False
    if os.name == "nt":
        import ctypes
        from ctypes import wintypes

        PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
        STILL_ACTIVE = 259
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not handle:
            # 拒绝访问通常意味着进程仍存在，不能误回收。
            return ctypes.get_last_error() == 5  # ERROR_ACCESS_DENIED
        try:
            code = wintypes.DWORD()
            if not kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                return True
            return code.value == STILL_ACTIVE
        finally:
            kernel32.CloseHandle(handle)
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False
    return True


def lock_path(fwlab_root: str | Path) -> Path:
    return Path(fwlab_root) / "global.lock.json"


def _read_lock(path: Path) -> dict[str, Any] | None:
    try:
        doc = common.read_json(path)
    except common.FwlabError:
        return None
    return doc if isinstance(doc, dict) else None


def _lock_owner_alive(fwlab_root: Path, lock: Mapping[str, Any]) -> bool:
    try:
        pid = int(lock.get("pid") or 0)
    except (TypeError, ValueError):
        return True  # 损坏/未知锁宁可等待，也不并发访问硬件。
    if pid > 0 and pid_alive(pid):
        return True
    # 分离启动器可能已经退出，但 worker 的受管 runner 仍在访问硬件。
    # 锁自身与 task.json 两处都检查，兼容尚未回写 lock.runner_pid 的窗口。
    for raw_pid in (lock.get("runner_pid"), lock.get("worker_pid")):
        try:
            runner_pid = int(raw_pid or 0)
        except (TypeError, ValueError):
            return True
        if runner_pid > 0 and pid_alive(runner_pid):
            return True
    task_id = lock.get("task_id")
    if isinstance(task_id, str):
        try:
            doc, _directory = get_task(fwlab_root, task_id)
        except common.FwlabError:
            doc = None
        if isinstance(doc, dict):
            for key in ("runner_pid", "pid"):
                try:
                    recorded = int(doc.get(key) or 0)
                except (TypeError, ValueError):
                    return True
                if recorded > 0 and pid_alive(recorded):
                    return True
    try:
        launcher = int(lock.get("launcher_pid") or 0)
    except (TypeError, ValueError):
        launcher = 0
    if launcher > 0 and pid_alive(launcher):
        return True
    if pid <= 0 and launcher <= 0 and not lock.get("task_id"):
        # 缺少任何可核验所有者的新锁宁可短暂等待，也不并发访问硬件。
        return True
    return False


def acquire_lock(
    fwlab_root: str | Path,
    task_id: str,
    *,
    pid: int | None = None,
) -> tuple[dict[str, Any] | None, dict[str, Any] | None]:
    """获取全局锁，返回 ``(lock, stale_reclaimed)``。

    使用 O_CREAT|O_EXCL 原子创建。发现死进程锁后，以 task_id 校验并 rename
    到唯一回收文件，再重试，避免直接删除误抢新锁。
    """
    root = Path(fwlab_root)
    common.ensure_dir(root)
    path = lock_path(root)
    stale_reclaimed: dict[str, Any] | None = None
    for _attempt in range(8):
        now = common.utc_now_iso()
        payload = {
            "schema": "yuheng/fwlab-lock@1",
            "pid": int(pid if pid is not None else os.getpid()),
            "launcher_pid": os.getpid(),
            "task_id": task_id,
            "created_at": now,
            "updated_at": now,
        }
        try:
            fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                handle.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
                handle.flush()
                os.fsync(handle.fileno())
            return payload, stale_reclaimed
        except FileExistsError:
            pass

        current = _read_lock(path)
        if current is None:
            # 正在原子写或刚被释放；短暂重试，不立即删除。
            time.sleep(0.03)
            continue
        if current.get("task_id") == task_id:
            # 启动器与 worker 交接：只允许同一任务更新自己的 pid。
            current.update({
                "pid": int(pid if pid is not None else os.getpid()),
                "worker_pid": os.getpid(),
                "updated_at": common.utc_now_iso(),
            })
            common.write_json_atomic(path, current)
            return current, stale_reclaimed
        if _lock_owner_alive(root, current):
            raise common.FwlabError(
                "FW_LOCKED",
                "另一个 fwlab 任务持有全局锁；不同 target 也必须串行访问硬件",
                details={
                    "lock": current,
                    "active_task_id": current.get("task_id"),
                    "requested_task_id": task_id,
                },
            )

        old_task_id = str(current.get("task_id") or "unknown")
        reclaimed = dict(current)
        reclaimed["reclaimed_at"] = common.utc_now_iso()
        reclaimed["reclaimed_by"] = task_id
        quarantine = root / f"global.stale-{old_task_id}-{secrets.token_hex(3)}.json"
        try:
            os.rename(path, quarantine)
        except FileNotFoundError:
            continue
        except OSError as exc:
            raise common.FwlabError("FW_LOCKED", f"回收僵死锁失败: {exc}") from exc
        stale_reclaimed = reclaimed
        try:
            old_doc, old_dir = get_task(root, old_task_id)
            if is_terminal(old_doc):
                update_task(
                    old_dir,
                    stale_lock_reclaimed=True,
                    stale_lock={**reclaimed, "old_state": old_doc.get("state")},
                )
            else:
                update_task(
                    old_dir,
                    stale_lock_reclaimed=True,
                    stale_lock={**reclaimed, "old_state": old_doc.get("state")},
                    error={
                        "code": "FW_STALE_LOCK_RECLAIMED",
                        "message": "任务进程已消失，全局锁被后续任务回收；原任务未正常写终态",
                    },
                )
        except common.FwlabError:
            pass
        # 下一轮以 O_EXCL 创建新锁。
    raise common.FwlabError("FW_LOCKED", "锁状态频繁变化，请稍后重试")


def transfer_lock_pid(fwlab_root: str | Path, task_id: str, pid: int) -> None:
    path = lock_path(fwlab_root)
    current = _read_lock(path)
    if current is None:
        # 极快的 worker 可能已经执行并释放锁；只有终态任务可接受这一竞争。
        try:
            doc, _directory = get_task(fwlab_root, task_id)
        except common.FwlabError:
            doc = None
        if doc is not None and is_terminal(doc):
            return
        raise common.FwlabError("FW_LOCKED", "任务锁在交接前消失")
    if current.get("task_id") != task_id:
        raise common.FwlabError("FW_LOCKED", "任务锁已不属于本次启动")
    current["pid"] = int(pid)
    current["updated_at"] = common.utc_now_iso()
    common.write_json_atomic(path, current)


def release_lock(fwlab_root: str | Path, task_id: str) -> None:
    path = lock_path(fwlab_root)
    current = _read_lock(path)
    if current and current.get("task_id") == task_id:
        try:
            path.unlink()
        except FileNotFoundError:
            pass
        except OSError:
            # 残留锁会在 pid 消失后由下一任务回收；不能误删新任务的锁。
            pass


def assert_no_active_target(
    fwlab_root: str | Path, target_id: str, *, exclude_task_id: str | None = None
) -> None:
    root = Path(fwlab_root) / "tasks"
    if not root.is_dir():
        return
    for directory in root.iterdir():
        if not directory.is_dir() or directory.name == exclude_task_id:
            continue
        try:
            doc = common.read_json(directory / "task.json")
        except common.FwlabError:
            continue
        if doc.get("target_id") != target_id or doc.get("state") not in ACTIVE_STATES:
            continue
        pid = int(doc.get("pid") or 0)
        if pid > 0 and pid_alive(pid):
            raise common.FwlabError(
                "FW_LOCKED",
                f"target {target_id} 已有活动任务 {doc.get('id')}",
                details={"active_task_id": doc.get("id")},
            )


def latest_task(
    fwlab_root: str | Path,
    *,
    task_id: str | None = None,
    target_id: str | None = None,
) -> tuple[dict[str, Any], Path]:
    if task_id:
        return get_task(fwlab_root, task_id)
    tasks_root = Path(fwlab_root) / "tasks"
    candidates: list[tuple[str, dict[str, Any], Path]] = []
    if tasks_root.is_dir():
        for directory in tasks_root.iterdir():
            if not directory.is_dir():
                continue
            try:
                doc = common.read_json(directory / "task.json")
            except common.FwlabError:
                continue
            if not isinstance(doc, dict):
                continue
            if target_id and doc.get("target_id") != target_id:
                continue
            candidates.append((str(doc.get("created_at") or ""), doc, directory))
    if not candidates:
        raise common.FwlabError(
            "FW_INPUT_MISSING",
            "没有找到任务；请传 --task-id/--target，或先运行 fwlab run",
        )
    candidates.sort(key=lambda row: (row[0], str(row[1].get("id"))))
    # 同 target 有活动任务时优先返回它，即使时钟/秒级时间相同。
    active = [row for row in candidates if row[1].get("state") in ACTIVE_STATES]
    chosen = active[-1] if active else candidates[-1]
    return chosen[1], chosen[2]


def request_cancel(fwlab_root: str | Path, task_id: str) -> dict[str, Any]:
    doc, directory = get_task(fwlab_root, task_id)
    if is_terminal(doc):
        return doc
    return update_task(
        directory,
        cancel_requested=True,
        progress_note="已请求取消；runner 将在 200ms 内检查，5 秒未退出才终止进程树",
    )


def read_log(
    fwlab_root: str | Path,
    task_id: str,
    *,
    offset: int = 0,
    limit: int = DEFAULT_LOG_LIMIT,
    name: str = "worker.log",
) -> dict[str, Any]:
    """按字节偏移增量读日志，并保证返回的 next_offset 不切断 UTF-8 字符。"""
    if offset < 0:
        raise common.FwlabError("FW_INPUT_INVALID", "offset 必须 >= 0")
    if limit < 1 or limit > MAX_LOG_LIMIT:
        raise common.FwlabError(
            "FW_INPUT_INVALID", f"limit 必须在 1..{MAX_LOG_LIMIT} 之间"
        )
    task_doc, directory = get_task(fwlab_root, task_id)
    # 日志名只允许固定枚举，杜绝通过 name 读任意文件。
    allowed = {
        "worker.log": directory / "logs" / "worker.log",
        "visual.log": directory / "logs" / "visual.log",
        "runner.stdout.log": directory / "logs" / "runner.stdout.log",
        "runner.stderr.log": directory / "logs" / "runner.stderr.log",
        "uart.log": directory / "logs" / "uart.log",
    }
    if name not in allowed:
        raise common.FwlabError("FW_INPUT_INVALID", f"不支持的日志文件: {name}")
    path = allowed[name]
    try:
        size = path.stat().st_size if path.is_file() else 0
        start = min(offset, size)
        with open(path, "rb") as handle:
            handle.seek(start)
            # limit 是软上限：最多多读 3 字节，确保 limit=1 时也能跨过
            # 一个完整 UTF-8 字符，不会永远返回 next_offset=0。
            chunk = handle.read(min(size - start, limit + 3))
            end = start + len(chunk)
            partial_tail = False
            tail_at_eof = False
            try:
                chunk.decode("utf-8")
            except UnicodeDecodeError as exc:
                partial_tail = exc.end == len(chunk) and "unexpected end of data" in exc.reason
                tail_at_eof = partial_tail and start + len(chunk) >= size
                if partial_tail:
                    chunk = chunk[:exc.start]
                    end = start + len(chunk)
            if partial_tail and tail_at_eof and not is_terminal(task_doc):
                # 活跃任务可能正在分片写多字节字符；等待后续字节，不把
                # replacement 当作已消费内容推进 offset。终态则保留坏字节的
                # replacement 文本并推进到 EOF，避免永久卡住。
                chunk = b""
                end = start
                partial_tail = True
            elif partial_tail and tail_at_eof and is_terminal(task_doc):
                # 保留完整原始 chunk，让 errors=replace 显示坏尾并推进 size。
                handle.seek(start)
                chunk = handle.read(size - start)
                end = size
                partial_tail = False
        text = chunk.decode("utf-8", errors="replace")
        eof = (end >= size and not partial_tail) or (end >= size and is_terminal(task_doc))
        files = []
        for log_name, log_path in allowed.items():
            if log_path.is_file():
                files.append({
                    "name": log_name,
                    "size_bytes": log_path.stat().st_size,
                })
        return {
            "task_id": task_id,
            "name": name,
            "offset": start,
            "next_offset": end,
            "eof": eof,
            "size_bytes": size,
            "text": text,
            "files": files,
        }
    except OSError as exc:
        raise common.FwlabError("FW_REPORT_INVALID", f"读取任务日志失败: {exc}") from exc


def wait_terminal(
    fwlab_root: str | Path,
    task_id: str,
    *,
    poll_interval: float = 0.1,
    timeout_s: float | None = None,
) -> dict[str, Any]:
    started = time.monotonic()
    while True:
        doc, _directory = get_task(fwlab_root, task_id)
        if is_terminal(doc):
            # 报告和 task.json 已落盘，但分离 worker 可能还要几毫秒才退出，
            # 其 stdout 仍以追加方式打开 worker.log。Windows 调用方常在收到
            # 终态后立即复制/清理目录，因此等待已记录的 last_pid 关闭句柄。
            if os.name == "nt":
                worker_pid = int(doc.get("last_pid") or 0)
                deadline = time.monotonic() + 5.0
                while worker_pid > 0 and pid_alive(worker_pid) and time.monotonic() < deadline:
                    time.sleep(0.02)
                try:
                    doc, _directory = get_task(fwlab_root, task_id)
                except common.FwlabError:
                    pass
            return doc
        if timeout_s is not None and time.monotonic() - started > timeout_s:
            raise common.FwlabError("FW_TIMEOUT", f"等待任务终态超时: {task_id}")
        time.sleep(poll_interval)


def worker_token_valid(doc: Mapping[str, Any], supplied: str | None) -> bool:
    expected = doc.get("worker_token")
    return (
        isinstance(expected, str)
        and bool(expected)
        and isinstance(supplied, str)
        and secrets.compare_digest(expected, supplied)
    )
