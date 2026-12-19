//! 多 agent 编排（主从调度）：
//! 主管只负责拆任务、派活、汇总；子 agent 各自跑一轮只读工具循环。
//!
//! 边界：子 agent 一律只读。需要写文件时，主管把动作写进 `proposed_actions`，
//! 由前端生成「批准执行」卡片，回到单 agent 的 pending 流程，不在这里偷偷写盘。

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::mcp::Hub;
use crate::registry;
use crate::tools::{self, ToolError};

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn trunc(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    chars[..n].iter().collect::<String>() + "…"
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

fn sanitize_session(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "main".to_string()
    } else {
        cleaned
    }
}

/// 从模型输出里抠出第一个完整 JSON 对象（去掉 ``` 围栏与前后解释）。
fn extract_json(text: &str) -> Option<Json> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    json::parse(&text[start..=end]).ok()
}

/// 领域摘要：只有插件真的注册了 gate.brief 才取，内核不假定一定存在。
fn gates_digest(root: &Path) -> String {
    if crate::registry::find("gate.brief").is_none() {
        return String::new();
    }
    // 不写死样件名：由插件按当前工作区解析唯一交付包；没有/多个时返回明确 no_project 提示。
    let a = HashMap::new();
    match tools::call(root, "gate.brief", &a) {
        Ok(v) => {
            if v.get("code").and_then(|x| x.as_str()) == Some("no_project") {
                "当前工作区没有唯一可用交付包（no_project）；请先选择或新建交付包，再查询门禁摘要。".to_string()
            } else {
                trunc(&v.to_compact(), 1200)
            }
        }
        Err(e) => format!("摘要读取失败：{}", e.message),
    }
}

fn worker_system(role: &str) -> String {
    let duty = match role {
        "verify" => "你的任务是核对：数字、单位、判据、缺口与冲突。发现对不上的地方要直接指出。",
        "build" => "你的任务是给出可执行的改造建议：改哪个文件、跑哪个工具、影响什么产物。只列建议，不写文件。",
        _ => "你的任务是查证：用只读工具把事实查出来，给结论与引用路径。",
    };
    [
        format!("你是交付项目的子 agent，角色：{}。", role),
        duty.to_string(),
        "硬规则：".into(),
        "1. 只能调只读工具（fs.list / fs.read / rag.search / mcp__* 只读项，以及插件提供的只读工具）。".into(),
        "2. 回答里的数字必须来自工具返回；查不到就写「没有查到」，禁止猜。".into(),
        "3. 中文、短句，控制在 400 字内；末尾列「查过：工具名 + 关键返回」。".into(),
        "调工具时只输出一行 JSON：{\"name\":\"fs.list\",\"arguments\":{\"path\":\".\"}}".into(),
        "拿到工具结果后再总结；不要输出 markdown 代码块。".into(),
    ]
    .join("\n")
}

fn supervisor_plan_prompt() -> String {
    [
        "你是一个项目的主管 agent。你只负责拆任务和派活，不直接查文件。",
        "把用户目标拆成 2–4 个互不重复的子任务，交给只读子 agent。",
        "role 只能是：research（查文件/产物）、verify（核对数字与缺口）、build（只列建议动作）。",
        "只输出 JSON，不要解释、不要代码块：",
        "{\"tasks\":[{\"id\":\"T1\",\"role\":\"research\",\"goal\":\"...\",\"why\":\"...\"}]}",
    ]
    .join("\n")
}

fn supervisor_final_prompt() -> String {
    [
        "你是一个项目的主管 agent。根据子任务结论回答用户。",
        "规则：",
        "1. 只用子任务结论里出现过的数字与路径；没有依据就写「没有查到」。",
        "2. 先给结论，再列依据（用 [T1] 这样的编号）；不要重复整段子任务原文。",
        "3. 需要写文件或跑链路时，列进 proposed_actions，不要声称已经执行。",
        "只输出 JSON，不要解释、不要代码块：",
        "{\"reply\":\"...\",\"proposed_actions\":[{\"tool\":\"fs.write\",\"args\":{\"path\":\"...\",\"content\":\"...\"},\"why\":\"...\"}]}",
    ]
    .join("\n")
}

