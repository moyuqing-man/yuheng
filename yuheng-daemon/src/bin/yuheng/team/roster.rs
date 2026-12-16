//! 身份与岗位：招聘、取名、头像、调岗。
//!
//! 取名优先用模型自取（PLAN_v1 §6.2），模型不可用时退回词表，
//! 并把 `name_source` 标成 `fallback`，方便前端与统计区分来源。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::db::Conn;
use yuheng_daemon::json::Json;

use crate::team::{self, identity, repo};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

/// 岗位先验词表：模型不可用时的确定性回退。
fn name_pool(slot: &str) -> &'static [&'static str] {
    match slot {
        "planner" => &["墨丘", "知微", "执衡"],
        "search" => &["寻真", "索隐", "拾遗"],
        "verify" => &["校书", "验之", "对账"],
        "build" => &["匠石", "成器", "夯土"],
        "model" => &["构形", "拟态", "量天"],
        "doc" => &["述之", "裁云", "辑要"],
        _ => &["新员", "助手"],
    }
}

fn used_names(list: &[Json]) -> Vec<String> {
    list.iter()
        .filter_map(|a| a.get("name").and_then(|x| x.as_str()).map(|s| s.to_string()))
        .collect()
}

fn pick_name(slot: &str, taken: &[String]) -> String {
    for n in name_pool(slot) {
        if !taken.iter().any(|t| t == n) {
            return n.to_string();
        }
    }
    let base = name_pool(slot).first().copied().unwrap_or("新员");
    let mut i = 2;
    loop {
        let cand = format!("{}{}", base, i);
        if !taken.iter().any(|t| t == &cand) {
            return cand;
        }
        i += 1;
    }
}

/// 确定性头像：同一 agent 永远得到同一张图，不联网、不下载。
fn avatar_svg(seed: u64) -> String {
    let h1 = seed % 360;
    let h2 = (seed / 7) % 360;
    let style = (seed / 11) % 3;
    let inner = match style {
        0 => format!(
            r#"<circle cx="48" cy="48" r="24" fill="hsl({},58%,58%)"/><circle cx="48" cy="48" r="11" fill="hsl({},65%,86%)"/>"#,
            h2, h1
        ),
        1 => format!(
            r#"<rect x="26" y="26" width="44" height="44" rx="12" fill="hsl({},58%,56%)"/><rect x="38" y="38" width="20" height="20" rx="6" fill="hsl({},65%,88%)"/>"#,
            h2, h1
        ),
        _ => format!(
            r#"<ellipse cx="48" cy="36" rx="16" ry="20" fill="hsl({},58%,58%)"/><ellipse cx="34" cy="58" rx="14" ry="16" fill="hsl({},52%,66%)"/><ellipse cx="62" cy="58" rx="14" ry="16" fill="hsl({},62%,74%)"/>"#,
            h2,
            (h2 + 40) % 360,
            (h2 + 80) % 360
        ),
    };
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 96 96" width="96" height="96">
<rect width="96" height="96" rx="24" fill="hsl({},60%,92%)"/>
{}
</svg>
"#,
        h1, inner
    )
}

fn write_avatar(root: &Path, agent_id: &str) -> Result<String, ToolError> {
    let dir = team::team_dir(root).join("avatars");
    fs::create_dir_all(&dir).map_err(|e| err("io", e.to_string()))?;
    let rel = format!("avatars/{}.svg", team::safe_seg(agent_id));
    let path = team::team_dir(root).join(&rel);
    if !path.is_file() {
        let svg = avatar_svg(team::seed_of(agent_id));
        fs::write(&path, svg).map_err(|e| err("io", e.to_string()))?;
    }
    Ok(format!(".yuheng/team/{}", rel))
}

fn new_agent_id(c: &Conn, project: &str) -> Result<String, ToolError> {
    for _ in 0..64 {
        let id = format!("agent_{:06x}", team::seed_of(&team::gen_id("n")) & 0xffffff);
        if repo::agent(c, project, &id)?.is_none() {
            return Ok(id);
        }
    }
    Err(err("id", "生成 agent_id 失败"))
}

/// 招聘一个 agent 并直接上岗。`name` 为空时走词表回退。
pub fn hire_with(
    root: &Path,
    c: &Conn,
    project: &str,
    slot: &str,
    name: &str,
    model_route_id: i64,
) -> Result<Json, ToolError> {
    if !repo::slot_exists(c, slot)? {
        return Err(err("slot", format!("没有这个岗位: {}", slot)));
    }
    let existing = repo::agents(c, project)?;
    let taken = used_names(&existing);
    let (final_name, source) = if name.trim().is_empty() {
        (pick_name(slot, &taken), "fallback")
    } else {
        (team::truncate_chars(name.trim(), 4), "owner")
    };
    if taken.iter().any(|t| t == &final_name) {
        return Err(err("duplicate_name", format!("昵称已被占用: {}", final_name)));
    }
    let agent_id = new_agent_id(c, project)?;
    let avatar = write_avatar(root, &agent_id)?;
    let need_rows = c
        .query(
            "SELECT need,title FROM team_slots WHERE slot_key=? LIMIT 1;",
            &[Some(slot)],
        )
        .map_err(|e| err("db", e))?;
    let caps = need_rows
        .first()
        .map(|r| r[0].clone().unwrap_or_else(|| "{}".to_string()))
        .unwrap_or_else(|| "{}".to_string());
    let title = repo::slot_title(c, slot)?;

    repo::insert_agent(
        c,
        project,
        &agent_id,
        &final_name,
        &title,
        source,
        &avatar,
        model_route_id,
        &caps,
    )?;
    repo::assign_slot(c, project, &agent_id, slot, "入职")?;

    crate::audit::log(
        root,
        "team.agent.hire",
        &[
            ("agent", Json::Str(agent_id.clone())),
            ("slot", Json::Str(slot.to_string())),
            ("name", Json::Str(final_name.clone())),
            ("source", Json::Str(source.to_string())),
        ],
    );
    repo::agent(c, project, &agent_id)?.ok_or_else(|| err("db", "写入后读不到 agent"))
}

