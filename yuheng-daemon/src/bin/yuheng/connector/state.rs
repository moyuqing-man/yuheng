//! 连接器状态机与持久化。
//!
//! 状态：`unconfigured → configuring → authorizing → connected → expired / revoked / error`
//! 真源：项目内 `.yuheng/team/connectors/state.json`（只存非密钥配置、白名单、状态、脱敏事件日志）；
//! 去重幂等：`.yuheng/team/connectors/seen/<id>.json`。

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ToolError;
use crate::json::{self, Json};

#[allow(dead_code)]
pub const STATES: [&str; 7] = [
    "unconfigured",
    "configuring",
    "authorizing",
    "connected",
    "expired",
    "revoked",
    "error",
];

pub fn state_label(s: &str) -> &'static str {
    match s {
        "unconfigured" => "未配置",
        "configuring" => "配置中",
        "authorizing" => "授权中",
        "connected" => "已连接",
        "expired" => "已过期",
        "revoked" => "已断开",
        "error" => "连接异常",
        _ => "未知",
    }
}

pub fn connectors_dir(root: &Path) -> PathBuf {
    root.join(".yuheng").join("team").join("connectors")
}

pub fn state_path(root: &Path) -> PathBuf {
    connectors_dir(root).join("state.json")
}

fn now() -> f64 {
    crate::team::now_ts()
}

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

pub fn default_entry() -> Json {
    let mut e = Json::obj();
    e.set("state", Json::Str("unconfigured".into()));
    e.set("mode", Json::Str(String::new()));
    e.set("config", Json::obj());
    let mut wl = Json::obj();
    wl.set("tenants", Json::Arr(vec![]));
    wl.set("chats", Json::Arr(vec![]));
    wl.set("users", Json::Arr(vec![]));
    e.set("whitelist", wl);
    e.set("events", Json::Arr(vec![]));
    e.set("rate", Json::obj());
    e.set("fail_count", Json::Num(0.0));
    e.set("next_retry_at", Json::Num(0.0));
    e.set("last_activity", Json::Num(0.0));
    e.set("updated_at", Json::Num(0.0));
    e.set("connected_at", Json::Num(0.0));
    e.set("last_error", Json::Str(String::new()));
    e.set("error_code", Json::Str(String::new()));
    e.set("cache_ttl_hours", Json::Num(24.0));
    e
}

pub fn load(root: &Path) -> Json {
    let p = state_path(root);
    let mut v = fs::read_to_string(&p)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        .filter(|v| matches!(v, Json::Obj(_)))
        .unwrap_or_else(|| {
            let mut o = Json::obj();
            o.set("v", Json::Num(1.0));
            o.set("connectors", Json::obj());
            o
        });
    if v.get("connectors").is_none() {
        v.set("connectors", Json::obj());
    }
    v
}

pub fn save(root: &Path, v: &Json) -> Result<(), ToolError> {
    let dir = connectors_dir(root);
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建连接器状态目录失败: {}", e)))?;
    let p = state_path(root);
    let tmp = p.with_extension("json.tmp");
    fs::write(&tmp, v.to_pretty()).map_err(|e| err("io", format!("写连接器状态失败: {}", e)))?;
    fs::rename(&tmp, &p).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        err("io", format!("替换连接器状态失败: {}", e))
    })
}

/// 读取某连接器条目；没有时返回默认条目（不落盘）。
pub fn get(root: &Path, id: &str) -> Json {
    let v = load(root);
    let mut entry = v
        .get("connectors")
        .and_then(|x| x.get(id))
        .filter(|x| matches!(x, Json::Obj(_)))
        .cloned()
        .unwrap_or_else(default_entry);
    // 补齐缺省字段，避免旧状态缺 key
    let base = default_entry();
    if let Json::Obj(kv) = base {
        for (k, val) in kv {
            if entry.get(&k).is_none() {
                entry.set(&k, val);
            }
        }
    }
    entry
}

pub fn put(root: &Path, id: &str, entry: &Json) -> Result<(), ToolError> {
    let mut v = load(root);
    let mut connectors = v.get("connectors").and_then(|x| x.as_obj()).cloned().unwrap_or_default();
    let mut replaced = false;
    for (k, val) in connectors.iter_mut() {
        if k == id {
            *val = entry.clone();
            replaced = true;
        }
    }
    if !replaced {
        connectors.push((id.to_string(), entry.clone()));
    }
    let mut obj = Json::obj();
    for (k, val) in connectors {
        obj.set(&k, val);
    }
    v.set("connectors", obj);
    save(root, &v)
}

