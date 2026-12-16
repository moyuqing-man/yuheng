//! 意见征集（PLAN_v1 §9）：快速征集与公开会议。
//!
//! 快速征集：非匿名、彼此不可见、单人 ≤200 字；超时未回记 abstain。
//! 公开会议：有议程、轮次 ≤2、关闭时必须给出「决议 / 待决 / 待定」三类。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::{self, Json};

use crate::team::{self, identity, mailbox, repo};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

#[allow(dead_code)]
const STANCES: [&str; 3] = ["support", "oppose", "unsure"];
const MAX_QUICK_CHARS: usize = 200;
const MAX_TURN_CHARS: usize = 500;
const MAX_TARGETS: usize = 6;
const MEETING_DEDUPE_S: f64 = 24.0 * 3600.0;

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

fn opinions_path(root: &Path, cycle_id: &str) -> PathBuf {
    cycle_dir(root, cycle_id).join("opinions.json")
}

fn meeting_path(root: &Path, cycle_id: &str) -> PathBuf {
    cycle_dir(root, cycle_id).join("meeting.json")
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

/// 只读：给 HTTP `/team/opinions?cycle=` 用，直接回 opinions.json。
pub fn read_opinions(root: &Path, cycle: &str) -> Result<Json, ToolError> {
    let cycle = cycle.trim();
    if cycle.is_empty() {
        return Err(err("usage", "缺少 cycle"));
    }
    read_json(&opinions_path(root, cycle)).ok_or_else(|| {
        err(
            "not_found",
            format!("{} 还没有 opinions.json", cycle),
        )
    })
}

fn require_cycle(root: &Path, args: &HashMap<String, String>) -> Result<String, ToolError> {
    let cycle = args
        .get("cycle")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("usage", "缺少 cycle"))?;
    if !cycle_dir(root, cycle).is_dir() {
        return Err(err(
            "not_found",
            format!("没有这个 cycle: {}（先跑 plan.cycle）", cycle),
        ));
    }
    Ok(cycle.to_string())
}

/// 立场归一：不认识的一律 unsure，避免写坏统计口径。
pub fn normalize_stance(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "support" | "赞成" | "支持" => "support",
        "oppose" | "反对" => "oppose",
        _ => "unsure",
    }
}

fn clamp_conf(raw: Option<&String>) -> f64 {
    raw.and_then(|x| x.trim().parse::<f64>().ok())
        .filter(|x| x.is_finite())
        .map(|x| x.clamp(0.0, 1.0))
        .unwrap_or(0.5)
}

/// 把槽位 / agent_id 混合清单解析成征集对象；空清单 = 全部在职队员。
fn resolve_targets(
    c: &crate::db::Conn,
    project: &str,
    raw: &str,
) -> Result<Vec<(String, String, String)>, ToolError> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut push = |id: String, slot: String, role: String| {
        if id.is_empty() || slot == "planner" {
            return;
        }
        if out.iter().any(|x| x.0 == id) {
            return;
        }
        out.push((id, slot, role));
    };
    let tokens: Vec<String> = raw
        .split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect();
    if tokens.is_empty() {
        for a in repo::agents(c, project)? {
            if s(&a, "status") != "active" {
                continue;
            }
            push(s(&a, "agent_id"), s(&a, "slot"), s(&a, "role_title"));
        }
    } else {
        for token in tokens {
            if let Some(a) = repo::agent_by_slot(c, project, &token)? {
                push(s(&a, "agent_id"), token.clone(), s(&a, "role_title"));
                continue;
            }
            if let Some(a) = repo::agent(c, project, &token)? {
                push(s(&a, "agent_id"), s(&a, "slot"), s(&a, "role_title"));
                continue;
            }
            return Err(err("not_found", format!("找不到岗位或 agent: {}", token)));
        }
    }
    out.truncate(MAX_TARGETS);
    Ok(out)
}

fn target_json(list: &[(String, String, String)]) -> Json {
    Json::Arr(
        list.iter()
            .map(|(id, slot, role)| {
                let mut o = Json::obj();
                o.set("agent_id", Json::Str(id.clone()));
                o.set("slot_key", Json::Str(slot.clone()));
                o.set("role", Json::Str(role.clone()));
                o
            })
            .collect(),
    )
}

