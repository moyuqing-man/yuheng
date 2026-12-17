# -*- coding: utf-8 -*-
"""runner 公共取消/超时监视与受管进程执行；不包含任何目标芯片命令。"""

from __future__ import annotations

import os
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Sequence

from .. import common


class TaskCancelled(Exception):
    """任务在执行中被用户取消。"""


class TaskTimeout(Exception):
    """任务超过声明的 timeout_s。"""


def kill_process_tree(pid: int) -> dict[str, Any]:
    """只终止本任务保存的根 pid 及其子进程树；argv 数组且不经 shell。"""
    if pid <= 0:
        return {"attempted": False, "ok": False, "detail": "pid 无效"}
    try:
        if os.name == "nt":
            completed = subprocess.run(
                ["taskkill", "/PID", str(pid), "/T", "/F"],
                shell=False,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=8,
                env=common.subprocess_env(),
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            detail = (completed.stderr or completed.stdout or b"").decode(
                "utf-8", errors="replace"
            ).strip()
            return {
                "attempted": True,
                "ok": completed.returncode == 0,
                "returncode": completed.returncode,
                "detail": detail[-800:],
            }
        completed = subprocess.run(
            ["kill", "-TERM", str(pid)],
            shell=False,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=5,
            env=common.subprocess_env(),
        )
        return {
            "attempted": True,
            "ok": completed.returncode == 0,
            "returncode": completed.returncode,
            "detail": completed.stderr.decode("utf-8", errors="replace")[-800:],
        }
    except (OSError, subprocess.SubprocessError) as exc:
        return {"attempted": True, "ok": False, "detail": f"{type(exc).__name__}: {exc}"}


class RunWatcher:
    """每 200ms 读取取消请求；超时立即终止受管进程，取消宽限 5 秒。

    监视线程不修改阶段进度，因此不会产生定时增长的伪百分比。它只保存取消/
    超时事实并终止本任务通过 ``set_process`` 登记的子进程。
    """

    POLL_INTERVAL = 0.2
    CANCEL_GRACE_S = 5.0

    def __init__(self, task_dir: str | Path, timeout_s: int | float | None = None) -> None:
        self.task_dir = Path(task_dir)
        self.timeout_s = float(timeout_s) if timeout_s else None
        self.started_monotonic = time.monotonic()
        self.cancel_event = threading.Event()
        self.timed_out = threading.Event()
        self.cancel_requested_at: float | None = None
        self.kill_info: dict[str, Any] | None = None
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._lock = threading.Lock()
        self._process: subprocess.Popen | None = None
        self._kill_done = False

    def start(self) -> "RunWatcher":
        self._thread = threading.Thread(
            target=self._loop, name="fwlab-cancel-timeout", daemon=True
        )
        self._thread.start()
        return self

    def stop(self) -> None:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=1.0)
            self._thread = None

    def _read_requests(self) -> None:
        try:
            doc = common.read_json(self.task_dir / "task.json")
        except common.FwlabError:
            return
        if doc.get("cancel_requested") is True and not self.cancel_event.is_set():
            self.cancel_event.set()
            self.cancel_requested_at = time.monotonic()

    def _should_kill_after_cancel(self) -> bool:
        if self.cancel_requested_at is None:
            return False
        return time.monotonic() - self.cancel_requested_at >= self.CANCEL_GRACE_S

    def _loop(self) -> None:
        while not self._stop.wait(self.POLL_INTERVAL):
            self._read_requests()
            timed_out = bool(
                self.timeout_s is not None
                and time.monotonic() - self.started_monotonic > self.timeout_s
            )
            if timed_out:
                self.timed_out.set()
            with self._lock:
                proc = self._process
                running = proc is not None and proc.poll() is None
                must_kill = running and (
                    timed_out or self._should_kill_after_cancel()
                )
                if must_kill and not self._kill_done:
                    self._kill_done = True
                    pid = int(proc.pid)
                else:
                    pid = 0
            if pid > 0:
                info = kill_process_tree(pid)
                with self._lock:
                    self.kill_info = info

    def set_process(self, process: subprocess.Popen) -> None:
        with self._lock:
            self._process = process
            self._kill_done = False
        from .. import tasks

        for attempt in range(6):
            try:
                tasks.update_task(self.task_dir, runner_pid=int(process.pid))
                root = self.task_dir.parent.parent
                lock = tasks._read_lock(tasks.lock_path(root))
                if lock and lock.get("task_id") == self.task_dir.name:
                    lock["runner_pid"] = int(process.pid)
                    common.write_json_atomic(tasks.lock_path(root), lock)
                break
            except (common.FwlabError, OSError):
                if attempt == 5:
                    # 进程仍由 watcher 直接管理；pid 落盘失败只影响外部取消
                    # 的 taskkill 兜底，不能中断真实执行。
                    break
                time.sleep(0.05 * (attempt + 1))

    def clear_process(self, process: subprocess.Popen) -> None:
        with self._lock:
            if self._process is process:
                self._process = None

    def check_stage(self) -> None:
        """用于没有外部进程的阶段边界；取消/超时立即停止后续阶段。"""
        self._read_requests()
        if self.timed_out.is_set() or (
            self.timeout_s is not None
            and time.monotonic() - self.started_monotonic > self.timeout_s
        ):
            self.timed_out.set()
            raise TaskTimeout("任务超过声明的 timeout_s")
        if self.cancel_event.is_set():
            raise TaskCancelled("收到取消请求")

    def outcome_error(self) -> common.FwlabError | None:
        if self.timed_out.is_set():
            return common.FwlabError(
                "FW_TIMEOUT",
                f"任务超过 {self.timeout_s or '声明'} 秒，已终止",
                exit_code=5,
                details={"kill": self.kill_info},
            )
        if self.cancel_event.is_set():
            return common.FwlabError(
                "FW_CANCELLED",
                "任务已取消",
                exit_code=6,
                details={"kill": self.kill_info},
            )
        return None


