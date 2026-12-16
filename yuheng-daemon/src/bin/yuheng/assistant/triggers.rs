//! 助手触发源与「提前想好路子」top-1 路线。
//!
//! 触发源：定时到点（schedule 调用 assistant.suggest）、入站群消息（events_index im_message，
//! 私聊不产生）、门禁 fail / 任务状态变化（直接读 deliverables/runs 文件）、目标到期、手动。

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use yuheng_daemon::json::Json;

use super::*;

fn name_hint(v: &Json) -> String {
    let n = js_str(v, "name");
    if !n.trim().is_empty() {
        return n;
    }
    js_str(v, "title")
}

/* ------------------------------ 门禁扫描 ------------------------------ */

fn collect_gate_dir(dir: &Path, out: &mut Vec<Json>, seen: &mut Vec<String>) {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let fname = p.file_name().and_then(|x| x.to_str()).unwrap_or("").to_string();
        if fname == "index.json" {
            continue;
        }
        let v = match read_json_file(&p) {
            Some(v) => v,
            None => continue,
        };
        let id = {
            let g = js_str(&v, "gate");
            if g.is_empty() { fname.trim_end_matches(".json").to_string() } else { g }
        };
        if id.is_empty() || seen.iter().any(|x| x == &id) {
            continue;
        }
        seen.push(id.clone());
        let status = {
            let st = js_str(&v, "status");
            if st.is_empty() {
                if v.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) {
                    "pass".to_string()
                } else {
                    "fail".to_string()
                }
            } else {
                st
            }
        };
        let pass = v.get("pass").and_then(|x| x.as_bool()).unwrap_or(status == "pass");
        let mut vio: Vec<Json> = Vec::new();
        if let Some(list) = v.get("violations").and_then(|x| x.as_arr()) {
            for x in list {
                let d = match x {
                    Json::Str(t) => t.clone(),
                    _ => {
                        let d = js_str(x, "detail");
                        if d.is_empty() {
                            js_str(x, "code")
                        } else {
                            d
                        }
                    }
                };
                if !d.trim().is_empty() {
                    vio.push(Json::Str(crate::team::truncate_chars(d.trim(), 240)));
                }
            }
        }
        let mut o = Json::obj();
        o.set("id", Json::Str(id));
        o.set("name", Json::Str(name_hint(&v)));
        o.set("status", Json::Str(status));
        o.set("pass", Json::Bool(pass));
        o.set("violations", Json::Arr(vio));
        o.set("checked_at", v.get("checked_at").cloned().unwrap_or(Json::Null));
        o.set("source", Json::Str(crate::team::rel(dir, &p)));
        out.push(o);
    }
}