/// 保证团队里有一个主策划：没有就招一个，返回 agent_id。
pub fn ensure_planner(root: &Path) -> Result<String, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    if let Some(a) = repo::agent_by_slot(&c, &project, "planner")? {
        return Ok(a
            .get("agent_id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string());
    }
    let a = hire_with(root, &c, &project, "planner", "", 0)?;
    Ok(a.get("agent_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string())
}

pub fn agent_hire(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let slot = args
        .get("slot")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 slot"))?;
    let name = args.get("name").map(|s| s.as_str()).unwrap_or("");
    let route: i64 = args
        .get("model_route_id")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let c = repo::open()?;
    let project = repo::project_slug();
    let a = hire_with(root, &c, &project, slot, name, route)?;
    let mut out = Json::obj();
    out.set("agent", a);
    out.set(
        "hint",
        Json::Str("昵称与头像已落库；如需改名或换岗，用 team.slot.assign 或前端成员卡".into()),
    );
    Ok(out)
}

pub fn slot_assign(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let agent = args
        .get("agent")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 agent"))?;
    let slot = args
        .get("slot")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 slot"))?;
    let reason = args.get("reason").map(|s| s.as_str()).unwrap_or("");
    let c = repo::open()?;
    let project = repo::project_slug();
    if !repo::slot_exists(&c, slot)? {
        return Err(err("slot", format!("没有这个岗位: {}", slot)));
    }
    if repo::agent(&c, &project, agent)?.is_none() {
        return Err(err("not_found", format!("没有这个 agent: {}", agent)));
    }
    repo::assign_slot(&c, &project, agent, slot, reason)?;
    crate::audit::log(
        root,
        "team.slot.assign",
        &[
            ("agent", Json::Str(agent.to_string())),
            ("slot", Json::Str(slot.to_string())),
            ("reason", Json::Str(reason.to_string())),
        ],
    );
    let a = repo::agent(&c, &project, agent)?.ok_or_else(|| err("db", "调岗后读不到 agent"))?;
    let mut out = Json::obj();
    out.set("agent", a);
    out.set(
        "history",
        repo::assignments(&c, &project, agent, 20)?,
    );
    Ok(out)
}

fn count_dir(p: &Path) -> f64 {
    match fs::read_dir(p) {
        Ok(rd) => rd
            .flatten()
            .filter(|e| e.path().is_file())
            .count() as f64,
        Err(_) => 0.0,
    }
}

/// 团队快照：成员、岗位、信箱积压、信封状态。
pub fn team_state(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let mut agents = repo::agents(&c, &project)?;

    let mut mail = Json::obj();
    let mut backlog = 0.0;
    for a in agents.iter_mut() {
        let id = a.get("agent_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if id.is_empty() {
            continue;
        }
        // 成员卡要展示任职履历（PLAN_v1 §18.1）
        a.set("history", repo::assignments(&c, &project, &id, 10)?);
        // PC-34 / PC-52：成员卡同时带身份卡（team.identity@1）、解析后的模型与累计用量
        if let Ok(card) = identity::card(&c, &project, &id) {
            let model = card.get("model").cloned().unwrap_or_else(Json::obj);
            a.set("model", model);
            a.set("usage", identity::usage(&c, &project, &id));
            a.set("identity", card);
        }
        let base = team::team_dir(root)
            .join("mail")
            .join(team::safe_seg(&id));
        let inbox = count_dir(&base.join("inbox"));
        let processing = count_dir(&base.join("processing"));
        let done = count_dir(&base.join("done"));
        let dead = count_dir(&base.join("dead"));
        backlog += inbox;
        let mut m = Json::obj();
        m.set("inbox", Json::Num(inbox));
        m.set("processing", Json::Num(processing));
        m.set("done", Json::Num(done));
        m.set("dead", Json::Num(dead));
        mail.set(&id, m);
    }

    let mut out = Json::obj();
    out.set("project", Json::Str(project.clone()));
    out.set("agents", Json::Arr(agents));
    out.set("slots", repo::slots(&c)?);
    out.set("mail", mail);
    out.set("mail_backlog", Json::Num(backlog));
    out.set("events", repo::event_status_counts(&c, &project)?);
    out.set(
        "dirs",
        Json::Obj(vec![
            (
                "events".to_string(),
                Json::Str(team::rel(root, &team::events_dir(root))),
            ),
            (
                "mail".to_string(),
                Json::Str(team::rel(root, &team::team_dir(root).join("mail"))),
            ),
        ]),
    );
    Ok(out)
}

/// `team.identity` 工具：返回指定成员的身份卡（team.identity@1，含模型解析与工具白名单）。
pub fn identity_get(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    identity::identity_get(root, args)
}