fn exec_readonly(
    root: &Path,
    hub: &mut Hub,
    name: &str,
    args: &HashMap<String, String>,
) -> Result<Json, ToolError> {
    if name.starts_with("mcp__") {
        let payload = crate::agent::args_to_json(args);
        hub.call(name, &payload)
    } else {
        tools::call(root, name, args)
    }
}

struct WorkerOut {
    json: Json,
    steps: usize,
}

/// 子 agent：一轮只读工具循环，返回结构化结论。
#[allow(clippy::too_many_arguments)]
fn run_worker(
    root: &Path,
    hub: &mut Hub,
    id: &str,
    role: &str,
    goal: &str,
    context: &str,
    max_steps: usize,
    exclude: &[&str],
) -> WorkerOut {
    let cfg = crate::agent::load_config(root);
    let mut schema = crate::agent::readonly_tools_schema(root);
    if !exclude.is_empty() {
        if let Json::Arr(items) = schema {
            let kept: Vec<Json> = items
                .into_iter()
                .filter(|t| {
                    let name = t
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("");
                    !exclude
                        .iter()
                        .any(|e| crate::agent::wire_tool_name(e) == name)
                })
                .collect();
            schema = Json::Arr(kept);
        }
    }
    let mut messages = vec![
        msg("system", &worker_system(role)),
        msg(
            "user",
            &format!("子任务 {}（{}）：{}\n\n已检索到的项目片段：\n{}", id, role, goal, context),
        ),
    ];
    let mut steps: Vec<Json> = Vec::new();
    let mut summary = String::new();
    let mut status = "done";
    let mut trace = crate::agent::RequestRouteTrace::default();
    let mut selected_route: Option<crate::store::Route> = None;
    for step in 0..max_steps.max(1) {
        let turn = match crate::agent::chat_once_routed_full(root, &cfg, &messages, Some(&schema)) {
            Ok((turn, route, attempts, fallback)) => {
                trace.extend_attempts(attempts);
                trace.record(route.id, fallback, step + 1);
                selected_route = Some(route);
                turn
            }
            Err(e) => {
                status = "error";
                summary = format!("调用模型失败：{}", e.message);
                break;
            }
        };
        let mut calls = turn.calls;
        if calls.is_empty() {
            if let Some((name, raw)) = crate::agent::parse_text_call(&turn.content) {
                let mut f = Json::obj();
                f.set("name", Json::Str(name));
                f.set("arguments", Json::Str(raw));
                let mut tc = Json::obj();
                tc.set("id", Json::Str(format!("call_{}_{}", id, step)));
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
            summary = turn.content;
            break;
        }
        for tc in &calls {
            let cid = tc.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let f = tc.get("function").cloned().unwrap_or_else(Json::obj);
            let name = crate::agent::canonical_tool_name(
                f.get("name").and_then(|x| x.as_str()).unwrap_or(""),
            );
            let raw = f
                .get("arguments")
                .and_then(|x| x.as_str())
                .unwrap_or("{}")
                .to_string();
            let pargs = crate::agent::json_args(&json::parse(&raw).unwrap_or_else(|_| Json::obj()));
            let ok = registry::find(&name)
                .map(|s| s.safety == crate::registry::Safety::ReadOnly)
                .unwrap_or(name.starts_with("mcp__"));
            if !ok {
                messages.push(tool_msg(&cid, &name, "只读模式：该工具会写文件或执行进程，子 agent 不能调用。"));
                steps.push(mk_step(&name, false, "已拒绝：子 agent 只读"));
                continue;
            }
            let r = exec_readonly(root, hub, &name, &pargs);
            let text = match &r {
                Ok(v) => trunc(&v.to_compact(), 2600),
                Err(e) => format!("调用失败（{}）：{}", e.code, e.message),
            };
            steps.push(mk_step(&name, r.is_ok(), &text));
            messages.push(tool_msg(&cid, &name, &text));
        }
    }
    let verified = steps.iter().any(|s| s.get("ok").and_then(|x| x.as_bool()).unwrap_or(false));
    let mut o = Json::obj();
    o.set("id", Json::Str(id.into()));
    o.set("role", Json::Str(role.into()));
    o.set("goal", Json::Str(goal.into()));
    o.set("status", Json::Str(status.into()));
    o.set("verified", Json::Bool(verified));
    o.set("summary", Json::Str(trunc(summary.trim(), 1200)));
    o.set("steps", Json::Arr(steps.clone()));
    if let Some(route) = selected_route {
        o.set("route_id", Json::Num(route.id as f64));
        o.set("route", Json::Str(route.label));
        o.set("selected_route_id", Json::Num(route.id as f64));
        o.set("selected_model", Json::Str(route.model));
    }
    trace.apply_json(&mut o);
    WorkerOut { json: o, steps: steps.len() }
}

/// 只读探索子代理（M1 `task.explore`）：在隔离上下文里翻文件/检索，回摘要与证据路径。
///
/// 与编排的区别：只有一个子 agent、只读、结果直接回主对话，不写盘、不派活。
pub fn task_explore(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let question = args
        .get("question")
        .or_else(|| args.get("message"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("bad_args", "缺少 question（要查清什么）"))?;
    let max_steps: usize = args
        .get("max_steps")
        .and_then(|s| s.parse().ok())
        .unwrap_or(4)
        .clamp(1, 8);
    let mut hub = crate::mcp::Hub::from_cache(root);
    // 子代理不能再开子代理：把 task.explore 从它的工具表里摘掉
    let out = run_worker(
        root,
        &mut hub,
        "E1",
        "research",
        &question,
        "",
        max_steps,
        &["task.explore"],
    );
    let out = out.json;
    let summary = out
        .get("summary")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let steps = out
        .get("steps")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut evidence: Vec<String> = Vec::new();
    for st in &steps {
        if let Some(text) = st.get("summary").and_then(|x| x.as_str()) {
            for tok in text.split(|c: char| {
                c.is_whitespace() || matches!(c, '，' | '。' | '；' | ',' | ';' | '"' | '\'' | '(' | ')' | '：' | ':')
            }) {
                let t = tok.trim_matches(|c: char| c == '\\' || c == '[' || c == ']');
                if t.len() > 2 && (t.contains('/') || t.contains('\\')) && !evidence.iter().any(|e| e == t) {
                    evidence.push(t.to_string());
                }
                if evidence.len() >= 12 {
                    break;
                }
            }
        }
    }
    let mut o = Json::obj();
    o.set("question", Json::Str(question));
    o.set("summary", Json::Str(summary));
    o.set(
        "verified",
        out.get("verified").cloned().unwrap_or(Json::Bool(false)),
    );
    o.set(
        "status",
        out.get("status").cloned().unwrap_or(Json::Str("done".into())),
    );
    o.set(
        "evidence",
        Json::Arr(evidence.into_iter().map(Json::Str).collect()),
    );
    o.set("steps", Json::Arr(steps));
    if let Some(route) = out.get("route") {
        o.set("route", route.clone());
    }
    Ok(o)
}

fn mk_step(name: &str, ok: bool, text: &str) -> Json {
    let mut o = Json::obj();
    o.set("tool", Json::Str(name.into()));
    o.set("ok", Json::Bool(ok));
    o.set("summary", Json::Str(trunc(text, 240)));
    o
}

fn fallback_plan(goal: &str) -> Json {
    let mut t1 = Json::obj();
    t1.set("id", Json::Str("T1".into()));
    t1.set("role", Json::Str("research".into()));
    t1.set("goal", Json::Str(format!("查清与「{}」相关的门禁与产物现状", trunc(goal, 80))));
    t1.set("why", Json::Str("先拿到真实状态，避免空谈".into()));
    let mut t2 = Json::obj();
    t2.set("id", Json::Str("T2".into()));
    t2.set("role", Json::Str("verify".into()));
    t2.set("goal", Json::Str("核对关键数字与缺口，指出还差什么".into()));
    t2.set("why", Json::Str("主管不能替子 agent 下结论".into()));
    Json::Arr(vec![t1, t2])
}

fn tasks_of(v: &Json, max_tasks: usize) -> Vec<Json> {
    let raw = v
        .get("tasks")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut out: Vec<Json> = Vec::new();
    for (i, t) in raw.iter().enumerate() {
        if out.len() >= max_tasks {
            break;
        }
        let role = t.get("role").and_then(|x| x.as_str()).unwrap_or("research");
        let role = match role {
            "verify" | "build" => role,
            _ => "research",
        };
        let goal = t.get("goal").and_then(|x| x.as_str()).unwrap_or("").trim();
        if goal.is_empty() {
            continue;
        }
        let mut o = Json::obj();
        o.set("id", Json::Str(format!("T{}", i + 1)));
        o.set("role", Json::Str(role.into()));
        o.set("goal", Json::Str(trunc(goal, 300)));
        o.set(
            "why",
            Json::Str(t.get("why").and_then(|x| x.as_str()).unwrap_or("").to_string()),
        );
        out.push(o);
    }
    out
}

/* ------------------------------ 对外工具 ------------------------------ */

/// 可被主循环按需调用的多角色只读编排（`task.orchestrate`）：与 `agent.orchestrate`
/// 同一套「主管拆任务 → 只读子代理查证 → 主管汇总」，只是入参名为 goal。
pub fn task_orchestrate(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut a = args.clone();
    let goal = a
        .get("goal")
        .cloned()
        .or_else(|| a.get("message").cloned())
        .unwrap_or_default();
    a.insert("message".into(), goal);
    a.remove("goal");
    agent_orchestrate(root, &a)
}

/// 只出计划，不跑子 agent（便宜，适合先给用户看）。
pub fn agent_plan(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let goal = args
        .get("message")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("arg", "缺少 message"))?;
    let cfg = crate::agent::load_config(root);
    let (ctx, rag_meta) = crate::rag::context_for(root, &goal, 4).unwrap_or((String::new(), Json::Null));
    let user = format!(
        "用户目标：{}\n\n当前门禁摘要：\n{}\n\n检索到的文档片段：\n{}",
        goal,
        gates_digest(root),
        trunc(&ctx, 2200)
    );
    let messages = vec![msg("system", &supervisor_plan_prompt()), msg("user", &user)];
    let (turn, route, _fallback) = crate::agent::chat_once_routed(root, &cfg, &messages, None)?;
    let parsed = extract_json(&turn.content);
    let tasks = parsed
        .as_ref()
        .map(|v| tasks_of(v, 4))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            fallback_plan(&goal)
                .as_arr()
                .cloned()
                .unwrap_or_default()
        });
    let mut out = Json::obj();
    out.set("goal", Json::Str(goal));
    out.set("model", Json::Str(route.model));
    out.set("route_id", Json::Num(route.id as f64));
    out.set("tasks", Json::Arr(tasks));
    out.set("rag", rag_meta);
    out.set("parsed", Json::Bool(parsed.is_some()));
    Ok(out)
}

