//! 内核能力面（M1）：会话待办、长期记忆、领域工具的延迟发现与按需挂载。
//!
//! - `todo.set` / `todo.get`：会话级任务清单，落在 `.yuheng/todos/<session>.json`；
//! - `memory.add` / `memory.read`：项目级长期记忆（复用 `agent.memory` 的存储）；
//! - `tool.search` / `tool.load` / `tool.unload` / `tool.call`：领域工具按需暴露，
//!   写/执行类工具一律不允许经 `tool.call` 绕过审批（C4）。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::{self, Json};

use crate::registry;
use crate::tools::ToolError;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key).map(|s| s.as_str()).filter(|s| !s.trim().is_empty())
}

fn arg_usize(args: &HashMap<String, String>, key: &str, default: usize) -> usize {
    arg(args, key).and_then(|s| s.trim().parse().ok()).unwrap_or(default)
}

/// 一次最多挂载多少个领域工具（§4.3：≤ 12）。
pub const MAX_LOADED_TOOLS: usize = 12;

/// 会话名：agent 循环会注入 `_session`，HTTP/CLI 可直接传 `session`。
pub fn session_of(args: &HashMap<String, String>) -> String {
    let raw = args
        .get("_session")
        .or_else(|| args.get("session"))
        .map(|s| s.as_str())
        .unwrap_or("main");
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "main".to_string()
    } else {
        cleaned
    }
}

fn read_json(path: &Path) -> Option<Json> {
    let text = fs::read_to_string(path).ok()?;
    json::parse(text.trim_start_matches('\u{feff}')).ok()
}

/// 解析 JSON 数组或逗号/空格分隔的名字列表。
fn name_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        if let Ok(Json::Arr(items)) = json::parse(trimmed) {
            return items
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    trimmed
        .split(|c: char| c == ',' || c == '，' || c.is_whitespace())
        .map(|s| s.trim().trim_matches(|c| c == '[' || c == ']' || c == '"').trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/* ------------------------------ todo ------------------------------ */

fn todo_path(root: &Path, session: &str) -> PathBuf {
    root.join(".yuheng")
        .join("todos")
        .join(format!("{}.json", session))
}

fn normalize_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "done" | "completed" | "finish" | "finished" | "x" => "done",
        "doing" | "in_progress" | "wip" | "active" => "in_progress",
        _ => "pending",
    }
}

pub fn todo_set(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let session = session_of(args);
    let mut items: Vec<Json> = Vec::new();
    if let Some(raw) = arg(args, "items").or_else(|| arg(args, "todos")) {
        let parsed = json::parse(raw)
            .map_err(|e| terr("bad_args", format!("items 需要 JSON 数组：{}", e)))?;
        let rows = match parsed {
            Json::Arr(v) => v,
            Json::Str(one) => vec![Json::Str(one)],
            _ => return Err(terr("bad_args", "items 需要 JSON 数组（字符串或 {text,status}）")),
        };
        for row in rows {
            let (text, status) = match &row {
                Json::Str(s) => (s.trim().to_string(), "pending".to_string()),
                other => {
                    let text = other
                        .get("text")
                        .or_else(|| other.get("content"))
                        .or_else(|| other.get("title"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let status = other
                        .get("status")
                        .and_then(|x| x.as_str())
                        .unwrap_or("pending")
                        .to_string();
                    (text, status)
                }
            };
            if text.is_empty() {
                continue;
            }
            items.push(Json::Str(format!(
                "{}|{}",
                normalize_status(&status),
                text.chars().take(200).collect::<String>()
            )));
        }
    } else if let Some(text) = arg(args, "text") {
        // 单条追加：先读旧清单
        let path = todo_path(root, &session);
        if let Some(old) = read_json(&path) {
            if let Some(arr) = old.get("items").and_then(|x| x.as_arr()) {
                for it in arr {
                    let t = it.get("text").and_then(|x| x.as_str()).unwrap_or("");
                    let s = it.get("status").and_then(|x| x.as_str()).unwrap_or("pending");
                    if !t.is_empty() {
                        items.push(Json::Str(format!("{}|{}", s, t)));
                    }
                }
            }
        }
        items.push(Json::Str(format!(
            "{}|{}",
            normalize_status(arg(args, "status").unwrap_or("pending")),
            text.chars().take(200).collect::<String>()
        )));
    } else {
        return Err(terr("bad_args", "缺少 items（整表替换）或 text（追加一条）"));
    }
    if items.len() > 24 {
        return Err(terr("bad_args", "一次最多 24 项：清单要短才用得起来"));
    }
    let mut rows: Vec<Json> = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let raw = it.as_str().unwrap_or("");
        let (status, text) = raw.split_once('|').unwrap_or(("pending", raw));
        let mut o = Json::obj();
        o.set("id", Json::Str(format!("T{}", i + 1)));
        o.set("text", Json::Str(text.to_string()));
        o.set("status", Json::Str(status.to_string()));
        rows.push(o);
    }
    let path = todo_path(root, &session);
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(|e| terr("io", format!("建待办目录失败：{}", e)))?;
    }
    let mut doc = Json::obj();
    doc.set("schema", Json::Str("yuheng/todo@1".into()));
    doc.set("session", Json::Str(session.clone()));
    doc.set("items", Json::Arr(rows.clone()));
    fs::write(&path, doc.to_pretty()).map_err(|e| terr("io", format!("写待办失败：{}", e)))?;
    Ok(todo_view(&session, &rows, "set"))
}