fn poll_envelope(
    cycle_id: &str,
    poll_id: &str,
    question: &str,
    deadline: f64,
    agent: &str,
) -> Json {
    let now = team::now_ts();
    let mut e = Json::obj();
    e.set("v", Json::Num(1.0));
    e.set("id", Json::Str(team::gen_id("poll")));
    e.set("kind", Json::Str("owner_note".into()));
    e.set(
        "title",
        Json::Str(team::truncate_chars(&format!("征集：{}", question), 40)),
    );
    e.set("body", Json::Str(team::truncate_chars(question, 2000)));
    let mut src = Json::obj();
    src.set("type", Json::Str("team".into()));
    src.set("ref", Json::Str(cycle_id.to_string()));
    src.set("actor", Json::Str("主策划".into()));
    src.set("trust", Json::Str("internal".into()));
    e.set("source", src);
    e.set("received_at", Json::Str(team::iso_local(now)));
    e.set("priority", Json::Str("p1".into()));
    let mut r = Json::obj();
    r.set("type", Json::Str("cycle".into()));
    r.set("id", Json::Str(cycle_id.to_string()));
    e.set("refs", Json::Arr(vec![r]));
    e.set(
        "dedupe_key",
        Json::Str(team::stable_hash(&format!("poll|{}|{}", poll_id, agent))),
    );
    e.set("status", Json::Str("new".into()));
    e.set("delivered_to", Json::Str(agent.to_string()));
    let mut p = Json::obj();
    p.set("poll_id", Json::Str(poll_id.to_string()));
    p.set("cycle_id", Json::Str(cycle_id.to_string()));
    p.set("mode", Json::Str("quick".into()));
    p.set("deadline", Json::Num(deadline));
    e.set("poll", p);
    e
}

/// 开一次快速征集：写 opinions.json（open）+ 给每个目标投一封征集信。
pub fn open_poll(
    root: &Path,
    cycle_id: &str,
    question: &str,
    targets: &[(String, String, String)],
) -> Result<Json, ToolError> {
    if targets.is_empty() {
        return Err(err("no_agent", "没有可征集的队员".to_string()));
    }
    let path = opinions_path(root, cycle_id);
    if let Some(old) = read_json(&path) {
        if s(&old, "status") == "open" {
            return Err(err(
                "poll_open",
                format!("{} 已有一轮未关闭的征集", cycle_id),
            ));
        }
    }
    let now = team::now_ts();
    let timeout = team::config_num(root, "quick_poll_timeout_s", 90.0).max(10.0);
    let deadline = now + timeout;
    let poll_id = team::gen_id("q");
    let mut v = Json::obj();
    v.set("v", Json::Num(1.0));
    v.set("poll_id", Json::Str(poll_id.clone()));
    v.set("cycle_id", Json::Str(cycle_id.to_string()));
    v.set("question", Json::Str(team::truncate_chars(question.trim(), 400)));
    v.set("mode", Json::Str("quick".into()));
    v.set("status", Json::Str("open".into()));
    v.set("opened_at", Json::Str(team::iso_local(now)));
    v.set("deadline", Json::Num(deadline));
    v.set("targets", target_json(targets));
    v.set("items", Json::Arr(Vec::new()));
    v.set("disagreement", Json::Str("".into()));
    write_json(&path, &v)?;

    for (id, _, _) in targets {
        let e = poll_envelope(cycle_id, &poll_id, question, deadline, id);
        let _ = mailbox::deliver(root, id, &e);
    }
    crate::audit::log(
        root,
        "team.opinion.open",
        &[
            ("cycle", Json::Str(cycle_id.to_string())),
            ("poll", Json::Str(poll_id.clone())),
            ("targets", Json::Num(targets.len() as f64)),
        ],
    );

    let mut out = Json::obj();
    out.set("poll_id", Json::Str(poll_id));
    out.set("cycle_id", Json::Str(cycle_id.to_string()));
    out.set("mode", Json::Str("quick".into()));
    out.set("targets", target_json(targets));
    out.set("deadline", Json::Num(deadline));
    out.set("path", Json::Str(team::rel(root, &path)));
    Ok(out)
}

