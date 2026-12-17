//! 单模型个人模式（solo） / 多模型团队模式（team）判定、降级与预算（PC-27）。
//!
//! - 可用不同模型路由 = 启用 且 未处于失败态 的路由，按 `provider | model | base_url` 去重；
//! - `<2` 强制 solo；`≥2` 默认仍 solo，用户显式 `assistant.mode mode=team` 才进入 team；
//! - team 下路由失败/停用导致可用数 <2 → 自动降级为 solo 并写通知提示；
//! - 同一模型多角色（队员都绑定同一模型）不默认允许，强行开启需 confirm_shared=1 并标注。

use std::collections::BTreeMap;
use std::path::Path;

use yuheng_daemon::json::Json;

use super::*;
use crate::store::Route;

fn model_key(r: &Route) -> String {
    // 不同模型按 provider + 规范化 model 计数；base_url 只用于连接，不参与“不同模型”判定，
    // 否则同一本地模型换一个端口就会被误算成两个模型。
    format!(
        "{}|{}",
        crate::team::identity::provider_of(&r.base_url),
        r.model.trim().to_ascii_lowercase()
    )
}

/// 纯函数：按路由列表算不同模型数量与明细。
/// 可用 = enabled && last_status != "fail"（`fail` 表示最近一次健康检查/调用失败）。
pub fn compute_stats(routes: &[Route]) -> Json {
    let mut total = 0usize;
    let mut enabled_n = 0usize;
    let mut usable_n = 0usize;
    let mut failed: Vec<Json> = Vec::new();
    let mut groups: BTreeMap<String, Vec<&Route>> = BTreeMap::new();
    for r in routes {
        total += 1;
        if !r.enabled {
            continue;
        }
        enabled_n += 1;
        if r.last_status == "fail" {
            let mut f = Json::obj();
            f.set("id", Json::Num(r.id as f64));
            f.set("label", Json::Str(r.label.clone()));
            f.set("model", Json::Str(r.model.clone()));
            f.set("last_error", Json::Str(r.last_error.clone()));
            failed.push(f);
            continue;
        }
        usable_n += 1;
        groups.entry(model_key(r)).or_default().push(r);
    }
    let mut models: Vec<Json> = Vec::new();
    for (key, list) in &groups {
        let first = list[0];
        let mut o = Json::obj();
        o.set("key", Json::Str(key.clone()));
        o.set("provider", Json::Str(crate::team::identity::provider_of(&first.base_url)));
        o.set("model", Json::Str(first.model.clone()));
        o.set(
            "base_url_masked",
            Json::Str(crate::team::identity::mask_base_url(&first.base_url)),
        );
        o.set(
            "route_ids",
            Json::Arr(list.iter().map(|r| Json::Num(r.id as f64)).collect()),
        );
        o.set(
            "labels",
            Json::Arr(list.iter().map(|r| Json::Str(r.label.clone())).collect()),
        );
        o.set(
            "tested_ok",
            Json::Bool(list.iter().any(|r| r.last_status == "ok")),
        );
        models.push(o);
    }
    let distinct = models.len();
    let mut out = Json::obj();
    out.set("routes_total", Json::Num(total as f64));
    out.set("routes_enabled", Json::Num(enabled_n as f64));
    out.set("routes_usable", Json::Num(usable_n as f64));
    out.set("distinct", Json::Num(distinct as f64));
    out.set("enough_for_team", Json::Bool(distinct >= 2));
    out.set("models", Json::Arr(models));
    out.set("failed", Json::Arr(failed));
    out.set(
        "note",
        Json::Str(
            "不同模型按 provider + 规范化 model 去重（base_url 只用于连接）；启用且最近未失败的路由才算可用。".into(),
        ),
    );
    out
}