fn todo_view(session: &str, rows: &[Json], action: &str) -> Json {
    let mut done = 0usize;
    let mut doing = 0usize;
    // 下一个该做的：正在做的优先，其次第一条待办
    let mut next = String::new();
    for r in rows {
        if r.get("status").and_then(|x| x.as_str()) == Some("in_progress") {
            next = r.get("text").and_then(|x| x.as_str()).unwrap_or("").to_string();
            break;
        }
    }
    if next.is_empty() {
        for r in rows {
            if r.get("status").and_then(|x| x.as_str()) == Some("pending") {
                next = r.get("text").and_then(|x| x.as_str()).unwrap_or("").to_string();
                break;
            }
        }
    }
    for r in rows {
        match r.get("status").and_then(|x| x.as_str()).unwrap_or("pending") {
            "done" => done += 1,
            "in_progress" => doing += 1,
            _ => {}
        }
    }
    let mut o = Json::obj();
    o.set("action", Json::Str(action.into()));
    o.set("session", Json::Str(session.to_string()));
    o.set("total", Json::Num(rows.len() as f64));
    o.set("done", Json::Num(done as f64));
    o.set("in_progress", Json::Num(doing as f64));
    o.set("pending", Json::Num((rows.len() - done - doing) as f64));
    o.set("next", Json::Str(next));
    o.set("items", Json::Arr(rows.to_vec()));
    o
}

pub fn todo_get(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let session = session_of(args);
    let path = todo_path(root, &session);
    let rows = read_json(&path)
        .and_then(|d| d.get("items").and_then(|x| x.as_arr()).cloned())
        .unwrap_or_default();
    Ok(todo_view(&session, &rows, "get"))
}

/* ------------------------------ memory ------------------------------ */

pub fn memory_add(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut a: HashMap<String, String> = HashMap::new();
    a.insert("action".into(), "append".into());
    let text = arg(args, "text")
        .or_else(|| arg(args, "content"))
        .ok_or_else(|| terr("bad_args", "缺少 text"))?;
    a.insert("text".into(), text.to_string());
    crate::agent::agent_memory(root, &a)
}

pub fn memory_read(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut a: HashMap<String, String> = HashMap::new();
    a.insert("action".into(), "list".into());
    crate::agent::agent_memory(root, &a)
}

/* ------------------------------ tool.* ------------------------------ */

fn toolset_path(root: &Path, session: &str) -> PathBuf {
    root.join(".yuheng")
        .join("toolset")
        .join(format!("{}.json", session))
}

