//! 主动建议卡：触发 → 观点卡契约（opinion.card@1）+ 详细文档 → 去重/静默/限频 → 通知/收件箱 → 批准派活。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::{self, Json};

use super::*;

pub const TRIGGERS: [&str; 6] = ["manual", "schedule", "gate", "message", "goal", "status"];

fn norm_trigger(raw: &str) -> Result<String, ToolError> {
    let t = raw.trim().to_ascii_lowercase();
    let t = match t.as_str() {
        "" | "manual" | "user" => "manual",
        "schedule" | "scheduler" | "timer" | "cron" => "schedule",
        "gate" | "gates" | "gate_fail" => "gate",
        "message" | "msg" | "group" | "im" => "message",
        "goal" | "due" | "deadline" => "goal",
        "status" | "task" | "state" => "status",
        other => {
            return Err(err(
                "usage",
                format!("未知 trigger：{}（允许 {}）", other, TRIGGERS.join(" / ")),
            ))
        }
    };
    Ok(t.to_string())
}

fn opt(id: &str, label: &str, cost: &str) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.into()));
    o.set("label", Json::Str(label.into()));
    o.set("cost", Json::Str(cost.into()));
    o
}

fn default_options() -> Vec<Json> {
    vec![
        opt("A", "现在处理", "占用少量时间"),
        opt("B", "稍后再处理", "可能错过最佳时机"),
    ]
}

fn parse_options(raw: &str) -> Result<Vec<Json>, ToolError> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(default_options());
    }
    let mut out: Vec<Json> = if t.starts_with('[') || t.starts_with('{') {
        let v = json::parse(t).map_err(|e| err("bad_json", format!("options 不是合法 JSON: {}", e)))?;
        match v {
            Json::Arr(a) => a,
            Json::Obj(_) => vec![v],
            _ => return Err(err("usage", "options 必须是数组或 A:标签;B:标签")),
        }
    } else {
        crate::team::decision::parse_options(t)?
    };
    if out.is_empty() {
        return Ok(default_options());
    }
    for (i, o) in out.iter_mut().enumerate() {
        if js_str(o, "id").trim().is_empty() {
            o.set("id", Json::Str(format!("{}", (b'A' + i as u8) as char)));
        }
        if js_str(o, "label").trim().is_empty() {
            o.set("label", Json::Str(js_str(o, "id")));
        }
        if o.get("cost").and_then(|x| x.as_str()).is_none() {
            o.set("cost", Json::Str("未评估".into()));
        }
    }
    Ok(out)
}

/// 触发 → 默认的一句话结论与推荐路线（确定性模板，模型不可用也能出卡）。
fn derive_text(trigger: &str, title: &str, text: &str) -> (String, String) {
    let t = title.trim();
    let x = text.trim();
    let cut = |s: &str, n: usize| crate::team::truncate_chars(s, n);
    match trigger {
        "gate" => (
            if t.is_empty() {
                "有门禁未通过，建议先修再往下走".into()
            } else {
                format!("门禁 {} 未通过，建议先修", cut(t, 22))
            },
            if x.is_empty() {
                "打开门禁看板查看违规项，修完重跑验证。".into()
            } else {
                format!("先修这条违规：{}", cut(x, 60))
            },
        ),
        "schedule" => (
            if t.is_empty() {
                "定时任务到点，建议现在看一眼".into()
            } else {
                format!("定时「{}」到点，建议现在看一眼", cut(t, 20))
            },
            "查看定时结果并按需处理；需要执行下一步时再批准。".into(),
        ),
        "message" => (
            if t.is_empty() {
                "群里有一条相关消息，建议跟进".into()
            } else {
                format!("群里提到「{}」，建议跟进", cut(t, 20))
            },
            "回到群里确认上下文，必要时整理一版回复。".into(),
        ),
        "goal" => (
            if t.is_empty() {
                "有目标即将到期，建议现在推进".into()
            } else {
                format!("目标「{}」快到期，建议现在推进", cut(t, 18))
            },
            "优先处理这个目标，或把下一步拆成可执行任务。".into(),
        ),
        "status" => (
            if t.is_empty() {
                "任务状态有变化，建议查看下一步".into()
            } else {
                format!("状态变化：{}", cut(t, 24))
            },
            "查看最新状态与失败原因，决定修复还是重跑。".into(),
        ),
        _ => (
            if t.is_empty() {
                "有一条新建议等你查看".into()
            } else {
                t.to_string()
            },
            "先看详细说明，再决定是否让我执行下一步。".into(),
        ),
    }
}

