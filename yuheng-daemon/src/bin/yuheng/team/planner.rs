//! 主策划循环（PLAN_v1 §8）：认领信封 → 组装上下文 → 出计划 → 打分派活 → 收结果。
//!
//! 边界：planner 只读信封，不读原始 webhook / cron 参数；队员只读自己的任务信封。
//! 计划与任务落 `.yuheng/team/cycles/<cycle_id>/`，DB 只做索引。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::{self, Json};

use crate::db::Conn;
use crate::team::{self, identity, mailbox, msg, opinion, repo, roster};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

/// p2 信封超过 6 小时直接归档（PLAN_v1 §8 第 1 步）。
const P2_ARCHIVE_S: f64 = 6.0 * 3600.0;
/// running 的 cycle 超过 30 分钟视为僵死，允许新 cycle 接手。
const STALE_CYCLE_S: f64 = 30.0 * 60.0;
const MAX_TASKS: usize = 6;
const VERDICTS: [&str; 4] = ["answer", "delegate", "escalate", "drop"];
const OPINION_MODES: [&str; 3] = ["none", "quick", "meeting"];

fn s(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

fn cycle_dir(root: &Path, cycle_id: &str) -> PathBuf {
    team::team_dir(root)
        .join("cycles")
        .join(team::safe_seg(cycle_id))
}

fn write_json(path: &Path, v: &Json) -> Result<(), ToolError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| err("io", format!("建目录失败: {}", e)))?;
    }
    fs::write(path, v.to_pretty())
        .map_err(|e| err("io", format!("写入失败 {}: {}", path.display(), e)))
}

fn read_json(path: &Path) -> Option<Json> {
    let text = fs::read_to_string(path).ok()?;
    json::parse(text.trim_start_matches('\u{feff}')).ok()
}

pub fn pool_path(root: &Path) -> PathBuf {
    team::team_dir(root).join("pool.md")
}

/// 共享池：一行一条复盘，追加写，读时只取末尾。
pub fn append_pool(root: &Path, line: &str) {
    let p = pool_path(root);
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let text = format!(
        "- {} {}\n",
        team::iso_local(team::now_ts()),
        line.trim()
    );
    let _ = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()));
}

pub fn read_pool(root: &Path, max_chars: usize) -> String {
    let text = fs::read_to_string(pool_path(root)).unwrap_or_default();
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text;
    }
    chars[chars.len() - max_chars..].iter().collect()
}

/// 优先级排序值：p0 最先，p1 其次，其余归 p2。
pub fn priority_rank(p: &str) -> i32 {
    match p {
        "p0" => 0,
        "p1" => 1,
        _ => 2,
    }
}

fn item_env_id(item: &Json) -> String {
    s(item, "event_id")
}

fn item_age(item: &Json, now: f64) -> f64 {
    now - item.get("mtime").and_then(|x| x.as_f64()).unwrap_or(0.0)
}

/// 需要归档的 p2：超过 6 小时。
pub fn stale_p2(items: &[Json], now: f64) -> Vec<String> {
    items
        .iter()
        .filter(|it| s(it, "priority") == "p2" && item_age(it, now) > P2_ARCHIVE_S)
        .map(item_env_id)
        .collect()
}

/// 该认领哪一封：先 p0、再 p1、最后未过期的 p2；同档取最早（mtime 最小）。
pub fn next_claim(items: &[Json], now: f64) -> Option<String> {
    let mut cand: Vec<(&Json, i32, f64)> = items
        .iter()
        .filter(|it| !item_env_id(it).is_empty())
        .filter(|it| !(s(it, "priority") == "p2" && item_age(it, now) > P2_ARCHIVE_S))
        .map(|it| (it, priority_rank(&s(it, "priority")), item_age(it, now)))
        .collect();
    cand.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| item_env_id(a.0).cmp(&item_env_id(b.0)))
    });
    cand.first().map(|x| item_env_id(x.0))
}

/// 把过期的 p2 从 inbox 移到 done，状态记 dropped。
fn archive_stale(
    root: &Path,
    c: &Conn,
    project: &str,
    agent: &str,
    event_id: &str,
) -> Result<(), ToolError> {
    let file = format!("{}.json", team::safe_seg(event_id));
    let inbox = team::team_dir(root)
        .join("mail")
        .join(team::safe_seg(agent))
        .join("inbox")
        .join(&file);
    if !inbox.is_file() {
        return Ok(());
    }
    let mut env = read_json(&inbox).unwrap_or_else(Json::obj);
    env.set("status", Json::Str("dropped".into()));
    let mut trace = match env.get("trace").and_then(|x| x.as_arr()) {
        Some(a) => a.clone(),
        None => Vec::new(),
    };
    let mut t = Json::obj();
    t.set("at", Json::Str(team::iso_local(team::now_ts())));
    t.set("by", Json::Str("kernel".into()));
    t.set("act", Json::Str("archive_p2_stale".into()));
    trace.push(t);
    env.set("trace", Json::Arr(trace));

    let done = team::team_dir(root)
        .join("mail")
        .join(team::safe_seg(agent))
        .join("done");
    fs::create_dir_all(&done).map_err(|e| err("io", e.to_string()))?;
    write_json(&done.join(&file), &env)?;
    let _ = fs::remove_file(&inbox);
    let _ = repo::set_event_status(c, project, event_id, "dropped", "");
    Ok(())
}

/* ------------------------------ 计划生成 ------------------------------ */

fn make_task(goal: &str, need: Json, acceptance: &str) -> Json {
    let mut t = Json::obj();
    t.set("task_id", Json::Str(team::gen_id("task")));
    t.set(
        "goal",
        Json::Str(team::truncate_chars(goal.trim(), 200)),
    );
    t.set("need", need);
    t.set("acceptance", Json::Str(acceptance.to_string()));
    t.set("deps", Json::Arr(Vec::new()));
    t
}

fn need_obj(items: &[(&str, f64)]) -> Json {
    let mut o = Json::obj();
    for (k, v) in items {
        o.set(k, Json::Num(*v));
    }
    o
}