/// 纯函数：判定最终模式。返回 `(effective, reason, downgraded_from)`。
pub fn resolve_mode(pref: &str, distinct: usize) -> (String, String, String) {
    let want_team = pref == "team";
    let want_shared = pref == "team_shared";
    if want_shared {
        if distinct >= 1 {
            return (
                "team_shared".into(),
                "已开启同一模型多视角：所有角色共用同一模型，不是多个独立模型，能力有限。".into(),
                String::new(),
            );
        }
        return (
            "solo".into(),
            "当前没有可用模型：先添加模型，才能开启同一模型多视角。".into(),
            "team_shared".into(),
        );
    }
    if distinct >= 2 {
        if want_team {
            (
                "team".into(),
                format!(
                    "已显式开启团队模式：检测到 {} 个不同的可用模型路由（provider+model 去重）",
                    distinct
                ),
                String::new(),
            )
        } else {
            (
                "solo".into(),
                format!(
                    "检测到 {} 个不同模型路由；默认保持单模型个人模式，在「助手」里显式开启后才进入团队模式",
                    distinct
                ),
                String::new(),
            )
        }
    } else if want_team {
        (
            "solo".into(),
            format!(
                "可用不同模型路由只剩 {} 个（团队模式需 ≥2 个不同模型），已自动降级为单模型个人模式",
                distinct
            ),
            "team".into(),
        )
    } else if distinct == 1 {
        (
            "solo".into(),
            "只配置了 1 个可用模型：单模型个人模式（不假装多角色）；如需多视角可开启“同一模型多视角”。".into(),
            String::new(),
        )
    } else {
        (
            "solo".into(),
            "当前没有可用的不同模型路由：单模型个人模式（先完成首启向导或配置模型）".into(),
            String::new(),
        )
    }
}

/// 现有队员解析后的模型分组：用于识别「同一模型多角色」。
/// 返回 `(groups, shared_model, agents_with_model)`。
fn role_models(routes: &[Route]) -> (Vec<Json>, bool, usize) {
    let c = match crate::team::repo::open() {
        Ok(c) => c,
        Err(_) => return (Vec::new(), false, 0),
    };
    let project = crate::team::repo::project_slug();
    let agents = crate::team::repo::agents(&c, &project).unwrap_or_default();
    let enabled: Vec<&Route> = routes.iter().filter(|r| r.enabled).collect();
    let mut groups: BTreeMap<String, (String, String, Vec<String>)> = BTreeMap::new();
    let mut with_model = 0usize;
    for a in &agents {
        let rid = js_num(a, "model_route_id") as i64;
        let picked = if rid > 0 {
            enabled.iter().find(|r| r.id == rid).copied()
        } else {
            enabled.first().copied()
        };
        let r = match picked {
            Some(r) => r,
            None => continue,
        };
        with_model += 1;
        let key = model_key(r);
        let e = groups
            .entry(key)
            .or_insert_with(|| (js_str(a, "role_title"), r.model.clone(), Vec::new()));
        e.2.push(js_str(a, "name"));
    }
    let shared = groups.values().any(|(_, _, names)| names.len() > 1);
    let list: Vec<Json> = groups
        .into_iter()
        .map(|(key, (role, model, names))| {
            let mut o = Json::obj();
            o.set("key", Json::Str(key));
            o.set("model", Json::Str(model));
            o.set("role_title", Json::Str(role));
            o.set(
                "names",
                Json::Arr(names.into_iter().map(Json::Str).collect()),
            );
            o.set("shared", Json::Bool(false));
            o
        })
        .collect();
    (list, shared, with_model)
}

fn token_today(cfgv: &Json) -> Json {
    let now = crate::team::now_ts();
    let (y, m, d, _, _, _) = crate::team::local_parts(now);
    let day_start = crate::team::ts_from_local(y, m, d, 0, 0, 0);
    let limit = cfg_num(cfgv, "token_daily_limit", 0.0);
    let mut tokens = 0.0f64;
    let mut calls = 0.0f64;
    let mut by_model: Vec<Json> = Vec::new();
    if let Ok(c) = crate::db::Conn::open() {
        let ds = day_start.to_string();
        if let Ok(rows) = c.query(
            "SELECT COALESCE(SUM(total),0), COUNT(*) FROM token_usage WHERE ts >= ?;",
            &[Some(ds.as_str())],
        ) {
            if let Some(r) = rows.first() {
                tokens = r.get(0).and_then(|x| x.clone()).and_then(|v| v.parse().ok()).unwrap_or(0.0);
                calls = r.get(1).and_then(|x| x.clone()).and_then(|v| v.parse().ok()).unwrap_or(0.0);
            }
        }
        if let Ok(rows) = c.query(
            "SELECT model, COALESCE(SUM(total),0), COUNT(*) FROM token_usage WHERE ts >= ? GROUP BY model ORDER BY SUM(total) DESC LIMIT 8;",
            &[Some(ds.as_str())],
        ) {
            for r in rows {
                let model = r.get(0).and_then(|x| x.clone()).unwrap_or_default();
                let tt = r.get(1).and_then(|x| x.clone()).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
                let cc = r.get(2).and_then(|x| x.clone()).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
                let mut o = Json::obj();
                o.set("model", Json::Str(if model.is_empty() { "未记录".into() } else { model }));
                o.set("tokens", Json::Num(tt));
                o.set("calls", Json::Num(cc));
                by_model.push(o);
            }
        }
    }
    let mut out = Json::obj();
    out.set("day", Json::Str(crate::team::day_key(now)));
    out.set("today_tokens", Json::Num(tokens));
    out.set("today_calls", Json::Num(calls));
    out.set("by_model", Json::Arr(by_model));
    out.set("token_daily_limit", Json::Num(limit));
    out.set("limit_exceeded", Json::Bool(limit > 0.0 && tokens >= limit));
    out.set(
        "note",
        Json::Str(if limit > 0.0 {
            format!("今日已用 {:.0} / 预算 {:.0} tokens", tokens, limit)
        } else {
            format!(
                "今日已用 {:.0} tokens（未设预算上限，可在 config/assistant.json 设 token_daily_limit）",
                tokens
            )
        }),
    );
    out
}

