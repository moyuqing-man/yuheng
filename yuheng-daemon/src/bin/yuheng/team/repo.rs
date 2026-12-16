//! 团队表结构与会话无关的读写：只碰 SQL，不做业务判断。
//!
//! 表定义对应 `docs/team/PLAN_v1.md` §15 与 `PLAN_v2.md` §12；
//! 全部 `CREATE TABLE IF NOT EXISTS`，重复调用安全。

use crate::db::Conn;
use yuheng_daemon::json::Json;

use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

pub fn open() -> Result<Conn, ToolError> {
    let c = Conn::open().map_err(|e| err("db", e))?;
    // 首次建表可能与另一个进程同时抢 WAL 写锁，失败重试几次再判死。
    let mut last = String::new();
    for attempt in 0..4 {
        match ensure_schema(&c).and_then(|_| seed_slots(&c)) {
            Ok(()) => return Ok(c),
            Err(e) => {
                last = e.message;
                if attempt < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
            }
        }
    }
    Err(err("db", last))
}

pub fn ensure_schema(c: &Conn) -> Result<(), ToolError> {
    c.exec(
        r#"CREATE TABLE IF NOT EXISTS team_agents(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_slug TEXT NOT NULL, agent_id TEXT NOT NULL, name TEXT NOT NULL,
  role_title TEXT NOT NULL DEFAULT '', name_source TEXT NOT NULL DEFAULT 'self',
  avatar_path TEXT NOT NULL DEFAULT '', model_route_id INTEGER NOT NULL DEFAULT 0,
  capabilities TEXT NOT NULL DEFAULT '{}', status TEXT NOT NULL DEFAULT 'active',
  created_at REAL NOT NULL, updated_at REAL NOT NULL,
  UNIQUE(project_slug, agent_id)
);
CREATE TABLE IF NOT EXISTS team_slots(
  slot_key TEXT PRIMARY KEY, title TEXT NOT NULL, concurrency INTEGER NOT NULL DEFAULT 1,
  can_write INTEGER NOT NULL DEFAULT 0, need TEXT NOT NULL DEFAULT '{}'
);
CREATE TABLE IF NOT EXISTS team_assignments(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, agent_id TEXT NOT NULL,
  slot_key TEXT NOT NULL, from_ts REAL NOT NULL, to_ts REAL NOT NULL DEFAULT 0,
  reason TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL DEFAULT 'assign'
);
CREATE INDEX IF NOT EXISTS idx_team_assign ON team_assignments(project_slug, agent_id, to_ts);
CREATE TABLE IF NOT EXISTS events_index(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, event_id TEXT NOT NULL,
  kind TEXT NOT NULL, source_type TEXT NOT NULL, source_ref TEXT NOT NULL DEFAULT '',
  priority TEXT NOT NULL DEFAULT 'p2', status TEXT NOT NULL DEFAULT 'new',
  path TEXT NOT NULL, dedupe_key TEXT NOT NULL, received_at REAL NOT NULL,
  closed_at REAL NOT NULL DEFAULT 0, cycle_id TEXT NOT NULL DEFAULT '',
  UNIQUE(project_slug, event_id)
);
CREATE INDEX IF NOT EXISTS idx_events_dedupe ON events_index(project_slug, dedupe_key, received_at);
CREATE TABLE IF NOT EXISTS msg_index(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, msg_id TEXT NOT NULL,
  room TEXT NOT NULL, at REAL NOT NULL, sender TEXT NOT NULL, role TEXT NOT NULL DEFAULT '',
  refs TEXT NOT NULL DEFAULT '[]',
  UNIQUE(project_slug, msg_id)
);
CREATE TABLE IF NOT EXISTS cycles(
  cycle_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL, event_id TEXT NOT NULL,
  goal_id TEXT NOT NULL DEFAULT '', state TEXT NOT NULL DEFAULT 'running',
  opened_at REAL NOT NULL, closed_at REAL NOT NULL DEFAULT 0, tokens INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS tasks(
  task_id TEXT PRIMARY KEY, cycle_id TEXT NOT NULL, agent_id TEXT NOT NULL,
  slot_key TEXT NOT NULL, goal TEXT NOT NULL, acceptance TEXT NOT NULL DEFAULT '',
  state TEXT NOT NULL DEFAULT 'open', attempts INTEGER NOT NULL DEFAULT 0,
  tokens INTEGER NOT NULL DEFAULT 0, created_at REAL NOT NULL, done_at REAL NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS opinions(
  id INTEGER PRIMARY KEY AUTOINCREMENT, cycle_id TEXT NOT NULL, question_id TEXT NOT NULL,
  agent_id TEXT NOT NULL, slot_key TEXT NOT NULL DEFAULT '', stance TEXT NOT NULL,
  text TEXT NOT NULL, confidence REAL NOT NULL DEFAULT 0.5, adopted INTEGER NOT NULL DEFAULT 0, ts REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS decisions(
  decision_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL, cycle_id TEXT NOT NULL DEFAULT '',
  question TEXT NOT NULL, options TEXT NOT NULL, opinions TEXT NOT NULL DEFAULT '[]',
  planner_opinion TEXT NOT NULL DEFAULT '', disagreement TEXT NOT NULL DEFAULT '',
  default_opt TEXT NOT NULL DEFAULT '', due_at REAL NOT NULL DEFAULT 0,
  decision_key TEXT NOT NULL, auto_replay INTEGER NOT NULL DEFAULT 0,
  state TEXT NOT NULL DEFAULT 'pending', decided_by TEXT NOT NULL DEFAULT '',
  decided_opt TEXT NOT NULL DEFAULT '', decided_at REAL NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS decision_patterns(
  decision_key TEXT NOT NULL, option_id TEXT NOT NULL, hits INTEGER NOT NULL DEFAULT 0,
  last_at REAL NOT NULL DEFAULT 0, PRIMARY KEY(decision_key, option_id)
);
CREATE TABLE IF NOT EXISTS standing_orders(
  id INTEGER PRIMARY KEY AUTOINCREMENT, decision_key TEXT NOT NULL UNIQUE,
  option_id TEXT NOT NULL, note TEXT NOT NULL DEFAULT '', created_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS schedules(
  job_id TEXT PRIMARY KEY, project_slug TEXT NOT NULL, name TEXT NOT NULL, expr TEXT NOT NULL,
  tool TEXT NOT NULL, args TEXT NOT NULL DEFAULT '{}', enabled INTEGER NOT NULL DEFAULT 1,
  last_run_at REAL NOT NULL DEFAULT 0, next_run_at REAL NOT NULL DEFAULT 0,
  fail_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS channels(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL, kind TEXT NOT NULL,
  label TEXT NOT NULL, target TEXT NOT NULL DEFAULT '', secret_ref TEXT NOT NULL DEFAULT '',
  caps TEXT NOT NULL DEFAULT '{}', enabled INTEGER NOT NULL DEFAULT 1,
  last_ok_at REAL NOT NULL DEFAULT 0, fail_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS channel_outbox(
  id INTEGER PRIMARY KEY AUTOINCREMENT, decision_id TEXT NOT NULL, channel_id INTEGER NOT NULL,
  state TEXT NOT NULL DEFAULT 'pending', retry INTEGER NOT NULL DEFAULT 0,
  next_at REAL NOT NULL DEFAULT 0, error TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS thread_links(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  project_slug TEXT NOT NULL, chat_id TEXT NOT NULL, msg_id TEXT NOT NULL,
  target_type TEXT NOT NULL, target_id TEXT NOT NULL,
  feature TEXT NOT NULL, score REAL NOT NULL, decision TEXT NOT NULL, ts REAL NOT NULL
);"#,
    )
    .map_err(|e| err("db", e))
}

/// 内置岗位先验：新工作区一启动就有可派的活。
pub fn seed_slots(c: &Conn) -> Result<(), ToolError> {
    let rows: [(&str, &str, i64, i64, &str); 6] = [
        ("planner", "主策划", 1, 1, r#"{"search":0.3,"verify":0.4,"build":0.3}"#),
        ("search", "搜索", 2, 0, r#"{"search":0.9,"verify":0.3}"#),
        ("verify", "核对", 2, 0, r#"{"verify":0.9,"search":0.3}"#),
        ("build", "苦力", 1, 1, r#"{"build":0.9,"verify":0.2}"#),
        ("model", "建模", 1, 1, r#"{"model":0.9,"build":0.4}"#),
        ("doc", "文档", 2, 0, r#"{"doc":0.9,"verify":0.3}"#),
    ];
    for (key, title, conc, wr, need) in rows {
        let conc_s = conc.to_string();
        let wr_s = wr.to_string();
        c.exec_params(
            "INSERT OR IGNORE INTO team_slots(slot_key,title,concurrency,can_write,need) VALUES(?,?,?,?,?);",
            &[Some(key), Some(title), Some(&conc_s), Some(&wr_s), Some(need)],
        )
        .map_err(|e| err("db", e))?;
    }
    Ok(())
}

/// 当前生效的工作区 slug（团队数据按工作区隔离）。
pub fn project_slug() -> String {
    crate::store::active_project()
        .ok()
        .flatten()
        .map(|p| p.slug)
        .unwrap_or_else(|| "workspace".to_string())
}

fn cell(r: &[Option<String>], i: usize) -> String {
    r.get(i).cloned().flatten().unwrap_or_default()
}

fn num(r: &[Option<String>], i: usize) -> f64 {
    cell(r, i).parse().unwrap_or(0.0)
}

/* ------------------------------- 身份 ------------------------------- */

pub fn insert_agent(
    c: &Conn,
    project: &str,
    agent_id: &str,
    name: &str,
    role_title: &str,
    name_source: &str,
    avatar: &str,
    model_route_id: i64,
    capabilities: &str,
) -> Result<(), ToolError> {
    let now = crate::team::now_ts();
    let ts = format!("{}", now);
    let rid = model_route_id.to_string();
    c.exec_params(
        "INSERT INTO team_agents(project_slug,agent_id,name,role_title,name_source,avatar_path,model_route_id,capabilities,status,created_at,updated_at)
         VALUES(?,?,?,?,?,?,?,?,'active',?,?);",
        &[
            Some(project),
            Some(agent_id),
            Some(name),
            Some(role_title),
            Some(name_source),
            Some(avatar),
            Some(rid.as_str()),
            Some(capabilities),
            Some(ts.as_str()),
            Some(ts.as_str()),
        ],
    )
    .map_err(|e| err("db", e))
}

pub fn agents(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT a.agent_id,a.name,a.role_title,a.name_source,a.avatar_path,a.model_route_id,
                    a.capabilities,a.status,a.created_at,
                    IFNULL((SELECT x.slot_key FROM team_assignments x
                            WHERE x.project_slug=a.project_slug AND x.agent_id=a.agent_id AND x.to_ts=0
                            ORDER BY x.id DESC LIMIT 1),'') AS slot
             FROM team_agents a WHERE a.project_slug=? ORDER BY a.id ASC;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.iter().map(|r| agent_json(r)).collect())
}

fn agent_json(r: &[Option<String>]) -> Json {
    let mut o = Json::obj();
    let id = cell(r, 0);
    o.set("agent_id", Json::Str(id.clone()));
    o.set("name", Json::Str(cell(r, 1)));
    o.set("role_title", Json::Str(cell(r, 2)));
    o.set("name_source", Json::Str(cell(r, 3)));
    o.set("avatar", Json::Str(cell(r, 4)));
    o.set("model_route_id", Json::Num(num(r, 5)));
    let caps = cell(r, 6);
    match yuheng_daemon::json::parse(&caps) {
        Ok(v) => {
            o.set("capabilities", v);
        }
        Err(_) => {
            o.set("capabilities", Json::obj());
        }
    }
    o.set("status", Json::Str(cell(r, 7)));
    o.set("created_at", Json::Num(num(r, 8)));
    let slot = cell(r, 9);
    o.set("slot", Json::Str(slot.clone()));
    // 显示名按 PLAN_v1 §6.1：昵称 · 职务
    let name = cell(r, 1);
    let role = cell(r, 2);
    let display = if role.is_empty() {
        name
    } else {
        format!("{} · {}", name, role)
    };
    o.set("display", Json::Str(display));
    o
}

pub fn agent(c: &Conn, project: &str, agent_id: &str) -> Result<Option<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT a.agent_id,a.name,a.role_title,a.name_source,a.avatar_path,a.model_route_id,
                    a.capabilities,a.status,a.created_at,
                    IFNULL((SELECT x.slot_key FROM team_assignments x
                            WHERE x.project_slug=a.project_slug AND x.agent_id=a.agent_id AND x.to_ts=0
                            ORDER BY x.id DESC LIMIT 1),'') AS slot
             FROM team_agents a WHERE a.project_slug=? AND a.agent_id=? LIMIT 1;",
            &[Some(project), Some(agent_id)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.first().map(|r| agent_json(r)))
}

pub fn current_slot(c: &Conn, project: &str, agent_id: &str) -> Result<String, ToolError> {
    let rows = c
        .query(
            "SELECT slot_key FROM team_assignments
             WHERE project_slug=? AND agent_id=? AND to_ts=0 ORDER BY id DESC LIMIT 1;",
            &[Some(project), Some(agent_id)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.first().map(|r| cell(r, 0)).unwrap_or_default())
}

pub fn agent_by_slot(c: &Conn, project: &str, slot: &str) -> Result<Option<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT a.agent_id FROM team_agents a
             JOIN team_assignments x ON x.project_slug=a.project_slug AND x.agent_id=a.agent_id AND x.to_ts=0
             WHERE a.project_slug=? AND a.status='active' AND x.slot_key=?
             ORDER BY x.id DESC LIMIT 1;",
            &[Some(project), Some(slot)],
        )
        .map_err(|e| err("db", e))?;
    match rows.first().map(|r| cell(r, 0)) {
        Some(id) if !id.is_empty() => agent(c, project, &id),
        _ => Ok(None),
    }
}

pub fn slots(c: &Conn) -> Result<Json, ToolError> {
    let rows = c
        .query(
            "SELECT slot_key,title,concurrency,can_write,need FROM team_slots ORDER BY rowid ASC;",
            &[],
        )
        .map_err(|e| err("db", e))?;
    let mut list = Vec::new();
    for r in &rows {
        let mut o = Json::obj();
        o.set("slot_key", Json::Str(cell(r, 0)));
        o.set("title", Json::Str(cell(r, 1)));
        o.set("concurrency", Json::Num(num(r, 2)));
        o.set("can_write", Json::Bool(num(r, 3) > 0.0));
        match yuheng_daemon::json::parse(&cell(r, 4)) {
            Ok(v) => {
                o.set("need", v);
            }
            Err(_) => {
                o.set("need", Json::obj());
            }
        }
        list.push(o);
    }
    Ok(Json::Arr(list))
}

pub fn slot_exists(c: &Conn, slot: &str) -> Result<bool, ToolError> {
    let rows = c
        .query("SELECT slot_key FROM team_slots WHERE slot_key=? LIMIT 1;", &[Some(slot)])
        .map_err(|e| err("db", e))?;
    Ok(!rows.is_empty())
}

/// 调岗：先关掉旧的（to_ts=0 → now），再插一条新的，形成可回看的履历。
pub fn assign_slot(
    c: &Conn,
    project: &str,
    agent_id: &str,
    slot: &str,
    reason: &str,
) -> Result<(), ToolError> {
    let now = format!("{}", crate::team::now_ts());
    c.exec_params(
        "UPDATE team_assignments SET to_ts=? WHERE project_slug=? AND agent_id=? AND to_ts=0;",
        &[Some(now.as_str()), Some(project), Some(agent_id)],
    )
    .map_err(|e| err("db", e))?;
    c.exec_params(
        "INSERT INTO team_assignments(project_slug,agent_id,slot_key,from_ts,to_ts,reason,kind)
         VALUES(?,?,?,?,0,?,'assign');",
        &[
            Some(project),
            Some(agent_id),
            Some(slot),
            Some(now.as_str()),
            Some(reason),
        ],
    )
    .map_err(|e| err("db", e))?;
    let title = slot_title(c, slot)?;
    c.exec_params(
        "UPDATE team_agents SET role_title=?, updated_at=? WHERE project_slug=? AND agent_id=?;",
        &[
            Some(title.as_str()),
            Some(now.as_str()),
            Some(project),
            Some(agent_id),
        ],
    )
    .map_err(|e| err("db", e))
}

pub fn slot_title(c: &Conn, slot: &str) -> Result<String, ToolError> {
    let rows = c
        .query("SELECT title FROM team_slots WHERE slot_key=? LIMIT 1;", &[Some(slot)])
        .map_err(|e| err("db", e))?;
    Ok(rows.first().map(|r| cell(r, 0)).unwrap_or_else(|| slot.to_string()))
}

pub fn assignments(c: &Conn, project: &str, agent_id: &str, limit: usize) -> Result<Json, ToolError> {
    let lim = limit.to_string();
    let rows = c
        .query(
            "SELECT slot_key,from_ts,to_ts,reason,kind FROM team_assignments
             WHERE project_slug=? AND agent_id=? ORDER BY from_ts DESC LIMIT ?;",
            &[Some(project), Some(agent_id), Some(lim.as_str())],
        )
        .map_err(|e| err("db", e))?;
    let mut list = Vec::new();
    for r in &rows {
        let mut o = Json::obj();
        o.set("slot_key", Json::Str(cell(r, 0)));
        o.set("from_at", Json::Num(num(r, 1)));
        o.set("to_at", Json::Num(num(r, 2)));
        o.set("reason", Json::Str(cell(r, 3)));
        o.set("kind", Json::Str(cell(r, 4)));
        o.set("active", Json::Bool(num(r, 2) <= 0.0));
        list.push(o);
    }
    Ok(Json::Arr(list))
}

/* ------------------------------- 事件 ------------------------------- */

pub fn insert_event(c: &Conn, project: &str, ev: &Json, path: &str) -> Result<(), ToolError> {
    let g = |k: &str| {
        ev.get(k)
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string()
    };
    let ev_id = g("id");
    let kind = g("kind");
    let priority = g("priority");
    let status = g("status");
    let dedupe_key = g("dedupe_key");
    let cycle_id = g("cycle_id");
    let source_type = ev
        .get("source")
        .and_then(|x| x.get("type"))
        .and_then(|x| x.as_str())
        .unwrap_or("unknown")
        .to_string();
    let source_ref = ev
        .get("source")
        .and_then(|x| x.get("ref"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let now = crate::team::now_ts();
    let ts = format!("{}", now);
    let closed = if matches!(status.as_str(), "done" | "dropped" | "escalated") {
        ts.clone()
    } else {
        "0".to_string()
    };
    c.exec_params(
        "INSERT OR REPLACE INTO events_index(project_slug,event_id,kind,source_type,source_ref,priority,status,path,dedupe_key,received_at,closed_at,cycle_id)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?);",
        &[
            Some(project),
            Some(ev_id.as_str()),
            Some(kind.as_str()),
            Some(source_type.as_str()),
            Some(source_ref.as_str()),
            Some(priority.as_str()),
            Some(status.as_str()),
            Some(path),
            Some(dedupe_key.as_str()),
            Some(ts.as_str()),
            Some(closed.as_str()),
            Some(cycle_id.as_str()),
        ],
    )
    .map_err(|e| err("db", e))
}

pub fn event_path(c: &Conn, project: &str, event_id: &str) -> Result<String, ToolError> {
    let rows = c
        .query(
            "SELECT path FROM events_index WHERE project_slug=? AND event_id=? LIMIT 1;",
            &[Some(project), Some(event_id)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.first().map(|r| cell(r, 0)).unwrap_or_default())
}

pub fn dedupe_count(c: &Conn, project: &str, key: &str, since: f64) -> Result<i64, ToolError> {
    let since_s = format!("{}", since);
    let rows = c
        .query(
            "SELECT COUNT(*) FROM events_index
             WHERE project_slug=? AND dedupe_key=? AND received_at>=? AND status<>'dropped';",
            &[Some(project), Some(key), Some(since_s.as_str())],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.first().map(|r| num(r, 0) as i64).unwrap_or(0))
}

pub fn last_dedupe(c: &Conn, project: &str, key: &str, since: f64) -> Result<String, ToolError> {
    let since_s = format!("{}", since);
    let rows = c
        .query(
            "SELECT event_id FROM events_index
             WHERE project_slug=? AND dedupe_key=? AND received_at>=? AND status<>'dropped'
             ORDER BY id DESC LIMIT 1;",
            &[Some(project), Some(key), Some(since_s.as_str())],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.first().map(|r| cell(r, 0)).unwrap_or_default())
}

pub fn set_event_status(
    c: &Conn,
    project: &str,
    event_id: &str,
    status: &str,
    cycle: &str,
) -> Result<(), ToolError> {
    let now = format!("{}", crate::team::now_ts());
    let closed = if matches!(status, "done" | "dropped" | "escalated") {
        now.clone()
    } else {
        "0".to_string()
    };
    c.exec_params(
        "UPDATE events_index SET status=?, closed_at=?, cycle_id=CASE WHEN ?='' THEN cycle_id ELSE ? END
         WHERE project_slug=? AND event_id=?;",
        &[
            Some(status),
            Some(closed.as_str()),
            Some(cycle),
            Some(cycle),
            Some(project),
            Some(event_id),
        ],
    )
    .map_err(|e| err("db", e))
}

pub fn events(
    c: &Conn,
    project: &str,
    kind: &str,
    status: &str,
    limit: usize,
) -> Result<Json, ToolError> {
    let mut sql = String::from(
        "SELECT event_id,kind,source_type,source_ref,priority,status,path,received_at,closed_at,dedupe_key
         FROM events_index WHERE project_slug=?",
    );
    if !kind.is_empty() {
        sql.push_str(" AND kind=?");
    }
    if !status.is_empty() {
        sql.push_str(" AND status=?");
    }
    sql.push_str(" ORDER BY id DESC LIMIT ?;");
    let lim = limit.to_string();
    let mut params: Vec<Option<&str>> = vec![Some(project)];
    if !kind.is_empty() {
        params.push(Some(kind));
    }
    if !status.is_empty() {
        params.push(Some(status));
    }
    params.push(Some(lim.as_str()));
    let rows = c.query(&sql, &params).map_err(|e| err("db", e))?;
    let mut list = Vec::new();
    for r in &rows {
        let mut o = Json::obj();
        o.set("event_id", Json::Str(cell(r, 0)));
        o.set("kind", Json::Str(cell(r, 1)));
        o.set("source_type", Json::Str(cell(r, 2)));
        o.set("source_ref", Json::Str(cell(r, 3)));
        o.set("priority", Json::Str(cell(r, 4)));
        o.set("status", Json::Str(cell(r, 5)));
        o.set("path", Json::Str(cell(r, 6)));
        o.set("received_at", Json::Num(num(r, 7)));
        o.set("closed_at", Json::Num(num(r, 8)));
        o.set("dedupe_key", Json::Str(cell(r, 9)));
        list.push(o);
    }
    let mut out = Json::obj();
    out.set("count", Json::Num(list.len() as f64));
    out.set("events", Json::Arr(list));
    Ok(out)
}

/* ------------------------------- 消息 ------------------------------- */

/// 消息真源是 JSONL，这里只留索引供统计与回放（PLAN_v1 §7.1）。
pub fn insert_msg(
    c: &Conn,
    project: &str,
    msg_id: &str,
    room: &str,
    at: f64,
    sender: &str,
    role: &str,
    refs: &str,
) -> Result<(), ToolError> {
    let ts = format!("{}", at);
    c.exec_params(
        "INSERT OR REPLACE INTO msg_index(project_slug,msg_id,room,at,sender,role,refs)
         VALUES(?,?,?,?,?,?,?);",
        &[
            Some(project),
            Some(msg_id),
            Some(room),
            Some(ts.as_str()),
            Some(sender),
            Some(role),
            Some(refs),
        ],
    )
    .map_err(|e| err("db", e))
}

pub fn event_status_counts(c: &Conn, project: &str) -> Result<Json, ToolError> {
    let rows = c
        .query(
            "SELECT status,COUNT(*) FROM events_index WHERE project_slug=? GROUP BY status;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    let mut o = Json::obj();
    for r in &rows {
        o.set(&cell(r, 0), Json::Num(num(r, 1)));
    }
    Ok(o)
}

/* ------------------------------- 周期与任务 ------------------------------- */

pub fn insert_cycle(
    c: &Conn,
    project: &str,
    cycle_id: &str,
    event_id: &str,
    goal_id: &str,
) -> Result<(), ToolError> {
    let now = format!("{}", crate::team::now_ts());
    c.exec_params(
        "INSERT OR REPLACE INTO cycles(cycle_id,project_slug,event_id,goal_id,state,opened_at,closed_at,tokens)
         VALUES(?,?,?,?,'running',?,0,0);",
        &[
            Some(cycle_id),
            Some(project),
            Some(event_id),
            Some(goal_id),
            Some(now.as_str()),
        ],
    )
    .map_err(|e| err("db", e))
}

pub fn close_cycle(c: &Conn, cycle_id: &str, state: &str) -> Result<(), ToolError> {
    let now = format!("{}", crate::team::now_ts());
    c.exec_params(
        "UPDATE cycles SET state=?, closed_at=? WHERE cycle_id=?;",
        &[Some(state), Some(now.as_str()), Some(cycle_id)],
    )
    .map_err(|e| err("db", e))
}

/// 正在跑的 cycle（PLAN_v1 §8：同一时刻只允许 1 个）。
pub fn running_cycles(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT cycle_id,event_id,opened_at FROM cycles
             WHERE project_slug=? AND state='running' ORDER BY opened_at ASC;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("cycle_id", Json::Str(cell(r, 0)));
            o.set("event_id", Json::Str(cell(r, 1)));
            o.set("opened_at", Json::Num(num(r, 2)));
            o
        })
        .collect())
}

fn task_json(r: &[Option<String>]) -> Json {
    let mut o = Json::obj();
    o.set("task_id", Json::Str(cell(r, 0)));
    o.set("cycle_id", Json::Str(cell(r, 1)));
    o.set("agent_id", Json::Str(cell(r, 2)));
    o.set("slot_key", Json::Str(cell(r, 3)));
    o.set("goal", Json::Str(cell(r, 4)));
    o.set("acceptance", Json::Str(cell(r, 5)));
    o.set("state", Json::Str(cell(r, 6)));
    o.set("attempts", Json::Num(num(r, 7)));
    o.set("tokens", Json::Num(num(r, 8)));
    o.set("created_at", Json::Num(num(r, 9)));
    o.set("done_at", Json::Num(num(r, 10)));
    o
}

pub fn insert_task(
    c: &Conn,
    task_id: &str,
    cycle_id: &str,
    agent_id: &str,
    slot_key: &str,
    goal: &str,
    acceptance: &str,
    state: &str,
) -> Result<(), ToolError> {
    let now = format!("{}", crate::team::now_ts());
    c.exec_params(
        "INSERT OR REPLACE INTO tasks(task_id,cycle_id,agent_id,slot_key,goal,acceptance,state,attempts,tokens,created_at,done_at)
         VALUES(?,?,?,?,?,?,?,0,0,?,0);",
        &[
            Some(task_id),
            Some(cycle_id),
            Some(agent_id),
            Some(slot_key),
            Some(goal),
            Some(acceptance),
            Some(state),
            Some(now.as_str()),
        ],
    )
    .map_err(|e| err("db", e))
}

pub fn set_task_state(c: &Conn, task_id: &str, state: &str) -> Result<(), ToolError> {
    let now = format!("{}", crate::team::now_ts());
    let done = if matches!(state, "done" | "failed" | "dropped") {
        now.clone()
    } else {
        "0".to_string()
    };
    c.exec_params(
        "UPDATE tasks SET state=?, attempts=attempts+1, done_at=? WHERE task_id=?;",
        &[Some(state), Some(done.as_str()), Some(task_id)],
    )
    .map_err(|e| err("db", e))
}

pub fn task(c: &Conn, task_id: &str) -> Result<Option<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT task_id,cycle_id,agent_id,slot_key,goal,acceptance,state,attempts,tokens,created_at,done_at
             FROM tasks WHERE task_id=? LIMIT 1;",
            &[Some(task_id)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.first().map(|r| task_json(r)))
}

pub fn cycle_tasks(c: &Conn, cycle_id: &str) -> Result<Json, ToolError> {
    let rows = c
        .query(
            "SELECT task_id,cycle_id,agent_id,slot_key,goal,acceptance,state,attempts,tokens,created_at,done_at
             FROM tasks WHERE cycle_id=? ORDER BY created_at ASC;",
            &[Some(cycle_id)],
        )
        .map_err(|e| err("db", e))?;
    let list: Vec<Json> = rows.iter().map(|r| task_json(r)).collect();
    let mut o = Json::obj();
    o.set("count", Json::Num(list.len() as f64));
    o.set("tasks", Json::Arr(list));
    Ok(o)
}

/// 派活打分用：该 agent 手上未完成的任务数。
pub fn open_tasks(c: &Conn, agent_id: &str) -> Result<i64, ToolError> {
    let rows = c
        .query(
            "SELECT COUNT(*) FROM tasks WHERE agent_id=? AND state IN ('open','assigned');",
            &[Some(agent_id)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.first().map(|r| num(r, 0) as i64).unwrap_or(0))
}

pub fn failed_tasks(c: &Conn, agent_id: &str) -> Result<i64, ToolError> {
    let rows = c
        .query(
            "SELECT COUNT(*) FROM tasks WHERE agent_id=? AND state='failed';",
            &[Some(agent_id)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.first().map(|r| num(r, 0) as i64).unwrap_or(0))
}

pub fn recent_cycles(c: &Conn, project: &str, limit: usize) -> Result<Json, ToolError> {
    let lim = limit.to_string();
    let rows = c
        .query(
            "SELECT c.cycle_id,c.event_id,c.goal_id,c.state,c.opened_at,c.closed_at,c.tokens,
                    (SELECT COUNT(*) FROM tasks t WHERE t.cycle_id=c.cycle_id),
                    (SELECT COUNT(*) FROM tasks t WHERE t.cycle_id=c.cycle_id AND t.state='done')
             FROM cycles c WHERE c.project_slug=? ORDER BY c.opened_at DESC LIMIT ?;",
            &[Some(project), Some(lim.as_str())],
        )
        .map_err(|e| err("db", e))?;
    let mut list = Vec::new();
    for r in &rows {
        let mut o = Json::obj();
        o.set("cycle_id", Json::Str(cell(r, 0)));
        o.set("event_id", Json::Str(cell(r, 1)));
        o.set("goal_id", Json::Str(cell(r, 2)));
        o.set("state", Json::Str(cell(r, 3)));
        o.set("opened_at", Json::Num(num(r, 4)));
        o.set("closed_at", Json::Num(num(r, 5)));
        o.set("tokens", Json::Num(num(r, 6)));
        o.set("tasks", Json::Num(num(r, 7)));
        o.set("done", Json::Num(num(r, 8)));
        list.push(o);
    }
    let mut out = Json::obj();
    out.set("count", Json::Num(list.len() as f64));
    out.set("cycles", Json::Arr(list));
    Ok(out)
}

pub fn recent_decisions(c: &Conn, project: &str, limit: usize) -> Result<Json, ToolError> {
    let lim = limit.to_string();
    let rows = c
        .query(
            "SELECT decision_id,question,default_opt,state,decided_opt,due_at
             FROM decisions WHERE project_slug=? ORDER BY rowid DESC LIMIT ?;",
            &[Some(project), Some(lim.as_str())],
        )
        .map_err(|e| err("db", e))?;
    let mut list = Vec::new();
    for r in &rows {
        let mut o = Json::obj();
        o.set("decision_id", Json::Str(cell(r, 0)));
        o.set("question", Json::Str(cell(r, 1)));
        o.set("default", Json::Str(cell(r, 2)));
        o.set("state", Json::Str(cell(r, 3)));
        o.set("decided_opt", Json::Str(cell(r, 4)));
        o.set("due_at", Json::Num(num(r, 5)));
        list.push(o);
    }
    Ok(Json::Arr(list))
}

pub fn insert_opinion(
    c: &Conn,
    cycle_id: &str,
    question_id: &str,
    agent_id: &str,
    slot_key: &str,
    stance: &str,
    text: &str,
    confidence: f64,
) -> Result<(), ToolError> {
    let ts = format!("{}", crate::team::now_ts());
    let conf = format!("{}", confidence);
    c.exec_params(
        "INSERT INTO opinions(cycle_id,question_id,agent_id,slot_key,stance,text,confidence,adopted,ts)
         VALUES(?,?,?,?,?,?,?,0,?);",
        &[
            Some(cycle_id),
            Some(question_id),
            Some(agent_id),
            Some(slot_key),
            Some(stance),
            Some(text),
            Some(conf.as_str()),
            Some(ts.as_str()),
        ],
    )
    .map_err(|e| err("db", e))
}

pub fn task_state_counts(c: &Conn) -> Result<Json, ToolError> {
    let rows = c
        .query("SELECT state,COUNT(*) FROM tasks GROUP BY state;", &[])
        .map_err(|e| err("db", e))?;
    let mut o = Json::obj();
    for r in &rows {
        o.set(&cell(r, 0), Json::Num(num(r, 1)));
    }
    Ok(o)
}

/* ------------------------------ 决定卡 ------------------------------ */

pub fn insert_decision(c: &Conn, project: &str, card: &Json) -> Result<(), ToolError> {
    let id = crate::team::truncate_chars(&crate::team::safe_seg(&s_of(card, "id")), 64);
    let options = card
        .get("options")
        .map(|x| x.to_compact())
        .unwrap_or_else(|| "[]".to_string());
    let opinions = card
        .get("opinions")
        .map(|x| x.to_compact())
        .unwrap_or_else(|| "[]".to_string());
    let auto = if card.get("auto_replay").and_then(|x| x.as_bool()).unwrap_or(false) {
        "1"
    } else {
        "0"
    };
    let due = card
        .get("due_at")
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0);
    let due_s = format!("{}", due);
    let decided_at = card
        .get("decided_at")
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0);
    let decided_s = format!("{}", decided_at);
    c.exec_params(
        "INSERT INTO decisions(decision_id,project_slug,cycle_id,question,options,opinions,
            planner_opinion,disagreement,default_opt,due_at,decision_key,auto_replay,state,
            decided_by,decided_opt,decided_at)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?);",
        &[
            Some(id.as_str()),
            Some(project),
            Some(s_of(card, "cycle_id").as_str()),
            Some(s_of(card, "question").as_str()),
            Some(options.as_str()),
            Some(opinions.as_str()),
            Some(s_of(card, "planner_opinion").as_str()),
            Some(s_of(card, "disagreement").as_str()),
            Some(s_of(card, "default").as_str()),
            Some(due_s.as_str()),
            Some(s_of(card, "decision_key").as_str()),
            Some(auto),
            Some(s_of(card, "state").as_str()),
            Some(s_of(card, "decided_by").as_str()),
            Some(s_of(card, "decided_opt").as_str()),
            Some(decided_s.as_str()),
        ],
    )
    .map_err(|e| err("db", e))
}

fn s_of(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

pub fn set_decision_state(
    c: &Conn,
    decision_id: &str,
    state: &str,
    decided_by: &str,
    decided_opt: &str,
) -> Result<(), ToolError> {
    let ts = format!("{}", crate::team::now_ts());
    c.exec_params(
        "UPDATE decisions SET state=?,decided_by=?,decided_opt=?,decided_at=? WHERE decision_id=?;",
        &[
            Some(state),
            Some(decided_by),
            Some(decided_opt),
            Some(ts.as_str()),
            Some(decision_id),
        ],
    )
    .map_err(|e| err("db", e))
}

/// 过期的待决卡：到点仍未裁决，标 expired，不再占待决列。
pub fn expire_decisions(c: &Conn, project: &str, now: f64) -> Result<(), ToolError> {
    let now_s = format!("{}", now);
    c.exec_params(
        "UPDATE decisions SET state='expired'
         WHERE project_slug=? AND state='pending' AND due_at>0 AND due_at<?;",
        &[Some(project), Some(now_s.as_str())],
    )
    .map_err(|e| err("db", e))
}

pub fn decisions(
    c: &Conn,
    project: &str,
    state: &str,
    limit: usize,
) -> Result<Vec<Json>, ToolError> {
    let lim = limit.to_string();
    let sql = if state.is_empty() {
        "SELECT decision_id,cycle_id,question,options,opinions,planner_opinion,disagreement,
                default_opt,due_at,decision_key,auto_replay,state,decided_by,decided_opt,decided_at
         FROM decisions WHERE project_slug=? ORDER BY rowid DESC LIMIT ?;"
    } else {
        "SELECT decision_id,cycle_id,question,options,opinions,planner_opinion,disagreement,
                default_opt,due_at,decision_key,auto_replay,state,decided_by,decided_opt,decided_at
         FROM decisions WHERE project_slug=? AND state=? ORDER BY rowid DESC LIMIT ?;"
    };
    let rows = if state.is_empty() {
        c.query(sql, &[Some(project), Some(lim.as_str())])
    } else {
        c.query(sql, &[Some(project), Some(state), Some(lim.as_str())])
    }
    .map_err(|e| err("db", e))?;
    let mut out = Vec::new();
    for r in &rows {
        let mut o = Json::obj();
        o.set("decision_id", Json::Str(cell(r, 0)));
        o.set("cycle_id", Json::Str(cell(r, 1)));
        o.set("question", Json::Str(cell(r, 2)));
        o.set("options", parse_or_empty(&cell(r, 3)));
        o.set("opinions", parse_or_empty(&cell(r, 4)));
        o.set("planner_opinion", Json::Str(cell(r, 5)));
        o.set("disagreement", Json::Str(cell(r, 6)));
        o.set("default", Json::Str(cell(r, 7)));
        o.set("due_at", Json::Num(num(r, 8)));
        o.set("decision_key", Json::Str(cell(r, 9)));
        o.set("auto_replay", Json::Bool(num(r, 10) > 0.0));
        o.set("state", Json::Str(cell(r, 11)));
        o.set("decided_by", Json::Str(cell(r, 12)));
        o.set("decided_opt", Json::Str(cell(r, 13)));
        o.set("decided_at", Json::Num(num(r, 14)));
        out.push(o);
    }
    Ok(out)
}

fn parse_or_empty(raw: &str) -> Json {
    if raw.trim().is_empty() {
        return Json::Arr(Vec::new());
    }
    yuheng_daemon::json::parse(raw).unwrap_or_else(|_| Json::Arr(Vec::new()))
}

/// 同一 decision_key 的历史选择次数与「上次选择」——3 次规则的数据源。
pub fn pattern_stats(c: &Conn, key: &str) -> Result<(i64, String), ToolError> {
    let rows = c
        .query(
            "SELECT IFNULL(SUM(hits),0) FROM decision_patterns WHERE decision_key=?;",
            &[Some(key)],
        )
        .map_err(|e| err("db", e))?;
    let total = rows.first().map(|r| num(r, 0) as i64).unwrap_or(0);
    let rows = c
        .query(
            "SELECT option_id FROM decision_patterns WHERE decision_key=? AND hits>0
             ORDER BY last_at DESC, option_id ASC LIMIT 1;",
            &[Some(key)],
        )
        .map_err(|e| err("db", e))?;
    Ok((total, rows.first().map(|r| cell(r, 0)).unwrap_or_default()))
}

pub fn bump_pattern(c: &Conn, key: &str, option_id: &str) -> Result<(), ToolError> {
    let ts = format!("{}", crate::team::now_ts());
    c.exec_params(
        "INSERT INTO decision_patterns(decision_key,option_id,hits,last_at) VALUES(?,?,1,?)
         ON CONFLICT(decision_key,option_id) DO UPDATE SET hits=hits+1,last_at=excluded.last_at;",
        &[Some(key), Some(option_id), Some(ts.as_str())],
    )
    .map_err(|e| err("db", e))
}

/// 撤销一条裁决时把计数减回去，避免「撤销过的选择」继续参与 3 次规则。
pub fn unbump_pattern(c: &Conn, key: &str, option_id: &str) -> Result<(), ToolError> {
    c.exec_params(
        "UPDATE decision_patterns SET hits=hits-1
         WHERE decision_key=? AND option_id=? AND hits>0;",
        &[Some(key), Some(option_id)],
    )
    .map_err(|e| err("db", e))
}

/// 「改」：计数清零（PLAN_v1 §10.2 第 6 条）。
pub fn clear_patterns(c: &Conn, key: &str) -> Result<(), ToolError> {
    c.exec_params(
        "DELETE FROM decision_patterns WHERE decision_key=?;",
        &[Some(key)],
    )
    .map_err(|e| err("db", e))
}

pub fn standing_order(c: &Conn, key: &str) -> Result<Option<(String, String)>, ToolError> {
    let rows = c
        .query(
            "SELECT option_id,note FROM standing_orders WHERE decision_key=? LIMIT 1;",
            &[Some(key)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .first()
        .map(|r| (cell(r, 0), cell(r, 1)))
        .filter(|(o, _)| !o.is_empty()))
}

pub fn upsert_standing_order(
    c: &Conn,
    key: &str,
    option_id: &str,
    note: &str,
) -> Result<(), ToolError> {
    let ts = format!("{}", crate::team::now_ts());
    c.exec_params(
        "INSERT INTO standing_orders(decision_key,option_id,note,created_at) VALUES(?,?,?,?)
         ON CONFLICT(decision_key) DO UPDATE SET option_id=excluded.option_id,
             note=excluded.note, created_at=excluded.created_at;",
        &[Some(key), Some(option_id), Some(note), Some(ts.as_str())],
    )
    .map_err(|e| err("db", e))
}

/* ------------------------------ 定时任务 ------------------------------ */

/// 定时任务的真源是 `config/schedules.json`，这张表只存运行态。
pub fn upsert_schedule(
    c: &Conn,
    project: &str,
    job_id: &str,
    name: &str,
    expr: &str,
    tool: &str,
    args: &str,
    enabled: bool,
    next_run_at: f64,
) -> Result<(), ToolError> {
    let en = if enabled { "1" } else { "0" };
    let next = format!("{}", next_run_at);
    c.exec_params(
        "INSERT INTO schedules(job_id,project_slug,name,expr,tool,args,enabled,last_run_at,next_run_at,fail_count)
         VALUES(?,?,?,?,?,?,?,0,?,0)
         ON CONFLICT(job_id) DO UPDATE SET name=excluded.name, expr=excluded.expr,
             tool=excluded.tool, args=excluded.args, enabled=excluded.enabled,
             next_run_at=excluded.next_run_at;",
        &[
            Some(job_id),
            Some(project),
            Some(name),
            Some(expr),
            Some(tool),
            Some(args),
            Some(en),
            Some(next.as_str()),
        ],
    )
    .map_err(|e| err("db", e))
}

/// 运行一次后的状态回写：最后运行时间、下次时间、连续失败次数。
pub fn set_schedule_run(
    c: &Conn,
    job_id: &str,
    last_run_at: f64,
    next_run_at: f64,
    fail_count: i64,
) -> Result<(), ToolError> {
    let last = format!("{}", last_run_at);
    let next = format!("{}", next_run_at);
    let fails = format!("{}", fail_count);
    c.exec_params(
        "UPDATE schedules SET last_run_at=?, next_run_at=?, fail_count=? WHERE job_id=?;",
        &[Some(last.as_str()), Some(next.as_str()), Some(fails.as_str()), Some(job_id)],
    )
    .map_err(|e| err("db", e))
}

pub fn set_schedule_enabled(c: &Conn, job_id: &str, enabled: bool, next_run_at: f64) -> Result<(), ToolError> {
    let next = format!("{}", next_run_at);
    let en = if enabled { "1" } else { "0" };
    c.exec_params(
        "UPDATE schedules SET enabled=?, next_run_at=? WHERE job_id=?;",
        &[Some(en), Some(next.as_str()), Some(job_id)],
    )
    .map_err(|e| err("db", e))
}

pub fn delete_schedule(c: &Conn, job_id: &str) -> Result<(), ToolError> {
    c.exec_params("DELETE FROM schedules WHERE job_id=?;", &[Some(job_id)])
        .map_err(|e| err("db", e))
}

pub fn schedules(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT job_id,name,expr,tool,args,enabled,last_run_at,next_run_at,fail_count
             FROM schedules WHERE project_slug=? ORDER BY rowid ASC;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    let mut out = Vec::new();
    for r in &rows {
        let mut o = Json::obj();
        o.set("job_id", Json::Str(cell(r, 0)));
        o.set("name", Json::Str(cell(r, 1)));
        o.set("expr", Json::Str(cell(r, 2)));
        o.set("tool", Json::Str(cell(r, 3)));
        match yuheng_daemon::json::parse(&cell(r, 4)) {
            Ok(v) => {
                o.set("args", v);
            }
            Err(_) => {
                o.set("args", Json::obj());
            }
        }
        o.set("enabled", Json::Bool(num(r, 5) > 0.0));
        o.set("last_run_at", Json::Num(num(r, 6)));
        o.set("next_run_at", Json::Num(num(r, 7)));
        o.set("fail_count", Json::Num(num(r, 8)));
        out.push(o);
    }
    Ok(out)
}

/* ------------------------------ 通道与投递 ------------------------------ */

fn channel_row(r: &crate::db::Row) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Num(num(r, 0)));
    o.set("kind", Json::Str(cell(r, 1)));
    o.set("label", Json::Str(cell(r, 2)));
    o.set("target", Json::Str(cell(r, 3)));
    o.set("secret_ref", Json::Str(cell(r, 4)));
    match yuheng_daemon::json::parse(&cell(r, 5)) {
        Ok(v) => {
            o.set("caps", v);
        }
        Err(_) => {
            o.set("caps", Json::obj());
        }
    }
    o.set("enabled", Json::Bool(num(r, 6) > 0.0));
    o.set("last_ok_at", Json::Num(num(r, 7)));
    o.set("fail_count", Json::Num(num(r, 8)));
    o
}

pub fn channels(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT id,kind,label,target,secret_ref,caps,enabled,last_ok_at,fail_count
             FROM channels WHERE project_slug=? ORDER BY id ASC;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.iter().map(channel_row).collect())
}

/// 写入返回 id；`id<=0` 视为新建。
pub fn upsert_channel(
    c: &Conn,
    id: i64,
    project: &str,
    kind: &str,
    label: &str,
    target: &str,
    secret_ref: &str,
    caps: &str,
    enabled: bool,
) -> Result<i64, ToolError> {
    let en = if enabled { "1" } else { "0" };
    if id > 0 {
        let sid = format!("{}", id);
        c.exec_params(
            "UPDATE channels SET kind=?,label=?,target=?,secret_ref=?,caps=?,enabled=? WHERE id=?;",
            &[
                Some(kind),
                Some(label),
                Some(target),
                Some(secret_ref),
                Some(caps),
                Some(en),
                Some(sid.as_str()),
            ],
        )
        .map_err(|e| err("db", e))?;
        return Ok(id);
    }
    c.exec_params(
        "INSERT INTO channels(project_slug,kind,label,target,secret_ref,caps,enabled,last_ok_at,fail_count)
         VALUES(?,?,?,?,?,?,?,0,0);",
        &[
            Some(project),
            Some(kind),
            Some(label),
            Some(target),
            Some(secret_ref),
            Some(caps),
            Some(en),
        ],
    )
    .map_err(|e| err("db", e))?;
    Ok(c.last_id())
}

pub fn delete_channel(c: &Conn, id: i64) -> Result<(), ToolError> {
    let sid = format!("{}", id);
    c.exec_params("DELETE FROM channels WHERE id=?;", &[Some(sid.as_str())])
        .map_err(|e| err("db", e))
}

#[allow(dead_code)]
pub fn touch_channel(c: &Conn, id: i64, ok: bool) -> Result<(), ToolError> {
    let sid = format!("{}", id);
    let now = format!("{}", crate::team::now_ts());
    if ok {
        c.exec_params(
            "UPDATE channels SET last_ok_at=?, fail_count=0 WHERE id=?;",
            &[Some(now.as_str()), Some(sid.as_str())],
        )
    } else {
        c.exec_params(
            "UPDATE channels SET fail_count=fail_count+1 WHERE id=?;",
            &[Some(sid.as_str())],
        )
    }
    .map_err(|e| err("db", e))
}

#[allow(dead_code)]
pub fn outbox_insert(
    c: &Conn,
    decision_id: &str,
    channel_id: i64,
    state: &str,
    next_at: f64,
) -> Result<i64, ToolError> {
    let cid = format!("{}", channel_id);
    let nx = format!("{}", next_at);
    c.exec_params(
        "INSERT INTO channel_outbox(decision_id,channel_id,state,retry,next_at,error)
         VALUES(?,?,?,0,?,'');",
        &[Some(decision_id), Some(cid.as_str()), Some(state), Some(nx.as_str())],
    )
    .map_err(|e| err("db", e))?;
    Ok(c.last_id())
}

pub fn outbox_set_state(c: &Conn, id: i64, state: &str, error: &str) -> Result<(), ToolError> {
    let sid = format!("{}", id);
    c.exec_params(
        "UPDATE channel_outbox SET state=?, error=? WHERE id=?;",
        &[Some(state), Some(error), Some(sid.as_str())],
    )
    .map_err(|e| err("db", e))
}

pub fn outbox_for_channel(c: &Conn, channel_id: i64, limit: usize) -> Result<Vec<Json>, ToolError> {
    let cid = format!("{}", channel_id);
    let lim = format!("{}", limit.max(1));
    let rows = c
        .query(
            "SELECT id,decision_id,channel_id,state,retry,next_at,error FROM channel_outbox
             WHERE channel_id=? ORDER BY id DESC LIMIT ?;",
            &[Some(cid.as_str()), Some(lim.as_str())],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.iter().map(outbox_row).collect())
}

fn outbox_row(r: &crate::db::Row) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Num(num(r, 0)));
    o.set("decision_id", Json::Str(cell(r, 1)));
    o.set("channel_id", Json::Num(num(r, 2)));
    o.set("state", Json::Str(cell(r, 3)));
    o.set("retry", Json::Num(num(r, 4)));
    o.set("next_at", Json::Num(num(r, 5)));
    o.set("error", Json::Str(cell(r, 6)));
    o
}

pub fn outbox_recent(c: &Conn, limit: usize) -> Result<Vec<Json>, ToolError> {
    let lim = format!("{}", limit.max(1));
    let rows = c
        .query(
            "SELECT o.id,o.decision_id,o.channel_id,o.state,o.retry,o.next_at,o.error,
                    IFNULL(c.label,''),IFNULL(c.kind,'')
             FROM channel_outbox o LEFT JOIN channels c ON c.id=o.channel_id
             ORDER BY o.id DESC LIMIT ?;",
            &[Some(lim.as_str())],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = outbox_row(r);
            o.set("channel", Json::Str(cell(r, 7)));
            o.set("kind", Json::Str(cell(r, 8)));
            o
        })
        .collect())
}

/// 同一张卡在这个通道上还有没有没回的回调（幂等与去重都用它）。
pub fn outbox_pending_for_decision(c: &Conn, decision_id: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT id,decision_id,channel_id,state,retry,next_at,error FROM channel_outbox
             WHERE decision_id=? AND state IN ('pending','queued');",
            &[Some(decision_id)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows.iter().map(outbox_row).collect())
}

/* ------------------------------ 统计（只读） ------------------------------ */

/// 每个 agent 在每个岗位的任职记录（含已结束的），用于「谁当过什么」。
pub fn stat_assignments(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT agent_id,slot_key,from_ts,to_ts,kind FROM team_assignments
             WHERE project_slug=? ORDER BY from_ts ASC;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("agent_id", Json::Str(cell(r, 0)));
            o.set("slot_key", Json::Str(cell(r, 1)));
            o.set("from_ts", Json::Num(num(r, 2)));
            o.set("to_ts", Json::Num(num(r, 3)));
            o.set("kind", Json::Str(cell(r, 4)));
            o
        })
        .collect())
}