/// 没给显式计划时的确定性拆解规则（按信封 kind 走模板）。
pub fn plan_from_rules(env: &Json) -> Json {
    let kind = s(env, "kind");
    let title = s(env, "title");
    let mut plan = Json::obj();
    plan.set("v", Json::Num(1.0));

    let (verdict, need_opinion, mut tasks): (&str, &str, Vec<Json>) = match kind.as_str() {
        "goal" => {
            let a = make_task(
                &format!("拆解目标「{}」并给出可执行方案", title),
                need_obj(&[("search", 0.6), ("verify", 0.4)]),
                "≥3 步可执行方案，每步带来源或文件路径",
            );
            let aid = s(&a, "task_id");
            let mut b = make_task(
                &format!("核对方案中的关键数字与外部事实：{}", title),
                need_obj(&[("verify", 0.9), ("search", 0.2)]),
                "每个关键数字有出处；互相冲突要显式列出",
            );
            b.set("deps", Json::Arr(vec![Json::Str(aid)]));
            ("delegate", "quick", vec![a, b])
        }
        "im_message" => (
            "delegate",
            "none",
            vec![make_task(
                &format!("判断群消息「{}」与当前目标的相关性并给出处理建议", title),
                need_obj(&[("search", 0.8), ("verify", 0.3)]),
                "结论 + 是否升级为任务 + 依据（引用原话）",
            )],
        ),
        "schedule" => {
            if s(env, "priority") == "p1" {
                (
                    "delegate",
                    "none",
                    vec![make_task(
                        &format!("筛选并整理与目标相关的要点：{}", title),
                        need_obj(&[("doc", 0.8), ("verify", 0.3)]),
                        "只保留与目标相关的要点，每条一句，注明来源",
                    )],
                )
            } else {
                ("answer", "none", Vec::new())
            }
        }
        "gate_red" => (
            "delegate",
            "none",
            vec![make_task(
                &format!("定位门禁变红的原因并给出最小修复方案：{}", title),
                need_obj(&[("build", 0.7), ("verify", 0.6)]),
                "失败点 + 最小修复 + 复跑命令",
            )],
        ),
        "meeting_request" => ("delegate", "meeting", Vec::new()),
        "timeout" => ("escalate", "none", Vec::new()),
        "fs_change" => ("drop", "none", Vec::new()),
        _ => (
            "delegate",
            "none",
            vec![make_task(
                &format!("处理交办事项：{}", title),
                need_obj(&[("doc", 0.6), ("verify", 0.4)]),
                "给出结论与下一步建议",
            )],
        ),
    };
    if tasks.len() > MAX_TASKS {
        tasks.truncate(MAX_TASKS);
    }
    plan.set("verdict", Json::Str(verdict.into()));
    plan.set("need_opinion", Json::Str(need_opinion.into()));
    plan.set("tasks", Json::Arr(tasks));
    if kind == "meeting_request" {
        plan.set("question", Json::Str(title));
    }
    plan
}

/// 校验并补齐外部传入的计划，字段口径对齐 PLAN_v1 §8 第 3 步。
pub fn normalize_plan(v: &mut Json) -> Result<(), ToolError> {
    let verdict = s(v, "verdict");
    let verdict = if verdict.is_empty() {
        "delegate".to_string()
    } else if VERDICTS.contains(&verdict.as_str()) {
        verdict
    } else {
        return Err(err(
            "plan_invalid",
            format!("verdict 只能是 {}", VERDICTS.join(" / ")),
        ));
    };
    v.set("verdict", Json::Str(verdict));

    let mode = s(v, "need_opinion");
    let mode = if mode.is_empty() {
        "none".to_string()
    } else if OPINION_MODES.contains(&mode.as_str()) {
        mode
    } else {
        return Err(err(
            "plan_invalid",
            format!("need_opinion 只能是 {}", OPINION_MODES.join(" / ")),
        ));
    };
    v.set("need_opinion", Json::Str(mode));

    let mut tasks: Vec<Json> = match v.get("tasks").and_then(|x| x.as_arr()) {
        Some(a) => a.clone(),
        None => Vec::new(),
    };
    if tasks.len() > MAX_TASKS {
        tasks.truncate(MAX_TASKS);
    }
    let mut out = Vec::new();
    for mut t in tasks {
        if !matches!(t, Json::Obj(_)) {
            return Err(err("plan_invalid", "tasks 的每一项必须是对象"));
        }
        let goal = s(&t, "goal");
        if goal.trim().is_empty() {
            return Err(err("plan_invalid", "任务的 goal 不能为空"));
        }
        t.set("goal", Json::Str(team::truncate_chars(goal.trim(), 200)));
        if s(&t, "task_id").trim().is_empty() {
            t.set("task_id", Json::Str(team::gen_id("task")));
        }
        if !matches!(t.get("need"), Some(Json::Obj(_))) {
            t.set("need", Json::obj());
        }
        if t.get("acceptance").and_then(|x| x.as_str()).is_none() {
            t.set("acceptance", Json::Str("".into()));
        }
        if !matches!(t.get("deps"), Some(Json::Arr(_))) {
            t.set("deps", Json::Arr(Vec::new()));
        }
        out.push(t);
    }
    v.set("tasks", Json::Arr(out));
    Ok(())
}

/* ------------------------------ 派活打分 ------------------------------ */

pub fn score_need(need: &Json, caps: &Json) -> f64 {
    let mut total = 0.0;
    if let Some(kv) = need.as_obj() {
        for (k, w) in kv {
            let wv = w.as_f64().unwrap_or(0.0);
            let cv = caps.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
            total += wv * cv;
        }
    }
    total
}

fn best_slot(c: &Conn, need: &Json) -> Result<String, ToolError> {
    let empty = Json::obj();
    let slots = repo::slots(c)?;
    let mut best = ("doc".to_string(), 0.0f64, -1.0f64);
    if let Some(list) = slots.as_arr() {
        for sl in list {
            let key = s(sl, "slot_key");
            if key == "planner" {
                continue;
            }
            let score = score_need(need, sl.get("need").unwrap_or(&empty));
            let conc = sl.get("concurrency").and_then(|x| x.as_f64()).unwrap_or(1.0);
            if score > best.1 + 1e-9 || ((score - best.1).abs() < 1e-9 && conc > best.2) {
                best = (key, score, conc);
            }
        }
    }
    Ok(best.0)
}

/// 打分：能力匹配 − 并发占用惩罚 − 近 3 次失败惩罚。
fn pick_agent(c: &Conn, project: &str, need: &Json) -> Result<Option<Json>, ToolError> {
    let agents = repo::agents(c, project)?;
    let mut best: Option<(f64, i64, String, Json)> = None;
    for a in agents {
        if s(&a, "status") != "active" || s(&a, "slot") == "planner" {
            continue;
        }
        let id = s(&a, "agent_id");
        if id.is_empty() {
            continue;
        }
        let empty = Json::obj();
        let caps = a.get("capabilities").unwrap_or(&empty);
        let load = repo::open_tasks(c, &id)?;
        let fails = repo::failed_tasks(c, &id)?.min(3);
        let score = score_need(need, caps) - 0.15 * load as f64 - 0.20 * fails as f64;
        let better = match &best {
            None => true,
            Some((bs, bl, bid, _)) => {
                score > bs + 1e-9
                    || ((score - bs).abs() < 1e-9 && load < *bl)
                    || ((score - bs).abs() < 1e-9 && load == *bl && id < *bid)
            }
        };
        if better {
            best = Some((score, load, id, a));
        }
    }
    Ok(best.map(|x| x.3))
}

