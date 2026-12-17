#!/usr/bin/env python3
"""玉衡 SQLite 只读检查、WAL 安全备份与受限测试项目清理。

零第三方依赖。所有命令都只操作 --db/YUHENG_DB 指定的单个数据库；
本工具不删除项目目录文件，也绝不 DROP DATABASE / 删除整个数据库文件。

删除默认 dry-run。--cleanup-test-projects 仅允许 slug=drone-a/shell；
--apply 前强制使用 sqlite3 backup API 备份，并在一个事务中删除已确认关联。
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import os
from pathlib import Path
import sqlite3
import sys
from typing import Any, Iterable

TEST_SLUGS = ("drone-a", "shell")
PROJECT_TABLE = "projects"
SETTINGS_TABLE = "settings"
ACTIVE_KEY = "active_project"

# 已核实 schema 的直接 project_slug 表。计数始终动态检查列/表是否存在。
PROJECT_SLUG_TABLES = (
    "sessions",
    "tool_runs",
    "token_usage",
    "memories",
    "team_agents",
    "team_assignments",
    "events_index",
    "msg_index",
    "cycles",
    "decisions",
    "schedules",
    "channels",
    "thread_links",
)

# 这些表通过父表间接关联项目；删除顺序为先子后父。
INDIRECT_TABLES = {
    "messages": {
        "parent": "sessions",
        "local_key": "session_id",
        "parent_key": "id",
        "parent_slug": "project_slug",
    },
    "tasks": {
        "parent": "cycles",
        "local_key": "cycle_id",
        "parent_key": "cycle_id",
        "parent_slug": "project_slug",
    },
    "opinions": {
        "parent": "cycles",
        "local_key": "cycle_id",
        "parent_key": "cycle_id",
        "parent_slug": "project_slug",
    },
    "channel_outbox": {
        "parent": "channels",
        "local_key": "channel_id",
        "parent_key": "id",
        "parent_slug": "project_slug",
    },
}

# 与项目无关的已知表；不会因“未知表”而误报。
GLOBAL_TABLES = {
    "settings",
    "model_routes",
    "team_slots",
    "decision_patterns",
    "standing_orders",
    "sqlite_sequence",
}

SUMMARY_TABLES = ("sessions", "messages", "tool_runs", "token_usage")
PROJECT_FIELDS = ("slug", "name", "root", "created_at", "updated_at")


class MaintenanceError(RuntimeError):
    pass


def default_db_path() -> Path:
    explicit = os.environ.get("YUHENG_DB", "").strip()
    if explicit:
        return Path(explicit).expanduser()
    local = os.environ.get("LOCALAPPDATA", "").strip()
    if local:
        return Path(local) / "yuheng" / "yuheng.db"
    temp = os.environ.get("TEMP", "").strip()
    if temp:
        return Path(temp) / "yuheng" / "yuheng.db"
    return Path.cwd() / ".yuheng" / "yuheng.db"


def connect(path: Path, *, readonly: bool = True) -> sqlite3.Connection:
    if not path.is_file():
        raise MaintenanceError(f"数据库不存在或不是普通文件：{path}")
    if readonly:
        # immutable 不用于生产：WAL 库必须能读取 -wal；mode=ro 会正常应用 WAL。
        uri = path.resolve().as_uri() + "?mode=ro"
        conn = sqlite3.connect(uri, uri=True, timeout=5.0)
    else:
        conn = sqlite3.connect(str(path), timeout=5.0)
    conn.row_factory = sqlite3.Row
    conn.execute("PRAGMA busy_timeout=5000")
    conn.execute("PRAGMA foreign_keys=ON")
    return conn


def quote_ident(name: str) -> str:
    """统一引用 SQLite 标识符；拒绝 NUL，双引号按 SQL 规则翻倍。"""
    if not isinstance(name, str) or "\x00" in name:
        raise MaintenanceError("非法 SQLite 标识符")
    return '"' + name.replace('"', '""') + '"'


def table_names(conn: sqlite3.Connection) -> set[str]:
    rows = conn.execute(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"
    ).fetchall()
    return {str(r[0]) for r in rows}


def columns(conn: sqlite3.Connection, table: str) -> set[str]:
    # table 名只来自 SQLite schema 白名单/实际 catalog；仍校验标识符。
    qtable = quote_ident(table)
    # PRAGMA table_info() 接受一个标识符参数；quote_ident 同时处理恶意双引号。
    return {str(r[1]) for r in conn.execute(f"PRAGMA table_info({qtable})").fetchall()}


def safe_count(
    conn: sqlite3.Connection,
    tables: set[str],
    table: str,
    where: str = "",
    params: Iterable[Any] = (),
) -> int | None:
    if table not in tables:
        return None
    try:
        sql = f"SELECT COUNT(*) FROM {quote_ident(table)}"
        if where:
            sql += f" WHERE {where}"
        return int(conn.execute(sql, tuple(params)).fetchone()[0])
    except sqlite3.Error as exc:
        raise MaintenanceError(f"统计 {table} 失败：{safe_sqlite_error(exc)}") from exc


def safe_sqlite_error(exc: BaseException) -> str:
    """不回显完整 SQL、连接串、消息内容；只保留异常类别与 SQLite 文本。"""
    text = str(exc).strip() or exc.__class__.__name__
    # Python sqlite 错误通常不含 SQL；若个别版本附带，截到 SQL 标记之前。
    for marker in (" [SQL:", "SQL:"):
        if marker in text:
            text = text.split(marker, 1)[0]
    return text[:300]


def project_rows(conn: sqlite3.Connection, tables: set[str]) -> list[dict[str, Any]]:
    if "projects" not in tables:
        raise MaintenanceError("缺少 projects 表，无法执行项目维护")
    cols = columns(conn, "projects")
    required = {"slug", "root"}
    if not required <= cols:
        raise MaintenanceError("projects 表缺少 slug/root 字段")
    select = [quote_ident(c) for c in PROJECT_FIELDS if c in cols]
    rows = conn.execute(f"SELECT {', '.join(select)} FROM projects ORDER BY id").fetchall()
    out: list[dict[str, Any]] = []
    for row in rows:
        item = dict(row)
        root = str(item.get("root") or "")
        item["root_exists"] = bool(root and Path(root).is_dir())
        out.append(item)
    return out


def indirect_count_for_slug(
    conn: sqlite3.Connection,
    tables: set[str],
    table: str,
    slug: str,
) -> int | None:
    spec = INDIRECT_TABLES[table]
    parent = spec["parent"]
    if table not in tables:
        return None
    if parent not in tables:
        raise MaintenanceError(f"{table} 存在但父表 {parent} 缺失，无法安全确认关联")
    cols = columns(conn, table)
    parent_cols = columns(conn, parent)
    if spec["local_key"] not in cols or spec["parent_key"] not in parent_cols:
        raise MaintenanceError(f"{table}.{spec['local_key']} 关联无法确认，停止")
    if spec["parent_slug"] not in parent_cols:
        raise MaintenanceError(f"{parent} 缺少 {spec['parent_slug']}，无法安全确认项目关联")
    sql = (
        f"SELECT COUNT(*) FROM {quote_ident(table)} c WHERE EXISTS ("
        f"SELECT 1 FROM {quote_ident(parent)} p "
        f"WHERE p.{quote_ident(spec['parent_key'])} = c.{quote_ident(spec['local_key'])} "
        f"AND p.{quote_ident(spec['parent_slug'])} = ?)"
    )
    return int(conn.execute(sql, (slug,)).fetchone()[0])


def project_counts(conn: sqlite3.Connection, tables: set[str], slug: str) -> dict[str, int | None]:
    counts: dict[str, int | None] = {}
    for table in SUMMARY_TABLES:
        if table == "messages":
            try:
                counts[table] = indirect_count_for_slug(conn, tables, table, slug)
            except MaintenanceError:
                # 只读列表对不完整旧 schema 显示 unknown；清理计划会严格停止。
                counts[table] = None
        elif table not in tables:
            counts[table] = None
        elif "project_slug" not in columns(conn, table):
            counts[table] = None
        else:
            counts[table] = safe_count(
                conn,
                tables,
                table,
                "project_slug = ?",
                (slug,),
            )
    return counts


def cmd_list(conn: sqlite3.Connection, *, as_json: bool = False, project_root: str | None = None) -> int:
    tables = table_names(conn)
    projects = project_rows(conn, tables)
    if project_root:
        wanted = str(Path(project_root).expanduser().resolve())
        projects = [p for p in projects if _same_or_within_root(str(p.get("root") or ""), wanted)]
    active = None
    if SETTINGS_TABLE in tables and "key" in columns(conn, SETTINGS_TABLE) and "value" in columns(conn, SETTINGS_TABLE):
        row = conn.execute("SELECT value FROM settings WHERE key=?", (ACTIVE_KEY,)).fetchone()
        active = row[0] if row else None

    result = {
        "db": str(conn.execute("PRAGMA database_list").fetchone()[2] or ""),
        "active_project": active,
        "projects": [],
    }
    for p in projects:
        slug = str(p["slug"])
        item = dict(p)
        item["counts"] = project_counts(conn, tables, slug)
        result["projects"].append(item)

    if as_json:
        print(json.dumps(result, ensure_ascii=False, indent=2, default=str))
        return 0

    print(f"DB: {result['db']}")
    print(f"active_project: {active or '-'}")
    if not projects:
        print("没有匹配的 projects 记录（不等于数据库没有数据）。")
    for p in result["projects"]:
        root = str(p.get("root") or "")
        exists = "yes" if p["root_exists"] else "NO"
        counts = p["counts"]
        count_text = " ".join(
            f"{name}={counts[name] if counts[name] is not None else 'unknown'}"
            for name in SUMMARY_TABLES
        )
        print(f"\n[{p['slug']}] {p.get('name') or ''}")
        print(f"  root_exists={exists} root={root}")
        print(f"  {count_text}")
    return 0


def _same_or_within_root(candidate: str, wanted: str) -> bool:
    if not candidate:
        return False
    try:
        c = Path(candidate).expanduser().resolve()
        w = Path(wanted)
        return c == w or w in c.parents
    except OSError:
        return False


def cmd_check(conn: sqlite3.Connection) -> int:
    failures: list[str] = []
    try:
        rows = conn.execute("PRAGMA integrity_check").fetchall()
        integrity = [str(r[0]) for r in rows]
    except sqlite3.Error as exc:
        integrity = [f"ERROR: {safe_sqlite_error(exc)}"]
    ok = integrity == ["ok"]
    print("integrity_check:", "ok" if ok else "FAILED")
    if not ok:
        for line in integrity[:30]:
            print(" ", line)
        failures.append("integrity_check")

    try:
        version = int(conn.execute("PRAGMA user_version").fetchone()[0])
        journal = str(conn.execute("PRAGMA journal_mode").fetchone()[0])
    except sqlite3.Error as exc:
        version, journal = 0, f"ERROR: {safe_sqlite_error(exc)}"
        failures.append("pragma")
    tables = table_names(conn)
    print(f"user_version: {version} (SQLite PRAGMA user_version；0 表示未设置，不是伪造 schema 版本)")
    print(f"journal_mode: {journal}")
    print(f"tables: {len(tables)}")
    for name in sorted(tables):
        try:
            count = conn.execute(f"SELECT COUNT(*) FROM {quote_ident(name)}").fetchone()[0]
            print(f"  {name}: {count}")
        except sqlite3.Error as exc:
            print(f"  {name}: ERROR {safe_sqlite_error(exc)}")
            failures.append(name)
    wal = Path(str(conn.execute("PRAGMA database_list").fetchone()[2]))
    print(f"wal_file: {wal.with_name(wal.name + '-wal').exists()}")
    return 0 if not failures else 1


def backup_database(source: Path, out: Path | None = None) -> Path:
    if not source.is_file():
        raise MaintenanceError(f"备份源不存在：{source}")
    if out is None:
        stamp = _dt.datetime.now().strftime("%Y%m%d-%H%M%S")
        out = Path("runs") / "db-backup" / stamp / "yuheng.db"
    else:
        out = out.expanduser()
        # --out 既可以是目标 .db 文件，也可以是目录；目录时沿用 yuheng.db。
        if out.exists() and out.is_dir():
            out = out / "yuheng.db"
        elif str(out).endswith(("/", "\\")):
            out = out / "yuheng.db"
    if out.exists():
        raise MaintenanceError(f"备份目标已存在，拒绝覆盖：{out}")
    out.parent.mkdir(parents=True, exist_ok=True)

    src = connect(source, readonly=False)
    dst = sqlite3.connect(str(out), timeout=30.0)
    try:
        src.backup(dst)
        result = dst.execute("PRAGMA integrity_check").fetchall()
        if [str(r[0]) for r in result] != ["ok"]:
            raise MaintenanceError("备份后 integrity_check 失败；保留备份文件供排查，不继续删除")
    finally:
        dst.close()
        src.close()
    return out


def _table_has_project_slug(conn: sqlite3.Connection, table: str) -> bool:
    return "project_slug" in columns(conn, table)


def _unknown_project_data(
    conn: sqlite3.Connection,
    tables: set[str],
    known_direct: set[str],
    known_indirect: set[str],
) -> list[str]:
    unknown = []
    relation_columns = {
        "project_slug", "session_id", "cycle_id", "channel_id", "decision_id",
    }
    for table in sorted(tables):
        if table in known_direct or table in known_indirect or table in GLOBAL_TABLES:
            continue
        cols = columns(conn, table)
        if cols & relation_columns:
            unknown.append(table)
    return unknown


def validate_channel_outbox(
    conn: sqlite3.Connection,
    tables: set[str],
    selected_slugs: Iterable[str],
    known_slugs: Iterable[str],
) -> list[str]:
    """校验全表 outbox 双端归属，并返回其他项目的 outbox 活动摘要。"""
    if "channel_outbox" not in tables:
        return []
    if "channels" not in tables or "decisions" not in tables:
        raise MaintenanceError("channel_outbox 存在，但 channels/decisions 不完整，无法确认双端归属；已停止")
    outbox_cols = columns(conn, "channel_outbox")
    channel_cols = columns(conn, "channels")
    decision_cols = columns(conn, "decisions")
    if not {"id", "channel_id", "decision_id"} <= outbox_cols:
        raise MaintenanceError("channel_outbox 缺少 id/channel_id/decision_id，无法安全删除")
    if not {"id", "project_slug"} <= channel_cols:
        raise MaintenanceError("channels 缺少 id/project_slug，无法确认 outbox 归属")
    if not {"decision_id", "project_slug"} <= decision_cols:
        raise MaintenanceError("decisions 缺少 decision_id/project_slug，无法确认 outbox 归属")
    selected = set(selected_slugs)
    known = set(known_slugs)
    q_outbox = quote_ident("channel_outbox")
    q_channel = quote_ident("channels")
    q_decision = quote_ident("decisions")
    rows = conn.execute(
        f"SELECT o.id, c.project_slug AS channel_slug, d.project_slug AS decision_slug "
        f"FROM {q_outbox} o "
        f"LEFT JOIN {q_channel} c ON c.id=o.channel_id "
        f"LEFT JOIN {q_decision} d ON d.decision_id=o.decision_id"
    ).fetchall()
    other_counts: dict[str, int] = {}
    for row in rows:
        outbox_id, channel_slug, decision_slug = row[0], row[1], row[2]
        if channel_slug is None or decision_slug is None:
            raise MaintenanceError(
                f"channel_outbox id={outbox_id} 的 channel/decision 有孤儿或无法确认归属；已停止且未删除"
            )
        channel_slug, decision_slug = str(channel_slug), str(decision_slug)
        if channel_slug != decision_slug:
            raise MaintenanceError(
                f"channel_outbox id={outbox_id} 的 decision/channel project_slug 不一致"
                f"（{decision_slug!r} != {channel_slug!r}）；已停止且未删除"
            )
        if channel_slug not in known or decision_slug not in known:
            raise MaintenanceError(
                f"channel_outbox id={outbox_id} 关联 projects 之外的未知项目 "
                f"{channel_slug!r}/{decision_slug!r}；已停止且未删除"
            )
        if channel_slug in selected:
            # 待删父项目的 outbox 必须同属本次白名单，否则可能误删真实 decision 的记录。
            if decision_slug not in selected:
                raise MaintenanceError(
                    f"channel_outbox id={outbox_id} 关联非本次白名单项目 "
                    f"{channel_slug!r}/{decision_slug!r}；已停止且未删除"
                )
        else:
            other_counts[channel_slug] = other_counts.get(channel_slug, 0) + 1
    return [f"channel_outbox[{slug}]: {count}" for slug, count in sorted(other_counts.items())]


def _other_project_activity(
    conn: sqlite3.Connection,
    tables: set[str],
    test_slugs: set[str],
    other_slugs: set[str],
) -> list[str]:
    """其他项目若有会话/消息/工具/用量，apply 只删白名单但要求明确报告。

    按任务“至少若存在其他项目则只删白名单、保留其他项目”，这里不因为存在其他
    项目本身而停止；只有无法确认归属的孤儿数据/未知表才停止。此函数生成报告。
    """
    reports = []
    if not other_slugs:
        return reports
    for table in PROJECT_SLUG_TABLES:
        if table not in tables or not _table_has_project_slug(conn, table):
            continue
        placeholders = ",".join("?" for _ in other_slugs)
        n = conn.execute(
            f"SELECT COUNT(*) FROM {quote_ident(table)} "
            f"WHERE project_slug IN ({placeholders})",
            tuple(sorted(other_slugs)),
        ).fetchone()[0]
        if n:
            reports.append(f"{table}: {n}")
    if "messages" in tables and "sessions" in tables:
        for slug in sorted(other_slugs):
            n = indirect_count_for_slug(conn, tables, "messages", slug)
            if n:
                reports.append(f"messages[{slug}]: {n}")
    return reports


class CleanupPlan(list):
    """待删计划及写锁复核所需的预检快照。"""

    def __init__(
        self,
        items: Iterable[dict[str, Any]],
        *,
        project_slugs: set[str],
        table_names: set[str],
        other_activity: list[str],
    ):
        super().__init__(items)
        self.project_slugs = set(project_slugs)
        self.table_names = set(table_names)
        self.other_activity = list(other_activity)


def plan_cleanup(
    conn: sqlite3.Connection,
    tables: set[str],
    slugs: Iterable[str] = TEST_SLUGS,
) -> tuple[CleanupPlan, list[str], list[str]]:
    projects = project_rows(conn, tables)
    required = {"settings", "sessions", "messages", "tool_runs", "token_usage"}
    missing_core = sorted(required - tables)
    if missing_core:
        raise MaintenanceError(
            "清理前无法确认真实会话/用量关联：缺少核心表 " + ", ".join(missing_core)
            + "。已停止；请先核对数据库 schema。"
        )
    by_slug = {str(p["slug"]): p for p in projects}
    selected = [s for s in slugs if s in by_slug]
    missing = [s for s in slugs if s not in by_slug]
    other_slugs = set(by_slug) - set(selected)
    unknown = _unknown_project_data(conn, tables, set(PROJECT_SLUG_TABLES), set(INDIRECT_TABLES))
    if unknown:
        raise MaintenanceError(
            "发现未纳入安全删除清单的 project_slug 表，已停止：" + ", ".join(unknown)
            + "。请人工核对 schema 后扩展工具；未删除任何记录。"
        )

    # 检查所有已知直接表是否缺 project_slug（表存在但结构不同，不能按 presumed 关联删除）。
    for table in PROJECT_SLUG_TABLES:
        if table in tables and not _table_has_project_slug(conn, table):
            raise MaintenanceError(f"{table} 存在但没有 project_slug，无法确认关联；已停止")
    for table, spec in INDIRECT_TABLES.items():
        if table in tables:
            cols = columns(conn, table)
            parent = spec["parent"]
            if spec["local_key"] not in cols:
                raise MaintenanceError(f"{table} 缺少 {spec['local_key']}，无法安全删除")
            if parent not in tables:
                raise MaintenanceError(f"{table} 的父表 {parent} 不存在，无法安全删除")
            if spec["parent_key"] not in columns(conn, parent):
                raise MaintenanceError(f"{parent} 缺少 {spec['parent_key']}，无法安全删除")

    # 间接子表若找不到父记录，就无法确认项目归属；不能按“父项目不存在”顺手删掉。
    for table, spec in INDIRECT_TABLES.items():
        if table not in tables:
            continue
        parent = spec["parent"]
        n = int(conn.execute(
            f"SELECT COUNT(*) FROM {quote_ident(table)} c WHERE NOT EXISTS ("
            f"SELECT 1 FROM {quote_ident(parent)} p "
            f"WHERE p.{quote_ident(spec['parent_key'])} = c.{quote_ident(spec['local_key'])})"
        ).fetchone()[0])
        if n:
            raise MaintenanceError(
                f"{table} 有 {n} 行找不到父表 {parent} 的对应记录，无法确认项目归属；已停止"
            )

    # 孤儿 sessions 等：白名单外 slug 且不在 projects 中，无法判断是否真实，停止。
    known_slugs = set(by_slug)
    orphans = []
    for table in PROJECT_SLUG_TABLES:
        if table not in tables or not _table_has_project_slug(conn, table):
            continue
        rows = conn.execute(
            f"SELECT DISTINCT project_slug FROM {quote_ident(table)} "
            "WHERE project_slug IS NOT NULL AND project_slug <> ?",
            ("",),
        ).fetchall()
        for row in rows:
            slug = str(row[0])
            if slug not in known_slugs:
                orphans.append(f"{table}:{slug}")
    if orphans:
        raise MaintenanceError(
            "发现 projects 表之外的孤儿项目关联，无法确认是否属于真实会话，已停止："
            + ", ".join(sorted(set(orphans))[:30])
        )

    plan = []
    for slug in selected:
        counts: dict[str, int | None] = {}
        for table in PROJECT_SLUG_TABLES:
            if table not in tables:
                counts[table] = None
                continue
            counts[table] = int(conn.execute(
                f"SELECT COUNT(*) FROM {quote_ident(table)} WHERE project_slug=?", (slug,)
            ).fetchone()[0])
        for table in INDIRECT_TABLES:
            counts[table] = indirect_count_for_slug(conn, tables, table, slug)
        counts["projects"] = 1
        plan.append({"slug": slug, "root": by_slug[slug].get("root"), "counts": counts})

    other_activity = _other_project_activity(conn, tables, set(selected), other_slugs)
    other_activity.extend(validate_channel_outbox(conn, tables, selected, known_slugs))
    other_activity = sorted(set(other_activity))
    cleanup_plan = CleanupPlan(
        plan,
        project_slugs=known_slugs,
        table_names=tables,
        other_activity=other_activity,
    )
    return cleanup_plan, missing, other_activity


def _counts_signature(plan: list[dict[str, Any]]) -> dict[str, dict[str, int | None]]:
    return {
        str(item["slug"]): dict(item["counts"])
        for item in plan
    }


def assert_plan_unchanged(expected: CleanupPlan, current: CleanupPlan) -> None:
    """写锁后比较项目集合、schema、计数和其他活动，阻止预检后的并发变更。"""
    if expected.project_slugs != current.project_slugs:
        added = sorted(current.project_slugs - expected.project_slugs)
        removed = sorted(expected.project_slugs - current.project_slugs)
        raise MaintenanceError(
            "写锁复核发现 projects 集合在预检后变化"
            f"（新增={added[:10]}，移除={removed[:10]}）；已回滚，未删除任何行"
        )
    if expected.table_names != current.table_names:
        raise MaintenanceError("写锁复核发现表结构集合在预检后变化；已回滚，未删除任何行")
    if _counts_signature(expected) != _counts_signature(current):
        raise MaintenanceError(
            "写锁复核发现待删项目的关联行数在预检后变化；已回滚，未删除任何行"
        )
    if expected.other_activity != current.other_activity:
        raise MaintenanceError(
            "写锁复核发现其他项目活动在预检后变化；已回滚，未删除任何行"
        )


def print_plan(plan: list[dict[str, Any]], missing: list[str], other_activity: list[str], apply: bool) -> None:
    print("模式：" + ("APPLY（事务删除 DB 记录）" if apply else "DRY-RUN（不删除）"))
    if missing:
        print("白名单中不存在、将跳过：" + ", ".join(missing))
    if not plan:
        print("没有找到可清理的白名单项目。")
    for item in plan:
        print(f"\n[{item['slug']}] root={item['root'] or ''}")
        for table, count in item["counts"].items():
            if count is None:
                continue
            print(f"  DELETE {table}: {count} 行")
    if other_activity:
        print("\n其他项目关联数据将保留（仅报告，不删除）：")
        for line in other_activity:
            print("  " + line)
    print("\n不会删除任何项目目录文件；不会删除数据库文件。")


def execute_cleanup(conn: sqlite3.Connection, tables: set[str], plan: CleanupPlan) -> None:
    slugs = [item["slug"] for item in plan]
    if not slugs:
        return
    placeholders = ",".join("?" for _ in slugs)
    try:
        conn.execute("BEGIN IMMEDIATE")
        # 拿到写锁后、任何 DELETE 之前，在同一事务重新执行完整安全预检。
        current_tables = table_names(conn)
        current_plan, _, _ = plan_cleanup(conn, current_tables)
        assert_plan_unchanged(plan, current_plan)
        # 先删间接子表，再删直接父表，最后删 projects/active setting。
        for table in INDIRECT_TABLES:
            if table not in tables:
                continue
            spec = INDIRECT_TABLES[table]
            parent = spec["parent"]
            sql = (
                f"DELETE FROM {quote_ident(table)} WHERE EXISTS ("
                f"SELECT 1 FROM {quote_ident(parent)} p "
                f"WHERE p.{quote_ident(spec['parent_key'])} = "
                f"{quote_ident(table)}.{quote_ident(spec['local_key'])} "
                f"AND p.{quote_ident(spec['parent_slug'])} IN ({placeholders}))"
            )
            conn.execute(sql, tuple(slugs))
        for table in PROJECT_SLUG_TABLES:
            if table not in tables:
                continue
            conn.execute(
                f"DELETE FROM {quote_ident(table)} WHERE project_slug IN ({placeholders})",
                tuple(slugs),
            )
        conn.execute(f"DELETE FROM projects WHERE slug IN ({placeholders})", tuple(slugs))

        workspace = conn.execute("SELECT 1 FROM projects WHERE slug='workspace' LIMIT 1").fetchone()
        current = conn.execute("SELECT value FROM settings WHERE key=?", (ACTIVE_KEY,)).fetchone()
        current_value = str(current[0]) if current else None
        if workspace:
            conn.execute(
                "INSERT INTO settings(key,value) VALUES(?, 'workspace') "
                "ON CONFLICT(key) DO UPDATE SET value='workspace'",
                (ACTIVE_KEY,),
            )
            print("active_project: 将设为 workspace（已存在）")
        elif current_value in slugs:
            # 不凭空创建 workspace，也不擅自改选其他项目；保留原值并明确提示需人工选择。
            print(f"active_project: 保持 {current_value}，但该项目记录已删除；请人工切换项目")
        else:
            print(f"active_project: 保持 {current_value or '(未设置)'}")
        conn.commit()
    except Exception:
        conn.rollback()
        raise


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--db", help="SQLite 路径；默认 YUHENG_DB 或 %%LOCALAPPDATA%%/yuheng/yuheng.db")
    p.add_argument("--project-root", help="--list 时按项目根限定/定位；不扫描整盘")
    p.add_argument("--json", action="store_true", help="--list 输出 JSON（不含消息内容/密钥）")
    p.add_argument("--list", action="store_true", help="列出项目与关联数据量（只读）")
    p.add_argument("--backup", action="store_true", help="使用 SQLite Backup API 备份并做 integrity_check")
    p.add_argument("--check", action="store_true", help="integrity/schema/WAL 检查")
    p.add_argument("--cleanup-test-projects", action="store_true", help="清理 drone-a/shell；默认 dry-run")
    p.add_argument("--apply", action="store_true", help="真正执行清理；必须与 --cleanup-test-projects 同用")
    p.add_argument(
        "--confirm-other-activity",
        action="store_true",
        help="人工确认：其他项目的既有真实活动保留不动，仍继续删除白名单；不豁免归属异常/孤儿",
    )
    p.add_argument("--out", help="--backup 目标 .bf 文件或目录")
    return p


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.apply and not args.cleanup_test_projects:
        print("--apply 只能与 --cleanup-test-projects 一起使用。", file=sys.stderr)
        return 2
    if args.confirm_other_activity and not args.apply:
        print("--confirm-other-activity 只能与 --apply 一起使用。", file=sys.stderr)
        return 2
    if not (args.list or args.backup or args.check or args.cleanup_test_projects):
        args.list = True

    db_path = Path(args.db).expanduser() if args.db else default_db_path()
    try:
        preflight_plan: CleanupPlan | None = None
        preflight_tables: set[str] | None = None
        preflight_printed = False
        if args.cleanup_test_projects and args.apply:
            # 备份前先完成只读安全预检：需要人工确认、归属异常、未知表等情况不得产生备份。
            pre_conn = connect(db_path, readonly=True)
            try:
                preflight_tables = table_names(pre_conn)
                preflight_plan, missing, other_activity = plan_cleanup(pre_conn, preflight_tables)
                print_plan(preflight_plan, missing, other_activity, True)
                preflight_printed = True
                if other_activity and not args.confirm_other_activity:
                    raise MaintenanceError(
                        "非白名单项目存在 sessions/messages/其他真实活动，默认停止删除并要求人工确认。"
                        "以上数据会全部保留；核对清单后，如确认只删除白名单项目，"
                        "请显式加 --confirm-other-activity。未创建备份。"
                    )
            finally:
                pre_conn.close()

        if args.backup:
            # 备份单独打开读写连接（WAL 安全），并先于 cleanup 完成。
            out = backup_database(db_path, Path(args.out) if args.out else None)
            print(f"备份完成且 integrity_check=ok: {out}")
            if not (args.list or args.check or args.cleanup_test_projects):
                return 0

        if args.cleanup_test_projects and args.apply and not args.backup:
            # apply 永远先备份，不提供跳过开关；默认位置与 --backup 一致。
            backup_out = Path(args.out).expanduser() if args.out else None
            cleanup_backup = backup_database(db_path, backup_out)
            print(f"清理前备份完成且 integrity_check=ok: {cleanup_backup}")

        # dry-run 与 list/check 都以 SQLite 只读模式打开；只有 apply 需要写连接。
        read_only = not (args.cleanup_test_projects and args.apply)
        conn = connect(db_path, readonly=read_only)
        try:
            rc = 0
            if args.list:
                rc |= cmd_list(conn, as_json=args.json, project_root=args.project_root)
            if args.check:
                rc |= cmd_check(conn)
            if args.cleanup_test_projects:
                if args.apply and preflight_plan is not None:
                    plan = preflight_plan
                    if not preflight_printed:
                        print_plan(plan, [], plan.other_activity, True)
                else:
                    tables = table_names(conn)
                    plan, missing, other_activity = plan_cleanup(conn, tables)
                    print_plan(plan, missing, other_activity, args.apply)
                if args.apply:
                    if not plan:
                        print("没有需要删除的白名单项目。")
                    else:
                        execute_cleanup(conn, preflight_tables or table_names(conn), plan)
                        print("清理事务已提交。")
            return rc
        finally:
            conn.close()
    except (MaintenanceError, sqlite3.Error, OSError) as exc:
        print(f"失败：{safe_sqlite_error(exc)}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