/// 任务按 agent+岗位聚合：完成数、总派发数、一次通过数、tokens。
pub fn stat_tasks(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT t.agent_id,t.slot_key,
                    COUNT(*) AS total,
                    SUM(CASE WHEN t.state='done' THEN 1 ELSE 0 END) AS ok,
                    SUM(CASE WHEN t.state='done' AND t.attempts<=1 THEN 1 ELSE 0 END) AS first_pass,
                    IFNULL(SUM(t.tokens),0) AS tokens
             FROM tasks t JOIN cycles cy ON cy.cycle_id=t.cycle_id
             WHERE cy.project_slug=? GROUP BY t.agent_id,t.slot_key;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("agent_id", Json::Str(cell(r, 0)));
            o.set("slot_key", Json::Str(cell(r, 1)));
            o.set("total", Json::Num(num(r, 2)));
            o.set("ok", Json::Num(num(r, 3)));
            o.set("first_pass", Json::Num(num(r, 4)));
            o.set("tokens", Json::Num(num(r, 5)));
            o
        })
        .collect())
}

/// 意见与最终裁决是否一致：靠 cycle_id 把 opinions 与 decisions 连起来（v1 §14.2）。
pub fn stat_opinions(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT o.agent_id,o.slot_key,o.stance,
                    CASE WHEN d.state='decided' AND d.decided_opt<>'' AND d.decided_opt=o.stance THEN 1 ELSE 0 END AS hit
             FROM opinions o
             JOIN cycles cy ON cy.cycle_id=o.cycle_id
             LEFT JOIN decisions d ON d.cycle_id=o.cycle_id
             WHERE cy.project_slug=? AND o.stance<>'unsure' AND o.stance<>'';",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("agent_id", Json::Str(cell(r, 0)));
            o.set("slot_key", Json::Str(cell(r, 1)));
            o.set("stance", Json::Str(cell(r, 2)));
            o.set("hit", Json::Num(num(r, 3)));
            o
        })
        .collect())
}

