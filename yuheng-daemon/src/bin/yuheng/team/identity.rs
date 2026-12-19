//! 团队成员身份卡 `team.identity@1`（PC-52 / PC-34）。
//!
//! 让模型真的知道「我是谁、什么岗、什么职责、什么权限、用哪个模型」：
//! 1. 身份卡由 roster 记录 + 岗位先验 + 模型路由表组装，不新增表结构；
//! 2. `model_route_id` 解析为真实模型名/provider/masked base_url，0/失效回退默认并标注；
//! 3. 工具白名单按岗位 `can_write` 收口：只读岗位拿不到任何写/执行工具；
//! 4. 写/执行类工具在成员循环里只记录为待批准动作（`proposed_actions`），不自动执行。
//!
//! 本模块不做任何「假执行」：没有可用模型时明确报错，由调用方决定是否回退规则模板。

use std::path::Path;

use yuheng_daemon::json::{self, Json};

use crate::db::Conn;
use crate::registry::{self, Safety};
use crate::store::Route;
use crate::team::{self, repo};
use crate::tools::{self, ToolError};

pub const SCHEMA: &str = "team.identity@1";

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn s(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

fn n(v: &Json, key: &str) -> f64 {
    v.get(key).and_then(|x| x.as_f64()).unwrap_or(0.0)
}

fn b(v: &Json, key: &str) -> bool {
    v.get(key).and_then(|x| x.as_bool()).unwrap_or(false)
}

fn msg(role: &str, content: &str) -> Json {
    let mut o = Json::obj();
    o.set("role", Json::Str(role.into()));
    o.set("content", Json::Str(content.into()));
    o
}

fn tool_msg(id: &str, name: &str, content: &str) -> Json {
    let mut o = msg("tool", content);
    o.set("tool_call_id", Json::Str(id.into()));
    o.set("name", Json::Str(name.into()));
    o
}

/// 岗位职责（确定性词表）。切换岗位后职责随之变化。
pub fn duties_for(slot: &str) -> &'static str {
    match slot {
        "planner" => "拆解目标、权衡取舍，把任务派给合适的队员，并对最终结果负责。",
        "search" => "检索与查证资料，给出带出处的事实与证据路径。",
        "verify" => "核对数字、单位、判据与冲突，直接指出对不上的地方。",
        "build" => "把方案落成可执行的改造步骤，给出改哪个文件、跑哪个命令。",
        "model" => "建立与修改几何与工程模型，给出可复现的参数与假设。",
        "doc" => "整理文档、说明与交付清单，保持表述与事实一致。",
        _ => "按岗位职责完成主策划交办的任务。",
    }
}

/* ------------------------------ 模型解析 ------------------------------ */

/// 绑定路由的解析结果：`bound` / `default` / `invalid` / `unbound`。
#[derive(Clone, Debug)]
pub struct ModelPick {
    pub requested_route_id: i64,
    pub status: String,
    pub note: String,
    pub route: Option<Route>,
    pub bound: bool,
}

/// `routes` 需按 priority、id 升序传入（`model_routes` 的默认顺序）。
/// - requested=0：默认路由，标注 `default`；
/// - requested>0 且启用：`bound`；
/// - requested>0 但停用/不存在：`invalid`，回退默认路由并写明 note。
pub fn resolve_model_from(routes: &[Route], requested: i64) -> ModelPick {
    let enabled: Vec<&Route> = routes.iter().filter(|r| r.enabled).collect();
    let fallback = enabled.first().copied();
    if requested <= 0 {
        let (status, note) = if fallback.is_some() {
            ("default", "未绑定路由（model_route_id=0），使用默认路由")
        } else {
            ("unbound", "未绑定路由，且当前没有可用模型")
        };
        return ModelPick {
            requested_route_id: 0,
            status: status.into(),
            note: note.into(),
            route: fallback.cloned(),
            bound: false,
        };
    }
    match routes.iter().find(|r| r.id == requested) {
        Some(r) if r.enabled => ModelPick {
            requested_route_id: requested,
            status: "bound".into(),
            note: String::new(),
            route: Some(r.clone()),
            bound: true,
        },
        Some(r) => {
            let note = if fallback.is_some() {
                format!("绑定的路由 #{}（{}）已停用，回退默认路由", requested, r.label)
            } else {
                format!(
                    "绑定的路由 #{}（{}）已停用，且当前没有可用模型",
                    requested, r.label
                )
            };
            ModelPick {
                requested_route_id: requested,
                status: "invalid".into(),
                note,
                route: fallback.cloned(),
                bound: false,
            }
        }
        None => {
            let note = if fallback.is_some() {
                format!("绑定的路由 #{} 不存在，回退默认路由", requested)
            } else {
                format!("绑定的路由 #{} 不存在，且当前没有可用模型", requested)
            };
            ModelPick {
                requested_route_id: requested,
                status: "invalid".into(),
                note,
                route: fallback.cloned(),
                bound: false,
            }
        }
    }
}

/// provider：常见厂商归一；本地回 local；其余取 host。
pub fn provider_of(base_url: &str) -> String {
    let b = base_url.trim();
    if b.is_empty() {
        return String::new();
    }
    if b.contains("127.0.0.1") || b.contains("localhost") || b.contains("[::1]") || b.contains("0.0.0.0")
    {
        return "local".to_string();
    }
    let host = b.split("://").nth(1).unwrap_or(b);
    let host = host.split('/').next().unwrap_or(host);
    let host = host.rsplit('@').next().unwrap_or(host);
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    if host.contains("volces") || host.contains("volcengine") || host.contains("ark.") {
        "volcengine".into()
    } else if host.contains("deepseek") {
        "deepseek".into()
    } else if host.contains("openai") {
        "openai".into()
    } else if host.contains("dashscope") || host.contains("aliyuncs") {
        "dashscope".into()
    } else if host.contains("anthropic") {
        "anthropic".into()
    } else if host.contains("siliconflow") {
        "siliconflow".into()
    } else if host.contains("openrouter") {
        "openrouter".into()
    } else if host.contains("moonshot") {
        "moonshot".into()
    } else if host.contains("zhipu") || host.contains("bigmodel") {
        "zhipu".into()
    } else if host.is_empty() {
        "openai_compatible".into()
    } else {
        host
    }
}

