#!/usr/bin/env python3
"""tools.db_maintenance 零依赖 unittest；所有数据库均为临时 fixture。"""

from __future__ import annotations

import contextlib
import io
import json
import os
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest import mock

from tools import db_maintenance as dbm


SCHEMA = """
CREATE TABLE projects(
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 slug TEXT NOT NULL UNIQUE, name TEXT NOT NULL, root TEXT NOT NULL UNIQUE,
 created_at REAL NOT NULL, updated_at REAL NOT NULL
);
CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE sessions(
 id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, name TEXT NOT NULL,
 created_at REAL NOT NULL, updated_at REAL NOT NULL, state TEXT NOT NULL DEFAULT '{}',
 UNIQUE(project_slug, name)
);
CREATE TABLE messages(
 id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER NOT NULL,
 role TEXT NOT NULL, content TEXT NOT NULL DEFAULT '', json TEXT NOT NULL, ts REAL NOT NULL
);
CREATE TABLE tool_runs(
 id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL,
 session_name TEXT NOT NULL DEFAULT '', tool TEXT NOT NULL, ok INTEGER NOT NULL,
 summary TEXT NOT NULL DEFAULT '', ts REAL NOT NULL
);
CREATE TABLE memories(id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, ts REAL NOT NULL, text TEXT NOT NULL);
CREATE TABLE token_usage(
 id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL,
 session_name TEXT NOT NULL DEFAULT '', model TEXT NOT NULL DEFAULT '',
 route TEXT NOT NULL DEFAULT '', prompt INTEGER NOT NULL DEFAULT 0,
 completion INTEGER NOT NULL DEFAULT 0, total INTEGER NOT NULL DEFAULT 0,
 source TEXT NOT NULL DEFAULT 'api', ts REAL NOT NULL
);
CREATE TABLE model_routes(
 id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL, base_url TEXT NOT NULL,
 api_key TEXT NOT NULL DEFAULT '', model TEXT NOT NULL DEFAULT ''
);
"""


