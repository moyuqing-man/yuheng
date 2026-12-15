//! 本地 HTTP / JSON 服务：只监听 127.0.0.1，默认仅暴露只读工具。
//! 前端（或以后的 Tauri WebView）通过它拿真实数据，而不是内联常量。

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;

use crate::json::Json;
use crate::registry::{self, Safety};
use crate::tools;

pub fn serve(root: PathBuf, port: u16) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("端口 {} 绑定失败: {}", port, e))?;
    println!("tuzhu-daemon 已启动: http://127.0.0.1:{}/health", port);
    println!("项目根: {}", root.display());
    // 定时任务没有独立调度器：每 15 秒问一次「有没有到点的」，最多跑一个（PLAN_v1 §12.2）。
    {
        let tick_root = root.clone();
        thread::spawn(move || loop {
            thread::sleep(std::time::Duration::from_secs(15));
            let r = active_project_root(&tick_root);
            let _ = tools::call(&r, "schedule.tick", &HashMap::new());
        });
    }
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let r = root.clone();
                thread::spawn(move || {
                    let _ = handle(s, &r);
                });
            }
            Err(e) => eprintln!("连接失败: {}", e),
        }
    }
    Ok(())
}

fn active_project_root(server_root: &PathBuf) -> PathBuf {
    match crate::store::active_project() {
        Ok(Some(p)) => {
            let p = PathBuf::from(&p.root);
            if p.is_dir() {
                p
            } else {
                server_root.clone()
            }
        }
        _ => server_root.clone(),
    }
}