/// base_url 脱敏：去掉 userinfo/query；云端只留 scheme+host（路径打码成 `/…`），本地保留完整地址。
pub fn mask_base_url(base_url: &str) -> String {
    let b = base_url.trim().trim_end_matches('/');
    if b.is_empty() {
        return String::new();
    }
    let local = b.contains("127.0.0.1")
        || b.contains("localhost")
        || b.contains("[::1]")
        || b.contains("0.0.0.0");
    let no_q = b.split(['?', '#']).next().unwrap_or(b);
    let (scheme, rest) = match no_q.split_once("://") {
        Some((sc, r)) => (format!("{}://", sc), r.to_string()),
        None => (String::new(), no_q.to_string()),
    };
    let rest = match rest.split_once('@') {
        Some((_, right)) => format!("***@{}", right),
        None => rest,
    };
    let (host_port, path) = match rest.split_once('/') {
        Some((hp, p)) => (hp.to_string(), p.to_string()),
        None => (rest.clone(), String::new()),
    };
    if local {
        return format!(
            "{}{}{}",
            scheme,
            host_port,
            if path.is_empty() {
                String::new()
            } else {
                format!("/{}", path)
            }
        );
    }
    if path.is_empty() {
        format!("{}{}", scheme, host_port)
    } else {
        format!("{}{}/…", scheme, host_port)
    }
}

fn model_json(pick: &ModelPick) -> Json {
    let mut o = Json::obj();
    match &pick.route {
        Some(r) => {
            o.set("route_id", Json::Num(r.id as f64));
            o.set("label", Json::Str(r.label.clone()));
            o.set("model", Json::Str(r.model.clone()));
            o.set("provider", Json::Str(provider_of(&r.base_url)));
            o.set("base_url_masked", Json::Str(mask_base_url(&r.base_url)));
        }
        None => {
            o.set("route_id", Json::Num(0.0));
            o.set("label", Json::Str(String::new()));
            o.set("model", Json::Str(String::new()));
            o.set("provider", Json::Str(String::new()));
            o.set("base_url_masked", Json::Str(String::new()));
        }
    }
    o.set("requested_route_id", Json::Num(pick.requested_route_id as f64));
    o.set("bound", Json::Bool(pick.bound));
    o.set("status", Json::Str(pick.status.clone()));
    o.set("note", Json::Str(pick.note.clone()));
    o
}

/// 从传入连接读 `model_routes`（与 store 同库同表；缺表时返回空表，不报错）。
pub fn routes_on(c: &Conn) -> Vec<Route> {
    let rows = match c.query(
        "SELECT id,label,base_url,api_key,model,priority,enabled,timeout_s,last_status,last_error,last_ok_at,fail_count
         FROM model_routes ORDER BY priority ASC, id ASC;",
        &[],
    ) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for r in rows {
        let cell = |i: usize| r.get(i).and_then(|x| x.clone()).unwrap_or_default();
        let int = |i: usize| -> i64 { cell(i).parse().unwrap_or(0) };
        let flt = |i: usize| -> f64 { cell(i).parse().unwrap_or(0.0) };
        out.push(Route {
            id: int(0),
            label: cell(1),
            base_url: cell(2),
            api_key: cell(3),
            model: cell(4),
            priority: int(5),
            enabled: int(6) != 0,
            timeout_s: if int(7) == 0 { 120 } else { int(7) },
            last_status: cell(8),
            last_error: cell(9),
            last_ok_at: flt(10),
            fail_count: int(11),
            ..Route::default()
        });
    }
    out
}

/// 是否存在至少一条启用的模型路由。
pub fn any_model_available(c: &Conn) -> bool {
    routes_on(c).iter().any(|r| r.enabled)
}

/// 只看模型绑定（不组装完整身份卡）：给消息标注 / 任务记录复用。
pub fn model_of(c: &Conn, project: &str, agent_id: &str) -> Json {
    let route_id = repo::agent(c, project, agent_id)
        .ok()
        .flatten()
        .map(|a| match a.get("model_route_id").and_then(|x| x.as_f64()) {
            Some(v) => v as i64,
            None => s(&a, "model_route_id").parse::<i64>().unwrap_or(0),
        })
        .unwrap_or(0);
    let pick = resolve_model_from(&routes_on(c), route_id);
    model_json(&pick)
}

/* ------------------------------ 用量 ------------------------------ */

/// 成员累计用量：约定 `token_usage.session_name = "team:<agent_id>"`，不新增表。
pub fn usage(c: &Conn, project: &str, agent_id: &str) -> Json {
    let sess = format!("team:{}", agent_id);
    let (calls, prompt, completion, total, last_ts) = match c.query(
        "SELECT COUNT(*), COALESCE(SUM(prompt),0), COALESCE(SUM(completion),0),
                COALESCE(SUM(total),0), COALESCE(MAX(ts),0)
         FROM token_usage WHERE project_slug=? AND session_name=?;",
        &[Some(project), Some(sess.as_str())],
    ) {
        Ok(rows) => {
            let r = rows.first().cloned().unwrap_or_default();
            let num = |i: usize| -> f64 {
                r.get(i)
                    .and_then(|x| x.clone())
                    .and_then(|v| v.parse::<f64>().ok())
                    .unwrap_or(0.0)
            };
            (num(0), num(1), num(2), num(3), num(4))
        }
        Err(_) => (0.0, 0.0, 0.0, 0.0, 0.0),
    };
    let mut o = Json::obj();
    o.set("session", Json::Str(sess));
    o.set("calls", Json::Num(calls));
    o.set("tokens", Json::Num(total));
    o.set("total", Json::Num(total));
    o.set("prompt", Json::Num(prompt));
    o.set("completion", Json::Num(completion));
    o.set("last_ts", Json::Num(last_ts));
    o
}

