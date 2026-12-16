//! 决定卡与 3 次规则（PLAN_v1 §10）。
//!
//! 硬约束：意见 ≥1、主策划意见与分歧摘要必填、默认项必须在选项里。
//! 3 次规则只看结构化的 `decision_key`（问题类型 + 排序后的选项集合），
//! 不做语义相似度；安全阀四类（write/publish/pay/delete）永不自动沿用。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::{self, Json};
use yuheng_daemon::opinion;

use crate::team::{self, repo};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

const KINDS: [&str; 5] = ["choice", "write", "publish", "pay", "delete"];
const SAFETY_KINDS: [&str; 4] = ["write", "publish", "pay", "delete"];
/// 出现满 3 次后，第 4 次沿用（PLAN_v1 §10.2 第 3 条）。
const REPLAY_AFTER: i64 = 3;
const MAX_OPTIONS: usize = 8;
const MAX_OPINION_CHARS: usize = 200;
const DEFAULT_DUE_S: f64 = 24.0 * 3600.0;
const POOL_LIMIT: usize = 100;

fn s(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> &'a str {
    args.get(key).map(|x| x.trim()).unwrap_or("")
}

fn decisions_dir(root: &Path) -> PathBuf {
    team::team_dir(root).join("decisions")
}

fn card_path(root: &Path, decision_id: &str) -> PathBuf {
    decisions_dir(root).join(format!("{}.json", team::safe_seg(decision_id)))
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

/* ------------------------------ 纯规则 ------------------------------ */

/// `decision_key = 归一化问题类型 + 排序后的选项集合`（PLAN_v1 §10.2 第 1 条）。
pub fn decision_key(kind: &str, options: &[Json]) -> String {
    let mut ids: Vec<String> = options
        .iter()
        .map(|o| s(o, "id").trim().to_uppercase())
        .filter(|x| !x.is_empty())
        .collect();
    ids.sort();
    ids.dedup();
    format!("{}|{}", kind.trim().to_ascii_lowercase(), ids.join(","))
}

pub fn is_safety_kind(kind: &str) -> bool {
    SAFETY_KINDS.contains(&kind.trim().to_ascii_lowercase().as_str())
}

/// 3 次规则：命中就给 `auto_replay=true` 且 `default` 用你上次的选择。
/// 安全阀四类永远 false。
pub fn replay_rule(hits: i64, last_opt: &str, kind: &str, default: &str) -> (bool, String) {
    if hits >= REPLAY_AFTER && !is_safety_kind(kind) && !last_opt.trim().is_empty() {
        (true, last_opt.trim().to_string())
    } else {
        (false, default.trim().to_string())
    }
}

fn opt_json(id: &str, label: &str, cost: &str) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.trim().to_string()));
    let label = label.trim();
    o.set(
        "label",
        Json::Str(if label.is_empty() {
            id.trim().to_string()
        } else {
            label.to_string()
        }),
    );
    o.set("cost", Json::Str(cost.trim().to_string()));
    o
}