fn task_envelope(
    env: &Json,
    cycle_id: &str,
    event_id: &str,
    planner: &str,
    task: &Json,
    agent: &str,
) -> Json {
    let goal = s(task, "goal");
    let task_id = s(task, "task_id");
    let now = team::now_ts();
    let mut e = Json::obj();
    e.set("v", Json::Num(1.0));
    e.set("id", Json::Str(task_id.clone()));
    e.set("kind", Json::Str("task".into()));
    e.set(
        "title",
        Json::Str(team::truncate_chars(&format!("任务：{}", goal), 40)),
    );
    e.set("body", Json::Str(goal));
    let mut src = Json::obj();
    src.set("type", Json::Str("team".into()));
    src.set("ref", Json::Str(cycle_id.to_string()));
    src.set("actor", Json::Str(planner.to_string()));
    src.set("trust", Json::Str("internal".into()));
    e.set("source", src);
    e.set("received_at", Json::Str(team::iso_local(now)));
    let goal_id = env
        .get("scope")
        .and_then(|x| x.get("goal_id"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let mut scope = Json::obj();
    scope.set(
        "project",
        Json::Str(
            env.get("scope")
                .and_then(|x| x.get("project"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        ),
    );
    scope.set("goal_id", Json::Str(goal_id));
    e.set("scope", scope);
    e.set("priority", Json::Str("p1".into()));
    let mut r1 = Json::obj();
    r1.set("type", Json::Str("event".into()));
    r1.set("id", Json::Str(event_id.to_string()));
    let mut r2 = Json::obj();
    r2.set("type", Json::Str("cycle".into()));
    r2.set("id", Json::Str(cycle_id.to_string()));
    e.set("refs", Json::Arr(vec![r1, r2]));
    e.set(
        "dedupe_key",
        Json::Str(team::stable_hash(&format!("task|{}|{}", cycle_id, task_id))),
    );
    e.set("status", Json::Str("new".into()));
    e.set("delivered_to", Json::Str(agent.to_string()));
    let mut t = Json::obj();
    t.set("at", Json::Str(team::iso_local(now)));
    t.set("by", Json::Str(planner.to_string()));
    t.set("act", Json::Str("dispatch".into()));
    e.set("trace", Json::Arr(vec![t]));
    let mut tk = Json::obj();
    tk.set("task_id", Json::Str(task_id));
    tk.set("cycle_id", Json::Str(cycle_id.to_string()));
    tk.set("acceptance", Json::Str(s(task, "acceptance")));
    tk.set("need", task.get("need").cloned().unwrap_or_else(Json::obj));
    e.set("task", tk);
    e
}

fn dispatch(
    root: &Path,
    c: &Conn,
    project: &str,
    cycle_id: &str,
    env: &Json,
    planner: &str,
    tasks: &[Json],
) -> Result<(Vec<Json>, Vec<String>), ToolError> {
    let event_id = s(env, "id");
    let dir = cycle_dir(root, cycle_id).join("tasks");
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    for t in tasks {
        let task_id = s(t, "task_id");
        let need = t.get("need").cloned().unwrap_or_else(Json::obj);
        let slot = best_slot(c, &need)?;
        let agent = pick_agent(c, project, &need)?;
        let agent_id = agent.as_ref().map(|a| s(a, "agent_id")).unwrap_or_default();
        let state = if agent_id.is_empty() { "queued" } else { "assigned" };

        let mut rec = t.clone();
        rec.set("cycle_id", Json::Str(cycle_id.to_string()));
        rec.set("event_id", Json::Str(event_id.clone()));
        rec.set("slot_key", Json::Str(slot.clone()));
        rec.set("agent_id", Json::Str(agent_id.clone()));
        // PC-52：任务记录带岗位与绑定模型（模型解析失败不阻塞派活）
        if !agent_id.is_empty() {
            if let Ok(card) = identity::card(c, project, &agent_id) {
                let role = card
                    .get("role_title")
                    .cloned()
                    .unwrap_or_else(|| Json::Str(String::new()));
                let model = card.get("model").cloned().unwrap_or_else(Json::obj);
                rec.set("role_title", role.clone());
                rec.set(
                    "model",
                    model.get("model").cloned().unwrap_or_else(|| Json::Str(String::new())),
                );
                rec.set(
                    "model_status",
                    model.get("status").cloned().unwrap_or_else(|| Json::Str(String::new())),
                );
                let mut assignee = Json::obj();
                assignee.set("agent_id", Json::Str(agent_id.clone()));
                assignee.set("role_title", role);
                assignee.set("model", model);
                rec.set("assignee", assignee);
            }
        }
        rec.set("state", Json::Str(state.to_string()));
        rec.set("assigned_at", Json::Str(team::iso_local(team::now_ts())));
        write_json(&dir.join(format!("{}.json", team::safe_seg(&task_id))), &rec)?;
        repo::insert_task(
            c,
            &task_id,
            cycle_id,
            &agent_id,
            &slot,
            &s(&rec, "goal"),
            &s(&rec, "acceptance"),
            state,
        )?;

        if agent_id.is_empty() {
            warnings.push(format!("任务 {} 没有可派的队员，已排队", task_id));
        } else {
            let e = task_envelope(env, cycle_id, &event_id, planner, &rec, &agent_id);
            let p = mailbox::deliver(root, &agent_id, &e)?;
            rec.set("mailbox", Json::Str(team::rel(root, &p)));
        }
        out.push(rec);
    }
    Ok((out, warnings))
}

/* ------------------------------ 上下文 ------------------------------ */

fn build_context(root: &Path, c: &Conn, project: &str) -> Result<Json, ToolError> {
    let mut ctx = Json::obj();
    let goals = repo::events(c, project, "goal", "active", 10)?;
    ctx.set(
        "goals",
        goals.get("events").cloned().unwrap_or(Json::Arr(Vec::new())),
    );
    ctx.set("decisions", repo::recent_decisions(c, project, 20)?);
    let gates = repo::events(c, project, "gate_red", "", 20)?;
    let mut open_gates = Vec::new();
    if let Some(list) = gates.get("events").and_then(|x| x.as_arr()) {
        for e in list {
            let st = s(e, "status");
            if st != "done" && st != "dropped" {
                open_gates.push(e.clone());
            }
        }
    }
    ctx.set("gates", Json::Arr(open_gates));
    ctx.set("slots", repo::slots(c)?);
    ctx.set("pool", Json::Str(read_pool(root, 1200)));
    Ok(ctx)
}

fn announce(root: &Path, planner: &str, cycle_id: &str, env: &Json, plan: &Json, tasks: &[Json]) {
    let goals: Vec<String> = tasks.iter().map(|t| s(t, "goal")).collect();
    let body = if goals.is_empty() {
        format!(
            "已处理「{}」，结论：{}，无需派活。",
            s(env, "title"),
            s(plan, "verdict")
        )
    } else {
        format!(
            "已接手「{}」，拆成 {} 个任务：{}",
            s(env, "title"),
            goals.len(),
            goals.join("；")
        )
    };
    let mut refs = Vec::new();
    let mut r1 = Json::obj();
    r1.set("type", Json::Str("event".into()));
    r1.set("id", Json::Str(s(env, "id")));
    refs.push(r1);
    let mut r2 = Json::obj();
    r2.set("type", Json::Str("cycle".into()));
    r2.set("id", Json::Str(cycle_id.to_string()));
    refs.push(r2);
    let mut a = HashMap::new();
    a.insert("room".to_string(), "team".to_string());
    a.insert("body".to_string(), body);
    a.insert("agent".to_string(), planner.to_string());
    a.insert("cycle".to_string(), cycle_id.to_string());
    a.insert("refs".to_string(), Json::Arr(refs).to_compact());
    let _ = msg::send(root, &a);
}

fn member_targets(
    c: &Conn,
    project: &str,
) -> Result<Vec<(String, String, String)>, ToolError> {
    let mut out = Vec::new();
    for a in repo::agents(c, project)? {
        let slot = s(&a, "slot");
        if slot == "planner" || s(&a, "status") != "active" {
            continue;
        }
        let id = s(&a, "agent_id");
        if id.is_empty() {
            continue;
        }
        out.push((id, slot, s(&a, "role_title")));
    }
    out.truncate(6);
    Ok(out)
}

/// PC-52：主策划按身份卡（team.identity@1）+ 绑定路由生成计划 JSON。
/// 无模型/失败由调用方回退规则模板；返回 None 表示模型输出不是合法 JSON 对象。
fn planner_model_plan(
    root: &Path,
    c: &Conn,
    project: &str,
    planner_id: &str,
    env: &Json,
) -> Result<Option<Json>, ToolError> {
    let mut brief = Json::obj();
    for k in ["id", "kind", "title", "body", "priority", "source", "scope", "refs"] {
        if let Some(v) = env.get(k) {
            brief.set(k, v.clone());
        }
    }
    let ctx = build_context(root, c, project)?;
    let prompt = format!(
        "收到一封待处理信封，请按主策划岗位给出这一轮的计划。\n信封：\n{}\n\n当前上下文：\n{}\n",
        brief.to_compact(),
        ctx.to_compact()
    );
    let extra = "你是主策划：只输出一个 JSON 对象（不要解释、不要 markdown 代码块）：{\"verdict\":\"answer|delegate|escalate|drop\",\"need_opinion\":\"none|quick|meeting\",\"question\":\"需要征集的问题（可空）\",\"tasks\":[{\"goal\":\"...\",\"need\":{\"search\":0.0,\"verify\":0.0,\"build\":0.0,\"model\":0.0,\"doc\":0.0},\"acceptance\":\"可验证的验收标准\",\"deps\":[]}]}\n约束：tasks 最多 6 个；没有把握就 verdict=escalate；不要编造上下文里没有的数字。";
    let r = identity::run_agent(root, c, project, planner_id, &prompt, extra)?;
    match r.get("json") {
        Some(v @ Json::Obj(_)) => Ok(Some(v.clone())),
        _ => Ok(None),
    }
}

/* ------------------------------ 工具入口 ------------------------------ */

pub fn plan_cycle(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let planner_id = match args.get("agent").map(|x| x.trim()).filter(|x| !x.is_empty()) {
        Some(id) => id.to_string(),
        None => roster::ensure_planner(root)?,
    };
    let planner = repo::agent(&c, &project, &planner_id)?
        .ok_or_else(|| err("not_found", format!("没有这个 agent: {}", planner_id)))?;
    let planner_name = s(&planner, "name");

    // 1) 并发闸门：同一时刻只允许 max_parallel_cycles 个 running。
    let now = team::now_ts();
    let mut active = Vec::new();
    for r in repo::running_cycles(&c, &project)? {
        let cid = s(&r, "cycle_id");
        let opened = r.get("opened_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        if now - opened > STALE_CYCLE_S {
            let _ = repo::close_cycle(&c, &cid, "stale");
        } else {
            active.push(cid);
        }
    }
    let max_parallel = team::config_num(root, "max_parallel_cycles", 1.0) as usize;
    if !active.is_empty() && active.len() >= max_parallel {
        return Err(err(
            "busy",
            format!("已有 cycle 在跑：{}；等它结束或超时后再来", active.join(", ")),
        ));
    }

    // 2) 认领：先清过期 p2，再按优先级取最早一封。
    let mut la = HashMap::new();
    la.insert("agent".to_string(), planner_id.clone());
    la.insert("state".to_string(), "inbox".to_string());
    la.insert("limit".to_string(), "500".to_string());
    let listing = mailbox::mail_list(root, &la)?;
    let items: Vec<Json> = listing
        .get("items")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let stale = stale_p2(&items, now);
    for id in &stale {
        let _ = archive_stale(root, &c, &project, &planner_id, id);
    }
    let remaining: Vec<Json> = items
        .iter()
        .filter(|it| !stale.contains(&item_env_id(it)))
        .cloned()
        .collect();
    let picked = match next_claim(&remaining, now) {
        Some(id) => id,
        None => {
            let mut out = Json::obj();
            out.set("empty", Json::Bool(true));
            out.set("planner", Json::Str(planner_id));
            out.set("archived", Json::Num(stale.len() as f64));
            out.set(
                "hint",
                Json::Str("主策划信箱没有待处理信封；先 event.push 或等定时任务产出".into()),
            );
            return Ok(out);
        }
    };

    let mut ca = HashMap::new();
    ca.insert("agent".to_string(), planner_id.clone());
    ca.insert("event_id".to_string(), picked.clone());
    let claimed = mailbox::claim(root, &ca)?;
    let env = claimed
        .get("envelope")
        .cloned()
        .unwrap_or_else(Json::obj);
    let event_id = s(&env, "id");

    // 3) 出计划：显式 plan 优先；否则有可用模型时由主策划按身份卡出计划；无模型/失败回退规则模板。
    let mut plan_source = "rules";
    let mut warnings: Vec<String> = Vec::new();
    let mut plan = match args.get("plan").map(|x| x.trim()).filter(|x| !x.is_empty()) {
        Some(raw) => {
            let v = json::parse(raw)
                .map_err(|e| err("bad_json", format!("plan 不是合法 JSON: {}", e)))?;
            if !matches!(v, Json::Obj(_)) {
                return Err(err("plan_invalid", "plan 必须是 JSON 对象"));
            }
            plan_source = "explicit";
            v
        }
        None => {
            let rules_only = matches!(args.get("rules").map(|x| x.as_str()), Some("1") | Some("true"));
            if rules_only || !identity::any_model_available(&c) {
                plan_from_rules(&env)
            } else {
                match planner_model_plan(root, &c, &project, &planner_id, &env) {
                    Ok(Some(mut p)) => match normalize_plan(&mut p) {
                        Ok(()) => {
                            plan_source = "model";
                            p
                        }
                        Err(e) => {
                            warnings.push(format!(
                                "模型计划不合法（{}），已回退规则模板",
                                e.message
                            ));
                            plan_from_rules(&env)
                        }
                    },
                    Ok(None) => {
                        warnings.push("模型输出不是合法计划 JSON，已回退规则模板".into());
                        plan_from_rules(&env)
                    }
                    Err(e) => {
                        warnings.push(format!("模型规划失败（{}），已回退规则模板", e.message));
                        plan_from_rules(&env)
                    }
                }
            }
        }
    };
    normalize_plan(&mut plan)?;
    plan.set("source", Json::Str(plan_source.to_string()));

    let cycle_id = team::gen_id("cy");
    let goal_id = env
        .get("scope")
        .and_then(|x| x.get("goal_id"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let ctx = build_context(root, &c, &project)?;
    plan.set("cycle_id", Json::Str(cycle_id.clone()));
    plan.set("event_id", Json::Str(event_id.clone()));
    plan.set("planner", Json::Str(planner_id.clone()));
    plan.set("created_at", Json::Str(team::iso_local(team::now_ts())));
    plan.set("context", ctx);
    plan.set(
        "budget",
        Json::Num(team::config_num(root, "cycle_tokens", 60000.0)),
    );

    repo::insert_cycle(&c, &project, &cycle_id, &event_id, &goal_id)?;
    let tasks: Vec<Json> = plan
        .get("tasks")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let (dispatched, dispatch_warnings) =
        dispatch(root, &c, &project, &cycle_id, &env, &planner_name, &tasks)?;
    warnings.extend(dispatch_warnings);
    plan.set("tasks", Json::Arr(dispatched.clone()));
    plan.set(
        "warnings",
        Json::Arr(warnings.iter().map(|w| Json::Str(w.clone())).collect()),
    );
    write_json(&cycle_dir(root, &cycle_id).join("plan.json"), &plan)?;
    let _ = repo::set_event_status(&c, &project, &event_id, "planned", &cycle_id);

    // 4) 需要意见就走征集 / 会议。
    let mode = s(&plan, "need_opinion");
    let question = {
        let q = s(&plan, "question");
        if q.trim().is_empty() {
            s(&env, "title")
        } else {
            q
        }
    };
    let targets = member_targets(&c, &project)?;
    let mut op = Json::obj();
    op.set("mode", Json::Str(mode.clone()));
    if mode == "quick" {
        match opinion::open_poll(root, &cycle_id, &question, &targets) {
            Ok(v) => {
                op.set("started", Json::Bool(true));
                op.set("poll", v);
            }
            Err(e) => {
                op.set("started", Json::Bool(false));
                op.set("note", Json::Str(e.message));
            }
        }
    } else if mode == "meeting" {
        match opinion::open_meeting_auto(root, &cycle_id, &question, &targets) {
            Ok(v) => {
                op.set("started", Json::Bool(true));
                op.set("meeting", v);
            }
            Err(e) => {
                op.set("started", Json::Bool(false));
                op.set("note", Json::Str(e.message));
            }
        }
    } else {
        op.set("started", Json::Bool(false));
    }
    plan.set("opinion", op.clone());
    write_json(&cycle_dir(root, &cycle_id).join("plan.json"), &plan)?;

    // 5) 到群里说一声（失败不影响 cycle）。
    announce(root, &planner_id, &cycle_id, &env, &plan, &dispatched);

    // 6) PC-52：execute=1 时让被派活的队员按身份卡 + 绑定路由执行任务，结果走 plan.result 同一路径。
    let mut executed: Vec<Json> = Vec::new();
    let mut execute_errors: Vec<Json> = Vec::new();
    let do_execute = matches!(args.get("execute").map(|x| x.as_str()), Some("1") | Some("true"));
    if do_execute {
        for rec in &dispatched {
            let aid = s(rec, "agent_id");
            if aid.is_empty() {
                continue;
            }
            let task_id = s(rec, "task_id");
            let prompt = format!(
                "请以你的岗位身份完成这项任务。\n任务目标：{}\n验收标准：{}\n所属 cycle：{}\n",
                s(rec, "goal"),
                s(rec, "acceptance"),
                cycle_id
            );
            let extra = "完成任务后给出结论与依据；只输出一个 JSON 对象（不要解释、不要 markdown 代码块）：{\"headline\":\"一句话结论（≤40字）\",\"summary\":\"要点\",\"facts\":{\"键\":\"值\"},\"doc_path\":\"详细文档路径或产物路径\",\"need_user\":false}";
            match identity::run_agent(root, &c, &project, &aid, &prompt, extra) {
                Ok(r) => {
                    let model_info = r.get("model").cloned().unwrap_or_else(Json::obj);
                    let outcome_v = r.get("json").cloned().unwrap_or(Json::Null);
                    let has_json = matches!(outcome_v, Json::Obj(_));
                    let result_text = if has_json {
                        outcome_v.to_compact()
                    } else {
                        s(&r, "text")
                    };
                    let facts = if has_json {
                        outcome_v
                            .get("facts")
                            .filter(|f| matches!(f, Json::Obj(_)))
                            .map(|f| f.to_compact())
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let mut ra: HashMap<String, String> = HashMap::new();
                    ra.insert("task".to_string(), task_id.clone());
                    ra.insert("agent".to_string(), aid.clone());
                    ra.insert("result".to_string(), result_text);
                    if !facts.is_empty() {
                        ra.insert("facts".to_string(), facts);
                    }
                    ra.insert("model".to_string(), s(&model_info, "model"));
                    ra.insert("model_status".to_string(), s(&model_info, "status"));
                    ra.insert(
                        "model_route_id".to_string(),
                        format!(
                            "{}",
                            model_info
                                .get("route_id")
                                .and_then(|x| x.as_f64())
                                .unwrap_or(0.0) as i64
                        ),
                    );
                    match plan_result(root, &ra) {
                        Ok(v) => {
                            let mut e = Json::obj();
                            e.set("task_id", Json::Str(task_id));
                            e.set("agent_id", Json::Str(aid.clone()));
                            e.set(
                                "role_title",
                                r.get("role_title")
                                    .cloned()
                                    .unwrap_or_else(|| Json::Str(String::new())),
                            );
                            e.set("model", model_info);
                            e.set("task_state", v.get("state").cloned().unwrap_or(Json::Null));
                            e.set("cycle_state", v.get("cycle_state").cloned().unwrap_or(Json::Null));
                            executed.push(e);
                        }
                        Err(e) => {
                            let mut x = Json::obj();
                            x.set("task_id", Json::Str(task_id));
                            x.set("agent_id", Json::Str(aid));
                            x.set("error", Json::Str(e.message));
                            execute_errors.push(x);
                        }
                    }
                }
                Err(e) => {
                    let mut x = Json::obj();
                    x.set("task_id", Json::Str(task_id));
                    x.set("agent_id", Json::Str(aid));
                    x.set("error", Json::Str(e.message));
                    execute_errors.push(x);
                }
            }
        }
        // plan.result 可能已把 cycle 状态与 outcome 写回 plan.json，回读保持返回一致
        if let Some(p2) = read_json(&cycle_dir(root, &cycle_id).join("plan.json")) {
            plan = p2;
        }
    }

    crate::audit::log(
        root,
        "team.plan.cycle",
        &[
            ("cycle", Json::Str(cycle_id.clone())),
            ("event", Json::Str(event_id.clone())),
            ("verdict", Json::Str(s(&plan, "verdict"))),
            ("tasks", Json::Num(dispatched.len() as f64)),
            ("source", Json::Str(plan_source.to_string())),
            ("executed", Json::Num(executed.len() as f64)),
        ],
    );

    let mut out = Json::obj();
    out.set("empty", Json::Bool(false));
    out.set("cycle_id", Json::Str(cycle_id.clone()));
    out.set("event_id", Json::Str(event_id));
    out.set("verdict", Json::Str(s(&plan, "verdict")));
    out.set("plan_source", Json::Str(plan_source.to_string()));
    out.set("plan", plan);
    out.set(
        "plan_path",
        Json::Str(team::rel(root, &cycle_dir(root, &cycle_id).join("plan.json"))),
    );
    out.set("dispatched", Json::Num(dispatched.len() as f64));
    out.set(
        "warnings",
        Json::Arr(warnings.into_iter().map(Json::Str).collect()),
    );
    out.set("opinion", op);
    out.set("executed", Json::Arr(executed));
    out.set("execute_errors", Json::Arr(execute_errors));
    Ok(out)
}

fn push_trace(env: &mut Json, by: &str, act: &str) {
    let mut trace = match env.get("trace").and_then(|x| x.as_arr()) {
        Some(a) => a.clone(),
        None => Vec::new(),
    };
    let mut t = Json::obj();
    t.set("at", Json::Str(team::iso_local(team::now_ts())));
    t.set("by", Json::Str(by.to_string()));
    t.set("act", Json::Str(act.to_string()));
    trace.push(t);
    env.set("trace", Json::Arr(trace));
}

/// 任务回投：结果落 results/<task_id>.json，顺手把队员信箱里的任务信封归档。
fn archive_task_mail(root: &Path, agent: &str, task_id: &str) {
    if agent.is_empty() {
        return;
    }
    let file = format!("{}.json", team::safe_seg(task_id));
    let base = team::team_dir(root).join("mail").join(team::safe_seg(agent));
    for state in ["inbox", "processing"] {
        let src = base.join(state).join(&file);
        if !src.is_file() {
            continue;
        }
        let mut env = read_json(&src).unwrap_or_else(Json::obj);
        env.set("status", Json::Str("done".into()));
        push_trace(&mut env, "kernel", "result_archived");
        let done = base.join("done");
        if fs::create_dir_all(&done).is_ok() && write_json(&done.join(&file), &env).is_ok() {
            let _ = fs::remove_file(&src);
        }
    }
}

/// 冲突检测：同一 key 出现两个不同取值就算冲突（PLAN_v1 §8 第 6 步）。
pub fn find_conflicts(facts: &[(String, BTreeMap<String, String>)]) -> Vec<Json> {
    let mut by_key: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (task, map) in facts {
        for (k, v) in map {
            by_key
                .entry(k.clone())
                .or_default()
                .push((task.clone(), v.clone()));
        }
    }
    let mut out = Vec::new();
    for (k, vals) in by_key {
        let mut distinct: Vec<String> = vals.iter().map(|x| x.1.clone()).collect();
        distinct.sort();
        distinct.dedup();
        if distinct.len() < 2 {
            continue;
        }
        let mut o = Json::obj();
        o.set("key", Json::Str(k));
        o.set(
            "values",
            Json::Arr(
                vals.into_iter()
                    .map(|(task, val)| {
                        let mut x = Json::obj();
                        x.set("task", Json::Str(task));
                        x.set("value", Json::Str(val));
                        x
                    })
                    .collect(),
            ),
        );
        out.push(o);
    }
    out
}

/// 冲突 → 决定卡参数（PLAN_v1 §8 第 6 步）：同一 key 两个值，让你选一个。
/// 只取前两个不同的值，避免一张卡塞十几个选项。
fn conflict_args(c: &Json, cycle_id: &str) -> Option<std::collections::HashMap<String, String>> {
    let key = s(c, "key");
    let vals = c
        .get("values")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut uniq: Vec<(String, String)> = Vec::new();
    for it in &vals {
        let v = s(it, "value");
        if v.is_empty() || uniq.iter().any(|(_, x)| *x == v) {
            continue;
        }
        uniq.push((s(it, "task"), v));
    }
    if key.is_empty() || uniq.len() < 2 {
        return None;
    }
    let (ta, va) = uniq[0].clone();
    let (tb, vb) = uniq[1].clone();

    let mut a = std::collections::HashMap::new();
    a.insert(
        "question".to_string(),
        format!(
            "「{}」出现两个值：{} 报 {}，{} 报 {}，以哪个为准？",
            key, ta, va, tb, vb
        ),
    );
    a.insert("options".to_string(), format!("A:{};B:{}", va, vb));
    a.insert(
        "opinions".to_string(),
        Json::Arr(vec![
            {
                let mut o = Json::obj();
                o.set("agent_id", Json::Str(ta.clone()));
                o.set("role", Json::Str("队员".into()));
                o.set("stance", Json::Str("A".into()));
                o.set("text", Json::Str(format!("{} 给出 {}", ta, va)));
                o.set("confidence", Json::Num(0.5));
                o
            },
            {
                let mut o = Json::obj();
                o.set("agent_id", Json::Str(tb.clone()));
                o.set("role", Json::Str("队员".into()));
                o.set("stance", Json::Str("B".into()));
                o.set("text", Json::Str(format!("{} 给出 {}", tb, vb)));
                o.set("confidence", Json::Num(0.5));
                o
            },
        ])
        .to_compact(),
    );
    a.insert(
        "planner_opinion".to_string(),
        "两边数据对不上，我不自行抹平，请你定。".to_string(),
    );
    a.insert(
        "disagreement".to_string(),
        format!("{} 给 {}，{} 给 {}，两者不一致", ta, va, tb, vb),
    );
    a.insert("kind".to_string(), "choice".to_string());
    a.insert("default".to_string(), "A".to_string());
    a.insert("cycle".to_string(), cycle_id.to_string());
    Some(a)
}

fn read_facts(results_dir: &Path) -> Vec<(String, BTreeMap<String, String>)> {
    let mut out = Vec::new();
    let rd = match fs::read_dir(results_dir) {
        Ok(x) => x,
        Err(_) => return out,
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() || p.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let v = match read_json(&p) {
            Some(v) => v,
            None => continue,
        };
        let task = p
            .file_stem()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        let mut map = BTreeMap::new();
        if let Some(kv) = v.get("facts").and_then(|x| x.as_obj()) {
            for (k, val) in kv {
                map.insert(k.clone(), val.to_compact());
            }
        }
        out.push((task, map));
    }
    out
}

pub fn plan_result(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let task_id = args
        .get("task")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("usage", "缺少 task"))?;
    let c = repo::open()?;
    let project = repo::project_slug();
    let t = repo::task(&c, task_id)?
        .ok_or_else(|| err("not_found", format!("没有这个任务: {}", task_id)))?;
    let cycle_id = s(&t, "cycle_id");
    let owner = s(&t, "agent_id");
    let who = args.get("agent").map(|x| x.trim()).unwrap_or("");
    if !who.is_empty() && !owner.is_empty() && who != owner && !msg::is_planner(who) {
        return Err(err(
            "forbidden",
            format!("任务 {} 属于 {}，{} 不能代交", task_id, owner, who),
        ));
    }

    let ok = match args.get("ok").map(|x| x.trim().to_ascii_lowercase()) {
        Some(v) if ["0", "false", "no", "fail", "failed"].contains(&v.as_str()) => false,
        _ => true,
    };
    let state = if ok { "done" } else { "failed" };
    let now = team::now_ts();
    let results_dir = cycle_dir(root, &cycle_id).join("results");

    let mut rec = Json::obj();
    rec.set("v", Json::Num(1.0));
    rec.set("task_id", Json::Str(task_id.to_string()));
    rec.set("cycle_id", Json::Str(cycle_id.clone()));
    rec.set("agent_id", Json::Str(owner.clone()));
    // PC-52：结果带岗位与模型；调用方传入的实际模型优先（可能发生降级），否则按成员绑定解析。
    let mut role_title = String::new();
    if let Ok(Some(a)) = repo::agent(&c, &project, &owner) {
        role_title = s(&a, "role_title");
    }
    let mut model_name = args
        .get("model")
        .map(|x| x.trim().to_string())
        .unwrap_or_default();
    let mut model_status = args
        .get("model_status")
        .map(|x| x.trim().to_string())
        .unwrap_or_default();
    let mut model_route_id = args
        .get("model_route_id")
        .and_then(|x| x.trim().parse::<f64>().ok())
        .unwrap_or(0.0);
    if !owner.is_empty() && (model_name.is_empty() || model_status.is_empty()) {
        if let Ok(card) = identity::card(&c, &project, &owner) {
            if role_title.trim().is_empty() {
                role_title = s(&card, "role_title");
            }
            if let Some(m) = card.get("model") {
                if model_name.is_empty() {
                    model_name = s(m, "model");
                }
                if model_status.is_empty() {
                    model_status = s(m, "status");
                }
                if model_route_id <= 0.0 {
                    model_route_id = m.get("route_id").and_then(|x| x.as_f64()).unwrap_or(0.0);
                }
            }
        }
    }
    rec.set("role_title", Json::Str(role_title));
    rec.set("model", Json::Str(model_name));
    rec.set("model_status", Json::Str(model_status));
    rec.set("model_route_id", Json::Num(model_route_id));
    rec.set("ok", Json::Bool(ok));
    rec.set("at", Json::Str(team::iso_local(now)));
    let raw = args.get("result").map(|x| x.trim()).unwrap_or("");
    if !raw.is_empty() {
        let text = team::truncate_chars(raw, 8000);
        match json::parse(&text) {
            Ok(v) => {
                rec.set("result", v);
            }
            Err(_) => {
                rec.set("result", Json::Str(text));
            }
        }
    }
    let facts_raw = args.get("facts").map(|x| x.trim()).unwrap_or("");
    if !facts_raw.is_empty() {
        match json::parse(facts_raw) {
            Ok(v @ Json::Obj(_)) => {
                rec.set("facts", v);
            }
            _ => {
                return Err(err("bad_json", "facts 必须是 JSON 对象（key → 值）"));
            }
        }
    }
    write_json(
        &results_dir.join(format!("{}.json", team::safe_seg(task_id))),
        &rec,
    )?;
    repo::set_task_state(&c, task_id, state)?;
    archive_task_mail(root, &owner, task_id);

    let conflicts = find_conflicts(&read_facts(&results_dir));
    let listing = repo::cycle_tasks(&c, &cycle_id)?;
    let tasks: Vec<Json> = listing
        .get("tasks")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let total = tasks.len();
    let finished = tasks
        .iter()
        .filter(|x| matches!(s(x, "state").as_str(), "done" | "failed" | "dropped"))
        .count();
    let failed = tasks.iter().filter(|x| s(x, "state") == "failed").count();

    let mut cycle_state = "running";
    let mut conflict_cards: Vec<Json> = Vec::new();
    let plan_path = cycle_dir(root, &cycle_id).join("plan.json");
    let mut plan = read_json(&plan_path).unwrap_or_else(Json::obj);
    // 冲突卡只在第一次进入 conflict 时出，重复调 plan.result 不重复打扰。
    let was_conflict = plan
        .get("outcome")
        .and_then(|x| x.get("state"))
        .and_then(|x| x.as_str())
        == Some("conflict");
    if total > 0 && finished >= total {
        cycle_state = if failed > 0 {
            "failed"
        } else if conflicts.is_empty() {
            "closed"
        } else {
            "conflict"
        };
        repo::close_cycle(&c, &cycle_id, cycle_state)?;
        if cycle_state == "conflict" && !was_conflict {
            for cf in &conflicts {
                if let Some(a) = conflict_args(cf, &cycle_id) {
                    if let Ok(v) = crate::team::decision::create(root, &a) {
                        let id = v
                            .get("decision_id")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        if !id.is_empty() {
                            conflict_cards.push(Json::Str(id));
                        }
                    }
                }
            }
            if !conflict_cards.is_empty() {
                plan.set("conflict_decisions", Json::Arr(conflict_cards.clone()));
            }
        }
        let event_id = s(&plan, "event_id");
        if !event_id.is_empty() {
            let st = match cycle_state {
                "closed" => "done",
                "conflict" => "escalated",
                _ => "done",
            };
            let _ = repo::set_event_status(&c, &project, &event_id, st, "");
        }
        append_pool(
            root,
            &format!(
                "{}：完成 {}/{}，冲突 {}，状态 {}",
                cycle_id,
                finished - failed,
                total,
                conflicts.len(),
                cycle_state
            ),
        );
    }
    let mut outcome = Json::obj();
    outcome.set("state", Json::Str(cycle_state.to_string()));
    outcome.set("finished", Json::Num(finished as f64));
    outcome.set("total", Json::Num(total as f64));
    outcome.set("failed", Json::Num(failed as f64));
    outcome.set(
        "conflicts",
        Json::Arr(conflicts.clone()),
    );
    outcome.set("updated_at", Json::Str(team::iso_local(now)));
    plan.set("outcome", outcome.clone());
    let _ = write_json(&plan_path, &plan);

    crate::audit::log(
        root,
        "team.plan.result",
        &[
            ("task", Json::Str(task_id.to_string())),
            ("cycle", Json::Str(cycle_id.clone())),
            ("state", Json::Str(state.to_string())),
            ("conflicts", Json::Num(conflicts.len() as f64)),
        ],
    );

    let mut out = Json::obj();
    out.set("task_id", Json::Str(task_id.to_string()));
    out.set("cycle_id", Json::Str(cycle_id));
    out.set("state", Json::Str(state.to_string()));
    out.set("cycle_state", Json::Str(cycle_state.to_string()));
    out.set(
        "results_path",
        Json::Str(team::rel(
            root,
            &results_dir.join(format!("{}.json", team::safe_seg(task_id))),
        )),
    );
    out.set("conflicts", Json::Arr(conflicts));
    out.set("conflict_decisions", Json::Arr(conflict_cards));
    out.set("outcome", outcome);
    Ok(out)
}

pub fn plan_state(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let limit: usize = args
        .get("limit")
        .and_then(|x| x.parse().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let mut out = Json::obj();
    out.set("project", Json::Str(project.clone()));
    // PC-22：团队视图绑定真实任务与记录——每个 cycle 带上任务明细与结果摘要
    let mut cycles_v = repo::recent_cycles(&c, &project, limit)?;
    let mut enriched: Vec<Json> = Vec::new();
    if let Some(arr) = cycles_v.get("cycles").and_then(|x| x.as_arr()).cloned() {
        for mut cyc in arr {
            let cid = s(&cyc, "cycle_id");
            let mut list = repo::cycle_tasks(&c, &cid)?
                .get("tasks")
                .and_then(|x| x.as_arr())
                .cloned()
                .unwrap_or_default();
            let results_dir = cycle_dir(root, &cid).join("results");
            for t in list.iter_mut() {
                let tid = s(t, "task_id");
                if let Some(rv) = read_json(&results_dir.join(format!("{}.json", team::safe_seg(&tid)))) {
                    for key in ["result", "role_title", "model", "model_status", "ok", "at"] {
                        if let Some(v) = rv.get(key) {
                            t.set(key, v.clone());
                        }
                    }
                    let ok = match rv.get("ok") {
                        Some(Json::Bool(b)) => *b,
                        _ => true,
                    };
                    t.set("result_ok", Json::Bool(ok));
                }
            }
            cyc.set("task_list", Json::Arr(list));
            if let Some(plan) = read_json(&cycle_dir(root, &cid).join("plan.json")) {
                for key in ["verdict", "source", "outcome", "conflict_decisions"] {
                    if let Some(v) = plan.get(key) {
                        cyc.set(key, v.clone());
                    }
                }
            }
            enriched.push(cyc);
        }
    }
    cycles_v.set("cycles", Json::Arr(enriched));
    out.set("cycles", cycles_v);
    out.set(
        "running",
        Json::Arr(repo::running_cycles(&c, &project)?),
    );
    out.set("tasks", repo::task_state_counts(&c)?);
    out.set(
        "dirs",
        Json::Obj(vec![
            (
                "cycles".to_string(),
                Json::Str(team::rel(root, &team::team_dir(root).join("cycles"))),
            ),
            (
                "pool".to_string(),
                Json::Str(team::rel(root, &pool_path(root))),
            ),
        ]),
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, p: &str, age: f64, now: f64) -> Json {
        let mut o = Json::obj();
        o.set("event_id", Json::Str(id.into()));
        o.set("priority", Json::Str(p.into()));
        o.set("mtime", Json::Num(now - age));
        o
    }

    #[test]
    fn claim_prefers_p0_then_oldest() {
        let now = 1_000_000.0;
        let items = vec![
            item("p2_old", "p2", 60.0, now),
            item("p1_new", "p1", 5.0, now),
            item("p0_old", "p0", 100.0, now),
            item("p1_old", "p1", 50.0, now),
        ];
        assert_eq!(next_claim(&items, now).as_deref(), Some("p0_old"));
        let items2 = vec![item("p1_new", "p1", 5.0, now), item("p1_old", "p1", 50.0, now)];
        assert_eq!(next_claim(&items2, now).as_deref(), Some("p1_old"));
    }

    #[test]
    fn stale_p2_archived_only_over_six_hours() {
        let now = 1_000_000.0;
        let items = vec![
            item("fresh", "p2", 3600.0, now),
            item("stale", "p2", 7.0 * 3600.0, now),
            item("p0_old", "p0", 9.0 * 3600.0, now),
        ];
        let stale = stale_p2(&items, now);
        assert_eq!(stale, vec!["stale".to_string()]);
        // 过期 p2 不参与认领
        assert_eq!(next_claim(&items, now).as_deref(), Some("p0_old"));
    }

    #[test]
    fn rules_make_goal_two_tasks_with_dep() {
        let mut env = Json::obj();
        env.set("kind", Json::Str("goal".into()));
        env.set("title", Json::Str("拿省一".into()));
        let mut plan = plan_from_rules(&env);
        normalize_plan(&mut plan).unwrap();
        assert_eq!(plan.get("verdict").and_then(|x| x.as_str()), Some("delegate"));
        assert_eq!(
            plan.get("need_opinion").and_then(|x| x.as_str()),
            Some("quick")
        );
        let tasks = plan.get("tasks").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(tasks.len(), 2);
        let dep = tasks[1].get("deps").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(
            dep[0].as_str(),
            tasks[0].get("task_id").and_then(|x| x.as_str())
        );
    }

    #[test]
    fn rules_drop_fs_change_and_escalate_timeout() {
        let mut env = Json::obj();
        env.set("kind", Json::Str("fs_change".into()));
        env.set("title", Json::Str("改了 profile".into()));
        let mut plan = plan_from_rules(&env);
        normalize_plan(&mut plan).unwrap();
        assert_eq!(plan.get("verdict").and_then(|x| x.as_str()), Some("drop"));

        env.set("kind", Json::Str("timeout".into()));
        let mut plan = plan_from_rules(&env);
        normalize_plan(&mut plan).unwrap();
        assert_eq!(plan.get("verdict").and_then(|x| x.as_str()), Some("escalate"));
    }

    #[test]
    fn normalize_rejects_bad_verdict() {
        let mut p = Json::obj();
        p.set("verdict", Json::Str("maybe".into()));
        assert!(normalize_plan(&mut p).is_err());
    }

    #[test]
    fn scoring_prefers_capability_match() {
        let need = need_obj(&[("search", 0.8), ("verify", 0.2)]);
        let mut searcher = Json::obj();
        searcher.set("search", Json::Num(0.9));
        searcher.set("verify", Json::Num(0.3));
        let mut doc = Json::obj();
        doc.set("doc", Json::Num(0.9));
        assert!(score_need(&need, &searcher) > score_need(&need, &doc));
    }

    #[test]
    fn conflicts_detected_on_different_values() {
        let mut a = BTreeMap::new();
        a.insert("单价".to_string(), "\"120\"".to_string());
        let mut b = BTreeMap::new();
        b.insert("单价".to_string(), "\"150\"".to_string());
        let mut c = BTreeMap::new();
        c.insert("周期".to_string(), "\"2天\"".to_string());
        let conflicts = find_conflicts(&[
            ("t1".to_string(), a),
            ("t2".to_string(), b),
            ("t3".to_string(), c),
        ]);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            conflicts[0].get("key").and_then(|x| x.as_str()),
            Some("单价")
        );

        // 冲突要能直接变成一张二选一决定卡（v1 §8 第 6 步）
        let args = conflict_args(&conflicts[0], "cy_001").expect("冲突应能出卡");
        assert_eq!(args.get("kind").map(|x| x.as_str()), Some("choice"));
        assert_eq!(args.get("default").map(|x| x.as_str()), Some("A"));
        assert_eq!(args.get("cycle").map(|x| x.as_str()), Some("cy_001"));
        assert!(args.get("options").unwrap().contains("A:\"120\""));
        assert!(args.get("options").unwrap().contains("B:\"150\""));
        assert!(args.get("disagreement").unwrap().contains("不一致"));
        assert!(args.get("opinions").unwrap().contains("t1"));
        assert!(args.get("opinions").unwrap().contains("t2"));
    }

    #[test]
    fn conflict_with_single_value_is_not_a_choice() {
        let mut o = Json::obj();
        o.set("key", Json::Str("单价".into()));
        let mut v = Json::obj();
        v.set("task", Json::Str("t1".into()));
        v.set("value", Json::Str("120".into()));
        o.set("values", Json::Arr(vec![v.clone()]));
        assert!(conflict_args(&o, "cy_001").is_none());
        // 两个任务报同一个值也不算冲突
        let mut v2 = Json::obj();
        v2.set("task", Json::Str("t2".into()));
        v2.set("value", Json::Str("120".into()));
        o.set("values", Json::Arr(vec![v, v2]));
        assert!(conflict_args(&o, "cy_001").is_none());
    }
}
