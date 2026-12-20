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
        pinned: false,
        archived: false,
    }]
}

fn apply_root_flags(o: &mut Json, root: &Path) -> bool {
    let exists = root.is_dir();
    o.set("root_exists", Json::Bool(exists));
    o.set("root_missing", Json::Bool(!exists));
    exists
}

fn mark_storage_error(out: &mut Json, error: &str) {
    out.set("degraded", Json::Bool(true));
    out.set(
        "storage_error",
        Json::Str(db::public_storage_error(error)),
    );
}

fn db_tool_error(error: &str) -> ToolError {
    err("db", db::public_storage_error(error))
}

/// `/health` 的活动项目字段。数据库不可用时明确给 `active_project=null` + storage_error，
/// 不把启动目录冒充成已登记活动项目。
pub fn project_health(fallback_root: &Path) -> Json {
    let mut out = Json::obj();
    out.set("root_missing", Json::Bool(false));
    out.set("root_exists", Json::Bool(fallback_root.is_dir()));
    match store::active_project() {
        Ok(Some(p)) => {
            let exists = p.root_path().is_dir();
            out.set("project", Json::Str(p.slug.clone()));
            out.set("project_name", Json::Str(p.name.clone()));
            out.set("root_missing", Json::Bool(!exists));
            out.set("root_exists", Json::Bool(exists));
            let mut value = p.to_json();
            value.set("root_exists", Json::Bool(exists));
            value.set("root_missing", Json::Bool(!exists));
            out.set("active_project", value);
        }
        Ok(None) => {
            out.set("active_project", Json::Null);
        }
        Err(error) => {
            out.set("active_project", Json::Null);
            mark_storage_error(&mut out, &error);
        }
    }
    out
}

pub fn project_list(_root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let listed = store::list_projects();
    let active_result = store::active_project();
    let active = match &active_result {
        Ok(Some(p)) => Some(p.slug.clone()),
        _ => None,
    };
    let mut out = Json::obj();
    let mut storage_error = None;
    let empty_projects = Vec::new();
    let projects = match &listed {
        Ok(list) => list,
        Err(error) => {
            storage_error = Some(error.clone());
            &empty_projects
        }
    };
    if let Err(error) = &active_result {
        if storage_error.is_none() {
            storage_error = Some(error.clone());
        }
    }
    out.set(
        "db",
        Json::Bool(db::available() && storage_error.is_none()),
    );
    out.set(
        "db_available",
        Json::Bool(db::available() && storage_error.is_none()),
    );
    out.set(
        "db_path",
        Json::Str(db::default_path().display().to_string()),
    );
    out.set(
        "active",
        Json::Str(active.clone().unwrap_or_default()),
    );
    out.set("count", Json::Num(projects.len() as f64));
    out.set(
        "projects",
        Json::Arr(projects.iter().map(|p| project_json(p, active.as_deref().unwrap_or(""))).collect()),
    );
    out.set("empty", Json::Bool(listed.as_ref().map(|v| v.is_empty()).unwrap_or(false)));
    out.set("degraded", Json::Bool(storage_error.is_some()));
    if let Some(error) = storage_error {
        mark_storage_error(&mut out, &error);
    }
    Ok(out)
}

pub fn project_current(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let active = store::active_project().map_err(|e| db_tool_error(&e))?;
    let listed = store::list_projects();
    let mut out = match active {
        Some(p) => {
            let mut o = project_json(&p, &p.slug);
            o.set("source", Json::Str("sqlite".into()));
            apply_root_flags(&mut o, &p.root_path());
            o
        }
        None => {
            // 空库可以显式回退到启动目录，但必须标明未登记，不能伪装成 SQLite 当前项目。
            let p = fallback_projects(root).remove(0);
            let mut o = project_json(&p, "");
            o.set("source", Json::Str("fallback".into()));
            o.set("registered", Json::Bool(false));
            apply_root_flags(&mut o, root);
            o
        }
    };
    if out.get("registered").is_none() {
        out.set("registered", Json::Bool(true));
    }
    match &listed {
        Ok(projects) => {
            let active_slug = out.get("slug").and_then(|x| x.as_str()).unwrap_or("");
            out.set(
                "projects",
                Json::Arr(projects.iter().map(|p| project_json(p, active_slug)).collect()),
            );
            out.set("projects_known", Json::Bool(true));
        }
        Err(error) => {
            out.set("projects", Json::Arr(vec![]));
            out.set("projects_known", Json::Bool(false));
            mark_storage_error(&mut out, error);
        }
    }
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
    if let Some(existing) = store::project_by_slug(slug).map_err(|e| err("db", e))? {
        if existing.archived {
            return Err(err("archived", "该工作区已归档：请先在「切换工作区」里点「恢复」，再切换"));
        }
    }
    let p = store::set_active_project(slug).map_err(|e| err("db", e))?;
    let _ = ensure_sessions_dir(&p.root_path());
    let mut out = project_json(&p, &p.slug);
    out.set("switched", Json::Bool(true));
    Ok(out)
}