/// PC-52：按成员身份卡 + 绑定路由自动征集意见，写入 opinions.json。
/// 单个成员失败只记入 `model_runs[].error`，不影响征集本身（仍可人工提交/超时 abstain）。
fn auto_collect_opinions(
    root: &Path,
    c: &crate::db::Conn,
    project: &str,
    cycle_id: &str,
    question: &str,
    targets: &[(String, String, String)],
) -> Vec<Json> {
    let path = opinions_path(root, cycle_id);
    let mut poll = match read_json(&path) {
        Some(v) => v,
        None => return Vec::new(),
    };
    let mut items: Vec<Json> = poll
        .get("items")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut runs: Vec<Json> = Vec::new();
    for (id, slot, role) in targets {
        let prompt = format!(
            "当前有一轮快速征集，请以你的岗位身份给出意见（不要执行其他操作）。\n议题：{}\n请只输出一个 JSON 对象：{{\"stance\":\"support|oppose|unsure\",\"text\":\"不超过 200 字的理由\",\"confidence\":0.0到1.0}}",
            question
        );
        let extra = "快速征集规则：立场只能是 support / oppose / unsure；理由不超过 200 字；彼此不可见，不要假设别人怎么说。";
        match identity::run_agent(root, c, project, id, &prompt, extra) {
            Ok(r) => {
                let model_info = r.get("model").cloned().unwrap_or_else(Json::obj);
                let parsed = identity::parse_opinion_json(&r, MAX_QUICK_CHARS);
                let (stance, text, conf) = match parsed {
                    Some((st, tx, cf)) => (st, tx, cf),
                    None => (
                        normalize_stance("").to_string(),
                        team::truncate_chars(&s(&r, "text"), MAX_QUICK_CHARS),
                        0.5,
                    ),
                };
                let mut item = Json::obj();
                item.set("agent_id", Json::Str(id.clone()));
                item.set("role", Json::Str(role.clone()));
                item.set("role_title", Json::Str(role.clone()));
                item.set("slot_key", Json::Str(slot.clone()));
                item.set("stance", Json::Str(stance));
                item.set("text", Json::Str(text));
                item.set("confidence", Json::Num(conf));
                item.set("abstain", Json::Bool(false));
                item.set("at", Json::Str(team::iso_local(team::now_ts())));
                item.set("source", Json::Str("model".into()));
                item.set(
                    "model",
                    model_info
                        .get("model")
                        .cloned()
                        .unwrap_or_else(|| Json::Str(String::new())),
                );
                item.set(
                    "model_status",
                    model_info
                        .get("status")
                        .cloned()
                        .unwrap_or_else(|| Json::Str(String::new())),
                );
                item.set(
                    "model_route_id",
                    model_info.get("route_id").cloned().unwrap_or(Json::Num(0.0)),
                );
                if let Some(slot_it) = items.iter_mut().find(|it| s(it, "agent_id") == *id) {
                    *slot_it = item.clone();
                } else {
                    items.push(item.clone());
                }
                let mut run = Json::obj();
                run.set("agent_id", Json::Str(id.clone()));
                run.set("role_title", Json::Str(role.clone()));
                run.set("ok", Json::Bool(true));
                run.set("model", model_info);
                run.set("item", item);
                runs.push(run);
            }
            Err(e) => {
                let mut run = Json::obj();
                run.set("agent_id", Json::Str(id.clone()));
                run.set("role_title", Json::Str(role.clone()));
                run.set("ok", Json::Bool(false));
                run.set("error", Json::Str(e.message));
                runs.push(run);
            }
        }
    }
    poll.set("items", Json::Arr(items));
    let _ = write_json(&path, &poll);
    crate::audit::log(
        root,
        "team.opinion.model",
        &[
            ("cycle", Json::Str(cycle_id.to_string())),
            ("runs", Json::Num(runs.len() as f64)),
            (
                "ok",
                Json::Num(
                    runs.iter()
                        .filter(|r| r.get("ok").and_then(|x| x.as_bool()) == Some(true))
                        .count() as f64,
                ),
            ),
        ],
    );
    runs
}

pub fn collect(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cycle = require_cycle(root, args)?;
    let question = args
        .get("question")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("usage", "缺少 question"))?;
    let mode = args.get("mode").map(|x| x.trim()).unwrap_or("quick");
    if mode != "quick" {
        return Err(err(
            "usage",
            "opinion.collect 只开快速征集；公开会议用 meeting.open",
        ));
    }
    let c = repo::open()?;
    let project = repo::project_slug();
    let raw = args.get("slots").map(|x| x.as_str()).unwrap_or("");
    let targets = resolve_targets(&c, &project, raw)?;
    let mut out = open_poll(root, &cycle, question, &targets)?;
    // PC-52：默认按成员身份自动征集（manual=1 跳过，只投征集信等人工回复）
    let manual = matches!(args.get("manual").map(|x| x.as_str()), Some("1") | Some("true"));
    if !manual {
        let runs = auto_collect_opinions(root, &c, &project, &cycle, question, &targets);
        out.set("model_runs", Json::Arr(runs));
    }
    Ok(out)
}

