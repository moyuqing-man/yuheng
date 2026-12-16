//! 工作区级工具：多项目、首启向导、模型路由管理。
//!
//! 这些能力跨项目（数据库在用户目录），所以 root 参数只用来做兜底与相对路径展示；
//! 真正生效的项目根由 `store::active_project()` 决定。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::agent;
use crate::db;
use crate::json::Json;
use crate::store;
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key).map(|s| s.trim()).filter(|s| !s.is_empty())
}

/// 扫一眼项目根：交付包数量、通过数量，用来在项目列表里给个状态。
fn deliverables_summary(root: &Path) -> Json {
    let mut items: Vec<Json> = Vec::new();
    let dir = root.join("deliverables");
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_dir() {
                continue;
            }
            let report = p.join("chain_report.json");
            if !report.is_file() {
                continue;
            }
            let pass = std::fs::read_to_string(&report)
                .ok()
                .and_then(|t| crate::json::parse(t.trim_start_matches('\u{feff}')).ok())
                .and_then(|v| v.get("pass").and_then(|x| x.as_bool()))
                .unwrap_or(false);
            let mut o = Json::obj();
            o.set(
                "name",
                Json::Str(ent.file_name().to_string_lossy().to_string()),
            );
            o.set("pass", Json::Bool(pass));
            items.push(o);
        }
    }
    let total = items.len();
    let passed = items
        .iter()
        .filter(|x| x.get("pass").and_then(|b| b.as_bool()).unwrap_or(false))
        .count();
    let mut o = Json::obj();
    o.set("exists", Json::Bool(root.is_dir()));
    o.set("deliverables", Json::Arr(items));
    o.set("deliverable_count", Json::Num(total as f64));
    o.set("deliverable_pass", Json::Num(passed as f64));
    o
}

fn project_json(p: &store::Project, active_slug: &str) -> Json {
    let mut o = p.to_json();
    o.set("active", Json::Bool(p.slug == active_slug));
    let summary = deliverables_summary(&p.root_path());
    for key in ["exists", "deliverable_count", "deliverable_pass"] {
        if let Some(v) = summary.get(key) {
            o.set(key, v.clone());
        }
    }
    o
}

fn fallback_projects(root: &Path) -> Vec<store::Project> {
    // 数据库不可用时至少把启动目录当成一个项目，界面不至于空白
    let name = root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "当前项目".to_string());
    vec![store::Project {
        slug: store::slugify(&name),
        name,
        root: root.to_string_lossy().to_string(),
        created_at: 0.0,
        updated_at: 0.0,
    }]
}

fn projects_or_fallback(root: &Path) -> (Vec<store::Project>, bool) {
    match store::list_projects() {
        Ok(list) if !list.is_empty() => (list, true),
        _ => (fallback_projects(root), false),
    }
}

pub fn project_list(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let (projects, db_ok) = projects_or_fallback(root);
    let active = store::active_project()
        .ok()
        .flatten()
        .map(|p| p.slug)
        .or_else(|| projects.first().map(|p| p.slug.clone()))
        .unwrap_or_default();
    let mut out = Json::obj();
    out.set("db", Json::Bool(db_ok && db::available()));
    out.set(
        "db_path",
        Json::Str(db::default_path().display().to_string()),
    );
    out.set("active", Json::Str(active.clone()));
    out.set("count", Json::Num(projects.len() as f64));
    out.set(
        "projects",
        Json::Arr(projects.iter().map(|p| project_json(p, &active)).collect()),
    );
    Ok(out)
}

pub fn project_current(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let active = store::active_project().ok().flatten();
    let mut out = match active {
        Some(p) => {
            let mut o = project_json(&p, &p.slug);
            o.set("source", Json::Str("sqlite".into()));
            o
        }
        None => {
            let p = fallback_projects(root).remove(0);
            let mut o = project_json(&p, &p.slug);
            o.set("source", Json::Str("fallback".into()));
            o
        }
    };
    let summary = deliverables_summary(Path::new(
        out.get("root").and_then(|x| x.as_str()).unwrap_or("."),
    ));
    for key in ["deliverables", "deliverable_count", "deliverable_pass"] {
        if let Some(v) = summary.get(key) {
            out.set(key, v.clone());
        }
    }
    Ok(out)
}

