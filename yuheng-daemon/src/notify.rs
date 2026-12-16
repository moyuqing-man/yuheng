//! 本地通知中心：通知落本地 JSONL，无云、无模型也可用。
//!
//! 数据模型（PC-32）：
//! `{id, kind(suggestion|approval|decision|schedule|system), title, headline, body, link,
//!   priority, read_at, created_at}`，另带内部去重键 `key`（不参与展示）。
//! 去重口径：同 `key` 30 分钟内只保留一条；免打扰/类别开关存本地设置，由前端决定
//! 是否弹桌面通知——服务端始终只负责「留未读」。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::security::now_secs;

pub const KINDS: [&str; 5] = ["suggestion", "approval", "decision", "schedule", "system"];
pub const DEDUPE_WINDOW_S: f64 = 30.0 * 60.0;
const MAX_ENTRIES: usize = 500;

static FILE_LOCK: Mutex<()> = Mutex::new(());
static SEQ: AtomicU64 = AtomicU64::new(1);

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

pub fn store_path(root: &Path) -> PathBuf {
    root.join("runs").join("agent").join("notifications.jsonl")
}

pub fn settings_path(root: &Path) -> PathBuf {
    root.join("runs").join("agent").join("notify_settings.json")
}

/* ------------------------------ 设置 ------------------------------ */

#[derive(Debug, Clone)]
pub struct Settings {
    /// "HH:MM"；与 dnd_end 同时为空表示关闭免打扰
    pub dnd_start: String,
    pub dnd_end: String,
    pub desktop: bool,
    pub categories: HashMap<String, bool>,
}

impl Default for Settings {
    fn default() -> Self {
        let mut categories = HashMap::new();
        for k in KINDS {
            categories.insert(k.to_string(), true);
        }
        Settings {
            dnd_start: String::new(),
            dnd_end: String::new(),
            desktop: true,
            categories,
        }
    }
}

impl Settings {
    pub fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("dnd_start", Json::Str(self.dnd_start.clone()));
        o.set("dnd_end", Json::Str(self.dnd_end.clone()));
        o.set("desktop", Json::Bool(self.desktop));
        let mut cats = Json::obj();
        for k in KINDS {
            let on = self.categories.get(k).copied().unwrap_or(true);
            cats.set(k, Json::Bool(on));
        }
        o.set("categories", cats);
        o
    }

    pub fn from_json(v: &Json) -> Settings {
        let mut s = Settings::default();
        if let Some(x) = v.get("dnd_start").and_then(|x| x.as_str()) {
            s.dnd_start = x.trim().to_string();
        }
        if let Some(x) = v.get("dnd_end").and_then(|x| x.as_str()) {
            s.dnd_end = x.trim().to_string();
        }
        if let Some(x) = v.get("desktop").and_then(|x| x.as_bool()) {
            s.desktop = x;
        }
        if let Some(cats) = v.get("categories") {
            for k in KINDS {
                if let Some(x) = cats.get(k).and_then(|x| x.as_bool()) {
                    s.categories.insert(k.to_string(), x);
                }
            }
        }
        s
    }

    pub fn apply(&mut self, v: &Json) {
        if let Some(x) = v.get("dnd_start").and_then(|x| x.as_str()) {
            self.dnd_start = x.trim().to_string();
        }
        if let Some(x) = v.get("dnd_end").and_then(|x| x.as_str()) {
            self.dnd_end = x.trim().to_string();
        }
        if let Some(x) = v.get("desktop").and_then(|x| x.as_bool()) {
            self.desktop = x;
        }
        if let Some(cats) = v.get("categories") {
            for k in KINDS {
                if let Some(x) = cats.get(k).and_then(|x| x.as_bool()) {
                    self.categories.insert(k.to_string(), x);
                }
            }
        }
    }
}

pub fn load_settings(root: &Path) -> Settings {
    fs::read_to_string(settings_path(root))
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        .map(|v| Settings::from_json(&v))
        .unwrap_or_default()
}

pub fn save_settings(root: &Path, s: &Settings) -> Result<Json, ToolError> {
    let p = settings_path(root);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)
            .map_err(|e| terr("io", format!("创建通知设置目录失败: {}", e)))?;
    }
    let v = s.to_json();
    fs::write(&p, v.to_pretty())
        .map_err(|e| terr("io", format!("保存通知设置失败: {}", e)))?;
    Ok(v)
}

/* ------------------------------ 通知条目 ------------------------------ */

