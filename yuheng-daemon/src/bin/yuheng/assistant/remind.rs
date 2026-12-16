//! 助手提醒（`.yuheng/assistant/reminders/<id>.json`）。
//!
//! 到点 → 本地收件箱 + 通知中心；已连接真实飞书通道时同步外发，未连接/失败只落本地并如实标注。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::Json;

use super::*;

pub fn parse_hm(raw: &str) -> Option<i64> {
    let t = raw.trim();
    let (h, m) = t.split_once(':')?;
    let h: i64 = h.trim().parse().ok()?;
    let m: i64 = m.trim().parse().ok()?;
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return None;
    }
    Some(h * 60 + m)
}

/// 解析时间：ISO 本地时间（`2026-12-16T18:00`）、相对量（`+30m` / `30m` / `2h` / `1d`）、
/// 或 epoch 秒（> 1e9）；其余返回 None。
pub fn parse_at(raw: &str, now: f64) -> Option<f64> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(n) = t.parse::<f64>() {
        if n.is_finite() && n > 0.0 {
            return Some(if n > 1_000_000_000.0 { n } else { now + n });
        }
    }
    let rel = t.trim_start_matches('+');
    if let Some(unit) = rel.chars().last() {
        let mult = match unit.to_ascii_lowercase() {
            's' => Some(1.0),
            'm' => Some(60.0),
            'h' => Some(3600.0),
            'd' => Some(86400.0),
            _ => None,
        };
        if let Some(m) = mult {
            let num_part = &rel[..rel.len() - unit.len_utf8()];
            if let Ok(n) = num_part.trim().parse::<f64>() {
                if n.is_finite() && n >= 0.0 {
                    return Some(now + n * m);
                }
            }
        }
    }
    crate::team::decision::parse_iso_local(t)
}

pub fn reminder_path(root: &Path, id: &str) -> PathBuf {
    reminders_dir(root).join(format!("{}.json", crate::team::safe_seg(id)))
}

/// 列出全部提醒（按提醒时间升序）。
pub fn list_reminders(root: &Path) -> Vec<Json> {
    read_all(root)
}

