//! 事件信封：唯一入口格式（PLAN_v1 §4）。
//!
//! 任何来源都必须先过这里：校验 → 去重 → 落盘 → 投信箱。
//! 主策划只读信封，不读原始 webhook / cron 参数。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use yuheng_daemon::json::{self, Json};

use crate::team::{self, mailbox, repo, roster};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

pub const KINDS: [&str; 9] = [
    "goal",
    "im_message",
    "schedule",
    "gate_red",
    "fs_change",
    "meeting_request",
    "timeout",
    "owner_note",
    "task",
];

const PRIORITIES: [&str; 3] = ["p0", "p1", "p2"];
const DEDUPE_WINDOW_S: f64 = 600.0;

fn s(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// 手写投放：`envelope` 是完整信封的 JSON 字符串。
pub fn event_push(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let raw = args
        .get("envelope")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 envelope（信封 JSON 字符串）"))?;
    let mut v = json::parse(raw).map_err(|e| err("bad_json", format!("信封不是合法 JSON: {}", e)))?;
    if !matches!(v, Json::Obj(_)) {
        return Err(err("envelope_invalid", "信封必须是 JSON 对象"));
    }
    let to = args.get("to").map(|s| s.trim()).unwrap_or("");
    if !to.is_empty() {
        v.set("delivered_to", Json::Str(to.to_string()));
    }
    normalize(&mut v)?;
    deliver(root, v)
}

pub fn event_list(_root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let kind = args.get("kind").map(|s| s.as_str()).unwrap_or("");
    let status = args.get("status").map(|s| s.as_str()).unwrap_or("");
    let limit: usize = args
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    let mut out = repo::events(&c, &project, kind, status, limit)?;
    out.set("project", Json::Str(project));
    Ok(out)
}

/// 校验并补齐默认字段；入参已经是对象。
pub fn normalize(v: &mut Json) -> Result<(), ToolError> {
    if v.get("v").and_then(|x| x.as_f64()).unwrap_or(0.0) < 1.0 {
        v.set("v", Json::Num(1.0));
    }
    let kind = s(v, "kind");
    if !KINDS.contains(&kind.as_str()) {
        return Err(err(
            "envelope_invalid",
            format!(
                "kind 不合法: {}（允许 {}）",
                if kind.is_empty() { "(空)" } else { &kind },
                KINDS.join(" / ")
            ),
        ));
    }
    let title = s(v, "title");
    if title.trim().is_empty() {
        return Err(err("envelope_invalid", "缺少 title"));
    }
    v.set("title", Json::Str(team::truncate_chars(title.trim(), 40)));

    let body = s(v, "body");
    let cut = team::truncate_chars(&body, 2000);
    if cut.chars().count() < body.chars().count() {
        v.set("truncated", Json::Bool(true));
    }
    v.set("body", Json::Str(cut));

    if !matches!(v.get("source"), Some(Json::Obj(_))) {
        let mut src = Json::obj();
        src.set("type", Json::Str("unknown".into()));
        src.set("ref", Json::Str("".into()));
        src.set("actor", Json::Str("未标注".into()));
        // 默认按内部处理：外部来源必须由适配器显式声明 trust=external
        src.set("trust", Json::Str("internal".into()));
        v.set("source", src);
    }

    let priority = s(v, "priority");
    let priority = if PRIORITIES.contains(&priority.as_str()) {
        priority
    } else {
        "p2".to_string()
    };
    v.set("priority", Json::Str(priority));

    if v.get("received_at").and_then(|x| x.as_str()).is_none() {
        v.set(
            "received_at",
            Json::Str(team::iso_local(team::now_ts())),
        );
    }
    if v.get("dedupe_key").and_then(|x| x.as_str()).is_none() {
        let src_ref = v
            .get("source")
            .and_then(|x| x.get("ref"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let key = format!("{}|{}|{}", kind, src_ref, s(v, "body"));
        v.set("dedupe_key", Json::Str(team::stable_hash(&key)));
    }
    if v.get("status").and_then(|x| x.as_str()).is_none() {
        let st = if kind == "goal" { "active" } else { "new" };
        v.set("status", Json::Str(st.to_string()));
    }
    if !matches!(v.get("budget"), Some(Json::Obj(_))) {
        let mut b = Json::obj();
        b.set("tokens", Json::Num(20000.0));
        b.set("wall_ms", Json::Num(120000.0));
        b.set("max_turns", Json::Num(6.0));
        v.set("budget", b);
    }
    let trace_empty = v
        .get("trace")
        .and_then(|x| x.as_arr())
        .map(|a| a.is_empty())
        .unwrap_or(true);
    if trace_empty {
        let mut t = Json::obj();
        t.set("at", Json::Str(team::iso_local(team::now_ts())));
        t.set("by", Json::Str("kernel".into()));
        t.set("act", Json::Str("ingest".into()));
        v.set("trace", Json::Arr(vec![t]));
    }
    Ok(())
}

fn archive_path(root: &Path, v: &Json) -> String {
    let _ = root;
    let kind = s(v, "kind");
    if kind == "goal" {
        return "goals".to_string();
    }
    team::day_key(team::now_ts())
}

/// 落盘 + 建索引 + 投信箱。失败点集中在写文件，其他都能重放。
pub fn deliver(root: &Path, mut v: Json) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();

    let mut id = s(&v, "id");
    if id.is_empty() {
        id = team::gen_id("evt");
    }
    // 同 id 重复写入时换新 id，保证文件名唯一
    let mut path = team::events_dir(root)
        .join(archive_path(root, &v))
        .join(format!("{}.json", team::safe_seg(&id)));
    if path.exists() {
        id = team::gen_id("evt");
        path = team::events_dir(root)
            .join(archive_path(root, &v))
            .join(format!("{}.json", team::safe_seg(&id)));
    }
    v.set("id", Json::Str(id.clone()));

    // 去重：同 dedupe_key 在窗口内已有一条未丢弃的 → 不新建，只在原信封 trace 追加（v1 §4.2）
    let dedupe = s(&v, "dedupe_key");
    let since = team::now_ts() - DEDUPE_WINDOW_S;
    let duplicate = if dedupe.is_empty() {
        String::new()
    } else {
        let n = repo::dedupe_count(&c, &project, &dedupe, since)?;
        if n > 0 {
            repo::last_dedupe(&c, &project, &dedupe, since)?
        } else {
            String::new()
        }
    };
    if !duplicate.is_empty() {
        let orig_rel = repo::event_path(&c, &project, &duplicate)?;
        if !orig_rel.is_empty() {
            let p = root.join(&orig_rel);
            if let Ok(text) = fs::read_to_string(&p) {
                if let Ok(mut orig) = json::parse(text.trim_start_matches('\u{feff}')) {
                    let mut trace = match orig.get("trace").and_then(|x| x.as_arr()) {
                        Some(a) => a.clone(),
                        None => Vec::new(),
                    };
                    let mut t = Json::obj();
                    t.set("at", Json::Str(team::iso_local(team::now_ts())));
                    t.set("by", Json::Str("kernel".into()));
                    t.set("act", Json::Str("duplicate".into()));
                    t.set("of", Json::Str(id.clone()));
                    trace.push(t);
                    orig.set("trace", Json::Arr(trace));
                    fs::write(&p, orig.to_pretty()).ok();
                }
            }
        }
        crate::audit::log(
            root,
            "team.event.ingest",
            &[
                ("event", Json::Str(id.clone())),
                ("kind", Json::Str(s(&v, "kind"))),
                ("priority", Json::Str(s(&v, "priority"))),
                ("status", Json::Str("dropped".into())),
                ("duplicate_of", Json::Str(duplicate.clone())),
                ("path", Json::Str(orig_rel.clone())),
            ],
        );
        let mut out = Json::obj();
        out.set("event_id", Json::Str(duplicate.clone()));
        out.set("kind", Json::Str(s(&v, "kind")));
        out.set("priority", Json::Str(s(&v, "priority")));
        out.set("status", Json::Str("dropped".into()));
        out.set("path", Json::Str(orig_rel));
        out.set("mailbox", Json::Str(String::new()));
        out.set("duplicate", Json::Bool(true));
        out.set("duplicate_of", Json::Str(duplicate));
        return Ok(out);
    }

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| err("io", format!("建事件目录失败: {}", e)))?;
    }
    fs::write(&path, v.to_pretty())
        .map_err(|e| err("io", format!("写信封失败 {}: {}", path.display(), e)))?;
    let rel_path = team::rel(root, &path);
    repo::insert_event(&c, &project, &v, &rel_path)?;

    // 投递：投给 delivered_to，缺省投主策划
    let mut to = s(&v, "delivered_to");
    if to.is_empty() {
        to = roster::ensure_planner(root)?;
    }
    v.set("delivered_to", Json::Str(to.clone()));
    let p = mailbox::deliver(root, &to, &v)?;
    let mailbox_rel = team::rel(root, &p);
    // 把投递结果补进索引与文件
    fs::write(&path, v.to_pretty()).ok();

    crate::audit::log(
        root,
        "team.event.ingest",
        &[
            ("event", Json::Str(id.clone())),
            ("kind", Json::Str(s(&v, "kind"))),
            ("priority", Json::Str(s(&v, "priority"))),
            ("status", Json::Str(s(&v, "status"))),
            ("duplicate_of", Json::Str(String::new())),
            ("path", Json::Str(rel_path.clone())),
        ],
    );

    let mut out = Json::obj();
    out.set("event_id", Json::Str(id));
    out.set("kind", Json::Str(s(&v, "kind")));
    out.set("priority", Json::Str(s(&v, "priority")));
    out.set("status", Json::Str(s(&v, "status")));
    out.set("path", Json::Str(rel_path));
    out.set("mailbox", Json::Str(mailbox_rel));
    out.set("duplicate", Json::Bool(false));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(items: &[(&str, &str)]) -> Json {
        let mut v = Json::obj();
        for (k, val) in items {
            v.set(k, Json::Str(val.to_string()));
        }
        v
    }

    #[test]
    fn rejects_unknown_kind() {
        let mut v = obj(&[("kind", "chat"), ("title", "x")]);
        assert!(normalize(&mut v).is_err());
    }

    #[test]
    fn fills_defaults_and_truncates() {
        let long: String = "测".repeat(2600);
        let mut v = obj(&[
            ("kind", "owner_note"),
            ("title", "标题"),
            ("body", &long),
            ("priority", "p9"),
        ]);
        normalize(&mut v).unwrap();
        assert_eq!(v.get("priority").and_then(|x| x.as_str()), Some("p2"));
        assert_eq!(v.get("truncated").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(
            v.get("body").and_then(|x| x.as_str()).map(|s| s.chars().count()),
            Some(2000)
        );
        assert!(v.get("dedupe_key").and_then(|x| x.as_str()).is_some());
        assert_eq!(v.get("status").and_then(|x| x.as_str()), Some("new"));
    }

    #[test]
    fn goal_is_active() {
        let mut v = obj(&[("kind", "goal"), ("title", "拿省一")]);
        normalize(&mut v).unwrap();
        assert_eq!(v.get("status").and_then(|x| x.as_str()), Some("active"));
    }

    #[test]
    fn external_trust_kept() {
        let mut v = obj(&[("kind", "im_message"), ("title", "群里问价")]);
        let mut src = Json::obj();
        src.set("type", Json::Str("im".into()));
        src.set("trust", Json::Str("external".into()));
        v.set("source", src);
        normalize(&mut v).unwrap();
        assert_eq!(
            v.get("source").and_then(|x| x.get("trust")).and_then(|x| x.as_str()),
            Some("external")
        );
    }
}