/// 工作区管理（控制面）：置顶 / 取消置顶 / 归档 / 恢复 / 删除登记。
/// 当前活动工作区不允许归档或删除（必须先切到别的工作区），避免把自己关在门外。
pub fn project_manage(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let action = arg(args, "action").unwrap_or("").to_ascii_lowercase();
    let slug = arg(args, "slug").ok_or_else(|| err("arg", "缺少 slug（项目标识）"))?;
    let p = store::project_by_slug(slug)
        .map_err(|e| err("db", e))?
        .ok_or_else(|| err("not_found", format!("工作区不存在：{}", slug)))?;
    let active = store::active_project().map_err(|e| err("db", e))?;
    let is_active = active.as_ref().map(|a| a.slug.as_str()) == Some(p.slug.as_str());
    let active_slug = active.as_ref().map(|a| a.slug.clone()).unwrap_or_default();
    match action.as_str() {
        "pin" | "unpin" => {
            let pin = action == "pin";
            let updated = store::set_project_flags(slug, Some(pin), None).map_err(|e| err("db", e))?;
            let _ = crate::audit::log(
                root,
                "project.manage",
                &[("action", Json::Str(action.clone())), ("slug", Json::Str(slug.to_string()))],
            );
            let mut out = project_json(&updated, &active_slug);
            out.set("action", Json::Str(action));
            Ok(out)
        }
        "archive" => {
            if is_active {
                return Err(err("active", "当前工作区不能归档：请先切换到别的工作区"));
            }
            let updated = store::set_project_flags(slug, None, Some(true)).map_err(|e| err("db", e))?;
            let _ = crate::audit::log(
                root,
                "project.manage",
                &[("action", Json::Str(action.clone())), ("slug", Json::Str(slug.to_string()))],
            );
            let mut out = updated.to_json();
            out.set("action", Json::Str(action));
            Ok(out)
        }
        "unarchive" => {
            let updated = store::set_project_flags(slug, None, Some(false)).map_err(|e| err("db", e))?;
            let _ = crate::audit::log(
                root,
                "project.manage",
                &[("action", Json::Str(action.clone())), ("slug", Json::Str(slug.to_string()))],
            );
            let mut out = updated.to_json();
            out.set("action", Json::Str(action));
            Ok(out)
        }
        "delete" => {
            if is_active {
                return Err(err("active", "当前工作区不能删除：请先切换到别的工作区"));
            }
            store::delete_project(slug).map_err(|e| err("db", e))?;
            let _ = crate::audit::log(
                root,
                "project.manage",
                &[("action", Json::Str(action.clone())), ("slug", Json::Str(slug.to_string()))],
            );
            let mut out = Json::obj();
            out.set("action", Json::Str(action));
            out.set("slug", Json::Str(slug.to_string()));
            out.set("deleted", Json::Bool(true));
            out.set("files_kept", Json::Bool(true));
            out.set("note", Json::Str("只从玉衡的工作区列表移除登记；磁盘目录与文件没有被删除".into()));
            Ok(out)
        }
        other => Err(err(
            "usage",
            format!("action 只能是 pin / unpin / archive / unarchive / delete，收到「{}」", other),
        )),
    }
}

/* ------------------------------ 首启向导 ------------------------------ */

