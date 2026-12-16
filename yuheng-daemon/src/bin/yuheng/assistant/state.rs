//! 助手状态与目标（`.yuheng/assistant/{state.json, goals.json}`）。

use std::path::{Path, PathBuf};

use yuheng_daemon::json::Json;

use super::*;

pub fn state_path(root: &Path) -> PathBuf {
    assistant_dir(root).join("state.json")
}

fn default_state(now: f64) -> Json {
    let mut o = Json::obj();
    o.set("schema", Json::Str("assistant.state@1".into()));
    o.set("created_at", Json::Num(now));
    o.set("updated_at", Json::Num(now));
    o.set("last_tick", Json::Num(0.0));
    o.set("mode_pref", Json::Str("solo".into()));
    let mut mode = Json::obj();
    mode.set("pref", Json::Str("solo".into()));
    mode.set("effective", Json::Str("solo".into()));
    mode.set("last_effective", Json::Str(String::new()));
    mode.set("downgraded_from", Json::Str(String::new()));
    mode.set("downgraded_at", Json::Num(0.0));
    mode.set("downgrade_reason", Json::Str(String::new()));
    mode.set("shared_confirmed", Json::Bool(false));
    o.set("mode", mode);
    let mut daily = Json::obj();
    daily.set("day", Json::Str(String::new()));
    daily.set("count", Json::Num(0.0));
    o.set("daily", daily);
    o.set("dedupe", Json::obj());
    o.set("seen_events", Json::obj());
    o.set("seen_gates", Json::obj());
    o.set("seen_goals", Json::obj());
    o.set("seen_tasks", Json::obj());
    o
}

pub fn load(root: &Path) -> Json {
    let now = crate::team::now_ts();
    let mut v = read_json_file(&state_path(root)).unwrap_or_else(|| default_state(now));
    if !matches!(v, Json::Obj(_)) {
        v = default_state(now);
    }
    let base = default_state(now);
    if let Json::Obj(kv) = base {
        for (k, val) in kv {
            if v.get(&k).is_none() {
                v.set(&k, val);
            }
        }
    }
    v
}

fn prune(v: &mut Json, now: f64) {
    let cutoff = now - 7.0 * 86400.0;
    for map_key in ["dedupe", "seen_events", "seen_gates", "seen_goals", "seen_tasks"] {
        let entries = v
            .get(map_key)
            .and_then(|x| x.as_obj())
            .cloned()
            .unwrap_or_default();
        let mut obj = Json::obj();
        for (k, val) in entries {
            let ts = val.as_f64().unwrap_or(0.0);
            if ts >= cutoff {
                obj.set(&k, Json::Num(ts));
            }
        }
        v.set(map_key, obj);
    }
}

pub fn save(root: &Path, v: &Json) -> Result<(), ToolError> {
    ensure_dirs(root)?;
    let mut copy = v.clone();
    prune(&mut copy, crate::team::now_ts());
    write_json_file(&state_path(root), &copy)
}

/// 读-改-写状态（进程内串行）。
pub fn update<F: FnOnce(&mut Json)>(root: &Path, f: F) -> Result<Json, ToolError> {
    let _g = lock();
    let now = crate::team::now_ts();
    let mut v = load(root);
    f(&mut v);
    v.set("updated_at", Json::Num(now));
    ensure_dirs(root)?;
    prune(&mut v, now);
    write_json_file(&state_path(root), &v)?;
    Ok(v)
}

/* -------------------------------- 目标 -------------------------------- */

pub fn goals_path(root: &Path) -> PathBuf {
    assistant_dir(root).join("goals.json")
}

pub fn load_goals(root: &Path) -> Vec<Json> {
    read_json_file(&goals_path(root))
        .and_then(|v| v.get("goals").and_then(|x| x.as_arr()).cloned())
        .unwrap_or_default()
}

fn save_goals(root: &Path, goals: &[Json]) -> Result<(), ToolError> {
    ensure_dirs(root)?;
    let mut out = Json::obj();
    out.set("schema", Json::Str("assistant.goals@1".into()));
    out.set("updated_at", Json::Num(crate::team::now_ts()));
    out.set("goals", Json::Arr(goals.to_vec()));
    write_json_file(&goals_path(root), &out)
}

/// 目标列表：active 在前，按到期时间升序（无到期时间排最后）。
pub fn list_goals(root: &Path) -> Vec<Json> {
    let mut goals = load_goals(root);
    goals.sort_by(|a, b| {
        let sa = if js_str(a, "status") == "active" { 0 } else { 1 };
        let sb = if js_str(b, "status") == "active" { 0 } else { 1 };
        let da = js_num(a, "due_at");
        let db = js_num(b, "due_at");
        let da = if da > 0.0 { da } else { f64::MAX };
        let db = if db > 0.0 { db } else { f64::MAX };
        sa.cmp(&sb)
            .then(da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal))
    });
    goals
}