fn parse_exec(args: &HashMap<String, String>) -> Result<Option<Json>, ToolError> {
    let mut tool = arg(args, "exec_tool").trim().to_string();
    let mut raw_args = arg(args, "exec_args").trim().to_string();
    if tool.is_empty() && raw_args.is_empty() {
        if let Some(v) = args.get("exec").map(|x| x.trim()).filter(|x| !x.is_empty()) {
            let j = json::parse(v)
                .map_err(|e| err("bad_json", format!("exec 不是合法 JSON: {}", e)))?;
            tool = js_str(&j, "tool");
            if let Some(a) = j.get("args") {
                if !matches!(a, Json::Obj(_)) {
                    return Err(err("bad_json", "exec.args 必须是 JSON 对象"));
                }
                raw_args = a.to_compact();
            }
        }
    }
    if tool.is_empty() {
        return Ok(None);
    }
    if tool != "agent.run" && tool != "skill.run" {
        return Err(err(
            "usage",
            format!("exec_tool 只支持 agent.run / skill.run（收到 {}）", tool),
        ));
    }
    let exec_args = if raw_args.is_empty() {
        Json::obj()
    } else {
        match json::parse(&raw_args) {
            Ok(v @ Json::Obj(_)) => v,
            _ => return Err(err("bad_json", "exec_args 必须是 JSON 对象（键 → 字符串值）")),
        }
    };
    let mut ex = Json::obj();
    ex.set("tool", Json::Str(tool));
    ex.set("args", exec_args);
    Ok(Some(ex))
}

/// 纯函数：按静默时段与每日上限判定能否打扰用户。
/// 返回 `(allow, reason)`；reason ∈ "" / "dnd" / "daily_cap"。
pub fn should_notify(state: &Json, cfg: &Json, now: f64, priority: &str) -> (bool, String) {
    if priority != "high" {
        let ds = cfg_str(cfg, "dnd_start");
        let de = cfg_str(cfg, "dnd_end");
        if !ds.is_empty() && !de.is_empty() {
            if let (Some(st), Some(en)) = (remind::parse_hm(&ds), remind::parse_hm(&de)) {
                let (_, _, _, hh, mm, _) = crate::team::local_parts(now);
                let cur = hh as i64 * 60 + mm as i64;
                let in_dnd = if st <= en {
                    cur >= st && cur < en
                } else {
                    cur >= st || cur < en
                };
                if in_dnd {
                    return (false, "dnd".into());
                }
            }
        }
    }
    let today = crate::team::day_key(now);
    let daily = state.get("daily").cloned().unwrap_or_else(Json::obj);
    let count = if js_str(&daily, "day") == today {
        js_num(&daily, "count")
    } else {
        0.0
    };
    let max = cfg_num(cfg, "daily_max", 6.0);
    if count >= max {
        return (false, "daily_cap".into());
    }
    (true, String::new())
}

pub fn is_duplicate(state: &Json, key: &str, now: f64, window: f64) -> bool {
    state
        .get("dedupe")
        .and_then(|x| x.get(key))
        .and_then(|x| x.as_f64())
        .map(|ts| now >= ts && now - ts < window)
        .unwrap_or(false)
}