fn item(id: &str, title: &str, status: &str, detail: &str) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.into()));
    o.set("title", Json::Str(title.into()));
    o.set("status", Json::Str(status.into()));
    o.set("detail", Json::Str(detail.into()));
    o.set("source", Json::Str("deterministic_checklist".into()));
    o
}

/// solo 下的确定性评审清单：门禁结果 + 运行记录 + 模板自检项（不生成专家意见）。
pub fn checklist(root: &Path) -> Vec<Json> {
    let mut out: Vec<Json> = Vec::new();
    let gates = triggers::scan_gates(root);
    let failed: Vec<&Json> = gates
        .iter()
        .filter(|g| js_str(g, "status") == "fail" || g.get("pass").and_then(|x| x.as_bool()) == Some(false))
        .collect();
    if gates.is_empty() {
        out.push(item(
            "gates",
            "门禁检查",
            "unknown",
            "还没有门禁报告：先跑一次验证 / 交付链",
        ));
    } else if failed.is_empty() {
        out.push(item(
            "gates",
            "门禁检查",
            "pass",
            &format!("已扫描 {} 道门禁，无未通过项", gates.len()),
        ));
    } else {
        for g in failed.iter().take(4) {
            let id = js_str(g, "id");
            let detail = g
                .get("violations")
                .and_then(|x| x.as_arr())
                .and_then(|a| a.first())
                .map(|v| {
                    v.as_str()
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| v.to_compact())
                })
                .unwrap_or_else(|| "查看门禁报告".to_string());
            out.push(item(
                &format!("gate_{}", id),
                &format!("门禁 {} 未通过", id),
                "fail",
                &crate::team::truncate_chars(&detail, 160),
            ));
        }
    }
    let tasks = triggers::scan_tasks(root);
    match tasks.first() {
        Some(t) => {
            let code = js_num(t, "exit_code") as i64;
            let bad = code != 0 || js_num(t, "fail_count") > 0.0;
            out.push(item(
                "last_run",
                "最近一次运行",
                if bad { "fail" } else { "pass" },
                &format!(
                    "run={} exit={} {}",
                    js_str(t, "run"),
                    code,
                    crate::team::truncate_chars(&js_str(t, "note"), 120)
                ),
            ));
        }
        None => out.push(item("last_run", "最近一次运行", "unknown", "还没有运行记录")),
    }
    out.push(item(
        "acceptance",
        "需求与验收标准",
        "todo",
        "用一句话写清目标与可验证的验收标准（模板清单，不依赖模型）",
    ));
    out.push(item(
        "evidence",
        "证据与产物",
        "todo",
        "确认关键数字都有报告/文件出处，详细文档 doc_path 可打开",
    ));
    out.push(item(
        "approval",
        "写/执行确认",
        "pass",
        "写与执行类操作仍需你在确认闸门点批准",
    ));
    out
}