pub fn project_create(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let name = arg(args, "name").ok_or_else(|| err("arg", "缺少 name（项目名）"))?;
    let slug = arg(args, "slug");
    let path = arg(args, "path");
    let p = store::create_project(name, slug, path)
        .map_err(|e| err("db", format!("创建项目失败：{}", e)))?;
    let mut out = project_json(&p, &p.slug);
    out.set("created", Json::Bool(true));
    out.set("note", Json::Str("已设为当前项目；对话与产物都会记在这个项目下。".into()));
    let _ = root;
    Ok(out)
}

pub fn project_switch(_root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let slug = arg(args, "slug")
        .or_else(|| arg(args, "project"))
        .ok_or_else(|| err("arg", "缺少 slug（项目标识）"))?;
    let p = store::set_active_project(slug).map_err(|e| err("db", e))?;
    let _ = ensure_sessions_dir(&p.root_path());
    let mut out = project_json(&p, &p.slug);
    out.set("switched", Json::Bool(true));
    Ok(out)
}

/* ------------------------------ 首启向导 ------------------------------ */

pub fn setup_state(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let db_ok = db::available();
    let done = store::setting("setup_done").ok().flatten().as_deref() == Some("1");
    let (projects, _) = projects_or_fallback(root);
    let active = store::active_project().ok().flatten();
    let routes = store::list_routes(false).unwrap_or_default();

    // 模型这步：有启用的路由，或旧配置文件里已经填了 base_url
    let legacy_base = agent::load_config(root)
        .get("base_url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let model_ready = routes.iter().any(|r| r.enabled) || !legacy_base.is_empty();
    let project_ready = !projects.is_empty();

    let mut steps = Json::obj();
    steps.set("project", Json::Bool(project_ready));
    steps.set("model", Json::Bool(model_ready));

    let hint = if !db_ok {
        "这台机器没有 winsqlite3.dll（需要 Win10 1803+）：项目/会话会退回文件存储。"
    } else if !model_ready {
        "还差一步：配一条模型路由（本地 llama.cpp 或云端 OpenAI 兼容接口都行）。"
    } else if !project_ready {
        "还差一步：建一个项目，或直接用当前目录。"
    } else {
        "都就绪了：可以直接在对话里让 agent 查本机交付包。"
    };

    let mut out = Json::obj();
    out.set("done", Json::Bool(done));
    out.set("first_run", Json::Bool(!done));
    out.set("steps", steps);
    out.set("hint", Json::Str(hint.into()));
    out.set(
        "db",
        {
            let mut d = Json::obj();
            d.set("available", Json::Bool(db_ok));
            d.set("path", Json::Str(db::default_path().display().to_string()));
            d
        },
    );
    out.set(
        "projects",
        Json::Arr(
            projects
                .iter()
                .map(|p| project_json(p, active.as_ref().map(|a| a.slug.as_str()).unwrap_or("")))
                .collect(),
        ),
    );
    out.set(
        "routes",
        Json::Arr(routes.iter().map(|r| r.to_json(true)).collect()),
    );
    out.set("route_count", Json::Num(routes.len() as f64));
    match &active {
        Some(a) => out.set("active", a.to_json()),
        None => out.set("active", Json::Null),
    };
    Ok(out)
}

pub fn setup_complete(_root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    store::set_setting("setup_done", "1").map_err(|e| err("db", e))?;
    store::set_setting("setup_done_at", &format!("{}", store::now_ts())).map_err(|e| err("db", e))?;
    let mut out = Json::obj();
    out.set("done", Json::Bool(true));
    out.set("note", Json::Str("向导已标记完成；以后可在「设置」里重新打开。".into()));
    Ok(out)
}

/* ------------------------------ 会话列表 ------------------------------ */

/// 工作区里的对话目录：`<root>/.yuheng/sessions`。
fn ensure_sessions_dir(root: &Path) -> PathBuf {
    let dir = root.join(".yuheng").join("sessions");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn session_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let limit = arg(args, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(30)
        .clamp(1, 100);
    let active = store::active_project().ok().flatten();
    let slug = active
        .as_ref()
        .map(|p| p.slug.clone())
        .unwrap_or_else(|| store::slugify(&root.to_string_lossy()));
    let ws_root = match &active {
        Some(p) if Path::new(&p.root).is_dir() => PathBuf::from(&p.root),
        _ => root.to_path_buf(),
    };
    let mut items = store::session_list(&slug, limit).unwrap_or_default();
    // 工作区目录里的 .yuheng/sessions/*.json 才是对话本体：库里没登记的文件也列出来
    let files = filesystem_sessions(&ws_root);
    let mut seen: Vec<String> = Vec::new();
    for it in items.iter_mut() {
        let name = it.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if files.iter().any(|f| f.get("name").and_then(|x| x.as_str()) == Some(name.as_str())) {
            it.set("file", Json::Bool(true));
        }
        seen.push(name);
    }
    for f in files {
        let name = f.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if !seen.iter().any(|s| s == &name) {
            items.push(f);
        }
    }
    items.sort_by(|a, b| {
        let at = a.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let bt = b.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        bt.partial_cmp(&at).unwrap_or(std::cmp::Ordering::Equal)
    });
    items.truncate(limit);
    let recent = store::recent_tool_runs(&slug, 10).unwrap_or_default();
    let mut out = Json::obj();
    out.set("project", Json::Str(slug));
    out.set("root", Json::Str(ws_root.to_string_lossy().to_string()));
    out.set(
        "dir",
        Json::Str(
            ensure_sessions_dir(&ws_root)
                .to_string_lossy()
                .to_string(),
        ),
    );
    out.set("count", Json::Num(items.len() as f64));
    out.set("sessions", Json::Arr(items));
    out.set("recent_tools", Json::Arr(recent));
    Ok(out)
}

/// 扫 `<root>/.yuheng/sessions/*.json`，回和 session.list 同口径的条目。
fn filesystem_sessions(root: &Path) -> Vec<Json> {
    let dir = root.join(".yuheng").join("sessions");
    let mut out: Vec<Json> = Vec::new();
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(_) => return out,
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() || p.extension().map(|e| e != "json").unwrap_or(true) {
            continue;
        }
        let body = match std::fs::read_to_string(&p)
            .ok()
            .and_then(|t| crate::json::parse(t.trim_start_matches('\u{feff}')).ok())
        {
            Some(v) => v,
            None => continue,
        };
        let msgs = body.get("messages").and_then(|m| m.as_arr());
        let count = msgs.map(|m| m.len()).unwrap_or(0);
        let last = msgs
            .and_then(|m| m.last())
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .chars()
            .take(60)
            .collect::<String>();
        let mut o = Json::obj();
        o.set(
            "name",
            Json::Str(
                p.file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
            ),
        );
        o.set(
            "updated_at",
            Json::Num(
                body.get("updated_at")
                    .and_then(|x| x.as_f64())
                    .unwrap_or_else(|| {
                        std::fs::metadata(&p)
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs_f64())
                            .unwrap_or(0.0)
                    }),
            ),
        );
        o.set("messages", Json::Num(count as f64));
        o.set("last", Json::Str(last));
        o.set("file", Json::Bool(true));
        o.set("source", Json::Str("file".into()));
        out.push(o);
    }
    out
}

