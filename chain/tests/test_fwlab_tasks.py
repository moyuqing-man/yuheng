# -*- coding: utf-8 -*-
"""P3：任务状态机、全局锁、日志偏移、假 runner 取消/超时与分离 worker。"""
from __future__ import annotations

import hashlib
import hmac
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from chain.fwlab import cli, common, images, profiles, report, tasks  # noqa: E402
from chain.fwlab.runners import base as runner_base  # noqa: E402
from chain.tests.test_fwlab_common import target_doc  # noqa: E402


FAKE_SCRIPT = r'''
import sys, time
mode = sys.argv[1]
if mode == "success":
    print("fake line 1", flush=True)
    print("fake line 2", flush=True)
    print("fake line 3", flush=True)
    raise SystemExit(0)
if mode == "fail":
    print("fake failure line", flush=True)
    raise SystemExit(1)
# wait / timeout：不接触硬件，只等待被监视者终止。
print("fake waiting for cancel/timeout", flush=True)
time.sleep(60)
'''


class TaskSupervisorTest(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.root = Path(self.td.name)
        self.targets = self.root / "targets"
        self.targets.mkdir()
        self.target = target_doc()
        self.target["pcb"].update({
            "netlist": None, "required_nets": [], "board_scope": "test",
            "pinmap": None, "board_pins_header": None,
            "required_refs": [], "connectors": {},
        })
        (self.targets / "test-fc405.json").write_text(
            json.dumps(self.target), encoding="utf-8"
        )
        self.old_targets = os.environ.get("YUHENG_FWLAB_TARGETS")
        os.environ["YUHENG_FWLAB_TARGETS"] = str(self.targets)

        self.fw = self.root / "work/atlas4/firmware"
        (self.fw / "src").mkdir(parents=True)
        (self.fw / "include").mkdir()
        (self.fw / "src/main.c").write_text("int main(void){return 0;}\n", encoding="utf-8")
        (self.fw / "include/board.h").write_text("#pragma once\n", encoding="utf-8")
        (self.fw / "main.c").write_text("entry\n", encoding="utf-8")
        (self.fw / "build.ps1").write_text("build\n", encoding="utf-8")
        (self.fw / "build").mkdir()
        (self.fw / "build/app.elf").write_bytes(b"synthetic-elf")
        self.manifest = images.build_manifest(self.target, self.fw, {"tool": "synthetic"})
        self.manifest_path = self.root / self.target["images"]["manifest"]
        self.fwlab_root = self.fw / "fwlab"
        self.script = self.root / "fake_runner.py"
        self.script.write_text(FAKE_SCRIPT, encoding="utf-8")

    def tearDown(self):
        if self.old_targets is None:
            os.environ.pop("YUHENG_FWLAB_TARGETS", None)
        else:
            os.environ["YUHENG_FWLAB_TARGETS"] = self.old_targets
        self.td.cleanup()

    def args(self, mode="visual", timeout=20, wait=True):
        return type("Args", (), {
            "target": "test-fc405", "mode": mode, "wait": wait,
            "scenario": None, "work": "work/atlas4", "firmware": None,
            "netlist": None, "port": None, "probe": None,
            "physical_confirm": False, "erase_all": False,
            "project_root": str(self.root), "timeout": timeout,
        })()

    def allocate(self, name="fw-fake"):
        return tasks.allocate_task(
            self.fwlab_root, self.target["id"], "visual", task_id=name,
            params={"work": "work/atlas4"}, timeout_s=20,
        )

    def fake_factory(self, behavior):
        def run(*, args, directory, watcher, task_id, **_kwargs):
            tasks.set_stage(
                directory, state="preparing", stage="image", progress=15,
                note="fake image check",
            )
            tasks.set_stage(
                directory, state="running", stage="starting", progress=30,
                note="fake start",
            )
            result = runner_base.run_managed_process(
                [sys.executable, str(self.script), behavior], directory, watcher
            )
            tasks.set_stage(
                directory, state="verifying", stage="verify", progress=90,
                note="fake verify",
            )
            if result.exit_code != 0:
                raise common.FwlabError(
                    "FW_EXEC_FAILED", f"fake runner exit={result.exit_code}",
                    exit_code=5,
                )
            manifest = self.manifest
            doc = report.build_report(
                self.target, task_id=task_id, mode="visual", verdict="pass",
                executed=False, manifest=manifest,
                manifest_sha256=common.sha256_file(self.manifest_path),
                image_set_sha256=images.image_set_sha256(manifest),
                tool={"name": "visual", "version": "fake", "path_kind": "configured",
                      "command_argv": [sys.executable, str(self.script), behavior],
                      "timeout_s": 20},
                checks=[],
                logs=[
                    {"name": "runner.stdout", "path": "logs/runner.stdout.log",
                     "sha256": common.sha256_file(result.stdout_path),
                     "size_bytes": result.stdout_path.stat().st_size},
                    {"name": "runner.stderr", "path": "logs/runner.stderr.log",
                     "sha256": common.sha256_file(result.stderr_path),
                     "size_bytes": result.stderr_path.stat().st_size},
                ],
                evidence_level=report.EVIDENCE_VISUAL_ONLY,
                extra={"g7_eligible": False},
            )
            tasks.set_stage(
                directory, state="collecting", stage="collect", progress=100,
                note="fake collect",
            )
            return doc
        return run

    def execute(self, behavior, name, timeout=20):
        _task_id, directory, _doc = self.allocate(name)
        return cli._execute_allocated(
            self.args(timeout=timeout), project_root=self.root,
            target=self.target, work_root=self.root / "work/atlas4",
            firmware_root=self.fw, fwlab_root=self.fwlab_root,
            task_id=name, directory=directory, stale_lock=None,
            runner_factory=self.fake_factory(behavior),
        )

    def test_success_and_failure_write_terminal_reports_and_real_logs(self):
        success = self.execute("success", "fw-fake-success")
        self.assertEqual(success["state"], "succeeded")
        self.assertEqual(success["verdict"], "pass")
        stdout_log = self.fwlab_root / "tasks/fw-fake-success/logs/runner.stdout.log"
        self.assertEqual(len(stdout_log.read_text(encoding="utf-8").splitlines()), 3)
        self.assertTrue((self.fwlab_root / "tasks/fw-fake-success/report.json").is_file())

        failure = self.execute("fail", "fw-fake-fail")
        self.assertEqual(failure["state"], "failed")
        self.assertEqual(failure["verdict"], "fail")
        self.assertEqual(failure["report"]["error"]["code"], "FW_EXEC_FAILED")
        self.assertTrue((self.fwlab_root / "tasks/fw-fake-fail/report.json").is_file())

    def test_timeout_kills_only_managed_tree_and_marks_timed_out(self):
        started = time.monotonic()
        result = self.execute("wait", "fw-fake-timeout", timeout=1)
        self.assertLess(time.monotonic() - started, 12)
        self.assertEqual(result["state"], "timed_out")
        self.assertEqual(result["report"]["verdict"], "fail")
        self.assertEqual(result["report"]["error"]["code"], "FW_TIMEOUT")
        task = common.read_json(self.fwlab_root / "tasks/fw-fake-timeout/task.json")
        self.assertEqual(task["state"], "timed_out")
        self.assertIsNotNone(task["finished_at"])
        self.assertTrue(task["report_path"])

    def test_cancel_request_is_observed_and_process_tree_killed_after_grace(self):
        _task_id, directory, _doc = self.allocate("fw-fake-cancel")
        result_box = {}

        def run():
            result_box["value"] = cli._execute_allocated(
                self.args(timeout=30), project_root=self.root,
                target=self.target, work_root=self.root / "work/atlas4",
                firmware_root=self.fw, fwlab_root=self.fwlab_root,
                task_id="fw-fake-cancel", directory=directory, stale_lock=None,
                runner_factory=self.fake_factory("wait"),
            )

        thread = threading.Thread(target=run, daemon=True)
        thread.start()
        try:
            deadline = time.monotonic() + 10
            pid = 0
            while time.monotonic() < deadline:
                doc = common.read_json(directory / "task.json")
                pid = int(doc.get("runner_pid") or 0)
                if pid:
                    break
                time.sleep(0.05)
            self.assertGreater(pid, 0)
            cancel = tasks.request_cancel(self.fwlab_root, "fw-fake-cancel")
            self.assertTrue(cancel["cancel_requested"])
        finally:
            if pid:
                try:
                    tasks.request_cancel(self.fwlab_root, "fw-fake-cancel")
                except Exception:
                    pass
            thread.join(timeout=15)
        self.assertFalse(thread.is_alive())
        # Popen 的文件句柄在 Windows 上可能比监视线程多存活一个调度周期。
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            try:
                with open(directory / "logs/runner.stderr.log", "ab"):
                    pass
                break
            except PermissionError:
                time.sleep(0.05)
        result = result_box["value"]
        self.assertEqual(result["state"], "cancelled")
        self.assertEqual(result["verdict"], "cancelled")
        self.assertEqual(result["report"]["error"]["code"], "FW_CANCELLED")
        self.assertFalse(tasks.pid_alive(pid))

    def test_global_lock_conflict_and_stale_pid_reclaim_are_recorded(self):
        first, stale = tasks.acquire_lock(self.fwlab_root, "fw-lock-one", pid=os.getpid())
        self.assertIsNone(stale)
        with self.assertRaises(common.FwlabError) as ctx:
            tasks.acquire_lock(self.fwlab_root, "fw-lock-two", pid=os.getpid())
        self.assertEqual(ctx.exception.code, "FW_LOCKED")
        self.assertEqual(ctx.exception.exit_code, 6)
        tasks.release_lock(self.fwlab_root, "fw-lock-one")

        dead = subprocess.Popen([sys.executable, "-c", "pass"])
        dead.wait(timeout=10)
        _tid, old_dir, _old = self.allocate("fw-lock-old")
        common.write_json_atomic(tasks.lock_path(self.fwlab_root), {
            "schema": "yuheng/fwlab-lock@1", "pid": dead.pid,
            "task_id": "fw-lock-old", "created_at": common.utc_now_iso(),
        })
        new_lock, reclaimed = tasks.acquire_lock(
            self.fwlab_root, "fw-lock-new", pid=os.getpid()
        )
        self.assertEqual(new_lock["task_id"], "fw-lock-new")
        self.assertTrue(reclaimed)
        old = common.read_json(old_dir / "task.json")
        self.assertTrue(old["stale_lock_reclaimed"])
        self.assertEqual(old["stale_lock"]["pid"], dead.pid)
        tasks.release_lock(self.fwlab_root, "fw-lock-new")

    def test_log_offset_never_splits_utf8_and_limit_is_bounded(self):
        tid, directory, _doc = self.allocate("fw-log")
        log = directory / "logs/worker.log"
        raw = "中文😀第一行\n第二行".encode("utf-8")
        log.write_bytes(raw)
        first = tasks.read_log(self.fwlab_root, tid, offset=0, limit=5)
        self.assertLessEqual(first["next_offset"], 5 + 3)
        self.assertEqual(first["next_offset"], len(first["text"].encode("utf-8")))
        second = tasks.read_log(
            self.fwlab_root, tid, offset=first["next_offset"], limit=262144
        )
        self.assertEqual(first["text"] + second["text"], raw.decode("utf-8"))
        self.assertTrue(second["eof"])
        with self.assertRaises(common.FwlabError) as ctx:
            tasks.read_log(self.fwlab_root, tid, limit=262145)
        self.assertEqual(ctx.exception.code, "FW_INPUT_INVALID")

    def test_flash_without_signed_ticket_is_blocked_even_with_physical_confirm(self):
        args = self.args(mode="flash")
        args.physical_confirm = True
        task_id, directory, _doc = self.allocate("fw-flash-no-ticket")
        result = cli._execute_allocated(
            args, project_root=self.root, target=self.target,
            work_root=self.root / "work/atlas4", firmware_root=self.fw,
            fwlab_root=self.fwlab_root, task_id=task_id, directory=directory,
            stale_lock=None,
        )
        self.assertEqual(result["state"], "failed")
        self.assertEqual(result["report"]["error"]["code"], "FW_APPROVAL_REQUIRED")
        self.assertFalse(result["report"]["scope"]["physical_flash"])
        self.assertFalse(result["report"]["executed"])

    def test_live_runner_pid_prevents_stale_lock_reclaim(self):
        holder = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
        try:
            dead = subprocess.Popen([sys.executable, "-c", "pass"])
            dead.wait(timeout=10)
            _tid, old_dir, _old = self.allocate("fw-lock-live")
            tasks.update_task(old_dir, pid=dead.pid, runner_pid=holder.pid)
            common.write_json_atomic(tasks.lock_path(self.fwlab_root), {
                "schema": "yuheng/fwlab-lock@1", "pid": dead.pid,
                "task_id": "fw-lock-live", "created_at": common.utc_now_iso(),
            })
            with self.assertRaises(common.FwlabError) as ctx:
                tasks.acquire_lock(self.fwlab_root, "fw-lock-new", pid=os.getpid())
            self.assertEqual(ctx.exception.code, "FW_LOCKED")
            self.assertTrue(tasks.lock_path(self.fwlab_root).is_file())
        finally:
            holder.kill()
            holder.wait(timeout=10)
            tasks.release_lock(self.fwlab_root, "fw-lock-live")

    def test_log_limit_one_advances_one_character_and_waits_for_partial_utf8(self):
        tid, directory, _doc = self.allocate("fw-log-utf8")
        log = directory / "logs/worker.log"
        raw = "中".encode("utf-8")
        log.write_bytes(raw[:2])
        partial = tasks.read_log(self.fwlab_root, tid, offset=0, limit=1)
        self.assertEqual(partial["next_offset"], 0)
        self.assertFalse(partial["eof"])
        self.assertEqual(partial["text"], "")
        log.write_bytes(raw)
        first = tasks.read_log(self.fwlab_root, tid, offset=0, limit=1)
        self.assertEqual(first["text"], "中")
        self.assertEqual(first["next_offset"], 3)
        self.assertLessEqual(first["next_offset"], 4)
        self.assertTrue(first["eof"])

    def test_terminal_incomplete_utf8_advances_with_replacement(self):
        tid, directory, _doc = self.allocate("fw-log-terminal-bad")
        log = directory / "logs/worker.log"
        log.write_bytes(b"ok-" + "中".encode("utf-8")[:2])
        tasks.update_task(directory, state="failed", stage="finished", finished_at=common.utc_now_iso())
        first = tasks.read_log(self.fwlab_root, tid, offset=0, limit=1)
        self.assertEqual(first["next_offset"], 3)
        result = tasks.read_log(
            self.fwlab_root, tid, offset=first["next_offset"], limit=1
        )
        self.assertEqual(result["next_offset"], log.stat().st_size)
        self.assertTrue(result["eof"])
        self.assertIn("\ufffd", result["text"])

    def _write_flash_ticket(self, ticket_id="fwflash-test", **overrides):
        secret = b"x" * 48
        key_path = self.root / ".yuheng/fwlab-approval.key"
        key_path.parent.mkdir(parents=True, exist_ok=True)
        key_path.write_bytes(secret)
        params = {
            "target": "test-fc405", "mode": "flash", "work": "work/atlas4",
            "firmware": None, "netlist": None, "port": "COM9",
            "probe": "stlink", "erase_all": False, "physical_confirm": True,
        }
        params.update(overrides.pop("params", {}))
        ticket = {
            "schema": "yuheng/fwlab-flash-approval@1",
            "ticket_id": ticket_id,
            "approval_id": "ap-test", "digest": "d" * 64,
            "expires_at": time.time() + 300,
            "tool": "fwlab.run", "target_id": "test-fc405", "mode": "flash",
            "params": params, "consumed_at": None,
        }
        ticket.update(overrides)
        canonical = cli._canonical_flash_ticket_bytes(ticket_id, ticket)
        ticket["signature"] = hmac.new(secret, canonical, hashlib.sha256).hexdigest()
        path = self.fwlab_root / "approvals" / f"{ticket_id}.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        common.write_json_atomic(path, ticket)
        return path, ticket

    def _flash_args(self):
        args = self.args(mode="flash")
        args.physical_confirm = True
        args.port = "COM9"
        args.probe = "stlink"
        args.approval_ticket = "fwflash-test"
        return args

    def test_flash_ticket_copy_to_new_id_is_rejected(self):
        self._write_flash_ticket()
        copied = self.fwlab_root / "approvals/fwflash-copy.json"
        shutil.copyfile(self.fwlab_root / "approvals/fwflash-test.json", copied)
        args = self._flash_args()
        args.approval_ticket = "fwflash-copy"
        with self.assertRaises(common.FwlabError) as ctx:
            cli._consume_flash_approval(
                args, self.root, self.target, self.fwlab_root, "fw-copy"
            )
        self.assertEqual(ctx.exception.code, "FW_APPROVAL_INVALID")
        self.assertFalse(copied.with_suffix(".claim").exists())

    def test_flash_ticket_any_bound_field_tamper_is_rejected(self):
        for field, value in [("port", "COM1"), ("erase_all", True), ("target_id", "other")]:
            with self.subTest(field=field):
                path, ticket = self._write_flash_ticket()
                if field == "target_id":
                    ticket[field] = value
                else:
                    ticket["params"][field] = value
                path.write_text(json.dumps(ticket), encoding="utf-8")
                with self.assertRaises(common.FwlabError) as ctx:
                    cli._consume_flash_approval(
                        self._flash_args(), self.root, self.target,
                        self.fwlab_root, f"fw-tamper-{field}",
                    )
                self.assertEqual(ctx.exception.code, "FW_APPROVAL_INVALID")

    def test_flash_ticket_must_bind_current_image_set(self):
        image_set = images.image_set_sha256(self.manifest)
        self._write_flash_ticket(params={"_fwlab_image_set": "a" * 64})
        args = self._flash_args()
        with self.assertRaises(common.FwlabError) as ctx:
            cli._consume_flash_approval(
                args, self.root, self.target, self.fwlab_root, "fw-image-mismatch"
            )
        self.assertEqual(ctx.exception.code, "FW_APPROVAL_MISMATCH")
        self.assertFalse(self.fwlab_root.joinpath("approvals/fwflash-test.claim").exists())

        # 正确的当前 image_set 才能消费；缺字段同样拒绝。
        path, ticket = self._write_flash_ticket(params={"_fwlab_image_set": image_set})
        args = self._flash_args()
        cli._consume_flash_approval(
            args, self.root, self.target, self.fwlab_root, "fw-image-ok"
        )
        self.assertIsNotNone(common.read_json(path)["consumed_at"])

    def test_flash_ticket_without_image_binding_is_rejected(self):
        self._write_flash_ticket()
        with self.assertRaises(common.FwlabError) as ctx:
            cli._consume_flash_approval(
                self._flash_args(), self.root, self.target,
                self.fwlab_root, "fw-image-missing",
            )
        self.assertEqual(ctx.exception.code, "FW_APPROVAL_MISMATCH")

    def test_flash_ticket_accepts_equivalent_absolute_work_path(self):
        absolute_work = (self.root / "work/atlas4").as_posix()
        self._write_flash_ticket(params={
            "work": absolute_work,
            "_fwlab_image_set": images.image_set_sha256(self.manifest),
        })
        args = self._flash_args()
        cli._consume_flash_approval(
            args, self.root, self.target, self.fwlab_root, "fw-absolute-work"
        )
        used = common.read_json(self.fwlab_root / "approvals/fwflash-test.json")
        self.assertIsNotNone(used["consumed_at"])

    def test_custom_firmware_detached_worker_uses_launch_context(self):
        custom = self.root / "custom-fw"
        shutil.copytree(self.fw, custom)
        # 清掉原 fwlab 任务/清单副本，确保 worker 必须使用显式 custom 路径。
        shutil.rmtree(custom / "fwlab", ignore_errors=True)
        cmd = [
            sys.executable, "-u", "-m", "chain.fwlab", "run",
            "--target", "test-fc405", "--mode", "visual",
            "--firmware", "custom-fw", "--timeout", "20",
            "--project-root", str(self.root), "--json",
        ]
        launched = subprocess.run(
            cmd, cwd=str(ROOT), env=common.subprocess_env(),
            capture_output=True, text=True, encoding="utf-8", errors="replace",
            timeout=20, shell=False,
        )
        self.assertEqual(launched.returncode, 0, launched.stdout + launched.stderr)
        task_id = json.loads(launched.stdout.strip().splitlines()[-1])["data"]["task_id"]
        custom_root = custom / "fwlab"
        final = tasks.wait_terminal(custom_root, task_id, timeout_s=25)
        self.assertIn(final["state"], ("succeeded", "failed"))
        self.assertTrue((custom_root / "tasks" / task_id / "report.json").is_file())

    def test_worker_context_failure_terminates_task_before_lock(self):
        tid, directory, doc = self.allocate("fw-bad-launch")
        launch = {
            "schema": "yuheng/fwlab-launch@1",
            "project_root": str(self.root), "fwlab_root": "../outside",
            "work_root": None, "firmware_root": str(self.fw),
        }
        common.write_json_atomic(directory / "queued-launch.json", launch)
        args = type("Args", (), {
            "project_root": str(self.root), "task": tid, "token": doc["worker_token"],
        })()
        result = cli.command_run_worker(args)
        self.assertEqual(result["state"], "failed")
        self.assertTrue((directory / "report.json").is_file())
        self.assertFalse(tasks.lock_path(self.fwlab_root).exists())

    def test_real_detached_cli_worker_finishes_after_launcher_exits(self):
        cmd = [
            sys.executable, "-u", "-m", "chain.fwlab", "run",
            "--target", "test-fc405", "--mode", "visual",
            "--work", "work/atlas4", "--timeout", "20",
            "--project-root", str(self.root), "--json",
        ]
        launched = subprocess.run(
            cmd, cwd=str(ROOT), env=common.subprocess_env(),
            capture_output=True, text=True, encoding="utf-8", errors="replace",
            timeout=20, shell=False,
        )
        self.assertEqual(launched.returncode, 0, launched.stdout + launched.stderr)
        payload = json.loads(launched.stdout.strip().splitlines()[-1])
        self.assertTrue(payload["ok"])
        task_id = payload["data"]["task_id"]
        self.assertFalse(payload["data"]["wait"])
        final = tasks.wait_terminal(self.fwlab_root, task_id, timeout_s=25)
        self.assertIn(final["state"], ("succeeded", "failed"))
        report_path = self.fwlab_root / "tasks" / task_id / "report.json"
        self.assertTrue(report_path.is_file())
        status = cli.command_status(type("Args", (), {
            "project_root": str(self.root), "work": "work/atlas4",
            "firmware": None, "task_id": task_id, "target": None,
        })())
        self.assertEqual(status["id"], task_id)
        self.assertTrue(status["report_available"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