/// 合法迁移表（拒绝跳步/逆向，除非重新授权）。
pub fn allowed_transition(from: &str, to: &str) -> bool {
    if from == to {
        return true;
    }
    match from {
        "unconfigured" => matches!(to, "configuring" | "revoked"),
        "configuring" => matches!(to, "authorizing" | "connected" | "error" | "revoked" | "unconfigured"),
        "authorizing" => matches!(to, "connected" | "expired" | "error" | "revoked" | "configuring" | "authorizing"),
        "connected" => matches!(to, "expired" | "revoked" | "error" | "connected" | "configuring" | "authorizing"),
        "expired" => matches!(to, "authorizing" | "configuring" | "revoked" | "connected" | "error"),
        "error" => matches!(to, "configuring" | "authorizing" | "connected" | "revoked"),
        "revoked" => matches!(to, "configuring" | "authorizing" | "unconfigured" | "connected"),
        _ => false,
    }
}

pub fn state_of(entry: &Json) -> String {
    entry.get("state").and_then(|x| x.as_str()).unwrap_or("unconfigured").to_string()
}

/// 状态迁移并写回条目字段（不落盘，由调用方 put）。
pub fn transition(entry: &mut Json, to: &str, error_code: &str, last_error: &str) -> Result<(), ToolError> {
    let from = state_of(entry);
    if !allowed_transition(&from, to) {
        return Err(err(
            "bad_transition",
            format!("连接器状态不允许从 {} 迁移到 {}", from, to),
        ));
    }
    let ts = now();
    entry.set("state", Json::Str(to.to_string()));
    entry.set("updated_at", Json::Num(ts));
    entry.set("last_activity", Json::Num(ts));
    if from != to {
        entry.set("state_since", Json::Num(ts));
    }
    match to {
        "connected" => {
            if entry.get("connected_at").and_then(|x| x.as_f64()).unwrap_or(0.0) <= 0.0 || from != "connected" {
                entry.set("connected_at", Json::Num(ts));
            }
            entry.set("last_error", Json::Str(String::new()));
            entry.set("error_code", Json::Str(String::new()));
            entry.set("fail_count", Json::Num(0.0));
            entry.set("next_retry_at", Json::Num(0.0));
        }
        "error" | "expired" => {
            entry.set("error_code", Json::Str(error_code.to_string()));
            entry.set("last_error", Json::Str(last_error.to_string()));
        }
        "revoked" | "unconfigured" => {
            entry.set("pending", Json::Null);
            entry.set("last_error", Json::Str(String::new()));
            entry.set("error_code", Json::Str(String::new()));
            entry.set("fail_count", Json::Num(0.0));
            entry.set("next_retry_at", Json::Num(0.0));
        }
        _ => {}
    }
    Ok(())
}

/// 追加一条脱敏事件日志（最多保留 30 条）。
pub fn push_event(root: &Path, id: &str, kind: &str, summary: &str) -> Result<(), ToolError> {
    let mut entry = get(root, id);
    let ts = now();
    let mut ev = Json::obj();
    ev.set("at", Json::Str(crate::team::iso_local(ts)));
    ev.set("ts", Json::Num(ts));
    ev.set("kind", Json::Str(kind.to_string()));
    ev.set("summary", Json::Str(summary.to_string()));
    let mut list = entry.get("events").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    list.push(ev);
    if list.len() > 30 {
        let cut = list.len() - 30;
        list.drain(0..cut);
    }
    entry.set("events", Json::Arr(list));
    entry.set("last_activity", Json::Num(ts));
    put(root, id, &entry)
}

/* ------------------------------ 去重幂等 ------------------------------ */

fn seen_path(root: &Path, id: &str) -> PathBuf {
    connectors_dir(root)
        .join("seen")
        .join(format!("{}.json", crate::team::safe_seg(id)))
}

/// 检查去重键：第一次见到返回 `true` 并记下；重复（24h 内）返回 `false`。
pub fn seen_once(root: &Path, id: &str, key: &str) -> Result<bool, ToolError> {
    let key = key.trim();
    if key.is_empty() {
        return Ok(true);
    }
    let p = seen_path(root, id);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| err("io", format!("建去重目录失败: {}", e)))?;
    }
    let ts = now();
    let mut map: Vec<(String, f64)> = fs::read_to_string(&p)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.as_obj().cloned())
        .map(|kv| {
            kv.into_iter()
                .filter_map(|(k, v)| v.as_f64().map(|n| (k, n)))
                .collect()
        })
        .unwrap_or_default();
    // 24h 窗口 + 上限 800 条
    map.retain(|(_, at)| ts - *at <= 86_400.0);
    if map.iter().any(|(k, _)| k == key) {
        return Ok(false);
    }
    map.push((key.to_string(), ts));
    if map.len() > 800 {
        let cut = map.len() - 800;
        map.drain(0..cut);
    }
    let mut obj = Json::obj();
    for (k, at) in map {
        obj.set(&k, Json::Num(at));
    }
    let _ = fs::write(&p, obj.to_compact());
    Ok(true)
}