/* ------------------------------ 工具白名单 ------------------------------ */

/// 按岗位 `can_write` 生成工具白名单（不含 agent 递归入口）。
/// 只读岗位一律只拿 `Safety::ReadOnly`；可写岗位才放行写/执行类工具。
pub fn tool_whitelist(can_write: bool) -> Vec<String> {
    registry::all()
        .iter()
        .filter(|t| t.group != "agent")
        .filter(|t| can_write || t.safety == Safety::ReadOnly)
        .map(|t| t.name.to_string())
        .collect()
}

/// 单个工具是否在该岗位白名单内。
pub fn tool_allowed(name: &str, can_write: bool) -> bool {
    match registry::find(name) {
        Some(t) if t.group != "agent" => can_write || t.safety == Safety::ReadOnly,
        _ => false,
    }
}

/* ------------------------------ 身份卡 ------------------------------ */

fn output_contract() -> Json {
    let mut oc = Json::obj();
    oc.set("schema", Json::Str("opinion.card@1".into()));
    oc.set("headline_max_chars", Json::Num(40.0));
    oc.set("doc_path_required", Json::Bool(true));
    oc.set(
        "fields",
        Json::Arr(vec![
            Json::Str("headline".into()),
            Json::Str("recommendation".into()),
            Json::Str("alternatives".into()),
            Json::Str("doc_path".into()),
            Json::Str("need_user".into()),
        ]),
    );
    oc.set(
        "note",
        Json::Str(
            "一句话结论 ≤40 字 + 推荐路线 + 备选/代价 + 详细文档 doc_path（必填）+ 是否需用户拍板"
                .into(),
        ),
    );
    oc
}