/// 评估当前模式；`persist=true` 时写回状态缓存，并在 team→solo 降级瞬间发通知/收件箱提示。
pub fn eval(root: &Path, persist: bool) -> Result<Json, ToolError> {
    let cfgv = cfg(root);
    let routes = crate::store::list_routes(false)
        .map_err(|e| err("db", crate::db::public_storage_error(&e)))?;
    let stats = compute_stats(&routes);
    let distinct = js_num(&stats, "distinct") as usize;
    let state = state::load(root);
    let pref = {
        let p = js_str(&state, "mode_pref");
        if p == "team" || p == "team_shared" { p } else { "solo".to_string() }
    };
    let (effective, reason, downgraded_from) = resolve_mode(&pref, distinct);
    let (role_models, mut shared_model, agents_with_model) = role_models(&routes);
    if effective == "team_shared" {
        shared_model = true;
    }
    let budget = token_today(&cfgv);
    let mode_cache = state.get("mode").cloned().unwrap_or_else(Json::obj);
    let now = crate::team::now_ts();
    let mut downgraded_at = js_num(&mode_cache, "downgraded_at");
    let mut downgrade_reason = js_str(&mode_cache, "downgrade_reason");
    if !downgraded_from.is_empty() {
        if downgrade_reason.is_empty() {
            downgrade_reason = reason.clone();
        }
        if downgraded_at <= 0.0 {
            downgraded_at = now;
        }
    } else {
        downgraded_at = 0.0;
        downgrade_reason = String::new();
    }
    let is_downgraded = !downgraded_from.is_empty();
    let shared_note = if effective == "team_shared" {
        "所有角色共用同一模型（同模型多视角，不是多个独立模型）"
    } else if effective == "team" && shared_model {
        "同一模型多角色（仅结构化视角，增益有限）"
    } else {
        ""
    };
    let label = match effective.as_str() {
        "team" => "团队模式",
        "team_shared" => "团队模式（同模型多视角）",
        _ => "单模型个人模式",
    };

    if persist {
        let prev_effective = js_str(&mode_cache, "last_effective");
        let newly_down =
            downgraded_from == "team" && effective == "solo" && prev_effective == "team";
        let reason_c = reason.clone();
        let eff_c = effective.clone();
        let pref_c = pref.clone();
        let df_c = downgraded_from.clone();
        let dr_c = downgrade_reason.clone();
        let shared_c = shared_note.to_string();
        let confirmed = js_bool(&mode_cache, "shared_confirmed");
        let _ = state::update(root, |s| {
            s.set("mode_pref", Json::Str(pref_c.clone()));
            let mut m = Json::obj();
            m.set("pref", Json::Str(pref_c));
            m.set("effective", Json::Str(eff_c.clone()));
            m.set("last_effective", Json::Str(eff_c));
            m.set("reason", Json::Str(reason_c));
            m.set("downgraded_from", Json::Str(df_c));
            m.set("downgraded_at", Json::Num(downgraded_at));
            m.set("downgrade_reason", Json::Str(dr_c));
            m.set("shared_confirmed", Json::Bool(confirmed));
            m.set("shared_note", Json::Str(shared_c));
            m.set("updated_at", Json::Num(now));
            s.set("mode", m);
        })?;
        if newly_down {
            let key = format!("mode:downgrade:{}", (now / 300.0) as i64);
            let _ = yuheng_daemon::notify::add(
                root,
                "system",
                "团队模式已自动降级",
                &reason,
                "可用不同模型路由不足 2 个；历史记录保留。补回 ≥2 个不同模型后，可在「助手」里重新开启团队模式。",
                "#assistant",
                "high",
                &key,
            );
            let mut it = Json::obj();
            it.set("id", Json::Str(crate::team::gen_id("inb")));
            it.set("at", Json::Num(now));
            it.set("at_iso", Json::Str(crate::team::iso_local(now)));
            it.set("kind", Json::Str("mode_downgrade".into()));
            it.set("title", Json::Str("团队模式已自动降级".into()));
            it.set("headline", Json::Str(crate::team::truncate_chars(&reason, 80)));
            it.set("body", Json::Str(reason.clone()));
            it.set("via", Json::Str("in_app".into()));
            it.set("note", Json::Str("可用不同模型路由不足 2 个".into()));
            let _ = push_inbox(root, it);
        }
    }

    let mut out = Json::obj();
    out.set("schema", Json::Str("assistant.mode@1".into()));
    out.set("effective", Json::Str(effective.clone()));
    out.set("pref", Json::Str(pref.clone()));
    out.set("label", Json::Str(label.into()));
    out.set("reason", Json::Str(reason.clone()));
    out.set("downgraded", Json::Bool(is_downgraded));
    out.set("downgraded_from", Json::Str(downgraded_from));
    out.set("downgraded_at", Json::Num(downgraded_at));
    out.set("downgrade_reason", Json::Str(downgrade_reason));
    out.set("stats", stats);
    out.set("shared_model", Json::Bool(shared_model));
    out.set("shared_model_note", Json::Str(shared_note.into()));
    out.set("agents_with_model", Json::Num(agents_with_model as f64));
    out.set("role_models", Json::Arr(role_models));
    out.set("budget", budget);
    out.set("solo_checklist", Json::Arr(checklist(root)));
    out.set("updated_at", Json::Num(now));
    Ok(out)
}

