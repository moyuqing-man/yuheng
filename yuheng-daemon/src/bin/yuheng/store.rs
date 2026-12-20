//! 领域仓储层：项目、模型路由、会话消息、工具调用记录、长期记忆。
//!
//! 全部落在同一个 SQLite 库里（`YUHENG_DB` 或默认 `%LOCALAPPDATA%\yuheng\yuheng.db`）。
//! 上层（CLI / HTTP / agent）只认这里的结构体，不关心 SQL。

use std::path::{Path, PathBuf};

use crate::db::{Conn, Rows};
use crate::json::{self, Json};

pub fn now_ts() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn conn() -> Result<Conn, String> {
    let c = Conn::open()?;
    ensure_schema(&c)?;
    Ok(c)
}

fn ensure_schema(c: &Conn) -> Result<(), String> {
    c.exec(
        "CREATE TABLE IF NOT EXISTS projects(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            slug TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            root TEXT NOT NULL UNIQUE,
            created_at REAL NOT NULL,
            updated_at REAL NOT NULL,
            pinned INTEGER NOT NULL DEFAULT 0,
            archived INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS settings(
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS model_routes(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            label TEXT NOT NULL,
            base_url TEXT NOT NULL,
            api_key TEXT NOT NULL DEFAULT '',
            model TEXT NOT NULL DEFAULT '',
            priority INTEGER NOT NULL DEFAULT 100,
            enabled INTEGER NOT NULL DEFAULT 1,
            timeout_s INTEGER NOT NULL DEFAULT 120,
            last_status TEXT NOT NULL DEFAULT 'idle',
            last_error TEXT NOT NULL DEFAULT '',
            last_ok_at REAL NOT NULL DEFAULT 0,
            fail_count INTEGER NOT NULL DEFAULT 0,
            provider TEXT NOT NULL DEFAULT '',
            context_window INTEGER NOT NULL DEFAULT 0,
            max_output_tokens INTEGER NOT NULL DEFAULT 0,
            context_auto INTEGER NOT NULL DEFAULT 1,
            llama_path TEXT NOT NULL DEFAULT '',
            model_path TEXT NOT NULL DEFAULT '',
            gpu_device TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS sessions(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            project_slug TEXT NOT NULL,
            name TEXT NOT NULL,
            created_at REAL NOT NULL,
            updated_at REAL NOT NULL,
            state TEXT NOT NULL DEFAULT '{}',
            UNIQUE(project_slug, name)
        );
        CREATE TABLE IF NOT EXISTS messages(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id INTEGER NOT NULL,
            role TEXT NOT NULL,
            content TEXT NOT NULL DEFAULT '',
            json TEXT NOT NULL,
            ts REAL NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, id);
        CREATE TABLE IF NOT EXISTS tool_runs(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            project_slug TEXT NOT NULL,
            session_name TEXT NOT NULL DEFAULT '',
            tool TEXT NOT NULL,
            ok INTEGER NOT NULL,
            summary TEXT NOT NULL DEFAULT '',
            ts REAL NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_tool_runs_project ON tool_runs(project_slug, ts);
        CREATE TABLE IF NOT EXISTS memories(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            project_slug TEXT NOT NULL,
            ts REAL NOT NULL,
            text TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS token_usage(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            project_slug TEXT NOT NULL,
            session_name TEXT NOT NULL DEFAULT '',
            model TEXT NOT NULL DEFAULT '',
            route TEXT NOT NULL DEFAULT '',
            prompt INTEGER NOT NULL DEFAULT 0,
            completion INTEGER NOT NULL DEFAULT 0,
            total INTEGER NOT NULL DEFAULT 0,
            source TEXT NOT NULL DEFAULT 'api',
            ts REAL NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_token_usage_project ON token_usage(project_slug, ts);",
    )?;
    migrate_route_columns(c)?;
    migrate_project_columns(c)
}

/// 旧库的 projects 表没有 pinned / archived 列：逐列补上（默认可空、不丢旧数据）。
fn migrate_project_columns(c: &Conn) -> Result<(), String> {
    let rows = c.query("PRAGMA table_info(projects);", &[])?;
    let existing: Vec<String> = rows
        .iter()
        .filter_map(|row| row.get(1).cloned().flatten())
        .collect();
    for (name, decl) in [
        ("pinned", "INTEGER NOT NULL DEFAULT 0"),
        ("archived", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !existing.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            if let Err(error) = c.exec(&format!("ALTER TABLE projects ADD COLUMN {name} {decl};")) {
                if !error.to_ascii_lowercase().contains("duplicate column name") {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

/// `user_version=0` 不代表 schema 为空；逐列检查才能兼容历史库和中断的迁移。
fn migrate_route_columns(c: &Conn) -> Result<(), String> {
    let rows = c.query("PRAGMA table_info(model_routes);", &[])?;
    let existing: Vec<String> = rows
        .iter()
        .filter_map(|row| row.get(1).cloned().flatten())
        .collect();
    let additions = [
        ("provider", "TEXT NOT NULL DEFAULT ''"),
        ("context_window", "INTEGER NOT NULL DEFAULT 0"),
        ("max_output_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("context_auto", "INTEGER NOT NULL DEFAULT 1"),
        ("llama_path", "TEXT NOT NULL DEFAULT ''"),
        ("model_path", "TEXT NOT NULL DEFAULT ''"),
        ("gpu_device", "TEXT NOT NULL DEFAULT ''"),
    ];
    for (name, decl) in additions {
        if !existing.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            // 列名来自固定白名单，不接受外部输入拼接。
            if let Err(error) = c.exec(&format!("ALTER TABLE model_routes ADD COLUMN {name} {decl};")) {
                // 两个旧版进程同时迁移时，另一个进程可能刚补上同一列。
                if !error.to_ascii_lowercase().contains("duplicate column name") {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

/* -------------------------------- 设置 -------------------------------- */

pub fn setting(key: &str) -> Result<Option<String>, String> {
    let c = conn()?;
    let rows = c.query("SELECT value FROM settings WHERE key = ? LIMIT 1;", &[Some(key)])?;
    Ok(rows.first().and_then(|r| r.first().cloned().flatten()))
}

pub fn set_setting(key: &str, value: &str) -> Result<(), String> {
    let c = conn()?;
    c.exec_params(
        "INSERT INTO settings(key, value) VALUES(?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value;",
        &[Some(key), Some(value)],
    )
}

/* -------------------------------- 项目 -------------------------------- */

#[derive(Debug, Clone)]
pub struct Project {
    pub slug: String,
    pub name: String,
    pub root: String,
    pub created_at: f64,
    pub updated_at: f64,
    pub pinned: bool,
    pub archived: bool,
}

impl Project {
    pub fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("slug", Json::Str(self.slug.clone()));
        o.set("name", Json::Str(self.name.clone()));
        o.set("root", Json::Str(self.root.clone()));
        o.set("created_at", Json::Num(self.created_at));
        o.set("updated_at", Json::Num(self.updated_at));
        o.set("pinned", Json::Bool(self.pinned));
        o.set("archived", Json::Bool(self.archived));
        o
    }

    pub fn root_path(&self) -> PathBuf {
        PathBuf::from(&self.root)
    }
}

pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        // 纯中文名转不出 ASCII：用时间戳兜底，保证 slug 唯一且可做目录名
        out = format!("project-{}", (now_ts() as i64) % 100000);
    }
    // 目录名冲突比 slug 冲突好处理：这里只保证字符集合安全
    out
}

fn row_to_project(r: &[Option<String>]) -> Option<Project> {
    Some(Project {
        slug: r.first()?.clone()?,
        name: r.get(1)?.clone()?,
        root: r.get(2)?.clone()?,
        created_at: r.get(3).and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0.0),
        updated_at: r.get(4).and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0.0),
        pinned: r.get(5).and_then(|x| x.clone()).map(|s| s == "1").unwrap_or(false),
        archived: r.get(6).and_then(|x| x.clone()).map(|s| s == "1").unwrap_or(false),
    })
}

pub fn list_projects() -> Result<Vec<Project>, String> {
    let c = conn()?;
    // 置顶优先，其次按创建顺序；归档项目仍返回（带 archived 标记），由 UI 决定怎么展示。
    let rows = c.query(
        "SELECT slug, name, root, created_at, updated_at, pinned, archived FROM projects ORDER BY pinned DESC, created_at ASC, id ASC;",
        &[],
    )?;
    Ok(rows.iter().filter_map(|r| row_to_project(r)).collect())
}

pub fn project_by_slug(slug: &str) -> Result<Option<Project>, String> {
    let c = conn()?;
    let rows = c.query(
        "SELECT slug, name, root, created_at, updated_at, pinned, archived FROM projects WHERE slug = ? LIMIT 1;",
        &[Some(slug)],
    )?;
    Ok(rows.first().and_then(|r| row_to_project(r)))
}

pub fn active_project() -> Result<Option<Project>, String> {
    match setting("active_project")? {
        Some(slug) => {
            if let Some(p) = project_by_slug(&slug)? {
                if !p.archived {
                    return Ok(Some(p));
                }
            }
        }
        None => {}
    }
    let list = list_projects()?;
    // 优先未归档的项目，避免活动项目被归档后把用户困在归档项里
    Ok(list
        .iter()
        .find(|p| !p.archived)
        .cloned()
        .or_else(|| list.into_iter().next()))
}

/// 设置项目置顶 / 归档标记（传 None 表示不改该字段）。
pub fn set_project_flags(slug: &str, pinned: Option<bool>, archived: Option<bool>) -> Result<Project, String> {
    let p = project_by_slug(slug)?.ok_or_else(|| format!("项目不存在: {}", slug))?;
    let c = conn()?;
    if let Some(v) = pinned {
        c.exec_params(
            "UPDATE projects SET pinned=? WHERE slug=?;",
            &[Some(if v { "1" } else { "0" }), Some(slug)],
        )?;
    }
    if let Some(v) = archived {
        c.exec_params(
            "UPDATE projects SET archived=? WHERE slug=?;",
            &[Some(if v { "1" } else { "0" }), Some(slug)],
        )?;
    }
    let _ = p;
    project_by_slug(slug)?.ok_or_else(|| format!("更新后读不到项目: {}", slug))
}

/// 从玉衡的项目登记里删除（不删除磁盘目录与文件）。
pub fn delete_project(slug: &str) -> Result<bool, String> {
    let existing = project_by_slug(slug)?;
    if existing.is_none() {
        return Ok(false);
    }
    let c = conn()?;
    // 清掉该项目在库里的会话与消息索引（磁盘上的会话文件保留）
    let rows = c.query(
        "SELECT id FROM sessions WHERE project_slug=?;",
        &[Some(slug)],
    )?;
    for r in rows.iter() {
        if let Some(id) = r.first().and_then(|x| x.clone()) {
            c.exec_params("DELETE FROM messages WHERE session_id=?;", &[Some(&id)])?;
        }
    }
    c.exec_params("DELETE FROM sessions WHERE project_slug=?;", &[Some(slug)])?;
    c.exec_params("DELETE FROM projects WHERE slug=?;", &[Some(slug)])?;
    if setting("active_project")?.as_deref() == Some(slug) {
        let _ = set_setting("active_project", "");
    }
    Ok(true)
}

pub fn set_active_project(slug: &str) -> Result<Project, String> {
    let p = project_by_slug(slug)?.ok_or_else(|| format!("项目不存在: {}", slug))?;
    set_setting("active_project", slug)?;
    Ok(p)
}

/// 把启动目录登记成第一个项目，并保证一定有一个 active。
pub fn ensure_project(default_root: &Path) -> Result<Project, String> {
    let existing = list_projects()?;
    if existing.is_empty() {
        let name = default_root
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "默认项目".to_string());
        let mut slug = slugify(&name);
        if slug.starts_with("project-") {
            // 中文目录名转不出 ASCII：给启动目录一个稳定、好认的标识
            slug = "workspace".to_string();
        }
        if project_by_slug(&slug)?.is_some() {
            slug = format!("{}-{}", slug, (now_ts() as i64) % 1000);
        }
        let now = now_ts();
        let c = conn()?;
        c.exec_params(
            "INSERT INTO projects(slug, name, root, created_at, updated_at) VALUES(?,?,?,?,?);",
            &[
                Some(&slug),
                Some(&name),
                Some(&default_root.to_string_lossy()),
                Some(&format!("{}", now)),
                Some(&format!("{}", now)),
            ],
        )?;
        set_setting("active_project", &slug)?;
        if setting("setup_done")?.is_none() {
            // 首次启动：项目这步由启动目录自动满足，向导只剩模型一步
            set_setting("setup_project_auto", &slug)?;
        }
    } else if setting("active_project")?.is_none() {
        set_setting("active_project", &existing[0].slug)?;
    }
    let active = active_project()?.ok_or_else(|| "没有可用项目".to_string())?;
    Ok(active)
}

pub fn create_project(name: &str, slug: Option<&str>, path: Option<&str>) -> Result<Project, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("项目名不能为空".to_string());
    }
    let slug = match slug.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(s) => slugify(s),
        None => {
            let from_name = slugify(name);
            // 纯中文名转不出 ASCII 时，用目标目录名当 slug，比 project-12345 好认
            match path.map(|p| Path::new(p.trim())).filter(|p| !p.as_os_str().is_empty()) {
                Some(p) if from_name.starts_with("project-") => p
                    .file_name()
                    .map(|s| slugify(&s.to_string_lossy()))
                    .unwrap_or(from_name),
                _ => from_name,
            }
        }
    };
    if project_by_slug(&slug)?.is_some() {
        return Err(format!("项目标识已存在: {}", slug));
    }
    let root = match path.map(|p| p.trim()).filter(|p| !p.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => default_project_root(&slug),
    };
    let root = strip_verbatim(&root);
    std::fs::create_dir_all(&root).map_err(|e| format!("建项目目录失败 {}: {}", root.display(), e))?;
    for sub in [
        "deliverables",
        "runs",
        "output",
        "docs",
        "models",
        ".yuheng/sessions",
    ] {
        let _ = std::fs::create_dir_all(root.join(sub));
    }
    let marker = Json::obj();
    let mut marker = marker;
    marker.set("schema", Json::Str("yuheng/project@1".into()));
    marker.set("name", Json::Str(name.to_string()));
    marker.set("slug", Json::Str(slug.clone()));
    marker.set("created_at", Json::Num(now_ts()));
    let _ = std::fs::write(root.join(".yuheng-project.json"), marker.to_pretty());

    let now = now_ts();
    let now_s = now.to_string();
    let root_s = root.to_string_lossy().to_string();
    let c = conn()?;
    c.exec_params(
        "INSERT INTO projects(slug, name, root, created_at, updated_at) VALUES(?,?,?,?,?);",
        &[
            Some(&slug),
            Some(name),
            Some(&root_s),
            Some(&now_s),
            Some(&now_s),
        ],
    )?;
    set_setting("active_project", &slug)?;
    project_by_slug(&slug)?.ok_or_else(|| "写入项目后读不到".to_string())
}

fn default_project_root(slug: &str) -> PathBuf {
    let base = std::env::var("USERPROFILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    base.join("yuheng-projects").join(slug)
}

pub fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() > 2 && rest.as_bytes().get(1) == Some(&b':') {
            return PathBuf::from(rest);
        }
    }
    p.to_path_buf()
}

/* ------------------------------ 模型路由 ------------------------------ */

#[derive(Debug, Clone, Default)]
pub struct Route {
    pub id: i64,
    pub label: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub priority: i64,
    pub enabled: bool,
    pub timeout_s: i64,
    pub last_status: String,
    pub last_error: String,
    pub last_ok_at: f64,
    pub fail_count: i64,
    pub provider: String,
    pub context_window: i64,
    pub max_output_tokens: i64,
    pub context_auto: bool,
    pub llama_path: String,
    pub model_path: String,
    pub gpu_device: String,
    /// 仅内存合成的旧 agent.json 兼容路由（不写入 model_routes）。
    pub legacy: bool,
}

impl Route {
    pub fn is_local(&self) -> bool {
        let b = &self.base_url;
        b.contains("127.0.0.1") || b.contains("localhost") || b.contains("[::1]") || b.contains("0.0.0.0")
    }

    pub fn to_json(&self, mask_key: bool) -> Json {
        let mut o = Json::obj();
        o.set("id", Json::Num(self.id as f64));
        o.set("label", Json::Str(self.label.clone()));
        o.set("base_url", Json::Str(self.base_url.clone()));
        o.set(
            "api_key",
            Json::Str(if mask_key { mask_key_str(&self.api_key) } else { self.api_key.clone() }),
        );
        o.set("model", Json::Str(self.model.clone()));
        o.set("priority", Json::Num(self.priority as f64));
        o.set("enabled", Json::Bool(self.enabled));
        o.set("timeout_s", Json::Num(self.timeout_s as f64));
        o.set("local", Json::Bool(self.is_local()));
        o.set("is_local", Json::Bool(self.is_local()));
        o.set("last_status", Json::Str(self.last_status.clone()));
        o.set("last_error", Json::Str(self.last_error.clone()));
        o.set("last_ok_at", Json::Num(self.last_ok_at));
        o.set("fail_count", Json::Num(self.fail_count as f64));
        o.set("provider", Json::Str(self.provider.clone()));
        o.set("context_window", Json::Num(self.context_window as f64));
        o.set("max_output_tokens", Json::Num(self.max_output_tokens as f64));
        o.set("context_auto", Json::Bool(self.context_auto));
        o.set("llama_path", Json::Str(self.llama_path.clone()));
        o.set("model_path", Json::Str(self.model_path.clone()));
        o.set("gpu_device", Json::Str(self.gpu_device.clone()));
        o.set("legacy", Json::Bool(self.legacy));
        // 只陈述最近一次真实调用结果；idle/无记录时不猜测在线或离线。
        let known = self.last_status == "ok" || self.last_status == "fail";
        o.set("reachable_known", Json::Bool(known));
        match self.last_status.as_str() {
            "ok" => o.set("reachable", Json::Bool(true)),
            "fail" => o.set("reachable", Json::Bool(false)),
            _ => o.set("reachable", Json::Null),
        };
        o
    }
}

fn mask_key_str(k: &str) -> String {
    let n = k.chars().count();
    if n == 0 {
        return String::new();
    }
    if n <= 8 {
        return "••••••".to_string();
    }
    let head: String = k.chars().take(3).collect();
    let tail: String = k.chars().skip(n - 4).collect();
    format!("{}…{}", head, tail)
}

fn row_to_route(r: &[Option<String>]) -> Option<Route> {
    let s = |i: usize| -> String { r.get(i).and_then(|x| x.clone()).unwrap_or_default() };
    let n = |i: usize| -> i64 { s(i).parse().unwrap_or(0) };
    let f = |i: usize| -> f64 { s(i).parse().unwrap_or(0.0) };
    Some(Route {
        id: n(0),
        label: s(1),
        base_url: s(2),
        api_key: s(3),
        model: s(4),
        priority: n(5),
        enabled: n(6) != 0,
        timeout_s: if n(7) == 0 { 120 } else { n(7) },
        last_status: s(8),
        last_error: s(9),
        last_ok_at: f(10),
        fail_count: n(11),
        provider: s(12),
        context_window: n(13),
        max_output_tokens: n(14),
        context_auto: n(15) != 0,
        llama_path: s(16),
        model_path: s(17),
        gpu_device: s(18),
        legacy: false,
    })
}

const ROUTE_COLS: &str = "id, label, base_url, api_key, model, priority, enabled, timeout_s, last_status, last_error, last_ok_at, fail_count, provider, context_window, max_output_tokens, context_auto, llama_path, model_path, gpu_device";

pub fn list_routes(only_enabled: bool) -> Result<Vec<Route>, String> {
    let c = conn()?;
    let sql = if only_enabled {
        format!(
            "SELECT {} FROM model_routes WHERE enabled = 1 ORDER BY priority ASC, id ASC;",
            ROUTE_COLS
        )
    } else {
        format!(
            "SELECT {} FROM model_routes ORDER BY priority ASC, id ASC;",
            ROUTE_COLS
        )
    };
    let rows = c.query(&sql, &[])?;
    Ok(rows.iter().filter_map(|r| row_to_route(r)).collect())
}

pub fn route_by_id(id: i64) -> Result<Option<Route>, String> {
    let c = conn()?;
    let sql = format!("SELECT {} FROM model_routes WHERE id = ? LIMIT 1;", ROUTE_COLS);
    let rows = c.query(&sql, &[Some(&id.to_string())])?;
    Ok(rows.first().and_then(|r| row_to_route(r)))
}

fn next_priority(c: &Conn) -> i64 {
    c.query("SELECT COALESCE(MAX(priority), 90) + 10 FROM model_routes;", &[])
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r.first().and_then(|x| x.clone())))
        .and_then(|s| s.parse().ok())
        .unwrap_or(100)
}

#[derive(Debug, Clone, Default)]
pub struct NewRoute {
    pub label: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub priority: Option<i64>,
    pub timeout_s: Option<i64>,
    pub provider: Option<String>,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub context_auto: Option<bool>,
    pub llama_path: Option<String>,
    pub model_path: Option<String>,
    pub gpu_device: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RouteUpdate {
    pub label: Option<String>,
    pub base_url: Option<String>,
    /// None=保留；Some("") 同样保留旧 Key（掩码回传后直接提交也不会清空）。
    pub api_key: Option<String>,
    /// 只有显式 clear_api_key=true 才清空；普通空 Key 永不覆盖。
    pub clear_api_key: bool,
    pub model: Option<String>,
    pub priority: Option<i64>,
    pub enabled: Option<bool>,
    pub timeout_s: Option<i64>,
    pub provider: Option<String>,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub context_auto: Option<bool>,
    pub llama_path: Option<String>,
    pub model_path: Option<String>,
    pub gpu_device: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn add_route(
    label: &str,
    base_url: &str,
    api_key: &str,
    model: &str,
    priority: Option<i64>,
    timeout_s: Option<i64>,
) -> Result<Route, String> {
    add_route_ex(NewRoute {
        label: label.into(),
        base_url: base_url.into(),
        api_key: api_key.into(),
        model: model.into(),
        priority,
        timeout_s,
        ..NewRoute::default()
    })
}

pub fn add_route_ex(input: NewRoute) -> Result<Route, String> {
    let base_url = input.base_url.trim();
    if base_url.is_empty() {
        return Err("base_url 不能为空".to_string());
    }
    let c = conn()?;
    let prio = input.priority.unwrap_or_else(|| next_priority(&c));
    let timeout = input.timeout_s.unwrap_or(120).max(5);
    let label = if input.label.trim().is_empty() {
        derive_label(base_url)
    } else {
        input.label.trim().to_string()
    };
    let provider = input.provider.unwrap_or_default();
    let context_window = input.context_window.unwrap_or(0).max(0);
    let max_output_tokens = input.max_output_tokens.unwrap_or(0).max(0);
    let context_auto = input.context_auto.unwrap_or(true);
    let llama_path = input.llama_path.unwrap_or_default();
    let model_path = input.model_path.unwrap_or_default();
    let gpu_device = input.gpu_device.unwrap_or_default();
    c.exec_params(
        "INSERT INTO model_routes(label, base_url, api_key, model, priority, enabled, timeout_s, \
         provider, context_window, max_output_tokens, context_auto, llama_path, model_path, gpu_device) \
         VALUES(?,?,?,?,?,1,?,?,?,?,?,?,?,?);",
        &[
            Some(&label),
            Some(base_url),
            Some(input.api_key.trim()),
            Some(input.model.trim()),
            Some(&prio.to_string()),
            Some(&timeout.to_string()),
            Some(&provider),
            Some(&context_window.to_string()),
            Some(&max_output_tokens.to_string()),
            Some(if context_auto { "1" } else { "0" }),
            Some(&llama_path),
            Some(&model_path),
            Some(&gpu_device),
        ],
    )?;
    let id = c.last_id();
    route_by_id(id)?.ok_or_else(|| "写入路由后读不到".to_string())
}

fn derive_label(base: &str) -> String {
    let b = base.trim_end_matches('/');
    if b.contains("127.0.0.1") || b.contains("localhost") {
        let port = b.rsplit(':').next().unwrap_or("");
        let port = port.split('/').next().unwrap_or("");
        if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
            return format!("本地 :{}", port);
        }
        return "本地模型".to_string();
    }
    b.split("//")
        .nth(1)
        .and_then(|s| s.split('/').next())
        .unwrap_or("云端模型")
        .to_string()
}

#[allow(clippy::too_many_arguments)]
pub fn update_route(
    id: i64,
    label: Option<&str>,
    base_url: Option<&str>,
    api_key: Option<&str>,
    model: Option<&str>,
    priority: Option<i64>,
    enabled: Option<bool>,
    timeout_s: Option<i64>,
) -> Result<Route, String> {
    update_route_ex(id, RouteUpdate {
        label: label.map(str::to_string),
        base_url: base_url.map(str::to_string),
        api_key: api_key.map(str::to_string),
        model: model.map(str::to_string),
        priority,
        enabled,
        timeout_s,
        ..RouteUpdate::default()
    })
}

pub fn update_route_ex(id: i64, patch: RouteUpdate) -> Result<Route, String> {
    let cur = route_by_id(id)?.ok_or_else(|| format!("路由不存在: {}", id))?;
    let c = conn()?;
    let label = patch.label.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&cur.label).to_string();
    let base = patch.base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&cur.base_url).to_string();
    // 空字符串不是“清空 Key”；未提供和空值均保留。需要换 Key 时提交非空新值。
    let key = if patch.clear_api_key {
        String::new()
    } else {
        let incoming = patch.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty());
        match incoming {
            // 掩码只是展示值；前端原样回传时也不能把真实 Key 覆盖成掩码。
            Some(value) if value.contains('…') || value.contains('•') => cur.api_key.clone(),
            Some(value) => value.to_string(),
            None => cur.api_key.clone(),
        }
    };
    let model = patch.model.as_deref().map(str::trim).unwrap_or(&cur.model).to_string();
    let prio = patch.priority.unwrap_or(cur.priority);
    let en = patch.enabled.unwrap_or(cur.enabled);
    let to = patch.timeout_s.unwrap_or(cur.timeout_s).max(5);
    let provider = patch.provider.unwrap_or(cur.provider);
    let context_window = patch.context_window.unwrap_or(cur.context_window).max(0);
    let max_output_tokens = patch.max_output_tokens.unwrap_or(cur.max_output_tokens).max(0);
    let context_auto = patch.context_auto.unwrap_or(cur.context_auto);
    let llama_path = patch.llama_path.unwrap_or(cur.llama_path);
    let model_path = patch.model_path.unwrap_or(cur.model_path);
    let gpu_device = patch.gpu_device.unwrap_or(cur.gpu_device);
    c.exec_params(
        "UPDATE model_routes SET label=?, base_url=?, api_key=?, model=?, priority=?, enabled=?, timeout_s=?, \
         provider=?, context_window=?, max_output_tokens=?, context_auto=?, llama_path=?, model_path=?, gpu_device=? WHERE id=?;",
        &[
            Some(&label),
            Some(&base),
            Some(&key),
            Some(&model),
            Some(&prio.to_string()),
            Some(if en { "1" } else { "0" }),
            Some(&to.to_string()),
            Some(&provider),
            Some(&context_window.to_string()),
            Some(&max_output_tokens.to_string()),
            Some(if context_auto { "1" } else { "0" }),
            Some(&llama_path),
            Some(&model_path),
            Some(&gpu_device),
            Some(&id.to_string()),
        ],
    )?;
    route_by_id(id)?.ok_or_else(|| "更新后读不到".to_string())
}

pub fn delete_route(id: i64) -> Result<bool, String> {
    let c = conn()?;
    c.exec_params("DELETE FROM model_routes WHERE id = ?;", &[Some(&id.to_string())])?;
    Ok(c.changes() > 0)
}

/// 调整优先级顺序：与相邻路由交换 priority，保证降级顺序可控。
pub fn move_route(id: i64, up: bool) -> Result<Vec<Route>, String> {
    let routes = list_routes(false)?;
    let pos = routes.iter().position(|r| r.id == id).ok_or_else(|| "路由不存在".to_string())?;
    let target = if up {
        if pos == 0 {
            return Ok(routes);
        }
        pos - 1
    } else {
        if pos + 1 >= routes.len() {
            return Ok(routes);
        }
        pos + 1
    };
    let a = routes[pos].clone();
    let b = routes[target].clone();
    let c = conn()?;
    // 优先级相同（历史数据）时用位置序号兜底，避免交换成死循环
    let (pa, pb) = if a.priority == b.priority {
        (target as i64 * 10, pos as i64 * 10)
    } else {
        (b.priority, a.priority)
    };
    c.exec_params("UPDATE model_routes SET priority=? WHERE id=?;", &[Some(&pa.to_string()), Some(&a.id.to_string())])?;
    c.exec_params("UPDATE model_routes SET priority=? WHERE id=?;", &[Some(&pb.to_string()), Some(&b.id.to_string())])?;
    list_routes(false)
}

pub fn mark_route(id: i64, ok: bool, error: &str) -> Result<(), String> {
    let c = conn()?;
    if ok {
        c.exec_params(
            "UPDATE model_routes SET last_status='ok', last_error='', last_ok_at=?, fail_count=0 WHERE id=?;",
            &[Some(&now_ts().to_string()), Some(&id.to_string())],
        )
    } else {
        c.exec_params(
            "UPDATE model_routes SET last_status='fail', last_error=?, fail_count=fail_count+1 WHERE id=?;",
            &[Some(error), Some(&id.to_string())],
        )
    }
}

/* ------------------------------- 会话 ------------------------------- */

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Session {
    pub id: i64,
    pub project_slug: String,
    pub name: String,
    pub messages: Vec<Json>,
    pub state: Json,
    pub created_at: f64,
    pub updated_at: f64,
}

pub fn session_get_or_create(project_slug: &str, name: &str) -> Result<i64, String> {
    let c = conn()?;
    let now = now_ts().to_string();
    c.exec_params(
        "INSERT INTO sessions(project_slug, name, created_at, updated_at) VALUES(?,?,?,?)
         ON CONFLICT(project_slug, name) DO UPDATE SET updated_at=excluded.updated_at;",
        &[Some(project_slug), Some(name), Some(&now), Some(&now)],
    )?;
    let rows = c.query(
        "SELECT id FROM sessions WHERE project_slug=? AND name=? LIMIT 1;",
        &[Some(project_slug), Some(name)],
    )?;
    rows.first()
        .and_then(|r| r.first().and_then(|x| x.clone()))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "创建会话后读不到 id".to_string())
}