fn read_all(root: &Path) -> Vec<Json> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(reminders_dir(root)) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            if let Some(v) = read_json_file(&p) {
                if js_str(&v, "id").is_empty() {
                    continue;
                }
                out.push(v);
            }
        }
    }
    out.sort_by(|a, b| {
        js_num(a, "remind_at")
            .partial_cmp(&js_num(b, "remind_at"))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

fn save_reminder(root: &Path, r: &Json) -> Result<(), ToolError> {
    ensure_dirs(root)?;
    let id = js_str(r, "id");
    write_json_file(&reminder_path(root, &id), r)
}

pub fn add(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let title = arg(args, "title");
    if title.is_empty() {
        return Err(err("usage", "缺少 title（提醒内容）"));
    }
    let now = crate::team::now_ts();
    let raw_at = {
        let a = arg(args, "at");
        if !a.is_empty() {
            a.to_string()
        } else {
            let r = arg(args, "remind_at");
            if !r.is_empty() {
                r.to_string()
            } else {
                let d = arg(args, "delay_s");
                if !d.is_empty() {
                    format!("+{}s", d)
                } else {
                    String::new()
                }
            }
        }
    };
    if raw_at.is_empty() {
        return Err(err(
            "usage",
            "缺少 at（例如 2026-12-16T18:00，或 +30m / 30m）",
        ));
    }
    let remind_at = parse_at(&raw_at, now)
        .ok_or_else(|| err("usage", format!("at 时间看不懂：{}", raw_at)))?;
    if remind_at <= now - 60.0 {
        return Err(err(
            "usage",
            "提醒时间已经过去：请给一个未来时间（如 +10m 或 2026-12-16T18:00）",
        ));
    }
    let id = crate::team::gen_id("rem");
    let mut r = Json::obj();
    r.set("id", Json::Str(id.clone()));
    r.set("title", Json::Str(crate::team::truncate_chars(title, 80)));
    r.set("note", Json::Str(arg(args, "note").to_string()));
    r.set("remind_at", Json::Num(remind_at));
    r.set("remind_iso", Json::Str(crate::team::iso_local(remind_at)));
    r.set("status", Json::Str("pending".into()));
    r.set("created_at", Json::Num(now));
    r.set("fired_at", Json::Num(0.0));
    r.set("via", Json::Str(String::new()));
    r.set("delivered", Json::Bool(false));
    r.set("channel_note", Json::Str(String::new()));
    save_reminder(root, &r)?;
    audit(
        root,
        "assistant.remind.add",
        &[("id", Json::Str(id.clone())), ("at", Json::Str(crate::team::iso_local(remind_at)))],
    );
    Ok(r)
}

pub fn fire_due(root: &Path, now: f64) -> Result<Vec<Json>, ToolError> {
    let all = read_all(root);
    let mut fired: Vec<Json> = Vec::new();
    for mut r in all {
        if js_str(&r, "status") != "pending" {
            continue;
        }
        if js_num(&r, "remind_at") > now {
            continue;
        }
        let id = js_str(&r, "id");
        let title = js_str(&r, "title");
        let note = js_str(&r, "note");
        let body = if note.trim().is_empty() { title.clone() } else { note.clone() };

        let notice = crate::team::channel::send_notice(root, &format!("玉衡提醒：{}", title), &body);
        let configured = js_bool(&notice, "configured");
        let sent_ok = configured && js_bool(&notice, "ok");
        let channel_note = if sent_ok {
            "已通过飞书通道外发".to_string()
        } else if !configured {
            "未配置外部通道：已落本地收件箱（未外发）".to_string()
        } else {
            format!(
                "飞书外发失败：{}；已落本地收件箱",
                js_str(&notice, "error")
            )
        };

        let mut item = Json::obj();
        item.set("id", Json::Str(crate::team::gen_id("inb")));
        item.set("at", Json::Num(now));
        item.set("at_iso", Json::Str(crate::team::iso_local(now)));
        item.set("kind", Json::Str("reminder".into()));
        item.set("ref", Json::Str(id.clone()));
        item.set("title", Json::Str(format!("提醒：{}", title)));
        item.set("headline", Json::Str(crate::team::truncate_chars(&title, 80)));
        item.set("body", Json::Str(crate::team::truncate_chars(&body, 800)));
        item.set("via", Json::Str(if sent_ok { "feishu".into() } else { "local_inbox".into() }));
        item.set("external", Json::Bool(sent_ok));
        item.set("delivered", Json::Bool(true));
        item.set("note", Json::Str(channel_note.clone()));
        let _ = push_inbox(root, item);

        let _ = yuheng_daemon::notify::add(
            root,
            "system",
            &format!("提醒：{}", title),
            &crate::team::truncate_chars(&title, 80),
            &body,
            "#assistant",
            "high",
            &format!("reminder:{}", id),
        );

        r.set("status", Json::Str("fired".into()));
        r.set("fired_at", Json::Num(now));
        r.set(
            "via",
            Json::Str(if sent_ok { "feishu".into() } else { "local_inbox".into() }),
        );
        r.set("delivered", Json::Bool(true));
        r.set("channel_note", Json::Str(channel_note));
        save_reminder(root, &r)?;
        audit(
            root,
            "assistant.remind.fire",
            &[
                ("id", Json::Str(id)),
                ("external", Json::Bool(sent_ok)),
            ],
        );
        fired.push(r);
    }
    Ok(fired)
}

pub fn reminder_tool(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut action = arg(args, "action").to_ascii_lowercase();
    if action.is_empty() {
        action = if !arg(args, "title").is_empty() { "add".into() } else { "list".into() };
    }
    match action.as_str() {
        "add" | "create" => {
            let r = add(root, args)?;
            let mut out = Json::obj();
            out.set("saved", Json::Bool(true));
            out.set("reminder", r);
            Ok(out)
        }
        "list" => {
            let all = read_all(root);
            let pending = all.iter().filter(|r| js_str(r, "status") == "pending").count();
            let mut out = Json::obj();
            out.set("count", Json::Num(all.len() as f64));
            out.set("pending", Json::Num(pending as f64));
            out.set("reminders", Json::Arr(all));
            out.set("inbox", Json::Arr(inbox_list(root, 20)));
            out.set("path", Json::Str(crate::team::rel(root, &reminders_dir(root))));
            Ok(out)
        }
        "done" | "cancel" | "dismiss" => {
            let id = arg(args, "id").to_string();
            if id.is_empty() {
                return Err(err("usage", "缺少 id"));
            }
            let p = reminder_path(root, &id);
            let mut r = read_json_file(&p)
                .ok_or_else(|| err("not_found", format!("没有这个提醒：{}", id)))?;
            let st = if action == "done" { "done" } else { "cancelled" };
            r.set("status", Json::Str(st.into()));
            save_reminder(root, &r)?;
            audit(root, "assistant.remind.status", &[("id", Json::Str(id)), ("status", Json::Str(st.into()))]);
            let mut out = Json::obj();
            out.set("saved", Json::Bool(true));
            out.set("reminder", r);
            Ok(out)
        }
        "fire_due" | "tick" => {
            let fired = fire_due(root, crate::team::now_ts())?;
            let mut out = Json::obj();
            out.set("fired", Json::Num(fired.len() as f64));
            out.set("items", Json::Arr(fired));
            Ok(out)
        }
        other => Err(err(
            "usage",
            format!("未知 action：{}（add / list / done / cancel / fire_due）", other),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::inbox_list;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-assist-remind-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_at_iso_and_relative() {
        let now = 1_800_000_000.0;
        assert_eq!(parse_at("+30m", now), Some(now + 1800.0));
        assert_eq!(parse_at("2h", now), Some(now + 7200.0));
        let iso = parse_at("2026-12-16T18:00", now).unwrap();
        assert!(iso > 0.0);
        assert!(parse_at("不是时间", now).is_none());
        assert_eq!(parse_hm("22:00"), Some(1320));
        assert_eq!(parse_hm("25:00"), None);
    }

    #[test]
    fn add_and_fire_due_falls_back_to_local_inbox_without_channel() {
        let root = tmp_root("fire");
        let mut a = HashMap::new();
        a.insert("title".into(), "提交报销".into());
        a.insert("delay_s".into(), "5".into());
        a.insert("note".into(), "别忘了发票抬头".into());
        let r = add(&root, &a).unwrap();
        let id = js_str(&r, "id");
        assert_eq!(js_str(&r, "status"), "pending");
        let now = crate::team::now_ts();
        // 未到点不触发
        assert_eq!(fire_due(&root, now).unwrap().len(), 0);
        // 到点触发：未配置通道 → 本地收件箱
        let fired = fire_due(&root, now + 10.0).unwrap();
        assert_eq!(fired.len(), 1);
        assert_eq!(js_str(&fired[0], "id"), id);
        assert_eq!(js_str(&fired[0], "status"), "fired");
        assert_eq!(js_str(&fired[0], "via"), "local_inbox");
        let inbox = inbox_list(&root, 10);
        assert_eq!(inbox.len(), 1);
        assert_eq!(js_str(&inbox[0], "kind"), "reminder");
        assert_eq!(inbox[0].get("external").and_then(|x| x.as_bool()), Some(false));
        assert!(js_str(&inbox[0], "note").contains("未配置"));
        // 幂等：不会重复触发
        assert_eq!(fire_due(&root, now + 20.0).unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