/// 本会话已加载的领域工具（agent 循环每轮读它决定 schema）。
pub fn loaded_tools(root: &Path, session: &str) -> Vec<String> {
    read_json(&toolset_path(root, session))
        .and_then(|d| d.get("tools").and_then(|x| x.as_arr()).cloned())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn save_loaded(root: &Path, session: &str, list: &[String]) -> Result<(), ToolError> {
    let path = toolset_path(root, session);
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(|e| terr("io", format!("建目录失败：{}", e)))?;
    }
    let mut doc = Json::obj();
    doc.set("schema", Json::Str("yuheng/toolset@1".into()));
    doc.set("session", Json::Str(session.to_string()));
    doc.set(
        "tools",
        Json::Arr(list.iter().map(|s| Json::Str(s.clone())).collect()),
    );
    fs::write(&path, doc.to_pretty()).map_err(|e| terr("io", format!("写工具集失败：{}", e)))
}

fn candidate_json(t: &registry::ToolSpec, loaded: &[String], st: &crate::pluginmeta::ToolState) -> Json {
    let mut o = Json::obj();
    o.set("name", Json::Str(t.name.into()));
    o.set("group", Json::Str(t.group.into()));
    o.set("summary", Json::Str(t.summary.into()));
    o.set("returns", Json::Str(t.returns.into()));
    o.set("safety", Json::Str(t.safety.code().into()));
    o.set("core", Json::Bool(registry::is_core(t.name)));
    // M2：归属插件与分类（排序、UI 分组都按这两个字段）
    o.set("plugin", Json::Str(st.plugin.clone()));
    o.set("category", Json::Str(st.category.clone()));
    o.set("priority", Json::Num(st.priority as f64));
    o.set("builtin", Json::Bool(st.builtin));
    o.set("available", Json::Bool(st.ok));
    o.set("auto", Json::Bool(st.auto));
    if !st.reason.is_empty() {
        o.set("reason", Json::Str(st.reason.clone()));
    }
    o.set(
        "loaded",
        Json::Bool(loaded.iter().any(|x| x == t.name)),
    );
    let args: Vec<Json> = t
        .args
        .iter()
        .map(|a| {
            let mut x = Json::obj();
            x.set("name", Json::Str(a.name.into()));
            x.set("type", Json::Str(a.ty.into()));
            x.set("required", Json::Bool(a.required));
            x.set("desc", Json::Str(a.desc.into()));
            x
        })
        .collect();
    o.set("args", Json::Arr(args));
    o
}

fn score(t: &registry::ToolSpec, tokens: &[String]) -> f64 {
    if tokens.is_empty() {
        return 0.0;
    }
    let name = t.name.to_ascii_lowercase();
    let summary = t.summary.to_ascii_lowercase();
    let group = t.group.to_ascii_lowercase();
    let mut s = 0.0;
    for tok in tokens {
        if name.contains(tok) {
            s += 3.0;
        }
        if group.contains(tok) {
            s += 2.0;
        }
        if summary.contains(tok) {
            s += 1.5;
        }
    }
    s
}