/* ---------------------------- 模型路由管理 ---------------------------- */

fn routes_json(mask: bool) -> Json {
    match store::list_routes(false) {
        Ok(list) => Json::Arr(list.iter().map(|r| r.to_json(mask)).collect()),
        Err(_) => Json::Arr(vec![]),
    }
}

pub fn model_routes(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let action = arg(args, "action").unwrap_or("list");
    if action != "list" {
        return Err(err(
            "usage",
            "model.routes 是只读视图；增删改请用 model.route.set",
        ));
    }
    let mut a = args.clone();
    a.insert("action".to_string(), "list".to_string());
    model_routes_inner(root, &a)
}

/// 写入口（HTTP POST /model/routes、CLI model add/rm/up/down/test）。
pub fn model_routes_write(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    model_routes_inner(root, args)
}

fn model_routes_inner(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let action = arg(args, "action").unwrap_or("list");
    let mut out = Json::obj();
    out.set("action", Json::Str(action.to_string()));

    match action {
        "list" => {}
        "add" => {
            let base = arg(args, "base_url").ok_or_else(|| err("arg", "缺少 base_url"))?;
            let label = arg(args, "label").unwrap_or("");
            let key = arg(args, "api_key").unwrap_or("");
            let model = arg(args, "model").unwrap_or("");
            let priority = arg(args, "priority").and_then(|s| s.parse().ok());
            let timeout = arg(args, "timeout").and_then(|s| s.parse().ok());
            let r = store::add_route(label, base, key, model, priority, timeout)
                .map_err(|e| err("db", e))?;
            out.set("route", r.to_json(true));
        }
        "update" => {
            let id = arg(args, "id")
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| err("arg", "缺少 id"))?;
            let enabled = arg(args, "enabled").map(|s| s == "1" || s == "true");
            let priority = arg(args, "priority").and_then(|s| s.parse().ok());
            let timeout = arg(args, "timeout").and_then(|s| s.parse().ok());
            let r = store::update_route(
                id,
                arg(args, "label"),
                arg(args, "base_url"),
                arg(args, "api_key"),
                arg(args, "model"),
                priority,
                enabled,
                timeout,
            )
            .map_err(|e| err("db", e))?;
            out.set("route", r.to_json(true));
        }
        "delete" | "remove" => {
            let id = arg(args, "id")
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| err("arg", "缺少 id"))?;
            let ok = store::delete_route(id).map_err(|e| err("db", e))?;
            out.set("deleted", Json::Bool(ok));
        }
        "move" => {
            let id = arg(args, "id")
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| err("arg", "缺少 id"))?;
            let up = arg(args, "dir").map(|s| s == "up").unwrap_or(true);
            let list = store::move_route(id, up).map_err(|e| err("db", e))?;
            out.set(
                "routes",
                Json::Arr(list.iter().map(|r| r.to_json(true)).collect()),
            );
            return Ok(out);
        }
        "test" => {
            let routes = store::list_routes(true).unwrap_or_default();
            if routes.is_empty() {
                return Err(err("config", "还没有可测试的路由"));
            }
            let only_id = arg(args, "id").and_then(|s| s.parse::<i64>().ok());
            let mut results: Vec<Json> = Vec::new();
            let mut any_ok = false;
            for r in routes {
                if let Some(id) = only_id {
                    if r.id != id {
                        continue;
                    }
                }
                let mut o = Json::obj();
                o.set("id", Json::Num(r.id as f64));
                o.set("label", Json::Str(r.label.clone()));
                match agent::test_route(&r) {
                    Ok((reply, ms)) => {
                        let _ = store::mark_route(r.id, true, "");
                        o.set("ok", Json::Bool(true));
                        o.set("reply", Json::Str(reply));
                        o.set("ms", Json::Num(ms as f64));
                        any_ok = true;
                    }
                    Err(e) => {
                        let _ = store::mark_route(r.id, false, &e.message);
                        o.set("ok", Json::Bool(false));
                        o.set("error", Json::Str(e.message));
                    }
                }
                results.push(o);
            }
            out.set("results", Json::Arr(results));
            out.set("ok", Json::Bool(any_ok));
            out.set("routes", routes_json(true));
            return Ok(out);
        }
        other => return Err(err("usage", format!("未知 action: {}", other))),
    }

    let _ = root;
    out.set("routes", routes_json(true));
    match store::active_project() {
        Ok(Some(p)) => {
            out.set("project", Json::Str(p.slug));
        }
        _ => {}
    }
    Ok(out)
}