fn handle(mut stream: TcpStream, server_root: &PathBuf) -> std::io::Result<()> {
    let (method, target, body, headers) = match read_http(&mut stream)? {
        Some(x) => x,
        None => return Ok(()),
    };
    // 静态界面永远从启动目录取；工具调用则跟随「当前项目」根目录。
    let active_root = active_project_root(server_root);
    let root: &PathBuf = &active_root;
    let method = method.as_str();
    let target = target.as_str();

    if method == "OPTIONS" {
        return respond(&mut stream, 204, "", "text/plain");
    }
    if method == "POST" {
        // 先解析 path（handle_upload 要用）
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (target, ""),
        };
        // —— 文件上传：不走 tools::call，直接解码 base64 写入 sandbox/uploads/
        if path == "/agent/upload" {
            return handle_upload(&mut stream, root, body.trim());
        }
        // —— 外部回调：独立分支，只认签名 + 时间窗 + 幂等，不走 confirm 闸门（v1 §17.3）
        if let Some(token) = path.strip_prefix("/channel/callback/") {
            return match crate::team::channel::callback(root, token, &headers, body.trim()) {
                Ok(v) => respond_json(&mut stream, 200, &v),
                Err(e) => respond_json(&mut stream, 400, &err_json(e.code, &e.message)),
            };
        }
        // 写入口全部走这里：必须带 confirm=1，参数可放 query 或 JSON body。
        let params = parse_query(query);
        let tool = match path {
            "/agent/stream" => "agent.stream".to_string(),
            "/agent/run" => "agent.run".to_string(),
            "/agent/orchestrate" => "agent.orchestrate".to_string(),
            "/agent/cancel" => "agent.cancel".to_string(),
            "/agent/config" => "agent.config".to_string(),
            "/agent/memory" => "agent.memory".to_string(),
            "/agent/local/start" => "agent.local.start".to_string(),
            "/rag/build" => "rag.build".to_string(),
            "/sandbox/run" => "sandbox.run".to_string(),
            "/mcp/refresh" => "mcp.refresh".to_string(),
            "/fs/write" => "fs.write".to_string(),
            "/skill/run" => "skill.run".to_string(),
            "/lab/run" => "lab.run".to_string(),
            "/lab/fea" => "lab.fea".to_string(),
            "/lab/iterate" => "lab.iterate".to_string(),
            "/lab/spec" => "lab.spec".to_string(),
            "/lab/mix" => "lab.mix".to_string(),
            "/lab/env" => "lab.env".to_string(),
            "/lab/evidence" => "lab.evidence".to_string(),
            "/lab/experiment" => "lab.experiment".to_string(),
            "/asset/pack" => "asset.pack".to_string(),
            "/asset/annotate" => "asset.annotate".to_string(),
            "/lab/advanced" => "lab.advanced".to_string(),
            "/lab/shell" => "lab.shell".to_string(),
            "/lab/motion" => "lab.motion".to_string(),
            "/lab/transient" => "lab.transient".to_string(),
            "/lab/aero" => "lab.aero".to_string(),
            "/lab/rainflow" => "lab.rainflow".to_string(),
            "/lab/case" => "lab.case.save".to_string(),
            "/project/create" => "project.create".to_string(),
            "/project/switch" => "project.switch".to_string(),
            "/model/routes" => "model.route.set".to_string(),
            "/setup/complete" => "setup.complete".to_string(),
            "/event/push" => "event.push".to_string(),
            "/mailbox/claim" => "mailbox.claim".to_string(),
            "/mailbox/done" => "mailbox.done".to_string(),
            "/agent/hire" => "team.agent.hire".to_string(),
            "/slot/assign" => "team.slot.assign".to_string(),
            "/msg/send" => "msg.send".to_string(),
            "/plan/cycle" => "plan.cycle".to_string(),
            "/plan/result" => "plan.result".to_string(),
            "/opinion/collect" => "opinion.collect".to_string(),
            "/opinion/submit" => "opinion.submit".to_string(),
            "/opinion/close" => "opinion.close".to_string(),
            "/meeting/open" => "meeting.open".to_string(),
            "/meeting/close" => "meeting.close".to_string(),
            "/decision/create" => "decision.create".to_string(),
            "/decision/decide" => "decision.decide".to_string(),
            "/schedule/save" => "schedule.save".to_string(),
            "/schedule/run" => "schedule.run".to_string(),
            "/channel/save" => "channel.save".to_string(),
            "/channel/test" => "channel.test".to_string(),
            _ => match registry::route("POST", path) {
                Some(r) => r.tool.clone(),
                None => {
                    return respond_json(
                        &mut stream,
                        405,
                        &err_json("method", "POST 只支持 /agent/* /fs/write /project/* /model/routes /setup/complete 和插件声明的路由"),
                    );
                }
            },
        };
        if params.get("confirm").map(|s| s.as_str()) != Some("1") {
            return respond_json(&mut stream, 400, &err_json("confirm", "缺少 confirm=1"));
        }
        let mut a: HashMap<String, String> = HashMap::new();
        for (k, v) in params.iter() {
            if k != "confirm" {
                a.insert(k.clone(), v.clone());
            }
        }
        if let Ok(Json::Obj(kv)) = crate::json::parse(body.trim()) {
            for (k, v) in kv {
                let s = match v {
                    Json::Str(s) => s,
                    Json::Bool(b) => {
                        if b {
                            "true".to_string()
                        } else {
                            "false".to_string()
                        }
                    }
                    Json::Num(n) => format!("{}", n),
                    Json::Null => String::new(),
                    other => other.to_compact(),
                };
                a.insert(k, s);
            }
        }
        // 流式对话走 SSE：TCP 连接直接当事件通道，返回后关闭
        if path == "/agent/stream" {
            return stream_agent(&mut stream, root, &a);
        }
        return respond_json(&mut stream, 200, &wrap(&tool, tools::call(root, &tool, &a)));
    }
    if method != "GET" {
        return respond_json(&mut stream, 405, &err_json("method", "只支持 GET / POST"));
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    let params = parse_query(query);

    // 内核自己托管界面：固定 http://127.0.0.1:7420/，不依赖 file:// 和跨域。
    if path == "/" {
        return serve_ui(&mut stream, server_root);
    }
    if path == "/favicon.ico" {
        return respond(&mut stream, 204, "", "text/plain");
    }
    // —— 静态文件服务：root 下的非 API 路径直接返回文件
    let api_prefixes = [
        "/api", "/exec", "/agent", "/project", "/fs", "/model", "/models",
        "/health", "/bench", "/physics", "/rig", "/gates", "/setup", "/mcp",
        "/tools", "/events", "/lint", "/audit", "/spec", "/workspace",
        "/skills", "/skill", "/asset", "/team",
    ];
    let is_api = api_prefixes.iter().any(|p| path.starts_with(p));
    if !is_api && path.len() > 1 {
        let rel = path.trim_start_matches('/');
        // 防路径穿越：归一化后不能以 .. 开头
        if !rel.contains("..") {
            let file = server_root.join(rel);
            if let Ok(meta) = fs::metadata(&file) {
                if meta.is_file() {
                    return serve_static(&mut stream, &file);
                }
            }
        }
    }
    // 通用 SSE：按 600ms 轮询一个只读工具，工具返回
    // {offset, lines:[...], running} 就逐行推送，running=false 时发 done。
    // 领域进度流（如 chain.stream）由插件提供，内核不认识具体业务。
    if path == "/events" {
        let tool = params.get("tool").cloned().unwrap_or_default();
        if tool.is_empty() {
            return respond_json(&mut stream, 400, &err_json("arg", "缺少 tool 参数"));
        }
        match registry::find(&tool) {
            Some(spec) if spec.safety == Safety::ReadOnly => {
                return stream_events(&mut stream, root, &tool, &params);
            }
            Some(_) => {
                return respond_json(
                    &mut stream,
                    400,
                    &err_json("safety", "/events 只支持只读工具"),
                );
            }
            None => {
                return respond_json(&mut stream, 404, &err_json("unknown_tool", "工具不存在"));
            }
        }
    }
    // SSE 的 GET 兜底（EventSource 不能带 body）：message/session 走 query
    if path == "/agent/stream" {
        if params.get("confirm").map(|s| s.as_str()) != Some("1") {
            return respond_json(&mut stream, 400, &err_json("confirm", "缺少 confirm=1"));
        }
        let mut a = HashMap::new();
        for (k, v) in params.iter() {
            if k != "confirm" {
                a.insert(k.clone(), v.clone());
            }
        }
        return stream_agent(&mut stream, root, &a);
    }
    if path == "/audit" {
        let mut a = HashMap::new();
        for k in ["limit", "action"] {
            if let Some(v) = params.get(k) {
                a.insert(k.to_string(), v.clone());
            }
        }
        return respond_json(
            &mut stream,
            200,
            &wrap("audit.list", tools::call(root, "audit.list", &a)),
        );
    }

    let body = match path {
        "/health" => {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("name", Json::Str("tuzhu-daemon".into()));
            o.set("version", Json::Str(env!("CARGO_PKG_VERSION").into()));
            o.set("root", Json::Str(root.display().to_string()));
            o.set(
                "server_root",
                Json::Str(server_root.display().to_string()),
            );
            o.set("tool_count", Json::Num(registry::all().len() as f64));
            o.set("builtin_count", Json::Num(registry::BUILTIN.len() as f64));
            o.set("plugins", registry::plugins_json());
            o.set("db", Json::Bool(crate::db::available()));
            match crate::store::active_project() {
                Ok(Some(p)) => {
                    o.set("project", Json::Str(p.slug));
                    o.set("project_name", Json::Str(p.name));
                }
                _ => {}
            }
            o.set(
                "ui",
                Json::Bool(server_root.join("ui").join("app").join("index.html").is_file()),
            );
            o
        }
        "/tools" => registry::tools_json(),
        "/skills" => {
            let mut a = HashMap::new();
            for k in ["domain"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("skill.list", tools::call(root, "skill.list", &a))
        }
        "/skill" => {
            let mut a = HashMap::new();
            for k in ["id"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("skill.get", tools::call(root, "skill.get", &a))
        }
        "/assets" => wrap("asset.list", tools::call(root, "asset.list", &HashMap::new())),
        "/asset" => {
            let mut a = HashMap::new();
            for k in ["name"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("asset.get", tools::call(root, "asset.get", &a))
        }
        "/agent/local" => wrap("agent.local", tools::call(root, "agent.local", &HashMap::new())),
        "/agent/config" => {
            let mut a = HashMap::new();
            a.insert("action".to_string(), "get".to_string());
            wrap("agent.config", tools::call(root, "agent.config", &a))
        }
        "/rag/stats" => wrap("rag.stats", tools::call(root, "rag.stats", &HashMap::new())),
        "/rag/search" => {
            let mut a = HashMap::new();
            for k in ["query", "q", "k", "path", "rerank"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("rag.search", tools::call(root, "rag.search", &a))
        }
        "/mcp/servers" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("refresh") {
                a.insert("refresh".to_string(), v.clone());
            }
            wrap("mcp.servers", tools::call(root, "mcp.servers", &a))
        }
        "/mcp/tools" => wrap("mcp.tools", tools::call(root, "mcp.tools", &HashMap::new())),
        "/projects" => wrap("project.list", tools::call(root, "project.list", &HashMap::new())),
        "/project" => wrap(
            "project.current",
            tools::call(root, "project.current", &HashMap::new()),
        ),
        "/setup" => wrap("setup.state", tools::call(root, "setup.state", &HashMap::new())),
        "/models/routes" => wrap(
            "model.routes",
            tools::call(root, "model.routes", &HashMap::new()),
        ),
        "/sessions" => wrap(
            "session.list",
            tools::call(root, "session.list", &HashMap::new()),
        ),
        "/team/state" => wrap(
            "team.state",
            tools::call(root, "team.state", &HashMap::new()),
        ),
        "/team/agents" => wrap(
            "team.state",
            tools::call(root, "team.state", &HashMap::new()),
        ),
        "/team/mail" => {
            let mut a = HashMap::new();
            for k in ["agent", "state", "limit"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("mailbox.list", tools::call(root, "mailbox.list", &a))
        }
        "/team/events" => {
            let mut a = HashMap::new();
            for k in ["kind", "status", "limit"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("event.list", tools::call(root, "event.list", &a))
        }
        "/team/msg" => {
            let mut a = HashMap::new();
            for k in ["room", "reader", "limit", "before"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("msg.list", tools::call(root, "msg.list", &a))
        }
        "/team/rooms" => {
            let mut a = HashMap::new();
            for k in ["reader"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("msg.rooms", tools::call(root, "msg.rooms", &a))
        }
        "/team/plan" => {
            let mut a = HashMap::new();
            for k in ["limit"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("plan.state", tools::call(root, "plan.state", &a))
        }
        "/team/opinions" => {
            let cycle = params.get("cycle").cloned().unwrap_or_default();
            match crate::team::opinion::read_opinions(root, &cycle) {
                Ok(v) => wrap("opinion.state", Ok(v)),
                Err(e) => wrap("opinion.state", Err(e)),
            }
        }
        "/team/decisions" => {
            let mut a = HashMap::new();
            for k in ["state", "limit"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("decision.pool", tools::call(root, "decision.pool", &a))
        }
        "/team/schedules" => wrap(
            "schedule.list",
            tools::call(root, "schedule.list", &HashMap::new()),
        ),
        "/team/channels" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("limit") {
                a.insert("limit".to_string(), v.clone());
            }
            wrap("channel.list", tools::call(root, "channel.list", &a))
        }
        "/team/stats" => {
            let mut a = HashMap::new();
            for k in ["dim", "range"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("stats.team", tools::call(root, "stats.team", &a))
        }
        "/team/thread" => {
            let mut a = HashMap::new();
            for k in ["msg_id", "chat_id"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("thread.context", tools::call(root, "thread.context", &a))
        }
        "/team/threads" => {
            let mut a = HashMap::new();
            for k in ["chat_id", "date"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("thread.list", tools::call(root, "thread.list", &a))
        }
        "/team/thread/replay" => {
            let mut a = HashMap::new();
            for k in ["chat_id", "date"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("thread.replay", tools::call(root, "thread.replay", &a))
        }
        "/agent/usage" => {
            let mut a = HashMap::new();
            for k in ["session", "limit"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("agent.usage", tools::call(root, "agent.usage", &a))
        }
        "/exec" => {
            let tool = params.get("tool").cloned().unwrap_or_default();
            match registry::find(&tool) {
                None => err_json("unknown_tool", "工具不存在"),
                Some(spec) if spec.safety != Safety::ReadOnly => {
                    err_json("safety", "HTTP 只允许只读工具；写操作请用 CLI 并加 --yes")
                }
                Some(_) => {
                    let mut a = HashMap::new();
                    for (k, v) in params.iter() {
                        if k != "tool" {
                            a.insert(k.clone(), v.clone());
                        }
                    }
                    wrap(&tool, tools::call(root, &tool, &a))
                }
            }
        }
        _ => {
            // 插件声明过的 GET 路由：参数按 describe 里的 params 白名单取，
            // 支持 if_param/if_tool 这种「同一路径按参数选不同工具」的入口。
            match registry::route("GET", path) {
                Some(r) => {
                    let mut a = HashMap::new();
                    for k in &r.params {
                        if let Some(v) = params.get(k) {
                            a.insert(k.clone(), v.clone());
                        }
                    }
                    let tool = match (&r.if_param, &r.if_tool) {
                        (Some(p), Some(t))
                            if a.get(p).map(|s| !s.is_empty()).unwrap_or(false) =>
                        {
                            t.as_str()
                        }
                        _ => r.tool.as_str(),
                    };
                    wrap(tool, tools::call(root, tool, &a))
                }
                None => {
                    return respond_json(&mut stream, 404, &err_json("not_found", "未知路由"));
                }
            }
        }
    };
    respond_json(&mut stream, 200, &body)
}

/// 读完整 HTTP 请求：头部一次读到空行，再按 Content-Length 读满 body。
/// agent.run 的对话历史可能有几十 KB，原来的单次 8KB 读会截断。
fn read_http(stream: &mut TcpStream) -> std::io::Result<Option<(String, String, String, HashMap<String, String>)>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end;
    loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            head_end = pos + 4;
            break;
        }
        if buf.len() > (1 << 20) {
            return Ok(None);
        }
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let mut content_len = 0usize;
    let mut headers: HashMap<String, String> = HashMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            if key.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            }
            headers.insert(key, v.trim().to_string());
        }
    }
    let mut body: Vec<u8> = buf[head_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    if body.len() > content_len {
        body.truncate(content_len);
    }
    Ok(Some((
        method,
        target,
        String::from_utf8_lossy(&body).to_string(),
        headers,
    )))
}

/// agent 流式对话：每个事件一行 `data: {json}`，最后补 done 或 error 再关闭连接。
/// 前端断开时写入失败，emit 返回 false，内核会停下工具循环。
fn stream_agent(
    stream: &mut TcpStream,
    root: &PathBuf,
    args: &HashMap<String, String>,
) -> std::io::Result<()> {
    use std::io::Write as _;
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\
          Cache-Control: no-cache\r\nConnection: keep-alive\r\n\
          Access-Control-Allow-Origin: *\r\nX-Accel-Buffering: no\r\n\r\n",
    )?;
    stream.flush()?;

    let mut emit = |ev: Json| -> bool {
        let payload = format!("data: {}\n\n", ev.to_compact());
        stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok()
    };
    match crate::agent::agent_run_stream(root, args, &mut emit) {
        Ok(v) => {
            let mut ev = Json::obj();
            ev.set("event", Json::Str("done".into()));
            ev.set("result", v);
            let _ = emit(ev);
        }
        Err(e) => {
            let mut ev = Json::obj();
            ev.set("event", Json::Str("error".into()));
            ev.set("code", Json::Str(e.code.into()));
            ev.set("message", Json::Str(e.message));
            let _ = emit(ev);
        }
    }
    Ok(())
}

/// 通用 SSE：每 600ms 调一次只读工具，把新增行推给前端。
///
/// 约定（插件按此实现自己的进度流工具）：
/// - 入参里会带上 `offset`（已推送的字节数，第一轮为 0）；
/// - 返回 `{offset, lines:[...], running:bool}`；
/// - `running=false` 时内核发 `event: done` 并关闭连接。
fn stream_events(
    stream: &mut TcpStream,
    root: &PathBuf,
    tool: &str,
    params: &HashMap<String, String>,
) -> std::io::Result<()> {
    use std::io::Write as _;
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\
          Cache-Control: no-cache\r\nConnection: keep-alive\r\n\
          Access-Control-Allow-Origin: *\r\nX-Accel-Buffering: no\r\n\r\n",
    )?;
    stream.flush()?;

    let mut offset = 0usize;
    for _ in 0..900 {
        let mut a: HashMap<String, String> = params.clone();
        a.remove("tool");
        a.insert("offset".to_string(), offset.to_string());
        match tools::call(root, tool, &a) {
            Ok(v) => {
                if let Some(lines) = v.get("lines").and_then(|x| x.as_arr()) {
                    for line in lines {
                        if let Some(s) = line.as_str() {
                            if stream
                                .write_all(format!("data: {}\n\n", s.replace('\n', " ")).as_bytes())
                                .is_err()
                            {
                                return Ok(());
                            }
                        }
                    }
                }
                if let Some(o) = v.get("offset").and_then(|x| x.as_f64()) {
                    offset = o.max(0.0) as usize;
                }
                if stream.flush().is_err() {
                    return Ok(());
                }
                if v.get("running").and_then(|x| x.as_bool()) == Some(false) {
                    let _ = stream.write_all(b"event: done\ndata: {}\n\n");
                    let _ = stream.flush();
                    return Ok(());
                }
            }
            Err(e) => {
                let mut ev = Json::obj();
                ev.set("code", Json::Str(e.code.into()));
                ev.set("message", Json::Str(e.message));
                let _ = stream.write_all(format!("event: error\ndata: {}\n\n", ev.to_compact()).as_bytes());
                let _ = stream.flush();
                return Ok(());
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(600));
    }
    Ok(())
}

/// 托管 `ui/app/index.html`。找不到时回一份中文说明页，而不是 404。
fn serve_ui(stream: &mut TcpStream, root: &PathBuf) -> std::io::Result<()> {    let p = root.join("ui").join("app").join("index.html");
    match std::fs::read_to_string(&p) {
        Ok(html) => respond(stream, 200, &html, "text/html; charset=utf-8"),
        Err(e) => {
            let msg = format!(
                "<!doctype html><meta charset=\"utf-8\">\
                 <body style=\"font:14px/1.9 system-ui;padding:48px;color:#d8d8d8;background:#15161a;max-width:760px\">\
                 <h2 style=\"color:#fff\">没找到界面文件</h2>\
                 <p>期望路径：<code>{}</code></p>\
                 <p>读取失败：{}</p>\
                 <p>把 <code>ui/app/index.html</code> 和 <code>tuzhu.exe</code> 放在同一个项目目录里，\
                 或者启动时加 <code>--root 项目根</code>。</p></body>",
                p.display(),
                e
            );
            respond(stream, 200, &msg, "text/html; charset=utf-8")
        }
    }
}

fn wrap(tool: &str, r: Result<Json, tools::ToolError>) -> Json {
    let mut o = Json::obj();
    o.set("tool", Json::Str(tool.into()));
    match r {
        Ok(v) => {
            o.set("ok", Json::Bool(true));
            o.set("data", v);
        }
        Err(e) => {
            o.set("ok", Json::Bool(false));
            let mut err = Json::obj();
            err.set("code", Json::Str(e.code.into()));
            err.set("message", Json::Str(e.message));
            o.set("error", err);
        }
    }
    o
}

/// 文件上传：接收 JSON {filename, data}（base64）→ 写入 sandbox/uploads/，防穿越。
fn handle_upload(stream: &mut TcpStream, root: &PathBuf, body: &str) -> std::io::Result<()> {
    let (filename, data_b64) = match crate::json::parse(body) {
        Ok(json_val) => {
            let f = json_val.get("filename").and_then(|v| v.as_str()).unwrap_or("upload.bin").to_string();
            let d = json_val.get("data").and_then(|v| v.as_str()).unwrap_or("").to_string();
            (f, d)
        }
        _ => return respond_json(stream, 400, &err_json("bad_body", "需要 JSON body: {filename, data(base64)}")),
    };
    // 只保留 basename，防路径穿越
    let safe_name = Path::new(&filename)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("upload.bin")
        .to_string();
    // base64 解码（纯标准库）
    use std::collections::VecDeque;
    fn b64_decode(s: &str) -> Option<Vec<u8>> {
        let table: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::new();
        let mut buf = VecDeque::new();
        for c in s.chars().filter(|c| !c.is_whitespace()) {
            if c == '=' { buf.push_back(None); continue; }
            let v = table.iter().position(|&t| t == c as u8)? as u8;
            buf.push_back(Some(v));
            if buf.len() == 4 {
                let b: Vec<Option<u8>> = buf.drain(..).collect();
                let triple = ((b[0]? as u32) << 18) | ((b[1]? as u32) << 12)
                    | ((b[2].unwrap_or(0) as u32) << 6) | (b[3].unwrap_or(0) as u32);
                out.push(((triple >> 16) & 0xFF) as u8);
                if b[2].is_some() { out.push(((triple >> 8) & 0xFF) as u8); }
                if b[3].is_some() { out.push((triple & 0xFF) as u8); }
            }
        }
        Some(out)
    }
    let bytes = match b64_decode(&data_b64) {
        Some(b) if !b.is_empty() => b,
        _ => return respond_json(stream, 400, &err_json("empty", "文件解码失败或为空")),
    };
    // 写到 sandbox/uploads/
    let dir = root.join("sandbox").join("uploads");
    if let Err(e) = fs::create_dir_all(&dir) {
        return respond_json(stream, 500, &err_json("mkdir", &format!("创建 uploads 目录失败: {}", e)));
    }
    let target = dir.join(&safe_name);
    if let Err(e) = fs::write(&target, &bytes) {
        return respond_json(stream, 500, &err_json("write", &format!("写入失败: {}", e)));
    }
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("filename", Json::Str(safe_name));
    o.set("bytes", Json::Num(bytes.len() as f64));
    o.set("path", Json::Str(target.display().to_string()));
    o.set("url", Json::Str(format!("/sandbox/uploads/{}", target.file_name().and_then(|s| s.to_str()).unwrap_or(""))));
    respond_json(stream, 200, &o)
}

/// 静态文件服务：读 root 下的文件，按扩展名猜 MIME。
fn serve_static(stream: &mut TcpStream, file: &Path) -> std::io::Result<()> {
    let bytes = match fs::read(file) {
        Ok(b) => b,
        Err(e) => {
            return respond(stream, 500, &format!("{{\"error\":\"read_failed\",\"msg\":\"{}\"}}", e), "application/json");
        }
    };
    let mime = guess_mime(file);
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-cache, must-revalidate\r\nConnection: close\r\n\r\n",
        mime, bytes.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()
}

/// 常用扩展名 → MIME 映射（覆盖 Three.js / Monaco / 纹理 / 模型）。
fn guess_mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()) {
        Some(ref e) if e == "html" || e == "htm" => "text/html; charset=utf-8",
        Some(ref e) if e == "css"              => "text/css; charset=utf-8",
        Some(ref e) if e == "js" || e == "mjs" => "application/javascript; charset=utf-8",
        Some(ref e) if e == "ts"               => "application/typescript; charset=utf-8",
        Some(ref e) if e == "json"             => "application/json; charset=utf-8",
        Some(ref e) if e == "wasm"             => "application/wasm",
        Some(ref e) if e == "glb"              => "model/gltf-binary",
        Some(ref e) if e == "gltf"             => "model/gltf+json",
        Some(ref e) if e == "stl"              => "model/stl",
        Some(ref e) if e == "obj"              => "text/plain",
        Some(ref e) if e == "fbx"              => "application/octet-stream",
        Some(ref e) if e == "png"              => "image/png",
        Some(ref e) if e == "jpg" || e == "jpeg" => "image/jpeg",
        Some(ref e) if e == "gif"              => "image/gif",
        Some(ref e) if e == "webp"             => "image/webp",
        Some(ref e) if e == "svg"              => "image/svg+xml",
        Some(ref e) if e == "ico"              => "image/x-icon",
        Some(ref e) if e == "pdf"              => "application/pdf",
        Some(ref e) if e == "mp4"              => "video/mp4",
        Some(ref e) if e == "wav"              => "audio/wav",
        Some(ref e) if e == "py"               => "text/x-python; charset=utf-8",
        Some(ref e) if e == "rs"               => "text/x-rust; charset=utf-8",
        Some(ref e) if e == "toml"             => "application/toml; charset=utf-8",
        Some(ref e) if e == "yaml" || e == "yml" => "text/yaml; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn err_json(code: &str, message: &str) -> Json {
    let mut o = Json::obj();
    o.set("ok", Json::Bool(false));
    let mut err = Json::obj();
    err.set("code", Json::Str(code.into()));
    err.set("message", Json::Str(message.into()));
    o.set("error", err);
    o
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &s[i + 1..i + 3];
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn respond_json(stream: &mut TcpStream, code: u16, body: &Json) -> std::io::Result<()> {
    respond(stream, code, &body.to_compact(), "application/json; charset=utf-8")
}

fn respond(stream: &mut TcpStream, code: u16, body: &str, ctype: &str) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: *\r\nConnection: close\r\n\r\n",
        code,
        reason,
        ctype,
        body.as_bytes().len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}