pub fn setup_state(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let health = db::health();
    let mut storage_errors: Vec<String> = Vec::new();
    let done = match store::setting("setup_done") {
        Ok(value) => value.as_deref() == Some("1"),
        Err(error) => {
            storage_errors.push(error);
            false
        }
    };
    let projects_result = store::list_projects();
    let projects = match &projects_result {
        Ok(list) => list.as_slice(),
        Err(error) => {
            storage_errors.push(error.clone());
            &[]
        }
    };
    let active_result = store::active_project();
    let active = match &active_result {
        Ok(value) => value.clone(),
        Err(error) => {
            storage_errors.push(error.clone());
            None
        }
    };
    let routes_result = store::list_routes(false);
    let routes = match &routes_result {
        Ok(list) => list.as_slice(),
        Err(error) => {
            storage_errors.push(error.clone());
            &[]
        }
    };
    if !health.available {
        if let Some(error) = &health.error {
            storage_errors.push(error.clone());
        }
    }
    if let Some(error) = &health.schema_version_error {
        storage_errors.push(error.clone());
    }

    // 模型这步：有启用的路由，或配置文件里已经填了 base_url。
    // 路由查询失败时 routes_known=false，不能显示成“确认没有路由”。
    let legacy_base = agent::load_config(root)
        .get("base_url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let routes_known = routes_result.is_ok();
    let model_ready = routes.iter().any(|r| r.enabled) || !legacy_base.is_empty();
    let active_root_missing = active.as_ref().map(|p| !p.root_path().is_dir()).unwrap_or(false);
    let project_ready = active.as_ref().map(|p| p.root_path().is_dir()).unwrap_or(false);

    let mut steps = Json::obj();
    steps.set("project", Json::Bool(project_ready));
    steps.set("model", Json::Bool(model_ready));

    let hint = if health.available && !storage_errors.is_empty() {
        "部分项目或模型设置读取失败；请检查数据库结构与连接，当前空列表不代表没有数据。"
    } else if !health.available {
        "数据库当前不可用或不可写：项目、会话与模型路由可能无法读取；请检查 db.path 和目录权限。"
    } else if active_root_missing {
        "当前工作区目录不存在：请切换到其他已有工作区，或重新选择目录新建工作区。"
    } else if !project_ready {
        "还没有可进入的已登记工作区：请新建工作区，或选择一个存在的目录。"
    } else if !routes_known {
        "模型路由读取失败；请先检查数据库存储，不要把错误当成未配置模型。"
    } else if !model_ready {
        "还差一步：配一条模型路由（本地 llama.cpp 或云端 OpenAI 兼容接口都行）。"
    } else {
        "都就绪了：可以直接在对话里让 agent 查本机交付包。"
    };

    let mut out = Json::obj();
    out.set("done", Json::Bool(done));
    out.set("first_run", Json::Bool(!done));
    out.set("steps", steps);
    out.set("hint", Json::Str(hint.into()));
    out.set("degraded", Json::Bool(!storage_errors.is_empty()));
    out.set("projects_known", Json::Bool(projects_result.is_ok()));
    out.set("routes_known", Json::Bool(routes_known));
    out.set("empty", Json::Bool(projects_result.as_ref().map(|v| v.is_empty()).unwrap_or(false)));
    if let Some(error) = storage_errors.first() {
        mark_storage_error(&mut out, error);
    }
    out.set(
        "db",
        {
            let mut d = Json::obj();
            d.set("available", Json::Bool(health.available));
            d.set("sqlite_available", Json::Bool(db::available()));
            d.set("writable", Json::Bool(health.available));
            d.set("path", Json::Str(db::default_path().display().to_string()));
            match health.schema_version {
                Some(version) => d.set("schema_version", Json::Num(version as f64)),
                None => d.set("schema_version", Json::Null),
            };
            if let Some(error) = &health.schema_version_error {
                d.set("schema_version_error", Json::Str(error.clone()));
            }
            if let Some(error) = &health.error {
                d.set("error", Json::Str(db::public_storage_error(error)));
            }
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
        Some(a) => {
            let mut value = a.to_json();
            apply_root_flags(&mut value, &a.root_path());
            out.set("root_missing", value.get("root_missing").cloned().unwrap_or(Json::Bool(false)));
            out.set("active", value);
        }
        None => {
            out.set("active", Json::Null);
            out.set("root_missing", Json::Bool(false));
        }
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
fn session_dir_path(root: &Path) -> PathBuf {
    root.join(".yuheng").join("sessions")
}

fn ensure_sessions_dir(root: &Path) -> PathBuf {
    let dir = session_dir_path(root);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn session_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let limit = arg(args, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(30)
        .clamp(1, 100);
    let active = match store::active_project() {
        Ok(value) => value,
        Err(error) => return Err(db_tool_error(&error)),
    };
    let (slug, root_missing, root_exists) = match &active {
        Some(p) => {
            let exists = p.root_path().is_dir();
            (p.slug.clone(), !exists, exists)
        }
        None => (store::slugify(&root.to_string_lossy()), false, root.is_dir()),
    };
    // 已登记活动根失效时明确返回 missing，不静默把启动 root 当成当前项目。
    let ws_root = match &active {
        Some(p) => p.root_path(),
        None => root.to_path_buf(),
    };
    let mut items = match store::session_list(&slug, limit) {
        Ok(value) => value,
        Err(error) => {
            let mut out = Json::obj();
            out.set("project", Json::Str(slug));
            out.set("root", Json::Str(ws_root.display().to_string()));
            out.set("root_missing", Json::Bool(root_missing));
            out.set("root_exists", Json::Bool(root_exists));
            out.set("degraded", Json::Bool(true));
            out.set("sessions_known", Json::Bool(false));
            out.set("sessions", Json::Arr(vec![]));
            out.set("count", Json::Num(0.0));
            out.set("recent_tools", Json::Arr(vec![]));
            mark_storage_error(&mut out, &error);
            return Ok(out);
        }
    };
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
    // 置顶：标记并排到最前（其余按更新时间倒序）
    let pinned = store::pinned_sessions(&slug);
    for it in items.iter_mut() {
        let name = it.get("name").and_then(|x| x.as_str()).unwrap_or("");
        it.set("pinned", Json::Bool(pinned.iter().any(|p| p == name)));
    }
    items.sort_by(|a, b| {
        let ap = a.get("pinned").and_then(|x| x.as_bool()).unwrap_or(false);
        let bp = b.get("pinned").and_then(|x| x.as_bool()).unwrap_or(false);
        if ap != bp {
            return if ap { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
        }
        let at = a.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let bt = b.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        bt.partial_cmp(&at).unwrap_or(std::cmp::Ordering::Equal)
    });
    let pinned_count = items
        .iter()
        .filter(|x| x.get("pinned").and_then(|b| b.as_bool()).unwrap_or(false))
        .count();
    items.truncate(limit);
    // 已归档会话：<root>/.yuheng/sessions/archive/*.json（不进日常列表，供恢复 / 彻底删除）
    let archived = filesystem_sessions_in(&ws_root.join(".yuheng").join("sessions").join("archive"));
    let recent = match store::recent_tool_runs(&slug, 10) {
        Ok(value) => value,
        Err(error) => {
            let mut out = Json::obj();
            out.set("project", Json::Str(slug));
            out.set("root", Json::Str(ws_root.display().to_string()));
            out.set("root_missing", Json::Bool(root_missing));
            out.set("root_exists", Json::Bool(root_exists));
            out.set("sessions_known", Json::Bool(true));
            out.set("recent_tools_known", Json::Bool(false));
            out.set("count", Json::Num(items.len() as f64));
            out.set("pinned_count", Json::Num(pinned_count as f64));
            out.set("sessions", Json::Arr(items));
            out.set("archived", Json::Arr(archived));
            out.set("recent_tools", Json::Arr(vec![]));
            out.set(
                "dir",
                Json::Str(session_dir_path(&ws_root).to_string_lossy().to_string()),
            );
            mark_storage_error(&mut out, &error);
            return Ok(out);
        }
    };
    let session_dir = if root_exists {
        ensure_sessions_dir(&ws_root)
    } else {
        session_dir_path(&ws_root)
    };
    let mut out = Json::obj();
    out.set("project", Json::Str(slug));
    out.set("root", Json::Str(ws_root.to_string_lossy().to_string()));
    out.set("root_missing", Json::Bool(root_missing));
    out.set("root_exists", Json::Bool(root_exists));
    out.set("sessions_known", Json::Bool(true));
    out.set("recent_tools_known", Json::Bool(true));
    out.set("degraded", Json::Bool(false));
    out.set(
        "dir",
        Json::Str(session_dir.to_string_lossy().to_string()),
    );
    out.set("count", Json::Num(items.len() as f64));
    out.set("pinned_count", Json::Num(pinned_count as f64));
    out.set("sessions", Json::Arr(items));
    out.set("archived", Json::Arr(archived));
    out.set("recent_tools", Json::Arr(recent));
    Ok(out)
}

/// 会话名合法性：只允许单层文件名（拒绝路径分隔符、..、以点开头、控制字符）。
fn session_name_ok(name: &str) -> bool {
    if name.is_empty() || name.chars().count() > 80 || name.starts_with('.') {
        return false;
    }
    !name
        .chars()
        .any(|c| c == '/' || c == '\\' || c == ':' || c == '*' || c == '?' || c == '"' || c == '<' || c == '>' || c == '|' || c.is_control())
        && name != "archive"
}

/// 会话管理（控制面）：置顶 / 取消置顶 / 归档 / 恢复 / 删除。
/// 归档 = 把 `<root>/.yuheng/sessions/<name>.json` 移到 `sessions/archive/<name>.json`；
/// 删除 = 删掉会话文件（活动区或归档区）与库里的索引；只作用于当前活动工作区。
pub fn session_manage(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let action = arg(args, "action").unwrap_or("").to_ascii_lowercase();
    let name = arg(args, "name").ok_or_else(|| err("arg", "缺少 name（会话名）"))?;
    if !session_name_ok(name) {
        return Err(err("arg", format!("会话名不合法：{}", name)));
    }
    let active = store::active_project()
        .map_err(|e| db_tool_error(&e))?
        .ok_or_else(|| err("no_project", "还没有登记活动工作区"))?;
    let ws_root = active.root_path();
    let slug = active.slug.clone();
    let dir = session_dir_path(&ws_root);
    let arch_dir = dir.join("archive");
    let live = dir.join(format!("{}.json", name));
    let arch = arch_dir.join(format!("{}.json", name));
    let mut out = Json::obj();
    out.set("action", Json::Str(action.clone()));
    out.set("name", Json::Str(name.to_string()));
    out.set("project", Json::Str(slug.clone()));
    match action.as_str() {
        "pin" => {
            if arch.is_file() && !live.is_file() {
                return Err(err("archived", "已归档的会话不能置顶，请先恢复"));
            }
            if !live.is_file() {
                return Err(err("not_found", format!("会话不存在：{}", name)));
            }
            let list = store::set_session_pinned(&slug, name, true).map_err(|e| err("db", e))?;
            out.set("pinned", Json::Bool(true));
            out.set("pinned_list", Json::Arr(list.into_iter().map(Json::Str).collect()));
        }
        "unpin" => {
            let list = store::set_session_pinned(&slug, name, false).map_err(|e| err("db", e))?;
            out.set("pinned", Json::Bool(false));
            out.set("pinned_list", Json::Arr(list.into_iter().map(Json::Str).collect()));
        }
        "archive" => {
            if !live.is_file() {
                // 文件可能已不在，但库里还留着索引：一并清掉并如实说明
                store::session_remove(&slug, name).map_err(|e| err("db", e))?;
                let _ = store::set_session_pinned(&slug, name, false).map_err(|e| err("db", e))?;
                return Err(err("not_found", format!("会话不存在或已归档：{}", name)));
            }
            std::fs::create_dir_all(&arch_dir).map_err(|e| err("io", format!("创建归档目录失败：{}", e)))?;
            if arch.is_file() {
                let _ = std::fs::remove_file(&arch);
            }
            std::fs::rename(&live, &arch).map_err(|e| err("io", format!("归档会话失败：{}", e)))?;
            store::session_remove(&slug, name).map_err(|e| err("db", e))?;
            let _ = store::set_session_pinned(&slug, name, false).map_err(|e| err("db", e))?;
            out.set("archived", Json::Bool(true));
        }
        "unarchive" => {
            if !arch.is_file() {
                return Err(err("not_found", format!("归档区里没有这个会话：{}", name)));
            }
            if live.is_file() {
                return Err(err("exists", format!("活动区已有同名会话：{}", name)));
            }
            std::fs::create_dir_all(&dir).map_err(|e| err("io", format!("创建会话目录失败：{}", e)))?;
            std::fs::rename(&arch, &live).map_err(|e| err("io", format!("恢复会话失败：{}", e)))?;
            out.set("unarchived", Json::Bool(true));
        }
        "delete" => {
            let had_live = live.is_file();
            let had_arch = arch.is_file();
            if !had_live && !had_arch {
                let removed_db = store::session_remove(&slug, name).map_err(|e| err("db", e))?;
                if !removed_db {
                    return Err(err("not_found", format!("会话不存在：{}", name)));
                }
            }
            if had_live {
                std::fs::remove_file(&live).map_err(|e| err("io", format!("删除会话文件失败：{}", e)))?;
            }
            if had_arch {
                std::fs::remove_file(&arch).map_err(|e| err("io", format!("删除归档会话失败：{}", e)))?;
            }
            store::session_remove(&slug, name).map_err(|e| err("db", e))?;
            let _ = store::set_session_pinned(&slug, name, false).map_err(|e| err("db", e))?;
            out.set("deleted", Json::Bool(true));
        }
        other => {
            return Err(err(
                "usage",
                format!("action 只能是 pin / unpin / archive / unarchive / delete，收到「{}」", other),
            ))
        }
    }
    let _ = crate::audit::log(
        root,
        "session.manage",
        &[
            ("action", Json::Str(action)),
            ("session", Json::Str(name.to_string())),
            ("project", Json::Str(slug)),
            ("ok", Json::Bool(true)),
        ],
    );
    Ok(out)
}

/// 扫 `<root>/.yuheng/sessions/*.json`，回和 session.list 同口径的条目。
fn filesystem_sessions(root: &Path) -> Vec<Json> {
    filesystem_sessions_in(&root.join(".yuheng").join("sessions"))
}

fn filesystem_sessions_in(dir: &Path) -> Vec<Json> {
    let mut out: Vec<Json> = Vec::new();
    let rd = match std::fs::read_dir(dir) {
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
        o.set("pinned", Json::Bool(false));
        out.push(o);
    }
    out.sort_by(|a, b| {
        let at = a.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let bt = b.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        bt.partial_cmp(&at).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/* ---------------------------- 模型路由管理 ---------------------------- */

fn routes_json(mask: bool) -> Result<Json, ToolError> {
    let list = store::list_routes(false).map_err(|e| db_tool_error(&e))?;
    Ok(Json::Arr(list.iter().map(|r| r.to_json(mask)).collect()))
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

fn route_i64(args: &HashMap<String, String>, key: &str) -> Result<Option<i64>, ToolError> {
    let Some(raw) = arg(args, key).map(str::trim).filter(|s| !s.is_empty()) else { return Ok(None) };
    raw.parse::<i64>().map(Some).map_err(|_| err("invalid_argument", format!("{key} 必须是整数，收到 {raw:?}")))
}

fn route_bool(args: &HashMap<String, String>, key: &str) -> Result<Option<bool>, ToolError> {
    let Some(raw) = arg(args, key).map(str::trim).filter(|s| !s.is_empty()) else { return Ok(None) };
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Ok(Some(true)),
        "0" | "false" | "off" | "no" => Ok(Some(false)),
        _ => Err(err("invalid_argument", format!("{key} 必须是 true/false/1/0，收到 {raw:?}"))),
    }
}

fn validate_route_args(args: &HashMap<String, String>) -> Result<(), ToolError> {
    const ALLOWED: &[&str] = &[
        "action", "id", "label", "base_url", "api_key", "model", "priority", "enabled",
        "timeout", "timeout_s", "dir", "provider", "context_window", "max_output_tokens",
        "context_auto", "llama_path", "model_path", "gpu_device", "clear_api_key",
        "_approval_source", "_approval_id", "_rule_id",
    ];
    if let Some(key) = args.keys().find(|k| !ALLOWED.contains(&k.as_str())) {
        return Err(err("unknown_argument", format!("model.route.set 不识别参数 {key:?}；请检查拼写和版本")));
    }
    Ok(())
}

fn model_routes_inner(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    validate_route_args(args)?;
    let action = arg(args, "action").unwrap_or("list");
    let mut out = Json::obj();
    out.set("action", Json::Str(action.to_string()));
    let timeout_key = if args.contains_key("timeout_s") { "timeout_s" } else { "timeout" };

    match action {
        "list" => {}
        "add" => {
            let base = arg(args, "base_url").ok_or_else(|| err("arg", "缺少 base_url"))?;
            let priority = route_i64(args, "priority")?;
            let timeout = route_i64(args, timeout_key)?;
            let r = store::add_route_ex(store::NewRoute {
                label: arg(args, "label").unwrap_or("").to_string(),
                base_url: base.to_string(),
                api_key: arg(args, "api_key").unwrap_or("").to_string(),
                model: arg(args, "model").unwrap_or("").to_string(),
                priority,
                timeout_s: timeout,
                provider: arg(args, "provider").map(str::to_string),
                context_window: route_i64(args, "context_window")?,
                max_output_tokens: route_i64(args, "max_output_tokens")?,
                context_auto: route_bool(args, "context_auto")?,
                llama_path: arg(args, "llama_path").map(str::to_string),
                model_path: arg(args, "model_path").map(str::to_string),
                gpu_device: arg(args, "gpu_device").map(str::to_string),
            })
            .map_err(|e| err("db", e))?;
            out.set("route", r.to_json(true));
        }
        "update" => {
            let id = route_i64(args, "id")?.ok_or_else(|| err("arg", "缺少 id"))?;
            let patch = store::RouteUpdate {
                label: arg(args, "label").map(str::to_string),
                base_url: arg(args, "base_url").map(str::to_string),
                api_key: arg(args, "api_key").map(str::to_string),
                clear_api_key: route_bool(args, "clear_api_key")?.unwrap_or(false),
                model: arg(args, "model").map(str::to_string),
                priority: route_i64(args, "priority")?,
                enabled: route_bool(args, "enabled")?,
                timeout_s: route_i64(args, timeout_key)?,
                provider: arg(args, "provider").map(str::to_string),
                context_window: route_i64(args, "context_window")?,
                max_output_tokens: route_i64(args, "max_output_tokens")?,
                context_auto: route_bool(args, "context_auto")?,
                llama_path: arg(args, "llama_path").map(str::to_string),
                model_path: arg(args, "model_path").map(str::to_string),
                gpu_device: arg(args, "gpu_device").map(str::to_string),
            };
            let r = store::update_route_ex(id, patch).map_err(|e| err("db", e))?;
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
            let routes = store::list_routes(true).map_err(|e| db_tool_error(&e))?;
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
            out.set("routes", routes_json(true)?);
            return Ok(out);
        }
        other => return Err(err("usage", format!("未知 action: {}", other))),
    }

    let list = crate::agent::routes_for_views(root)?;
    let overview = crate::agent::route_status_overview(&list);
    overview.apply(&mut out, None);
    out.set("routes_known", Json::Bool(true));
    out.set("degraded", Json::Bool(false));
    match store::active_project() {
        Ok(Some(p)) => {
            out.set("project", Json::Str(p.slug));
        }
        Ok(None) => {}
        Err(error) => mark_storage_error(&mut out, &error),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn isolated(tag: &str) -> (PathBuf, crate::db::TestDbGuard) {
        let guard = crate::db::TestDbGuard::new(tag);
        (guard.dir().to_path_buf(), guard)
    }

    #[test]
    fn wp2_route_set_accepts_new_fields_and_rejects_unknown_or_bad_values() {
        if !db::available() {
            return;
        }
        let (dir, _guard) = isolated("wp2-route-args");
        crate::agent::set_test_config_dir(Some(dir.join("config")));
        let mut args = HashMap::from([
            ("action".to_string(), "add".to_string()),
            ("base_url".to_string(), "http://127.0.0.1:8090/v1".to_string()),
            ("model".to_string(), "q4".to_string()),
            ("provider".to_string(), "llama.cpp".to_string()),
            ("context_window".to_string(), "8192".to_string()),
            ("max_output_tokens".to_string(), "2048".to_string()),
            ("context_auto".to_string(), "true".to_string()),
            ("gpu_device".to_string(), "Vulkan0".to_string()),
        ]);
        let out = model_routes_write(&dir, &args).unwrap();
        let route = out.get("route").unwrap();
        let id = route.get("id").and_then(|x| x.as_f64()).unwrap() as i64;
        assert_eq!(route.get("context_window").and_then(|x| x.as_f64()), Some(8192.0));
        assert_eq!(route.get("gpu_device").and_then(|x| x.as_str()), Some("Vulkan0"));

        args.insert("action".into(), "update".into());
        args.insert("id".into(), id.to_string());
        args.insert("context_window".into(), "not-a-number".into());
        let err = model_routes_write(&dir, &args).unwrap_err();
        assert_eq!(err.code, "invalid_argument");
        args.insert("context_window".into(), "16384".into());
        args.insert("typo_field".into(), "x".into());
        let err = model_routes_write(&dir, &args).unwrap_err();
        assert_eq!(err.code, "unknown_argument");
        args.remove("typo_field");
        args.insert("context_auto".into(), "maybe".into());
        let err = model_routes_write(&dir, &args).unwrap_err();
        assert_eq!(err.code, "invalid_argument");
        args.insert("context_auto".into(), "false".into());
        let updated = model_routes_write(&dir, &args).unwrap();
        assert_eq!(updated.get("route").and_then(|r| r.get("context_auto")).and_then(|x| x.as_bool()), Some(false));
        crate::agent::set_test_config_dir(None);
    }

    #[test]
    fn missing_active_root_is_explicit_in_current_list_and_health() {
        if !db::available() {
            return;
        }
        let (dir, _guard) = isolated("missing-root");
        let created = dir.join("created-workspace");
        let p = store::create_project("待恢复", Some("missing-root"), Some(created.to_string_lossy().as_ref())).unwrap();
        // 不递归删除刚创建的目录（Windows 上可能有短暂句柄/时序）；直接改登记为从未存在的路径，
        // 所有临时文件和 DB 都由 TestDbGuard 在连接释放后统一清理。
        let missing = dir.join("never-created-workspace");
        let conn = db::Conn::open().unwrap();
        conn.exec_params(
            "UPDATE projects SET root=? WHERE slug=?",
            &[Some(&missing.to_string_lossy()), Some(&p.slug)],
        )
        .unwrap();
        drop(conn);
        let normal = dir.join("normal-workspace");
        let healthy = store::create_project("正常", Some("normal"), Some(normal.to_string_lossy().as_ref())).unwrap();
        store::set_active_project(&p.slug).unwrap();

        let current = project_current(&dir, &HashMap::new()).unwrap();
        assert_eq!(current.get("slug").and_then(|x| x.as_str()), Some("missing-root"));
        assert_eq!(current.get("root_missing").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(current.get("root_exists").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(current.get("projects").and_then(|x| x.as_arr()).map(|x| x.len()), Some(2));

        let health = project_health(&dir);
        assert_eq!(health.get("root_missing").and_then(|x| x.as_bool()), Some(true));
        assert!(health.get("active_project").and_then(|x| x.get("root_missing")).and_then(|x| x.as_bool()).unwrap_or(false));

        store::set_active_project(&healthy.slug).unwrap();
        let recovered = project_current(&dir, &HashMap::new()).unwrap();
        assert_eq!(recovered.get("root_missing").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(recovered.get("root_exists").and_then(|x| x.as_bool()), Some(true));
        let health = project_health(&dir);
        assert_eq!(health.get("root_missing").and_then(|x| x.as_bool()), Some(false));
    }

    #[test]
    fn project_and_setup_surface_storage_errors_instead_of_empty_data() {
        if !db::available() {
            return;
        }
        let (dir, _guard) = isolated("storage-error");
        let bad_path = dir.join("database-path-is-a-directory");
        std::fs::create_dir_all(&bad_path).unwrap();
        crate::db::set_test_db(Some(bad_path.clone()));
        crate::agent::set_test_config_dir(Some(dir.join("config")));

        let list = project_list(&dir, &HashMap::new()).unwrap();
        assert_eq!(list.get("degraded").and_then(|x| x.as_bool()), Some(true));
        assert!(list.get("storage_error").and_then(|x| x.as_str()).is_some());
        assert!(list.get("db_available").and_then(|x| x.as_bool()) == Some(false));

        let setup = setup_state(&dir, &HashMap::new()).unwrap();
        assert_eq!(setup.get("degraded").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(setup.get("projects_known").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(setup.get("routes_known").and_then(|x| x.as_bool()), Some(false));
        assert!(setup.get("storage_error").and_then(|x| x.as_str()).is_some());

        let routes = model_routes(&dir, &HashMap::new());
        assert_eq!(routes.unwrap_err().code, "db");
        let config = agent::agent_config(&dir, &HashMap::new());
        assert_eq!(config.unwrap_err().code, "db");
        let current = project_current(&dir, &HashMap::new());
        assert_eq!(current.unwrap_err().code, "db");

        for value in [
            list.get("storage_error").and_then(|x| x.as_str()).unwrap(),
            setup.get("storage_error").and_then(|x| x.as_str()).unwrap(),
        ] {
            assert!(!value.contains(&bad_path.display().to_string()));
            assert!(!value.contains("SQL:"));
        }
        crate::agent::set_test_config_dir(None);
    }

    #[test]
    fn session_list_marks_unknown_storage_and_missing_root() {
        if !db::available() {
            return;
        }
        let (dir, _guard) = isolated("session-storage");
        let missing = dir.join("never-created-session-root");
        let p = store::create_project("会话失效根", Some("session-missing"), Some(dir.join("created-session-root").to_string_lossy().as_ref())).unwrap();
        let conn = db::Conn::open().unwrap();
        conn.exec_params(
            "UPDATE projects SET root=? WHERE slug=?",
            &[Some(&missing.to_string_lossy()), Some(&p.slug)],
        )
        .unwrap();
        drop(conn);
        store::set_active_project(&p.slug).unwrap();

        let out = session_list(&dir, &HashMap::new()).unwrap();
        assert_eq!(out.get("root_missing").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("root_exists").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(out.get("sessions_known").and_then(|x| x.as_bool()), Some(true));
        assert!(!missing.join(".yuheng").exists(), "不得在失效根下创建会话目录");

        let conn = db::Conn::open().unwrap();
        conn.exec("DROP TABLE sessions; CREATE TABLE sessions(id INTEGER);").unwrap();
        drop(conn);
        let out = session_list(&dir, &HashMap::new()).unwrap();
        assert_eq!(out.get("degraded").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("sessions_known").and_then(|x| x.as_bool()), Some(false));
        assert!(out.get("storage_error").and_then(|x| x.as_str()).is_some());
    }

    fn args_of(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn project_manage_pin_archive_delete_rules() {
        if !db::available() {
            return;
        }
        let (dir, _guard) = isolated("project-manage");
        let root_a = dir.join("proj-a");
        let root_b = dir.join("proj-b");
        let _a = store::create_project("项目A", Some("proj-a"), Some(root_a.to_string_lossy().as_ref())).unwrap();
        let _b = store::create_project("项目B", Some("proj-b"), Some(root_b.to_string_lossy().as_ref())).unwrap();
        // 新建 B 后活动项目是 B；把 A 置顶 → 列表里 A 排第一且带 pinned 标记
        let pinned = project_manage(&dir, &args_of(&[("action", "pin"), ("slug", "proj-a")])).unwrap();
        assert_eq!(pinned.get("pinned").and_then(|x| x.as_bool()), Some(true));
        let list = store::list_projects().unwrap();
        assert_eq!(list[0].slug, "proj-a");
        assert!(list[0].pinned);
        let listed = project_list(&dir, &HashMap::new()).unwrap();
        assert!(listed.get("projects").and_then(|x| x.as_arr()).unwrap()[0]
            .get("pinned")
            .and_then(|x| x.as_bool())
            .unwrap_or(false));
        // 当前活动项目不能归档 / 删除
        assert_eq!(
            project_manage(&dir, &args_of(&[("action", "archive"), ("slug", "proj-b")])).unwrap_err().code,
            "active"
        );
        assert_eq!(
            project_manage(&dir, &args_of(&[("action", "delete"), ("slug", "proj-b")])).unwrap_err().code,
            "active"
        );
        // 非活动可归档；归档后不能直接切进来；恢复后可切
        let arch = project_manage(&dir, &args_of(&[("action", "archive"), ("slug", "proj-a")])).unwrap();
        assert_eq!(arch.get("archived").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(
            project_switch(&dir, &args_of(&[("slug", "proj-a")])).unwrap_err().code,
            "archived"
        );
        project_manage(&dir, &args_of(&[("action", "unarchive"), ("slug", "proj-a")])).unwrap();
        assert!(!store::project_by_slug("proj-a").unwrap().unwrap().archived);
        // 删除登记：只从玉衡移除登记，磁盘目录保留
        let del = project_manage(&dir, &args_of(&[("action", "delete"), ("slug", "proj-a")])).unwrap();
        assert_eq!(del.get("files_kept").and_then(|x| x.as_bool()), Some(true));
        assert!(store::project_by_slug("proj-a").unwrap().is_none());
        assert!(root_a.is_dir());
        assert_eq!(
            project_manage(&dir, &args_of(&[("action", "unknown"), ("slug", "proj-a")])).unwrap_err().code,
            "not_found"
        );
    }

    #[test]
    fn session_manage_archive_pin_and_delete() {
        if !db::available() {
            return;
        }
        let (dir, _guard) = isolated("session-manage");
        let root = dir.join("ws-sessions");
        let project = store::create_project("会话项目", Some("ws-sessions"), Some(root.to_string_lossy().as_ref())).unwrap();
        let sdir = root.join(".yuheng").join("sessions");
        std::fs::create_dir_all(&sdir).unwrap();
        for (name, ts) in [("main", 100.0), ("older", 50.0), ("zeta", 200.0)] {
            let body = format!(
                "{{\"messages\":[{{\"role\":\"user\",\"content\":\"hi {}\"}}],\"updated_at\":{}}}",
                name, ts
            );
            std::fs::write(sdir.join(format!("{name}.json")), body).unwrap();
        }
        // 库里也登记 zeta（旧版索引）：归档后必须从 /sessions 里一起消失
        let sid = store::session_get_or_create(&project.slug, "zeta").unwrap();
        store::session_save(sid, &[], &Json::obj()).unwrap();

        // 置顶 older：列表里排第一、带 pinned 标记
        let pinned = session_manage(&dir, &args_of(&[("action", "pin"), ("name", "older")])).unwrap();
        assert_eq!(pinned.get("pinned").and_then(|x| x.as_bool()), Some(true));
        let list = session_list(&dir, &HashMap::new()).unwrap();
        let arr = list.get("sessions").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(arr[0].get("name").and_then(|x| x.as_str()), Some("older"));
        assert_eq!(arr[0].get("pinned").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(arr[1].get("name").and_then(|x| x.as_str()), Some("zeta"));
        assert_eq!(list.get("pinned_count").and_then(|x| x.as_f64()), Some(1.0));

        // 归档 zeta：从日常列表消失、进 archived、文件移入 archive/、库里索引被清
        session_manage(&dir, &args_of(&[("action", "archive"), ("name", "zeta")])).unwrap();
        assert!(!sdir.join("zeta.json").is_file());
        assert!(sdir.join("archive").join("zeta.json").is_file());
        let list = session_list(&dir, &HashMap::new()).unwrap();
        let names: Vec<String> = list
            .get("sessions")
            .and_then(|x| x.as_arr())
            .unwrap()
            .iter()
            .filter_map(|x| x.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
            .collect();
        assert!(!names.iter().any(|n| n == "zeta"), "归档会话不应再出现在日常列表: {:?}", names);
        let archived: Vec<String> = list
            .get("archived")
            .and_then(|x| x.as_arr())
            .unwrap()
            .iter()
            .filter_map(|x| x.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
            .collect();
        assert_eq!(archived, vec!["zeta"]);
        assert!(store::session_load(&project.slug, "zeta").unwrap().is_none(), "归档应清掉库里索引");

        // 已归档会话不能置顶；恢复后回到活动区
        assert_eq!(
            session_manage(&dir, &args_of(&[("action", "pin"), ("name", "zeta")])).unwrap_err().code,
            "archived"
        );
        session_manage(&dir, &args_of(&[("action", "unarchive"), ("name", "zeta")])).unwrap();
        assert!(sdir.join("zeta.json").is_file());
        assert!(!sdir.join("archive").join("zeta.json").is_file());

        // 非法会话名（穿越 / 隐藏 / archive）被拒绝
        for bad in ["../main", "a/b", ".hidden", "archive", ""] {
            assert_eq!(
                session_manage(&dir, &args_of(&[("action", "delete"), ("name", bad)])).unwrap_err().code,
                "arg",
                "非法会话名应被拒: {:?}",
                bad
            );
        }
        // 取消置顶
        session_manage(&dir, &args_of(&[("action", "unpin"), ("name", "older")])).unwrap();
        assert!(store::pinned_sessions(&project.slug).is_empty());

        // 删除活动会话：文件与库索引都没了
        session_manage(&dir, &args_of(&[("action", "delete"), ("name", "main")])).unwrap();
        assert!(!sdir.join("main.json").is_file());
        // 归档后再删除：归档区文件也被删
        session_manage(&dir, &args_of(&[("action", "archive"), ("name", "zeta")])).unwrap();
        session_manage(&dir, &args_of(&[("action", "delete"), ("name", "zeta")])).unwrap();
        assert!(!sdir.join("archive").join("zeta.json").is_file());
        assert_eq!(
            session_manage(&dir, &args_of(&[("action", "delete"), ("name", "zeta")])).unwrap_err().code,
            "not_found"
        );
    }
}