fn subdirs(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// 直接读项目里真实的门禁报告（deliverables/*/gates 与 runs/*/.../gates；不读 fixtures 演示数据）。
pub fn scan_gates(root: &Path) -> Vec<Json> {
    let mut out: Vec<Json> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for d in subdirs(&root.join("deliverables")) {
        collect_gate_dir(&d.join("gates"), &mut out, &mut seen);
    }
    for r in subdirs(&root.join("runs")) {
        collect_gate_dir(&r.join("chain").join("gates"), &mut out, &mut seen);
        collect_gate_dir(&r.join("gates"), &mut out, &mut seen);
    }
    out.sort_by(|a, b| js_str(a, "id").cmp(&js_str(b, "id")));
    out
}

/* ------------------------------ 运行任务扫描 ------------------------------ */

/// 直接读 runs/*/chain/ui_state.json（与 task.history 同源），用于「任务状态变化」触发。
pub fn scan_tasks(root: &Path) -> Vec<Json> {
    let mut rows: Vec<(f64, Json)> = Vec::new();
    for r in subdirs(&root.join("runs")) {
        let chain = r.join("chain");
        let sp = chain.join("ui_state.json");
        let text = match fs::read_to_string(&sp) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let v = match yuheng_daemon::json::parse(text.trim_start_matches('\u{feff}')) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let finished = js_num(&v, "finished_at");
        if finished <= 0.0 || js_bool(&v, "running") {
            continue;
        }
        let mut fail_count = 0.0f64;
        if let Some(rep) = read_json_file(&chain.join("chain_report.json")) {
            if let Some(gates) = rep.get("gates") {
                match gates {
                    Json::Arr(a) => {
                        for g in a {
                            let st = js_str(g, "status");
                            if !st.is_empty() && st != "pass" && st != "skipped" {
                                fail_count += 1.0;
                            }
                        }
                    }
                    Json::Obj(kv) => {
                        for (_, g) in kv {
                            let st = js_str(g, "status");
                            if !st.is_empty() && st != "pass" && st != "skipped" {
                                fail_count += 1.0;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut o = Json::obj();
        let run_name = {
            let run = js_str(&v, "run");
            if run.is_empty() {
                r.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default()
            } else {
                run
            }
        };
        o.set("run", Json::Str(run_name));
        o.set("mode", Json::Str(js_str(&v, "mode")));
        o.set("exit_code", Json::Num(js_num(&v, "exit_code")));
        o.set("note", Json::Str(js_str(&v, "note")));
        o.set("started_at", Json::Num(js_num(&v, "started_at")));
        o.set("finished_at", Json::Num(finished));
        o.set("fail_count", Json::Num(fail_count));
        o.set("state_path", Json::Str(crate::team::rel(root, &sp)));
        rows.push((finished, o));
    }
    rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    rows.into_iter().map(|(_, v)| v).collect()
}

/* ------------------------------ 群消息判定 ------------------------------ */

pub fn mention_hit(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["@玉衡", "@机器人", "@_user_1", "@yuheng", "@assistant"]
        .iter()
        .any(|k| lower.contains(&k.to_lowercase()))
}

/* ------------------------------ 触发处理 ------------------------------ */

fn mk_args(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    let mut a = HashMap::new();
    for (k, v) in pairs {
        a.insert((*k).to_string(), (*v).to_string());
    }
    a
}

fn created_brief(r: &Json) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(js_str(r, "id")));
    o.set("headline", Json::Str(js_str(r, "headline")));
    o.set("doc_path", Json::Str(js_str(r, "doc_path")));
    o.set("notified", Json::Bool(js_bool(r, "notified")));
    o.set("suppressed", Json::Str(js_str(r, "suppressed")));
    o
}

fn record_create(
    r: Result<Json, ToolError>,
    created: &mut Vec<Json>,
    skipped: &mut Vec<Json>,
) -> bool {
    match r {
        Ok(v) if v.get("created").and_then(|x| x.as_bool()) == Some(true) => {
            created.push(created_brief(&v));
            true
        }
        Ok(v) => {
            let mut s = Json::obj();
            s.set("skipped", Json::Bool(true));
            s.set("reason", Json::Str(js_str(&v, "reason")));
            s.set("dedupe_key", Json::Str(js_str(&v, "dedupe_key")));
            skipped.push(s);
            false
        }
        Err(e) => {
            let mut s = Json::obj();
            s.set("skipped", Json::Bool(true));
            s.set("reason", Json::Str("error".into()));
            s.set("error", Json::Str(e.message));
            skipped.push(s);
            false
        }
    }
}

fn seen_set(v: &Json, map_key: &str) -> BTreeSet<String> {
    v.get(map_key)
        .and_then(|x| x.as_obj())
        .map(|kv| kv.iter().map(|(k, _)| k.clone()).collect())
        .unwrap_or_default()
}

fn set_to_map(set: &BTreeSet<String>, now: f64) -> Json {
    let mut o = Json::obj();
    for k in set {
        o.set(k, Json::Num(now));
    }
    o
}

const MAX_AUTO_PER_TICK: usize = 5;

/// 主动引擎一次 tick：到期提醒 → 模式评估（自动降级提示）→ 目标到期 / 门禁 fail / 任务失败 / 群消息。
pub fn tick(root: &Path) -> Result<Json, ToolError> {
    let now = crate::team::now_ts();
    ensure_dirs(root)?;
    let cfgv = cfg(root);
    let st0 = state::load(root);
    let mut seen_events = seen_set(&st0, "seen_events");
    let mut seen_gates = seen_set(&st0, "seen_gates");
    let mut seen_goals = seen_set(&st0, "seen_goals");
    let mut seen_tasks = seen_set(&st0, "seen_tasks");

    let mut created: Vec<Json> = Vec::new();
    let mut skipped: Vec<Json> = Vec::new();
    let mut auto_count = 0usize;

    // 1) 到期提醒
    let fired = remind::fire_due(root, now)?;

    // 2) 模式评估（需求：停用/失败路由 → 自动降级并提示）
    let mode_v = mode::eval(root, true)?;

    // 3) 目标到期
    let goal_window = cfg_num(&cfgv, "goal_due_window_h", 24.0) * 3600.0;
    let goals = state::list_goals(root);
    for g in &goals {
        if js_str(g, "status") != "active" {
            continue;
        }
        let due = js_num(g, "due_at");
        if due <= 0.0 || due > now + goal_window {
            continue;
        }
        let gid = js_str(g, "id");
        let key = format!("goal:{}:{}", gid, due as i64);
        if seen_goals.contains(&key) {
            continue;
        }
        seen_goals.insert(key);
        if auto_count >= MAX_AUTO_PER_TICK {
            continue;
        }
        let title = js_str(g, "title");
        let note = js_str(g, "note");
        let prio = if due <= now + 3600.0 { "high" } else { "normal" };
        let a = mk_args(&[
            ("trigger", "goal"),
            ("ref", &gid),
            ("title", &title),
            ("text", &note),
            ("priority", prio),
        ]);
        if record_create(suggest::create(root, &a), &mut created, &mut skipped) {
            auto_count += 1;
        }
    }

    // 4) 门禁 fail
    let gates = scan_gates(root);
    for g in &gates {
        let pass = g.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) || js_str(g, "status") == "pass";
        if pass {
            continue;
        }
        let gid = js_str(g, "id");
        let detail = g
            .get("violations")
            .and_then(|x| x.as_arr())
            .and_then(|a| a.first())
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let key = format!(
            "gate:{}:{}",
            gid,
            crate::team::stable_hash(&format!("{}|{}", js_str(g, "status"), detail))
        );
        if seen_gates.contains(&key) {
            continue;
        }
        seen_gates.insert(key);
        if auto_count >= MAX_AUTO_PER_TICK {
            continue;
        }
        let mut title = gid.clone();
        let nm = js_str(g, "name");
        if !nm.is_empty() {
            title = format!("{} {}", gid, nm);
        }
        let a = mk_args(&[
            ("trigger", "gate"),
            ("ref", &gid),
            ("title", &title),
            ("text", &detail),
            ("priority", "normal"),
        ]);
        if record_create(suggest::create(root, &a), &mut created, &mut skipped) {
            auto_count += 1;
        }
    }

    // 5) 任务/交付链状态变化（失败）
    let tasks = scan_tasks(root);
    for t in &tasks {
        let exit = js_num(t, "exit_code") as i64;
        let fails = js_num(t, "fail_count") as i64;
        if exit == 0 && fails <= 0 {
            continue;
        }
        let key = format!(
            "task:{}:{}",
            js_str(t, "state_path"),
            js_num(t, "finished_at") as i64
        );
        if seen_tasks.contains(&key) {
            continue;
        }
        seen_tasks.insert(key);
        if auto_count >= MAX_AUTO_PER_TICK {
            continue;
        }
        let run = js_str(t, "run");
        let title = if exit != 0 {
            format!("交付链运行失败（exit {}）", exit)
        } else {
            format!("交付链有 {} 项门禁未通过", fails)
        };
        let note = js_str(t, "note");
        let a = mk_args(&[
            ("trigger", "status"),
            ("ref", &run),
            ("title", &title),
            ("text", &note),
            ("priority", "high"),
        ]);
        if record_create(suggest::create(root, &a), &mut created, &mut skipped) {
            auto_count += 1;
        }
    }

    // 6) 入站群消息（events_index kind=im_message；私聊在入口与这里双重排除）
    let mut scanned_events = 0usize;
    if let Ok(c) = crate::team::repo::open() {
        let project = crate::team::repo::project_slug();
        if let Ok(list) = crate::team::repo::events(&c, &project, "im_message", "", 20) {
            let cfg_thread = crate::team::thread::Cfg::load(root);
            let mut msg_created = 0usize;
            let events = list
                .get("events")
                .and_then(|x| x.as_arr())
                .cloned()
                .unwrap_or_default();
            for ev in &events {
                let eid = js_str(ev, "event_id");
                if eid.is_empty() {
                    continue;
                }
                let key = format!("msg:{}", eid);
                if seen_events.contains(&key) {
                    continue;
                }
                seen_events.insert(key);
                scanned_events += 1;
                let path = js_str(ev, "path");
                if path.is_empty() {
                    continue;
                }
                let env = match read_json_file(&root.join(&path)) {
                    Some(v) => v,
                    None => continue,
                };
                let src = env.get("source").cloned().unwrap_or_else(Json::obj);
                let src_type = js_str(&src, "type");
                let private = js_bool(&env, "private")
                    || src_type.eq_ignore_ascii_case("p2p")
                    || src_type.eq_ignore_ascii_case("private")
                    || js_str(&env, "visibility").eq_ignore_ascii_case("private")
                    || js_str(&env, "chat_type").eq_ignore_ascii_case("p2p");
                let body = js_str(&env, "body");
                if private || body.trim().is_empty() {
                    continue;
                }
                let mut prio = js_str(&env, "priority");
                if prio.is_empty() {
                    prio = js_str(ev, "priority");
                }
                let relevant = prio == "p0"
                    || prio == "p1"
                    || mention_hit(&body)
                    || cfg_thread.keywords_hit(&body);
                if !relevant {
                    continue;
                }
                if msg_created >= 2 || auto_count >= MAX_AUTO_PER_TICK {
                    continue;
                }
                let first = body.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                let title = crate::team::truncate_chars(first, 24);
                let p = if prio == "p0" { "high" } else { "normal" };
                let a = mk_args(&[
                    ("trigger", "message"),
                    ("ref", &eid),
                    ("title", &title),
                    ("text", &body),
                    ("priority", p),
                ]);
                if record_create(suggest::create(root, &a), &mut created, &mut skipped) {
                    msg_created += 1;
                    auto_count += 1;
                }
            }
        }
    }

    // 落盘 seen 集合与 last_tick（保留 create 写入的 dedupe/daily）
    let ev_map = set_to_map(&seen_events, now);
    let ga_map = set_to_map(&seen_gates, now);
    let go_map = set_to_map(&seen_goals, now);
    let ta_map = set_to_map(&seen_tasks, now);
    let _ = state::update(root, |s| {
        s.set("last_tick", Json::Num(now));
        s.set("seen_events", ev_map);
        s.set("seen_gates", ga_map);
        s.set("seen_goals", go_map);
        s.set("seen_tasks", ta_map);
    });

    audit(
        root,
        "assistant.tick",
        &[
            ("created", Json::Num(created.len() as f64)),
            ("fired", Json::Num(fired.len() as f64)),
            (
                "mode",
                Json::Str(js_str(&mode_v, "effective")),
            ),
        ],
    );

    let mut mode_brief = Json::obj();
    mode_brief.set("effective", Json::Str(js_str(&mode_v, "effective")));
    mode_brief.set("downgraded", Json::Bool(js_bool(&mode_v, "downgraded")));
    mode_brief.set("reason", Json::Str(js_str(&mode_v, "reason")));

    let mut out = Json::obj();
    out.set("ran", Json::Bool(true));
    out.set("at", Json::Num(now));
    out.set("at_iso", Json::Str(crate::team::iso_local(now)));
    out.set("mode", mode_brief);
    out.set("reminders_fired", Json::Num(fired.len() as f64));
    out.set("fired", Json::Arr(fired));
    out.set("created", Json::Arr(created));
    out.set("skipped", Json::Arr(skipped));
    let mut scanned = Json::obj();
    scanned.set("events", Json::Num(scanned_events as f64));
    scanned.set("gates", Json::Num(gates.len() as f64));
    scanned.set("tasks", Json::Num(tasks.len() as f64));
    scanned.set("goals", Json::Num(goals.len() as f64));
    out.set("scanned", scanned);
    Ok(out)
}

/* ------------------------------ 提前想好路子 ------------------------------ */

/// 计算 top-1 下一步路线（不写状态）：优先最新未处理建议；否则目标/门禁/提醒；都没有就给空态路线。
pub fn route(root: &Path) -> Result<Json, ToolError> {
    let now = crate::team::now_ts();
    let list = suggest::suggestions_list(root, 30);
    let active = list.iter().find(|s| js_str(s, "status") == "new");
    let mut top = Json::obj();
    if let Some(s) = active {
        let trigger = js_str(s, "trigger");
        let trig_label = match trigger.as_str() {
            "schedule" => "定时到点",
            "gate" => "门禁变化",
            "message" => "群消息",
            "goal" => "目标到期",
            "status" => "任务状态变化",
            _ => "手动触发",
        };
        top.set("headline", Json::Str(js_str(s, "headline")));
        top.set("recommendation", Json::Str(js_str(s, "recommendation")));
        top.set(
            "why",
            Json::Str(format!(
                "来自{}（{}），先按这条路线走；要花时间/写文件仍等你批准",
                trig_label,
                js_str(s, "priority")
            )),
        );
        top.set("source", Json::Str("suggestion".into()));
        top.set("trigger", Json::Str(trigger));
        top.set("suggestion_id", Json::Str(js_str(s, "id")));
        top.set("doc_path", Json::Str(js_str(s, "doc_path")));
        top.set("options", s.get("options").cloned().unwrap_or_else(|| Json::Arr(vec![])));
        top.set("need_user", Json::Bool(js_bool(s, "need_user")));
    } else {
        let gates = scan_gates(root);
        let failed = gates
            .iter()
            .find(|g| !(g.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) || js_str(g, "status") == "pass"));
        let goals = state::list_goals(root);
        let due_goal = goals.iter().find(|g| {
            js_str(g, "status") == "active" && js_num(g, "due_at") > 0.0
        });
        let reminders = remind::list_reminders(root);
        let next_rem = reminders.iter().find(|r| js_str(r, "status") == "pending");
        if let Some(g) = failed {
            let gid = js_str(g, "id");
            let detail = g
                .get("violations")
                .and_then(|x| x.as_arr())
                .and_then(|a| a.first())
                .and_then(|x| x.as_str())
                .unwrap_or("");
            top.set(
                "headline",
                Json::Str(yuheng_daemon::opinion::headline_from(&format!("门禁 {} 未通过，建议先修", gid))),
            );
            top.set(
                "recommendation",
                Json::Str(if detail.is_empty() {
                    "打开门禁看板查看违规项，修完重跑验证。".to_string()
                } else {
                    format!("先修这条违规：{}", crate::team::truncate_chars(detail, 60))
                }),
            );
            top.set("why", Json::Str("检测到真实门禁报告里有未通过项".into()));
            top.set("source", Json::Str("gate".into()));
            top.set("trigger_ref", Json::Str(gid));
        } else if let Some(g) = due_goal {
            let title = js_str(g, "title");
            top.set(
                "headline",
                Json::Str(yuheng_daemon::opinion::headline_from(&format!("目标「{}」快到期，建议现在推进", crate::team::truncate_chars(&title, 20)))),
            );
            top.set("recommendation", Json::Str("优先处理这个目标，或把下一步拆成可执行任务。".into()));
            top.set("why", Json::Str("目标清单里最近到期的一项".into()));
            top.set("source", Json::Str("goal".into()));
            top.set("trigger_ref", Json::Str(js_str(g, "id")));
        } else if let Some(r) = next_rem {
            let title = js_str(r, "title");
            top.set(
                "headline",
                Json::Str(yuheng_daemon::opinion::headline_from(&format!("下一个提醒：{}", crate::team::truncate_chars(&title, 24)))),
            );
            top.set("recommendation", Json::Str("到点会提醒你；现在可以先做手头的事。".into()));
            top.set("why", Json::Str(format!("提醒时间 {}", js_str(r, "remind_iso"))));
            top.set("source", Json::Str("reminder".into()));
            top.set("trigger_ref", Json::Str(js_str(r, "id")));
        } else {
            top.set("headline", Json::Str("当前没有阻塞：说出你的工程目标，我提前把路想好".into()));
            top.set("recommendation", Json::Str("在对话里描述目标；需要多视角评审时再开启团队模式。".into()));
            top.set("why", Json::Str("暂无未处理建议、门禁失败或到期目标".into()));
            top.set("source", Json::Str("idle".into()));
        }
    }
    let mut alternatives: Vec<Json> = Vec::new();
    for s in list.iter().filter(|s| js_str(s, "status") == "new").skip(1).take(3) {
        let mut o = Json::obj();
        o.set("id", Json::Str(js_str(s, "id")));
        o.set("headline", Json::Str(js_str(s, "headline")));
        o.set("recommendation", Json::Str(js_str(s, "recommendation")));
        o.set("trigger", Json::Str(js_str(s, "trigger")));
        alternatives.push(o);
    }
    let mut out = Json::obj();
    out.set("schema", Json::Str("assistant.route@1".into()));
    out.set("top", top);
    out.set("alternatives", Json::Arr(alternatives));
    out.set("generated_at", Json::Num(now));
    out.set("generated_iso", Json::Str(crate::team::iso_local(now)));
    out.set("mode", Json::Str(mode::effective(root)));
    Ok(out)
}

/* ------------------------------ 工具入口 ------------------------------ */

pub fn state_tool(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let limit: usize = arg(args, "limit").parse().unwrap_or(50).clamp(1, 200);
    let st = state::load(root);
    let mode_v = mode::eval(root, false)?;
    let route_v = route(root)?;
    let suggestions = suggest::suggestions_list(root, limit);
    let reminders = remind::list_reminders(root);
    let goals = state::list_goals(root);
    let inbox = inbox_list(root, 30);
    let checklist = mode::checklist(root);
    let channel = crate::team::channel::real_status(root);

    let mut meta = Json::obj();
    meta.set("last_tick", Json::Num(js_num(&st, "last_tick")));
    meta.set("updated_at", Json::Num(js_num(&st, "updated_at")));
    meta.set("daily", st.get("daily").cloned().unwrap_or_else(Json::obj));
    meta.set(
        "dedupe_count",
        Json::Num(
            st.get("dedupe")
                .and_then(|x| x.as_obj())
                .map(|kv| kv.len() as f64)
                .unwrap_or(0.0),
        ),
    );
    let mut dirs = Json::obj();
    for (k, p) in [
        ("state", state::state_path(root)),
        ("goals", state::goals_path(root)),
        ("inbox", inbox_path(root)),
        ("suggestions", suggestions_dir(root)),
        ("reminders", reminders_dir(root)),
        ("notes", notes_dir(root)),
    ] {
        dirs.set(k, Json::Str(crate::team::rel(root, &p)));
    }
    meta.set("dirs", dirs);
    meta.set("config", cfg(root));

    let pending_reminders = reminders
        .iter()
        .filter(|r| js_str(r, "status") == "pending")
        .count();
    let active_suggestions = suggestions
        .iter()
        .filter(|s| js_str(s, "status") == "new")
        .count();

    let mut out = Json::obj();
    out.set("schema", Json::Str("assistant.state@1".into()));
    out.set("mode", mode_v);
    out.set("top_route", route_v.get("top").cloned().unwrap_or_else(Json::obj));
    out.set(
        "alternatives",
        route_v.get("alternatives").cloned().unwrap_or_else(|| Json::Arr(vec![])),
    );
    out.set("suggestions", Json::Arr(suggestions));
    out.set("reminders", Json::Arr(reminders));
    out.set("goals", Json::Arr(goals));
    out.set("inbox", Json::Arr(inbox));
    out.set("solo_checklist", Json::Arr(checklist));
    out.set("channel", channel);
    out.set("assistant", meta);
    let mut counts = Json::obj();
    counts.set("suggestions_active", Json::Num(active_suggestions as f64));
    counts.set("reminders_pending", Json::Num(pending_reminders as f64));
    out.set("counts", counts);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-assist-trig-{}-{}-{}",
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

    fn write_gate(root: &Path, dir: &str, id: &str, pass: bool, detail: &str) {
        let p = root.join(dir).join(format!("{}.json", id));
        if let Some(par) = p.parent() {
            fs::create_dir_all(par).unwrap();
        }
        let mut o = Json::obj();
        o.set("gate", Json::Str(id.into()));
        o.set("name", Json::Str("刚度检查".into()));
        o.set("pass", Json::Bool(pass));
        o.set("status", Json::Str(if pass { "pass" } else { "fail" }.into()));
        if !detail.is_empty() {
            let mut v = Json::obj();
            v.set("detail", Json::Str(detail.into()));
            o.set("violations", Json::Arr(vec![v]));
        }
        fs::write(p, o.to_pretty()).unwrap();
    }

    #[test]
    fn gate_scan_and_tick_creates_suggestion_once() {
        let root = tmp_root("gate");
        write_gate(&root, "deliverables/demo/gates", "G8", false, "挠度超限 1.8mm");
        let gates = scan_gates(&root);
        assert_eq!(gates.len(), 1);
        assert_eq!(js_str(&gates[0], "id"), "G8");
        let r1 = tick(&root).unwrap();
        let n_created = |v: &Json| v.get("created").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0);
        assert_eq!(n_created(&r1), 1, "tick={}", r1.to_compact());
        let created = r1.get("created").and_then(|x| x.as_arr()).unwrap();
        let id = js_str(&created[0], "id");
        let card = suggest::find_suggestion(&root, &id).unwrap();
        assert_eq!(js_str(&card, "trigger"), "gate");
        assert!(js_str(&card, "headline").contains("门禁 G8"));
        assert!(root.join(js_str(&card, "doc_path")).is_file());
        // 同状态再 tick → 不重复出卡
        let r2 = tick(&root).unwrap();
        assert_eq!(n_created(&r2), 0);
        // 违规变化（修复后仍失败但内容不同）→ 重新出卡
        write_gate(&root, "deliverables/demo/gates", "G8", false, "应力超限 20MPa");
        let r3 = tick(&root).unwrap();
        assert_eq!(n_created(&r3), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn goal_due_tick_and_route_top() {
        let root = tmp_root("goal");
        let due = crate::team::iso_local(crate::team::now_ts() + 3600.0);
        let mut a = HashMap::new();
        a.insert("title".into(), "完成支架交付包".into());
        a.insert("due".into(), due);
        state::goal_tool(&root, &a).unwrap();
        let r = tick(&root).unwrap();
        let n_created = |v: &Json| v.get("created").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0);
        assert_eq!(n_created(&r), 1, "tick={}", r.to_compact());
        let rt = route(&root).unwrap();
        let top = rt.get("top").unwrap();
        assert_eq!(js_str(top, "source"), "suggestion");
        assert!(js_str(top, "headline").contains("目标"));
        assert!(!js_str(top, "doc_path").is_empty());
        // 重 tick 不重复
        let r2 = tick(&root).unwrap();
        assert_eq!(n_created(&r2), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn route_idle_without_triggers() {
        let root = tmp_root("idle");
        let rt = route(&root).unwrap();
        assert_eq!(js_str(rt.get("top").unwrap(), "source"), "idle");
        assert!(!js_str(rt.get("top").unwrap(), "headline").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mention_detection() {
        assert!(mention_hit("你好 @_user_1 帮看看"));
        assert!(mention_hit("@玉衡 报价单呢"));
        assert!(!mention_hit("普通聊天没有提机器人"));
    }

    struct TmpDbEnv {
        root: PathBuf,
    }
    impl Drop for TmpDbEnv {
        fn drop(&mut self) {
            crate::db::set_test_db(None);
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn group_message_through_thread_pipeline_creates_suggestion_but_dm_does_not() {
        let root = std::env::temp_dir().join(format!(
            "yuheng-assist-msg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).unwrap();
        crate::db::set_test_db(Some(root.join("t.db")));
        let _env = TmpDbEnv { root: root.clone() };

        // 准备一个队员，便于开私聊房间
        {
            let c = crate::team::repo::open().unwrap();
            let p = crate::team::repo::project_slug();
            crate::team::repo::insert_agent(&c, &p, "agent_a", "寻真", "搜索", "owner", "", 0, "{}").unwrap();
            crate::team::repo::assign_slot(&c, &p, "agent_a", "search", "test").unwrap();
        }
        // 群聊消息（命中关键词「报价」）→ 经 thread 管线产生 im_message 信封
        let mut ga = HashMap::new();
        ga.insert("room".to_string(), "team".to_string());
        ga.insert("body".to_string(), "这批支架的报价什么时候能给？".to_string());
        let sent = crate::team::msg::send(&root, &ga).unwrap();
        assert!(sent.get("thread").is_some(), "群消息应进入 thread 管线: {}", sent.to_compact());
        // 私聊消息 → 不进 thread 管线，不产生信封
        let mut da = HashMap::new();
        da.insert("room".to_string(), "dm:owner__agent_a".to_string());
        da.insert("body".to_string(), "私聊：报价底线是多少".to_string());
        let dm = crate::team::msg::send(&root, &da).unwrap();
        assert!(dm.get("thread").is_none(), "私聊不应进 thread 管线: {}", dm.to_compact());
        // tick 只对群消息出建议
        let r = tick(&root).unwrap();
        let created = r.get("created").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
        assert_eq!(created.len(), 1, "tick={}", r.to_compact());
        let list = suggest::suggestions_list(&root, 10);
        assert_eq!(list.len(), 1);
        assert_eq!(js_str(&list[0], "trigger"), "message");
        assert!(js_str(&list[0], "headline").contains("群里提到"));
        // 再 tick 不重复
        let r2 = tick(&root).unwrap();
        assert_eq!(r2.get("created").and_then(|x| x.as_arr()).map(|a| a.len()), Some(0));
    }
}