pub fn set_mode(root: &Path, args: &std::collections::HashMap<String, String>) -> Result<Json, ToolError> {
    let want = arg(args, "mode").to_ascii_lowercase();
    if want != "solo" && want != "team" && want != "team_shared" {
        return Err(err("usage", "mode 只能是 solo / team / team_shared"));
    }
    let state = state::load(root);
    let prev = {
        let p = js_str(&state, "mode_pref");
        if p == "team" || p == "team_shared" { p } else { "solo".to_string() }
    };
    // 所有 set 最终都会 eval；先显式查询，确保 DB 故障不会被误报成“模型不足”。
    let routes = crate::store::list_routes(false)
        .map_err(|e| err("db", crate::db::public_storage_error(&e)))?;
    if want == "team" || want == "team_shared" {
        let stats = compute_stats(&routes);
        let distinct = js_num(&stats, "distinct") as usize;
        let confirm_shared = flag(args, "confirm_shared");
        if want == "team" {
            if distinct < 2 {
                return Err(err(
                    "mode_unavailable",
                    format!(
                        "只有 {} 个可用不同模型路由（provider+model 去重）；至少需要 2 个不同模型才能开启团队模式。若只有 1 个模型，可改用“同一模型多视角”。",
                        distinct
                    ),
                ));
            }
            let (_rm, shared, _n) = role_models(&routes);
            if shared && !confirm_shared {
                return Err(err(
                    "shared_model_confirm",
                    "当前队员解析后都落在同一个模型上（同一模型多角色，仅结构化视角、增益有限）。若仍要开启，请确认后带 confirm_shared=1 重试。",
                ));
            }
        } else {
            if distinct < 1 {
                return Err(err(
                    "mode_unavailable",
                    "当前没有可用模型：先添加并启用至少 1 个模型，才能开启“同一模型多视角”。",
                ));
            }
            if !confirm_shared {
                return Err(err(
                    "shared_model_confirm",
                    "“同一模型多视角”会让所有角色共用同一个模型，能力有限、不是多个独立模型。若仍要开启，请确认后带 confirm_shared=1 重试。",
                ));
            }
        }
        let mut st = state;
        let mut m = st.get("mode").cloned().unwrap_or_else(Json::obj);
        m.set("shared_confirmed", Json::Bool(confirm_shared));
        st.set("mode", m);
        st.set("mode_pref", Json::Str(want.clone()));
        state::save(root, &st)?;
    } else {
        let mut st = state;
        st.set("mode_pref", Json::Str("solo".into()));
        state::save(root, &st)?;
    }
    audit(
        root,
        "assistant.mode.set",
        &[
            ("mode", Json::Str(want.clone())),
            ("previous", Json::Str(prev.clone())),
        ],
    );
    let mut out = eval(root, true)?;
    out.set("changed", Json::Bool(true));
    out.set("previous_pref", Json::Str(prev));
    Ok(out)
}

pub fn mode_tool(root: &Path, args: &std::collections::HashMap<String, String>) -> Result<Json, ToolError> {
    let action = arg(args, "action").to_ascii_lowercase();
    if action == "set" || (action.is_empty() && !arg(args, "mode").is_empty()) {
        return set_mode(root, args);
    }
    match action.as_str() {
        "" | "get" | "status" => eval(root, true),
        other => Err(err(
            "usage",
            format!("未知 action：{}（get / set；set 需 mode=solo|team）", other),
        )),
    }
}