pub fn stat_msg_rooms(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT room,COUNT(*) FROM msg_index WHERE project_slug=? GROUP BY room ORDER BY 2 DESC;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("room", Json::Str(cell(r, 0)));
            o.set("count", Json::Num(num(r, 1)));
            o
        })
        .collect())
}

pub fn stat_msg_senders(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT sender,role,COUNT(*) FROM msg_index WHERE project_slug=?
             GROUP BY sender,role ORDER BY 3 DESC LIMIT 30;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("sender", Json::Str(cell(r, 0)));
            o.set("role", Json::Str(cell(r, 1)));
            o.set("count", Json::Num(num(r, 2)));
            o
        })
        .collect())
}

pub fn stat_outbox_states(c: &Conn) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT state,COUNT(*) FROM channel_outbox GROUP BY state ORDER BY 2 DESC;",
            &[],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("state", Json::Str(cell(r, 0)));
            o.set("count", Json::Num(num(r, 1)));
            o
        })
        .collect())
}

pub fn stat_thread_decisions(c: &Conn, project: &str) -> Result<Vec<Json>, ToolError> {
    let rows = c
        .query(
            "SELECT decision,COUNT(*) FROM thread_links WHERE project_slug=? GROUP BY decision;",
            &[Some(project)],
        )
        .map_err(|e| err("db", e))?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("decision", Json::Str(cell(r, 0)));
            o.set("count", Json::Num(num(r, 1)));
            o
        })
        .collect())
}