/// 由身份卡生成系统提示：必须包含 姓名 + 岗位 + 职责 + 权限 + 模型状态 + 工具白名单 + 输出契约。
pub fn system_prompt(card: &Json) -> String {
    let name = s(card, "name");
    let role = s(card, "role_title");
    let slot = s(card, "slot_key");
    let duties = s(card, "duties");
    let can_write = b(card, "can_write");
    let model = card.get("model").cloned().unwrap_or_else(Json::obj);
    let m_status = s(&model, "status");
    let m_label = s(&model, "label");
    let m_model = s(&model, "model");
    let m_provider = s(&model, "provider");
    let m_route = n(&model, "route_id") as i64;
    let m_req = n(&model, "requested_route_id") as i64;
    let m_note = s(&model, "note");
    let status_text = match m_status.as_str() {
        "bound" => format!(
            "已绑定并优先使用路由 #{}「{}」（{}，provider {}）",
            m_route, m_label, m_model, m_provider
        ),
        "default" => format!(
            "未绑定路由（请求路由 {}），使用默认路由 #{}「{}」（{}，provider {}）",
            m_req, m_route, m_label, m_model, m_provider
        ),
        "invalid" => format!(
            "{}；实际回退默认路由 #{}「{}」（{}，provider {}）",
            if m_note.is_empty() {
                "绑定的路由不可用".to_string()
            } else {
                m_note.clone()
            },
            m_route,
            m_label,
            m_model,
            m_provider
        ),
        _ => "当前没有可用的模型路由（未绑定）".to_string(),
    };

    let tools_v = card.get("tools").cloned().unwrap_or_else(Json::obj);
    let wl: Vec<String> = tools_v
        .get("whitelist")
        .and_then(|x| x.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|t| t.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let readonly: Vec<String> = wl
        .iter()
        .filter(|t| tool_allowed(t, false))
        .cloned()
        .collect();
    let write_count = wl.len().saturating_sub(readonly.len());
    let ro_head: Vec<String> = readonly.iter().take(18).cloned().collect();
    let ro_line = if ro_head.is_empty() {
        "（无）".to_string()
    } else if readonly.len() > ro_head.len() {
        format!("{} 等共 {} 个", ro_head.join(" / "), readonly.len())
    } else {
        format!("{}（共 {} 个）", ro_head.join(" / "), readonly.len())
    };
    let write_line = if can_write {
        format!(
            "可调用写/执行类工具 {} 个：允许发起，但本轮只记录为待批准动作（proposed_actions），不会自动执行；真正执行仍走用户确认闸门。",
            write_count
        )
    } else {
        "无（can_write=false，禁止调用任何写/执行类工具；越权调用会被拒绝并记录）".to_string()
    };

    let caps = card.get("capabilities").cloned().unwrap_or_else(Json::obj);
    let mut cap_txt: Vec<String> = Vec::new();
    if let Some(kv) = caps.as_obj() {
        for (k, v) in kv {
            if let Some(x) = v.as_f64() {
                cap_txt.push(format!("{} {}", k, x));
            }
        }
    }
    let cap_line = if cap_txt.is_empty() {
        "—".to_string()
    } else {
        cap_txt.join(" · ")
    };
    let perm_line = if can_write {
        "可读写（can_write=true）；写/执行类工具仍需用户确认，不得绕过确认闸门"
    } else {
        "只读（can_write=false）；不得调用任何写/执行类工具，不得声称已经写入或执行"
    };

    [
        "你是「玉衡」团队的成员，以真实岗位身份执行任务。".to_string(),
        String::new(),
        "【身份卡 team.identity@1】".into(),
        format!("- 姓名（昵称）：{}", name),
        format!("- 岗位：{}（{}）", role, slot),
        format!("- 职责：{}", duties),
        format!("- 能力权重：{}", cap_line),
        format!("- 权限：{}", perm_line),
        "- 红线：不伪造工具结果与数字；不绕过确认闸门直接写/执行；不泄露私聊内容；只调用白名单内工具。".into(),
        String::new(),
        "【模型与路由】".into(),
        format!("- 路由状态：{}", status_text),
        format!(
            "- 绑定情况：model_route_id={}，状态={}（bound=绑定生效 / default=未绑定走默认 / invalid=失效已回退 / unbound=无可用模型）",
            m_req, m_status
        ),
        String::new(),
        "【可用工具白名单】".into(),
        format!("- 只读工具：{}", ro_line),
        format!("- 写/执行工具：{}", write_line),
        String::new(),
        "【输出契约 opinion.card@1】".into(),
        "- 默认只输出一个 JSON 对象：{\"headline\":\"一句话结论（≤40字）\",\"recommendation\":\"推荐路线\",\"alternatives\":\"备选与代价\",\"doc_path\":\"详细文档路径（必填）\",\"need_user\":false}".into(),
        "- 若本次场景另有指定字段，以场景要求为准；没有依据就直说「没有查到」，不要编造。".into(),
    ]
    .join("\n")
}

/// 组装身份卡：昵称 / 岗位 / 职责 / 能力权重 / can_write / 绑定模型 / 输出契约 / 白名单 / 系统提示。
pub fn card(c: &Conn, project: &str, agent_id: &str) -> Result<Json, ToolError> {
    let a = repo::agent(c, project, agent_id)?
        .ok_or_else(|| err("not_found", format!("没有这个 agent: {}", agent_id)))?;
    let slot_key = s(&a, "slot");
    let mut role_title = s(&a, "role_title");
    let slots = repo::slots(c).unwrap_or_else(|_| Json::Arr(Vec::new()));
    let mut can_write = false;
    let mut need = Json::obj();
    if let Some(list) = slots.as_arr() {
        for sl in list {
            if s(sl, "slot_key") == slot_key {
                can_write = b(sl, "can_write");
                if role_title.trim().is_empty() {
                    role_title = s(sl, "title");
                }
                if let Some(x) = sl.get("need") {
                    need = x.clone();
                }
                break;
            }
        }
    }
    if role_title.trim().is_empty() {
        role_title = slot_key.clone();
    }
    let route_id = match a.get("model_route_id").and_then(|x| x.as_f64()) {
        Some(v) => v as i64,
        None => s(&a, "model_route_id").parse::<i64>().unwrap_or(0),
    };
    let pick = resolve_model_from(&routes_on(c), route_id);
    let model = model_json(&pick);
    let whitelist = tool_whitelist(can_write);
    let ro_count = whitelist
        .iter()
        .filter(|t| tool_allowed(t, false))
        .count();
    let wr_count = whitelist.len().saturating_sub(ro_count);
    let mut tools_v = Json::obj();
    tools_v.set(
        "whitelist",
        Json::Arr(whitelist.iter().map(|t| Json::Str(t.clone())).collect()),
    );
    tools_v.set("count", Json::Num(whitelist.len() as f64));
    tools_v.set("readonly_count", Json::Num(ro_count as f64));
    tools_v.set("write_count", Json::Num(wr_count as f64));

    let mut perms = Json::obj();
    perms.set("read", Json::Bool(true));
    perms.set("write", Json::Bool(can_write));
    perms.set("execute", Json::Bool(can_write));
    perms.set(
        "approval",
        Json::Str("写/执行类工具仍需用户确认（确认闸门）；成员循环只记录为待批准动作，不自动执行".into()),
    );
    perms.set(
        "redlines",
        Json::Arr(vec![
            Json::Str("不伪造工具结果与数字".into()),
            Json::Str("不绕过确认闸门直接写/执行".into()),
            Json::Str("不泄露私聊内容".into()),
            Json::Str("只调用工具白名单内的工具".into()),
        ]),
    );
    perms.set("need", need);

    let mut out = Json::obj();
    out.set("schema", Json::Str(SCHEMA.into()));
    out.set("agent_id", Json::Str(agent_id.to_string()));
    out.set(
        "name",
        a.get("name").cloned().unwrap_or_else(|| Json::Str(String::new())),
    );
    out.set(
        "display",
        a.get("display").cloned().unwrap_or_else(|| Json::Str(String::new())),
    );
    out.set("slot_key", Json::Str(slot_key.clone()));
    out.set("role_title", Json::Str(role_title));
    out.set("duties", Json::Str(duties_for(&slot_key).to_string()));
    out.set(
        "capabilities",
        a.get("capabilities").cloned().unwrap_or_else(Json::obj),
    );
    out.set("can_write", Json::Bool(can_write));
    out.set("permissions", perms);
    out.set("model", model);
    out.set("output_contract", output_contract());
    out.set("tools", tools_v);
    let prompt = system_prompt(&out);
    out.set("system_prompt", Json::Str(prompt));
    Ok(out)
}

/// 读 `team.identity` 工具入口（只读）。
pub fn identity_get(_root: &Path, args: &std::collections::HashMap<String, String>) -> Result<Json, ToolError> {
    let agent = args
        .get("agent")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("usage", "缺少 agent"))?;
    let c = repo::open()?;
    let project = repo::project_slug();
    card(&c, &project, agent)
}

