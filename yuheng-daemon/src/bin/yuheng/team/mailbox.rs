//! 信箱：一个 agent 一个目录，inbox → processing → done，失败进 dead。
//!
//! 认领用「改名」实现：目标已存在就失败，天然幂等，不引入锁文件。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::{self, Json};

use crate::team::{self, repo};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn box_dir(root: &Path, agent_id: &str, state: &str) -> PathBuf {
    team::team_dir(root)
        .join("mail")
        .join(team::safe_seg(agent_id))
        .join(state)
}

pub fn deliver(root: &Path, agent_id: &str, env: &Json) -> Result<PathBuf, ToolError> {
    let event_id = env
        .get("id")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("envelope_invalid", "信封缺少 id，无法投递"))?;
    let dir = box_dir(root, agent_id, "inbox");
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建信箱失败: {}", e)))?;
    let path = dir.join(format!("{}.json", team::safe_seg(event_id)));
    fs::write(&path, env.to_pretty())
        .map_err(|e| err("io", format!("写信箱失败 {}: {}", path.display(), e)))?;
    Ok(path)
}

/// 认领超时时间：优先读项目内 `config/team.json`，读不到用 180 秒。
fn claim_timeout_s(root: &Path) -> f64 {
    let p = root.join("config").join("team.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.get("claim_timeout_s").and_then(|x| x.as_f64()))
        .filter(|n| *n > 0.0)
        .unwrap_or(180.0)
}

/// 把卡在 processing 里超时的信封退回 inbox，避免进程重启后永远卡住。
fn recover(root: &Path, agent_id: &str) -> Result<usize, ToolError> {
    let from = box_dir(root, agent_id, "processing");
    let to = box_dir(root, agent_id, "inbox");
    if !from.is_dir() {
        return Ok(0);
    }
    let limit = claim_timeout_s(root);
    let now = team::now_ts();
    let mut moved = 0usize;
    let rd = fs::read_dir(&from).map_err(|e| err("io", e.to_string()))?;
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let age = ent
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| now - d.as_secs_f64())
            .unwrap_or(0.0);
        if age < limit {
            continue;
        }
        fs::create_dir_all(&to).ok();
        let target = to.join(ent.file_name());
        if !target.exists() && fs::rename(&p, &target).is_ok() {
            moved += 1;
        }
    }
    Ok(moved)
}

fn read_env(path: &Path) -> Option<Json> {
    let text = fs::read_to_string(path).ok()?;
    json::parse(text.trim_start_matches('\u{feff}')).ok()
}

/// 列信箱。`agent_id` 留空表示扫所有 agent。
pub fn mail_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let agent = args.get("agent").map(|s| s.as_str()).unwrap_or("").trim();
    let state = args
        .get("state")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("inbox");
    let limit: usize = args
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50);

    let base = team::team_dir(root).join("mail");
    let mut agents: Vec<String> = Vec::new();
    if agent.is_empty() {
        if let Ok(rd) = fs::read_dir(&base) {
            for ent in rd.flatten() {
                if ent.path().is_dir() {
                    agents.push(ent.file_name().to_string_lossy().to_string());
                }
            }
        }
    } else {
        agents.push(agent.to_string());
    }
    agents.sort();

    let mut items: Vec<(f64, Json)> = Vec::new();
    for a in &agents {
        let _ = recover(root, a);
        let dir = box_dir(root, a, state);
        let rd = match fs::read_dir(&dir) {
            Ok(x) => x,
            Err(_) => continue,
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() {
                continue;
            }
            let mtime = ent
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let mut o = Json::obj();
            o.set("file", Json::Str(team::rel(root, &p)));
            match read_env(&p) {
                Some(v) => {
                    let g = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
                    o.set("event_id", Json::Str(g("id")));
                    o.set("kind", Json::Str(g("kind")));
                    o.set("title", Json::Str(g("title")));
                    o.set("priority", Json::Str(g("priority")));
                    o.set("status", Json::Str(g("status")));
                    o.set("received_at", Json::Str(g("received_at")));
                }
                None => {
                    o.set("broken", Json::Bool(true));
                }
            }
            o.set("agent_id", Json::Str(a.clone()));
            o.set("state", Json::Str(state.to_string()));
            o.set("mtime", Json::Num(mtime));
            items.push((mtime, o));
        }
    }
    items.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let total = items.len();
    let list: Vec<Json> = items.into_iter().take(limit).map(|x| x.1).collect();

    let mut out = Json::obj();
    out.set("agent", Json::Str(agent.to_string()));
    out.set("state", Json::Str(state.to_string()));
    out.set("total", Json::Num(total as f64));
    out.set("count", Json::Num(list.len() as f64));
    out.set("items", Json::Arr(list));
    Ok(out)
}

/// 认领：inbox → processing。`event_id` 留空取最早的一封。
pub fn claim(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    claim_impl(root, args, true)
}