/// 写出/刷新建议卡详细文档（观点卡契约 + 触发段 + 执行结果段）。
/// 缺 doc_path 或契约字段不齐 → Err，不写文件。
pub fn write_suggestion_doc(root: &Path, card: &Json) -> Result<String, String> {
    let errs = yuheng_daemon::opinion::validate_card(card);
    if !errs.is_empty() {
        return Err(errs.join("；"));
    }
    let dp = yuheng_daemon::opinion::write_doc(root, card)?;
    let p = root.join(&dp);
    let mut doc = fs::read_to_string(&p).unwrap_or_default();
    doc.push_str("\n\n## 触发与下一步路线\n");
    doc.push_str(&format!(
        "- 触发源：{} {}\n",
        js_str(card, "trigger"),
        js_str(card, "trigger_ref")
    ));
    doc.push_str(&format!("- 优先级：{}\n", js_str(card, "priority")));
    doc.push_str(&format!("- 状态：{}\n", js_str(card, "status")));
    doc.push_str(&format!("- 一句话结论：{}\n", js_str(card, "headline")));
    doc.push_str(&format!("- 推荐路线：{}\n", js_str(card, "recommendation")));
    if let Some(ex) = card.get("exec").filter(|x| matches!(x, Json::Obj(_))) {
        doc.push_str(&format!(
            "- 可派活动作：`{}`（需你批准后才执行）\n- 参数：`{}`\n",
            js_str(ex, "tool"),
            ex.get("args").map(|a| a.to_compact()).unwrap_or_default()
        ));
    }
    let note = js_str(card, "doc_note");
    if !note.trim().is_empty() {
        doc.push_str("\n## 补充说明\n");
        doc.push_str(note.trim());
        doc.push('\n');
    }
    if let Some(r) = card.get("exec_result").filter(|x| matches!(x, Json::Obj(_))) {
        doc.push_str("\n## 执行结果\n");
        doc.push_str(&format!(
            "- 工具：{}\n- 成功：{}\n- 时间：{}\n- 摘要：{}\n",
            js_str(r, "tool"),
            js_bool(r, "ok"),
            js_str(r, "at_iso"),
            js_str(r, "summary")
        ));
        if !js_str(r, "error").is_empty() {
            doc.push_str(&format!("- 错误：{}\n", js_str(r, "error")));
        }
    }
    fs::write(&p, doc).map_err(|e| format!("写详细文档补充段失败: {}", e))?;
    Ok(dp)
}

pub fn suggestion_path(root: &Path, id: &str) -> PathBuf {
    suggestions_dir(root).join(format!("{}.json", yuheng_daemon::opinion::safe_id(id)))
}