pub fn goal_tool(root: &Path, args: &std::collections::HashMap<String, String>) -> Result<Json, ToolError> {
    let mut action = arg(args, "action").to_ascii_lowercase();
    if action.is_empty() {
        action = if !arg(args, "title").is_empty() { "add".into() } else { "list".into() };
    }
    match action.as_str() {
        "list" => {
            let all = list_goals(root);
            let active = all.iter().filter(|g| js_str(g, "status") == "active").count();
            let mut out = Json::obj();
            out.set("schema", Json::Str("assistant.goals@1".into()));
            out.set("count", Json::Num(all.len() as f64));
            out.set("active", Json::Num(active as f64));
            out.set("goals", Json::Arr(all));
            out.set("path", Json::Str(crate::team::rel(root, &goals_path(root))));
            Ok(out)
        }
        "add" => {
            let title = arg(args, "title");
            if title.is_empty() {
                return Err(err("usage", "缺少 title（目标名称）"));
            }
            let now = crate::team::now_ts();
            let due_raw = {
                let a = arg(args, "due");
                if a.is_empty() { arg(args, "due_at").to_string() } else { a.to_string() }
            };
            let due_at = if due_raw.is_empty() {
                0.0
            } else {
                remind::parse_at(&due_raw, now)
                    .ok_or_else(|| err("usage", format!("due 时间看不懂：{}（用 2026-12-20T18:00 或 +2d）", due_raw)))?
            };
            let id = crate::team::gen_id("goal");
            let mut g = Json::obj();
            g.set("id", Json::Str(id.clone()));
            g.set("title", Json::Str(crate::team::truncate_chars(title, 80)));
            g.set("note", Json::Str(arg(args, "note").to_string()));
            g.set("due_at", Json::Num(due_at));
            g.set(
                "due",
                Json::Str(if due_at > 0.0 { crate::team::iso_local(due_at) } else { String::new() }),
            );
            g.set("status", Json::Str("active".into()));
            g.set("created_at", Json::Num(now));
            g.set("done_at", Json::Num(0.0));
            let mut goals = load_goals(root);
            goals.retain(|x| js_str(x, "id") != id);
            goals.push(g.clone());
            save_goals(root, &goals)?;
            audit(root, "assistant.goal.add", &[("id", Json::Str(id.clone()))]);
            let mut out = Json::obj();
            out.set("saved", Json::Bool(true));
            out.set("goal", g);
            out.set("count", Json::Num(goals.len() as f64));
            Ok(out)
        }
        "done" | "drop" | "cancel" => {
            let id = arg(args, "id").to_string();
            if id.is_empty() {
                return Err(err("usage", "缺少 id"));
            }
            let mut goals = load_goals(root);
            let mut found = None;
            for g in goals.iter_mut() {
                if js_str(g, "id") == id {
                    let st = if action == "done" { "done" } else { "dropped" };
                    g.set("status", Json::Str(st.into()));
                    g.set("done_at", Json::Num(crate::team::now_ts()));
                    found = Some(g.clone());
                }
            }
            let g = found.ok_or_else(|| err("not_found", format!("没有这个目标：{}", id)))?;
            save_goals(root, &goals)?;
            audit(root, "assistant.goal.done", &[("id", Json::Str(id))]);
            let mut out = Json::obj();
            out.set("saved", Json::Bool(true));
            out.set("goal", g);
            Ok(out)
        }
        other => Err(err("usage", format!("未知 action：{}（list / add / done / drop）", other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-assist-state-{}-{}-{}",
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
    fn state_defaults_and_roundtrip() {
        let root = tmp_root("state");
        let s = load(&root);
        assert_eq!(js_str(&s, "schema"), "assistant.state@1");
        assert_eq!(js_str(&s, "mode_pref"), "solo");
        update(&root, |v| {
            v.set("last_tick", Json::Num(123.0));
        })
        .unwrap();
        let s2 = load(&root);
        assert_eq!(js_num(&s2, "last_tick"), 123.0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn goal_add_list_and_done() {
        let root = tmp_root("goal");
        let mut a = HashMap::new();
        a.insert("title".into(), "完成支架交付包".into());
        a.insert("due".into(), "2026-12-20T18:00".into());
        let r = goal_tool(&root, &a).unwrap();
        assert_eq!(js_str(r.get("goal").unwrap(), "status"), "active");
        let id = js_str(r.get("goal").unwrap(), "id");
        assert!(js_num(r.get("goal").unwrap(), "due_at") > 0.0);
        let mut la = HashMap::new();
        la.insert("action".into(), "list".into());
        let list = goal_tool(&root, &la).unwrap();
        assert_eq!(js_num(&list, "active"), 1.0);
        let mut da = HashMap::new();
        da.insert("action".into(), "done".into());
        da.insert("id".into(), id);
        let done = goal_tool(&root, &da).unwrap();
        assert_eq!(js_str(done.get("goal").unwrap(), "status"), "done");
        let _ = std::fs::remove_dir_all(&root);
    }
}
