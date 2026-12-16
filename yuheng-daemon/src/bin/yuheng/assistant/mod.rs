//! 个人助手层（PC-26）与单模型/多模型模式（PC-27）。
//!
//! 真源：`.yuheng/assistant/{state.json, goals.json, inbox.json, suggestions/, reminders/, notes/}`。
//! 边界：助手只建议/提醒/准备，写与执行仍走确认闸门；不伪造已发送。

pub mod mode;
pub mod remind;
pub mod state;
pub mod suggest;
pub mod triggers;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use yuheng_daemon::json::{self, Json};

use crate::error::ToolError;

static ASSIST_LOCK: Mutex<()> = Mutex::new(());

pub fn lock() -> std::sync::MutexGuard<'static, ()> {
    ASSIST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

pub fn js_str(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

pub fn js_bool(v: &Json, key: &str) -> bool {
    match v.get(key) {
        Some(Json::Bool(b)) => *b,
        Some(Json::Num(n)) => *n != 0.0,
        Some(Json::Str(x)) => matches!(
            x.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        _ => false,
    }
}

pub fn js_num(v: &Json, key: &str) -> f64 {
    v.get(key).and_then(|x| x.as_f64()).unwrap_or(0.0)
}

pub fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> &'a str {
    args.get(key).map(|x| x.trim()).unwrap_or("")
}

#[allow(dead_code)]
pub fn arg_owned(args: &HashMap<String, String>, key: &str) -> String {
    arg(args, key).to_string()
}

pub fn flag(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        args.get(key).map(|x| x.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

pub fn assistant_dir(root: &Path) -> PathBuf {
    root.join(".yuheng").join("assistant")
}

pub fn suggestions_dir(root: &Path) -> PathBuf {
    assistant_dir(root).join("suggestions")
}

pub fn reminders_dir(root: &Path) -> PathBuf {
    assistant_dir(root).join("reminders")
}

pub fn notes_dir(root: &Path) -> PathBuf {
    assistant_dir(root).join("notes")
}

pub fn ensure_dirs(root: &Path) -> Result<(), ToolError> {
    for d in [
        assistant_dir(root),
        suggestions_dir(root),
        reminders_dir(root),
        notes_dir(root),
    ] {
        fs::create_dir_all(&d).map_err(|e| err("io", format!("建助手目录失败: {}", e)))?;
    }
    Ok(())
}

pub fn read_json_file(p: &Path) -> Option<Json> {
    fs::read_to_string(p)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
}

pub fn write_json_file(p: &Path, v: &Json) -> Result<(), ToolError> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| err("io", format!("建目录失败: {}", e)))?;
    }
    let tmp = p.with_extension("json.tmp");
    fs::write(&tmp, v.to_pretty()).map_err(|e| err("io", format!("写文件失败: {}", e)))?;
    fs::rename(&tmp, p).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        err("io", format!("替换文件失败: {}", e))
    })
}

/// 助手配置：`config/assistant.json` 可选；缺省给保守默认值。
pub fn cfg(root: &Path) -> Json {
    let mut c = Json::obj();
    c.set("daily_max", Json::Num(6.0));
    c.set("dedupe_window_s", Json::Num(1800.0));
    c.set("dnd_start", Json::Str("22:00".into()));
    c.set("dnd_end", Json::Str("08:00".into()));
    c.set("goal_due_window_h", Json::Num(24.0));
    c.set("token_daily_limit", Json::Num(0.0));
    c.set("member_max_steps", Json::Num(2.0));
    if let Some(v) = read_json_file(&root.join("config").join("assistant.json")) {
        if let Some(kv) = v.as_obj() {
            for (k, val) in kv {
                c.set(&k, val.clone());
            }
        }
    }
    c
}

pub fn cfg_num(c: &Json, key: &str, default: f64) -> f64 {
    c.get(key).and_then(|x| x.as_f64()).unwrap_or(default)
}

pub fn cfg_str(c: &Json, key: &str) -> String {
    c.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/* ------------------------------ 本地收件箱 ------------------------------ */

pub fn inbox_path(root: &Path) -> PathBuf {
    assistant_dir(root).join("inbox.json")
}

pub fn inbox_list(root: &Path, limit: usize) -> Vec<Json> {
    let v = read_json_file(&inbox_path(root)).unwrap_or_else(Json::obj);
    let mut items = v
        .get("items")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    items.truncate(limit.max(1));
    items
}

/// 追加一条本地收件箱条目（最新在前，保留 100 条）。
pub fn push_inbox(root: &Path, item: Json) -> Result<(), ToolError> {
    let _g = lock();
    let p = inbox_path(root);
    let old = read_json_file(&p).unwrap_or_else(Json::obj);
    let mut items = old
        .get("items")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    items.insert(0, item);
    items.truncate(100);
    let mut out = Json::obj();
    out.set("schema", Json::Str("assistant.inbox@1".into()));
    out.set("updated_at", Json::Num(crate::team::now_ts()));
    out.set("items", Json::Arr(items));
    write_json_file(&p, &out)
}

pub fn audit(root: &Path, action: &str, fields: &[(&str, Json)]) {
    crate::audit::log(root, action, fields);
}