pub fn submit(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cycle = require_cycle(root, args)?;
    let agent = args
        .get("agent")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("usage", "缺少 agent"))?;
    let path = opinions_path(root, &cycle);
    let mut poll = read_json(&path)
        .ok_or_else(|| err("not_found", format!("{} 还没有开启征集", cycle)))?;
    if s(&poll, "status") != "open" {
        return Err(err("poll_closed", "这轮征集已关闭，不能再提交"));
    }
    let in_targets = poll
        .get("targets")
        .and_then(|x| x.as_arr())
        .map(|list| list.iter().any(|t| s(t, "agent_id") == agent))
        .unwrap_or(false);
    if !in_targets {
        return Err(err(
            "forbidden",
            format!("{} 不在本轮征集名单里", agent),
        ));
    }
    let stance = normalize_stance(args.get("stance").map(|x| x.as_str()).unwrap_or(""));
    let text = team::truncate_chars(
        args.get("text").map(|x| x.trim()).unwrap_or(""),
        MAX_QUICK_CHARS,
    );
    if text.is_empty() && stance == "unsure" {
        return Err(err("usage", "至少要给一句理由，或明确立场"));
    }
    let conf = clamp_conf(args.get("confidence"));
    let (role, slot_key) = poll
        .get("targets")
        .and_then(|x| x.as_arr())
        .and_then(|list| list.iter().find(|t| s(t, "agent_id") == agent))
        .map(|t| (s(t, "role"), s(t, "slot_key")))
        .unwrap_or_default();

    let mut item = Json::obj();
    item.set("agent_id", Json::Str(agent.to_string()));
    item.set("role", Json::Str(role.clone()));
    item.set("role_title", Json::Str(role));
    item.set("slot_key", Json::Str(slot_key));
    item.set("stance", Json::Str(stance.to_string()));
    item.set("text", Json::Str(text.clone()));
    item.set("confidence", Json::Num(conf));
    item.set("abstain", Json::Bool(false));
    item.set("at", Json::Str(team::iso_local(team::now_ts())));
    // PC-52：人工提交也附带该成员解析后的模型（如实标注，便于意见卡展示）
    if let Ok(c) = repo::open() {
        let project = repo::project_slug();
        let model_info = identity::model_of(&c, &project, agent);
        item.set(
            "model",
            model_info
                .get("model")
                .cloned()
                .unwrap_or_else(|| Json::Str(String::new())),
        );
        item.set(
            "model_status",
            model_info
                .get("status")
                .cloned()
                .unwrap_or_else(|| Json::Str(String::new())),
        );
        item.set(
            "model_route_id",
            model_info.get("route_id").cloned().unwrap_or(Json::Num(0.0)),
        );
    }
    item.set("source", Json::Str("manual".into()));

    let mut items: Vec<Json> = poll
        .get("items")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    if let Some(slot) = items.iter_mut().find(|it| s(it, "agent_id") == agent) {
        *slot = item.clone();
    } else {
        items.push(item.clone());
    }
    poll.set("items", Json::Arr(items.clone()));
    write_json(&path, &poll)?;

    let mut out = Json::obj();
    out.set("cycle_id", Json::Str(cycle));
    out.set("item", item);
    out.set("count", Json::Num(items.len() as f64));
    Ok(out)
}

/// 超时未回的补 abstain，并把分歧写成一句话（空时必须写「无人反对」）。
pub fn finalize_items(targets: &[Json], items: &[Json]) -> Vec<Json> {
    let mut out = items.to_vec();
    for t in targets {
        let id = s(t, "agent_id");
        if out.iter().any(|it| s(it, "agent_id") == id) {
            continue;
        }
        let mut it = Json::obj();
        it.set("agent_id", Json::Str(id));
        it.set("role", Json::Str(s(t, "role")));
        it.set("stance", Json::Str("unsure".into()));
        it.set("text", Json::Str("".into()));
        it.set("confidence", Json::Num(0.0));
        it.set("abstain", Json::Bool(true));
        out.push(it);
    }
    out
}

pub fn disagreement_of(items: &[Json]) -> String {
    let opposes: Vec<String> = items
        .iter()
        .filter(|x| s(x, "stance") == "oppose" && !x.get("abstain").and_then(|b| b.as_bool()).unwrap_or(false))
        .map(|x| {
            let role = s(x, "role");
            let text = s(x, "text");
            if text.is_empty() {
                role
            } else {
                format!("{}：{}", role, text)
            }
        })
        .collect();
    if opposes.is_empty() {
        "无人反对".to_string()
    } else {
        format!("{} 人反对 —— {}", opposes.len(), opposes.join("；"))
    }
}

fn insert_opinion_rows(c: &crate::db::Conn, poll: &Json) {
    let cycle = s(poll, "cycle_id");
    let qid = s(poll, "poll_id");
    for it in poll
        .get("items")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default()
    {
        let _ = repo::insert_opinion(
            c,
            &cycle,
            &qid,
            &s(&it, "agent_id"),
            &s(&it, "slot_key"),
            &s(&it, "stance"),
            &s(&it, "text"),
            it.get("confidence").and_then(|x| x.as_f64()).unwrap_or(0.0),
        );
    }
}

pub fn close(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cycle = require_cycle(root, args)?;
    let path = opinions_path(root, &cycle);
    let mut poll = read_json(&path)
        .ok_or_else(|| err("not_found", format!("{} 还没有开启征集", cycle)))?;
    if s(&poll, "status") == "closed" {
        let mut out = Json::obj();
        out.set("already", Json::Bool(true));
        out.set("opinions", poll);
        return Ok(out);
    }
    let targets = poll
        .get("targets")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let items = poll
        .get("items")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let items = finalize_items(&targets, &items);
    let disagreement = disagreement_of(&items);
    poll.set("items", Json::Arr(items));
    poll.set("disagreement", Json::Str(disagreement.clone()));
    poll.set("status", Json::Str("closed".into()));
    poll.set("collected_at", Json::Str(team::iso_local(team::now_ts())));
    write_json(&path, &poll)?;

    if let Ok(c) = repo::open() {
        insert_opinion_rows(&c, &poll);
    }
    crate::audit::log(
        root,
        "team.opinion.close",
        &[
            ("cycle", Json::Str(cycle.clone())),
            ("poll", Json::Str(s(&poll, "poll_id"))),
            ("count", Json::Num(poll.get("items").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0) as f64)),
        ],
    );

    let mut out = Json::obj();
    out.set("already", Json::Bool(false));
    out.set("opinions", poll);
    out.set("path", Json::Str(team::rel(root, &path)));
    Ok(out)
}