pub fn session_load(project_slug: &str, name: &str) -> Result<Option<Session>, String> {
    let c = conn()?;
    let rows = c.query(
        "SELECT id, project_slug, name, created_at, updated_at, state FROM sessions WHERE project_slug=? AND name=? LIMIT 1;",
        &[Some(project_slug), Some(name)],
    )?;
    let r = match rows.first() {
        Some(r) => r,
        None => return Ok(None),
    };
    let id: i64 = r.get(0).and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0);
    let state = r
        .get(5)
        .and_then(|x| x.clone())
        .and_then(|s| json::parse(&s).ok())
        .unwrap_or_else(Json::obj);
    let msgs = c.query("SELECT json FROM messages WHERE session_id=? ORDER BY id ASC;", &[Some(&id.to_string())])?;
    let messages = msgs
        .iter()
        .filter_map(|m| m.first().and_then(|x| x.clone()))
        .filter_map(|s| json::parse(&s).ok())
        .collect();
    Ok(Some(Session {
        id,
        project_slug: r.get(1).and_then(|x| x.clone()).unwrap_or_default(),
        name: r.get(2).and_then(|x| x.clone()).unwrap_or_default(),
        messages,
        state,
        created_at: r.get(3).and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0.0),
        updated_at: r.get(4).and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0.0),
    }))
}