/// 选项：JSON 数组（字符串或 `{id,label,cost}`）或 `A:标签; B:标签` / `A,B`。
pub fn parse_options(raw: &str) -> Result<Vec<Json>, ToolError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(err("decision_invalid", "options 不能为空"));
    }
    let mut out: Vec<Json> = Vec::new();
    if text.starts_with('[') {
        let v = json::parse(text)
            .map_err(|e| err("decision_invalid", format!("options 不是合法 JSON: {}", e)))?;
        let arr = v
            .as_arr()
            .ok_or_else(|| err("decision_invalid", "options 必须是数组"))?;
        for it in arr {
            match it {
                Json::Str(id) => out.push(opt_json(id, id, "")),
                Json::Obj(_) => {
                    let id = s(it, "id");
                    if id.trim().is_empty() {
                        return Err(err("decision_invalid", "options 每项都要有 id"));
                    }
                    out.push(opt_json(&id, &s(it, "label"), &s(it, "cost")));
                }
                _ => return Err(err("decision_invalid", "options 每项必须是字符串或对象")),
            }
        }
    } else {
        let by_line: Vec<&str> = text.split([';', '；', '\n']).collect();
        let parts: Vec<&str> = if by_line.len() > 1 {
            by_line
        } else {
            text.split([',', '，', '、']).collect()
        };
        for p in parts {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            match p.split_once([':', '：', '|']) {
                Some((id, label)) if !id.trim().is_empty() => {
                    out.push(opt_json(id, label, ""));
                }
                _ => out.push(opt_json(p, p, "")),
            }
        }
    }
    // 去重（同 id 只留第一条）并限长，避免 key 被脏数据撑爆。
    let mut seen: Vec<String> = Vec::new();
    let mut uniq = Vec::new();
    for o in out {
        let id = s(&o, "id");
        if id.is_empty() || seen.contains(&id) {
            continue;
        }
        seen.push(id);
        uniq.push(o);
    }
    if uniq.is_empty() {
        return Err(err("decision_invalid", "options 解析后为空"));
    }
    if uniq.len() > MAX_OPTIONS {
        uniq.truncate(MAX_OPTIONS);
    }
    Ok(uniq)
}

/// 意见：JSON 数组，每项至少要有 text；缺字段按仓库口径补齐。
pub fn parse_opinions(raw: &str) -> Result<Vec<Json>, ToolError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(err("decision_invalid", "opinions 至少要有 1 条"));
    }
    let v = json::parse(text)
        .map_err(|e| err("decision_invalid", format!("opinions 不是合法 JSON: {}", e)))?;
    let arr = v
        .as_arr()
        .ok_or_else(|| err("decision_invalid", "opinions 必须是数组"))?;
    if arr.is_empty() {
        return Err(err("decision_invalid", "opinions 至少要有 1 条"));
    }
    let mut out = Vec::new();
    for (i, it) in arr.iter().enumerate() {
        if !matches!(it, Json::Obj(_)) {
            return Err(err(
                "decision_invalid",
                format!("第 {} 条意见必须是对象", i + 1),
            ));
        }
        let body = s(it, "text");
        if body.trim().is_empty() {
            return Err(err(
                "decision_invalid",
                format!("第 {} 条意见缺少 text", i + 1),
            ));
        }
        let mut o = Json::obj();
        let id = s(it, "agent_id");
        o.set(
            "agent_id",
            Json::Str(if id.trim().is_empty() {
                "unknown".to_string()
            } else {
                id
            }),
        );
        o.set("role", Json::Str(s(it, "role")));
        // PC-34：意见卡保留成员身份/模型标注（来源可能是 TEAM 征集或自动征集）
        for key in ["role_title", "model", "model_status", "model_route_id"] {
            if let Some(v) = it.get(key) {
                o.set(key, v.clone());
            }
        }
        let stance = s(it, "stance");
        o.set(
            "stance",
            Json::Str(if stance.trim().is_empty() {
                "unsure".to_string()
            } else {
                stance
            }),
        );
        o.set(
            "text",
            Json::Str(team::truncate_chars(body.trim(), MAX_OPINION_CHARS)),
        );
        let conf = it
            .get("confidence")
            .and_then(|x| x.as_f64())
            .filter(|x| x.is_finite())
            .map(|x| x.clamp(0.0, 1.0))
            .unwrap_or(0.5);
        o.set("confidence", Json::Num(conf));
        out.push(o);
    }
    Ok(out)
}