fn row_to_json(v: &Json) -> Json {
    let mut o = Json::obj();
    for key in [
        "id", "kind", "title", "headline", "body", "link", "priority", "key",
    ] {
        if let Some(x) = v.get(key) {
            o.set(key, x.clone());
        }
    }
    let read_at = v.get("read_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
    if read_at > 0.0 {
        o.set("read_at", Json::Num(read_at));
    } else {
        o.set("read_at", Json::Null);
    }
    o.set(
        "created_at",
        Json::Num(v.get("created_at").and_then(|x| x.as_f64()).unwrap_or(0.0)),
    );
    o.set(
        "read",
        Json::Bool(read_at > 0.0),
    );
    o
}

fn read_rows(root: &Path) -> Vec<Json> {
    let mut out = Vec::new();
    if let Ok(text) = fs::read_to_string(store_path(root)) {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            if let Ok(v) = json::parse(line) {
                out.push(v);
            }
        }
    }
    out
}

fn write_rows(root: &Path, rows: &[Json]) -> Result<(), ToolError> {
    let p = store_path(root);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)
            .map_err(|e| terr("io", format!("创建通知目录失败: {}", e)))?;
    }
    let mut body = String::new();
    for r in rows {
        body.push_str(&r.to_compact());
        body.push('\n');
    }
    let tmp = p.with_extension("jsonl.tmp");
    fs::write(&tmp, body)
        .map_err(|e| terr("io", format!("写通知文件失败: {}", e)))?;
    fs::rename(&tmp, &p)
        .map_err(|e| terr("io", format!("替换通知文件失败: {}", e)))?;
    Ok(())
}

fn normalize_kind(kind: &str) -> &'static str {
    for k in KINDS {
        if k == kind {
            return k;
        }
    }
    "system"
}