pub fn session_save(
    session_id: i64,
    messages: &[Json],
    state: &Json,
) -> Result<(), String> {
    let c = conn()?;
    c.exec_params("DELETE FROM messages WHERE session_id=?;", &[Some(&session_id.to_string())])?;
    let now = now_ts();
    for m in messages {
        let role = m.get("role").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let content = m.get("content").and_then(|x| x.as_str()).unwrap_or("").to_string();
        c.exec_params(
            "INSERT INTO messages(session_id, role, content, json, ts) VALUES(?,?,?,?,?);",
            &[
                Some(&session_id.to_string()),
                Some(&role),
                Some(&content),
                Some(&m.to_compact()),
                Some(&now.to_string()),
            ],
        )?;
    }
    c.exec_params(
        "UPDATE sessions SET state=?, updated_at=? WHERE id=?;",
        &[Some(&state.to_compact()), Some(&now.to_string()), Some(&session_id.to_string())],
    )
}

pub fn session_list(project_slug: &str, limit: usize) -> Result<Vec<Json>, String> {
    let c = conn()?;
    let rows = c.query(
        "SELECT s.name, s.updated_at, s.created_at,
                (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id),
                (SELECT COALESCE(content,'') FROM messages m WHERE m.session_id = s.id ORDER BY m.id DESC LIMIT 1)
         FROM sessions s WHERE s.project_slug=?
         ORDER BY s.updated_at DESC LIMIT ?;",
        &[Some(project_slug), Some(&limit.to_string())],
    )?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("name", Json::Str(r.first().and_then(|x| x.clone()).unwrap_or_default()));
            o.set(
                "updated_at",
                Json::Num(r.get(1).and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0.0)),
            );
            o.set(
                "created_at",
                Json::Num(r.get(2).and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0.0)),
            );
            o.set(
                "messages",
                Json::Num(r.get(3).and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0.0)),
            );
            let last = r.get(4).and_then(|x| x.clone()).unwrap_or_default();
            let last: String = last.chars().take(60).collect();
            o.set("last", Json::Str(last));
            o
        })
        .collect())
}