/// 当前生效模式（无副作用）：team 工具守门用。
pub fn effective(root: &Path) -> Result<String, ToolError> {
    let st = state::load(root);
    let p = js_str(&st, "mode_pref");
    let pref = if p == "team" || p == "team_shared" { p } else { "solo".to_string() };
    let routes = crate::store::list_routes(false)
        .map_err(|e| err("db", crate::db::public_storage_error(&e)))?;
    let stats = compute_stats(&routes);
    Ok(resolve_mode(&pref, js_num(&stats, "distinct") as usize).0)
}

/// 团队协作类工具（仅拦截会发送消息/派任务/写信箱/产生决定的执行类工具；
/// 团队状态、成员、信箱、决定池、任务与统计等只读接口始终可浏览）。
pub fn is_team_tool(name: &str) -> bool {
    matches!(
        name,
        "team.agent.hire"
            | "team.slot.assign"
            | "plan.cycle"
            | "opinion.collect"
            | "opinion.submit"
            | "opinion.close"
            | "meeting.open"
            | "meeting.speak"
            | "meeting.close"
            | "decision.create"
            | "decision.decide"
            | "msg.send"
            | "msg.ask"
            | "mailbox.claim"
            | "mailbox.done"
            | "mailbox.nudge"
            | "mailbox.requeue"
            | "mailbox.retire"
    ) || name.starts_with("team.agent.")
        || name.starts_with("team.slot.")
        || name.starts_with("mailbox.")
}

pub fn guard_tool(root: &Path, name: &str) -> Result<(), ToolError> {
    if !is_team_tool(name) {
        return Ok(());
    }
    let mode = effective(root)?;
    if mode == "team" || mode == "team_shared" {
        return Ok(());
    }
    let routes = crate::store::list_routes(false)
        .map_err(|e| err("db", crate::db::public_storage_error(&e)))?;
    let missing = compute_stats(&routes).get("distinct").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
    let mut details = Json::obj();
    details.set("code", Json::Str("team_readonly".into()));
    details.set("missing_models", Json::Num(if missing >= 2 { 0.0 } else { (2 - missing) as f64 }));
    details.set("hint", Json::Str("添加模型，或在「助手」开启“同一模型多视角”（需确认）".into()));
    Err(err(
        "team_readonly",
        format!(
            "当前为只读模式（{} 个可用模型）：{} 属于执行类团队操作，暂不可用；团队历史、成员、信箱、决定池与统计仍可查看。添加模型或开启“同一模型多视角”后再试。",
            missing, name
        ),
    )
    .with_details(details))
}