/* ------------------------------ 模型输出解析 ------------------------------ */

/// 从模型文本里抠出第一个完整 JSON 对象（容忍 ``` 围栏与前后解释）。
pub fn extract_json(text: &str) -> Option<Json> {
    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }
    let body = if let Some(i) = raw.find("```") {
        let rest = raw[i + 3..].trim_start();
        let rest = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest);
        match rest.find("```") {
            Some(j) => &rest[..j],
            None => rest,
        }
    } else {
        raw
    };
    let start = body.find('{')?;
    let end = body.rfind('}')?;
    if end <= start {
        return None;
    }
    json::parse(&body[start..=end]).ok()
}

/// 解析征集/会议输出：`{stance,text,confidence}` → (stance, text, confidence)。
/// 文本为空且立场 unsure 时返回 None（视为没有有效意见）。
pub fn parse_opinion_json(v: &Json, max_chars: usize) -> Option<(String, String, f64)> {
    let from_obj = |o: &Json| -> Option<(String, String, f64)> {
        let stance = crate::team::opinion::normalize_stance(
            o.get("stance").and_then(|x| x.as_str()).unwrap_or(""),
        )
        .to_string();
        let text = team::truncate_chars(
            o.get("text")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim(),
            max_chars,
        );
        let conf = o
            .get("confidence")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.5)
            .clamp(0.0, 1.0);
        if text.is_empty() && stance == "unsure" {
            return None;
        }
        Some((stance, text, conf))
    };
    if let Some(j) = v.get("json").filter(|x| matches!(x, Json::Obj(_))) {
        return from_obj(j);
    }
    if let Some(j) = extract_json(&s(v, "text")) {
        return from_obj(&j);
    }
    None
}

/* ------------------------------ 按身份执行 ------------------------------ */