pub fn tool_search(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let query = arg(args, "query").unwrap_or("");
    let category = arg(args, "category").unwrap_or("");
    let limit = arg_usize(args, "limit", 8).clamp(1, 40);
    let session = session_of(args);
    let loaded = loaded_tools(root, &session);
    let tokens: Vec<String> = query
        .to_ascii_lowercase()
        .split(|c: char| c.is_whitespace() || c == ',' || c == '，')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    let mut hits: Vec<(f64, &registry::ToolSpec, crate::pluginmeta::ToolState)> = Vec::new();
    // 不可用的领域工具不进可调用列表，只说明原因（§4.2）
    let mut unavailable: Vec<Json> = Vec::new();
    for t in registry::all() {
        if t.group == "agent" {
            continue;
        }
        let st = crate::pluginmeta::tool_state(root, t.name);
        // admin 分类只走 UI/CLI，永不进模型可见清单
        if st.admin {
            continue;
        }
        if !crate::pluginmeta::category_matches(&st, t.group, category) {
            continue;
        }
        let sc = score(t, &tokens);
        if !st.ok {
            if tokens.is_empty() || sc > 0.0 {
                let mut o = Json::obj();
                o.set("name", Json::Str(t.name.into()));
                o.set("plugin", Json::Str(st.plugin.clone()));
                o.set("category", Json::Str(st.category.clone()));
                o.set("reason", Json::Str(st.reason.clone()));
                unavailable.push(o);
            }
            continue;
        }
        if !tokens.is_empty() && sc <= 0.0 {
            continue;
        }
        hits.push((sc, t, st));
    }
    hits.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                crate::pluginmeta::category_rank(&a.2.category)
                    .cmp(&crate::pluginmeta::category_rank(&b.2.category))
            })
            .then_with(|| a.2.priority.cmp(&b.2.priority))
            .then_with(|| a.2.plugin.cmp(&b.2.plugin))
            .then_with(|| a.1.name.cmp(b.1.name))
    });
    let total = hits.len();
    let items: Vec<Json> = hits
        .into_iter()
        .take(limit)
        .map(|(_, t, st)| candidate_json(t, &loaded, &st))
        .collect();
    // 原因列表同样按插件顺序，最多 5 条，避免把上下文撑大
    unavailable.sort_by(|a, b| {
        let pa = a.get("plugin").and_then(|x| x.as_str()).unwrap_or("");
        let pb = b.get("plugin").and_then(|x| x.as_str()).unwrap_or("");
        pa.cmp(pb)
    });
    unavailable.truncate(5);
    let mut o = Json::obj();
    o.set("query", Json::Str(query.to_string()));
    o.set("category", Json::Str(category.to_string()));
    o.set("total", Json::Num(total as f64));
    o.set("count", Json::Num(items.len() as f64));
    o.set(
        "hint",
        Json::Str(
            "只读工具可直接 tool.call 调用；要反复用就先 tool.load 挂载，下一轮起就在工具表里；写/执行类工具必须 tool.load 后由模型直接调用，以走审批链。管理面工具（项目/插件/沙箱/MCP）只走 UI/CLI，不在这里。"
                .into(),
        ),
    );
    o.set("tools", Json::Arr(items));
    if !unavailable.is_empty() {
        o.set("unavailable", Json::Arr(unavailable));
    }
    Ok(o)
}

pub fn tool_load(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let session = session_of(args);
    let raw = arg(args, "tools")
        .or_else(|| arg(args, "tool"))
        .ok_or_else(|| terr("bad_args", "缺少 tools，如 [\"lab.experiment\"]"))?;
    let names = name_list(raw);
    if names.is_empty() {
        return Err(terr("bad_args", "tools 是空的"));
    }
    let mut list = loaded_tools(root, &session);
    let mut added: Vec<String> = Vec::new();
    let mut skipped: Vec<Json> = Vec::new();
    for name in names {
        let Some(spec) = registry::find(&name) else {
            let mut o = Json::obj();
            o.set("tool", Json::Str(name));
            o.set("reason", Json::Str("注册表里没有这个工具；先 tool.search 查名字".into()));
            skipped.push(o);
            continue;
        };
        if spec.group == "agent" {
            let mut o = Json::obj();
            o.set("tool", Json::Str(name));
            o.set("reason", Json::Str("agent 组工具不向模型暴露（防递归）".into()));
            skipped.push(o);
            continue;
        }
        let st = crate::pluginmeta::tool_state(root, spec.name);
        if st.admin {
            let mut o = Json::obj();
            o.set("tool", Json::Str(name));
            o.set("plugin", Json::Str(st.plugin.clone()));
            o.set("reason", Json::Str("管理面工具只走 UI/CLI，不进模型工具表".into()));
            skipped.push(o);
            continue;
        }
        if !st.ok {
            let mut o = Json::obj();
            o.set("tool", Json::Str(name));
            o.set("plugin", Json::Str(st.plugin.clone()));
            o.set("reason", Json::Str(st.reason.clone()));
            skipped.push(o);
            continue;
        }
        if list.iter().any(|x| x == &name) {
            continue;
        }
        if list.len() >= MAX_LOADED_TOOLS {
            return Err(terr(
                "budget",
                format!(
                    "已挂载 {} 个工具（上限 {}）：先 tool.unload 释放几个，再加载 {}",
                    list.len(),
                    MAX_LOADED_TOOLS,
                    name
                ),
            ));
        }
        list.push(name.clone());
        added.push(name);
    }
    save_loaded(root, &session, &list)?;
    let mut o = Json::obj();
    o.set("session", Json::Str(session));
    o.set("added", Json::Arr(added.into_iter().map(Json::Str).collect()));
    o.set("skipped", Json::Arr(skipped));
    o.set("loaded", Json::Arr(list.iter().map(|s| Json::Str(s.clone())).collect()));
    o.set("count", Json::Num(list.len() as f64));
    o.set("note", Json::Str("已挂载的工具从下一轮请求起进入工具表".into()));
    Ok(o)
}