/// 删除一个会话在库里的索引（messages + sessions 行）；磁盘会话文件由调用方处理。
pub fn session_remove(project_slug: &str, name: &str) -> Result<bool, String> {
    let c = conn()?;
    let rows = c.query(
        "SELECT id FROM sessions WHERE project_slug=? AND name=? LIMIT 1;",
        &[Some(project_slug), Some(name)],
    )?;
    let Some(id) = rows.first().and_then(|r| r.first().and_then(|x| x.clone())) else {
        return Ok(false);
    };
    c.exec_params("DELETE FROM messages WHERE session_id=?;", &[Some(&id)])?;
    c.exec_params("DELETE FROM sessions WHERE id=?;", &[Some(&id)])?;
    Ok(true)
}

/// 某项目下置顶的会话名列表（存在 settings 表，键 `pinned_sessions:<slug>`）。
pub fn pinned_sessions(project_slug: &str) -> Vec<String> {
    let key = format!("pinned_sessions:{}", project_slug);
    let raw = match setting(&key) {
        Ok(Some(v)) => v,
        _ => return Vec::new(),
    };
    match json::parse(&raw) {
        Ok(Json::Arr(items)) => items
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// 置顶 / 取消置顶一个会话，返回更新后的置顶列表。
pub fn set_session_pinned(project_slug: &str, name: &str, pinned: bool) -> Result<Vec<String>, String> {
    let mut list = pinned_sessions(project_slug);
    list.retain(|s| s != name);
    if pinned {
        list.insert(0, name.to_string());
    }
    let arr = Json::Arr(list.iter().map(|s| Json::Str(s.clone())).collect());
    set_setting(&format!("pinned_sessions:{}", project_slug), &arr.to_compact())?;
    Ok(list)
}

/* ---------------------------- 工具调用记录 ---------------------------- */

pub fn record_tool_run(project_slug: &str, session: &str, tool: &str, ok: bool, summary: &str) -> Result<(), String> {
    let c = conn()?;
    c.exec_params(
        "INSERT INTO tool_runs(project_slug, session_name, tool, ok, summary, ts) VALUES(?,?,?,?,?,?);",
        &[
            Some(project_slug),
            Some(session),
            Some(tool),
            Some(if ok { "1" } else { "0" }),
            Some(&summary.chars().take(600).collect::<String>()),
            Some(&now_ts().to_string()),
        ],
    )
}

pub fn recent_tool_runs(project_slug: &str, limit: usize) -> Result<Vec<Json>, String> {
    let c = conn()?;
    let rows = c.query(
        "SELECT tool, ok, summary, ts, session_name FROM tool_runs WHERE project_slug=? ORDER BY id DESC LIMIT ?;",
        &[Some(project_slug), Some(&limit.to_string())],
    )?;
    Ok(rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set("tool", Json::Str(r.first().and_then(|x| x.clone()).unwrap_or_default()));
            o.set(
                "ok",
                Json::Bool(r.get(1).and_then(|x| x.clone()).map(|s| s == "1").unwrap_or(false)),
            );
            o.set("summary", Json::Str(r.get(2).and_then(|x| x.clone()).unwrap_or_default()));
            o.set(
                "ts",
                Json::Num(r.get(3).and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0.0)),
            );
            o.set("session", Json::Str(r.get(4).and_then(|x| x.clone()).unwrap_or_default()));
            o
        })
        .collect())
}