/// 新增一条通知。同 `key` 30 分钟内重复 → 不新增，返回 `(已有条目, true)`。
pub fn add(
    root: &Path,
    kind: &str,
    title: &str,
    headline: &str,
    body: &str,
    link: &str,
    priority: &str,
    key: &str,
) -> Result<(Json, bool), ToolError> {
    add_at(
        root, kind, title, headline, body, link, priority, key, now_secs(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn add_at(
    root: &Path,
    kind: &str,
    title: &str,
    headline: &str,
    body: &str,
    link: &str,
    priority: &str,
    key: &str,
    now: f64,
) -> Result<(Json, bool), ToolError> {
    let _g = FILE_LOCK.lock().map_err(|_| terr("lock", "通知存储锁失败"))?;
    let rows = read_rows(root);
    if !key.trim().is_empty() {
        for r in rows.iter().rev() {
            if r.get("key").and_then(|x| x.as_str()) == Some(key) {
                let ts = r.get("created_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
                if now - ts < DEDUPE_WINDOW_S {
                    return Ok((row_to_json(r), true));
                }
                break;
            }
        }
    }
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let id = format!("n{:x}-{:x}", (now * 1000.0) as u64, seq);
    let kind = normalize_kind(kind);
    let priority = match priority.trim() {
        "high" | "low" => priority.trim(),
        _ => "normal",
    };
    let mut o = Json::obj();
    o.set("id", Json::Str(id));
    o.set("kind", Json::Str(kind.to_string()));
    o.set("title", Json::Str(title.chars().take(120).collect::<String>()));
    o.set(
        "headline",
        Json::Str(headline.chars().take(240).collect::<String>()),
    );
    o.set("body", Json::Str(body.chars().take(4000).collect::<String>()));
    o.set("link", Json::Str(link.to_string()));
    o.set("priority", Json::Str(priority.to_string()));
    o.set("read_at", Json::Null);
    o.set("created_at", Json::Num(now));
    if !key.trim().is_empty() {
        o.set("key", Json::Str(key.trim().to_string()));
    }
    let p = store_path(root);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| terr("io", format!("创建通知目录失败: {}", e)))?;
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .map_err(|e| terr("io", format!("写通知失败: {}", e)))?;
    writeln!(f, "{}", o.to_compact()).map_err(|e| terr("io", format!("写通知失败: {}", e)))?;
    Ok((row_to_json(&o), false))
}

/// 列出通知（最新在前）。
pub fn list(root: &Path, limit: usize, unread_only: bool) -> (Vec<Json>, usize) {
    let _g = FILE_LOCK.lock();
    let rows = read_rows(root);
    let unread = rows
        .iter()
        .filter(|r| r.get("read_at").and_then(|x| x.as_f64()).unwrap_or(0.0) <= 0.0)
        .count();
    let entries: Vec<Json> = rows
        .iter()
        .rev()
        .filter(|r| {
            !unread_only || r.get("read_at").and_then(|x| x.as_f64()).unwrap_or(0.0) <= 0.0
        })
        .take(limit.max(1))
        .map(row_to_json)
        .collect();
    (entries, unread)
}

/// 把通知标为已读。`ids` 为空且 `all=true` 时全部已读。
pub fn mark_read(root: &Path, ids: &[String], all: bool) -> Result<Json, ToolError> {
    let _g = FILE_LOCK.lock().map_err(|_| terr("lock", "通知存储锁失败"))?;
    let mut rows = read_rows(root);
    let now = now_secs();
    let mut changed = 0usize;
    for r in rows.iter_mut() {
        let hit = all
            || ids
                .iter()
                .any(|id| r.get("id").and_then(|x| x.as_str()) == Some(id.as_str()));
        if hit
            && r.get("read_at")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0)
                <= 0.0
        {
            r.set("read_at", Json::Num(now));
            changed += 1;
        }
    }
    if changed > 0 {
        let trimmed: Vec<Json> = if rows.len() > MAX_ENTRIES {
            rows[rows.len() - MAX_ENTRIES..].to_vec()
        } else {
            rows.clone()
        };
        write_rows(root, &trimmed)?;
    }
    let unread = rows
        .iter()
        .filter(|r| r.get("read_at").and_then(|x| x.as_f64()).unwrap_or(0.0) <= 0.0)
        .count();
    let mut out = Json::obj();
    out.set("changed", Json::Num(changed as f64));
    out.set("unread", Json::Num(unread as f64));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-notify-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn add_list_mark_read_persists() {
        let root = tmp_root("round");
        let (a, dup) = add(&root, "approval", "待审批", "fs.write 等确认", "args", "chat:main", "high", "")
            .unwrap();
        assert!(!dup);
        assert!(a.get("read_at").map(|x| x.is_null()).unwrap_or(false));
        let (_b, dup2) = add(&root, "system", "说明", "hi", "", "", "normal", "").unwrap();
        assert!(!dup2);
        let (entries, unread) = list(&root, 20, false);
        assert_eq!(entries.len(), 2);
        assert_eq!(unread, 2);
        // 标记已读，落盘后重新读仍保持
        let id = a.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        let r = mark_read(&root, &[id.clone()], false).unwrap();
        assert_eq!(r.get("changed").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(r.get("unread").and_then(|x| x.as_f64()), Some(1.0));
        let (entries2, unread2) = list(&root, 20, false);
        assert_eq!(unread2, 1);
        let marked = entries2
            .iter()
            .find(|e| e.get("id").and_then(|x| x.as_str()) == Some(id.as_str()))
            .unwrap();
        assert_eq!(marked.get("read").and_then(|x| x.as_bool()), Some(true));
        let (unread_entries, _) = list(&root, 20, true);
        assert_eq!(unread_entries.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dedupe_same_key_within_30_minutes() {
        let root = tmp_root("dedupe");
        let (a, dup1) = add_at(&root, "approval", "t", "h", "", "", "high", "k1", 1000.0).unwrap();
        assert!(!dup1);
        let (b, dup2) = add_at(&root, "approval", "t2", "h2", "", "", "high", "k1", 1010.0).unwrap();
        assert!(dup2);
        assert_eq!(a.get("id").and_then(|x| x.as_str()), b.get("id").and_then(|x| x.as_str()));
        // 过了 30 分钟可再次提醒
        let (_c, dup3) = add_at(&root, "approval", "t", "h", "", "", "high", "k1", 2900.0).unwrap();
        assert!(!dup3);
        let (entries, _) = list(&root, 20, false);
        assert_eq!(entries.len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn settings_roundtrip_and_defaults() {
        let root = tmp_root("settings");
        let s0 = load_settings(&root);
        assert!(s0.desktop);
        assert_eq!(s0.categories.get("approval"), Some(&true));
        let mut s1 = s0.clone();
        s1.dnd_start = "22:00".into();
        s1.dnd_end = "08:00".into();
        s1.categories.insert("schedule".into(), false);
        save_settings(&root, &s1).unwrap();
        let s2 = load_settings(&root);
        assert_eq!(s2.dnd_start, "22:00");
        assert_eq!(s2.dnd_end, "08:00");
        assert_eq!(s2.categories.get("schedule"), Some(&false));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unknown_kind_falls_back_to_system() {
        let root = tmp_root("kind");
        let (a, _) = add(&root, "weird", "t", "h", "", "", "", "").unwrap();
        assert_eq!(a.get("kind").and_then(|x| x.as_str()), Some("system"));
        assert_eq!(a.get("priority").and_then(|x| x.as_str()), Some("normal"));
        let _ = fs::remove_dir_all(&root);
    }
}