/// 主管派活 → 子 agent 只读循环 → 主管汇总。返回可渲染的完整轨迹。
pub fn agent_orchestrate(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let goal = args
        .get("message")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("arg", "缺少 message"))?;
    let session = sanitize_session(args.get("session").map(|s| s.as_str()).unwrap_or("main"));
    let max_tasks: usize = args
        .get("max_tasks")
        .and_then(|s| s.parse().ok())
        .unwrap_or(3)
        .clamp(1, 4);
    let worker_steps: usize = args
        .get("max_steps")
        .and_then(|s| s.parse().ok())
        .unwrap_or(3)
        .clamp(1, 5);
    let cfg = crate::agent::load_config(root);
    if crate::agent::route_candidates(root)?.is_empty() {
        return Err(err(
            "config",
            "没有配置模型：先在「设置 → 模型」填 base_url / 模型名",
        ));
    }
    let mut hub = Hub::from_cache(root);
    let mut rag_meta = Json::Null;
    let context = if args.get("rag").map(|s| s.as_str()) == Some("0") {
        String::new()
    } else {
        match crate::rag::context_for(root, &goal, 4) {
            Some((text, meta)) => {
                rag_meta = meta;
                text
            }
            None => String::new(),
        }
    };

    // 1) 主管拆任务
    let plan_user = format!(
        "用户目标：{}\n\n当前门禁摘要：\n{}\n\n检索到的文档片段：\n{}",
        goal,
        gates_digest(root),
        trunc(&context, 2200)
    );
    let mut route_trace = crate::agent::RequestRouteTrace::default();
    let (plan_turn, mut selected_route, plan_attempts, plan_fallback) = crate::agent::chat_once_routed_full(
        root,
        &cfg,
        &vec![msg("system", &supervisor_plan_prompt()), msg("user", &plan_user)],
        None,
    )?;
    route_trace.extend_attempts(plan_attempts);
    route_trace.record(selected_route.id, plan_fallback, 1);
    let plan_raw = extract_json(&plan_turn.content);
    let mut tasks = plan_raw
        .as_ref()
        .map(|v| tasks_of(v, max_tasks))
        .unwrap_or_default();
    if tasks.is_empty() {
        tasks = fallback_plan(&goal)
            .as_arr()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(max_tasks)
            .collect();
    }

    // 2) 子 agent 并行不了（单模型、避免互相抢上下文），按顺序派活
    let mut workers: Vec<Json> = Vec::new();
    let mut all_steps = 0usize;
    for t in &tasks {
        let id = t.get("id").and_then(|x| x.as_str()).unwrap_or("T?");
        let role = t.get("role").and_then(|x| x.as_str()).unwrap_or("research");
        let wgoal = t.get("goal").and_then(|x| x.as_str()).unwrap_or("");
        let w = run_worker(root, &mut hub, id, role, wgoal, &trunc(&context, 1600), worker_steps, &[]);
        all_steps += w.steps;
        route_trace.merge_json(&w.json, 2);
        workers.push(w.json);
    }

    // 3) 主管汇总：只喂子任务结论，不喂原始日志
    let mut digest = String::new();
    for w in &workers {
        digest.push_str(&format!(
            "[{}] role={} status={} verified={}\n结论：{}\n\n",
            w.get("id").and_then(|x| x.as_str()).unwrap_or(""),
            w.get("role").and_then(|x| x.as_str()).unwrap_or(""),
            w.get("status").and_then(|x| x.as_str()).unwrap_or(""),
            w.get("verified").and_then(|x| x.as_bool()).unwrap_or(false),
            w.get("summary").and_then(|x| x.as_str()).unwrap_or("")
        ));
    }
    let final_user = format!(
        "用户目标：{}\n\n子任务结论（只有摘要）：\n{}\n\n请汇总回答。",
        goal,
        trunc(&digest, 6000)
    );
    let (final_turn, final_route, final_attempts, final_fallback) = crate::agent::chat_once_routed_full(
        root,
        &cfg,
        &vec![
            msg("system", &supervisor_final_prompt()),
            msg("user", &final_user),
        ],
        None,
    )?;
    route_trace.extend_attempts(final_attempts);
    route_trace.record(final_route.id, final_fallback, 3);
    selected_route = final_route;
    let parsed = extract_json(&final_turn.content);
    let (reply, actions) = match parsed {
        Some(v) => {
            let reply = v
                .get("reply")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let mut actions: Vec<Json> = Vec::new();
            if let Some(arr) = v.get("proposed_actions").and_then(|x| x.as_arr()) {
                for a in arr.iter().take(6) {
                    let name =
                        crate::agent::canonical_tool_name(a.get("tool").and_then(|x| x.as_str()).unwrap_or(""));
                    let spec = registry::find(&name);
                    if spec.is_none() || spec.map(|s| s.safety == crate::registry::Safety::ReadOnly).unwrap_or(true) {
                        continue;
                    }
                    let mut o = Json::obj();
                    o.set("tool", Json::Str(name.clone()));
                    o.set(
                        "args",
                        a.get("args").cloned().unwrap_or_else(Json::obj),
                    );
                    o.set(
                        "why",
                        Json::Str(a.get("why").and_then(|x| x.as_str()).unwrap_or("").to_string()),
                    );
                    o.set("safety", Json::Str(spec.map(|s| s.safety.code()).unwrap_or("read_only").into()));
                    actions.push(o);
                }
            }
            (reply, actions)
        }
        None => (final_turn.content.trim().to_string(), Vec::new()),
    };
    let reply = if reply.is_empty() {
        "主管没有给出结论（模型输出不是预期 JSON）。子任务摘要仍保留在上面的卡片里。".to_string()
    } else {
        reply
    };

    let mut out = Json::obj();
    out.set("status", Json::Str("done".into()));
    out.set("mode", Json::Str("orchestra".into()));
    out.set("session", Json::Str(session.clone()));
    out.set("goal", Json::Str(goal.clone()));
    out.set("model", Json::Str(selected_route.model.clone()));
    out.set("route_id", Json::Num(selected_route.id as f64));
    out.set("selected_route_id", Json::Num(selected_route.id as f64));
    out.set("selected_model", Json::Str(selected_route.model.clone()));
    out.set("selected_label", Json::Str(selected_route.label.clone()));
    // 与 agent.run/chat 相同的累计降级契约：保留首次降级、最后一次与总次数。
    route_trace.apply_json(&mut out);
    out.set("reply", Json::Str(reply.clone()));
    out.set("tasks", Json::Arr(tasks.clone()));
    out.set("workers", Json::Arr(workers.clone()));
    out.set("proposed_actions", Json::Arr(actions));
    out.set("steps", Json::Num(all_steps as f64));
    out.set("verified", Json::Bool(all_steps > 0));
    out.set("rag", rag_meta);
    out.set("planned", Json::Bool(plan_raw.is_some()));

    // 4) 轨迹落盘，便于复盘「主管是怎么派的活」
    let dir = root.join("runs").join("agent").join("orchestra");
    let _ = fs::create_dir_all(&dir);
    let file = dir.join(format!("{}_{}.json", session, now_ts() as i64));
    let _ = fs::write(&file, out.to_pretty());
    out.set("trace", Json::Str(file.display().to_string()));

    crate::audit::log(
        root,
        "agent.orchestrate",
        &[
            ("session", Json::Str(session)),
            ("tasks", Json::Num(tasks.len() as f64)),
            ("steps", Json::Num(all_steps as f64)),
            ("reply_chars", Json::Num(reply.chars().count() as f64)),
        ],
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_json_from_chatter() {
        let s = "好的\n```json\n{\"tasks\":[{\"id\":\"T1\",\"role\":\"research\",\"goal\":\"查门禁\"}]}\n```";
        let v = extract_json(s).unwrap();
        let tasks = tasks_of(&v, 3);
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].get("role").and_then(|x| x.as_str()), Some("research"));
    }

    #[test]
    fn unknown_role_falls_back_to_research() {
        let v = json::parse(r#"{"tasks":[{"role":"hack","goal":"x"}]}"#).unwrap();
        let t = tasks_of(&v, 2);
        assert_eq!(t[0].get("role").and_then(|x| x.as_str()), Some("research"));
    }

    #[test]
    fn empty_goal_is_skipped() {
        let v = json::parse(r#"{"tasks":[{"role":"research","goal":"  "}]}"#).unwrap();
        assert!(tasks_of(&v, 2).is_empty());
    }
}