pub fn suggestions_list(root: &Path, limit: usize) -> Vec<Json> {
    let mut items: Vec<Json> = Vec::new();
    if let Ok(rd) = fs::read_dir(suggestions_dir(root)) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            if let Some(mut v) = read_json_file(&p) {
                let dp = js_str(&v, "doc_path");
                v.set("doc_exists", Json::Bool(!dp.is_empty() && root.join(&dp).is_file()));
                items.push(v);
            }
        }
    }
    items.sort_by(|a, b| {
        js_num(b, "created_at")
            .partial_cmp(&js_num(a, "created_at"))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    items.truncate(limit.max(1));
    items
}

pub fn find_suggestion(root: &Path, id: &str) -> Option<Json> {
    read_json_file(&suggestion_path(root, id))
}

fn save_card(root: &Path, card: &Json) -> Result<(), ToolError> {
    ensure_dirs(root)?;
    let id = js_str(card, "id");
    write_json_file(&suggestion_path(root, &id), card)
}

/// 触发 → 生成建议卡 + 详细文档 + 通知；缺详细文档直接拦截不发。
pub fn create(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let trigger = norm_trigger(arg(args, "trigger"))?;
    if trigger == "message" {
        let private = flag(args, "private")
            || arg(args, "chat_type").eq_ignore_ascii_case("p2p")
            || arg(args, "visibility").eq_ignore_ascii_case("private")
            || arg(args, "scope").eq_ignore_ascii_case("private");
        if private {
            let mut out = Json::obj();
            out.set("created", Json::Bool(false));
            out.set("skipped", Json::Bool(true));
            out.set("reason", Json::Str("private_chat".into()));
            out.set("note", Json::Str("私聊消息不进入助手主动召回".into()));
            return Ok(out);
        }
    }
    let now = crate::team::now_ts();
    let cfgv = cfg(root);
    let state = state::load(root);
    let title_in = arg(args, "title").to_string();
    let text_in = {
        let t = arg(args, "text");
        if t.is_empty() { arg(args, "body").to_string() } else { t.to_string() }
    };
    let (d_head, d_rec) = derive_text(&trigger, &title_in, &text_in);
    let headline_raw = {
        let h = arg(args, "headline");
        if h.is_empty() { d_head } else { h.to_string() }
    };
    let headline = yuheng_daemon::opinion::headline_from(&headline_raw);
    let recommendation = {
        let r = arg(args, "recommendation");
        if r.is_empty() { d_rec } else { r.to_string() }
    };
    let options = parse_options(arg(args, "options"))?;
    let priority = match arg(args, "priority").to_ascii_lowercase().as_str() {
        "high" | "p0" => "high".to_string(),
        "low" | "p2" => "low".to_string(),
        _ => "normal".to_string(),
    };
    let need_user = if args.contains_key("need_user") {
        flag(args, "need_user")
    } else {
        true
    };
    let trigger_ref = {
        let r = arg(args, "ref");
        if r.is_empty() { arg(args, "source_ref").to_string() } else { r.to_string() }
    };
    let id = crate::team::gen_id("asg");
    let day = crate::team::day_key(now);
    let doc_path = {
        let p = arg(args, "doc_path");
        if p.is_empty() {
            yuheng_daemon::opinion::doc_path_for(&day, &id)
        } else {
            p.to_string()
        }
    };
    let exec = parse_exec(args)?;
    let title = {
        let t = arg(args, "title");
        if t.is_empty() {
            crate::team::truncate_chars(&headline, 60)
        } else {
            crate::team::truncate_chars(t, 60)
        }
    };
    let dedupe_key = {
        let k = arg(args, "dedupe_key");
        if k.is_empty() {
            format!(
                "{}:{}:{}",
                trigger,
                if trigger_ref.is_empty() { "-" } else { &trigger_ref },
                crate::team::stable_hash(&format!("{}|{}", headline, recommendation))
            )
        } else {
            k.to_string()
        }
    };
    let window = cfg_num(&cfgv, "dedupe_window_s", 1800.0);
    if is_duplicate(&state, &dedupe_key, now, window) {
        let existing_ts = state
            .get("dedupe")
            .and_then(|x| x.get(&dedupe_key))
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        let mut out = Json::obj();
        out.set("created", Json::Bool(false));
        out.set("skipped", Json::Bool(true));
        out.set("reason", Json::Str("duplicate".into()));
        out.set("dedupe_key", Json::Str(dedupe_key));
        out.set("existing_at", Json::Num(existing_ts));
        out.set("note", Json::Str("同一触发在去重窗口内已出过建议卡，不重复打扰".into()));
        return Ok(out);
    }

    let mut card = Json::obj();
    card.set("schema", Json::Str(yuheng_daemon::opinion::SCHEMA.into()));
    card.set("id", Json::Str(id.clone()));
    card.set("title", Json::Str(title.clone()));
    card.set("headline", Json::Str(headline.clone()));
    card.set("recommendation", Json::Str(recommendation.clone()));
    card.set("options", Json::Arr(options));
    card.set("impact", Json::Str(arg(args, "impact").to_string()));
    card.set("doc_path", Json::Str(doc_path.clone()));
    card.set("need_user", Json::Bool(need_user));
    card.set(
        "source",
        Json::Str(format!(
            "assistant:{}:{}",
            trigger,
            if trigger_ref.is_empty() { "-" } else { &trigger_ref }
        )),
    );
    card.set("created_at", Json::Str(crate::team::iso_local(now)));
    card.set("created_ts", Json::Num(now));
    card.set("priority", Json::Str(priority.clone()));
    card.set("trigger", Json::Str(trigger.clone()));
    card.set("trigger_ref", Json::Str(trigger_ref));
    card.set("status", Json::Str("new".into()));
    card.set("dedupe_key", Json::Str(dedupe_key.clone()));
    card.set("top_route", Json::Str(recommendation.clone()));
    card.set("doc_note", Json::Str(arg(args, "doc_note").to_string()));
    card.set("notified", Json::Bool(false));
    card.set("suppressed", Json::Str(String::new()));
    match exec {
        Some(ex) => {
            card.set("exec", ex);
        }
        None => {
            card.set("exec", Json::Null);
        }
    }

    // 契约校验（缺 headline / recommendation / options / doc_path / need_user 任一项直接拒绝）
    let errs = yuheng_daemon::opinion::validate_card(&card);
    if !errs.is_empty() {
        return Err(err(
            "card_invalid",
            format!("观点卡契约校验失败，建议卡不生成也不发送：{}", errs.join("；")),
        ));
    }
    // 详细文档必须先落盘且存在（缺详细文档不发卡）
    let written_doc = write_suggestion_doc(root, &card)
        .map_err(|e| err("card_invalid", format!("详细文档写入失败，建议卡不发送：{}", e)))?;
    if !root.join(&written_doc).is_file() {
        return Err(err("card_invalid", "详细文档不存在，建议卡不发送"));
    }
    save_card(root, &card)?;

    // 去重 / 静默 / 每日上限
    let (allow, reason) = should_notify(&state, &cfgv, now, &priority);
    let mut notified = false;
    if allow {
        notified = yuheng_daemon::notify::add(
            root,
            "suggestion",
            &title,
            &headline,
            &recommendation,
            &format!("assistant:{}", id),
            &priority,
            &dedupe_key,
        )
        .is_ok();
    }
    let suppressed = if allow { String::new() } else { reason.clone() };
    if !notified && allow {
        // 通知中心写入失败（极少见）：如实标注未通知
    } else if !allow {
        card.set("suppressed", Json::Str(suppressed.clone()));
        card.set("notified", Json::Bool(false));
        save_card(root, &card)?;
    } else {
        card.set("notified", Json::Bool(true));
        save_card(root, &card)?;
    }

    // 状态：记录去重时间；仅在真正通知时计入每日额度
    let key_c = dedupe_key.clone();
    let notified_c = notified;
    let now_c = now;
    let _ = state::update(root, |s| {
        let mut d = s.get("dedupe").cloned().unwrap_or_else(Json::obj);
        d.set(&key_c, Json::Num(now_c));
        s.set("dedupe", d);
        if notified_c {
            let today = crate::team::day_key(now_c);
            let mut daily = s.get("daily").cloned().unwrap_or_else(Json::obj);
            let count = if js_str(&daily, "day") == today {
                js_num(&daily, "count")
            } else {
                0.0
            };
            daily.set("day", Json::Str(today));
            daily.set("count", Json::Num(count + 1.0));
            s.set("daily", daily);
        }
    });

    let channel_note = if notified {
        "已进入通知中心与助手页（本地应用内；未外发到外部群）".to_string()
    } else if allow {
        "通知中心写入失败；建议卡已保存".to_string()
    } else if suppressed == "dnd" {
        "当前处于静默时段：建议卡已保存，未推送通知".to_string()
    } else {
        "今日建议已达上限：建议卡已保存，未推送通知".to_string()
    };
    if notified {
        let mut it = Json::obj();
        it.set("id", Json::Str(crate::team::gen_id("inb")));
        it.set("at", Json::Num(now));
        it.set("at_iso", Json::Str(crate::team::iso_local(now)));
        it.set("kind", Json::Str("suggestion".into()));
        it.set("ref", Json::Str(id.clone()));
        it.set("title", Json::Str(title.clone()));
        it.set("headline", Json::Str(headline.clone()));
        it.set("body", Json::Str(recommendation.clone()));
        it.set("via", Json::Str("in_app".into()));
        it.set("external", Json::Bool(false));
        it.set("note", Json::Str(channel_note.clone()));
        let _ = push_inbox(root, it);
    }

    audit(
        root,
        "assistant.suggest",
        &[
            ("id", Json::Str(id.clone())),
            ("trigger", Json::Str(trigger.clone())),
            ("priority", Json::Str(priority)),
            ("notified", Json::Bool(notified)),
            ("suppressed", Json::Str(suppressed.clone())),
        ],
    );

    let summary = format!("{} —— {}", headline, recommendation);
    let mut out = Json::obj();
    out.set("created", Json::Bool(true));
    out.set("skipped", Json::Bool(false));
    out.set("id", Json::Str(id));
    out.set("headline", Json::Str(headline));
    out.set("recommendation", Json::Str(recommendation));
    out.set("doc_path", Json::Str(written_doc));
    out.set("doc_exists", Json::Bool(true));
    out.set("notified", Json::Bool(notified));
    out.set("suppressed", Json::Str(suppressed));
    out.set("channel_note", Json::Str(channel_note));
    out.set("dedupe_key", Json::Str(dedupe_key));
    out.set("summary", Json::Str(summary.clone()));
    out.set("text", Json::Str(summary));
    out.set("suggestion", card);
    Ok(out)
}

fn summarize_result(v: &Json) -> String {
    for key in ["reply", "text", "content", "summary", "answer", "result"] {
        if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() {
                return crate::team::truncate_chars(s.trim(), 400);
            }
        }
    }
    crate::team::truncate_chars(&v.to_compact(), 400)
}