@dataclass
class ProcessResult:
    argv: list[str]
    pid: int
    exit_code: int
    stdout_path: Path
    stderr_path: Path


def run_managed_process(
    argv: Sequence[str],
    task_dir: str | Path,
    watcher: RunWatcher,
    *,
    cwd: str | Path | None = None,
    env: dict[str, str] | None = None,
) -> ProcessResult:
    """启动本任务的外部进程，stdout/stderr 分别落盘并每 200ms 响应取消。"""
    if not argv or not all(isinstance(arg, (str, os.PathLike)) for arg in argv):
        raise common.FwlabError("FW_INPUT_INVALID", "子进程 argv 必须是非空字符串数组")
    directory = Path(task_dir)
    log_dir = common.ensure_dir(directory / "logs")
    stdout_path = log_dir / "runner.stdout.log"
    stderr_path = log_dir / "runner.stderr.log"
    child_env = common.subprocess_env()
    if env:
        child_env.update({str(k): str(v) for k, v in env.items()})
    try:
        with open(stdout_path, "ab") as out, open(stderr_path, "ab") as err:
            process = subprocess.Popen(
                [os.fspath(arg) for arg in argv],
                cwd=os.fspath(cwd) if cwd is not None else None,
                shell=False,
                stdin=subprocess.DEVNULL,
                stdout=out,
                stderr=err,
                env=child_env,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)
                if os.name == "nt" else 0,
            )
            watcher.set_process(process)
            while True:
                code = process.poll()
                if code is not None:
                    break
                time.sleep(0.2)
            process.wait()
            exit_code = int(process.returncode if process.returncode is not None else -1)
    except OSError as exc:
        raise common.FwlabError(
            "FW_EXEC_FAILED", f"外部进程启动失败: {argv[0]}: {exc}"
        ) from exc
    finally:
        watcher.clear_process(locals().get("process"))

    # 将外部输出合并进主执行日志；原始 stdout/stderr 文件继续作为独立证据。
    worker_log = directory / "logs" / "worker.log"
    with open(worker_log, "ab") as merged:
        for source, prefix in ((stdout_path, b""), (stderr_path, b"[stderr] ")):
            with open(source, "rb") as handle:
                while True:
                    chunk = handle.read(65536)
                    if not chunk:
                        break
                    if prefix:
                        merged.write(prefix)
                    merged.write(chunk)
                if prefix and source.stat().st_size:
                    merged.write(b"\n")

    error = watcher.outcome_error()
    if error is not None and error.code == "FW_TIMEOUT":
        raise TaskTimeout(error.message)
    if error is not None and error.code == "FW_CANCELLED":
        raise TaskCancelled(error.message)
    return ProcessResult(
        argv=[os.fspath(arg) for arg in argv],
        pid=int(process.pid),
        exit_code=exit_code,
        stdout_path=stdout_path,
        stderr_path=stderr_path,
    )