/* ------------------------------ 公开会议 ------------------------------ */

fn meeting_marker(root: &Path, topic: &str) -> PathBuf {
    team::team_dir(root)
        .join("meetings")
        .join(format!("{}.json", team::stable_hash(topic.trim())))
}

fn ensure_no_duplicate_meeting(root: &Path, topic: &str) -> Result<(), ToolError> {
    let p = meeting_marker(root, topic);
    if let Some(old) = read_json(&p) {
        let at = old.get("at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        if team::now_ts() - at < MEETING_DEDUPE_S {
            return Err(err(
                "duplicate_meeting",
                format!("同一议题 24 小时内不重复开会：{}", topic.trim()),
            ));
        }
    }
    Ok(())
}

fn write_meeting_marker(root: &Path, topic: &str, cycle: &str) -> Result<(), ToolError> {
    let mut v = Json::obj();
    v.set("topic", Json::Str(topic.trim().to_string()));
    v.set("cycle_id", Json::Str(cycle.to_string()));
    v.set("at", Json::Num(team::now_ts()));
    write_json(&meeting_marker(root, topic), &v)
}

fn make_meeting(
    root: &Path,
    cycle_id: &str,
    topic: &str,
    agenda: &str,
    participants: &[(String, String, String)],
) -> Result<Json, ToolError> {
    let rounds = team::config_num(root, "meeting_rounds", 2.0).clamp(1.0, 2.0) as u32;
    let now = team::now_ts();
    let mut v = Json::obj();
    v.set("v", Json::Num(1.0));
    v.set("meeting_id", Json::Str(team::gen_id("mtg")));
    v.set("cycle_id", Json::Str(cycle_id.to_string()));
    v.set("topic", Json::Str(team::truncate_chars(topic.trim(), 120)));
    v.set("agenda", Json::Str(team::truncate_chars(agenda.trim(), 600)));
    v.set("rounds", Json::Num(rounds as f64));
    v.set("status", Json::Str("open".into()));
    v.set("opened_at", Json::Str(team::iso_local(now)));
    v.set("participants", target_json(participants));
    v.set("turns", Json::Arr(Vec::new()));
    v.set("resolved", Json::Arr(Vec::new()));
    v.set("pending", Json::Arr(Vec::new()));
    v.set("undecided", Json::Arr(Vec::new()));
    write_json(&meeting_path(root, cycle_id), &v)?;
    write_meeting_marker(root, topic, cycle_id)?;
    crate::audit::log(
        root,
        "team.meeting.open",
        &[
            ("cycle", Json::Str(cycle_id.to_string())),
            ("topic", Json::Str(topic.trim().to_string())),
            ("rounds", Json::Num(rounds as f64)),
        ],
    );
    Ok(v)
}