#[allow(dead_code)]
pub fn mode_snapshot(root: &Path) -> Json {
    eval(root, false).unwrap_or_else(|_| Json::obj())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use std::path::PathBuf;

    fn route(id: i64, base: &str, model: &str, enabled: bool, status: &str) -> Route {
        Route {
            id,
            label: format!("r{}", id),
            base_url: base.into(),
            api_key: String::new(),
            model: model.into(),
            priority: id,
            enabled,
            timeout_s: 30,
            last_status: status.into(),
            last_error: String::new(),
            last_ok_at: 0.0,
            fail_count: 0,
            ..Route::default()
        }
    }

    #[test]
    fn stats_dedupe_by_provider_model_and_health() {
        let routes = vec![
            route(1, "https://api.deepseek.com/v1", "deepseek-chat", true, "ok"),
            // 同 provider+model 不同 label / 尾斜杠 → 去重为 1
            route(2, "https://api.deepseek.com/v1/", "DeepSeek-Chat", true, "idle"),
            // 同一本地模型换端口仍算同一模型（base_url 只用于连接）
            route(3, "http://127.0.0.1:8090/v1", "qwen2.5-coder", true, "ok"),
            route(4, "http://127.0.0.1:8091/v1", "qwen2.5-coder", true, "ok"),
            // 失败态不计入可用
            route(5, "https://ark.cn-beijing.volces.com/api/v3", "doubao-pro", true, "fail"),
            // 停用不计入
            route(6, "https://api.openai.com/v1", "gpt-4o", false, "ok"),
        ];
        let st = compute_stats(&routes);
        assert_eq!(js_num(&st, "routes_total"), 6.0);
        assert_eq!(js_num(&st, "routes_enabled"), 5.0);
        assert_eq!(js_num(&st, "routes_usable"), 4.0);
        assert_eq!(js_num(&st, "distinct"), 2.0);
        assert_eq!(st.get("enough_for_team").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(st.get("failed").and_then(|x| x.as_arr()).map(|a| a.len()), Some(1));
    }

    #[test]
    fn team_shared_requires_one_model_and_explicit_confirm() {
        let env = tmp("team-shared");
        let root = &env.root;
        let mut a = std::collections::HashMap::new();
        a.insert("mode".into(), "team_shared".into());
        // 零模型不允许进入任何执行模式
        assert_eq!(set_mode(root, &a).unwrap_err().code, "mode_unavailable");
        crate::store::add_route("A", "http://127.0.0.1:8090/v1", "", "qwen2.5-coder", Some(1), None).unwrap();
        // 单模型未确认 → 要求确认
        assert_eq!(set_mode(root, &a).unwrap_err().code, "shared_model_confirm");
        a.insert("confirm_shared".into(), "1".into());
        let ok = set_mode(root, &a).unwrap();
        assert_eq!(js_str(&ok, "effective"), "team_shared");
        assert_eq!(ok.get("shared_model").and_then(|x| x.as_bool()), Some(true));
        assert!(js_str(&ok, "shared_model_note").contains("同一模型"));
        // team_shared 允许执行类团队工具（受预算限制）
        assert!(guard_tool(root, "msg.send").is_ok());
        // 零模型时 team_shared 也会降级为 solo 并拒绝执行
        crate::store::delete_route(crate::store::list_routes(false).unwrap()[0].id).unwrap();
        assert_eq!(eval(root, false).unwrap().get("effective").and_then(|x| x.as_str()), Some("solo"));
        assert_eq!(guard_tool(root, "msg.send").unwrap_err().code, "team_readonly");
    }

    #[test]
    fn resolve_mode_rules() {
        let (e, r, d) = resolve_mode("solo", 1);
        assert_eq!(e, "solo");
        assert!(r.contains("1 个可用模型"));
        assert_eq!(d, "");
        let (e, _, d) = resolve_mode("team", 1);
        assert_eq!(e, "solo");
        assert_eq!(d, "team");
        let (e, r, _) = resolve_mode("solo", 2);
        assert_eq!(e, "solo");
        assert!(r.contains("默认保持单模型个人模式"));
        let (e, _, d) = resolve_mode("team", 2);
        assert_eq!(e, "team");
        assert_eq!(d, "");
        let (e, _, _) = resolve_mode("solo", 0);
        assert_eq!(e, "solo");
    }

    struct TmpDb {
        root: PathBuf,
        #[allow(dead_code)]
        guard: db::TestDbGuard,
    }
    fn tmp(tag: &str) -> TmpDb {
        let guard = db::TestDbGuard::new(tag);
        let root = guard.dir().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        TmpDb { root, guard }
    }

    #[test]
    fn set_team_requires_two_models_and_degrades_when_one_disabled() {
        let env = tmp("mode");
        let root = &env.root;
        // 只配 1 个模型 → 强制 solo，开启 team 被拒
        let r1 = crate::store::add_route("A", "https://api.deepseek.com/v1", "", "deepseek-chat", Some(1), None).unwrap();
        let mut a = std::collections::HashMap::new();
        a.insert("mode".into(), "team".into());
        let e = set_mode(root, &a).unwrap_err();
        assert_eq!(e.code, "mode_unavailable");
        let m = eval(root, false).unwrap();
        assert_eq!(js_str(&m, "effective"), "solo");
        // 配第 2 个不同模型 → 默认仍 solo，显式开启才 team
        let r2 = crate::store::add_route("B", "https://ark.cn-beijing.volces.com/api/v3", "", "doubao-pro", Some(2), None).unwrap();
        let m2 = eval(root, false).unwrap();
        assert_eq!(js_str(&m2, "effective"), "solo");
        assert_eq!(js_num(m2.get("stats").unwrap(), "distinct"), 2.0);
        let m3 = set_mode(root, &a).unwrap();
        assert_eq!(js_str(&m3, "effective"), "team");
        assert_eq!(m3.get("changed").and_then(|x| x.as_bool()), Some(true));
        // 停用一个路由 → 自动降级为 solo 并写明原因
        crate::store::update_route(r2.id, None, None, None, None, None, Some(false), None).unwrap();
        let m4 = eval(root, true).unwrap();
        assert_eq!(js_str(&m4, "effective"), "solo");
        assert_eq!(m4.get("downgraded").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(js_str(&m4, "downgraded_from"), "team");
        assert!(js_str(&m4, "downgrade_reason").contains("自动降级"));
        // 通知中心有降级提示
        let (entries, _) = yuheng_daemon::notify::list(root, 10, false);
        assert!(entries.iter().any(|n| js_str(n, "title").contains("自动降级")));
        let _ = r1;
    }

    #[test]
    fn db_failure_is_reported_instead_of_model_shortage() {
        let env = tmp("db-down");
        let bad = env.guard.dir().join("db-is-a-directory");
        std::fs::create_dir_all(&bad).unwrap();
        db::set_test_db(Some(bad));

        let eval_error = eval(&env.root, false).unwrap_err();
        assert_eq!(eval_error.code, "db");
        let mut args = std::collections::HashMap::new();
        args.insert("mode".into(), "team".into());
        assert_eq!(set_mode(&env.root, &args).unwrap_err().code, "db");
        args.insert("mode".into(), "solo".into());
        assert_eq!(set_mode(&env.root, &args).unwrap_err().code, "db");
        assert_eq!(effective(&env.root).unwrap_err().code, "db");
        assert_eq!(guard_tool(&env.root, "msg.send").unwrap_err().code, "db");
    }

    #[test]
    fn shared_model_roles_need_confirm_and_are_annotated() {
        let env = tmp("shared");
        let root = &env.root;
        crate::store::add_route("A", "https://api.deepseek.com/v1", "", "deepseek-chat", Some(1), None).unwrap();
        crate::store::add_route("B", "https://ark.cn-beijing.volces.com/api/v3", "", "doubao-pro", Some(2), None).unwrap();
        // 两个队员都未绑定路由（model_route_id=0）→ 都解析到默认路由 A → 同一模型多角色
        {
            let c = crate::team::repo::open().unwrap();
            let p = crate::team::repo::project_slug();
            crate::team::repo::insert_agent(&c, &p, "a1", "甲", "搜索", "owner", "", 0, "{}").unwrap();
            crate::team::repo::insert_agent(&c, &p, "a2", "乙", "核对", "owner", "", 0, "{}").unwrap();
        }
        let mut a = std::collections::HashMap::new();
        a.insert("mode".into(), "team".into());
        let e = set_mode(root, &a).unwrap_err();
        assert_eq!(e.code, "shared_model_confirm");
        assert!(e.message.contains("同一模型多角色"));
        a.insert("confirm_shared".into(), "1".into());
        let ok = set_mode(root, &a).unwrap();
        assert_eq!(js_str(&ok, "effective"), "team");
        assert_eq!(ok.get("shared_model").and_then(|x| x.as_bool()), Some(true));
        assert!(js_str(&ok, "shared_model_note").contains("同一模型多角色"));
    }

    #[test]
    fn solo_guard_blocks_team_tools_with_clear_message() {
        let env = tmp("guard");
        let root = &env.root;
        assert!(is_team_tool("msg.send"));
        assert!(!is_team_tool("team.state"));
        assert!(!is_team_tool("assistant.suggest"));
        assert!(!is_team_tool("plan.result"), "只读团队接口不应被 solo 守卫拦截");
        let e = guard_tool(root, "msg.send").unwrap_err();
        assert_eq!(e.code, "team_readonly");
        assert!(e.message.contains("只读模式"));
        let d = e.details.as_ref().unwrap();
        assert_eq!(d.get("code").and_then(|x| x.as_str()), Some("team_readonly"));
        assert_eq!(d.get("missing_models").and_then(|x| x.as_f64()), Some(2.0));
        // 两个不同模型 + 显式开启 team → 放行
        crate::store::add_route("A", "https://api.deepseek.com/v1", "", "deepseek-chat", Some(1), None).unwrap();
        crate::store::add_route("B", "https://ark.cn-beijing.volces.com/api/v3", "", "doubao-pro", Some(2), None).unwrap();
        let mut a = std::collections::HashMap::new();
        a.insert("mode".into(), "team".into());
        set_mode(root, &a).unwrap();
        assert!(guard_tool(root, "msg.send").is_ok());
    }
}