fn args_from_json(v: &Json) -> HashMap<String, String> {
    let mut m: HashMap<String, String> = HashMap::new();
    if let Some(kv) = v.as_obj() {
        for (k, val) in kv {
            if k.starts_with('_') || k == "confirm" || k == "approval" || k == "approval_id" {
                continue;
            }
            let s = match val {
                Json::Str(x) => x.clone(),
                Json::Bool(b) => if *b { "true".to_string() } else { "false".to_string() },
                Json::Num(n) => {
                    if n.fract() == 0.0 {
                        format!("{}", *n as i64)
                    } else {
                        format!("{}", n)
                    }
                }
                Json::Null => String::new(),
                other => other.to_compact(),
            };
            m.insert(k.clone(), s);
        }
    }
    m
}

/// 批准后派活（仅 agent.run / skill.run），结果回填卡片与详细文档；写/执行前已由外层工具确认闸门放行。
pub fn approve(root: &Path, id: &str, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut card = find_suggestion(root, id)
        .ok_or_else(|| err("not_found", format!("没有这条建议：{}", id)))?;
    let status = js_str(&card, "status");
    if status == "done" {
        let mut out = Json::obj();
        out.set("ok", Json::Bool(true));
        out.set("already", Json::Bool(true));
        out.set("status", Json::Str(status));
        out.set("suggestion", card);
        return Ok(out);
    }
    let exec = if let Some(ex) = card.get("exec").filter(|x| matches!(x, Json::Obj(_))) {
        ex.clone()
    } else {
        match parse_exec(args)? {
            Some(ex) => {
                card.set("exec", ex.clone());
                ex
            }
            None => {
                return Err(err(
                    "no_exec",
                    "这条建议没有可派活的执行动作（exec_tool=agent.run / skill.run）；可以标记为已处理",
                ))
            }
        }
    };
    let tool = js_str(&exec, "tool");
    if tool != "agent.run" && tool != "skill.run" {
        return Err(err("usage", format!("exec_tool 只支持 agent.run / skill.run（收到 {}）", tool)));
    }
    let a = args_from_json(exec.get("args").unwrap_or(&Json::obj()));
    let now = crate::team::now_ts();
    let mut er = Json::obj();
    er.set("tool", Json::Str(tool.clone()));
    er.set("at", Json::Num(now));
    er.set("at_iso", Json::Str(crate::team::iso_local(now)));
    match crate::tools::call(root, &tool, &a) {
        Ok(v) => {
            let summary = summarize_result(&v);
            er.set("ok", Json::Bool(true));
            er.set("summary", Json::Str(summary.clone()));
            card.set("status", Json::Str("done".into()));
            card.set("done_at", Json::Num(now));
            card.set("exec_result", er);
            card.set("notified", Json::Bool(true));
            save_card(root, &card)?;
            let _ = write_suggestion_doc(root, &card);
            audit(
                root,
                "assistant.suggest.approve",
                &[
                    ("id", Json::Str(id.to_string())),
                    ("tool", Json::Str(tool.clone())),
                    ("ok", Json::Bool(true)),
                ],
            );
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("status", Json::Str("done".into()));
            out.set("tool", Json::Str(tool));
            out.set("summary", Json::Str(summary));
            out.set("doc_path", Json::Str(js_str(&card, "doc_path")));
            out.set("suggestion", card);
            Ok(out)
        }
        Err(e) => {
            er.set("ok", Json::Bool(false));
            er.set("error", Json::Str(e.message.clone()));
            er.set("summary", Json::Str(format!("执行失败：{}", e.message)));
            card.set("status", Json::Str("failed".into()));
            card.set("exec_result", er);
            save_card(root, &card)?;
            let _ = write_suggestion_doc(root, &card);
            audit(
                root,
                "assistant.suggest.approve",
                &[
                    ("id", Json::Str(id.to_string())),
                    ("tool", Json::Str(tool.clone())),
                    ("ok", Json::Bool(false)),
                    ("error", Json::Str(e.code.to_string())),
                ],
            );
            let mut out = Json::obj();
            out.set("ok", Json::Bool(false));
            out.set("status", Json::Str("failed".into()));
            out.set("tool", Json::Str(tool));
            out.set("error", Json::Str(e.message));
            out.set("doc_path", Json::Str(js_str(&card, "doc_path")));
            out.set("suggestion", card);
            Ok(out)
        }
    }
}