/// PC-52：会议发言——以成员身份卡 + 绑定模型调用一次，追加一轮发言到 meeting.json。
pub fn meeting_speak(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cycle = require_cycle(root, args)?;
    let agent = args
        .get("agent")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("usage", "缺少 agent"))?;
    let path = meeting_path(root, &cycle);
    let mut m = read_json(&path).ok_or_else(|| err("not_found", format!("{} 没有会议", cycle)))?;
    if s(&m, "status") == "closed" {
        return Err(err("meeting_closed", "这场会议已经关闭"));
    }
    let participants = m
        .get("participants")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let target = participants
        .iter()
        .find(|p| s(p, "agent_id") == agent)
        .cloned()
        .ok_or_else(|| err("forbidden", format!("{} 不在本次会议名单里", agent)))?;
    let rounds = m.get("rounds").and_then(|x| x.as_f64()).unwrap_or(2.0) as u32;
    let rounds = rounds.max(1);
    let round = args
        .get("round")
        .and_then(|x| x.parse::<u32>().ok())
        .unwrap_or(1)
        .clamp(1, rounds);
    let c = repo::open()?;
    let project = repo::project_slug();
    let topic = s(&m, "topic");
    let agenda = s(&m, "agenda");
    let prev_turns = m
        .get("turns")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut history = String::new();
    for t in prev_turns.iter().rev().take(8).rev() {
        history.push_str(&format!(
            "- 第{}轮 {}：{}\n",
            t.get("round").and_then(|x| x.as_f64()).unwrap_or(1.0) as i64,
            s(t, "role"),
            team::truncate_chars(&s(t, "text"), 160)
        ));
    }
    let prompt = format!(
        "公开会议发言（第 {} 轮，共 {} 轮）。\n议题：{}\n议程：{}\n已有发言：\n{}\n请以你的岗位身份发言，可补充、反驳或指出风险。",
        round,
        rounds,
        topic,
        agenda,
        if history.trim().is_empty() {
            "（暂无）".to_string()
        } else {
            history
        }
    );
    let extra = "会议发言规则：只输出一个 JSON 对象（不要解释、不要代码块）：{\"stance\":\"support|oppose|unsure\",\"text\":\"不超过 500 字的发言\",\"confidence\":0.0到1.0}";
    let r = identity::run_agent(root, &c, &project, agent, &prompt, extra)?;
    let model_info = r.get("model").cloned().unwrap_or_else(Json::obj);
    let parsed = identity::parse_opinion_json(&r, MAX_TURN_CHARS);
    let (stance, text, conf) = match parsed {
        Some((st, tx, cf)) => (st, tx, cf),
        None => (
            normalize_stance("").to_string(),
            team::truncate_chars(&s(&r, "text"), MAX_TURN_CHARS),
            0.5,
        ),
    };
    let role = s(&target, "role");
    let mut turn = Json::obj();
    turn.set("agent_id", Json::Str(agent.to_string()));
    turn.set("role", Json::Str(role.clone()));
    turn.set("role_title", Json::Str(role));
    turn.set("round", Json::Num(round as f64));
    turn.set("text", Json::Str(text));
    turn.set("stance", Json::Str(stance));
    turn.set("confidence", Json::Num(conf));
    turn.set(
        "model",
        model_info
            .get("model")
            .cloned()
            .unwrap_or_else(|| Json::Str(String::new())),
    );
    turn.set(
        "model_status",
        model_info
            .get("status")
            .cloned()
            .unwrap_or_else(|| Json::Str(String::new())),
    );
    turn.set(
        "model_route_id",
        model_info.get("route_id").cloned().unwrap_or(Json::Num(0.0)),
    );
    turn.set("at", Json::Str(team::iso_local(team::now_ts())));

    let mut turns = prev_turns;
    turns.push(turn.clone());
    m.set("turns", Json::Arr(turns));
    write_json(&path, &m)?;
    crate::audit::log(
        root,
        "team.meeting.speak",
        &[
            ("cycle", Json::Str(cycle.clone())),
            ("agent", Json::Str(agent.to_string())),
            ("round", Json::Num(round as f64)),
            (
                "model",
                model_info
                    .get("model")
                    .cloned()
                    .unwrap_or_else(|| Json::Str(String::new())),
            ),
        ],
    );
    let mut out = Json::obj();
    out.set("cycle_id", Json::Str(cycle));
    out.set("turn", turn);
    out.set("meeting", m);
    out.set("model", model_info);
    out.set("usage", r.get("usage").cloned().unwrap_or(Json::Null));
    Ok(out)
}

/// 逐位调用 `meeting_speak` 生成第一轮发言，返回每条结果（失败不抛出）。
fn run_auto_speeches(
    root: &Path,
    cycle_id: &str,
    targets: &[(String, String, String)],
    round: u32,
) -> Vec<Json> {
    let mut runs: Vec<Json> = Vec::new();
    for (id, _, role) in targets {
        let mut a = HashMap::new();
        a.insert("cycle".to_string(), cycle_id.to_string());
        a.insert("agent".to_string(), id.clone());
        a.insert("round".to_string(), round.to_string());
        match meeting_speak(root, &a) {
            Ok(v) => {
                let mut run = Json::obj();
                run.set("agent_id", Json::Str(id.clone()));
                run.set("role_title", Json::Str(role.clone()));
                run.set("ok", Json::Bool(true));
                run.set("model", v.get("model").cloned().unwrap_or_else(Json::obj));
                run.set("turn", v.get("turn").cloned().unwrap_or_else(Json::obj));
                runs.push(run);
            }
            Err(e) => {
                let mut run = Json::obj();
                run.set("agent_id", Json::Str(id.clone()));
                run.set("role_title", Json::Str(role.clone()));
                run.set("ok", Json::Bool(false));
                run.set("error", Json::Str(e.message));
                runs.push(run);
            }
        }
    }
    runs
}

/// 主策划自动开会用：参与者取自队员名单。有可用模型时自动生成第一轮发言。
pub fn open_meeting_auto(
    root: &Path,
    cycle_id: &str,
    topic: &str,
    targets: &[(String, String, String)],
) -> Result<Json, ToolError> {
    if targets.is_empty() {
        return Err(err("no_agent", "没有可开会的队员".to_string()));
    }
    ensure_no_duplicate_meeting(root, topic)?;
    let mut m = make_meeting(root, cycle_id, topic, topic, targets)?;
    let has_model = repo::open()
        .map(|c| identity::any_model_available(&c))
        .unwrap_or(false);
    if has_model {
        let runs = run_auto_speeches(root, cycle_id, targets, 1);
        if let Some(m2) = read_json(&meeting_path(root, cycle_id)) {
            m = m2;
        }
        m.set("model_runs", Json::Arr(runs));
        let _ = write_json(&meeting_path(root, cycle_id), &m);
    }
    Ok(m)
}