/* ----------------------------- token 用量 ----------------------------- */

pub fn record_usage(
    project_slug: &str,
    session: &str,
    model: &str,
    route: &str,
    prompt: f64,
    completion: f64,
    source: &str,
) -> Result<(), String> {
    let c = conn()?;
    let p = prompt.round().max(0.0) as i64;
    let k = completion.round().max(0.0) as i64;
    c.exec_params(
        "INSERT INTO token_usage(project_slug, session_name, model, route, prompt, completion, total, source, ts)
         VALUES(?,?,?,?,?,?,?,?,?);",
        &[
            Some(project_slug),
            Some(session),
            Some(model),
            Some(route),
            Some(&p.to_string()),
            Some(&k.to_string()),
            Some(&(p + k).to_string()),
            Some(source),
            Some(&now_ts().to_string()),
        ],
    )
}

fn col_num(r: &crate::db::Row, i: usize) -> f64 {
    r.get(i)
        .and_then(|x| x.clone())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0)
}

/// 用量汇总：`session` 为空表示整个项目。返回总量 + 按会话/按模型分组 + 最近明细。
pub fn usage_summary(project_slug: &str, session: &str, limit: usize) -> Result<Json, String> {
    let c = conn()?;
    let rows = c.query(
        "SELECT COUNT(*), COALESCE(SUM(prompt),0), COALESCE(SUM(completion),0),
                COALESCE(SUM(total),0),
                COALESCE(SUM(CASE WHEN source='api' THEN 1 ELSE 0 END),0)
         FROM token_usage WHERE project_slug=? AND (?='' OR session_name=?);",
        &[Some(project_slug), Some(session), Some(session)],
    )?;
    let r = rows.first().cloned().unwrap_or_default();
    let calls = col_num(&r, 0);
    let prompt = col_num(&r, 1);
    let completion = col_num(&r, 2);
    let total = col_num(&r, 3);
    let api_calls = col_num(&r, 4);

    let mut out = Json::obj();
    out.set("project", Json::Str(project_slug.to_string()));
    out.set("session", Json::Str(session.to_string()));
    out.set("calls", Json::Num(calls));
    out.set("prompt", Json::Num(prompt));
    out.set("completion", Json::Num(completion));
    out.set("total", Json::Num(total));
    let source = if calls <= 0.0 {
        "none"
    } else if api_calls >= calls {
        "api"
    } else if api_calls <= 0.0 {
        "estimate"
    } else {
        "mixed"
    };
    out.set("source", Json::Str(source.into()));

    let by_session = c.query(
        "SELECT session_name, COUNT(*), COALESCE(SUM(prompt),0), COALESCE(SUM(completion),0),
                COALESCE(SUM(total),0), COALESCE(MAX(ts),0)
         FROM token_usage WHERE project_slug=? AND (?='' OR session_name=?)
         GROUP BY session_name ORDER BY SUM(total) DESC LIMIT ?;",
        &[Some(project_slug), Some(session), Some(session), Some(&limit.to_string())],
    )?;
    out.set(
        "by_session",
        Json::Arr(
            by_session
                .iter()
                .map(|r| {
                    let mut o = Json::obj();
                    o.set("session", Json::Str(r.first().and_then(|x| x.clone()).unwrap_or_default()));
                    o.set("calls", Json::Num(col_num(r, 1)));
                    o.set("prompt", Json::Num(col_num(r, 2)));
                    o.set("completion", Json::Num(col_num(r, 3)));
                    o.set("total", Json::Num(col_num(r, 4)));
                    o.set("last_ts", Json::Num(col_num(r, 5)));
                    o
                })
                .collect(),
        ),
    );

    let by_model = c.query(
        "SELECT model, COUNT(*), COALESCE(SUM(total),0)
         FROM token_usage WHERE project_slug=? AND (?='' OR session_name=?)
         GROUP BY model ORDER BY SUM(total) DESC LIMIT ?;",
        &[Some(project_slug), Some(session), Some(session), Some(&limit.to_string())],
    )?;
    out.set(
        "by_model",
        Json::Arr(
            by_model
                .iter()
                .map(|r| {
                    let mut o = Json::obj();
                    o.set("model", Json::Str(r.first().and_then(|x| x.clone()).unwrap_or_default()));
                    o.set("calls", Json::Num(col_num(r, 1)));
                    o.set("total", Json::Num(col_num(r, 2)));
                    o
                })
                .collect(),
        ),
    );

    let recent = c.query(
        "SELECT ts, session_name, model, route, prompt, completion, total, source
         FROM token_usage WHERE project_slug=? AND (?='' OR session_name=?)
         ORDER BY id DESC LIMIT ?;",
        &[Some(project_slug), Some(session), Some(session), Some(&limit.to_string())],
    )?;
    out.set(
        "recent",
        Json::Arr(
            recent
                .iter()
                .map(|r| {
                    let mut o = Json::obj();
                    o.set("ts", Json::Num(col_num(r, 0)));
                    o.set("session", Json::Str(r.get(1).and_then(|x| x.clone()).unwrap_or_default()));
                    o.set("model", Json::Str(r.get(2).and_then(|x| x.clone()).unwrap_or_default()));
                    o.set("route", Json::Str(r.get(3).and_then(|x| x.clone()).unwrap_or_default()));
                    o.set("prompt", Json::Num(col_num(r, 4)));
                    o.set("completion", Json::Num(col_num(r, 5)));
                    o.set("total", Json::Num(col_num(r, 6)));
                    o.set("source", Json::Str(r.get(7).and_then(|x| x.clone()).unwrap_or_default()));
                    o
                })
                .collect(),
        ),
    );
    Ok(out)
}