pub fn set_status(root: &Path, id: &str, status: &str, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut card = find_suggestion(root, id)
        .ok_or_else(|| err("not_found", format!("没有这条建议：{}", id)))?;
    let now = crate::team::now_ts();
    card.set("status", Json::Str(status.to_string()));
    if status == "done" {
        card.set("done_at", Json::Num(now));
    } else if status == "dismissed" {
        card.set("dismissed_at", Json::Num(now));
    }
    let note = arg(args, "note");
    if !note.is_empty() {
        card.set("note", Json::Str(note.to_string()));
    }
    save_card(root, &card)?;
    audit(
        root,
        "assistant.suggest.status",
        &[("id", Json::Str(id.to_string())), ("status", Json::Str(status.to_string()))],
    );
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("status", Json::Str(status.to_string()));
    out.set("suggestion", card);
    Ok(out)
}

pub fn suggest_tool(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut action = arg(args, "action").to_ascii_lowercase();
    if action.is_empty() {
        action = if !arg(args, "id").is_empty() && !args.contains_key("title") && !args.contains_key("trigger") {
            "approve".into()
        } else {
            "create".into()
        };
    }
    match action.as_str() {
        "create" | "new" | "suggest" => create(root, args),
        "approve" | "run" | "execute" => {
            let id = arg(args, "id");
            if id.is_empty() {
                return Err(err("usage", "缺少 id（要批准的建议 id）"));
            }
            approve(root, id, args)
        }
        "done" => {
            let id = arg(args, "id");
            if id.is_empty() {
                return Err(err("usage", "缺少 id"));
            }
            set_status(root, id, "done", args)
        }
        "dismiss" | "ignore" => {
            let id = arg(args, "id");
            if id.is_empty() {
                return Err(err("usage", "缺少 id"));
            }
            set_status(root, id, "dismissed", args)
        }
        "list" => {
            let limit = arg(args, "limit").parse().unwrap_or(50);
            let list = suggestions_list(root, limit);
            let mut out = Json::obj();
            out.set("count", Json::Num(list.len() as f64));
            out.set("suggestions", Json::Arr(list));
            Ok(out)
        }
        other => Err(err(
            "usage",
            format!("未知 action：{}（create / approve / done / dismiss / list）", other),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-assist-suggest-{}-{}-{}",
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

    /// 测试用：把静默时段设成空区间（00:00–00:00），让依赖真实时钟的用例不受夜间 DND 影响。
    fn disable_dnd(root: &Path) {
        let d = root.join("config");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("assistant.json"),
            r#"{"dnd_start":"00:00","dnd_end":"00:00"}"#,
        )
        .unwrap();
    }

    #[test]
    fn should_notify_handles_dnd_and_daily_cap() {
        let cfgv = cfg(Path::new("."));
        // 本地 23:00 落在默认静默时段 22:00–08:00
        let ts_night = crate::team::ts_from_local(2026, 12, 16, 23, 0, 0);
        let st = state::load(Path::new("."));
        let (ok, why) = should_notify(&st, &cfgv, ts_night, "normal");
        assert!(!ok);
        assert_eq!(why, "dnd");
        // 高优先级可穿透静默
        let (ok_hi, _) = should_notify(&st, &cfgv, ts_night, "high");
        assert!(ok_hi);
        // 白天 12:00 不在静默时段
        let ts_noon = crate::team::ts_from_local(2026, 12, 16, 12, 0, 0);
        let (ok_noon, why_noon) = should_notify(&st, &cfgv, ts_noon, "normal");
        assert!(ok_noon, "{}", why_noon);
        // 每日上限：当日计数达到上限 → daily_cap
        let mut st2 = Json::obj();
        let mut daily = Json::obj();
        daily.set("day", Json::Str("20261216".into()));
        daily.set("count", Json::Num(6.0));
        st2.set("daily", daily);
        let (ok_cap, why_cap) = should_notify(&st2, &cfgv, ts_noon, "normal");
        assert!(!ok_cap);
        assert_eq!(why_cap, "daily_cap");
    }

    #[test]
    fn create_card_writes_doc_notifies_and_dedupes() {
        let root = tmp_root("create");
        disable_dnd(&root);
        let mut a = HashMap::new();
        a.insert("trigger".into(), "manual".into());
        a.insert("title".into(), "检查交付包".into());
        a.insert("recommendation".into(), "先看门禁，再决定要不要重跑".into());
        let r = create(&root, &a).unwrap();
        assert_eq!(r.get("created").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(r.get("notified").and_then(|x| x.as_bool()), Some(true));
        let doc_path = js_str(&r, "doc_path");
        assert!(doc_path.ends_with(".md"));
        assert!(root.join(&doc_path).is_file(), "详细文档必须存在");
        let doc = fs::read_to_string(root.join(&doc_path)).unwrap();
        assert!(doc.contains("触发与下一步路线"));
        let id = js_str(&r, "id");
        assert!(suggestion_path(&root, &id).is_file());
        // 进通知中心
        let (entries, _) = yuheng_daemon::notify::list(&root, 10, false);
        assert!(entries.iter().any(|e| js_str(e, "kind") == "suggestion"));
        // 进本地收件箱
        assert_eq!(inbox_list(&root, 10).len(), 1);
        // 同一触发 + 同内容在去重窗口内 → 跳过
        let r2 = create(&root, &a).unwrap();
        assert_eq!(r2.get("created").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(js_str(&r2, "reason"), "duplicate");
        // 建议列表
        let list = suggestions_list(&root, 10);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].get("doc_exists").and_then(|x| x.as_bool()), Some(true));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn card_without_valid_doc_is_not_created_or_sent() {
        let root = tmp_root("nodoc");
        let mut a = HashMap::new();
        a.insert("trigger".into(), "manual".into());
        a.insert("title".into(), "缺文档的卡".into());
        a.insert("doc_path".into(), "bad.txt".into());
        let e = create(&root, &a).unwrap_err();
        assert_eq!(e.code, "card_invalid");
        assert!(suggestions_list(&root, 10).is_empty(), "缺详细文档的卡不应保存");
        let (entries, _) = yuheng_daemon::notify::list(&root, 10, false);
        assert!(entries.is_empty(), "缺详细文档的卡不应发送通知");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn private_message_trigger_is_skipped() {
        let root = tmp_root("priv");
        let mut a = HashMap::new();
        a.insert("trigger".into(), "message".into());
        a.insert("chat_type".into(), "p2p".into());
        a.insert("title".into(), "私聊里说的话".into());
        let r = create(&root, &a).unwrap();
        assert_eq!(r.get("skipped").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(js_str(&r, "reason"), "private_chat");
        assert!(suggestions_list(&root, 10).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn daily_cap_suppresses_notification_but_keeps_card() {
        let root = tmp_root("cap");
        // 该用例验证的是每日上限；先关闭静默时段，避免夜间运行时被 dnd 抢先命中。
        disable_dnd(&root);
        let cfgv = cfg(&root);
        let max = cfg_num(&cfgv, "daily_max", 6.0);
        let today = crate::team::day_key(crate::team::now_ts());
        state::update(&root, |s| {
            let mut d = Json::obj();
            d.set("day", Json::Str(today));
            d.set("count", Json::Num(max));
            s.set("daily", d);
        })
        .unwrap();
        let mut a = HashMap::new();
        a.insert("trigger".into(), "manual".into());
        a.insert("title".into(), "超上限的卡".into());
        let r = create(&root, &a).unwrap();
        assert_eq!(r.get("created").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(r.get("notified").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(js_str(&r, "suppressed"), "daily_cap");
        let (entries, _) = yuheng_daemon::notify::list(&root, 10, false);
        assert!(entries.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn approve_without_exec_is_rejected_and_failed_exec_marks_card() {
        let root = tmp_root("approve");
        let mut a = HashMap::new();
        a.insert("trigger".into(), "manual".into());
        a.insert("title".into(), "没有动作的建议".into());
        let r = create(&root, &a).unwrap();
        let id = js_str(&r, "id");
        let mut aa = HashMap::new();
        aa.insert("id".into(), id.clone());
        let e = suggest_tool(&root, &aa).unwrap_err();
        assert_eq!(e.code, "no_exec");
        // 带 exec：不存在的技能必然失败（不触网、不调模型），卡片状态回填 failed 且文档记录结果
        let mut b = HashMap::new();
        b.insert("trigger".into(), "manual".into());
        b.insert("title".into(), "带执行动作的建议".into());
        b.insert("exec_tool".into(), "skill.run".into());
        b.insert("exec_args".into(), r#"{"id":"no_such_skill_xyz"}"#.into());
        let r2 = create(&root, &b).unwrap();
        let id2 = js_str(&r2, "id");
        let mut ap = HashMap::new();
        ap.insert("action".into(), "approve".into());
        ap.insert("id".into(), id2.clone());
        let res = suggest_tool(&root, &ap).unwrap();
        assert_eq!(res.get("ok").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(js_str(&res, "status"), "failed");
        let card = find_suggestion(&root, &id2).unwrap();
        assert_eq!(js_str(&card, "status"), "failed");
        assert!(card.get("exec_result").is_some());
        let _ = fs::remove_dir_all(&root);
    }
}