class MaintenanceTests(unittest.TestCase):
    def setUp(self):
        self.temp_obj = tempfile.TemporaryDirectory(prefix="yuheng-db-maint-test-")
        self.temp = Path(self.temp_obj.name)
        self.db = self.temp / "fixture.db"
        self.extra_conns = []
        self.conn = sqlite3.connect(self.db)
        try:
            self._populate()
        except Exception:
            self.conn.close()
            raise

    def _populate(self):
        self.conn.executescript(SCHEMA)
        self.roots = {}
        now = 1700000000.0
        for slug in ("workspace", "drone-a", "shell", "real-project"):
            root = self.temp / f"root-{slug}"
            root.mkdir()
            self.roots[slug] = root
            self.conn.execute(
                "INSERT INTO projects(slug,name,root,created_at,updated_at) VALUES(?,?,?,?,?)",
                (slug, slug, str(root), now, now),
            )
        self.conn.execute("INSERT INTO settings(key,value) VALUES('active_project','drone-a')")
        for slug, session_names in {
            "drone-a": ["main", "second"],
            "shell": ["main"],
            "workspace": ["main"],
            "real-project": ["main"],
        }.items():
            for name in session_names:
                cur = self.conn.execute(
                    "INSERT INTO sessions(project_slug,name,created_at,updated_at,state) VALUES(?,?,?,?,?)",
                    (slug, name, now, now, "{}"),
                )
                session_id = cur.lastrowid
                for role in ("user", "assistant"):
                    self.conn.execute(
                        "INSERT INTO messages(session_id,role,content,json,ts) VALUES(?,?,?,?,?)",
                        (session_id, role, "PRIVATE MESSAGE MUST NOT BE PRINTED", "{}", now),
                    )
            for table in ("tool_runs", "token_usage", "memories"):
                if table == "tool_runs":
                    self.conn.execute(
                        "INSERT INTO tool_runs(project_slug,ts,tool,ok) VALUES(?,?,?,?)",
                        (slug, now, "fs.read", 1),
                    )
                elif table == "memories":
                    self.conn.execute(
                        "INSERT INTO memories(project_slug,ts,text) VALUES(?,?,?)",
                        (slug, now, "private memory fixture"),
                    )
                else:
                    self.conn.execute(
                        "INSERT INTO token_usage(project_slug,ts) VALUES(?,?)",
                        (slug, now),
                    )
        self.conn.execute(
            "INSERT INTO model_routes(label,base_url,api_key,model) VALUES(?,?,?,?)",
            ("private", "http://127.0.0.1:1/v1", "sk-test-secret-do-not-print", "m"),
        )
        self.conn.commit()
        self.conn.close()
        self.conn = None

    def tearDown(self):
        # 失败测试可能仍持有直连；先关闭再清理，避免 Windows 文件锁掩盖真实断言。
        conn = getattr(self, "conn", None)
        if conn is not None:
            conn.close()
            self.conn = None
        for extra in getattr(self, "extra_conns", []):
            extra.close()
        self.extra_conns.clear()
        self.temp_obj.cleanup()

    def open_conn(self):
        conn = sqlite3.connect(self.db)
        conn.row_factory = sqlite3.Row
        self.extra_conns.append(conn)
        return conn

    def backup_files(self):
        return list((self.temp / "runs" / "db-backup").glob("*/yuheng.db"))

    def run_main(self, *args, env=None):
        out, err = io.StringIO(), io.StringIO()
        environ = {"YUHENG_DB": str(self.db)}
        if env:
            environ.update(env)
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            with mock.patch.dict(os.environ, environ, clear=False):
                old_cwd = os.getcwd()
                os.chdir(self.temp)
                try:
                    code = dbm.main(list(args))
                finally:
                    os.chdir(old_cwd)
        return code, out.getvalue(), err.getvalue()

    def scalar(self, sql, params=()):
        conn = sqlite3.connect(self.db)
        try:
            return conn.execute(sql, params).fetchone()[0]
        finally:
            conn.close()

    def test_list_json_counts_roots_and_no_message_or_secret_content(self):
        code, out, err = self.run_main("--list", "--json")
        self.assertEqual(code, 0, err)
        data = json.loads(out)
        self.assertEqual(data["active_project"], "drone-a")
        by_slug = {p["slug"]: p for p in data["projects"]}
        self.assertTrue(by_slug["workspace"]["root_exists"])
        self.assertEqual(by_slug["drone-a"]["counts"]["sessions"], 2)
        self.assertEqual(by_slug["drone-a"]["counts"]["messages"], 4)
        self.assertEqual(by_slug["shell"]["counts"]["messages"], 2)
        self.assertEqual(by_slug["real-project"]["counts"]["messages"], 2)
        self.assertNotIn("PRIVATE MESSAGE", out)
        self.assertNotIn("sk-test-secret", out)

        code, out, err = self.run_main("--list", "--project-root", str(self.roots["shell"]))
        self.assertEqual(code, 0, err)
        self.assertIn("[shell]", out)
        self.assertNotIn("[drone-a]", out)

    def test_backup_uses_sqlite_backup_and_passes_integrity(self):
        backup = self.temp / "backup.db"
        code, out, err = self.run_main("--backup", "--out", str(backup))
        self.assertEqual(code, 0, err)
        self.assertTrue(backup.is_file())
        self.assertIn("integrity_check=ok", out)
        conn = sqlite3.connect(backup)
        try:
            self.assertEqual(conn.execute("PRAGMA integrity_check").fetchone()[0], "ok")
            self.assertEqual(conn.execute("SELECT COUNT(*) FROM projects").fetchone()[0], 4)
            self.assertEqual(conn.execute("SELECT COUNT(*) FROM messages").fetchone()[0], 10)
        finally:
            conn.close()

    def test_wal_backup_contains_committed_uncheckpointed_rows(self):
        conn = sqlite3.connect(self.db)
        conn.execute("PRAGMA journal_mode=WAL")
        conn.execute(
            "INSERT INTO projects(slug,name,root,created_at,updated_at) VALUES('wal-probe','wal',?,?,?)",
            (str(self.temp / "wal-root"), 1.0, 1.0),
        )
        conn.commit()
        backup = self.temp / "wal-backup.db"
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            path = dbm.backup_database(self.db, backup)
        self.assertEqual(path, backup)
        check = sqlite3.connect(backup)
        try:
            self.assertEqual(
                check.execute("SELECT COUNT(*) FROM projects WHERE slug='wal-probe'").fetchone()[0],
                1,
            )
        finally:
            check.close()
        conn.close()

    def test_check_reports_user_version_schema_and_wal(self):
        code, out, err = self.run_main("--check")
        self.assertEqual(code, 0, err)
        self.assertIn("integrity_check: ok", out)
        self.assertIn("user_version: 0", out)
        self.assertIn("journal_mode:", out)

    def test_dry_run_does_not_delete(self):
        code, out, err = self.run_main("--cleanup-test-projects")
        self.assertEqual(code, 0, err)
        self.assertIn("DRY-RUN", out)
        self.assertIn("DELETE messages: 4 行", out)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM messages"), 10)
        self.assertEqual(self.scalar("SELECT value FROM settings WHERE key='active_project'"), "drone-a")

    def test_apply_deletes_only_whitelist_preserves_real_and_backs_up(self):
        code, out, err = self.run_main(
            "--cleanup-test-projects", "--apply", "--confirm-other-activity"
        )
        self.assertEqual(code, 0, err)
        self.assertIn("清理事务已提交", out)
        self.assertIn("清理前备份完成", out)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 2)
        self.assertEqual(
            self.scalar("SELECT COUNT(*) FROM projects WHERE slug IN ('workspace','real-project')"), 2
        )
        self.assertEqual(
            self.scalar("SELECT COUNT(*) FROM sessions WHERE project_slug IN ('drone-a','shell')"), 0
        )
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM sessions"), 2)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM messages"), 4)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM tool_runs"), 2)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM token_usage"), 2)
        self.assertEqual(self.scalar("SELECT value FROM settings WHERE key='active_project'"), "workspace")
        for root in self.roots.values():
            self.assertTrue(root.is_dir(), "只删 DB 记录，不得删除项目目录")
        backups = list((self.temp / "runs" / "db-backup").glob("*/yuheng.db"))
        self.assertEqual(len(backups), 1)
        backup = sqlite3.connect(backups[0])
        try:
            self.assertEqual(backup.execute("SELECT COUNT(*) FROM projects").fetchone()[0], 4)
            self.assertEqual(backup.execute("PRAGMA integrity_check").fetchone()[0], "ok")
        finally:
            backup.close()

    def test_team_and_indirect_rows_delete_child_before_parent(self):
        conn = sqlite3.connect(self.db)
        conn.executescript(
            """
            CREATE TABLE cycles(cycle_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL);
            CREATE TABLE tasks(task_id TEXT PRIMARY KEY, cycle_id TEXT NOT NULL);
            CREATE TABLE opinions(id INTEGER PRIMARY KEY, cycle_id TEXT NOT NULL);
            CREATE TABLE channels(id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL);
            CREATE TABLE decisions(decision_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL);
            CREATE TABLE channel_outbox(id INTEGER PRIMARY KEY, channel_id INTEGER NOT NULL, decision_id TEXT NOT NULL);
            """
        )
        conn.execute("INSERT INTO cycles VALUES('c-test','drone-a')")
        conn.execute("INSERT INTO tasks VALUES('t-test','c-test')")
        conn.execute("INSERT INTO opinions VALUES(1,'c-test')")
        cur = conn.execute("INSERT INTO channels(project_slug) VALUES('drone-a')")
        channel_id = cur.lastrowid
        conn.execute("INSERT INTO decisions VALUES('d-test','drone-a')")
        conn.execute("INSERT INTO channel_outbox VALUES(1,?,'d-test')", (channel_id,))
        conn.execute("INSERT INTO cycles VALUES('c-real','workspace')")
        conn.execute("INSERT INTO tasks VALUES('t-real','c-real')")
        conn.commit()
        conn.close()

        code, out, err = self.run_main(
            "--cleanup-test-projects", "--apply", "--confirm-other-activity"
        )
        self.assertEqual(code, 0, err)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM tasks"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM opinions"), 0)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM cycles"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM channel_outbox"), 0)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM channels"), 0)

    def _add_outbox_fixture(self, channel_slug: str, decision_slug: str):
        conn = sqlite3.connect(self.db)
        conn.executescript(
            """
            CREATE TABLE channels(id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL);
            CREATE TABLE decisions(decision_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL);
            CREATE TABLE channel_outbox(id INTEGER PRIMARY KEY, channel_id INTEGER NOT NULL, decision_id TEXT NOT NULL);
            """
        )
        channel_id = conn.execute(
            "INSERT INTO channels(project_slug) VALUES(?)", (channel_slug,)
        ).lastrowid
        conn.execute("INSERT INTO decisions VALUES('d-cross',?)", (decision_slug,))
        conn.execute("INSERT INTO channel_outbox VALUES(1,?,'d-cross')", (channel_id,))
        conn.commit()
        conn.close()

    def test_outbox_real_decision_and_test_channel_blocks_and_preserves_all(self):
        self._add_outbox_fixture("drone-a", "real-project")
        code, out, err = self.run_main("--cleanup-test-projects", "--apply")
        self.assertEqual(code, 1)
        self.assertIn("project_slug 不一致", err)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM channel_outbox"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM channels"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM decisions"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)
        self.assertEqual(self.backup_files(), [], "归属异常必须在备份前停止")

    def test_outbox_test_decision_and_real_channel_blocks_and_preserves_all(self):
        self._add_outbox_fixture("real-project", "drone-a")
        code, out, err = self.run_main(
            "--cleanup-test-projects", "--apply", "--confirm-other-activity"
        )
        self.assertEqual(code, 1)
        self.assertIn("project_slug 不一致", err)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM channel_outbox"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM channels"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM decisions"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)

    def test_apply_stops_by_default_for_other_real_activity_until_explicit_confirmation(self):
        code, out, err = self.run_main("--cleanup-test-projects", "--apply")
        self.assertEqual(code, 1)
        self.assertIn("默认停止删除并要求人工确认", err)
        self.assertIn("--confirm-other-activity", err)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM sessions"), 5)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM messages"), 10)
        self.assertEqual(self.backup_files(), [], "预检要求人工确认时不得创建备份")

    def test_other_projects_with_zero_activity_do_not_require_confirmation(self):
        conn = sqlite3.connect(self.db)
        for table in ("messages", "sessions", "tool_runs", "token_usage", "memories"):
            conn.execute(f"DELETE FROM {table}")
        conn.commit()
        conn.close()
        code, out, err = self.run_main("--cleanup-test-projects", "--apply")
        self.assertEqual(code, 0, err)
        self.assertIn("清理事务已提交", out)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 2)
        self.assertEqual(
            self.scalar("SELECT COUNT(*) FROM projects WHERE slug IN ('workspace','real-project')"), 2
        )

    def test_malicious_table_name_is_one_identifier_in_check_and_list(self):
        evil = 'x" WHERE 1=1; --'
        conn = sqlite3.connect(self.db)
        conn.execute(f"CREATE TABLE {dbm.quote_ident(evil)}(id INTEGER)")
        conn.execute(f"INSERT INTO {dbm.quote_ident(evil)} VALUES(1)")
        conn.commit()
        conn.close()
        code, out, err = self.run_main("--check")
        self.assertEqual(code, 0, err)
        self.assertIn(f"  {evil}: 1", out)
        self.assertNotIn("WHERE 1=1", err)
        code, out, err = self.run_main("--list", "--json")
        self.assertEqual(code, 0, err)
        self.assertEqual(len(json.loads(out)["projects"]), 4)

    def test_unknown_project_table_stops_before_delete(self):
        conn = sqlite3.connect(self.db)
        conn.execute("CREATE TABLE mystery_project_data(id INTEGER, project_slug TEXT, body TEXT)")
        conn.execute("INSERT INTO mystery_project_data VALUES(1,'drone-a','unknown')")
        conn.commit()
        conn.close()
        code, out, err = self.run_main("--cleanup-test-projects", "--apply")
        self.assertEqual(code, 1)
        self.assertIn("未纳入安全删除清单", err)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM messages"), 10)
        self.assertEqual(self.backup_files(), [], "未知表必须在备份前停止")

    def test_orphan_project_activity_stops(self):
        conn = sqlite3.connect(self.db)
        conn.execute(
            "INSERT INTO sessions(project_slug,name,created_at,updated_at) VALUES('ghost','main',1,1)"
        )
        conn.commit()
        conn.close()
        code, out, err = self.run_main("--cleanup-test-projects", "--apply")
        self.assertEqual(code, 1)
        self.assertIn("孤儿项目关联", err)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM sessions WHERE project_slug='ghost'"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)

    def test_concurrent_real_outbox_after_preflight_stops_before_delete(self):
        setup = sqlite3.connect(self.db)
        setup.executescript(
            """
            CREATE TABLE channels(id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL);
            CREATE TABLE decisions(decision_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL);
            CREATE TABLE channel_outbox(id INTEGER PRIMARY KEY, channel_id INTEGER NOT NULL, decision_id TEXT NOT NULL);
            """
        )
        setup.commit()
        setup.close()

        pre = self.open_conn()
        tables = dbm.table_names(pre)
        plan, _, _ = dbm.plan_cleanup(pre, tables)
        pre.close()

        writer = self.open_conn()
        # 危险组合：channel 属于待删 drone-a，decision 属于真实 real-project。
        # 旧删除逻辑只按 channel_id，会把这条真实 decision 的 outbox 一起删掉。
        channel_id = writer.execute(
            "INSERT INTO channels(project_slug) VALUES('drone-a')"
        ).lastrowid
        writer.execute("INSERT INTO decisions VALUES('d-concurrent-real','real-project')")
        writer.execute(
            "INSERT INTO channel_outbox VALUES(99,?,'d-concurrent-real')", (channel_id,)
        )
        writer.commit()

        executor = self.open_conn()
        with self.assertRaisesRegex(
            dbm.MaintenanceError,
            "非本次白名单项目|project_slug 不一致|其他项目活动|变化",
        ):
            dbm.execute_cleanup(executor, tables, plan)
        self.assertFalse(executor.in_transaction, "异常后必须回滚事务")
        self.assertEqual(
            self.scalar("SELECT COUNT(*) FROM channel_outbox WHERE id=99"), 1,
            "预检后插入的真实 outbox 必须保留",
        )
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM decisions WHERE decision_id='d-concurrent-real'"), 1)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM sessions"), 5)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM messages"), 10)

    def test_concurrent_other_session_after_preflight_stops_before_delete(self):
        pre = self.open_conn()
        tables = dbm.table_names(pre)
        plan, _, other_activity = dbm.plan_cleanup(pre, tables)
        self.assertTrue(other_activity)
        pre.close()

        writer = self.open_conn()
        writer.execute(
            "INSERT INTO sessions(project_slug,name,created_at,updated_at) "
            "VALUES('workspace','concurrent-real',1,1)"
        )
        writer.commit()

        executor = self.open_conn()
        with self.assertRaisesRegex(dbm.MaintenanceError, "其他项目活动.*变化"):
            dbm.execute_cleanup(executor, tables, plan)
        self.assertFalse(executor.in_transaction)
        self.assertEqual(
            self.scalar("SELECT COUNT(*) FROM sessions WHERE name='concurrent-real'"), 1
        )
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)

    def test_transaction_failure_rolls_back_all_deletes(self):
        conn = sqlite3.connect(self.db)
        conn.row_factory = sqlite3.Row
        tables = dbm.table_names(conn)
        plan, _, _ = dbm.plan_cleanup(conn, tables)
        conn.execute(
            "CREATE TRIGGER reject_tool_delete BEFORE DELETE ON tool_runs "
            "BEGIN SELECT RAISE(ABORT, 'forced test failure'); END"
        )
        with self.assertRaises(sqlite3.IntegrityError):
            dbm.execute_cleanup(conn, tables, plan)
        conn.rollback()
        self.assertEqual(conn.execute("SELECT COUNT(*) FROM projects").fetchone()[0], 4)
        self.assertEqual(conn.execute("SELECT COUNT(*) FROM messages").fetchone()[0], 10)
        self.assertEqual(conn.execute("SELECT COUNT(*) FROM sessions").fetchone()[0], 5)
        self.assertEqual(
            conn.execute("SELECT value FROM settings WHERE key='active_project'").fetchone()[0],
            "drone-a",
        )
        conn.close()
        self.conn = None

    def test_orphan_messages_stop_apply(self):
        conn = sqlite3.connect(self.db)
        conn.execute(
            "INSERT INTO messages(session_id,role,content,json,ts) VALUES(999999,'user','orphan','{}',1)"
        )
        conn.commit()
        conn.close()
        code, out, err = self.run_main("--cleanup-test-projects", "--apply")
        self.assertEqual(code, 1)
        self.assertIn("找不到父表 sessions", err)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM messages"), 11)

    def test_missing_core_table_stops_cleanup_even_when_no_selected_project(self):
        conn = sqlite3.connect(self.db)
        conn.execute("DROP TABLE token_usage")
        conn.commit()
        conn.close()
        code, out, err = self.run_main("--cleanup-test-projects", "--apply")
        self.assertEqual(code, 1)
        self.assertIn("缺少核心表 token_usage", err)
        self.assertEqual(self.scalar("SELECT COUNT(*) FROM projects"), 4)

    def test_check_nonzero_for_corrupt_database(self):
        corrupt = self.temp / "corrupt.db"
        corrupt.write_bytes(b"not a sqlite database" * 20)
        code, out, err = self.run_main("--check", env={"YUHENG_DB": str(corrupt)})
        self.assertNotEqual(code, 0)
        self.assertTrue(err or "FAILED" in out)

    def test_missing_db_returns_nonzero_and_does_not_create_file(self):
        missing = self.temp / "does-not-exist.db"
        code, out, err = self.run_main("--list", env={"YUHENG_DB": str(missing)})
        self.assertEqual(code, 1)
        self.assertIn("不存在", err)
        self.assertFalse(missing.exists())

    def test_yuheng_db_env_is_default(self):
        code, out, err = self.run_main("--list", env={"YUHENG_DB": str(self.db)})
        self.assertEqual(code, 0, err)
        self.assertIn("[workspace]", out)


if __name__ == "__main__":
    unittest.main()