pub fn meeting_open(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cycle = require_cycle(root, args)?;
    let topic = args
        .get("topic")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("usage", "缺少 topic"))?;
    let agenda = args.get("agenda").map(|x| x.as_str()).unwrap_or(topic);
    let agenda = if agenda.trim().is_empty() { topic } else { agenda };
    let c = repo::open()?;
    let project = repo::project_slug();
    let raw = args.get("participants").map(|x| x.as_str()).unwrap_or("");
    let targets = resolve_targets(&c, &project, raw)?;
    if targets.is_empty() {
        return Err(err("no_agent", "没有可开会的队员".to_string()));
    }
    ensure_no_duplicate_meeting(root, topic)?;
    let mut v = make_meeting(root, &cycle, topic, agenda, &targets)?;
    // auto=1：按身份卡自动生成第一轮发言（失败只记录，不阻塞会议）
    let auto = matches!(args.get("auto").map(|x| x.as_str()), Some("1") | Some("true"));
    if auto {
        let runs = run_auto_speeches(root, &cycle, &targets, 1);
        if let Some(m2) = read_json(&meeting_path(root, &cycle)) {
            v = m2;
        }
        v.set("model_runs", Json::Arr(runs));
        let _ = write_json(&meeting_path(root, &cycle), &v);
    }
    let mut out = Json::obj();
    out.set("meeting", v);
    out.set(
        "path",
        Json::Str(team::rel(root, &meeting_path(root, &cycle))),
    );
    Ok(out)
}

/// 支持 JSON 数组或「；/换行」分隔的纯文本，接口层拍平字符串时也能用。
pub fn split_list(raw: &str) -> Vec<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    if raw.starts_with('[') {
        if let Ok(Json::Arr(list)) = json::parse(raw) {
            return list
                .iter()
                .map(|x| match x {
                    Json::Str(t) => t.trim().to_string(),
                    other => other.to_compact(),
                })
                .filter(|t| !t.is_empty())
                .collect();
        }
    }
    raw.split(['；', ';', '\n'])
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