/// 以成员身份跑一轮模型循环（身份卡注入 system prompt + 白名单过滤工具）。
///
/// - 只读工具直接执行；
/// - 写/执行类工具即使在白名单里也不会自动执行，只记录到 `proposed_actions`（等审批）；
/// - `can_write=false` 的岗位调用写/执行/未知工具一律拒绝并记入 `blocked_tools`；
/// - 结果带 `agent_id / role_title / model / usage / tool_calls`。
pub fn run_agent(
    root: &Path,
    c: &Conn,
    project: &str,
    agent_id: &str,
    user_prompt: &str,
    extra_system: &str,
) -> Result<Json, ToolError> {
    let id_card = card(c, project, agent_id)?;
    let can_write = b(&id_card, "can_write");
    let whitelist = tool_whitelist(can_write);
    let schema = crate::agent::tools_schema_whitelist(root, &whitelist);
    let mut sys = s(&id_card, "system_prompt");
    if !extra_system.trim().is_empty() {
        sys.push_str("\n\n【本次场景】\n");
        sys.push_str(extra_system.trim());
    }
    let max_steps = team::config_num(root, "member_max_steps", 2.0).clamp(1.0, 6.0) as usize;
    let mut messages = vec![msg("system", &sys), msg("user", user_prompt)];
    let session = format!("team:{}", agent_id);
    let requested = n(
        &id_card.get("model").cloned().unwrap_or_else(Json::obj),
        "requested_route_id",
    ) as i64;

    let mut route_info = Json::obj();
    let mut p_total = 0.0f64;
    let mut c_total = 0.0f64;
    let mut t_total = 0.0f64;
    let mut calls_total = 0.0f64;
    let mut sources: Vec<String> = Vec::new();
    let mut steps: Vec<Json> = Vec::new();
    let mut proposed: Vec<Json> = Vec::new();
    let mut blocked: Vec<Json> = Vec::new();
    let mut calls_log: Vec<Json> = Vec::new();
    let mut output = String::new();

    for step in 0..max_steps {
        let (turn, rinfo, uinfo) =
            crate::agent::chat_team(root, project, &session, requested, &messages, Some(&schema))?;
        route_info = rinfo;
        p_total += n(&uinfo, "prompt");
        c_total += n(&uinfo, "completion");
        t_total += n(&uinfo, "total");
        calls_total += n(&uinfo, "calls");
        let src = s(&uinfo, "source");
        if !src.is_empty() && !sources.contains(&src) {
            sources.push(src);
        }

        let mut calls = turn.calls.clone();
        if calls.is_empty() {
            if let Some((name, raw)) = crate::agent::parse_text_call(&turn.content) {
                let mut f = Json::obj();
                f.set("name", Json::Str(name));
                f.set("arguments", Json::Str(raw));
                let mut tc = Json::obj();
                tc.set("id", Json::Str(format!("call_team_{}_{}", team::safe_seg(agent_id), step)));
                tc.set("type", Json::Str("function".into()));
                tc.set("function", f);
                calls.push(tc);
            }
        }

        let mut am = Json::obj();
        am.set("role", Json::Str("assistant".into()));
        if turn.content.is_empty() || !calls.is_empty() {
            am.set("content", Json::Null);
        } else {
            am.set("content", Json::Str(turn.content.clone()));
        }
        if !calls.is_empty() {
            am.set("tool_calls", Json::Arr(calls.clone()));
        }
        messages.push(am);

        if calls.is_empty() {
            output = turn.content.clone();
            break;
        }

        for tc in &calls {
            let id = tc
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let f = tc.get("function").cloned().unwrap_or_else(Json::obj);
            let name = crate::agent::canonical_tool_name(&s(&f, "name"));
            let raw = {
                let v = f.get("arguments").map(|x| match x {
                    Json::Str(t) => t.clone(),
                    other => other.to_compact(),
                });
                v.unwrap_or_else(|| "{}".to_string())
            };
            let pargs = crate::agent::json_args(&json::parse(&raw).unwrap_or_else(|_| Json::obj()));

            if !tool_allowed(&name, can_write) {
                let reason = if can_write {
                    "工具不在白名单（未知工具或禁止递归的 agent 工具）".to_string()
                } else {
                    format!(
                        "can_write=false（{}岗位）禁止调用写/执行类工具 {}",
                        s(&id_card, "role_title"),
                        name
                    )
                };
                let mut blk = Json::obj();
                blk.set("tool", Json::Str(name.clone()));
                blk.set("reason", Json::Str(reason.clone()));
                blocked.push(blk);
                let mut lg = Json::obj();
                lg.set("tool", Json::Str(name.clone()));
                lg.set("ok", Json::Bool(false));
                lg.set("blocked", Json::Bool(true));
                calls_log.push(lg);
                messages.push(tool_msg(
                    &id,
                    &name,
                    &format!("已拒绝：{}。本次调用没有执行，也不要声称已经执行。", reason),
                ));
                continue;
            }

            let spec = match registry::find(&name) {
                Some(t) => t,
                None => continue,
            };
            if spec.safety == Safety::ReadOnly {
                let res = tools::call(root, &name, &pargs);
                let text = match &res {
                    Ok(v) => team::truncate_chars(&v.to_compact(), 3000),
                    Err(e) => format!(
                        "调用失败（{}）：{}。这次没拿到数据，不要凭猜测下结论。",
                        e.code, e.message
                    ),
                };
                let ok = res.is_ok();
                let mut st = Json::obj();
                st.set("tool", Json::Str(name.clone()));
                st.set("ok", Json::Bool(ok));
                st.set("summary", Json::Str(team::truncate_chars(&text, 240)));
                steps.push(st);
                let mut lg = Json::obj();
                lg.set("tool", Json::Str(name.clone()));
                lg.set("ok", Json::Bool(ok));
                lg.set("safety", Json::Str("read_only".into()));
                calls_log.push(lg);
                messages.push(tool_msg(&id, &name, &text));
            } else {
                // 写/执行：只记录，不自动执行（仍走确认闸门）
                let mut pa = Json::obj();
                pa.set("tool", Json::Str(name.clone()));
                pa.set("args", crate::agent::args_to_json(&pargs));
                pa.set(
                    "why",
                    Json::Str("写/执行类工具需用户批准（确认闸门），已记录为待批准动作，未执行".into()),
                );
                pa.set("requested_by", Json::Str(agent_id.to_string()));
                pa.set("role_title", Json::Str(s(&id_card, "role_title")));
                proposed.push(pa);
                let mut st = Json::obj();
                st.set("tool", Json::Str(name.clone()));
                st.set("ok", Json::Bool(true));
                st.set("summary", Json::Str("待批准（未执行）".into()));
                steps.push(st);
                let mut lg = Json::obj();
                lg.set("tool", Json::Str(name.clone()));
                lg.set("ok", Json::Bool(false));
                lg.set("proposed", Json::Bool(true));
                lg.set("safety", Json::Str(spec.safety.code().into()));
                calls_log.push(lg);
                messages.push(tool_msg(
                    &id,
                    &name,
                    "已记录为待批准动作：写/执行类工具必须经用户确认，本轮未执行。",
                ));
            }
        }
    }

    let parsed = extract_json(&output).unwrap_or(Json::Null);
    let source = if sources.is_empty() {
        "none".to_string()
    } else if sources.len() == 1 {
        sources[0].clone()
    } else {
        "mixed".to_string()
    };
    let mut usage_v = Json::obj();
    usage_v.set("prompt", Json::Num(p_total.round()));
    usage_v.set("completion", Json::Num(c_total.round()));
    usage_v.set("total", Json::Num(t_total.round()));
    usage_v.set("calls", Json::Num(calls_total));
    usage_v.set("source", Json::Str(source));

    crate::audit::log(
        root,
        "team.identity.run",
        &[
            ("agent", Json::Str(agent_id.to_string())),
            ("role_title", Json::Str(s(&id_card, "role_title"))),
            (
                "model",
                route_info
                    .get("model")
                    .cloned()
                    .unwrap_or_else(|| Json::Str(String::new())),
            ),
            (
                "model_status",
                route_info
                    .get("status")
                    .cloned()
                    .unwrap_or_else(|| Json::Str(String::new())),
            ),
            ("steps", Json::Num(steps.len() as f64)),
            ("proposed", Json::Num(proposed.len() as f64)),
            ("blocked", Json::Num(blocked.len() as f64)),
            ("tokens", Json::Num(t_total.round())),
        ],
    );

    let mut out = Json::obj();
    out.set("schema", Json::Str(SCHEMA.into()));
    out.set("agent_id", Json::Str(agent_id.to_string()));
    out.set(
        "name",
        id_card.get("name").cloned().unwrap_or_else(|| Json::Str(String::new())),
    );
    out.set("role_title", Json::Str(s(&id_card, "role_title")));
    out.set("slot_key", Json::Str(s(&id_card, "slot_key")));
    out.set("can_write", Json::Bool(can_write));
    out.set("model", route_info);
    out.set("text", Json::Str(output.trim().to_string()));
    out.set("json", parsed);
    out.set("usage", usage_v);
    out.set("steps", Json::Arr(steps));
    out.set("tool_calls", Json::Arr(calls_log));
    out.set("proposed_actions", Json::Arr(proposed));
    out.set("blocked_tools", Json::Arr(blocked));
    out.set(
        "tool_whitelist",
        Json::Arr(whitelist.iter().map(|x| Json::Str(x.clone())).collect()),
    );
    Ok(out)
}