fn claim_impl(
    root: &Path,
    args: &HashMap<String, String>,
    touch_db: bool,
) -> Result<Json, ToolError> {
    let agent = args
        .get("agent")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 agent"))?;
    let _ = recover(root, agent);
    let inbox = box_dir(root, agent, "inbox");
    let want = args.get("event_id").map(|s| s.as_str()).unwrap_or("").trim();

    let file = if want.is_empty() {
        let mut names: Vec<String> = Vec::new();
        if let Ok(rd) = fs::read_dir(&inbox) {
            for ent in rd.flatten() {
                let n = ent.file_name().to_string_lossy().to_string();
                if n.ends_with(".json") {
                    names.push(n);
                }
            }
        }
        names.sort();
        match names.first() {
            Some(n) => n.clone(),
            None => return Err(err("empty", format!("{} 的收件箱是空的", agent))),
        }
    } else {
        format!("{}.json", team::safe_seg(want))
    };

    let src = inbox.join(&file);
    if !src.is_file() {
        return Err(err("not_found", format!("收件箱里没有 {}", file)));
    }
    let proc_dir = box_dir(root, agent, "processing");
    fs::create_dir_all(&proc_dir).map_err(|e| err("io", e.to_string()))?;
    let dst = proc_dir.join(&file);
    if dst.exists() {
        return Err(err("busy", format!("{} 已在处理中", file)));
    }
    fs::rename(&src, &dst).map_err(|e| err("io", format!("认领失败: {}", e)))?;

    let env = read_env(&dst).unwrap_or_else(Json::obj);
    let event_id = env
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if !event_id.is_empty() && touch_db {
        if let Ok(c) = repo::open() {
            let project = repo::project_slug();
            let _ = repo::set_event_status(&c, &project, &event_id, "claimed", "");
        }
    }
    crate::audit::log(
        root,
        "team.mail.claim",
        &[
            ("agent", Json::Str(agent.to_string())),
            ("event", Json::Str(event_id.clone())),
            ("file", Json::Str(team::rel(root, &dst))),
        ],
    );

    let mut out = Json::obj();
    out.set("agent", Json::Str(agent.to_string()));
    out.set("event_id", Json::Str(event_id));
    out.set("file", Json::Str(team::rel(root, &dst)));
    out.set("envelope", env);
    Ok(out)
}

/// 完成：processing → done，结果写回信封并更新索引。
pub fn done(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    done_impl(root, args, true)
}

fn done_impl(
    root: &Path,
    args: &HashMap<String, String>,
    touch_db: bool,
) -> Result<Json, ToolError> {
    let agent = args
        .get("agent")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 agent"))?;
    let event_id = args
        .get("event_id")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 event_id"))?;

    let file = format!("{}.json", team::safe_seg(event_id));
    let src = box_dir(root, agent, "processing").join(&file);
    if !src.is_file() {
        return Err(err("not_found", format!("{} 不在处理中", file)));
    }
    let mut env = read_env(&src).unwrap_or_else(Json::obj);
    env.set("status", Json::Str("done".into()));
    if let Some(raw) = args.get("result").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        match json::parse(raw) {
            Ok(v) => {
                env.set("result", v);
            }
            Err(_) => {
                env.set("result", Json::Str(raw.to_string()));
            }
        }
    }
    let mut trace = match env.get("trace").and_then(|x| x.as_arr()) {
        Some(a) => a.clone(),
        None => Vec::new(),
    };
    let mut item = Json::obj();
    item.set("at", Json::Str(team::iso_local(team::now_ts())));
    item.set("by", Json::Str(agent.to_string()));
    item.set("act", Json::Str("done".into()));
    trace.push(item);
    env.set("trace", Json::Arr(trace));

    let done_dir = box_dir(root, agent, "done");
    fs::create_dir_all(&done_dir).map_err(|e| err("io", e.to_string()))?;
    let dst = done_dir.join(&file);
    fs::write(&dst, env.to_pretty()).map_err(|e| err("io", format!("归档失败: {}", e)))?;
    let _ = fs::remove_file(&src);

    if touch_db {
        if let Ok(c) = repo::open() {
            let project = repo::project_slug();
            let _ = repo::set_event_status(&c, &project, event_id, "done", "");
        }
    }
    crate::audit::log(
        root,
        "team.mail.done",
        &[
            ("agent", Json::Str(agent.to_string())),
            ("event", Json::Str(event_id.to_string())),
            ("file", Json::Str(team::rel(root, &dst))),
        ],
    );

    let mut out = Json::obj();
    out.set("agent", Json::Str(agent.to_string()));
    out.set("event_id", Json::Str(event_id.to_string()));
    out.set("file", Json::Str(team::rel(root, &dst)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yuheng-mail-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn env(id: &str) -> Json {
        let mut v = Json::obj();
        v.set("v", Json::Num(1.0));
        v.set("id", Json::Str(id.into()));
        v.set("kind", Json::Str("owner_note".into()));
        v.set("title", Json::Str("测试".into()));
        v.set("status", Json::Str("new".into()));
        v
    }

    #[test]
    fn deliver_claim_done_roundtrip() {
        let root = tmp("rt");
        deliver(&root, "agent_a", &env("evt_1")).unwrap();
        assert!(box_dir(&root, "agent_a", "inbox").join("evt_1.json").is_file());

        let mut a = HashMap::new();
        a.insert("agent".to_string(), "agent_a".to_string());
        let claimed = claim_impl(&root, &a, false).unwrap();
        assert_eq!(
            claimed.get("event_id").and_then(|x| x.as_str()),
            Some("evt_1")
        );
        assert!(!box_dir(&root, "agent_a", "inbox").join("evt_1.json").exists());
        assert!(box_dir(&root, "agent_a", "processing").join("evt_1.json").is_file());

        let mut d = HashMap::new();
        d.insert("agent".to_string(), "agent_a".to_string());
        d.insert("event_id".to_string(), "evt_1".to_string());
        done_impl(&root, &d, false).unwrap();
        assert!(box_dir(&root, "agent_a", "done").join("evt_1.json").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn second_claim_is_rejected() {
        let root = tmp("dup");
        deliver(&root, "agent_b", &env("evt_2")).unwrap();
        let mut a = HashMap::new();
        a.insert("agent".to_string(), "agent_b".to_string());
        a.insert("event_id".to_string(), "evt_2".to_string());
        assert!(claim_impl(&root, &a, false).is_ok());
        assert!(claim_impl(&root, &a, false).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