/* ------------------------------ 限流 ------------------------------ */

/// 滑动窗口 + 日上限限流，计数落在条目 `rate.<bucket>` 里。
/// 返回 `true` 表示放行（并已计数）；`false` 表示超限。
pub fn rate_allow(
    entry: &mut Json,
    bucket: &str,
    max_window: usize,
    window_s: f64,
    max_day: usize,
    now: f64,
) -> bool {
    let mut rate = entry.get("rate").and_then(|x| x.as_obj()).cloned().unwrap_or_default();
    let mut b = rate
        .iter()
        .find(|(k, _)| k == bucket)
        .map(|(_, v)| v.clone())
        .filter(|v| matches!(v, Json::Obj(_)))
        .unwrap_or_else(Json::obj);
    let start = b.get("start").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let count = b.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let (mut start, mut count) = if now - start > window_s || now < start {
        (now, 0.0)
    } else {
        (start, count)
    };
    let today = crate::team::day_key(now);
    let day = b.get("day").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let day_count = b.get("day_count").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let mut day_count = if day != today { 0.0 } else { day_count };
    if count >= max_window as f64 {
        return false;
    }
    if max_day > 0 && day_count >= max_day as f64 {
        return false;
    }
    if count == 0.0 {
        start = now;
    }
    count += 1.0;
    day_count += 1.0;
    b.set("start", Json::Num(start));
    b.set("count", Json::Num(count));
    b.set("day", Json::Str(today));
    b.set("day_count", Json::Num(day_count));
    // 写回
    let mut replaced = false;
    for (k, v) in rate.iter_mut() {
        if k == bucket {
            *v = b.clone();
            replaced = true;
        }
    }
    if !replaced {
        rate.push((bucket.to_string(), b));
    }
    let mut obj = Json::obj();
    for (k, v) in rate {
        obj.set(&k, v);
    }
    entry.set("rate", obj);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transition_table_covers_main_path() {
        assert!(allowed_transition("unconfigured", "configuring"));
        assert!(allowed_transition("configuring", "authorizing"));
        assert!(allowed_transition("authorizing", "connected"));
        assert!(allowed_transition("connected", "revoked"));
        assert!(allowed_transition("connected", "expired"));
        assert!(allowed_transition("error", "connected"));
        assert!(!allowed_transition("unconfigured", "connected"));
        assert!(!allowed_transition("revoked", "error"));
    }

    #[test]
    fn transition_updates_fields() {
        let mut e = default_entry();
        transition(&mut e, "configuring", "", "").unwrap();
        transition(&mut e, "authorizing", "", "").unwrap();
        transition(&mut e, "connected", "", "").unwrap();
        assert_eq!(state_of(&e), "connected");
        transition(&mut e, "error", "bad_signature", "签名不匹配").unwrap();
        assert_eq!(e.get("error_code").and_then(|x| x.as_str()), Some("bad_signature"));
        transition(&mut e, "connected", "", "").unwrap();
        assert_eq!(e.get("last_error").and_then(|x| x.as_str()), Some(""));
        assert!(transition(&mut e, "unconfigured", "", "").is_err());
        transition(&mut e, "revoked", "", "").unwrap();
        assert!(e.get("pending").map(|x| x.is_null()).unwrap_or(false));
    }

    #[test]
    fn rate_limit_window_and_day() {
        let mut e = default_entry();
        assert!(rate_allow(&mut e, "events", 2, 60.0, 0, 1000.0));
        assert!(rate_allow(&mut e, "events", 2, 60.0, 0, 1001.0));
        assert!(!rate_allow(&mut e, "events", 2, 60.0, 0, 1002.0));
        assert!(rate_allow(&mut e, "events", 2, 60.0, 0, 1061.0));
        // 日上限
        let mut e2 = default_entry();
        assert!(rate_allow(&mut e2, "queries", 10, 60.0, 2, 2000.0));
        assert!(rate_allow(&mut e2, "queries", 10, 60.0, 2, 2001.0));
        assert!(!rate_allow(&mut e2, "queries", 10, 60.0, 2, 2002.0));
    }
}