pub fn meeting_close(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cycle = require_cycle(root, args)?;
    let path = meeting_path(root, &cycle);
    let mut m =
        read_json(&path).ok_or_else(|| err("not_found", format!("{} 没有会议", cycle)))?;
    if s(&m, "status") == "closed" {
        return Err(err("meeting_closed", "这场会议已经关闭"));
    }
    for key in ["resolved", "pending", "undecided"] {
        if args.get(key).is_none() {
            return Err(err(
                "meeting_incomplete",
                format!(
                    "关闭会议必须同时给出 resolved / pending / undecided 三类结论（缺 {}）",
                    key
                ),
            ));
        }
    }
    let resolved = split_list(args.get("resolved").map(|x| x.as_str()).unwrap_or(""));
    let pending = split_list(args.get("pending").map(|x| x.as_str()).unwrap_or(""));
    let undecided = split_list(args.get("undecided").map(|x| x.as_str()).unwrap_or(""));

    let rounds = m.get("rounds").and_then(|x| x.as_f64()).unwrap_or(2.0) as u32;
    let mut turns: Vec<Json> = Vec::new();
    let raw_turns = args.get("turns").map(|x| x.as_str()).unwrap_or("").trim();
    if !raw_turns.is_empty() {
        let parsed = json::parse(raw_turns)
            .map_err(|e| err("bad_json", format!("turns 不是合法 JSON: {}", e)))?;
        let list = match parsed {
            Json::Arr(list) => list,
            _ => return Err(err("bad_json", "turns 必须是 JSON 数组")),
        };
        for t in list {
            let round = t.get("round").and_then(|x| x.as_f64()).unwrap_or(1.0) as u32;
            if round == 0 || round > rounds {
                return Err(err(
                    "too_many_rounds",
                    format!("轮次 {} 超出上限 {}（PLAN_v1 §9.2）", round, rounds),
                ));
            }
            let text = team::truncate_chars(&s(&t, "text"), MAX_TURN_CHARS);
            let mut turn = Json::obj();
            turn.set("agent_id", Json::Str(s(&t, "agent_id")));
            turn.set("role", Json::Str(s(&t, "role")));
            for key in ["role_title", "model", "model_status", "model_route_id"] {
                if let Some(v) = t.get(key) {
                    turn.set(key, v.clone());
                }
            }
            turn.set("round", Json::Num(round as f64));
            turn.set("text", Json::Str(text.clone()));
            turn.set("stance", Json::Str(normalize_stance(&s(&t, "stance")).to_string()));
            turns.push(turn);
        }
    }

    let items: Vec<Json> = turns
        .iter()
        .map(|t| {
            let mut it = Json::obj();
            it.set("agent_id", Json::Str(s(t, "agent_id")));
            it.set("role", Json::Str(s(t, "role")));
            it.set("stance", Json::Str(s(t, "stance")));
            it.set("text", Json::Str(s(t, "text")));
            it.set("confidence", Json::Num(0.5));
            it.set("abstain", Json::Bool(false));
            for key in ["role_title", "model", "model_status", "model_route_id"] {
                if let Some(v) = t.get(key) {
                    it.set(key, v.clone());
                }
            }
            it
        })
        .collect();
    let disagreement = match args.get("disagreement").map(|x| x.trim()).filter(|x| !x.is_empty()) {
        Some(d) => d.to_string(),
        None => {
            if items.is_empty() {
                "无新增信息".to_string()
            } else {
                disagreement_of(&items)
            }
        }
    };

    m.set("turns", Json::Arr(turns));
    m.set(
        "resolved",
        Json::Arr(resolved.iter().map(|x| Json::Str(x.clone())).collect()),
    );
    m.set(
        "pending",
        Json::Arr(pending.iter().map(|x| Json::Str(x.clone())).collect()),
    );
    m.set(
        "undecided",
        Json::Arr(undecided.iter().map(|x| Json::Str(x.clone())).collect()),
    );
    m.set("disagreement", Json::Str(disagreement.clone()));
    m.set("status", Json::Str("closed".into()));
    m.set("closed_at", Json::Str(team::iso_local(team::now_ts())));
    write_json(&path, &m)?;

    let mut poll = Json::obj();
    poll.set("v", Json::Num(1.0));
    poll.set("poll_id", Json::Str(s(&m, "meeting_id")));
    poll.set("cycle_id", Json::Str(cycle.clone()));
    poll.set("question", Json::Str(s(&m, "topic")));
    poll.set("mode", Json::Str("meeting".into()));
    poll.set("status", Json::Str("closed".into()));
    poll.set("targets", m.get("participants").cloned().unwrap_or(Json::Arr(Vec::new())));
    poll.set("items", Json::Arr(items));
    poll.set("disagreement", Json::Str(disagreement));
    poll.set("collected_at", Json::Str(team::iso_local(team::now_ts())));
    write_json(&opinions_path(root, &cycle), &poll)?;
    if let Ok(c) = repo::open() {
        insert_opinion_rows(&c, &poll);
    }
    crate::audit::log(
        root,
        "team.meeting.close",
        &[
            ("cycle", Json::Str(cycle.clone())),
            ("resolved", Json::Num(resolved.len() as f64)),
            ("pending", Json::Num(pending.len() as f64)),
            ("undecided", Json::Num(undecided.len() as f64)),
        ],
    );

    let mut out = Json::obj();
    out.set("meeting", m);
    out.set(
        "opinions_path",
        Json::Str(team::rel(root, &opinions_path(root, &cycle))),
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<Json> {
        let mut a = Json::obj();
        a.set("agent_id", Json::Str("agent_a".into()));
        a.set("role", Json::Str("搜索".into()));
        a.set("stance", Json::Str("oppose".into()));
        a.set("text", Json::Str("成本低估".into()));
        a.set("abstain", Json::Bool(false));
        vec![a]
    }

    #[test]
    fn stance_normalized() {
        assert_eq!(normalize_stance("OPPOSE"), "oppose");
        assert_eq!(normalize_stance("支持"), "support");
        assert_eq!(normalize_stance("???"), "unsure");
    }

    #[test]
    fn finalize_adds_abstain() {
        let targets = vec![
            {
                let mut o = Json::obj();
                o.set("agent_id", Json::Str("agent_a".into()));
                o.set("role", Json::Str("搜索".into()));
                o
            },
            {
                let mut o = Json::obj();
                o.set("agent_id", Json::Str("agent_b".into()));
                o.set("role", Json::Str("核对".into()));
                o
            },
        ];
        let out = finalize_items(&targets, &items());
        assert_eq!(out.len(), 2);
        let b = out.iter().find(|x| s(x, "agent_id") == "agent_b").unwrap();
        assert_eq!(b.get("abstain").and_then(|x| x.as_bool()), Some(true));
    }

    #[test]
    fn disagreement_is_explicit() {
        assert_eq!(disagreement_of(&[]), "无人反对");
        let mut yes = Json::obj();
        yes.set("stance", Json::Str("support".into()));
        yes.set("abstain", Json::Bool(false));
        assert_eq!(disagreement_of(&[yes]), "无人反对");
        assert!(disagreement_of(&items()).contains("成本低估"));
    }

    #[test]
    fn split_list_accepts_json_and_text() {
        assert_eq!(split_list("[\"a\",\"b\"]"), vec!["a".to_string(), "b".to_string()]);
        assert_eq!(split_list("a；b\nc"), vec!["a".to_string(), "b".to_string(), "c".to_string()]);
        assert!(split_list("  ").is_empty());
    }
}