fn parse_evidence(raw: &str) -> Json {
    let text = raw.trim();
    if text.is_empty() {
        return Json::Arr(Vec::new());
    }
    match json::parse(text) {
        Ok(v @ Json::Arr(_)) => v,
        _ => Json::Arr(Vec::new()),
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// 只认 `YYYY-MM-DDTHH:MM[:SS]`（按 +08:00 理解），认不出返回 None。
pub fn parse_iso_local(raw: &str) -> Option<f64> {
    let text = raw.trim();
    let (date, rest) = text.split_once('T').or_else(|| text.split_once(' '))?;
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.trim().parse().ok()?;
    let mo: u32 = dp.next()?.trim().parse().ok()?;
    let d: u32 = dp.next()?.trim().parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let time: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ':')
        .collect();
    let mut tp = time.split(':');
    let hh: i64 = tp.next().unwrap_or("0").trim().parse().ok()?;
    let mm: i64 = tp.next().unwrap_or("0").trim().parse().ok()?;
    let ss: i64 = tp.next().unwrap_or("0").trim().parse().ok()?;
    if hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    Some((days_from_civil(y, mo, d) * 86400 + hh * 3600 + mm * 60 + ss - 8 * 3600) as f64)
}

fn push_trace(card: &mut Json, by: &str, act: &str, note: &str) {
    let mut trace = match card.get("trace").and_then(|x| x.as_arr()) {
        Some(a) => a.clone(),
        None => Vec::new(),
    };
    let mut t = Json::obj();
    t.set("at", Json::Str(team::iso_local(team::now_ts())));
    t.set("by", Json::Str(by.to_string()));
    t.set("act", Json::Str(act.to_string()));
    if !note.is_empty() {
        t.set("note", Json::Str(note.to_string()));
    }
    trace.push(t);
    card.set("trace", Json::Arr(trace));
}

fn flag(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        args.get(key).map(|x| x.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

fn option_ids(options: &[Json]) -> Vec<String> {
    options.iter().map(|o| s(o, "id")).collect()
}

/* ------------------------------ 出卡 ------------------------------ */

pub fn create(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let question = arg(args, "question");
    if question.is_empty() {
        return Err(err("usage", "缺少 question"));
    }
    let raw_kind = arg(args, "kind").to_ascii_lowercase();
    let kind = if raw_kind.is_empty() {
        "choice".to_string()
    } else if KINDS.contains(&raw_kind.as_str()) {
        raw_kind
    } else {
        return Err(err(
            "decision_invalid",
            format!("kind 只能是 {}", KINDS.join(" / ")),
        ));
    };

    let options = parse_options(arg(args, "options"))?;
    let opinions = parse_opinions(arg(args, "opinions"))?;
    let ids = option_ids(&options);

    let planner_opinion = arg(args, "planner_opinion").to_string();
    if planner_opinion.is_empty() {
        return Err(err("decision_invalid", "planner_opinion 必填"));
    }
    let disagreement = arg(args, "disagreement").to_string();
    if disagreement.is_empty() {
        return Err(err("decision_invalid", "disagreement 必填（无人反对也要写）"));
    }

    let recommendation = arg(args, "recommendation").to_string();
    let mut default = arg(args, "default").to_string();
    if default.is_empty() {
        default = if ids.contains(&recommendation) {
            recommendation.clone()
        } else {
            ids[0].clone()
        };
    }
    if !ids.contains(&default) {
        return Err(err(
            "decision_invalid",
            format!("default 必须是选项之一：{}", ids.join(" / ")),
        ));
    }

    let c = repo::open()?;
    let project = repo::project_slug();
    let key = decision_key(&kind, &options);
    let now = team::now_ts();

    let due_hours = args
        .get("due_hours")
        .and_then(|x| x.trim().parse::<f64>().ok())
        .filter(|x| x.is_finite() && *x > 0.0)
        .unwrap_or(DEFAULT_DUE_S / 3600.0);
    let due_text = arg(args, "due").to_string();
    let due_at = if due_text.is_empty() {
        now + due_hours * 3600.0
    } else {
        parse_iso_local(&due_text).ok_or_else(|| {
            err(
                "decision_invalid",
                "due 只认 2026-12-16T12:00 这种写法（按 +08:00）",
            )
        })?
    };

    let mut card = Json::obj();
    card.set("v", Json::Num(1.0));
    card.set("id", Json::Str(team::gen_id("dec")));
    card.set("cycle_id", Json::Str(arg(args, "cycle").to_string()));
    card.set("kind", Json::Str(kind.clone()));
    card.set("question", Json::Str(team::truncate_chars(question, 300)));
    card.set("options", Json::Arr(options.clone()));
    card.set("opinions", Json::Arr(opinions));
    card.set("planner_opinion", Json::Str(planner_opinion));
    card.set("disagreement", Json::Str(disagreement));
    card.set("planner_recommendation", Json::Str(recommendation));
    card.set("evidence", parse_evidence(arg(args, "evidence")));
    card.set("decision_key", Json::Str(key.clone()));
    card.set("due", Json::Str(team::iso_local(due_at)));
    card.set("due_at", Json::Num(due_at));

    // 长期授权优先于 3 次规则；安全阀只压 auto_replay，不压显式授权。
    let mut state = "pending".to_string();
    let mut decided_by = String::new();
    let mut decided_opt = String::new();
    let mut decided_at = 0.0;
    let mut auto_replay = false;
    let mut note = String::new();
    let mut hits = 0;
    let mut last_opt = String::new();
    let mut standing = false;

    if let Some((opt, so_note)) = repo::standing_order(&c, &key)? {
        if ids.contains(&opt) {
            standing = true;
            state = "auto".to_string();
            decided_by = "planner_auto".to_string();
            decided_opt = opt.clone();
            decided_at = now;
            auto_replay = !is_safety_kind(&kind);
            default = opt;
            note = if so_note.is_empty() {
                "命中长期授权".to_string()
            } else {
                format!("命中长期授权：{}", so_note)
            };
        }
    }
    if !standing {
        let (total, last) = repo::pattern_stats(&c, &key)?;
        hits = total;
        last_opt = last;
        let (replay, d) = replay_rule(total, &last_opt, &kind, &default);
        auto_replay = replay;
        default = d;
        if replay {
            note = format!("第 {} 次同 key，沿用你上次的选择 {}", hits + 1, default);
        }
    }
    if is_safety_kind(&kind) {
        auto_replay = false;
    }

    card.set("default", Json::Str(default.clone()));
    card.set("auto_replay", Json::Bool(auto_replay));
    card.set("state", Json::Str(state.clone()));
    card.set("decided_by", Json::Str(decided_by));
    card.set("decided_opt", Json::Str(decided_opt));
    card.set("decided_at", Json::Num(decided_at));
    if !note.is_empty() {
        card.set("note", Json::Str(note.clone()));
    }
    push_trace(
        &mut card,
        "kernel",
        if standing { "standing_order" } else { "create" },
        &note,
    );

    let id = s(&card, "id");

    // —— 观点卡契约 opinion.card@1（PC-28 / PC-50）：一句话结论 + 推荐 + 备选代价 + 详细文档 + need_user
    let label_of = |oid: &str| -> String {
        options
            .iter()
            .find(|o| s(o, "id") == oid)
            .map(|o| s(o, "label"))
            .filter(|x| !x.trim().is_empty())
            .unwrap_or_else(|| oid.to_string())
    };
    let headline_in = arg(args, "headline").trim().to_string();
    let headline = if headline_in.is_empty() {
        opinion::headline_from(question)
    } else {
        headline_in
    };
    let default_now = s(&card, "default");
    let planner_now = s(&card, "planner_opinion");
    let rec_text = {
        let mut t = if default_now.trim().is_empty() {
            "按主策划推荐推进".to_string()
        } else {
            let lab = label_of(&default_now);
            if lab == default_now {
                format!("推荐选项 {}", default_now)
            } else {
                format!("推荐 {}（{}）", default_now, lab)
            }
        };
        if !planner_now.trim().is_empty() {
            t.push('：');
            t.push_str(planner_now.trim());
        }
        t
    };
    let title_now = {
        let t = team::truncate_chars(question.trim(), 60);
        if t.trim().is_empty() {
            "决定卡".to_string()
        } else {
            t
        }
    };
    let need_user = state == "pending";
    card.set("schema", Json::Str(opinion::SCHEMA.into()));
    card.set("title", Json::Str(title_now));
    card.set("headline", Json::Str(headline));
    card.set("recommendation", Json::Str(rec_text));
    card.set("need_user", Json::Bool(need_user));
    card.set("source", Json::Str("team.decision".into()));
    card.set("created_at", Json::Str(team::iso_local(now)));
    let impact = arg(args, "impact").trim();
    if !impact.is_empty() {
        card.set("impact", Json::Str(impact.to_string()));
    }
    let risks_raw = arg(args, "risks").trim();
    if !risks_raw.is_empty() {
        if let Ok(v) = json::parse(risks_raw) {
            if v.as_arr().is_some() {
                card.set("risks", v);
            }
        }
    }
    let doc_path = opinion::doc_path_for(&team::day_key(now), &id);
    card.set("doc_path", Json::Str(doc_path));
    // 契约校验：缺 headline / doc_path / recommendation / options / need_user 任一 → 拦截，不出卡
    let contract_errs = opinion::validate_card(&card);
    if !contract_errs.is_empty() {
        return Err(err(
            "decision_invalid",
            format!("观点卡契约校验失败：{}", contract_errs.join("；")),
        ));
    }
    // 详细文档先落盘，再写卡片（doc_path 必须存在）
    opinion::write_doc(root, &card)
        .map_err(|e| err("io", format!("写观点卡详细文档失败：{}", e)))?;

    let path = card_path(root, &id);
    write_json(&path, &card)?;
    repo::insert_decision(&c, &project, &card)?;

    crate::audit::log(
        root,
        "team.decision.create",
        &[
            ("decision", Json::Str(id.clone())),
            ("key", Json::Str(key.clone())),
            ("auto", Json::Bool(auto_replay)),
            ("state", Json::Str(state.clone())),
        ],
    );

    let mut out = Json::obj();
    out.set("decision_id", Json::Str(id.clone()));
    out.set("decision_key", Json::Str(key));
    out.set("state", Json::Str(state));
    out.set("default", Json::Str(default));
    out.set("auto_replay", Json::Bool(auto_replay));
    out.set("hits", Json::Num(hits as f64));
    out.set("last_opt", Json::Str(last_opt));
    out.set("standing_order", Json::Bool(standing));
    out.set("due", Json::Str(s(&card, "due")));
    out.set("path", Json::Str(team::rel(root, &path)));
    out.set("headline", Json::Str(s(&card, "headline")));
    out.set("doc_path", Json::Str(s(&card, "doc_path")));
    out.set("need_user", Json::Bool(need_user));
    if !note.is_empty() {
        out.set("note", Json::Str(note));
    }
    // 出站只是加分项：没有启用的通道时决定池照样能裁，不阻塞、不报错。
    if let Ok(fanout) = crate::team::channel::fanout_decision(root, &id) {
        out.set("channels", fanout);
    }
    Ok(out)
}

/* ------------------------------ 裁决 ------------------------------ */

pub fn decide(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let decision_id = arg(args, "decision");
    if decision_id.is_empty() {
        return Err(err("usage", "缺少 decision"));
    }
    let path = card_path(root, decision_id);
    let mut card = read_json(&path)
        .ok_or_else(|| err("not_found", format!("没有这张卡：{}", decision_id)))?;
    let c = repo::open()?;
    let key = s(&card, "decision_key");
    let state = s(&card, "state");

    // 撤销：已决的要把计数减回去，避免撤销过的选择继续参与 3 次规则。
    if flag(args, "revoke") {
        if state == "revoked" {
            return Err(err("conflict", "这张卡已经撤销过"));
        }
        if s(&card, "decided_by") == "owner" && !s(&card, "decided_opt").is_empty() {
            repo::unbump_pattern(&c, &key, &s(&card, "decided_opt"))?;
        }
        card.set("state", Json::Str("revoked".into()));
        push_trace(&mut card, "owner", "revoke", arg(args, "note"));
        write_json(&path, &card)?;
        repo::set_decision_state(
            &c,
            decision_id,
            "revoked",
            &s(&card, "decided_by"),
            &s(&card, "decided_opt"),
        )?;
        let mut out = Json::obj();
        out.set("decision_id", Json::Str(decision_id.to_string()));
        out.set("state", Json::Str("revoked".into()));
        out.set("decision_key", Json::Str(key));
        return Ok(out);
    }
    if state == "revoked" {
        return Err(err("conflict", "这张卡已撤销，不能再裁决"));
    }

    let options = card
        .get("options")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let ids = option_ids(&options);
    let mut option = arg(args, "option").to_string();
    if option.is_empty() {
        option = s(&card, "default");
    }
    if !ids.contains(&option) {
        return Err(err(
            "decision_invalid",
            format!("option 必须是选项之一：{}", ids.join(" / ")),
        ));
    }

    let note = arg(args, "note").to_string();
    let change = flag(args, "change");
    if change {
        repo::clear_patterns(&c, &key)?;
    }
    if flag(args, "standing") {
        let so_note = if note.is_empty() {
            "以后都这样".to_string()
        } else {
            note.clone()
        };
        repo::upsert_standing_order(&c, &key, &option, &so_note)?;
        card.set("standing_order", Json::Bool(true));
    }
    repo::bump_pattern(&c, &key, &option)?;

    card.set("state", Json::Str("decided".into()));
    card.set("decided_by", Json::Str("owner".into()));
    card.set("decided_opt", Json::Str(option.clone()));
    card.set("decided_at", Json::Num(team::now_ts()));
    if !note.is_empty() {
        card.set("note", Json::Str(note.clone()));
    }
    push_trace(
        &mut card,
        "owner",
        if change { "owner_override" } else { "decide" },
        &note,
    );
    write_json(&path, &card)?;
    // PC-22：若该卡已经通过真实通道外发，回调确认后把投递状态标为 acked（界面可见）
    if let Some(d) = card.get("delivery").cloned() {
        if matches!(d, Json::Obj(_)) {
            let mut dd = d;
            dd.set("state", Json::Str("acked".into()));
            dd.set("acked_at", Json::Num(team::now_ts()));
            dd.set("acked_by", Json::Str(arg(args, "via").to_string()));
            card.set("delivery", dd);
            let _ = write_json(&path, &card);
        }
    }
    repo::set_decision_state(&c, decision_id, "decided", "owner", &option)?;

    crate::audit::log(
        root,
        "team.decision.decide",
        &[
            ("decision", Json::Str(decision_id.to_string())),
            ("option", Json::Str(option.clone())),
            ("change", Json::Bool(change)),
        ],
    );

    let (hits, last) = repo::pattern_stats(&c, &key)?;
    let mut out = Json::obj();
    out.set("decision_id", Json::Str(decision_id.to_string()));
    out.set("state", Json::Str("decided".into()));
    out.set("option", Json::Str(option));
    out.set("change", Json::Bool(change));
    out.set("decision_key", Json::Str(key));
    out.set("hits", Json::Num(hits as f64));
    out.set("last_opt", Json::Str(last));
    out.set("auto_replay", Json::Bool(card.get("auto_replay").and_then(|x| x.as_bool()).unwrap_or(false)));
    Ok(out)
}

/* ------------------------------ 决定池 ------------------------------ */

fn bucket(state: &str) -> &'static str {
    match state {
        "decided" => "decided",
        "auto" => "auto",
        "revoked" | "expired" => "revoked",
        _ => "pending",
    }
}

pub fn pool(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    repo::expire_decisions(&c, &project, team::now_ts())?;
    let filter = arg(args, "state").to_string();
    let limit = args
        .get("limit")
        .and_then(|x| x.trim().parse::<usize>().ok())
        .filter(|x| *x > 0)
        .unwrap_or(POOL_LIMIT);
    let rows = repo::decisions(&c, &project, &filter, limit)?;

    let mut pending = Vec::new();
    let mut decided = Vec::new();
    let mut auto = Vec::new();
    let mut revoked = Vec::new();
    for row in rows {
        let id = s(&row, "decision_id");
        let key = s(&row, "decision_key");
        let (hits, last) = repo::pattern_stats(&c, &key)?;
        let base = match read_json(&card_path(root, &id)) {
            Some(card) => card,
            None => row.clone(),
        };
        // 兼容读：新卡按契约原样输出；旧卡缺 headline/recommendation/need_user 时补齐视图字段（不改磁盘旧卡）
        let mut item = opinion::adapt_decision(&base);
        let contract_errs = opinion::validate_card(&item);
        let contract_valid = contract_errs.is_empty();
        item.set("contract_valid", Json::Bool(contract_valid));
        item.set("legacy_card", Json::Bool(!contract_valid));
        item.set("decision_id", Json::Str(id.clone()));
        item.set("decision_key", Json::Str(key));
        let mut hist = Json::obj();
        hist.set("hits", Json::Num(hits as f64));
        hist.set("last_opt", Json::Str(last));
        item.set("history", hist);
        item.set("path", Json::Str(team::rel(root, &card_path(root, &id))));
        match bucket(&s(&row, "state")) {
            "decided" => decided.push(item),
            "auto" => auto.push(item),
            "revoked" => revoked.push(item),
            _ => pending.push(item),
        }
    }

    let mut counts = Json::obj();
    counts.set("pending", Json::Num(pending.len() as f64));
    counts.set("decided", Json::Num(decided.len() as f64));
    counts.set("auto", Json::Num(auto.len() as f64));
    counts.set("revoked", Json::Num(revoked.len() as f64));

    let mut columns = Json::obj();
    columns.set("pending", Json::Arr(pending));
    columns.set("decided", Json::Arr(decided));
    columns.set("auto", Json::Arr(auto));
    columns.set("revoked", Json::Arr(revoked));

    let mut out = Json::obj();
    out.set("counts", counts);
    out.set("columns", columns);
    out.set("filter", Json::Str(filter));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(raw: &str) -> Vec<Json> {
        parse_options(raw).unwrap()
    }

    #[test]
    fn key_is_normalized_and_sorted() {
        let a = decision_key("Choice", &opts("C;A;B"));
        let b = decision_key("choice", &opts("[{\"id\":\"b\"},{\"id\":\"A\"},{\"id\":\"c\"}]"));
        assert_eq!(a, "choice|A,B,C");
        assert_eq!(a, b);
    }

    #[test]
    fn options_accept_three_forms() {
        assert_eq!(opts("A:批准; B:驳回")[0].get("label").unwrap().as_str(), Some("批准"));
        assert_eq!(opts("A,B")[1].get("id").unwrap().as_str(), Some("B"));
        let j = opts(r#"[{"id":"A","label":"批准","cost":"2 小时"}]"#);
        assert_eq!(j[0].get("cost").unwrap().as_str(), Some("2 小时"));
        assert_eq!(opts("A,B,A").len(), 2);
        assert!(parse_options("  ").is_err());
    }

    #[test]
    fn opinions_need_text() {
        assert!(parse_opinions("[]").is_err());
        assert!(parse_opinions(r#"[{"agent_id":"a"}]"#).is_err());
        let v = parse_opinions(r#"[{"agent_id":"a","stance":"A","text":"我选 A"}]"#).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].get("confidence").unwrap().as_f64(), Some(0.5));
    }

    #[test]
    fn replay_after_three_and_safety_never() {
        assert_eq!(replay_rule(2, "A", "choice", "B"), (false, "B".to_string()));
        assert_eq!(replay_rule(3, "A", "choice", "B"), (true, "A".to_string()));
        assert_eq!(replay_rule(9, "A", "write", "B"), (false, "B".to_string()));
        assert_eq!(replay_rule(9, "", "choice", "B"), (false, "B".to_string()));
    }

    #[test]
    fn iso_local_roundtrip() {
        let ts = parse_iso_local("2026-12-16T12:00").unwrap();
        assert_eq!(team::iso_local(ts), "2026-12-16T12:00:00+08:00");
        assert!(parse_iso_local("明天中午").is_none());
    }
}