/* ------------------------------ 长期记忆 ------------------------------ */

pub fn memory_add(project_slug: &str, text: &str) -> Result<(), String> {
    let c = conn()?;
    c.exec_params(
        "INSERT INTO memories(project_slug, ts, text) VALUES(?,?,?);",
        &[Some(project_slug), Some(&now_ts().to_string()), Some(text)],
    )
}

pub fn memory_list(project_slug: &str, limit: usize) -> Result<Vec<Json>, String> {
    let c = conn()?;
    let rows = c.query(
        "SELECT ts, text FROM memories WHERE project_slug=? ORDER BY id DESC LIMIT ?;",
        &[Some(project_slug), Some(&limit.to_string())],
    )?;
    let mut items: Vec<Json> = rows
        .iter()
        .map(|r| {
            let mut o = Json::obj();
            o.set(
                "ts",
                Json::Num(r.first().and_then(|x| x.clone()).and_then(|s| s.parse().ok()).unwrap_or(0.0)),
            );
            o.set("text", Json::Str(r.get(1).and_then(|x| x.clone()).unwrap_or_default()));
            o
        })
        .collect();
    items.reverse();
    Ok(items)
}

/// 只给测试与排障用：返回某张表的行数。
#[allow(dead_code)]
pub fn count(table: &str) -> Result<i64, String> {
    let c = conn()?;
    let sql = format!("SELECT COUNT(*) FROM {};", table);
    let rows: Rows = c.query(&sql, &[])?;
    Ok(rows
        .first()
        .and_then(|r| r.first().and_then(|x| x.clone()))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_env(tag: &str) -> (PathBuf, crate::db::TestDbGuard) {
        let guard = crate::db::TestDbGuard::new(tag);
        if !crate::db::available() {
            return (PathBuf::new(), guard);
        }
        (guard.dir().to_path_buf(), guard)
    }

    #[test]
    fn project_registry_and_slug() {
        let (dir, _guard) = setup_env("proj");
        if dir.as_os_str().is_empty() {
            return;
        }
        let p = create_project("无人机 A", Some("drone-a"), None).unwrap();
        assert_eq!(p.slug, "drone-a");
        assert!(Path::new(&p.root).is_dir());
        assert_eq!(active_project().unwrap().unwrap().slug, "drone-a");
        let p2 = create_project("外壳", None, Some(dir.join("shell").to_string_lossy().as_ref())).unwrap();
        assert_eq!(p2.slug, "shell");
        assert_eq!(list_projects().unwrap().len(), 2);
        set_active_project("drone-a").unwrap();
        assert_eq!(active_project().unwrap().unwrap().slug, "drone-a");
        assert_eq!(slugify("Hello 世界!!"), "hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn routes_order_and_fallback_marks() {
        let (dir, _guard) = setup_env("route");
        if dir.as_os_str().is_empty() {
            return;
        }
        let a = add_route("本地", "http://127.0.0.1:8090/v1", "", "m1", None, None).unwrap();
        let b = add_route("云端", "https://api.example.com/v1", "sk-secret-123456", "m2", None, None).unwrap();
        assert!(b.priority > a.priority);
        assert!(a.is_local());
        assert!(!b.is_local());
        let js = b.to_json(true);
        assert_eq!(js.get("api_key").and_then(|x| x.as_str()), Some("sk-…3456"));
        mark_route(a.id, false, "connection refused").unwrap();
        let a2 = route_by_id(a.id).unwrap().unwrap();
        assert_eq!(a2.fail_count, 1);
        assert_eq!(a2.last_status, "fail");
        mark_route(a.id, true, "").unwrap();
        assert_eq!(route_by_id(a.id).unwrap().unwrap().fail_count, 0);
        let moved = move_route(b.id, true).unwrap();
        assert_eq!(moved[0].id, b.id);
        assert!(delete_route(a.id).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wp2_old_route_table_is_migrated_without_losing_rows_or_user_version() {
        let (_dir, _guard) = setup_env("wp2-route-migration");
        if !crate::db::available() {
            return;
        }
        let c = Conn::open().unwrap();
        c.exec(
            "CREATE TABLE model_routes(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                label TEXT NOT NULL,
                base_url TEXT NOT NULL,
                api_key TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                priority INTEGER NOT NULL DEFAULT 100,
                enabled INTEGER NOT NULL DEFAULT 1,
                timeout_s INTEGER NOT NULL DEFAULT 120,
                last_status TEXT NOT NULL DEFAULT 'idle',
                last_error TEXT NOT NULL DEFAULT '',
                last_ok_at REAL NOT NULL DEFAULT 0,
                fail_count INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO model_routes(label, base_url, api_key, model, priority, enabled)
            VALUES ('旧本地', 'http://127.0.0.1:8090/v1', 'sk-old-secret-9876', 'old-model', 7, 1);
            PRAGMA user_version=0;",
        )
        .unwrap();
        drop(c);

        let routes = list_routes(false).unwrap();
        assert_eq!(routes.len(), 1);
        let r = &routes[0];
        assert_eq!(r.label, "旧本地");
        assert_eq!(r.base_url, "http://127.0.0.1:8090/v1");
        assert_eq!(r.api_key, "sk-old-secret-9876");
        assert_eq!(r.model, "old-model");
        assert_eq!(r.priority, 7);
        assert_eq!(r.provider, "");
        assert_eq!(r.context_window, 0);
        assert_eq!(r.max_output_tokens, 0);
        assert!(r.context_auto);
        assert_eq!(r.llama_path, "");
        assert_eq!(r.model_path, "");
        assert_eq!(r.gpu_device, "");

        let c = Conn::open().unwrap();
        let cols = c.query("PRAGMA table_info(model_routes);", &[]).unwrap();
        let names: Vec<String> = cols.iter().filter_map(|row| row.get(1).cloned().flatten()).collect();
        for expected in [
            "provider",
            "context_window",
            "max_output_tokens",
            "context_auto",
            "llama_path",
            "model_path",
            "gpu_device",
        ] {
            assert!(names.iter().any(|n| n == expected), "缺少列 {expected}: {names:?}");
        }
        let version = c.query("PRAGMA user_version;", &[]).unwrap();
        assert_eq!(version[0][0].as_deref(), Some("0"));
        drop(c);
        // 再开一次：迁移必须幂等，不能重复 ALTER。
        assert_eq!(list_routes(false).unwrap().len(), 1);
    }

    #[test]
    fn wp2_route_json_and_empty_api_key_update_preserve_secret() {
        let (_dir, _guard) = setup_env("wp2-route-json");
        if !crate::db::available() {
            return;
        }
        let r = add_route_ex(NewRoute {
            label: "Vulkan".into(),
            base_url: "http://127.0.0.1:8090/v1".into(),
            api_key: "sk-secret-123456".into(),
            model: "qwen-q4".into(),
            priority: Some(1),
            timeout_s: Some(30),
            provider: Some("llama.cpp".into()),
            context_window: Some(8192),
            max_output_tokens: Some(2048),
            context_auto: Some(true),
            llama_path: Some("llama-server.exe".into()),
            model_path: Some("qwen-q4.gguf".into()),
            gpu_device: Some("Vulkan0".into()),
        })
        .unwrap();
        let js = r.to_json(true);
        for (key, expected) in [
            ("provider", "llama.cpp"),
            ("llama_path", "llama-server.exe"),
            ("model_path", "qwen-q4.gguf"),
            ("gpu_device", "Vulkan0"),
        ] {
            assert_eq!(js.get(key).and_then(|x| x.as_str()), Some(expected), "{key}");
        }
        assert_eq!(js.get("context_window").and_then(|x| x.as_f64()), Some(8192.0));
        assert_eq!(js.get("max_output_tokens").and_then(|x| x.as_f64()), Some(2048.0));
        assert_eq!(js.get("context_auto").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(js.get("is_local").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(js.get("reachable_known").and_then(|x| x.as_bool()), Some(false));
        assert!(js.get("reachable").map(|x| x.is_null()).unwrap_or(false));
        assert_eq!(js.get("api_key").and_then(|x| x.as_str()), Some("sk-…3456"));
        let masked = js.to_compact();
        assert!(!masked.contains("sk-secret-123456"));

        let updated = update_route_ex(r.id, RouteUpdate {
            api_key: Some(String::new()),
            context_window: Some(16384),
            gpu_device: Some("Vulkan1".into()),
            ..RouteUpdate::default()
        })
        .unwrap();
        assert_eq!(updated.api_key, "sk-secret-123456");
        assert_eq!(updated.context_window, 16384);
        assert_eq!(updated.gpu_device, "Vulkan1");
        assert_eq!(updated.max_output_tokens, 2048);
        assert_eq!(updated.model, "qwen-q4");

        let masked = r.to_json(true).get("api_key").and_then(|x| x.as_str()).unwrap().to_string();
        let updated = update_route_ex(r.id, RouteUpdate {
            api_key: Some(masked),
            ..RouteUpdate::default()
        }).unwrap();
        assert_eq!(updated.api_key, "sk-secret-123456");
        let cleared = update_route_ex(r.id, RouteUpdate {
            clear_api_key: true,
            ..RouteUpdate::default()
        }).unwrap();
        assert_eq!(cleared.api_key, "");
    }

    #[test]
    fn session_roundtrip_preserves_tool_calls() {
        let (dir, _guard) = setup_env("sess");
        if dir.as_os_str().is_empty() {
            return;
        }
        let id = session_get_or_create("p1", "main").unwrap();
        let mut assistant = Json::obj();
        assistant.set("role", Json::Str("assistant".into()));
        assistant.set("content", Json::Null);
        assistant.set(
            "tool_calls",
            Json::Arr(vec![json::parse(r#"{"id":"c1","type":"function","function":{"name":"gates.open","arguments":"{}"}}"#).unwrap()]),
        );
        let msgs = vec![
            json::parse(r#"{"role":"system","content":"sys"}"#).unwrap(),
            assistant,
            json::parse(r#"{"role":"tool","tool_call_id":"c1","name":"gates.open","content":"ok"}"#).unwrap(),
        ];
        let mut state = Json::obj();
        state.set("pending", Json::Null);
        session_save(id, &msgs, &state).unwrap();
        let s = session_load("p1", "main").unwrap().unwrap();
        assert_eq!(s.messages.len(), 3);
        assert!(s.messages[1].get("tool_calls").is_some());
        assert_eq!(s.state.get("pending"), Some(&Json::Null));
        let list = session_list("p1", 10).unwrap();
        assert_eq!(list.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_records_roll_up_by_project_and_session() {
        let (dir, _guard) = setup_env("usage");
        if dir.as_os_str().is_empty() {
            return;
        }
        record_usage("p1", "main", "m1", "本机", 100.0, 20.0, "api").unwrap();
        record_usage("p1", "main", "m1", "本机", 30.0, 5.0, "estimate").unwrap();
        record_usage("p1", "other", "m2", "云", 7.0, 3.0, "api").unwrap();
        record_usage("p2", "main", "m1", "本机", 999.0, 1.0, "api").unwrap();

        let all = usage_summary("p1", "", 10).unwrap();
        assert_eq!(all.get("calls").and_then(|x| x.as_f64()), Some(3.0));
        assert_eq!(all.get("total").and_then(|x| x.as_f64()), Some(165.0));
        assert_eq!(all.get("source").and_then(|x| x.as_str()), Some("mixed"));
        assert_eq!(
            all.get("by_session").and_then(|x| x.as_arr()).map(|a| a.len()),
            Some(2)
        );

        let one = usage_summary("p1", "main", 10).unwrap();
        assert_eq!(one.get("calls").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(one.get("prompt").and_then(|x| x.as_f64()), Some(130.0));
        assert_eq!(one.get("completion").and_then(|x| x.as_f64()), Some(25.0));
        assert_eq!(
            one.get("recent").and_then(|x| x.as_arr()).map(|a| a.len()),
            Some(2)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_projects_table_gets_pin_archive_columns_and_flags_work() {
        let (dir, _guard) = setup_env("project-flags");
        if !crate::db::available() {
            return;
        }
        // 先让 schema 建出来，再模拟 0.4.3 之前的旧库：projects 表没有 pinned / archived 列
        let _ = list_projects().unwrap();
        let c = Conn::open().unwrap();
        c.exec(
            "DROP TABLE projects;
             CREATE TABLE projects(
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                slug TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                root TEXT NOT NULL UNIQUE,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL
             );
             INSERT INTO projects(slug, name, root, created_at, updated_at)
             VALUES ('old', '旧项目', '/tmp/old-project', 1, 1);",
        )
        .unwrap();
        drop(c);

        let list = list_projects().unwrap();
        assert_eq!(list.len(), 1);
        assert!(!list[0].pinned);
        assert!(!list[0].archived);
        assert_eq!(active_project().unwrap().unwrap().slug, "old");

        let p = set_project_flags("old", Some(true), None).unwrap();
        assert!(p.pinned && !p.archived);
        let p = set_project_flags("old", None, Some(true)).unwrap();
        assert!(p.pinned && p.archived);
        // 活动项目被归档后不再作为 active 的兜底
        let second_root = dir.join("new-one-project");
        let second = create_project("新项目", Some("new-one"), Some(second_root.to_string_lossy().as_ref())).unwrap();
        set_project_flags("old", None, Some(true)).unwrap();
        assert_eq!(active_project().unwrap().unwrap().slug, second.slug);
        let _ = delete_project("old").unwrap();
        assert!(project_by_slug("old").unwrap().is_none());
    }

    #[test]
    fn pinned_sessions_setting_roundtrip() {
        let (_dir, _guard) = setup_env("pinned-sessions");
        if !crate::db::available() {
            return;
        }
        assert!(pinned_sessions("myproj").is_empty());
        let l = set_session_pinned("myproj", "a", true).unwrap();
        assert_eq!(l, vec!["a".to_string()]);
        let l = set_session_pinned("myproj", "b", true).unwrap();
        assert_eq!(l, vec!["b".to_string(), "a".to_string()]);
        let l = set_session_pinned("myproj", "a", false).unwrap();
        assert_eq!(l, vec!["b".to_string()]);
        // 不同项目互不影响
        assert!(pinned_sessions("other").is_empty());
    }
}