/* --------------------------------- 测试 --------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_db(tag: &str) -> (PathBuf, Conn) {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-team-identity-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = Conn::open_at(&dir.join("t.db")).unwrap();
        repo::ensure_schema(&c).unwrap();
        repo::seed_slots(&c).unwrap();
        let _ = c.exec(
            "CREATE TABLE IF NOT EXISTS model_routes(
              id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL, base_url TEXT NOT NULL,
              api_key TEXT NOT NULL DEFAULT '', model TEXT NOT NULL DEFAULT '',
              priority INTEGER NOT NULL DEFAULT 100, enabled INTEGER NOT NULL DEFAULT 1,
              timeout_s INTEGER NOT NULL DEFAULT 120, last_status TEXT NOT NULL DEFAULT 'idle',
              last_error TEXT NOT NULL DEFAULT '', last_ok_at REAL NOT NULL DEFAULT 0,
              fail_count INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS token_usage(
              id INTEGER PRIMARY KEY AUTOINCREMENT, project_slug TEXT NOT NULL,
              session_name TEXT NOT NULL DEFAULT '', model TEXT NOT NULL DEFAULT '',
              route TEXT NOT NULL DEFAULT '', prompt INTEGER NOT NULL DEFAULT 0,
              completion INTEGER NOT NULL DEFAULT 0, total INTEGER NOT NULL DEFAULT 0,
              source TEXT NOT NULL DEFAULT 'api', ts REAL NOT NULL);",
        );
        (dir, c)
    }

    fn route(id: i64, label: &str, base: &str, model: &str, prio: i64, enabled: bool) -> Route {
        Route {
            id,
            label: label.into(),
            base_url: base.into(),
            api_key: String::new(),
            model: model.into(),
            priority: prio,
            enabled,
            timeout_s: 30,
            last_status: "idle".into(),
            last_error: String::new(),
            last_ok_at: 0.0,
            fail_count: 0,
            ..Route::default()
        }
    }

    fn hire(c: &Conn, project: &str, id: &str, name: &str, slot: &str, route_id: i64) {
        repo::insert_agent(c, project, id, name, "", "owner", "", route_id, "{}").unwrap();
        repo::assign_slot(c, project, id, slot, "test").unwrap();
    }

    #[test]
    fn model_resolution_bound_default_and_fallbacks() {
        let routes = vec![
            route(1, "默认", "https://api.deepseek.com/v1", "deepseek-chat", 1, true),
            route(2, "备用", "https://ark.cn-beijing.volces.com/api/v3", "doubao-pro", 2, true),
            route(3, "停用", "https://open.example.com/v1", "old-model", 3, false),
        ];
        // 绑定有效
        let p = resolve_model_from(&routes, 2);
        assert_eq!(p.status, "bound");
        assert!(p.bound);
        assert_eq!(p.route.unwrap().id, 2);
        // 0 = 默认
        let p0 = resolve_model_from(&routes, 0);
        assert_eq!(p0.status, "default");
        assert!(!p0.bound);
        assert_eq!(p0.route.unwrap().id, 1);
        // 停用 → invalid 并回退默认
        let pd = resolve_model_from(&routes, 3);
        assert_eq!(pd.status, "invalid");
        assert!(pd.note.contains("已停用"));
        assert_eq!(pd.route.unwrap().id, 1);
        // 不存在 → invalid 并回退默认
        let pn = resolve_model_from(&routes, 99);
        assert_eq!(pn.status, "invalid");
        assert!(pn.note.contains("不存在"));
        assert_eq!(pn.route.unwrap().id, 1);
        // 没有任何启用路由 → unbound
        let none = vec![route(3, "停用", "http://127.0.0.1:9/v1", "m", 1, false)];
        assert_eq!(resolve_model_from(&none, 0).status, "unbound");
        assert_eq!(resolve_model_from(&none, 3).status, "invalid");
    }

    #[test]
    fn provider_and_masked_base_url() {
        assert_eq!(provider_of("https://api.deepseek.com/v1"), "deepseek");
        assert_eq!(provider_of("https://ark.cn-beijing.volces.com/api/v3"), "volcengine");
        assert_eq!(provider_of("http://127.0.0.1:8090/v1"), "local");
        assert_eq!(
            mask_base_url("https://api.deepseek.com/v1?key=secret"),
            "https://api.deepseek.com/…"
        );
        assert_eq!(
            mask_base_url("https://user:pass@api.openai.com/v1"),
            "https://***@api.openai.com/…"
        );
        assert_eq!(mask_base_url("http://127.0.0.1:8090/v1"), "http://127.0.0.1:8090/v1");
    }

    #[test]
    fn readonly_slots_never_get_write_or_exec_tools() {
        let ro = tool_whitelist(false);
        assert!(ro.contains(&"fs.read".to_string()));
        assert!(!ro.contains(&"fs.write".to_string()));
        assert!(!ro.contains(&"skill.run".to_string()));
        assert!(ro.iter().all(|t| !tool_allowed(t, true) || tool_allowed(t, false)));
        assert!(tool_allowed("fs.write", true));
        assert!(!tool_allowed("fs.write", false));
        // 未知工具与 agent 递归入口一律不在白名单
        assert!(!tool_allowed("no.such.tool", true));
        assert!(!tool_allowed("agent.run", true));
    }

    #[test]
    fn card_has_identity_duties_permissions_and_model() {
        let (dir, c) = temp_db("card");
        let _ = c.exec_params(
            "INSERT INTO model_routes(label,base_url,api_key,model,priority,enabled,timeout_s) VALUES(?,?,?,?,1,1,120);",
            &[
                Some("默认"),
                Some("https://api.deepseek.com/v1"),
                Some("sk-xxxxxxxx1234"),
                Some("deepseek-chat"),
            ],
        );
        let _ = c.exec_params(
            "INSERT INTO model_routes(label,base_url,api_key,model,priority,enabled,timeout_s) VALUES(?,?,?,?,2,1,120);",
            &[
                Some("建模专用"),
                Some("https://api.example.com/v1"),
                Some(""),
                Some("model-x"),
            ],
        );
        let project = "p1";
        hire(&c, project, "agent_a", "寻真", "search", 0);
        hire(&c, project, "agent_b", "匠石", "build", 2);
        hire(&c, project, "agent_c", "对账", "verify", 99);

        let card_a = card(&c, project, "agent_a").unwrap();
        assert_eq!(s(&card_a, "schema"), "team.identity@1");
        assert_eq!(s(&card_a, "name"), "寻真");
        assert_eq!(s(&card_a, "slot_key"), "search");
        assert_eq!(s(&card_a, "role_title"), "搜索");
        assert!(s(&card_a, "duties").contains("检索"));
        assert_eq!(b(&card_a, "can_write"), false);
        let ma = card_a.get("model").unwrap().clone();
        assert_eq!(s(&ma, "status"), "default");
        assert_eq!(s(&ma, "model"), "deepseek-chat");
        assert_eq!(s(&ma, "provider"), "deepseek");
        assert_eq!(s(&ma, "base_url_masked"), "https://api.deepseek.com/…");
        assert_eq!(n(&ma, "route_id"), 1.0);

        // 绑定路由的成员走绑定模型
        let card_b = card(&c, project, "agent_b").unwrap();
        assert_eq!(b(&card_b, "can_write"), true);
        let mb = card_b.get("model").unwrap().clone();
        assert_eq!(s(&mb, "status"), "bound");
        assert_eq!(s(&mb, "model"), "model-x");
        assert_eq!(n(&mb, "route_id"), 2.0);

        // 失效路由回退默认并标注
        let card_c = card(&c, project, "agent_c").unwrap();
        let mc = card_c.get("model").unwrap().clone();
        assert_eq!(s(&mc, "status"), "invalid");
        assert!(s(&mc, "note").contains("不存在"));
        assert_eq!(s(&mc, "model"), "deepseek-chat");
        assert_eq!(n(&mc, "requested_route_id"), 99.0);

        // 系统提示含姓名 + 岗位 + 职责 + 权限
        let p = s(&card_a, "system_prompt");
        assert!(p.contains("寻真"));
        assert!(p.contains("搜索"));
        assert!(p.contains("检索与查证"));
        assert!(p.contains("只读（can_write=false）"));
        assert!(p.contains("≤40"));
        let pb = s(&card_b, "system_prompt");
        assert!(pb.contains("可读写（can_write=true）"));
        assert!(pb.contains("model-x"));
        let pc = s(&card_c, "system_prompt");
        assert!(pc.contains("回退默认路由"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slot_change_changes_duties() {
        let (dir, c) = temp_db("slot");
        let project = "p1";
        hire(&c, project, "agent_a", "寻真", "search", 0);
        let before = card(&c, project, "agent_a").unwrap();
        assert!(s(&before, "duties").contains("检索"));
        repo::assign_slot(&c, project, "agent_a", "doc", "调岗测试").unwrap();
        let after = card(&c, project, "agent_a").unwrap();
        assert_eq!(s(&after, "role_title"), "文档");
        assert!(s(&after, "duties").contains("文档"));
        assert_ne!(s(&before, "duties"), s(&after, "duties"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_rolls_up_by_team_session_prefix() {
        let (dir, c) = temp_db("usage");
        let p = "p1";
        for (sess, total) in [("team:agent_a", 100), ("team:agent_a", 50), ("team:agent_b", 999), ("main", 7)] {
            let total_s = total.to_string();
            let _ = c.exec_params(
                "INSERT INTO token_usage(project_slug,session_name,model,route,prompt,completion,total,source,ts)
                 VALUES(?,?,?,?,?,?,?,?,?);",
                &[
                    Some(p),
                    Some(sess),
                    Some("m"),
                    Some("默认"),
                    Some("60"),
                    Some("40"),
                    Some(&total_s),
                    Some("api"),
                    Some("1000"),
                ],
            );
        }
        let u = usage(&c, p, "agent_a");
        assert_eq!(n(&u, "calls"), 2.0);
        assert_eq!(n(&u, "tokens"), 150.0);
        assert_eq!(n(&u, "total"), 150.0);
        assert_eq!(n(&u, "prompt"), 120.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opinion_json_is_parsed_and_normalized() {
        let mut raw = Json::obj();
        raw.set("text", Json::Str("```json\n{\"stance\":\"反对\",\"text\":\"成本低估\",\"confidence\":1.8}\n```".into()));
        let (st, tx, cf) = parse_opinion_json(&raw, 200).unwrap();
        assert_eq!(st, "oppose");
        assert_eq!(tx, "成本低估");
        assert_eq!(cf, 1.0);
        // 已有结构化 json 字段优先
        let mut v = Json::obj();
        let mut j = Json::obj();
        j.set("stance", Json::Str("support".into()));
        j.set("text", Json::Str("可以".into()));
        j.set("confidence", Json::Num(0.7));
        v.set("json", j);
        let (st2, tx2, cf2) = parse_opinion_json(&v, 200).unwrap();
        assert_eq!((st2.as_str(), tx2.as_str()), ("support", "可以"));
        assert!((cf2 - 0.7).abs() < 1e-9);
        // 空文本 + unsure 视为无效
        let mut empty = Json::obj();
        empty.set("text", Json::Str("{\"stance\":\"unsure\",\"text\":\"\"}".into()));
        assert!(parse_opinion_json(&empty, 200).is_none());
    }
}