/* ------------------------------ 前文关联 ------------------------------ */

/// 关联明细（PLAN_v2 §12）：只做排障与统计，真源仍是 `threads/*.jsonl`。
pub fn insert_thread_link(
    c: &Conn,
    project: &str,
    chat_id: &str,
    msg_id: &str,
    target_type: &str,
    target_id: &str,
    feature: &str,
    score: f64,
    decision: &str,
    ts: f64,
) -> Result<(), ToolError> {
    let sc = format!("{}", score);
    let tm = format!("{}", ts);
    c.exec_params(
        "INSERT INTO thread_links(project_slug,chat_id,msg_id,target_type,target_id,feature,score,decision,ts)
         VALUES(?,?,?,?,?,?,?,?,?);",
        &[
            Some(project),
            Some(chat_id),
            Some(msg_id),
            Some(target_type),
            Some(target_id),
            Some(feature),
            Some(sc.as_str()),
            Some(decision),
            Some(tm.as_str()),
        ],
    )
    .map_err(|e| err("db", e))
}

pub fn thread_links(c: &Conn, project: &str, msg_id: &str) -> Result<Json, ToolError> {
    let rows = c
        .query(
            "SELECT chat_id,target_type,target_id,feature,score,decision,ts FROM thread_links
             WHERE project_slug=? AND msg_id=? ORDER BY id ASC;",
            &[Some(project), Some(msg_id)],
        )
        .map_err(|e| err("db", e))?;
    let mut list = Vec::new();
    for r in &rows {
        let mut o = Json::obj();
        o.set("chat_id", Json::Str(cell(r, 0)));
        o.set("target_type", Json::Str(cell(r, 1)));
        o.set("target_id", Json::Str(cell(r, 2)));
        o.set("feature", Json::Str(cell(r, 3)));
        o.set("score", Json::Num(num(r, 4)));
        o.set("decision", Json::Str(cell(r, 5)));
        o.set("ts", Json::Num(num(r, 6)));
        list.push(o);
    }
    let mut out = Json::obj();
    out.set("count", Json::Num(list.len() as f64));
    out.set("links", Json::Arr(list));
    Ok(out)
}