pub fn tool_unload(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let session = session_of(args);
    let raw = arg(args, "tools").or_else(|| arg(args, "tool"));
    let mut list = loaded_tools(root, &session);
    match raw {
        None => list.clear(),
        Some(raw) => {
            let drop: Vec<String> = name_list(raw);
            list.retain(|x| !drop.iter().any(|d| d == x));
        }
    }
    save_loaded(root, &session, &list)?;
    let mut o = Json::obj();
    o.set("session", Json::Str(session));
    o.set("loaded", Json::Arr(list.iter().map(|s| Json::Str(s.clone())).collect()));
    o.set("count", Json::Num(list.len() as f64));
    Ok(o)
}

pub fn tool_call(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let name = arg(args, "tool")
        .or_else(|| arg(args, "name"))
        .ok_or_else(|| terr("bad_args", "缺少 tool"))?;
    if name == "tool.call" {
        return Err(terr("bad_args", "tool.call 不能再套 tool.call"));
    }
    let spec = registry::find(name).ok_or_else(|| {
        terr(
            "not_found",
            format!("注册表里没有 {}：先 tool.search 找准确名字", name),
        )
    })?;
    if spec.group == "agent" {
        return Err(terr("forbidden", "agent 组工具不对外开放"));
    }
    let st = crate::pluginmeta::tool_state(root, spec.name);
    if st.admin {
        return Err(terr(
            "forbidden",
            format!(
                "{} 属于管理面（{}），只走 UI/CLI，模型不能经 tool.call 调用",
                name, st.plugin
            ),
        ));
    }
    if !st.ok {
        return Err(terr(
            "env_missing",
            format!("{} 当前不可用：{}", name, st.reason),
        ));
    }
    if spec.safety != registry::Safety::ReadOnly {
        return Err(terr(
            "approval_required",
            format!(
                "{} 是写/执行类工具，不能经 tool.call 绕过审批：先 tool.load 挂载它，再直接调用（会弹审批）",
                name
            ),
        ));
    }
    let payload = match arg(args, "args").or_else(|| arg(args, "arguments")) {        Some(raw) => json::parse(raw)
            .map_err(|e| terr("bad_args", format!("args 需要 JSON 对象：{}", e)))?,
        None => Json::obj(),
    };
    let mut inner: HashMap<String, String> = HashMap::new();
    if let Some(items) = payload.as_obj() {
        for (k, v) in items {
            let s = match v {
                Json::Str(s) => s.clone(),
                other => other.to_compact(),
            };
            inner.insert(k.clone(), s);
        }
    }
    let result = crate::tools::call(root, name, &inner)?;
    let mut o = Json::obj();
    o.set("tool", Json::Str(name.to_string()));
    o.set("ok", Json::Bool(true));
    o.set("result", result);
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-core-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("docs")).unwrap();
        dir
    }

    fn args(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn todo_roundtrip_keeps_status_and_next() {
        let root = tmp_root("todo");
        let out = todo_set(
            &root,
            &args(&[
                ("_session", "main"),
                (
                    "items",
                    r#"["读项目结构", {"text":"出方案","status":"in_progress"}, {"text":"写文件","status":"done"}]"#,
                ),
            ]),
        )
        .unwrap();
        assert_eq!(out.get("total").and_then(|x| x.as_f64()), Some(3.0));
        assert_eq!(out.get("done").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(out.get("next").and_then(|x| x.as_str()), Some("出方案"));
        let got = todo_get(&root, &args(&[("_session", "main")])).unwrap();
        assert_eq!(got.get("total").and_then(|x| x.as_f64()), Some(3.0));
        // 另一个会话互不影响
        let other = todo_get(&root, &args(&[("_session", "work")])).unwrap();
        assert_eq!(other.get("total").and_then(|x| x.as_f64()), Some(0.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn todo_append_single_item() {
        let root = tmp_root("todo-append");
        todo_set(&root, &args(&[("items", r#"["第一步"]"#)])).unwrap();
        let out = todo_set(&root, &args(&[("text", "第二步")])).unwrap();
        assert_eq!(out.get("total").and_then(|x| x.as_f64()), Some(2.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tool_search_finds_domain_tools_by_keyword() {
        let root = tmp_root("search");
        let out = tool_search(&root, &args(&[("query", "lab estimate")])).unwrap();
        let names: Vec<String> = out
            .get("tools")
            .and_then(|x| x.as_arr())
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.get("name").and_then(|x| x.as_str()).map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        assert!(names.iter().any(|n| n == "lab.estimate"), "应能搜到 lab.*：{:?}", names);
        // agent 组永不出现
        assert!(!names.iter().any(|n| n.starts_with("agent.")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tool_load_and_unload_persist_per_session() {
        let root = tmp_root("load");
        let out = tool_load(&root, &args(&[("_session", "s1"), ("tools", r#"["lab.estimate","lab.mix"]"#)])).unwrap();
        assert_eq!(out.get("count").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(loaded_tools(&root, "s1").len(), 2);
        assert_eq!(loaded_tools(&root, "s2").len(), 0);
        let un = tool_unload(&root, &args(&[("_session", "s1"), ("tools", "lab.mix")])).unwrap();
        assert_eq!(un.get("count").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(loaded_tools(&root, "s1"), vec!["lab.estimate".to_string()]);
        // 点名不存在的工具不报错，但要说明原因
        let bad = tool_load(&root, &args(&[("tools", r#"["nope.tool"]"#)])).unwrap();
        assert_eq!(bad.get("added").and_then(|x| x.as_arr()).map(|a| a.len()), Some(0));
        assert_eq!(bad.get("skipped").and_then(|x| x.as_arr()).map(|a| a.len()), Some(1));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tool_call_allows_read_only_and_refuses_write_tools() {
        let root = tmp_root("call");
        let out = tool_call(&root, &args(&[("tool", "fs.list"), ("args", r#"{"path":"docs"}"#)])).unwrap();
        assert_eq!(out.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert!(out.get("result").is_some());
        let e = tool_call(&root, &args(&[("tool", "fs.write")])).unwrap_err();
        assert_eq!(e.code, "approval_required");
        let unknown = tool_call(&root, &args(&[("tool", "nope.tool")])).unwrap_err();
        assert_eq!(unknown.code, "not_found");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tool_search_explains_unavailable_domain_tools() {
        let root = tmp_root("search-hidden");
        let out = tool_search(&root, &args(&[("query", "team")])).unwrap();
        let names: Vec<String> = out
            .get("tools")
            .and_then(|x| x.as_arr())
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.get("name").and_then(|x| x.as_str()).map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            !names.iter().any(|n| n.starts_with("team.") || n == "stats.team"),
            "空项目里 team.* 不该出现在可调用列表：{:?}",
            names
        );
        let un = out
            .get("unavailable")
            .and_then(|x| x.as_arr())
            .cloned()
            .unwrap_or_default();
        assert!(!un.is_empty(), "不可用工具必须给原因");
        let reason = un[0]
            .get("reason")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        assert!(reason.contains("触发条件"), "reason={}", reason);
        // 同一份结果里带插件与分类，UI 才能分组
        assert!(names.is_empty() || out.get("tools").and_then(|x| x.as_arr()).unwrap()[0].get("plugin").is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tool_load_and_call_refuse_admin_tools() {
        let root = tmp_root("admin");
        let out = tool_load(
            &root,
            &args(&[("tools", r#"["sandbox.run","project.list"]"#)]),
        )
        .unwrap();
        assert_eq!(
            out.get("added").and_then(|x| x.as_arr()).map(|a| a.len()),
            Some(0)
        );
        let skipped = out
            .get("skipped")
            .and_then(|x| x.as_arr())
            .cloned()
            .unwrap_or_default();
        assert_eq!(skipped.len(), 2);
        assert!(skipped
            .iter()
            .all(|s| s.get("reason").and_then(|x| x.as_str()).unwrap_or("").contains("管理面")));
        let e = tool_call(&root, &args(&[("tool", "sandbox.run")])).unwrap_err();
        assert_eq!(e.code, "forbidden");
        assert!(e.message.contains("管理面"));
        let _ = fs::remove_dir_all(&root);
    }
}
