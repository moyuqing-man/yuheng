//! 本地 HTTP / JSON 服务：只监听 127.0.0.1，默认仅暴露只读工具。
//! 前端（或以后的 Tauri WebView）通过它拿真实数据，而不是内联常量。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use yuheng_daemon::fsutil;
use yuheng_daemon::json::{self, Json};
use yuheng_daemon::notify;
use yuheng_daemon::rules;
use yuheng_daemon::security::{self, ApprovalStore, COOKIE_NAME};

use crate::registry::{self, Safety};
use crate::tools;

/// 服务进程内共享的安全上下文（每连接轻量克隆）。
#[derive(Clone)]
struct Ctx {
    /// 启动时生成的 session token，只通过 HttpOnly SameSite=Strict Cookie 下发
    token: String,
    /// 一次性审批令牌表（工具 + 参数摘要 + 过期 + 核销）
    approvals: Arc<ApprovalStore>,
    port: u16,
    /// 静态 UI 根；默认与项目根相同，隔离冒烟/便携模式可单独覆盖。
    server_root: PathBuf,
    /// 启动项目根；活动项目失效或数据库不可用时作为工具根回退。
    project_root: PathBuf,
}

impl Ctx {
    fn new(project_root: PathBuf, server_root: PathBuf, port: u16) -> Ctx {
        Ctx {
            token: security::random_token_hex(),
            approvals: Arc::new(ApprovalStore::new(120.0)),
            port,
            server_root,
            project_root,
        }
    }
}

pub fn serve(root: PathBuf, port: u16, ui_root: Option<PathBuf>) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("端口 {} 绑定失败: {}", port, e))?;
    let server_root = ui_root.unwrap_or_else(|| root.clone());
    let ctx = Ctx::new(root.clone(), server_root.clone(), port);
    println!("yuheng-daemon 已启动: http://127.0.0.1:{}/health", port);
    println!("项目根: {}", root.display());
    println!("安全基线: 会话令牌仅通过 HttpOnly SameSite=Strict Cookie 下发（GET / 获取）；写操作需一次性审批令牌");
    // 定时任务没有独立调度器：每 15 秒问一次「有没有到点的」，最多跑一个（PLAN_v1 §12.2）。
    {
        let tick_root = root.clone();
        thread::spawn(move || {
            scan_notifications(&active_project_root(&tick_root));
            loop {
                thread::sleep(std::time::Duration::from_secs(15));
                let r = active_project_root(&tick_root);
                let _ = tools::call(&r, "schedule.tick", &HashMap::new());
                let _ = tools::call(&r, "assistant.tick", &HashMap::new());
                scan_notifications(&r);
            }
        });
    }
    // 手机端 /m（PC-39）：独立局域网端口，只暴露 /m 页面与 /m/api/*（无云中继；主端口仍只听 127.0.0.1）
    // 设 YUHENG_MOBILE_PORT=0/off 可关闭独立局域网监听（公网部署时只经反向代理走主端口）
    let mobile_port_raw = std::env::var("YUHENG_MOBILE_PORT").ok();
    let mobile_lan_off = matches!(
        mobile_port_raw.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0") | Some("off") | Some("none")
    );
    if !mobile_lan_off {
        let mr = root.clone();
        let msr = server_root.clone();
        let mport: u16 = mobile_port_raw
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| port.saturating_add(1).max(1024));
        thread::spawn(move || {
            if let Err(e) = crate::mobile::serve_lan(mr, msr, mport) {
                eprintln!("[mobile] {}", e);
            }
        });
    }
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let c = ctx.clone();
                thread::spawn(move || handle_guarded(s, &c));
            }
            Err(e) => eprintln!("连接失败: {}", e),
        }
    }
    Ok(())
}

fn active_project_root(project_root: &PathBuf) -> PathBuf {
    match crate::store::active_project() {
        Ok(Some(p)) => {
            let p = PathBuf::from(&p.root);
            if p.is_dir() {
                p
            } else {
                project_root.clone()
            }
        }
        _ => project_root.clone(),
    }
}

fn handle(stream: TcpStream, ctx: &Ctx) -> std::io::Result<()> {
    // 静态 UI 使用独立 server_root；工具调用跟随「当前项目」根目录。
    let active_root = active_project_root(&ctx.project_root);
    handle_at(stream, ctx, &active_root)
}

/// debug/unwind 下的最后线程边界；release 使用 panic=abort，catch_unwind 不生效，
/// 因此外部输入必须在解析阶段显式返回错误。AssertUnwindSafe 只用于连接任务：
/// panic 后丢弃该连接，不重试请求，也不继续使用本次请求的局部参数。
fn handle_guarded(stream: TcpStream, ctx: &Ctx) {
    let mut response_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let job = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(stream, ctx)));
    match job {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {}
        Err(_) => {
            let _ = respond_json(
                &mut response_stream,
                500,
                &err_json("internal_error", "连接处理发生内部错误；连接已关闭"),
            );
        }
    }
}

/// 处理一个 HTTP 连接：`root` 是工具调用用的项目根（单测可直接指定，不碰全局当前项目）。
fn handle_at(mut stream: TcpStream, ctx: &Ctx, root: &PathBuf) -> std::io::Result<()> {
    let (method, target, body, headers) = match read_http_request(&mut stream) {
        Ok(Some(x)) => x,
        Ok(None) => return Ok(()),
        Err(error) => return reject_http_parse(&mut stream, error),
    };
    let method = method.as_str();
    let target = target.as_str();
    let server_root = &ctx.server_root;

    if method == "OPTIONS" {
        // 不返回任何 CORS 允许头：跨源预检直接失败
        return respond(&mut stream, 204, "", "text/plain");
    }
    if method == "POST" {
        // 先解析 path（handle_upload 要用）
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (target, ""),
        };
        if parse_query(query).is_none() {
            return respond_json(
                &mut stream,
                400,
                &err_json("bad_query", "query 含非法百分号编码或 UTF-8；连接已关闭"),
            );
        }
        // —— 外部回调：独立分支，只认签名 + 时间窗 + 幂等，不走会话令牌 / confirm 闸门（签名逻辑保留）
        if let Some(token) = path.strip_prefix("/channel/callback/") {
            return match crate::team::channel::callback(root, token, &headers, body.trim()) {
                Ok(v) => respond_json(&mut stream, 200, &v),
                Err(e) => respond_json(&mut stream, 400, &err_json(e.code, &e.message)),
            };
        }
        // —— 连接器 OAuth 回调 / 入站 Webhook：保留模块内既有的 state、签名、
        // 时间窗、限流与幂等机制；它们不是浏览器管理请求，不能强加会话 Cookie。
        // 其余 /connectors*、/pricing* 管理请求必须先通过下面的同源 + Session 校验。
        if connector_post_has_independent_auth(path) {
            if let Some((code, v)) =
                crate::connector::routes::handle(root, "POST", path, query, &headers, body.trim())
            {
                return respond_json(&mut stream, code, &v);
            }
        }
        // —— PC-04 安全基线：Origin / Sec-Fetch-Site 同源校验 + Session Cookie
        let origin = headers.get("origin").map(|s| s.as_str());
        let site = headers.get("sec-fetch-site").map(|s| s.as_str());
        if !security::same_origin_ok(origin, site, ctx.port) {
            return respond_json(
                &mut stream,
                403,
                &err_json(
                    "cross_origin",
                    "跨源请求被拒绝：只接受本机同源请求（Origin / Sec-Fetch-Site 校验失败）",
                ),
            );
        }
        let cookie_hdr = headers.get("cookie").map(|s| s.as_str()).unwrap_or("");
        let got_tok = security::parse_cookie(cookie_hdr, COOKIE_NAME);
        if !security::token_matches(&ctx.token, got_tok.as_deref()) {
            return respond_json(
                &mut stream,
                403,
                &err_json(
                    "auth_required",
                    "缺少或无效的会话令牌 Cookie：请从 daemon 托管的页面访问，或先 GET / 获取 Cookie",
                ),
            );
        }
        // —— 已通过同源 + Session 的连接器 / 采购管理请求。
        // 该模块可能接收表单或各平台原始回调，保持其既有 body 解析协议。
        if let Some((code, v)) =
            crate::connector::routes::handle(root, "POST", path, query, &headers, body.trim())
        {
            return respond_json(&mut stream, code, &v);
        }
        // 核心管理/工具路由的非空请求体必须是完整 UTF-8 JSON；空 body 仍允许 query 参数形式。
        if !body.trim().is_empty() {
            if let Err(error) = json::parse(body.trim()) {
                return respond_json(
                    &mut stream,
                    400,
                    &err_json("bad_json", &format!("请求 body 不是完整合法 JSON：{}", error)),
                );
            }
        }
        // —— 文件上传：不走 tools::call，直接解码 base64 写入 sandbox/uploads/（带大小/扩展名限制）
        if path == "/agent/upload" {
            return handle_upload(&mut stream, root, body.trim());
        }
        // —— 控制面路由：只需要会话令牌 + 同源（不执行写工具，不消耗一次性审批）
        let ctl_args: HashMap<String, String> = merge_query_body(query, &body);
        match path {
            "/approval/issue" => {
                return respond_json(&mut stream, 200, &handle_approval_issue(ctx, root, &body))
            }
            "/notifications/read" => {
                return respond_json(&mut stream, 200, &handle_notif_read(root, &body))
            }
            "/notifications/settings" => {
                return respond_json(&mut stream, 200, &handle_notif_settings(root, &body))
            }
            "/notifications/add" => {
                return respond_json(&mut stream, 200, &handle_notif_add(root, &body))
            }
            "/approvals/decide" => {
                return respond_json(&mut stream, 200, &handle_approval_decide(root, &ctl_args))
            }
            "/approvals/batch" => {
                return respond_json(
                    &mut stream,
                    200,
                    &handle_approval_batch(root, &body, &ctl_args),
                )
            }
            "/approval/rules" => return handle_rules_post(&mut stream, root, &body, &ctl_args),
            "/session/manage" => {
                let r = crate::workspace::session_manage(root, &ctl_args);
                return respond_json(&mut stream, 200, &wrap("session.manage", r));
            }
            "/project/manage" => {
                let r = crate::workspace::project_manage(root, &ctl_args);
                return respond_json(&mut stream, 200, &wrap("project.manage", r));
            }
            "/doctor/fix" => {
                let fx = crate::doctor::fix(root);
                crate::audit::log(
                    root,
                    "doctor.fix",
                    &[
                        (
                            "actions",
                            Json::Num(fx.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0)),
                        ),
                        ("ok", Json::Bool(true)),
                    ],
                );
                let rep = crate::doctor::report(root, ctx.port, false);
                let mut o = Json::obj();
                o.set("ok", Json::Bool(true));
                o.set("fix", fx);
                o.set("report", rep);
                return respond_json(&mut stream, 200, &o);
            }
            _ => {}
        }
        // 写/执行工具入口：参数可放 query 或 JSON body。
        let params = parse_query(query).unwrap_or_default();
        let tool = match path {
            "/agent/stream" => "agent.stream".to_string(),
            "/agent/run" => "agent.run".to_string(),
            "/agent/orchestrate" => "agent.orchestrate".to_string(),
            "/agent/cancel" => "agent.cancel".to_string(),
            "/agent/config" => "agent.config".to_string(),
            "/agent/context/compress" => "agent.context.compress".to_string(),
            "/agent/memory" => "agent.memory".to_string(),
            "/agent/answer" => "agent.answer".to_string(),
            "/plugin/install" => "plugin.install".to_string(),
            "/plugin/update" => "plugin.update".to_string(),
            "/plugin/uninstall" => "plugin.uninstall".to_string(),
            "/plugin/enable" => "plugin.enable".to_string(),
            "/plugin/disable" => "plugin.disable".to_string(),
            "/voice/upload" => "voice.upload".to_string(),
            "/voice/transcribe" => "voice.transcribe".to_string(),
            "/voice/summarize" => "voice.summarize".to_string(),
            "/voice/choose" => "voice.choose".to_string(),
            "/voice/delete" => "voice.delete".to_string(),
            "/device/pair/start" => "device.pair.start".to_string(),
            "/device/pair/claim" => "device.pair.claim".to_string(),
            "/device/revoke" => "device.revoke".to_string(),
            "/mobile/decide" => "mobile.decide".to_string(),
            "/agent/local/start" => "agent.local.start".to_string(),
            "/agent/local/stop" => "agent.local.stop".to_string(),
        "/deps/fetch" => "deps.fetch".to_string(),
            "/rag/build" => "rag.build".to_string(),
            "/sandbox/run" => "sandbox.run".to_string(),
            "/mcp/refresh" => "mcp.refresh".to_string(),
            "/fs/write" => "fs.write".to_string(),
            "/fs/edit" => "fs.edit".to_string(),
            "/fs/mv" => "fs.mv".to_string(),
            "/fs/rm" => "fs.rm".to_string(),
            "/shell/run" => "shell.run".to_string(),
            "/shell/status" => "shell.status".to_string(),
            "/todo/set" => "todo.set".to_string(),
            "/todo/get" => "todo.get".to_string(),
            "/memory/add" => "memory.add".to_string(),
            "/memory/read" => "memory.read".to_string(),
            "/tool/search" => "tool.search".to_string(),
            "/tool/load" => "tool.load".to_string(),
            "/tool/unload" => "tool.unload".to_string(),
            "/tool/call" => "tool.call".to_string(),
            "/task/explore" => "task.explore".to_string(),
            "/backup/restore" => "backup.restore".to_string(),
            "/skill/run" => "skill.run".to_string(),
            "/skill/dryrun" => "skill.dryrun".to_string(),
            "/skill/import" => "skill.import".to_string(),
            "/skill/review" => "skill.review".to_string(),
            "/skill/delete" => "skill.delete_draft".to_string(),
            "/skill/lock" => "skill.lock".to_string(),
            "/skill/merge" => "skill.merge".to_string(),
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
            "/assembly/check" => "assembly.check".to_string(),
            "/lab/assembly" => "lab.assembly".to_string(),
            "/lab/multibody" => "lab.multibody".to_string(),
            "/lab/part_fea" => "lab.part_fea".to_string(),
            "/lab/shell" => "lab.shell".to_string(),
            "/lab/motion" => "lab.motion".to_string(),
            "/lab/transient" => "lab.transient".to_string(),
            "/lab/aero" => "lab.aero".to_string(),
            "/lab/rainflow" => "lab.rainflow".to_string(),
            "/lab/case" => "lab.case.save".to_string(),
            "/fwlab/build" => "fwlab.build".to_string(),
            "/fwlab/prepare" => "fwlab.prepare".to_string(),
            "/fwlab/identify" => "fwlab.identify".to_string(),
            "/fwlab/run" => "fwlab.run".to_string(),
            "/fwlab/cancel" => "fwlab.cancel".to_string(),
            "/fwlab/export" => "fwlab.export".to_string(),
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
            "/msg/ask" => "msg.ask".to_string(),
            "/plan/cycle" => "plan.cycle".to_string(),
            "/plan/result" => "plan.result".to_string(),
            "/opinion/collect" => "opinion.collect".to_string(),
            "/opinion/submit" => "opinion.submit".to_string(),
            "/opinion/close" => "opinion.close".to_string(),
            "/meeting/open" => "meeting.open".to_string(),
            "/meeting/speak" => "meeting.speak".to_string(),
            "/meeting/close" => "meeting.close".to_string(),
            "/decision/create" => "decision.create".to_string(),
            "/decision/decide" => "decision.decide".to_string(),
            "/schedule/save" => "schedule.save".to_string(),
            "/schedule/run" => "schedule.run".to_string(),
            "/channel/save" => "channel.save".to_string(),
            "/channel/test" => "channel.test".to_string(),
            "/assistant/suggest" => "assistant.suggest".to_string(),
            "/assistant/remind" => "assistant.remind".to_string(),
            "/assistant/goal" => "assistant.goal".to_string(),
            "/assistant/mode" => "assistant.mode".to_string(),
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
        let mut a: HashMap<String, String> = HashMap::new();
        for (k, v) in params.iter() {
            if k != "confirm" && k != "approval" && k != "approval_id" && k != "_fwlab_ticket" {
                a.insert(k.clone(), v.clone());
            }
        }
        if let Ok(v) = json::parse(body.trim()) {
            if let Some(kv) = v.as_obj() {
                for (k, val) in kv {
                    if k != "confirm" && k != "approval" && k != "approval_id" && k != "_fwlab_ticket" {
                        a.insert(k.clone(), json_scalar(val));
                    }
                }
            }
        }
        let approval_id = ctl_args
            .get("approval")
            .or_else(|| ctl_args.get("approval_id"))
            .cloned()
            .filter(|s| !s.is_empty());
        if path == "/backup/restore" {
            // 恢复也是写操作：同样走一次性审批令牌 / 自动规则
            let id = a.get("id").cloned().unwrap_or_default();
            if id.is_empty() {
                return respond_json(&mut stream, 400, &err_json("arg", "缺少备份 id"));
            }
            let mut rargs: HashMap<String, String> = HashMap::new();
            rargs.insert("id".to_string(), id.clone());
            let ctx_label = match redeem_or_rule(
                ctx,
                root,
                "backup.restore",
                Safety::WritesFs.code(),
                &rargs,
                approval_id.as_deref(),
                &mut a,
            ) {
                Ok(l) => l,
                Err(resp) => return respond_json(&mut stream, 403, &resp),
            };
            return match fsutil::restore_backup(root, &id, &ctx_label) {
                Ok(v) => respond_json(&mut stream, 200, &wrap("backup.restore", Ok(v))),
                Err(e) => respond_json(&mut stream, 200, &wrap("backup.restore", Err(e))),
            };
        }
        let safety = registry::find(&tool)
            .map(|s| s.safety)
            .unwrap_or(Safety::WritesFs);
        let raw_args = a.clone();
        if tool == "fwlab.run"
            && a.get("mode").map(String::as_str) == Some("flash")
            && a.get("physical_confirm").map(|v| v == "true" || v == "1") != Some(true)
        {
            return respond_json(
                &mut stream,
                400,
                &err_json(
                    "FW_PHYSICAL_CONFIRM_REQUIRED",
                    "真实 flash 必须 physical_confirm=true；一次性审批不能替代显式物理确认",
                ),
            );
        }
        if let Err(resp) = redeem_or_rule(
            ctx,
            root,
            &tool,
            safety.code(),
            &raw_args,
            approval_id.as_deref(),
            &mut a,
        ) {
            return respond_json(&mut stream, 403, &resp);
        }
        if tool == "fwlab.run" && a.get("mode").map(String::as_str) == Some("flash") {
            match crate::fwapproval::issue_after_approval(root, &tool, &a) {
                Ok(Some(ticket_id)) => {
                    a.insert("_fwlab_ticket".into(), ticket_id);
                }
                Ok(None) => {}
                Err(message) => {
                    return respond_json(
                        &mut stream,
                        500,
                        &err_json("FW_APPROVAL_TICKET_WRITE", &message),
                    );
                }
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
    let Some(params) = parse_query(query) else {
        return respond_json(
            &mut stream,
            400,
            &err_json("bad_query", "query 含非法百分号编码或 UTF-8；连接已关闭"),
        );
    };

    // GET path 只在这里解码、规范化一次；后续精确路由、前缀分类和静态解析共用结果。
    // query 已单独切出，仍由 parse_query 按原规则处理（'+' 表示空格）。
    let decoded_path = match percent_decode_path(path) {
        Ok(p) => p,
        Err(error) => return reject_static(&mut stream, "route", error),
    };
    let normalized_path = match normalize_request_path(&decoded_path) {
        Ok(p) => p,
        Err(error) => return reject_static(&mut stream, "route", error),
    };
    let path = normalized_path.as_str();

    // SEC-02：GET 默认拒绝匿名读取，只有下表明确公开的 UI / 健康检查 /
    // 工具元信息例外。授权必须在连接器、静态回退、SSE 和插件路由分发之前完成。
    let access = get_access(path, &params);
    if access != GetAccess::Public {
        let origin = headers.get("origin").map(|s| s.as_str());
        let site = headers.get("sec-fetch-site").map(|s| s.as_str());
        if !security::same_origin_ok(origin, site, ctx.port) {
            return respond_json(
                &mut stream,
                403,
                &err_json("cross_origin", "跨源只读请求被拒绝：只接受同源页面或无 Origin 的本机客户端"),
            );
        }
        if !get_auth_ok(ctx, &headers) {
            return respond_json(
                &mut stream,
                403,
                &err_json(
                    "auth_required",
                    "需要有效的会话令牌 Cookie：请先打开同源页面 GET /，浏览器会自动保存 HttpOnly Cookie",
                ),
            );
        }
        if access == GetAccess::OneTimeApproval
            && !params
                .get("approval")
                .or_else(|| params.get("approval_id"))
                .map(|s| !s.is_empty())
                .unwrap_or(false)
        {
            return respond_json(
                &mut stream,
                403,
                &err_json(
                    "approval_required",
                    "批准执行需要一次性审批令牌：先 POST /approval/issue 绑定工具 agent.stream 与参数",
                ),
            );
        }
    }

    // —— 统一连接器 / 采购授权（S8）：GET /connectors*、/pricing/*
    if let Some((code, v)) =
        crate::connector::routes::handle(root, "GET", path, query, &headers, "")
    {
        return respond_json(&mut stream, code, &v);
    }

    // 内核自己托管界面：固定 http://127.0.0.1:7420/，不依赖 file:// 和跨域。
    if path == "/" {
        return serve_ui(&mut stream, server_root, Some(&ctx.token));
    }
    let path_lower = path.to_ascii_lowercase();
    if path_lower == "/favicon.ico" {
        return respond(&mut stream, 204, "", "text/plain");
    }
    // —— 手机端 PWA 静态页（主端口也托管一份，方便本机预览；手机走独立局域网端口）
    // 授权分类同样使用小写；这里必须用同一口径，避免 /M/... 落入项目静态根。
    if path_lower == "/m" || path_lower == "/m/" || path_lower.starts_with("/m/") {
        let rel = if path_lower == "/m" || path_lower == "/m/" {
            "index.html"
        } else {
            // 只剥离 3 个 ASCII 字符的 "/m/"，保留原文件名大小写。
            &path[3..]
        };
        let rel = match normalize_request_path(rel) {
            Ok(rel) if rel == "." => "index.html".to_string(),
            Ok(rel) => rel,
            Err(err) => return reject_static(&mut stream, "mobile", err),
        };
        let mobile_root = server_root.join("ui").join("app").join("m");
        match resolve_static(&mobile_root, &rel) {
            Ok(file) => return serve_static(&mut stream, &file, None),
            Err(err) => return reject_static(&mut stream, "mobile", err),
        }
    }
    // —— 静态文件服务：root 下的非 API 路径直接返回文件
    let api_prefixes = [
        "/api", "/exec", "/agent", "/project", "/fs", "/model", "/models",
        "/health", "/bench", "/physics", "/rig", "/gates", "/setup", "/mcp",
        "/tools", "/events", "/lint", "/audit", "/spec", "/workspace",
        "/skills", "/skill", "/asset", "/team", "/connectors", "/pricing",
        "/notifications", "/approval", "/approvals", "/backup", "/doctor",
        "/fwlab",
    ];
    // Windows 文件系统通常不区分大小写；分类也使用 ASCII 小写，避免 /AUDIT/... 绕过。
    let is_api = api_prefixes.iter().any(|p| path_lower.starts_with(p));
    let mut static_not_found = false;
    if !is_api && path.len() > 1 {
        // UI 外壳与项目数据严格分根：项目 root 中的 ui/ 不得顶替发布 UI。
        let ui_shell = path_lower.starts_with("/ui/")
            || matches!(
                path_lower.as_str(),
                "/manifest.webmanifest" | "/sw.js" | "/icon.svg"
            );
        let mut primary_roots: Vec<(&PathBuf, &str)> = Vec::new();
        let mut fixture_roots: Vec<PathBuf> = Vec::new();
        if ui_shell {
            primary_roots.push((server_root, "static"));
        } else {
            // 项目数据只从活动项目 root 解析。即使该 root 失效，也绝不把整个
            // UI/发布根当成项目数据根；下面仅允许显式 fixtures/demo 候选。
            primary_roots.push((root, "static"));
            // PC-06：项目与发布包的 fixtures/demo 分别作为独立 canonical root，
            // 不把两个根拼成一个路径，也不共享 containment 检查结果。
            fixture_roots.push(root.join("fixtures").join("demo"));
            if root != server_root {
                fixture_roots.push(server_root.join("fixtures").join("demo"));
            }
        }

        for (base, scope) in primary_roots {
            match resolve_static(base, path) {
                Ok(file) => return serve_static(&mut stream, &file, Some(&ctx.token)),
                Err(StaticPathError::Invalid) => {
                    return reject_static(&mut stream, scope, StaticPathError::Invalid);
                }
                Err(StaticPathError::Outside) => {
                    return reject_static(&mut stream, scope, StaticPathError::Outside);
                }
                Err(StaticPathError::NotFound) => {}
            }
        }
        for fallback_root in &fixture_roots {
            match resolve_static(fallback_root, path) {
                Ok(file) => return serve_static(&mut stream, &file, Some(&ctx.token)),
                Err(StaticPathError::Invalid) => {
                    return reject_static(&mut stream, "fixture", StaticPathError::Invalid);
                }
                Err(StaticPathError::Outside) => {
                    return reject_static(&mut stream, "fixture", StaticPathError::Outside);
                }
                Err(StaticPathError::NotFound) => {}
            }
        }
        static_not_found = true;
        // 普通文件不存在时继续走插件 GET 路由（例如未列入 api_prefixes 的 /scene、/chain/state）。
    }
    // 公开的只有实际存在的 UI 文件，不是同名前缀下的动态插件路由。
    // 例如未来插件注册 /ui/status，静态未命中后仍必须重新经过会话校验。
    if access == GetAccess::Public && registry::route("GET", path).is_some() {
        let origin = headers.get("origin").map(|s| s.as_str());
        let site = headers.get("sec-fetch-site").map(|s| s.as_str());
        if !security::same_origin_ok(origin, site, ctx.port) || !get_auth_ok(ctx, &headers) {
            return respond_json(
                &mut stream,
                403,
                &err_json("auth_required", "该路径不是公开静态资源，需要有效的会话 Cookie"),
            );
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
        // PC-04：SSE 同样要求会话令牌 + 同源（EventSource 自动带同源 HttpOnly Cookie）
        if !get_auth_ok(ctx, &headers) {
            return respond_json(
                &mut stream,
                403,
                &err_json("auth_required", "需要有效的会话令牌 Cookie（请从 daemon 页面访问）"),
            );
        }
        let mut a = HashMap::new();
        for (k, v) in params.iter() {
            if k != "confirm" && k != "approval" && k != "approval_id" {
                a.insert(k.clone(), v.clone());
            }
        }
        if a.get("approve").map(|s| s.as_str()) == Some("1") {
            // 批准挂起工具会真实执行写操作：需要一次性审批令牌（绑定工具 agent.stream + 参数）
            let id = params
                .get("approval")
                .or_else(|| params.get("approval_id"))
                .cloned()
                .unwrap_or_default();
            if id.is_empty() {
                return respond_json(
                    &mut stream,
                    403,
                    &err_json(
                        "approval_required",
                        "批准执行需要一次性审批令牌：先 POST /approval/issue 绑定工具 agent.stream 与参数",
                    ),
                );
            }
            if let Err(e) = ctx.approvals.redeem(&id, "agent.stream", &a) {
                return respond_json(&mut stream, 403, &err_json(e.code(), e.message()));
            }
        }
        return stream_agent(&mut stream, root, &a);
    }
    // —— 审计中心（PC-36）：筛选 / 详情 / Diff / 导出
    if path == "/audit" {
        let q = audit_query_from(&params);
        return respond_json(&mut stream, 200, &crate::audit::query(root, &q));
    }
    if path == "/audit/detail" {
        let line = params
            .get("line")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(usize::MAX);
        return respond_json(&mut stream, 200, &audit_detail_json(root, line));
    }
    if path == "/audit/export" {
        let q = audit_query_from(&params);
        let format = params
            .get("format")
            .cloned()
            .unwrap_or_else(|| "jsonl".to_string());
        let body_out = crate::audit::export(root, &format, &q);
        let (ctype, ext) = match format.as_str() {
            "csv" => ("text/csv; charset=utf-8", "csv"),
            "json" => ("application/json; charset=utf-8", "json"),
            _ => ("application/x-ndjson; charset=utf-8", "jsonl"),
        };
        return respond_download(
            &mut stream,
            200,
            ctype,
            &format!("yuheng-audit-export.{}", ext),
            &body_out,
        );
    }
    if path == "/backup/list" {
        let limit = params
            .get("limit")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(100);
        let mut v = fsutil::list_backups(root, limit);
        v.set("ok", Json::Bool(true));
        return respond_json(&mut stream, 200, &v);
    }
    if path == "/backup/diff" {
        let id = params.get("id").cloned().unwrap_or_default();
        return respond_json(&mut stream, 200, &backup_diff_json(root, &id));
    }
    // —— 审批中心（PC-31）
    if path == "/approvals" || path == "/approval/rules" {
        let pending = crate::approvals::list_pending(root);
        let mut o = Json::obj();
        o.set("ok", Json::Bool(true));
        o.set("count", Json::Num(pending.len() as f64));
        o.set("pending", Json::Arr(pending));
        o.set("rules", rules::list_rules_json(root));
        o.set("policy", rules_policy_json());
        return respond_json(&mut stream, 200, &o);
    }
    // —— 通知中心（PC-32）
    if path == "/notifications" {
        let limit = params
            .get("limit")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(50);
        let unread_only = params
            .get("unread")
            .map(|s| s == "1" || s == "true")
            .unwrap_or(false);
        let (entries, unread) = notify::list(root, limit, unread_only);
        let mut o = Json::obj();
        o.set("ok", Json::Bool(true));
        o.set("unread", Json::Num(unread as f64));
        o.set("count", Json::Num(entries.len() as f64));
        o.set("entries", Json::Arr(entries));
        o.set("settings", notify::load_settings(root).to_json());
        return respond_json(&mut stream, 200, &o);
    }
    if path == "/notifications/settings" {
        let mut o = Json::obj();
        o.set("ok", Json::Bool(true));
        o.set("settings", notify::load_settings(root).to_json());
        return respond_json(&mut stream, 200, &o);
    }
    if path == "/notifications/stream" {
        if !get_auth_ok(ctx, &headers) {
            return respond_json(
                &mut stream,
                403,
                &err_json("auth_required", "需要有效的会话令牌 Cookie"),
            );
        }
        return stream_notifications(&mut stream, root);
    }
    // —— 环境自检（PC-38）
    if path == "/doctor" {
        let redact = params
            .get("redact")
            .map(|s| s == "1" || s == "true")
            .unwrap_or(false);
        let mut v = crate::doctor::report(root, ctx.port, redact);
        v.set("ok", Json::Bool(true));
        return respond_json(&mut stream, 200, &v);
    }

    let body = match path {
        "/health" => {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("name", Json::Str("yuheng-daemon".into()));
            o.set("version", Json::Str(env!("CARGO_PKG_VERSION").into()));
            o.set("root", Json::Str(root.display().to_string()));
            o.set(
                "server_root",
                Json::Str(server_root.display().to_string()),
            );
            o.set(
                "project_root",
                Json::Str(root.display().to_string()),
            );
            o.set(
                "ui_root",
                Json::Str(server_root.display().to_string()),
            );
            o.set("tool_count", Json::Num(registry::all().len() as f64));
            o.set("builtin_count", Json::Num(registry::BUILTIN.len() as f64));
            o.set("plugins", registry::plugins_json());
            let db_health = crate::db::health();
            // 兼容旧字段：db 现在表示当前数据库可打开且可写；SQLite 库是否存在另见 db_available。
            o.set("db", Json::Bool(db_health.available));
            o.set("db_available", Json::Bool(db_health.available));
            o.set(
                "db_sqlite_available",
                Json::Bool(crate::db::available()),
            );
            o.set(
                "db_path",
                Json::Str(crate::db::default_path().display().to_string()),
            );
            // SQLite PRAGMA user_version；未设置时为真实 0，读取失败为 null + 专用错误。
            match db_health.schema_version {
                Some(version) => o.set("schema_version", Json::Num(version as f64)),
                None => o.set("schema_version", Json::Null),
            };
            if let Some(error) = &db_health.schema_version_error {
                o.set("schema_version_error", Json::Str(error.clone()));
            }
            if let Some(error) = db_health.error {
                o.set("storage_error", Json::Str(crate::db::public_storage_error(&error)));
            }
            let project_health = crate::workspace::project_health(root);
            let project_degraded = project_health
                .get("degraded")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            if project_degraded {
                o.set("db", Json::Bool(false));
                o.set("db_available", Json::Bool(false));
            }
            o.set(
                "degraded",
                Json::Bool(
                    !db_health.available
                        || db_health.schema_version_error.is_some()
                        || project_degraded,
                ),
            );
            for key in [
                "project",
                "project_name",
                "active_project",
                "root_exists",
                "root_missing",
                "degraded",
                "storage_error",
            ] {
                if let Some(value) = project_health.get(key) {
                    // DB 健康错误优先，避免被项目查询的同类字段覆盖。
                    if key == "storage_error" && o.get(key).is_some() {
                        continue;
                    }
                    o.set(key, value.clone());
                }
            }
            if o.get("active_project").is_none() {
                o.set("active_project", Json::Null);
            }
            o.set(
                "ui",
                Json::Bool(server_root.join("ui").join("app").join("index.html").is_file()),
            );
            o
        }
        "/tools" => registry::tools_json(root),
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
        "/skill/export" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("id") {
                a.insert("id".to_string(), v.clone());
            }
            wrap("skill.export", tools::call(root, "skill.export", &a))
        }
        "/skill/dryrun" => {
            let mut a = HashMap::new();
            for k in ["id", "stop_after"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("skill.dryrun", tools::call(root, "skill.dryrun", &a))
        }
        "/skill/review" => wrap("skill.review", tools::call(root, "skill.review", &HashMap::new())),
        "/skill/audit" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("id") {
                a.insert("id".to_string(), v.clone());
            }
            wrap("skill.audit", tools::call(root, "skill.audit", &a))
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
        "/agent/local" => wrap("agent.local", tools::call(root, "agent.local", &params)),
        "/agent/local/status" => wrap("agent.local.status", tools::call(root, "agent.local.status", &params)),
        "/agent/local/log" => wrap("agent.local.log", tools::call(root, "agent.local.log", &params)),
        "/deps" => wrap("deps.catalog", tools::call(root, "deps.catalog", &params)),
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
        "/sessions" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("limit") {
                a.insert("limit".to_string(), v.clone());
            }
            wrap("session.list", tools::call(root, "session.list", &a))
        }
        "/agent/questions" => {
            let mut a = HashMap::new();
            for k in ["session", "status", "limit"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("question.list", tools::call(root, "question.list", &a))
        }
        "/agent/question" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("id") {
                a.insert("id".to_string(), v.clone());
            }
            wrap("question.get", tools::call(root, "question.get", &a))
        }
        "/agent/pending" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("session") {
                a.insert("session".to_string(), v.clone());
            }
            wrap("question.pending", tools::call(root, "question.pending", &a))
        }
        "/plugin/list" => wrap("plugin.list", tools::call(root, "plugin.list", &HashMap::new())),
        "/plugin/health" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("id") {
                a.insert("id".to_string(), v.clone());
            }
            wrap("plugin.health", tools::call(root, "plugin.health", &a))
        }
        "/plugin/logs" => {
            let mut a = HashMap::new();
            for k in ["id", "limit"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("plugin.logs", tools::call(root, "plugin.logs", &a))
        }
        "/voice/list" => wrap("voice.list", tools::call(root, "voice.list", &HashMap::new())),
        "/voice/item" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("id") {
                a.insert("id".to_string(), v.clone());
            }
            wrap("voice.get", tools::call(root, "voice.get", &a))
        }
        "/device/list" => wrap("device.list", tools::call(root, "device.list", &HashMap::new())),
        "/mobile/cards" => wrap("mobile.cards", tools::call(root, "mobile.cards", &HashMap::new())),
        "/assistant/state" => {
            let mut a = HashMap::new();
            if let Some(v) = params.get("limit") {
                a.insert("limit".to_string(), v.clone());
            }
            wrap("assistant.state", tools::call(root, "assistant.state", &a))
        }
        "/assistant/route" => wrap(
            "assistant.route",
            tools::call(root, "assistant.route", &HashMap::new()),
        ),
        "/team/state" => wrap(
            "team.state",
            tools::call(root, "team.state", &HashMap::new()),
        ),
        "/team/agents" => wrap(
            "team.state",
            tools::call(root, "team.state", &HashMap::new()),
        ),
        "/team/identity" => {
            let mut a = HashMap::new();
            for k in ["agent"] {
                if let Some(v) = params.get(k) {
                    a.insert(k.to_string(), v.clone());
                }
            }
            wrap("team.identity", tools::call(root, "team.identity", &a))
        }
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
                    if static_not_found {
                        log_static_security("static", StaticPathError::NotFound);
                    }
                    return respond_json(&mut stream, 404, &err_json("not_found", "未知路由"));
                }
            }
        }
    };
    respond_json(&mut stream, 200, &body)
}

/// 请求行 + 全部 header 的硬上限（64KiB，包含 CRLF 与终止空行）。
pub(crate) const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
/// 整个请求体上限：兼容 32MiB 插件 zip 的 base64（约 42.7MiB）及 JSON 包装；
/// 普通附件仍由 security::MAX_UPLOAD_BYTES 限制为 24MiB，语音解码后限制 20MiB。
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 48 * 1024 * 1024;
const HTTP_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

pub(crate) type ParsedHttpRequest = (String, String, String, HashMap<String, String>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HttpParseError {
    BadRequest,
    HeadersTooLarge,
    BodyTooLarge,
    Timeout,
}

impl HttpParseError {
    fn status(self) -> u16 {
        match self {
            Self::BadRequest => 400,
            Self::HeadersTooLarge => 431,
            Self::BodyTooLarge => 413,
            Self::Timeout => 408,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::HeadersTooLarge => "headers_too_large",
            Self::BodyTooLarge => "payload_too_large",
            Self::Timeout => "request_timeout",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::BadRequest => "HTTP 请求格式、UTF-8、Content-Length 或 body 不完整；连接已关闭",
            Self::HeadersTooLarge => "请求行与 header 总量超过 64KiB；连接已关闭",
            Self::BodyTooLarge => "请求 body 超过 48MiB；普通附件 24MiB、语音 20MiB、插件 zip 32MiB 的业务上限另行生效",
            Self::Timeout => "读取请求行/header 超过 15 秒，或读取 body 超过 60 秒；连接已关闭",
        }
    }
}

fn new_body_buffer(initial: usize) -> Vec<u8> {
    Vec::with_capacity(initial.min(8192))
}

fn parse_content_length(value: &str) -> Result<usize, HttpParseError> {
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HttpParseError::BadRequest);
    }
    let mut len = 0usize;
    for b in value.bytes() {
        len = len
            .checked_mul(10)
            .and_then(|n| n.checked_add((b - b'0') as usize))
            .ok_or(HttpParseError::BodyTooLarge)?;
        if len > MAX_HTTP_BODY_BYTES {
            return Err(HttpParseError::BodyTooLarge);
        }
    }
    Ok(len)
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~')
        })
}

fn valid_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b == b'\t' || (b >= 0x20 && b != 0x7f))
}

fn read_http_request_with_timeout(
    stream: &mut TcpStream,
    timeout: std::time::Duration,
) -> Result<Option<ParsedHttpRequest>, HttpParseError> {
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|_| HttpParseError::BadRequest)?;
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(30)))
        .map_err(|_| HttpParseError::BadRequest)?;

    let deadline = std::time::Instant::now() + timeout;
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end;
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(HttpParseError::Timeout);
        }
        if buf.len() > MAX_HTTP_HEADER_BYTES {
            return Err(HttpParseError::HeadersTooLarge);
        }
        match stream.read(&mut tmp) {
            Ok(0) => return Ok(None),
            Ok(n) => {
                if std::time::Instant::now() >= deadline {
                    return Err(HttpParseError::Timeout);
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let end = pos + 4;
                    if end > MAX_HTTP_HEADER_BYTES {
                        return Err(HttpParseError::HeadersTooLarge);
                    }
                    head_end = end;
                    break;
                }
                if buf.len() > MAX_HTTP_HEADER_BYTES {
                    return Err(HttpParseError::HeadersTooLarge);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(HttpParseError::Timeout)
            }
            Err(_) => return Err(HttpParseError::BadRequest),
        }
    }

    if std::time::Instant::now() >= deadline {
        return Err(HttpParseError::Timeout);
    }
    let head_bytes = &buf[..head_end];
    // 拒绝裸 LF / 裸 CR，避免代理与内核按不同行边界解释请求。
    for (i, b) in head_bytes.iter().enumerate() {
        if (*b == b'\n' && i == 0)
            || (*b == b'\n' && head_bytes[i - 1] != b'\r')
            || (*b == b'\r' && head_bytes.get(i + 1) != Some(&b'\n'))
        {
            return Err(HttpParseError::BadRequest);
        }
    }
    let head = std::str::from_utf8(head_bytes).map_err(|_| HttpParseError::BadRequest)?;
    let mut lines = head[..head.len() - 4].split("\r\n");
    let first = lines.next().ok_or(HttpParseError::BadRequest)?;
    let mut parts = first.split_whitespace();
    let method = parts.next().ok_or(HttpParseError::BadRequest)?;
    let target = parts.next().ok_or(HttpParseError::BadRequest)?;
    let version = parts.next().ok_or(HttpParseError::BadRequest)?;
    if parts.next().is_some()
        || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        || method.is_empty()
        || !(target.starts_with('/') || (method == "OPTIONS" && target == "*"))
        || target.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(HttpParseError::BadRequest);
    }

    let mut content_len = 0usize;
    let mut saw_content_length = false;
    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        let (key, value) = line.split_once(':').ok_or(HttpParseError::BadRequest)?;
        let key = key.trim();
        let value = value.trim();
        if !valid_header_name(key) || !valid_header_value(value) {
            return Err(HttpParseError::BadRequest);
        }
        let key = key.to_ascii_lowercase();
        if key == "transfer-encoding" {
            // 不接受 chunked，也不做“CL + TE 任取其一”的模糊 framing；直接关闭。
            return Err(HttpParseError::BadRequest);
        }
        if key == "content-length" {
            if saw_content_length {
                return Err(HttpParseError::BadRequest);
            }
            saw_content_length = true;
            content_len = parse_content_length(value)?;
        }
        headers.insert(key, value.to_string());
    }
    if headers
        .get("expect")
        .map(|v| v.eq_ignore_ascii_case("100-continue"))
        .unwrap_or(false)
        && content_len > 0
    {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .and_then(|_| stream.flush())
            .map_err(|_| HttpParseError::BadRequest)?;
    }

    let initial = buf.len().saturating_sub(head_end).min(content_len);
    // 只给已随 header 到达的初始 body 字节分配容量，绝不按声明长度预留 48MiB。
    let mut body = new_body_buffer(initial);
    body.extend_from_slice(&buf[head_end..head_end + initial]);
    // 手机 LAN 可能传输 20–32MB 音频：header 仍严格限时，body 给正常慢网上传更宽窗口。
    let body_timeout = timeout.saturating_mul(4);
    stream
        .set_read_timeout(Some(body_timeout))
        .map_err(|_| HttpParseError::BadRequest)?;
    let body_deadline = std::time::Instant::now() + body_timeout;
    while body.len() < content_len {
        if std::time::Instant::now() >= body_deadline {
            return Err(HttpParseError::Timeout);
        }
        match stream.read(&mut tmp) {
            Ok(0) => return Err(HttpParseError::BadRequest),
            Ok(n) => {
                if std::time::Instant::now() >= body_deadline {
                    return Err(HttpParseError::Timeout);
                }
                let need = content_len - body.len();
                body.extend_from_slice(&tmp[..n.min(need)]);
                // 若一次 read 带回了额外字节，它们属于被关闭连接上的多余数据，直接忽略。
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(HttpParseError::Timeout)
            }
            Err(_) => return Err(HttpParseError::BadRequest),
        }
    }
    if std::time::Instant::now() >= body_deadline {
        return Err(HttpParseError::Timeout);
    }
    let body = String::from_utf8(body).map_err(|_| HttpParseError::BadRequest)?;
    Ok(Some((
        method.to_string(),
        target.to_string(),
        body,
        headers,
    )))
}

pub(crate) fn read_http_request(
    stream: &mut TcpStream,
) -> Result<Option<ParsedHttpRequest>, HttpParseError> {
    read_http_request_with_timeout(stream, HTTP_IO_TIMEOUT)
}

fn reject_http_parse(stream: &mut TcpStream, error: HttpParseError) -> std::io::Result<()> {
    respond_json(
        stream,
        error.status(),
        &err_json(error.code(), error.message()),
    )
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
          X-Accel-Buffering: no\r\n\r\n",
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
          X-Accel-Buffering: no\r\n\r\n",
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

/// 托管 `ui/app/index.html`，路径同样经过 canonical containment。
fn serve_ui(
    stream: &mut TcpStream,
    root: &PathBuf,
    cookie_token: Option<&str>,
) -> std::io::Result<()> {
    let p = match resolve_static(root, "/ui/app/index.html") {
        Ok(p) => p,
        Err(error) => return reject_static(stream, "ui", error),
    };
    match fs::read_to_string(p) {
        Ok(html) => respond_with(stream, 200, &html, "text/html; charset=utf-8", cookie_token),
        Err(_) => reject_static(stream, "ui", StaticPathError::NotFound),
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
            if let Some(details) = e.details {
                if let Some(items) = details.as_obj() {
                    for (key, value) in items {
                        err.set(key, value.clone());
                    }
                } else {
                    err.set("details", details);
                }
            }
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
    if body.len() > security::MAX_UPLOAD_BYTES * 4 / 3 + 64 * 1024 {
        return respond_json(
            stream,
            413,
            &err_json("too_large", "上传内容过大（上限 24MB，base64 后约 32MB）"),
        );
    }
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
    // PC-04：大小 / 扩展名白名单（挡 html / 脚本 / 可执行；上限 24MB）
    if let Err((code, msg)) = security::validate_upload(&safe_name, bytes.len()) {
        return respond_json(stream, 400, &err_json(code, &msg));
    }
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StaticPathError {
    /// 非法百分号编码、UTF-8、NUL、盘符/冒号、反斜杠、UNC 或双重编码危险序列。
    Invalid,
    /// `..` 或 canonicalize 后逃逸出允许根目录。
    Outside,
    /// 根或文件不存在、不是普通文件。统一映射为与 Outside 相同的 404 响应。
    NotFound,
}

/// 只做一次百分号解码；`+` 是文件名字面量，不能按 query 规则转成空格。
fn percent_decode_path(request_path: &str) -> Result<String, StaticPathError> {
    fn decode_once(input: &str) -> Result<Vec<u8>, StaticPathError> {
        let bytes = input.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                if i + 2 >= bytes.len() {
                    return Err(StaticPathError::Invalid);
                }
                // 直接按字节解析，不能对 `%é` 这类输入做 str 切片：
                // i+3 可能落在多字节字符内部并触发 panic。
                let value = decode_hex_pair(bytes[i + 1], bytes[i + 2])
                    .ok_or(StaticPathError::Invalid)?;
                out.push(value);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        Ok(out)
    }

    let decoded = decode_once(request_path)?;
    let decoded = String::from_utf8(decoded).map_err(|_| StaticPathError::Invalid)?;

    // 最多检查第二层，不做无限次解码，也不把第二次结果用于文件路径。
    // 第一次解码后仍有完整 %xx 时，第二次解码只用于识别非法 UTF-8、分隔符和遍历段。
    if has_percent_escape(&decoded) {
        let twice = decode_second_layer_for_checks(&decoded);
        let twice = String::from_utf8(twice).map_err(|_| StaticPathError::Invalid)?;
        if decoded_path_has_hazard(&twice)
            || twice.starts_with("//")
            || twice.split('/').any(|part| part == "..")
        {
            return Err(StaticPathError::Invalid);
        }
    }
    Ok(decoded)
}

fn decode_hex_pair(hi: u8, lo: u8) -> Option<u8> {
    fn nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    Some((nibble(hi)? << 4) | nibble(lo)?)
}

fn has_percent_escape(path: &str) -> bool {
    let bytes = path.as_bytes();
    (0..bytes.len().saturating_sub(2)).any(|i| {
        bytes[i] == b'%' && decode_hex_pair(bytes[i + 1], bytes[i + 2]).is_some()
    })
}

/// 第二层只做安全判定；无法构成合法 %xx 的裸 `%` 保留为普通字节。
fn decode_second_layer_for_checks(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(value) = decode_hex_pair(bytes[i + 1], bytes[i + 2]) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn decoded_path_has_hazard(decoded: &str) -> bool {
    decoded.contains('\0') || decoded.contains('\\') || decoded.contains(':')
}

/// GET 路由和静态文件共用的词法规范化，不访问文件系统。
/// 保留前导 `/` 与末尾 `/`；合并重复 `/`、移除 `.`，拒绝 `..` 和危险字符。
/// 注意：`annual..2026.txt` 是普通文件名，只有精确的 `..` 段会被拒绝。
fn normalize_request_path(decoded_path: &str) -> Result<String, StaticPathError> {
    if decoded_path_has_hazard(decoded_path) {
        return Err(StaticPathError::Invalid);
    }
    let absolute = decoded_path.starts_with('/');
    if decoded_path.starts_with("//") {
        return Err(StaticPathError::Invalid);
    }
    let trailing_slash = decoded_path.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in decoded_path.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(StaticPathError::Outside),
            _ => parts.push(part),
        }
    }

    let mut normalized = String::new();
    if absolute {
        normalized.push('/');
    }
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            normalized.push('/');
        }
        normalized.push_str(part);
    }
    // 根 `/` 必须保持 `/`；其他末尾斜杠也保留给 `/m/` 等路由判断。
    if trailing_slash && (absolute || !normalized.is_empty()) {
        if !normalized.ends_with('/') {
            normalized.push('/');
        }
    }
    if normalized.is_empty() {
        normalized.push('.');
    }
    Ok(normalized)
}

/// 唯一的静态路径解析入口：canonical containment 和文件判断在这里完成。
/// `normalized_path` 必须已经由 `normalize_request_path` 处理；本函数不再解码或改写点段。
fn resolve_static(root: &Path, normalized_path: &str) -> Result<PathBuf, StaticPathError> {
    if decoded_path_has_hazard(normalized_path) {
        return Err(StaticPathError::Invalid);
    }
    let rel = match normalized_path.strip_prefix('/') {
        Some(rest) => {
            if rest.starts_with('/') {
                return Err(StaticPathError::Invalid);
            }
            rest
        }
        None => normalized_path,
    };
    if rel.is_empty() || rel == "." || Path::new(rel).is_absolute() {
        return Err(StaticPathError::NotFound);
    }
    let safe_rel = PathBuf::from(rel);
    if safe_rel.is_absolute()
        || safe_rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(StaticPathError::Outside);
    }

    let canonical_root = root
        .canonicalize()
        .map_err(|_| StaticPathError::NotFound)?;
    if !canonical_root.is_dir() {
        return Err(StaticPathError::NotFound);
    }
    let candidate = canonical_root.join(&safe_rel);
    let canonical = candidate
        .canonicalize()
        .map_err(|_| StaticPathError::NotFound)?;
    if !canonical.starts_with(&canonical_root) {
        return Err(StaticPathError::Outside);
    }
    if !canonical.is_file() {
        return Err(StaticPathError::NotFound);
    }
    Ok(canonical)
}

fn log_static_security(scope: &str, error: StaticPathError) {
    let (status, reason) = match error {
        StaticPathError::Invalid => (400, "invalid_encoding_or_path"),
        StaticPathError::Outside | StaticPathError::NotFound => (404, "not_found_or_outside_root"),
    };
    // 审计行不记录 target、query、root 或 canonical path，避免把敏感参数写入日志。
    eprintln!(
        "[static-security] scope={} status={} reason={}",
        scope, status, reason
    );
}

fn reject_static(
    stream: &mut TcpStream,
    scope: &str,
    error: StaticPathError,
) -> std::io::Result<()> {
    let status = match error {
        StaticPathError::Invalid => 400,
        StaticPathError::Outside | StaticPathError::NotFound => 404,
    };
    log_static_security(scope, error);
    if status == 400 {
        return respond_json(
            stream,
            400,
            &err_json("invalid_static_path", "非法静态路径或编码"),
        );
    }
    // 所有不存在、越界、不可读和目录响应完全一致，避免泄露文件是否存在。
    respond_json(stream, 404, &err_json("not_found", "未知路由"))
}

/// 静态文件服务：读 root 下的文件，按扩展名猜 MIME。
fn serve_static(
    stream: &mut TcpStream,
    file: &Path,
    cookie_token: Option<&str>,
) -> std::io::Result<()> {
    let bytes = match fs::read(file) {
        Ok(b) => b,
        Err(_) => return reject_static(stream, "read", StaticPathError::NotFound),
    };
    let mime = guess_mime(file);
    let mut head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-cache, must-revalidate\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n",
        mime, bytes.len()
    );
    if let Some(t) = cookie_token {
        head.push_str(&format!(
            "Set-Cookie: {}={}; HttpOnly; SameSite=Strict; Path=/\r\n",
            COOKIE_NAME, t
        ));
    }
    head.push_str("\r\n");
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

pub(crate) fn parse_query(q: &str) -> Option<HashMap<String, String>> {
    let mut map = HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        map.insert(percent_decode_query(k)?, percent_decode_query(v)?);
    }
    Some(map)
}

/// query 按字节解析 `%xx`，只有完整转义才解码；裸 `%` 保留为普通字符。
/// 解码后必须是合法 UTF-8，且不在原始 `str` 的非字符边界上切片。
fn percent_decode_query(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(v) = decode_hex_pair(bytes[i + 1], bytes[i + 2]) {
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
    String::from_utf8(out).ok()
}

fn respond_json(stream: &mut TcpStream, code: u16, body: &Json) -> std::io::Result<()> {
    respond(stream, code, &body.to_compact(), "application/json; charset=utf-8")
}

fn respond(stream: &mut TcpStream, code: u16, body: &str, ctype: &str) -> std::io::Result<()> {
    respond_with(stream, code, body, ctype, None)
}

/// 统一响应出口：**不再输出任何 `Access-Control-Allow-*`**（去掉 `ACAO: *`），
/// 只在 GET 页面 / 静态资源上通过 `Set-Cookie` 下发 HttpOnly + SameSite=Strict 会话令牌。
fn respond_with(
    stream: &mut TcpStream,
    code: u16,
    body: &str,
    ctype: &str,
    cookie_token: Option<&str>,
) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        428 => "Precondition Required",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        code,
        reason,
        ctype,
        body.as_bytes().len()
    );
    if let Some(t) = cookie_token {
        head.push_str(&format!(
            "Set-Cookie: {}={}; HttpOnly; SameSite=Strict; Path=/\r\n",
            COOKIE_NAME, t
        ));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn respond_download(
    stream: &mut TcpStream,
    code: u16,
    ctype: &str,
    filename: &str,
    body: &str,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nContent-Disposition: attachment; filename=\"{}\"\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        code,
        ctype,
        body.as_bytes().len(),
        filename
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

/* ============================ PC-04/31/32/36/38 辅助 ============================ */

fn json_scalar(v: &Json) -> String {
    match v {
        Json::Str(s) => s.clone(),
        Json::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Json::Num(n) => {
            if n.fract() == 0.0 {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        Json::Null => String::new(),
        other => other.to_compact(),
    }
}

fn merge_query_body(query: &str, body: &str) -> HashMap<String, String> {
    let mut m = parse_query(query).unwrap_or_default();
    if let Ok(v) = json::parse(body.trim()) {
        if let Some(kv) = v.as_obj() {
            for (k, val) in kv {
                m.insert(k.clone(), json_scalar(val));
            }
        }
    }
    m
}

/// 把 POST 路径映射成工具名（与 handle_at 的工具路由表保持同一口径）。
fn post_tool(path: &str) -> Option<String> {
    let t = match path {
        "/agent/stream" => "agent.stream",
        "/agent/run" => "agent.run",
        "/agent/orchestrate" => "agent.orchestrate",
        "/agent/cancel" => "agent.cancel",
        "/agent/config" => "agent.config",
        "/agent/context/compress" => "agent.context.compress",
        "/agent/memory" => "agent.memory",
        "/agent/answer" => "agent.answer",
        "/plugin/install" => "plugin.install",
        "/plugin/update" => "plugin.update",
        "/plugin/uninstall" => "plugin.uninstall",
        "/plugin/enable" => "plugin.enable",
        "/plugin/disable" => "plugin.disable",
        "/agent/local/start" => "agent.local.start",
        "/agent/local/stop" => "agent.local.stop",
        "/deps/fetch" => "deps.fetch",
        "/rag/build" => "rag.build",
        "/sandbox/run" => "sandbox.run",
        "/mcp/refresh" => "mcp.refresh",
        "/fs/write" => "fs.write",
        "/fs/edit" => "fs.edit",
        "/fs/mv" => "fs.mv",
        "/fs/rm" => "fs.rm",
        "/shell/run" => "shell.run",
        "/shell/status" => "shell.status",
        "/todo/set" => "todo.set",
        "/todo/get" => "todo.get",
        "/memory/add" => "memory.add",
        "/memory/read" => "memory.read",
        "/tool/search" => "tool.search",
        "/tool/load" => "tool.load",
        "/tool/unload" => "tool.unload",
        "/tool/call" => "tool.call",
        "/task/explore" => "task.explore",
        "/backup/restore" => "backup.restore",
        "/skill/run" => "skill.run",
        "/skill/lock" => "skill.lock",
        "/skill/merge" => "skill.merge",
        "/lab/run" => "lab.run",
        "/lab/fea" => "lab.fea",
        "/lab/iterate" => "lab.iterate",
        "/lab/spec" => "lab.spec",
        "/lab/mix" => "lab.mix",
        "/lab/env" => "lab.env",
        "/lab/evidence" => "lab.evidence",
        "/lab/experiment" => "lab.experiment",
        "/asset/pack" => "asset.pack",
        "/asset/annotate" => "asset.annotate",
        "/lab/advanced" => "lab.advanced",
        "/lab/shell" => "lab.shell",
        "/lab/motion" => "lab.motion",
        "/lab/transient" => "lab.transient",
        "/lab/aero" => "lab.aero",
        "/lab/rainflow" => "lab.rainflow",
        "/lab/case" => "lab.case.save",
        "/fwlab/build" => "fwlab.build",
        "/fwlab/prepare" => "fwlab.prepare",
        "/fwlab/identify" => "fwlab.identify",
        "/fwlab/run" => "fwlab.run",
        "/fwlab/cancel" => "fwlab.cancel",
        "/fwlab/export" => "fwlab.export",
        "/project/create" => "project.create",
        "/project/switch" => "project.switch",
        "/model/routes" => "model.route.set",
        "/setup/complete" => "setup.complete",
        "/event/push" => "event.push",
        "/mailbox/claim" => "mailbox.claim",
        "/mailbox/done" => "mailbox.done",
        "/agent/hire" => "team.agent.hire",
        "/slot/assign" => "team.slot.assign",
        "/msg/send" => "msg.send",
        "/msg/ask" => "msg.ask",
        "/plan/cycle" => "plan.cycle",
        "/plan/result" => "plan.result",
        "/opinion/collect" => "opinion.collect",
        "/opinion/submit" => "opinion.submit",
        "/opinion/close" => "opinion.close",
        "/meeting/open" => "meeting.open",
        "/meeting/speak" => "meeting.speak",
        "/meeting/close" => "meeting.close",
        "/decision/create" => "decision.create",
        "/decision/decide" => "decision.decide",
        "/schedule/save" => "schedule.save",
        "/schedule/run" => "schedule.run",
        "/channel/save" => "channel.save",
        "/channel/test" => "channel.test",
        "/assistant/suggest" => "assistant.suggest",
        "/assistant/remind" => "assistant.remind",
        "/assistant/goal" => "assistant.goal",
        "/assistant/mode" => "assistant.mode",
        "/voice/upload" => "voice.upload",
        "/voice/transcribe" => "voice.transcribe",
        "/voice/summarize" => "voice.summarize",
        "/voice/choose" => "voice.choose",
        "/voice/delete" => "voice.delete",
        "/device/pair/start" => "device.pair.start",
        "/device/pair/claim" => "device.pair.claim",
        "/device/revoke" => "device.revoke",
        "/mobile/decide" => "mobile.decide",
        "/skill/dryrun" => "skill.dryrun",
        "/skill/import" => "skill.import",
        "/skill/review" => "skill.review",
        "/skill/delete" => "skill.delete_draft",
        "/assembly/check" => "assembly.check",
        "/lab/assembly" => "lab.assembly",
        "/lab/multibody" => "lab.multibody",
        "/lab/part_fea" => "lab.part_fea",
        _ => return registry::route("POST", path).map(|r| r.tool.clone()),
    };
    Some(t.to_string())
}

/// 后台轮询：把「待决决定卡 / 会话挂起审批」同步进本地通知中心（无模型也可用）。
fn scan_notifications(root: &Path) {
    // 1) 待审批：兜底扫描会话文件（同 key 30 分钟去重）
    for p in crate::approvals::list_pending(root) {
        let session = p.get("session").and_then(|x| x.as_str()).unwrap_or("");
        let tool = p.get("tool").and_then(|x| x.as_str()).unwrap_or("");
        if tool.is_empty() {
            continue;
        }
        let args_text = p.get("args").cloned().unwrap_or(Json::Null).to_compact();
        let key = format!(
            "approval:{}:{}:{}",
            session,
            tool,
            security::sha256_hex(args_text.as_bytes())
        );
        let _ = notify::add(
            root,
            "approval",
            &format!("待审批：{}", tool),
            &format!("{} 等待你的批准（会话 {}）", tool, session),
            &args_text.chars().take(600).collect::<String>(),
            &format!("chat:{}", session),
            "high",
            &key,
        );
    }
    // 2) 待决决定池 → decision 通知（SQLite 可用时；键按决定卡 id 去重）
    let mut a = HashMap::new();
    a.insert("state".to_string(), "pending".to_string());
    a.insert("limit".to_string(), "20".to_string());
    if let Ok(v) = tools::call(root, "decision.pool", &a) {
        let rows = v
            .get("columns")
            .and_then(|c| c.get("pending"))
            .and_then(|x| x.as_arr())
            .cloned()
            .unwrap_or_default();
        for row in rows {
            let id = row.get("id").and_then(|x| x.as_str()).unwrap_or("");
            if id.is_empty() {
                continue;
            }
            let question = row
                .get("question")
                .and_then(|x| x.as_str())
                .unwrap_or("有一张决定卡等你拍板");
            let kind = row.get("kind").and_then(|x| x.as_str()).unwrap_or("decision");
            let _ = notify::add(
                root,
                "decision",
                &format!("待决定：{}", kind),
                question,
                "",
                "team",
                "high",
                &format!("decision:{}", id),
            );
        }
    }
}

/// GET 授权类别。POST 写/执行接口不由此表授权：它们统一需要同源 + Session，
/// 并继续经过 `redeem_or_rule` 的一次性审批/自动规则；外部回调和签名 Webhook 除外。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GetAccess {
    /// 仅明确列出的健康检查、工具元信息和静态 UI 外壳。
    Public,
    /// 同源 + HttpOnly Session Cookie；工程数据、配置、审计和插件路由默认属于此类。
    Session,
    /// 会话之外，还必须携带绑定工具与参数的一次性审批 id（由下游核销）。
    OneTimeApproval,
}

/// 集中式 GET 接口表：默认收紧，禁止按工具 Safety::ReadOnly 推导匿名可读。
/// `path` 必须已经 percent-decode + normalize；比较使用精确路径或带 `/` 的目录边界。
fn get_access(path: &str, params: &HashMap<String, String>) -> GetAccess {
    let lower = path.to_ascii_lowercase();
    let public_exact = matches!(
        lower.as_str(),
        "/" | "/favicon.ico"
            | "/manifest.webmanifest"
            | "/sw.js"
            | "/icon.svg"
            | "/health"
            | "/tools"
            | "/m"
            | "/m/"
    );
    // `/ui/` 是启动目录中的静态 UI 专用树；`/m/` 是手机 PWA 专用树，
    // 但 `/m/api` 是 API 命名空间，不能因静态前缀而公开。
    // 不公开 `/deliverables/`、`/output/`、`/fixtures/` 或 `/assets` API。
    let mobile_api = lower == "/m/api" || lower.starts_with("/m/api/");
    let public_static =
        lower.starts_with("/ui/") || (lower.starts_with("/m/") && !mobile_api);
    if public_exact || public_static {
        return GetAccess::Public;
    }
    if path == "/agent/stream" && params.get("approve").map(|s| s == "1").unwrap_or(false) {
        return GetAccess::OneTimeApproval;
    }
    GetAccess::Session
}

/// 只有连接器 OAuth 回调和入站签名 Webhook 走独立机制。
/// `/connectors/:id/connect|test|revoke` 与 `/pricing/*` 仍是浏览器管理 API。
fn connector_post_has_independent_auth(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/connectors/") else {
        return false;
    };
    let mut parts = rest.split('/');
    let _id = parts.next().unwrap_or("");
    // 与 connector::parse_route 一致：模块只读取第二段动作；末尾斜杠/附加段
    // 不改变其原有回调处理，也不能因此被误加浏览器 Session。
    matches!(parts.next(), Some("callback" | "webhook"))
}

fn get_auth_ok(ctx: &Ctx, headers: &HashMap<String, String>) -> bool {
    let origin = headers.get("origin").map(|s| s.as_str());
    let site = headers.get("sec-fetch-site").map(|s| s.as_str());
    if !security::same_origin_ok(origin, site, ctx.port) {
        return false;
    }
    let cookie_hdr = headers.get("cookie").map(|s| s.as_str()).unwrap_or("");
    security::token_matches(
        &ctx.token,
        security::parse_cookie(cookie_hdr, COOKIE_NAME).as_deref(),
    )
}

/// 工具调用的审批闸门：
/// - 带 approval id → 一次性核销（绑定工具 + 参数摘要 + 过期）；
/// - 没带 → 尝试显式自动审批规则（命中注入 rule 信息并计数）；
/// - 都不满足 → `approval_required`（confirm=1 已不再作为写操作凭证）。
fn redeem_or_rule(
    ctx: &Ctx,
    root: &Path,
    tool: &str,
    safety: &str,
    raw_args: &HashMap<String, String>,
    approval_id: Option<&str>,
    args: &mut HashMap<String, String>,
) -> Result<String, Json> {
    // 与 /approval/issue 使用同一内核派生值，防止审批 digest 与执行参数
    // 不一致；调用方提供的隐藏字段会被 bind_image_set 丢弃。
    if tool == "fwlab.run" && args.get("mode").map(String::as_str) == Some("flash") {
        if let Err(message) = crate::fwapproval::bind_image_set(root, args) {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(false));
            o.set("error", err_json("FW_APPROVAL_MISMATCH", &message));
            return Err(o);
        }
    }
    if let Some(id) = approval_id {
        match ctx.approvals.redeem(id, tool, args) {
            Ok(ap) => {
                args.insert("_approval_source".into(), "ui".into());
                args.insert("_approval_id".into(), ap.id.clone());
                Ok(format!("ui:{}", ap.id))
            }
            Err(e) => Err(err_json(e.code(), e.message())),
        }
    } else if let Some(rule) = rules::match_rule(root, tool, safety, raw_args) {
        args.insert("_approval_source".into(), "rule".into());
        args.insert("_rule_id".into(), rule.id.clone());
        Ok(format!("rule:{}", rule.id))
    } else {
        let mut o = Json::obj();
        o.set("ok", Json::Bool(false));
        let mut err = Json::obj();
        err.set("code", Json::Str("approval_required".into()));
        err.set(
            "message",
            Json::Str(format!(
                "需要一次性审批令牌：请先 POST /approval/issue 绑定工具 {} 与参数（confirm=1 已不再作为写操作凭证）",
                tool
            )),
        );
        err.set("tool", Json::Str(tool.to_string()));
        err.set(
            "hint",
            Json::Str("POST /approval/issue {tool, args} 或 {path, params}".into()),
        );
        o.set("error", err);
        Err(o)
    }
}

fn fwlab_arg_str<'a>(args: &'a HashMap<String, String>, key: &str) -> &'a str {
    args.get(key).map(String::as_str).unwrap_or("-")
}

fn fwlab_image_set_short(root: &Path, args: &HashMap<String, String>) -> String {
    let Some(work) = args.get("work") else {
        return "unavailable".to_string();
    };
    let Ok(work_path) = crate::fwapproval::ticket_root(root, &{
        let mut a = args.clone();
        a.insert("work".into(), work.clone());
        a
    }) else {
        return "unavailable".to_string();
    };
    // ticket_root 返回 <work>/firmware/fwlab；prepare.json 就在该目录。
    let path = work_path.join("prepare.json");
    let Ok(text) = fs::read_to_string(path) else {
        return "unavailable".to_string();
    };
    let Ok(v) = json::parse(text.trim_start_matches('\u{feff}')) else {
        return "unavailable".to_string();
    };
    v.get("image_set_sha256")
        .and_then(|x| x.as_str())
        .map(|h| h.chars().take(12).collect())
        .unwrap_or_else(|| "unavailable".to_string())
}

/// 审批摘要只读取 prepare.json；未 manifest/prepare 时明确 unavailable。
fn fwlab_approval_summary(root: &Path, tool: &str, args: &HashMap<String, String>) -> String {
    if tool == "fwlab.run" {
        let erase_all = args.get("erase_all").map(|v| v != "false" && v != "0").unwrap_or(false);
        let mut text = format!(
            "target={} mode={} image_set={} port={} probe={} erase_all={}",
            fwlab_arg_str(args, "target"),
            fwlab_arg_str(args, "mode"),
            fwlab_image_set_short(root, args),
            fwlab_arg_str(args, "port"),
            fwlab_arg_str(args, "probe"),
            erase_all,
        );
        if erase_all {
            text.push_str("；警告：将全片擦除，包括现有固件与校准数据");
        }
        text
    } else {
        format!(
            "target={} task_id={} port={} probe={}",
            fwlab_arg_str(args, "target"),
            fwlab_arg_str(args, "task_id"),
            fwlab_arg_str(args, "port"),
            fwlab_arg_str(args, "probe"),
        )
    }
}

fn fwlab_approval_note(root: &Path, tool: &str, args: &HashMap<String, String>) -> String {
    if tool.starts_with("fwlab.") {
        fwlab_approval_summary(root, tool, args)
    } else {
        String::new()
    }
}

fn handle_approval_issue(ctx: &Ctx, root: &Path, body: &str) -> Json {
    let v = json::parse(body.trim()).unwrap_or_else(|_| Json::obj());
    let tool: String;
    let mut args: HashMap<String, String> = HashMap::new();
    if let Some(p) = v.get("path").and_then(|x| x.as_str()) {
        if p == "/agent/upload" {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("tool", Json::Str("agent.upload".into()));
            o.set("read_only", Json::Bool(true));
            return o;
        }
        match post_tool(p) {
            Some(t) => tool = t,
            None => {
                return err_json(
                    "unknown_route",
                    &format!("无法把 {} 解析成工具路由", p),
                )
            }
        }
        if let Some(ps) = v.get("params").or_else(|| v.get("body")) {
            if let Some(kv) = ps.as_obj() {
                for (k, val) in kv {
                    args.insert(k.clone(), json_scalar(val));
                }
            }
        }
    } else if let Some(t) = v.get("tool").and_then(|x| x.as_str()) {
        tool = t.to_string();
        if let Some(a) = v.get("args") {
            if let Some(kv) = a.as_obj() {
                for (k, val) in kv {
                    args.insert(k.clone(), json_scalar(val));
                }
            }
        } else if let Some(kv) = v.as_obj() {
            for (k, val) in kv {
                if k != "tool" && k != "args" {
                    args.insert(k.clone(), json_scalar(val));
                }
            }
        }
    } else {
        return err_json("arg", "需要 {tool, args} 或 {path, params}");
    }
    for k in ["confirm", "approval", "approval_id"] {
        args.remove(k);
    }
    if let Some(s) = registry::find(&tool) {
        if s.safety == Safety::ReadOnly {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("tool", Json::Str(tool));
            o.set("read_only", Json::Bool(true));
            return o;
        }
        if let Some(rule) = rules::preview_match(root, &tool, s.safety.code(), &args) {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("tool", Json::Str(tool));
            o.set("auto", Json::Bool(true));
            o.set("rule_id", Json::Str(rule.id));
            return o;
        }
    }
    if tool == "fwlab.run" && args.get("mode").map(String::as_str) == Some("flash") {
        if let Err(message) = crate::fwapproval::bind_image_set(root, &mut args) {
            return err_json("FW_APPROVAL_MISMATCH", &message);
        }
    }
    let note = fwlab_approval_note(root, &tool, &args);
    let ap = ctx.approvals.issue(&tool, &args, &note);
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("tool", Json::Str(tool.clone()));
    o.set("approval_id", Json::Str(ap.id));
    o.set("digest", Json::Str(ap.digest));
    o.set("expires_at", Json::Num(ap.expires_at));
    o.set("ttl_s", Json::Num(120.0));
    if tool.starts_with("fwlab.") {
        o.set("approval_summary", Json::Str(fwlab_approval_summary(root, &tool, &args)));
        if args.get("erase_all").map(|v| v == "true" || v == "1").unwrap_or(false) {
            o.set("warning", Json::Str("将全片擦除，包括现有固件与校准数据".into()));
        }
    }
    o
}

fn handle_notif_read(root: &Path, body: &str) -> Json {
    let v = json::parse(body.trim()).unwrap_or_else(|_| Json::obj());
    let all = v.get("all").and_then(|x| x.as_bool()).unwrap_or(false);
    let mut ids: Vec<String> = Vec::new();
    if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
        if !id.is_empty() {
            ids.push(id.to_string());
        }
    }
    if let Some(arr) = v.get("ids").and_then(|x| x.as_arr()) {
        for x in arr {
            if let Some(s) = x.as_str() {
                ids.push(s.to_string());
            }
        }
    }
    match notify::mark_read(root, &ids, all) {
        Ok(r) => {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set(
                "changed",
                r.get("changed").cloned().unwrap_or(Json::Num(0.0)),
            );
            o.set("unread", r.get("unread").cloned().unwrap_or(Json::Num(0.0)));
            o
        }
        Err(e) => err_json(e.code, &e.message),
    }
}

fn handle_notif_settings(root: &Path, body: &str) -> Json {
    let v = json::parse(body.trim()).unwrap_or_else(|_| Json::obj());
    let mut s = notify::load_settings(root);
    s.apply(&v);
    match notify::save_settings(root, &s) {
        Ok(j) => {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("settings", j);
            o
        }
        Err(e) => err_json(e.code, &e.message),
    }
}

fn handle_notif_add(root: &Path, body: &str) -> Json {
    let v = json::parse(body.trim()).unwrap_or_else(|_| Json::obj());
    let s = |k: &str, d: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .unwrap_or(d)
            .to_string()
    };
    let kind = s("kind", "system");
    let title = s("title", "");
    if title.trim().is_empty() {
        return err_json("arg", "缺少 title");
    }
    let headline = s("headline", &title);
    let body_text = s("body", "");
    let link = s("link", "");
    let priority = s("priority", "normal");
    let key = s("key", "");
    match notify::add(root, &kind, &title, &headline, &body_text, &link, &priority, &key) {
        Ok((entry, deduped)) => {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("notification", entry);
            o.set("deduped", Json::Bool(deduped));
            o
        }
        Err(e) => err_json(e.code, &e.message),
    }
}

fn handle_approval_decide(root: &Path, args: &HashMap<String, String>) -> Json {
    let session = args.get("session").cloned().unwrap_or_default();
    let decision = args.get("decision").cloned().unwrap_or_default();
    match crate::approvals::decide(root, &session, &decision, "approval_center") {
        Ok(v) => {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("result", v);
            o
        }
        Err(e) => err_json(e.code, &e.message),
    }
}

fn handle_approval_batch(root: &Path, body: &str, args: &HashMap<String, String>) -> Json {
    let v = json::parse(body.trim()).unwrap_or_else(|_| Json::obj());
    let default_decision = args
        .get("decision")
        .cloned()
        .unwrap_or_else(|| "approve".to_string());
    let items = crate::approvals::parse_items(&v, &default_decision);
    if items.is_empty() {
        return err_json("arg", "批量批准需要 items 或 sessions");
    }
    let mut res = crate::approvals::batch(root, &items, "approval_center_batch");
    res.set("ok", Json::Bool(true));
    res
}

fn rules_policy_json() -> Json {
    let mut allowed: Vec<Json> = Vec::new();
    let mut forbidden: Vec<Json> = Vec::new();
    for t in registry::all() {
        if t.safety == Safety::ReadOnly {
            continue;
        }
        let mut o = Json::obj();
        o.set("tool", Json::Str(t.name.into()));
        o.set("safety", Json::Str(t.safety.code().into()));
        o.set("summary", Json::Str(t.summary.into()));
        if let Some(reason) = rules::auto_forbidden_reason(t.name, t.safety.code()) {
            o.set("reason", Json::Str(reason.into()));
            forbidden.push(o);
        } else {
            o.set(
                "needs_path_scope",
                Json::Bool(rules::tool_needs_path_scope(t.name)),
            );
            allowed.push(o);
        }
    }
    let mut m = Json::obj();
    m.set("allowed", Json::Arr(allowed));
    m.set("forbidden", Json::Arr(forbidden));
    m.set(
        "note",
        Json::Str(
            "exec/shell、任意路径写、密钥、网络外发、通道发送禁止自动批准；只读工具始终自动，不需规则"
                .into(),
        ),
    );
    m
}

fn parse_rule_args(args: &HashMap<String, String>) -> rules::NewRule {
    let num = |k: &str| {
        args.get(k)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    let enabled = args
        .get("enabled")
        .map(|s| !(s == "0" || s.eq_ignore_ascii_case("false")))
        .unwrap_or(true);
    rules::NewRule {
        tool: args.get("tool").cloned().unwrap_or_default(),
        scope: args.get("scope").cloned().unwrap_or_default(),
        max_size: num("max_size") as i64,
        max_uses: num("max_uses") as i64,
        expires_at: num("expires_at"),
        enabled,
        note: args.get("note").cloned().unwrap_or_default(),
    }
}

fn handle_rules_post(
    stream: &mut TcpStream,
    root: &Path,
    body: &str,
    ctl_args: &HashMap<String, String>,
) -> std::io::Result<()> {
    let mut args = ctl_args.clone();
    if let Ok(v) = json::parse(body.trim()) {
        if let Some(kv) = v.as_obj() {
            for (k, val) in kv {
                args.insert(k.clone(), json_scalar(val));
            }
        }
    }
    let action = args
        .get("action")
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| "save".to_string());
    let reply = match action.as_str() {
        "save" | "create" | "update" => {
            let nr = parse_rule_args(&args);
            let safety = registry::find(&nr.tool).map(|s| s.safety.code()).unwrap_or("");
            let id_opt = args.get("id").cloned().filter(|s| !s.is_empty());
            let res = match &id_opt {
                Some(id) => rules::update_rule(root, id, nr.clone(), safety),
                None => rules::create_rule(root, nr.clone(), safety),
            };
            match res {
                Ok(rule) => {
                    crate::audit::log(
                        root,
                        "approval.rule",
                        &[
                            ("op", Json::Str(action.clone())),
                            (
                                "rule_id",
                                Json::Str(
                                    rule.get("id")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                ),
                            ),
                            ("tool", Json::Str(nr.tool.clone())),
                            ("scope", Json::Str(nr.scope.clone())),
                            ("ok", Json::Bool(true)),
                        ],
                    );
                    let mut o = Json::obj();
                    o.set("ok", Json::Bool(true));
                    o.set("rule", rule);
                    o.set("rules", rules::list_rules_json(root));
                    o
                }
                Err(e) => {
                    let status = if e.code == "forbidden" || e.code == "read_only" {
                        403
                    } else {
                        400
                    };
                    return respond_json(stream, status, &err_json(e.code, &e.message));
                }
            }
        }
        "toggle" => {
            let id = args.get("id").cloned().unwrap_or_default();
            let enabled = args
                .get("enabled")
                .map(|s| !(s == "0" || s.eq_ignore_ascii_case("false")))
                .unwrap_or(true);
            match rules::set_enabled(root, &id, enabled) {
                Ok(rule) => {
                    crate::audit::log(
                        root,
                        "approval.rule",
                        &[
                            ("op", Json::Str("toggle".into())),
                            ("rule_id", Json::Str(id)),
                            ("enabled", Json::Bool(enabled)),
                            ("ok", Json::Bool(true)),
                        ],
                    );
                    let mut o = Json::obj();
                    o.set("ok", Json::Bool(true));
                    o.set("rule", rule);
                    o.set("rules", rules::list_rules_json(root));
                    o
                }
                Err(e) => return respond_json(stream, 400, &err_json(e.code, &e.message)),
            }
        }
        "delete" | "remove" => {
            let id = args.get("id").cloned().unwrap_or_default();
            match rules::delete_rule(root, &id) {
                Ok(_) => {
                    crate::audit::log(
                        root,
                        "approval.rule",
                        &[
                            ("op", Json::Str("delete".into())),
                            ("rule_id", Json::Str(id)),
                            ("ok", Json::Bool(true)),
                        ],
                    );
                    let mut o = Json::obj();
                    o.set("ok", Json::Bool(true));
                    o.set("deleted", Json::Bool(true));
                    o.set("rules", rules::list_rules_json(root));
                    o
                }
                Err(e) => return respond_json(stream, 400, &err_json(e.code, &e.message)),
            }
        }
        other => {
            return respond_json(
                stream,
                400,
                &err_json("arg", &format!("未知 action: {}（save / toggle / delete）", other)),
            )
        }
    };
    respond_json(stream, 200, &reply)
}

fn audit_query_from(params: &HashMap<String, String>) -> crate::audit::AuditQuery {
    crate::audit::AuditQuery {
        limit: params
            .get("limit")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(50),
        action: params.get("action").cloned(),
        q: params.get("q").cloned(),
        since: params.get("since").and_then(|s| s.parse::<f64>().ok()),
        until: params.get("until").and_then(|s| s.parse::<f64>().ok()),
    }
}

/// 极简行级 diff（LCS；`-` 旧行 / `+` 新行 / 空格 相同行）。
fn unified_diff(before: &str, after: &str, max_lines: usize) -> String {
    let b: Vec<&str> = before.lines().take(max_lines).collect();
    let a: Vec<&str> = after.lines().take(max_lines).collect();
    let n = b.len();
    let m = a.len();
    let mut out = String::new();
    if n * m > 250_000 {
        for l in &b {
            out.push_str(&format!("- {}\n", l));
        }
        for l in &a {
            out.push_str(&format!("+ {}\n", l));
        }
        return out;
    }
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if b[i] == a[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if b[i] == a[j] {
            out.push_str(&format!("  {}\n", b[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push_str(&format!("- {}\n", b[i]));
            i += 1;
        } else {
            out.push_str(&format!("+ {}\n", a[j]));
            j += 1;
        }
    }
    while i < n {
        out.push_str(&format!("- {}\n", b[i]));
        i += 1;
    }
    while j < m {
        out.push_str(&format!("+ {}\n", a[j]));
        j += 1;
    }
    out
}

fn backup_diff_json(root: &Path, id: &str) -> Json {
    let b = match fsutil::get_backup(root, id) {
        Some(b) => b,
        None => return err_json("not_found", &format!("备份不存在: {}", id)),
    };
    let bp = root.join(b.backup.replace('/', std::path::MAIN_SEPARATOR_STR));
    let before = fsutil::read_text_head(&bp, 262144)
        .map(|(t, _)| t)
        .unwrap_or_default();
    let target = root.join(b.path.replace('/', std::path::MAIN_SEPARATOR_STR));
    let after_opt = fsutil::read_text_head(&target, 262144);
    let after = after_opt.clone().map(|(t, _)| t).unwrap_or_default();
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("backup", b.to_json());
    o.set("path", Json::Str(b.path.clone()));
    o.set("before", Json::Str(before.clone()));
    o.set("after", Json::Str(after.clone()));
    o.set("after_exists", Json::Bool(after_opt.is_some()));
    o.set("diff", Json::Str(unified_diff(&before, &after, 400)));
    o
}

fn audit_detail_json(root: &Path, line: usize) -> Json {
    let entry = match crate::audit::get_line(root, line) {
        Some(e) => e,
        None => return err_json("not_found", &format!("审计记录不存在（line={}）", line)),
    };
    let backup_id = entry
        .get("backup_id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if !backup_id.is_empty() {
        let mut d = backup_diff_json(root, &backup_id);
        if d.get("ok").and_then(|x| x.as_bool()) == Some(true) {
            d.set("entry", entry);
            return d;
        }
    }
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("entry", entry);
    o
}

/// 通知 SSE：连接后轮询本地通知文件，新条目以 `data: {event:"notification",entry,unread}` 推送。
/// 鉴权在调用前完成（同源 Cookie）；这里不输出任何 CORS 头。
fn stream_notifications(stream: &mut TcpStream, root: &Path) -> std::io::Result<()> {
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\
          Cache-Control: no-cache\r\nConnection: keep-alive\r\n\
          X-Accel-Buffering: no\r\n\r\n",
    )?;
    stream.flush()?;
    let (initial, unread0) = notify::list(root, 200, false);
    let mut seen: HashSet<String> = HashSet::new();
    for e in &initial {
        if let Some(id) = e.get("id").and_then(|x| x.as_str()) {
            seen.insert(id.to_string());
        }
    }
    let mut ready = Json::obj();
    ready.set("unread", Json::Num(unread0 as f64));
    let _ = stream.write_all(
        format!("event: ready\ndata: {}\n\n", ready.to_compact()).as_bytes(),
    );
    let _ = stream.flush();
    for tick in 0..2600u64 {
        thread::sleep(std::time::Duration::from_millis(700));
        let (entries, unread) = notify::list(root, 100, false);
        for e in entries.iter().rev() {
            if let Some(id) = e.get("id").and_then(|x| x.as_str()) {
                if !seen.contains(id) {
                    seen.insert(id.to_string());
                    let mut ev = Json::obj();
                    ev.set("event", Json::Str("notification".into()));
                    ev.set("entry", e.clone());
                    ev.set("unread", Json::Num(unread as f64));
                    if stream
                        .write_all(format!("data: {}\n\n", ev.to_compact()).as_bytes())
                        .is_err()
                    {
                        return Ok(());
                    }
                }
            }
        }
        if tick % 15 == 14 {
            if stream.write_all(b"event: ping\ndata: {}\n\n").is_err() || stream.flush().is_err() {
                return Ok(());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Duration;

    const TOK: &str = "test-token-abc";

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-srv-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("deliverables")).unwrap();
        fs::create_dir_all(dir.join("runs")).unwrap();
        dir
    }

    fn test_ctx(root: &PathBuf) -> Ctx {
        Ctx {
            token: TOK.to_string(),
            approvals: Arc::new(ApprovalStore::new(120.0)),
            port: 7420,
            server_root: root.clone(),
            project_root: root.clone(),
        }
    }

    fn http_raw_bytes(ctx: &Ctx, root: &PathBuf, req: &[u8]) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let c = ctx.clone();
        let r = root.clone();
        let db_override = crate::db::test_db_override()
            .or_else(|| Some(r.join("runs").join("http-test.db")));
        let config_override = crate::agent::test_config_dir()
            .or_else(|| Some(r.join("config")));
        let channels_override = crate::team::channel::test_channels_path()
            .or_else(|| Some(r.join("channels.json")));
        let secrets_override = crate::connector::secrets::test_path()
            .or_else(|| Some(r.join("secrets.dat")));
        let h = thread::spawn(move || {
            // 继承父测试线程的隔离覆盖；没有显式覆盖时也只使用本 sandbox。
            // 连接线程结束即丢弃 thread_local，绝不触碰真实用户数据。
            crate::db::set_test_db(db_override);
            crate::agent::set_test_config_dir(config_override);
            crate::team::channel::set_test_channels_path(channels_override);
            crate::connector::secrets::set_test_path(secrets_override);
            if let Ok((s, _)) = listener.accept() {
                let _ = handle_at(s, &c, &r);
            }
        });
        let mut cl = TcpStream::connect(addr).unwrap();
        cl.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        cl.write_all(req).unwrap();
        cl.flush().unwrap();
        // 明确半关闭写端：声明长度不足的畸形 body 会让旧解析器读到 EOF，
        // 而不是让测试客户端与服务端互相等待。
        let _ = cl.shutdown(std::net::Shutdown::Write);
        let mut buf = Vec::new();
        let _ = cl.read_to_end(&mut buf);
        let _ = h.join();
        String::from_utf8_lossy(&buf).to_string()
    }

    fn http_raw(ctx: &Ctx, root: &PathBuf, req: &str) -> String {
        http_raw_bytes(ctx, root, req.as_bytes())
    }

    fn split_resp(raw: &str) -> (u16, String) {
        let code: u16 = raw
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = raw.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (code, body)
    }

    fn http_once(ctx: &Ctx, root: &PathBuf, req: &str) -> (u16, String) {
        split_resp(&http_raw(ctx, root, req))
    }

    fn get_req_with(path: &str, cookie: Option<&str>, extra_headers: &str) -> String {
        let mut h = format!("GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\n", path);
        if let Some(c) = cookie {
            h.push_str(&format!("Cookie: yh_session={}\r\n", c));
        }
        if !extra_headers.is_empty() {
            h.push_str(extra_headers);
            if !extra_headers.ends_with("\r\n") {
                h.push_str("\r\n");
            }
        }
        h.push_str("Connection: close\r\n\r\n");
        h
    }

    /// 业务回归默认携带测试会话；匿名安全断言请用 `anon_get_req`。
    fn get_req(path: &str) -> String {
        get_req_with(path, Some(TOK), "")
    }

    fn anon_get_req(path: &str) -> String {
        get_req_with(path, None, "")
    }

    fn post_req(path: &str, cookie: Option<&str>, extra_headers: &str, body: &str) -> String {
        let mut h = format!("POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\n", path);
        if let Some(c) = cookie {
            h.push_str(&format!("Cookie: yh_session={}\r\n", c));
        }
        if !extra_headers.is_empty() {
            h.push_str(extra_headers);
            if !extra_headers.ends_with("\r\n") {
                h.push_str("\r\n");
            }
        }
        h.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        ));
        h
    }

    fn issue_approval(ctx: &Ctx, root: &PathBuf, issue_body: &str) -> String {
        let req = post_req("/approval/issue", Some(TOK), "", issue_body);
        let (code, body) = http_once(ctx, root, &req);
        assert_eq!(code, 200, "issue failed: {}", body);
        let v = json::parse(&body).unwrap();
        v.get("approval_id")
            .and_then(|x| x.as_str())
            .expect("应返回 approval_id")
            .to_string()
    }

    fn write_pending_session(root: &Path, session: &str, tool: &str, args: Json) {
        fs::create_dir_all(root.join(".yuheng").join("sessions")).unwrap();
        let mut state = Json::obj();
        state.set("schema", Json::Str("yuheng/agent-session@1".into()));
        state.set("messages", Json::Arr(vec![]));
        let mut p = Json::obj();
        p.set("name", Json::Str(tool.into()));
        p.set("args", args);
        p.set("tool_call_id", Json::Str("call_x".into()));
        p.set("reason", Json::Str("test".into()));
        p.set("safety", Json::Str("writes_fs".into()));
        state.set("pending", p);
        fs::write(
            root.join(".yuheng")
                .join("sessions")
                .join(format!("{}.json", session)),
            state.to_pretty(),
        )
        .unwrap();
    }

    /* -------------------- PC-04 安全基线 -------------------- */

    #[test]
    fn pc04_fs_write_requires_cookie_and_one_time_approval() {
        let root = tmp_root("pc04");
        let ctx = test_ctx(&root);
        let payload = r#"{"path":"deliverables/a.txt","content":"v1"}"#;

        // 1) curl 无 token（无 Cookie）调 /fs/write → 403
        let req_no_tok = post_req("/fs/write?confirm=1", None, "", payload);
        let (code, body) = http_once(&ctx, &root, &req_no_tok);
        assert_eq!(code, 403, "无 Cookie 应 403: {}", body);
        assert!(body.contains("auth_required"));

        // 2) 有 Cookie 但只有 confirm=1（没有一次性审批令牌）→ 403 approval_required
        let req_confirm = post_req("/fs/write?confirm=1", Some(TOK), "", payload);
        let (code, body) = http_once(&ctx, &root, &req_confirm);
        assert_eq!(code, 403, "仅 confirm=1 应被拒: {}", body);
        assert!(body.contains("approval_required"));
        assert!(!root.join("deliverables/a.txt").exists());

        // 3) 申请一次性审批令牌 → 带 approval 写入成功
        let aid = issue_approval(
            &ctx,
            &root,
            r#"{"path":"/fs/write","params":{"path":"deliverables/a.txt","content":"v1"}}"#,
        );
        let req_ok = post_req(&format!("/fs/write?approval={}", aid), Some(TOK), "", payload);
        let (code, body) = http_once(&ctx, &root, &req_ok);
        assert_eq!(code, 200, "带 approval 应成功: {}", body);
        let v = json::parse(&body).unwrap();
        assert_eq!(v.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(
            fs::read_to_string(root.join("deliverables/a.txt")).unwrap(),
            "v1"
        );

        // 4) 第二次重放同一个 approval → 失败（一次性核销）
        let (code2, body2) = http_once(&ctx, &root, &req_ok);
        assert_eq!(code2, 403, "重放应失败: {}", body2);
        assert!(body2.contains("approval_used"));

        // 5) 参数不一致 → 失败（绑定工具+参数摘要）
        let aid3 = issue_approval(
            &ctx,
            &root,
            r#"{"path":"/fs/write","params":{"path":"deliverables/a.txt","content":"v1"}}"#,
        );
        let tampered = r#"{"path":"deliverables/a.txt","content":"HACK"}"#;
        let req_bad = post_req(&format!("/fs/write?approval={}", aid3), Some(TOK), "", tampered);
        let (code3, body3) = http_once(&ctx, &root, &req_bad);
        assert_eq!(code3, 403, "改参数应失败: {}", body3);
        assert!(body3.contains("approval_mismatch"));
        assert_eq!(
            fs::read_to_string(root.join("deliverables/a.txt")).unwrap(),
            "v1"
        );

        // 6) 跨源 fetch 被拒（Origin / Sec-Fetch-Site）
        let req_cross = post_req(
            &format!("/fs/write?approval={}", aid3),
            Some(TOK),
            "Origin: http://evil.example\r\n",
            payload,
        );
        let (code4, body4) = http_once(&ctx, &root, &req_cross);
        assert_eq!(code4, 403, "跨源 Origin 应 403: {}", body4);
        assert!(body4.contains("cross_origin"));
        let req_cross2 = post_req(
            &format!("/fs/write?approval={}", aid3),
            Some(TOK),
            "Sec-Fetch-Site: cross-site\r\n",
            payload,
        );
        let (code5, body5) = http_once(&ctx, &root, &req_cross2);
        assert_eq!(code5, 403);
        assert!(body5.contains("cross_origin"));
        // 同源 Origin 放行（auth 通过后正常核销）
        let req_same = post_req(
            &format!("/fs/write?approval={}", aid3),
            Some(TOK),
            "Origin: http://127.0.0.1:7420\r\nSec-Fetch-Site: same-origin\r\n",
            payload,
        );
        let (code6, body6) = http_once(&ctx, &root, &req_same);
        assert_eq!(code6, 200, "同源应放行: {}", body6);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pc04_get_sets_httponly_strict_cookie_and_no_cors_headers() {
        let root = tmp_root("cookie");
        fs::create_dir_all(root.join("ui").join("app")).unwrap();
        fs::write(root.join("ui").join("app").join("index.html"), "<!doctype html><title>t</title>").unwrap();
        let ctx = test_ctx(&root);
        let raw = http_raw(
            &ctx,
            &root,
            "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        assert!(raw.contains("200 OK"));
        assert!(raw.contains(&format!("Set-Cookie: yh_session={}; HttpOnly; SameSite=Strict; Path=/", TOK)));
        assert!(!raw.to_ascii_lowercase().contains("access-control-allow-origin"));
        // 同源 fetch 可先 GET / 拿 Cookie 再 POST /approval/issue
        let req = post_req(
            "/approval/issue",
            Some(TOK),
            "",
            r#"{"path":"/fs/write","params":{"path":"deliverables/x.txt","content":"hi"}}"#,
        );
        let (code, body) = http_once(&ctx, &root, &req);
        assert_eq!(code, 200, "{}", body);
        assert!(body.contains("approval_id"));
        // 预检不带 CORS 允许头
        let raw_opt = http_raw(
            &ctx,
            &root,
            "OPTIONS /fs/write HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n",
        );
        assert!(raw_opt.contains("204"));
        assert!(!raw_opt.to_ascii_lowercase().contains("access-control-allow-origin"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0b_get_access_default_deny_and_exact_public_table() {
        let no_params = HashMap::new();
        for path in [
            "/",
            "/health",
            "/tools",
            "/m",
            "/m/",
            "/m/index.html",
            "/ui/app/index.html",
            "/ui/vendor/three/three.module.min.js",
            "/favicon.ico",
        ] {
            assert_eq!(get_access(path, &no_params), GetAccess::Public, "{path}");
        }
        for path in [
            "/healthcare",
            "/tools/extra",
            "/assets",
            "/assets/list",
            "/deliverables/demo/asset.json",
            "/output/demo/report.json",
            "/setup",
            "/skills",
            "/plugins",
            "/connectors",
            "/pricing/providers",
            "/m/api",
            "/m/api/cards",
            "/m/api/ping",
            "/agent/config",
            "/models/routes",
        ] {
            assert_eq!(get_access(path, &no_params), GetAccess::Session, "{path}");
        }
        let approve = parse_query("approve=1").unwrap_or_default();
        assert_eq!(
            get_access("/agent/stream", &approve),
            GetAccess::OneTimeApproval
        );
        assert_eq!(
            connector_post_has_independent_auth("/connectors/feishu/webhook"),
            true
        );
        assert_eq!(
            connector_post_has_independent_auth("/connectors/feishu/callback"),
            true
        );
        assert!(connector_post_has_independent_auth(
            "/connectors/feishu/webhook/extra"
        ));
        for path in [
            "/connectors/feishu/connect",
            "/connectors/feishu/test",
            "/connectors/feishu/revoke",
            "/pricing/refresh",
            "/channel/callback/token",
        ] {
            assert!(!connector_post_has_independent_auth(path), "{path}");
        }
    }

    #[test]
    fn wp0b_sensitive_gets_require_session_and_cookie_allows_readonly() {
        let root = tmp_root("wp0b-get-auth");
        fs::write(root.join("deliverables").join("secret.txt"), "AUTH_OK").unwrap();
        let ctx = test_ctx(&root);

        let sensitive = [
            "/exec?tool=fs.list&path=.",
            "/exec?tool=fs.read&path=deliverables/secret.txt",
            "/exec?tool=fs.search&query=x",
            "/audit",
            "/audit/detail?line=1",
            "/audit/export?format=jsonl",
            "/sessions",
            "/sessions/main",
            "/agent/config",
            "/rag/search?q=test",
            "/rag/stats",
            "/mailbox",
            "/mailbox/list",
            "/msg.list",
            "/team/state",
            "/team/agents",
            "/team/identity?agent=a",
            "/team/mail",
            "/team/events",
            "/team/msg",
            "/team/rooms",
            "/team/plan",
            "/team/opinions",
            "/team/decisions",
            "/team/schedules",
            "/team/channels",
            "/team/stats",
            "/team/thread?msg_id=m",
            "/team/threads",
            "/project",
            "/projects",
            "/project/list",
            "/backup/list",
            "/backup/diff?id=b",
            "/approvals",
            "/approval/rules",
            "/doctor",
            "/model/routes",
            "/models/routes",
            "/setup",
            "/skills",
            "/skill?id=s",
            "/skill/audit?id=s",
            "/plugin/list",
            "/plugin/logs?id=p",
            "/assets",
            "/asset?name=demo",
            "/gates",
            "/bench",
            "/scene",
            "/chain/state",
            "/events?tool=fs.list",
            "/agent/stream",
            "/agent/stream?approve=1",
            "/notifications/stream",
            "/notifications",
            "/assistant/state",
            "/device/list",
            "/mobile/cards",
            "/m/api/cards",
            "/m/api/ping",
            "/voice/list",
            "/mcp/servers",
            "/mcp/tools",
            "/agent/local",
            "/agent/questions",
            "/agent/usage",
            "/connectors",
            "/connectors/feishu",
            "/pricing/providers",
            "/pricing/boms",
            "/healthcare",
            "/tools/extra",
            "/deliverables/secret.txt",
        ];
        for path in sensitive {
            let (code, body) = http_once(&ctx, &root, &anon_get_req(path));
            assert!(
                code == 401 || code == 403,
                "anonymous {path} must be rejected, got {code}: {body}"
            );
            assert!(body.contains("auth_required"), "{path}: {body}");
        }

        // 编码、点段和大小写变体在规范化后仍进入同一授权表。
        for path in [
            "/a%75dit",
            "/AUDIT",
            "/./audit",
            "/%2e/audit",
            "/.//sessions",
            "/%73essions",
            "/%61gent/config",
            "/model%2froutes",
        ] {
            let (code, body) = http_once(&ctx, &root, &anon_get_req(path));
            assert_eq!(code, 403, "encoded {path}: {body}");
            assert!(body.contains("auth_required"), "{path}: {body}");
        }

        // GET / 匿名可取 HttpOnly Cookie；从真实 Set-Cookie 提取，不打印令牌。
        fs::create_dir_all(root.join("ui").join("app")).unwrap();
        fs::write(
            root.join("ui").join("app").join("index.html"),
            "<!doctype html><title>t</title>",
        )
        .unwrap();
        let raw = http_raw(&ctx, &root, &anon_get_req("/"));
        let (index_code, _) = split_resp(&raw);
        assert_eq!(index_code, 200);
        assert!(raw.contains("HttpOnly; SameSite=Strict; Path=/"));
        let cookie = raw
            .lines()
            .find_map(|line| line.strip_prefix("Set-Cookie: yh_session="))
            .and_then(|v| v.split(';').next())
            .expect("GET / should issue session cookie")
            .to_string();
        assert!(!cookie.is_empty());

        for path in [
            "/exec?tool=fs.list&path=.",
            "/exec?tool=fs.read&path=deliverables/secret.txt",
            "/agent/config",
            "/audit",
            "/sessions",
            "/models/routes",
            "/projects",
            "/team/state",
        ] {
            let req = get_req_with(path, Some(&cookie), "");
            let (code, body) = http_once(&ctx, &root, &req);
            assert_eq!(code, 200, "cookie {path} should pass auth: {body}");
            if path.contains("fs.read") {
                assert!(body.contains("AUTH_OK"), "{body}");
            }
        }

        // 无效 Cookie 与跨源只读请求均拒绝；有效 Cookie + 同源 Origin 放行。
        let (bad_code, _) = http_once(
            &ctx,
            &root,
            &get_req_with("/sessions", Some("wrong"), ""),
        );
        assert_eq!(bad_code, 403);
        let (cross_code, cross_body) = http_once(
            &ctx,
            &root,
            &get_req_with(
                "/sessions",
                Some(&cookie),
                "Origin: http://evil.example\r\nSec-Fetch-Site: cross-site\r\n",
            ),
        );
        assert_eq!(cross_code, 403);
        assert!(cross_body.contains("cross_origin"));
        let (same_code, same_body) = http_once(
            &ctx,
            &root,
            &get_req_with(
                "/sessions",
                Some(&cookie),
                "Origin: http://127.0.0.1:7420\r\nSec-Fetch-Site: same-origin\r\n",
            ),
        );
        assert_eq!(same_code, 200, "{same_body}");

        // 公开健康检查与工具元信息不受影响；/health 不要求 Cookie。
        for path in ["/health", "/tools"] {
            let (code, body) = http_once(&ctx, &root, &anon_get_req(path));
            assert_eq!(code, 200, "public {path}: {body}");
        }

        // GET 批准执行的额外闸门仍在，且不会因 Session 放宽而消失。
        let (approval_code, approval_body) = http_once(
            &ctx,
            &root,
            &get_req_with("/agent/stream?approve=1", Some(&cookie), ""),
        );
        assert_eq!(approval_code, 403);
        assert!(approval_body.contains("approval_required"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0b_connector_management_needs_cookie_but_signed_hook_keeps_independent_path() {
        let root = tmp_root("wp0b-connector");
        let ctx = test_ctx(&root);
        let req = post_req("/connectors/feishu/connect", None, "", "{}");
        let (code, body) = http_once(&ctx, &root, &req);
        assert_eq!(code, 403);
        assert!(body.contains("auth_required"));

        // 未知连接器在读取任何密钥前返回 404：证明 webhook 分支不被 Session 拦截，
        // 同时不会触发真实连接器配置或 DPAPI 凭据读取。
        let req = post_req("/connectors/__wp0b_unknown__/webhook", None, "", "{}");
        let (code, body) = http_once(&ctx, &root, &req);
        assert_eq!(code, 404, "independent hook response: {body}");
        assert!(!body.contains("auth_required"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0c_connector_truncated_json_revoke_is_rejected_without_audit() {
        let _lock = crate::connector::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = tmp_root("wp0c-connector-json");
        let ctx = test_ctx(&root);
        crate::connector::secrets::set_test_path(Some(root.join("secrets.dat")));
        let before = crate::audit::read(&root, 100, Some("connector.revoke"));
        let before_count = before.get("entries").and_then(|v| v.as_arr()).map(|a| a.len()).unwrap_or(0);

        let truncated = r#"{"reason":"truncated"#;
        let req = post_req(
            "/connectors/feishu/revoke",
            Some(TOK),
            "",
            truncated,
        );
        let (code, body) = http_once(&ctx, &root, &req);
        assert_eq!(code, 400, "truncated revoke must be rejected: {body}");
        assert!(body.contains("invalid_json"), "{body}");

        let after = crate::audit::read(&root, 100, Some("connector.revoke"));
        let after_count = after.get("entries").and_then(|v| v.as_arr()).map(|a| a.len()).unwrap_or(0);
        assert_eq!(after_count, before_count, "revoke audit must not be written");
        assert_eq!(
            crate::connector::state::get(&root, "feishu").get("state").and_then(|v| v.as_str()),
            Some("unconfigured")
        );
        crate::connector::secrets::set_test_path(None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0c_callback_json_node_limit_rejects_before_business() {
        let root = tmp_root("wp0c-callback-nodes");
        let ctx = test_ctx(&root);
        let body = format!("[{}]", "0,".repeat(120_000));
        let req = post_req("/connectors/feishu/callback", None, "", &body);
        let (code, response) = http_once(&ctx, &root, &req);
        assert_eq!(code, 400, "{response}");
        assert!(response.contains("bad_json") || response.contains("invalid_json"), "{response}");
        assert!(!crate::connector::state::state_path(&root).exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pc04_upload_limits() {
        let root = tmp_root("upload");
        let ctx = test_ctx(&root);
        // html 扩展名拒绝
        let body = r#"{"filename":"evil.html","data":"aGVsbG8="}"#;
        let req = post_req("/agent/upload", Some(TOK), "", body);
        let (code, resp) = http_once(&ctx, &root, &req);
        assert_eq!(code, 400, "{}", resp);
        assert!(resp.contains("\"ext\""));
        assert!(!root.join("sandbox/uploads/evil.html").exists());
        // 无 Cookie 拒绝
        let req2 = post_req("/agent/upload", None, "", body);
        let (code2, _) = http_once(&ctx, &root, &req2);
        assert_eq!(code2, 403);
        // 白名单内 png 通过
        let body3 = r#"{"filename":"ok.txt","data":"aGVsbG8="}"#;
        let req3 = post_req("/agent/upload", Some(TOK), "", body3);
        let (code3, resp3) = http_once(&ctx, &root, &req3);
        assert_eq!(code3, 200, "{}", resp3);
        assert!(resp3.contains("\"ok\":true"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0c_malformed_http_gets_client_error_and_connection_close() {
        let root = tmp_root("wp0c-http");
        let ctx = test_ctx(&root);
        let long_target = format!("/health?x={}", "a".repeat(70 * 1024));
        let long_request = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            long_target
        );
        let cases: Vec<(&str, Vec<u8>, u16)> = vec![
            ("long-request-line", long_request.into_bytes(), 431),
            (
                "invalid-utf8-target",
                b"GET /\xff HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec(),
                400,
            ),
            (
                "invalid-utf8-header",
                b"GET /health HTTP/1.1\r\nX-Bad: \xff\r\n\r\n".to_vec(),
                400,
            ),
            (
                "invalid-utf8-query",
                b"GET /health?q=%FF HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_vec(),
                400,
            ),
            (
                "negative-content-length",
                b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nContent-Length: -1\r\n\r\n".to_vec(),
                400,
            ),
            (
                "overflow-content-length",
                b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 999999999999999999999999999\r\n\r\n".to_vec(),
                413,
            ),
            (
                "chunked-not-supported",
                b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_vec(),
                400,
            ),
            (
                "content-length-and-chunked",
                b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n{}".to_vec(),
                400,
            ),
        ];
        for (name, request, expected) in cases {
            let raw = http_raw_bytes(&ctx, &root, &request);
            let (code, body) = split_resp(&raw);
            assert_eq!(code, expected, "{name}: {body}");
            assert!(raw.contains("Connection: close"), "{name}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0c_truncated_body_and_bad_json_are_400_not_tool_calls() {
        let root = tmp_root("wp0c-json");
        let ctx = test_ctx(&root);
        let incomplete = b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nContent-Length: 20\r\n\r\n{}".to_vec();
        let raw = http_raw_bytes(&ctx, &root, &incomplete);
        let (code, body) = split_resp(&raw);
        assert_eq!(code, 400, "incomplete body: {body}");

        let request = post_req("/agent/run", Some(TOK), "", r#"{"message":"truncated"#);
        let (code, body) = http_once(&ctx, &root, &request);
        assert_eq!(code, 400, "truncated JSON must not reach tool dispatch: {body}");
        assert!(body.contains("bad_json"));

        let invalid_utf8 = b"POST /agent/run HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nContent-Length: 2\r\n\r\n{\xff".to_vec();
        let raw = http_raw_bytes(&ctx, &root, &invalid_utf8);
        let (code, body) = split_resp(&raw);
        assert_eq!(code, 400, "invalid UTF-8 body: {body}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0c_query_decode_never_slices_inside_utf8() {
        let result = std::panic::catch_unwind(|| parse_query("q=%aé&x=%ff"));
        assert!(result.is_ok(), "malformed percent escape must not panic");
        assert!(parse_query("q=%ff").is_none());
        assert_eq!(
            parse_query("q=100%25+ok").and_then(|m| m.get("q").cloned()),
            Some("100% ok".to_string())
        );
    }

    #[test]
    fn wp0c_content_length_bounds_are_checked_before_allocation() {
        assert_eq!(parse_content_length("-1"), Err(HttpParseError::BadRequest));
        assert_eq!(parse_content_length(""), Err(HttpParseError::BadRequest));
        assert_eq!(parse_content_length("1x"), Err(HttpParseError::BadRequest));
        assert_eq!(
            parse_content_length(&(MAX_HTTP_BODY_BYTES + 1).to_string()),
            Err(HttpParseError::BodyTooLarge)
        );
        assert_eq!(
            parse_content_length(&MAX_HTTP_BODY_BYTES.to_string()),
            Ok(MAX_HTTP_BODY_BYTES)
        );
    }

    fn parse_one_socket(
        request_prefix: &[u8],
        timeout: Duration,
        send_body: bool,
    ) -> Result<Option<ParsedHttpRequest>, HttpParseError> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let h = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_http_request_with_timeout(&mut stream, timeout)
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        client.write_all(request_prefix).unwrap();
        client.flush().unwrap();
        if send_body {
            let _ = client.shutdown(std::net::Shutdown::Write);
        }
        h.join().unwrap()
    }

    #[test]
    fn wp0c_slow_headers_time_out() {
        let result = parse_one_socket(
            b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n",
            Duration::from_millis(50),
            false,
        );
        assert_eq!(result, Err(HttpParseError::Timeout));
    }

    #[test]
    fn wp0c_body_vec_does_not_preallocate_declared_length() {
        let source = include_str!("server.rs");
        let parser = source
            .split("fn read_http_request_with_timeout")
            .nth(1)
            .and_then(|rest| rest.split("\nfn reject_http_parse").next())
            .expect("parser source");
        assert!(
            !parser.contains("Vec::with_capacity(content_len)"),
            "declared Content-Length must not reserve up to 48MiB before bytes arrive"
        );
        assert!(parser.contains("new_body_buffer"), "use bounded actual-buffer allocation helper");
    }

    #[test]
    fn wp0c_completed_header_after_deadline_is_timeout() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let h = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            tx.send(stream.try_clone().unwrap()).unwrap();
            read_http_request_with_timeout(&mut stream, Duration::from_millis(40))
        });
        let mut client = TcpStream::connect(addr).unwrap();
        let server_clone = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        // 让 socket read 不先超时，但保留解析器 40ms 的阶段 deadline。
        thread::sleep(Duration::from_millis(10));
        server_clone
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        thread::sleep(Duration::from_millis(60));
        client
            .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();
        let result = h.join().unwrap();
        assert_eq!(result, Err(HttpParseError::Timeout));
    }

    #[test]
    fn wp0c_large_body_is_not_counted_as_header() {
        let body = "x".repeat(70 * 1024);
        let request = format!(
            "POST /notifications/read HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let parsed = parse_one_socket(request.as_bytes(), Duration::from_secs(2), true)
            .expect("parser result")
            .expect("request");
        assert_eq!(parsed.2.len(), body.len());
    }

    /* -------------------- PC-31 审批中心 + 自动审批规则 -------------------- */

    #[test]
    fn pc31_auto_rule_scope_and_disable_and_forbidden() {
        let root = tmp_root("pc31");
        let ctx = test_ctx(&root);
        // 建立 deliverables/** 规则
        let req = post_req(
            "/approval/rules",
            Some(TOK),
            "",
            r#"{"action":"save","tool":"fs.write","scope":"deliverables/**","max_uses":0}"#,
        );
        let (code, body) = http_once(&ctx, &root, &req);
        assert_eq!(code, 200, "{}", body);
        let v = json::parse(&body).unwrap();
        let rule_id = v
            .get("rule")
            .and_then(|r| r.get("id"))
            .and_then(|x| x.as_str())
            .unwrap()
            .to_string();

        // 范围内 fs.write 免审批（无 approval id）执行成功，且审计含规则 id
        let req_w = post_req(
            "/fs/write",
            Some(TOK),
            "",
            r#"{"path":"deliverables/in.txt","content":"auto"}"#,
        );
        let (code2, body2) = http_once(&ctx, &root, &req_w);
        assert_eq!(code2, 200, "规则范围内应自动放行: {}", body2);
        assert_eq!(
            fs::read_to_string(root.join("deliverables/in.txt")).unwrap(),
            "auto"
        );
        let audit = crate::audit::read(&root, 20, Some("fs.write"));
        let last = &audit.get("entries").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(
            last.get("rule_id").and_then(|x| x.as_str()),
            Some(rule_id.as_str()),
            "审计应含规则 id: {}",
            last.to_compact()
        );

        // 范围外仍被拦（需要审批）
        let req_out = post_req(
            "/fs/write",
            Some(TOK),
            "",
            r#"{"path":"runs/out.txt","content":"no"}"#,
        );
        let (code3, body3) = http_once(&ctx, &root, &req_out);
        assert_eq!(code3, 403, "{}", body3);
        assert!(body3.contains("approval_required"));
        assert!(!root.join("runs/out.txt").exists());

        // exec / 密钥 / 通道类无法建立自动规则（接口拒）
        for tool in ["sandbox.run", "agent.config", "model.route.set", "channel.save", "msg.send", "channel.test"] {
            let b = format!(r#"{{"action":"save","tool":"{}","scope":"project"}}"#, tool);
            let r = post_req("/approval/rules", Some(TOK), "", &b);
            let (c, resp) = http_once(&ctx, &root, &r);
            assert_eq!(c, 403, "{} 应被拒绝: {}", tool, resp);
            assert!(resp.contains("forbidden"), "{}", resp);
        }
        // 任意路径写也拒
        let req_all = post_req(
            "/approval/rules",
            Some(TOK),
            "",
            r#"{"action":"save","tool":"fs.write","scope":"**"}"#,
        );
        let (c_all, b_all) = http_once(&ctx, &root, &req_all);
        assert_eq!(c_all, 403, "{}", b_all);
        // 重复规则被拒
        let req_dup = post_req(
            "/approval/rules",
            Some(TOK),
            "",
            r#"{"action":"save","tool":"fs.write","scope":"deliverables/**"}"#,
        );
        let (c_dup, b_dup) = http_once(&ctx, &root, &req_dup);
        assert_eq!(c_dup, 400, "{}", b_dup);
        assert!(b_dup.contains("duplicate"));
        // 过期规则被拒
        let req_exp = post_req(
            "/approval/rules",
            Some(TOK),
            "",
            r#"{"action":"save","tool":"fs.write","scope":"docs/**","expires_at":1}"#,
        );
        let (c_exp, b_exp) = http_once(&ctx, &root, &req_exp);
        assert_eq!(c_exp, 400, "{}", b_exp);
        assert!(b_exp.contains("expired"));

        // 停用立即生效：范围内也重新需要审批
        let tog = post_req(
            "/approval/rules",
            Some(TOK),
            "",
            &format!(r#"{{"action":"toggle","id":"{}","enabled":false}}"#, rule_id),
        );
        let (c_tog, b_tog) = http_once(&ctx, &root, &tog);
        assert_eq!(c_tog, 200, "{}", b_tog);
        let req_w2 = post_req(
            "/fs/write",
            Some(TOK),
            "",
            r#"{"path":"deliverables/in2.txt","content":"x"}"#,
        );
        let (c_w2, b_w2) = http_once(&ctx, &root, &req_w2);
        assert_eq!(c_w2, 403, "停用后应重新拦截: {}", b_w2);
        assert!(b_w2.contains("approval_required"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fwlab_post_route_approval_binding_replay_and_rule_forbidden() {
        for path in [
            "/fwlab/build", "/fwlab/prepare", "/fwlab/identify", "/fwlab/run",
            "/fwlab/cancel", "/fwlab/export",
        ] {
            assert_eq!(post_tool(path).as_deref(), Some(match path {
                "/fwlab/build" => "fwlab.build",
                "/fwlab/prepare" => "fwlab.prepare",
                "/fwlab/identify" => "fwlab.identify",
                "/fwlab/run" => "fwlab.run",
                "/fwlab/cancel" => "fwlab.cancel",
                _ => "fwlab.export",
            }));
        }

        for (name, safety) in [
            ("fwlab.run", Safety::Executes),
            ("fwlab.build", Safety::Executes),
            ("fwlab.identify", Safety::Executes),
            ("fwlab.cancel", Safety::Executes),
        ] {
            registry::register_test_tool(registry::ToolSpec {
                name, group: "firmware", summary: "test fwlab", safety,
                args: &[], returns: "test", lite: false,
            });
        }

        let root = tmp_root("fwlab-approval");
        let ctx = test_ctx(&root);
        let payload = r#"{"target":"atl-fc405","mode":"visual","work":"work/atlas4","erase_all":false}"#;
        let req = post_req("/fwlab/run", Some(TOK), "", payload);
        let (code, body) = http_once(&ctx, &root, &req);
        assert_eq!(code, 403, "无审批必须拒绝: {body}");
        assert!(body.contains("approval_required"));

        let issue_body = r#"{"path":"/fwlab/run","params":{"target":"atl-fc405","mode":"visual","work":"work/atlas4","erase_all":false}}"#;
        let issue_req = post_req("/approval/issue", Some(TOK), "", issue_body);
        let (issue_code, issued) = http_once(&ctx, &root, &issue_req);
        assert_eq!(issue_code, 200, "{issued}");
        assert!(issued.contains("target=atl-fc405"));
        assert!(issued.contains("mode=visual"));
        assert!(issued.contains("image_set=unavailable"));
        assert!(issued.contains("erase_all=false"));
        let aid = json::parse(&issued).unwrap()
            .get("approval_id").and_then(|x| x.as_str()).unwrap().to_string();

        // 篡改 mode 后不能核销原审批；不得启动任何任务。
        let tampered_body = r#"{"target":"atl-fc405","mode":"simulate","work":"work/atlas4","erase_all":false}"#;
        let bad_req = post_req(
            &format!("/fwlab/run?approval={aid}"), Some(TOK), "", tampered_body,
        );
        let (bad_code, bad_body) = http_once(&ctx, &root, &bad_req);
        assert_eq!(bad_code, 403, "{bad_body}");
        assert!(bad_body.contains("approval_mismatch"));

        // 未被篡改的原始参数可核销一次。单元测试不加载插件进程，因此只验证
        // 请求越过审批并进入工具分发；真实 Python 桥由 yuheng-drone 测试覆盖。
        let ok_req = post_req(
            &format!("/fwlab/run?approval={aid}"), Some(TOK), "", payload,
        );
        let (ok_code, ok_body) = http_once(&ctx, &root, &ok_req);
        assert_eq!(ok_code, 200, "{ok_body}");
        assert!(ok_body.contains("fwlab.run"), "{ok_body}");

        let (replay_code, replay_body) = http_once(&ctx, &root, &ok_req);
        assert_eq!(replay_code, 403, "重放必须失败: {replay_body}");
        assert!(replay_body.contains("approval_used"));

        // executes 工具不能建立自动规则；即使伪造规则文件也不会匹配。
        for tool in ["fwlab.run", "fwlab.build", "fwlab.identify", "fwlab.cancel"] {
            let body = format!(
                r#"{{"action":"save","tool":"{tool}","scope":"project","max_uses":0}}"#
            );
            let req = post_req("/approval/rules", Some(TOK), "", &body);
            let (code, resp) = http_once(&ctx, &root, &req);
            assert_eq!(code, 403, "{tool}: {resp}");
            assert!(resp.contains("forbidden"), "{tool}: {resp}");
        }
        let mut rule_args = HashMap::new();
        rule_args.insert("target".to_string(), "atl-fc405".to_string());
        assert!(rules::match_rule(&root, "fwlab.run", "executes", &rule_args).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fwlab_flash_requires_physical_confirm_and_erase_warning_is_bound() {
        let root = tmp_root("fwlab-flash-confirm");
        // flash 审批现在要求已成功 prepare 的镜像清单；补齐这个真实前置条件，
        // 断言仍是“审批摘要必须绑定 port/probe/擦除警告”，没有被放宽。
        let fwlab_dir = root.join("work").join("demo").join("firmware").join("fwlab");
        fs::create_dir_all(&fwlab_dir).unwrap();
        fs::write(
            fwlab_dir.join("prepare.json"),
            format!(r#"{{"image_set_sha256":"{}"}}"#, "a".repeat(64)),
        )
        .unwrap();
        let ctx = test_ctx(&root);
        let payload = r#"{"target":"atl-fc405","mode":"flash","physical_confirm":false,"erase_all":true}"#;
        let req = post_req("/fwlab/run", Some(TOK), "", payload);
        let (code, body) = http_once(&ctx, &root, &req);
        assert_eq!(code, 400, "{body}");
        assert!(body.contains("FW_PHYSICAL_CONFIRM_REQUIRED"));

        let issue_body = r#"{"path":"/fwlab/run","params":{"work":"work/demo","target":"atl-fc405","mode":"flash","physical_confirm":true,"erase_all":true,"port":"COM9","probe":"stlink"}}"#;
        let req = post_req("/approval/issue", Some(TOK), "", issue_body);
        let (code, body) = http_once(&ctx, &root, &req);
        assert_eq!(code, 200, "{body}");
        assert!(body.contains("port=COM9"));
        assert!(body.contains("probe=stlink"));
        assert!(body.contains("全片擦除"));
        assert!(body.contains("校准数据"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pc31_aggregate_pending_and_batch_approve() {
        let root = tmp_root("pc31b");
        let ctx = test_ctx(&root);
        write_pending_session(
            &root,
            "s1",
            "fs.write",
            json::parse(r#"{"path":"deliverables/p1.txt","content":"one"}"#).unwrap(),
        );
        write_pending_session(
            &root,
            "s2",
            "fs.write",
            json::parse(r#"{"path":"deliverables/p2.txt","content":"two"}"#).unwrap(),
        );
        // GET /approvals 聚合 pending
        let raw = http_raw(&ctx, &root, "GET /approvals HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n");
        let (code, body) = split_resp(&raw);
        assert_eq!(code, 200);
        let v = json::parse(&body).unwrap();
        assert_eq!(v.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(v.get("count").and_then(|x| x.as_f64()), Some(2.0));

        // 批量批准计划
        let req = post_req(
            "/approvals/batch",
            Some(TOK),
            "",
            r#"{"sessions":["s1","s2"],"decision":"approve"}"#,
        );
        let (code2, body2) = http_once(&ctx, &root, &req);
        assert_eq!(code2, 200, "{}", body2);
        let b = json::parse(&body2).unwrap();
        assert_eq!(b.get("all_ok").and_then(|x| x.as_bool()), Some(true), "{}", body2);
        assert_eq!(b.get("ok_count").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(
            fs::read_to_string(root.join("deliverables/p1.txt")).unwrap(),
            "one"
        );
        assert_eq!(
            fs::read_to_string(root.join("deliverables/p2.txt")).unwrap(),
            "two"
        );
        // 审批动作入审计
        let audit = crate::audit::read(&root, 20, Some("tool.approve"));
        assert_eq!(audit.get("count").and_then(|x| x.as_f64()), Some(2.0));
        // 聚合清空
        let raw2 = http_raw(&ctx, &root, "GET /approvals HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n");
        let (_, body3) = split_resp(&raw2);
        let v2 = json::parse(&body3).unwrap();
        assert_eq!(v2.get("count").and_then(|x| x.as_f64()), Some(0.0));
        let _ = fs::remove_dir_all(&root);
    }

    /* -------------------- PC-32 通知中心 -------------------- */

    #[test]
    fn pc32_notifications_http_roundtrip() {
        let root = tmp_root("pc32");
        let ctx = test_ctx(&root);
        let b1 = r#"{"kind":"approval","title":"待审批：fs.write","headline":"等待批准","body":"args","link":"chat:main","priority":"high","key":"k1"}"#;
        let req = post_req("/notifications/add", Some(TOK), "", b1);
        let (code, body) = http_once(&ctx, &root, &req);
        assert_eq!(code, 200, "{}", body);
        let v = json::parse(&body).unwrap();
        assert_eq!(v.get("deduped").and_then(|x| x.as_bool()), Some(false));
        // 同 key 30 分钟内去重
        let (_, body_dup) = http_once(&ctx, &root, &req);
        let vd = json::parse(&body_dup).unwrap();
        assert_eq!(vd.get("deduped").and_then(|x| x.as_bool()), Some(true));

        // GET /notifications：未读 1 条
        let raw = http_raw(&ctx, &root, "GET /notifications HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n");
        let (_, list_body) = split_resp(&raw);
        let l = json::parse(&list_body).unwrap();
        assert_eq!(l.get("unread").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(l.get("count").and_then(|x| x.as_f64()), Some(1.0));
        let entry = &l.get("entries").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(entry.get("kind").and_then(|x| x.as_str()), Some("approval"));
        assert!(entry.get("read_at").map(|x| x.is_null()).unwrap_or(false));

        // 设置：免打扰 + 类别开关
        let req_s = post_req(
            "/notifications/settings",
            Some(TOK),
            "",
            r#"{"dnd_start":"22:00","dnd_end":"08:00","desktop":true,"categories":{"schedule":false}}"#,
        );
        let (cs, bs) = http_once(&ctx, &root, &req_s);
        assert_eq!(cs, 200, "{}", bs);
        let sv = json::parse(&bs).unwrap();
        assert_eq!(
            sv.get("settings").and_then(|s| s.get("dnd_start")).and_then(|x| x.as_str()),
            Some("22:00")
        );
        assert_eq!(
            sv.get("settings").and_then(|s| s.get("categories")).and_then(|c| c.get("schedule")).and_then(|x| x.as_bool()),
            Some(false)
        );
        // 标记已读（SQLite/文件持久化，刷新后未读保持为 0）
        let req_r = post_req("/notifications/read", Some(TOK), "", r#"{"all":true}"#);
        let (cr, br) = http_once(&ctx, &root, &req_r);
        assert_eq!(cr, 200, "{}", br);
        let rv = json::parse(&br).unwrap();
        assert_eq!(rv.get("unread").and_then(|x| x.as_f64()), Some(0.0));
        let raw2 = http_raw(&ctx, &root, "GET /notifications?unread=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n");
        let (_, list_body2) = split_resp(&raw2);
        let l2 = json::parse(&list_body2).unwrap();
        assert_eq!(l2.get("count").and_then(|x| x.as_f64()), Some(0.0));
        // SSE 需要令牌
        let raw3 = http_raw(&ctx, &root, "GET /notifications/stream HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let (c3, _) = split_resp(&raw3);
        assert_eq!(c3, 403);
        let _ = fs::remove_dir_all(&root);
    }

    /* -------------------- PC-36 审计中心 / 备份恢复 -------------------- */

    #[test]
    fn pc36_audit_detail_diff_export_and_restore() {
        let root = tmp_root("pc36");
        let ctx = test_ctx(&root);
        // 写 v1
        let aid1 = issue_approval(
            &ctx,
            &root,
            r#"{"path":"/fs/write","params":{"path":"deliverables/r.txt","content":"v1"}}"#,
        );
        let req1 = post_req(
            &format!("/fs/write?approval={}", aid1),
            Some(TOK),
            "",
            r#"{"path":"deliverables/r.txt","content":"v1"}"#,
        );
        let (c1, b1) = http_once(&ctx, &root, &req1);
        assert_eq!(c1, 200, "{}", b1);
        // 写 v2（覆盖，生成 v1 备份）
        let aid2 = issue_approval(
            &ctx,
            &root,
            r#"{"path":"/fs/write","params":{"path":"deliverables/r.txt","content":"v2"}}"#,
        );
        let req2 = post_req(
            &format!("/fs/write?approval={}", aid2),
            Some(TOK),
            "",
            r#"{"path":"deliverables/r.txt","content":"v2"}"#,
        );
        let (c2, b2) = http_once(&ctx, &root, &req2);
        assert_eq!(c2, 200, "{}", b2);
        let v2 = json::parse(&b2).unwrap();
        let _backup_id = v2
            .get("data")
            .and_then(|d| d.get("backup_id"))
            .and_then(|x| x.as_str())
            .expect("覆盖写应返回 backup_id")
            .to_string();

        // 审计中心筛选：fs.write 两条
        let raw = http_raw(
            &ctx,
            &root,
            "GET /audit?action=fs.write&limit=10 HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n",
        );
        let (_, audit_body) = split_resp(&raw);
        let a = json::parse(&audit_body).unwrap();
        let entries = a.get("entries").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(entries.len(), 2);
        let latest = &entries[0];
        let line = latest.get("_line").and_then(|x| x.as_f64()).unwrap() as usize;
        let backup_id = latest
            .get("backup_id")
            .and_then(|x| x.as_str())
            .unwrap()
            .to_string();
        assert!(!backup_id.is_empty());

        // 详情 + Diff
        let raw_d = http_raw(
            &ctx,
            &root,
            &format!(
                "GET /audit/detail?line={} HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n",
                line
            ),
        );
        let (cd, bd) = split_resp(&raw_d);
        assert_eq!(cd, 200);
        let d = json::parse(&bd).unwrap();
        assert_eq!(d.get("ok").and_then(|x| x.as_bool()), Some(true), "{}", bd);
        assert_eq!(d.get("before").and_then(|x| x.as_str()), Some("v1"));
        assert_eq!(d.get("after").and_then(|x| x.as_str()), Some("v2"));
        let diff = d.get("diff").and_then(|x| x.as_str()).unwrap_or("");
        assert!(diff.contains("- v1") && diff.contains("+ v2"), "diff={}", diff);

        // 导出 CSV
        let raw_e = http_raw(
            &ctx,
            &root,
            "GET /audit/export?format=csv&action=fs.write HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n",
        );
        let (ce, be) = split_resp(&raw_e);
        assert_eq!(ce, 200);
        assert!(be.starts_with("ts,action,id"));
        assert!(be.contains("fs.write"));

        // 一键恢复（需一次性审批，绑定 backup.restore + id）
        let issue_body = format!(
            r#"{{"tool":"backup.restore","args":{{"id":"{}"}}}}"#,
            backup_id
        );
        let rid = issue_approval(&ctx, &root, &issue_body);
        let req_r = post_req(
            &format!("/backup/restore?approval={}", rid),
            Some(TOK),
            "",
            &format!(r#"{{"id":"{}"}}"#, backup_id),
        );
        let (cr, br) = http_once(&ctx, &root, &req_r);
        assert_eq!(cr, 200, "{}", br);
        let rv = json::parse(&br).unwrap();
        assert_eq!(
            rv.get("data").and_then(|d| d.get("restored")).and_then(|x| x.as_bool()),
            Some(true),
            "{}",
            br
        );
        assert_eq!(
            fs::read_to_string(root.join("deliverables/r.txt")).unwrap(),
            "v1"
        );
        // 恢复动作入审计
        let audit_r = crate::audit::read(&root, 20, Some("backup.restore"));
        assert_eq!(audit_r.get("count").and_then(|x| x.as_f64()), Some(1.0));
        let _ = fs::remove_dir_all(&root);
    }

    /* -------------------- PC-38 doctor -------------------- */

    #[test]
    fn pc38_doctor_report_and_fix() {
        let root = tmp_root("pc38");
        let ctx = test_ctx(&root);
        let raw = http_raw(&ctx, &root, "GET /doctor HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n");
        let (code, body) = split_resp(&raw);
        assert_eq!(code, 200);
        let v = json::parse(&body).unwrap();
        assert_eq!(v.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(v.get("exit_code").and_then(|x| x.as_f64()), Some(1.0));
        let checks = v.get("checks").and_then(|x| x.as_arr()).unwrap();
        let assets = checks
            .iter()
            .find(|c| c.get("id").and_then(|x| x.as_str()) == Some("assets"))
            .unwrap();
        assert_eq!(assets.get("status").and_then(|x| x.as_str()), Some("fail"));
        assert!(!assets.get("reason").and_then(|x| x.as_str()).unwrap_or("").is_empty());
        assert!(!assets.get("fix").unwrap().is_null());

        // 一键修复 → 验证台有数据（assets 检查变 ok）
        let req_fix = post_req("/doctor/fix", Some(TOK), "", "");
        let (cf, bf) = http_once(&ctx, &root, &req_fix);
        assert_eq!(cf, 200, "{}", bf);
        assert!(root.join("deliverables/demo-bracket/asset.json").is_file());
        let raw2 = http_raw(&ctx, &root, "GET /doctor HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n");
        let (_, body2) = split_resp(&raw2);
        let v2 = json::parse(&body2).unwrap();
        let checks2 = v2.get("checks").and_then(|x| x.as_arr()).unwrap();
        let assets2 = checks2
            .iter()
            .find(|c| c.get("id").and_then(|x| x.as_str()) == Some("assets"))
            .unwrap();
        assert_eq!(assets2.get("status").and_then(|x| x.as_str()), Some("ok"));
        let _ = fs::remove_dir_all(&root);
    }

    /// PC-30 + PC-04：POST /agent/answer 需会话令牌 + 一次性审批令牌；核销后不能重放。
    #[test]
    fn agent_answer_post_http_roundtrip() {
        let root = tmp_root("answer");
        let ctx = test_ctx(&root);
        fs::create_dir_all(root.join(".yuheng").join("questions")).unwrap();
        fs::create_dir_all(root.join(".yuheng").join("sessions")).unwrap();
        let mut a = HashMap::new();
        a.insert("question".to_string(), "继续吗？".to_string());
        a.insert("options".to_string(), r#"["继续","停"]"#.to_string());
        a.insert("timeout_s".to_string(), "0".to_string());
        let card = crate::question::create(&root, "main", "call_1", &a).unwrap();
        let qid = card.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        let mut state = Json::obj();
        state.set("schema", Json::Str("yuheng/agent-session@1".into()));
        state.set("messages", Json::Arr(vec![]));
        let mut p = Json::obj();
        p.set("kind", Json::Str("question".into()));
        p.set("question_id", Json::Str(qid.clone()));
        p.set("tool_call_id", Json::Str("call_1".into()));
        state.set("pending", p);
        fs::write(
            root.join(".yuheng").join("sessions").join("main.json"),
            state.to_pretty(),
        )
        .unwrap();

        let body = format!(r#"{{"id":"{}","session":"main","action":"cancel"}}"#, qid);
        // 无会话令牌 → 403
        let req_no_cookie = post_req("/agent/answer", None, "", &body);
        let (code, resp) = http_once(&ctx, &root, &req_no_cookie);
        assert_eq!(code, 403, "无会话令牌应拒绝: {}", resp);
        assert!(resp.contains("auth_required"));
        // 有会话令牌但没有一次性审批令牌 → 403 approval_required
        let req_no_appr = post_req("/agent/answer", Some(TOK), "", &body);
        let (code_a, resp_a) = http_once(&ctx, &root, &req_no_appr);
        assert_eq!(code_a, 403, "无审批令牌应拒绝: {}", resp_a);
        assert!(resp_a.contains("approval_required"));

        // 申请审批令牌 → 执行成功
        let issue_body = format!(
            r#"{{"path":"/agent/answer","params":{{"id":"{}","session":"main","action":"cancel"}}}}"#,
            qid
        );
        let aid = issue_approval(&ctx, &root, &issue_body);
        let req_ok = post_req(
            &format!("/agent/answer?approval={}", aid),
            Some(TOK),
            "",
            &body,
        );
        let (code2, resp2) = http_once(&ctx, &root, &req_ok);
        assert_eq!(code2, 200, "resp={}", resp2);
        let v = crate::json::parse(&resp2).unwrap();
        assert_eq!(v.get("ok").and_then(|x| x.as_bool()), Some(true));
        let data = v.get("data").unwrap();
        assert_eq!(
            data.get("status").and_then(|x| x.as_str()),
            Some("answer_recorded")
        );
        let after = crate::question::load(&root, &qid).unwrap();
        assert_eq!(after.get("status").and_then(|x| x.as_str()), Some("cancelled"));

        // 重放同一个 approval → 403 approval_used（界面第二次重放失败）
        let (code_replay, resp_replay) = http_once(&ctx, &root, &req_ok);
        assert_eq!(code_replay, 403, "重放应失败: {}", resp_replay);
        assert!(resp_replay.contains("approval_used"));

        // 再答同一张卡（重新申请审批）被拒（已收口）
        let aid2 = issue_approval(&ctx, &root, &issue_body);
        let req_dup = post_req(
            &format!("/agent/answer?approval={}", aid2),
            Some(TOK),
            "",
            &body,
        );
        let (code_dup, resp_dup) = http_once(&ctx, &root, &req_dup);
        assert_eq!(code_dup, 200);
        let dup = crate::json::parse(&resp_dup).unwrap();
        assert_eq!(dup.get("ok").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(
            dup.get("error").and_then(|e| e.get("code")).and_then(|x| x.as_str()),
            Some("conflict")
        );

        // GET /agent/questions 能查到这张已收口的卡
        let req_get = "GET /agent/questions?session=main HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: yh_session=test-token-abc\r\nConnection: close\r\n\r\n";
        let (code3, resp3) = http_once(&ctx, &root, req_get);
        assert_eq!(code3, 200);
        let g = crate::json::parse(&resp3).unwrap();
        assert_eq!(
            g.get("data").and_then(|d| d.get("count")).and_then(|x| x.as_f64()),
            Some(1.0)
        );
        let _ = fs::remove_dir_all(&root);
    }

    /* -------------------- WP0/0.A 静态文件路径穿越 -------------------- */

    struct StaticSandbox {
        base: PathBuf,
        root: PathBuf,
        outside: PathBuf,
        marker: String,
    }

    impl StaticSandbox {
        fn new(tag: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let base = std::env::temp_dir().join(format!(
                "yuheng-wp0a-{tag}-{}-{unique}",
                std::process::id()
            ));
            // root 位于 base/server/root：两次 .. 恰好到达 base，outside 在 root 外。
            let root = base.join("server").join("root");
            let outside_dir = base.join("outside");
            fs::create_dir_all(&root).unwrap();
            fs::create_dir_all(outside_dir.join("Windows")).unwrap();

            let marker = format!("YUHENG_STATIC_TRAP_DO_NOT_SERVE_{unique}");
            let outside = outside_dir.join("agent.json");
            fs::write(&outside, &marker).unwrap();
            fs::write(outside_dir.join("Windows").join("win.ini"), &marker).unwrap();
            Self {
                base,
                root,
                outside,
                marker,
            }
        }

        fn url_path(path: &Path) -> String {
            path.display().to_string().replace('\\', "/")
        }
    }

    impl Drop for StaticSandbox {
        fn drop(&mut self) {
            // 只清理由本次测试创建的唯一 base，不触碰系统目录或其他临时文件。
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn assert_common_static_404(path: &str, code: u16, body: &str) {
        assert_eq!(code, 404, "path {} response: {}", path, body);
        let v = json::parse(body).unwrap_or_else(|_| panic!("invalid 404 json for {path}: {body}"));
        let err = v.get("error").unwrap_or_else(|| panic!("missing error for {path}: {body}"));
        assert_eq!(
            err.get("code").and_then(|x| x.as_str()),
            Some("not_found"),
            "path {} must use common not_found code: {}",
            path,
            body
        );
        assert_eq!(
            err.get("message").and_then(|x| x.as_str()),
            Some("未知路由"),
            "path {} must not reveal existence/read failure: {}",
            path,
            body
        );
    }

    #[test]
    fn wp0a_absolute_drive_path_cannot_escape_server_root() {
        let sandbox = StaticSandbox::new("drive");
        let root = &sandbox.root;
        let ctx = test_ctx(root);
        let outside_url = StaticSandbox::url_path(&sandbox.outside);
        let request_path = format!("/{outside_url}");

        let raw = http_raw(&ctx, root, &get_req(&request_path));
        let (code, body) = split_resp(&raw);
        assert_eq!(
            code, 400,
            "absolute temp path should be rejected before any read: {body}"
        );
        assert!(!raw.contains(&sandbox.marker));
        assert!(!body.contains(&sandbox.base.display().to_string()));
    }

    #[test]
    fn wp0a_static_attacks_return_400_or_404_without_file_contents() {
        let sandbox = StaticSandbox::new("attacks");
        let root = &sandbox.root;
        let ctx = test_ctx(root);
        fs::create_dir_all(root.join("ui").join("app").join("m")).unwrap();

        // 盘符和 .. 全部指向本 sandbox 的 root 外唯一诱捕文件；
        // 即使检查失效，也不会读取真实 Windows、用户目录或 agent.json。
        let outside_url = StaticSandbox::url_path(&sandbox.outside);
        let encoded_colon_url = outside_url.replacen(':', "%3a", 1);
        let cases = vec![
            (format!("/{outside_url}"), 400),
            (format!("/m/{outside_url}"), 400),
            (format!("/{encoded_colon_url}"), 400),
            ("/..%2f..%2foutside%2fWindows%2fwin.ini".to_string(), 404),
            ("/%2e%2e/%2e%2e/outside/agent.json".to_string(), 404),
            ("/..%5c..%5coutside%5cWindows%5cwin.ini".to_string(), 400),
            (
                "/%252e%252e/%252e%252e/outside/agent.json".to_string(),
                400,
            ),
            ("/%252f%252fserver%252fshare/agent.json".to_string(), 400),
            ("/%00outside%2fagent.json".to_string(), 400),
            ("/%ffoutside%2fagent.json".to_string(), 400),
            ("/%éoutside%2fagent.json".to_string(), 400),
            ("/..\\..\\outside\\agent.json".to_string(), 400),
            ("//server/share/agent.json".to_string(), 400),
            ("/%2f%2fserver/share/agent.json".to_string(), 400),
            ("/%".to_string(), 400),
            (
                "/m/..%2f..%2f..%2f..%2f..%2foutside%2fagent.json".to_string(),
                404,
            ),
        ];

        for (path, expected) in cases {
            let raw = http_raw(&ctx, root, &get_req(&path));
            let (code, body) = split_resp(&raw);
            if expected == 404 {
                assert_common_static_404(&path, code, &body);
            } else {
                assert_eq!(code, expected, "path {} response: {}", path, body);
                let v = json::parse(&body).unwrap();
                assert_eq!(
                    v.get("error")
                        .and_then(|e| e.get("code"))
                        .and_then(|x| x.as_str()),
                    Some("invalid_static_path"),
                    "path {} response: {}",
                    path,
                    body
                );
            }
            assert!(
                !raw.contains(&sandbox.marker),
                "path {} leaked trap contents",
                path
            );
            assert!(
                !body.contains("win.ini") && !body.contains("agent.json"),
                "path {} echoed target name: {}",
                path,
                body
            );
            assert!(
                !body.contains(&root.display().to_string())
                    && !body.contains(&sandbox.base.display().to_string()),
                "path {} leaked absolute sandbox path: {}",
                path,
                body
            );
        }
    }

    #[test]
    fn wp0a_encoded_api_prefix_cannot_fall_through_to_static() {
        let root = tmp_root("wp0a-encoded-api");
        let ctx = test_ctx(&root);
        let marker = "YUHENG_RESERVED_PREFIX_TRAP_DO_NOT_SERVE";
        for dir in ["audit", "tools", "spec"] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join("secret.txt"), marker).unwrap();
        }

        let cases = [
            "/a%75dit/secret.txt",
            "/tool%73/secret.txt",
            "/s%70ec/secret.txt",
            "/AUDIT/secret.txt",
            "/./audit/secret.txt",
            "/%2e/audit/secret.txt",
            "/.//audit/secret.txt",
            "/%2e//audit/secret.txt",
            "/%2e%2faudit/secret.txt",
            "/./%61udit/secret.txt",
            "/a%75dit/secret.txt?download=1",
        ];
        for path in cases {
            let raw = http_raw(&ctx, &root, &get_req(path));
            let (code, body) = split_resp(&raw);
            assert_common_static_404(path, code, &body);
            assert!(!raw.contains(marker), "path {} leaked reserved file", path);
            assert!(!body.contains(&root.display().to_string()));
        }

        // 双重编码不会被再次解码成 /audit；非法编码也不能触发 panic。
        for path in ["/a%2575dit/secret.txt", "/a%75dit/%ffsecret.txt"] {
            let raw = http_raw(&ctx, &root, &get_req(path));
            let (code, body) = split_resp(&raw);
            assert!(
                code == 400 || code == 404,
                "path {} unexpected status {}: {}",
                path,
                code,
                body
            );
            assert!(!raw.contains(marker));
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0a_symlink_or_junction_escape_is_rejected() {
        let sandbox = StaticSandbox::new("link");
        let root = &sandbox.root;
        let ctx = test_ctx(root);
        let file_link = root.join("escape-file.json");
        let dir_link = root.join("escape-dir");
        let mut request_path = None;
        let mut failures = Vec::new();

        #[cfg(windows)]
        {
            match std::os::windows::fs::symlink_file(&sandbox.outside, &file_link) {
                Ok(()) => request_path = Some("/escape-file.json".to_string()),
                Err(e) => failures.push(format!("symlink_file: {e}")),
            }
            if request_path.is_none() {
                // junction 通常不需要普通用户的 SeCreateSymbolicLinkPrivilege。
                let outside_dir = sandbox.outside.parent().unwrap();
                let output = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(&dir_link)
                    .arg(outside_dir)
                    .output();
                match output {
                    Ok(o) if o.status.success() => {
                        request_path = Some("/escape-dir/agent.json".to_string())
                    }
                    Ok(o) => failures.push(format!(
                        "mklink /J: {}",
                        String::from_utf8_lossy(&o.stderr).trim()
                    )),
                    Err(e) => failures.push(format!("mklink /J spawn: {e}")),
                }
            }
        }
        #[cfg(unix)]
        {
            match std::os::unix::fs::symlink(&sandbox.outside, &file_link) {
                Ok(()) => request_path = Some("/escape-file.json".to_string()),
                Err(e) => failures.push(format!("unix symlink: {e}")),
            }
        }

        let Some(path) = request_path else {
            eprintln!(
                "SKIP: wp0a_symlink_or_junction_escape_is_rejected: unable to create link: {}",
                failures.join("; ")
            );
            return;
        };
        let raw = http_raw(&ctx, root, &get_req(&path));
        let (code, body) = split_resp(&raw);
        assert_common_static_404(&path, code, &body);
        assert!(!raw.contains(&sandbox.marker));
    }

    #[test]
    fn wp0a_normal_static_files_dot_names_and_query_keep_working() {
        let root = tmp_root("wp0a-normal");
        let ctx = test_ctx(&root);
        let app = root.join("ui").join("app");
        fs::create_dir_all(app.join("styles")).unwrap();
        fs::create_dir_all(app.join("m")).unwrap();
        fs::create_dir_all(root.join("reports")).unwrap();
        fs::write(app.join("index.html"), "INDEX_OK").unwrap();
        fs::write(app.join("app.js"), "APP_OK").unwrap();
        fs::write(app.join("styles").join("tokens.css"), "CSS_OK").unwrap();
        fs::write(app.join("m").join("index.html"), "MOBILE_OK").unwrap();
        fs::write(app.join("m").join("manifest.webmanifest"), "M_MANIFEST_OK").unwrap();
        fs::write(app.join("m").join("sw.js"), "M_SW_OK").unwrap();
        fs::write(app.join("m").join("icon.svg"), "M_ICON_OK").unwrap();
        fs::write(root.join("manifest.webmanifest"), "MANIFEST_OK").unwrap();
        fs::write(root.join("sw.js"), "SW_OK").unwrap();
        fs::write(root.join("icon.svg"), "ICON_OK").unwrap();
        fs::write(root.join("reports").join("annual..2026.txt"), "DOTS_OK").unwrap();
        fs::write(root.join("reports").join("a+b.txt"), "PLUS_OK").unwrap();
        fs::write(root.join("reports").join("space name.txt"), "SPACE_OK").unwrap();
        fs::write(root.join("reports").join("pct%25.txt"), "PERCENT_OK").unwrap();

        let cases = [
            ("/", "INDEX_OK"),
            ("/?view=bench", "INDEX_OK"),
            ("/ui/app/index.html", "INDEX_OK"),
            ("/ui//app/./index.html", "INDEX_OK"),
            ("/%75i/app/index.html", "INDEX_OK"),
            ("/ui/app/app.js", "APP_OK"),
            ("/ui/app/./app.js?next=/C:/Windows/win.ini&token=query-secret", "APP_OK"),
            ("/ui/app/styles/tokens.css", "CSS_OK"),
            ("/m", "MOBILE_OK"),
            ("/m/", "MOBILE_OK"),
            ("/m/manifest.webmanifest", "M_MANIFEST_OK"),
            ("/m/sw.js", "M_SW_OK"),
            ("/m/icon.svg", "M_ICON_OK"),
            ("/manifest.webmanifest", "MANIFEST_OK"),
            ("/sw.js", "SW_OK"),
            ("/icon.svg", "ICON_OK"),
            ("/reports/annual..2026.txt", "DOTS_OK"),
            ("/reports/a+b.txt", "PLUS_OK"),
            ("/reports/space%20name.txt", "SPACE_OK"),
            ("/reports/pct%2525.txt", "PERCENT_OK"),
        ];
        for (path, expected_body) in cases {
            let raw = http_raw(&ctx, &root, &get_req(path));
            let (code, body) = split_resp(&raw);
            assert_eq!(code, 200, "path {} response: {}", path, body);
            assert!(body.contains(expected_body), "path {} body: {}", path, body);
        }

        // 仓库当前没有根级 favicon.ico，既有行为是 204；不借安全修复新建 WP1 资源。
        let (favicon_code, _) = http_once(&ctx, &root, &get_req("/favicon.ico"));
        assert_eq!(favicon_code, 204);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0a_unreadable_and_missing_files_have_identical_404() {
        let root = tmp_root("wp0a-unreadable");
        let ctx = test_ctx(&root);
        let unreadable = root.join("unreadable.txt");
        fs::write(&unreadable, "UNREADABLE_SECRET").unwrap();

        let mut unreadable_response = None;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&unreadable).unwrap().permissions();
            perms.set_mode(0o000);
            fs::set_permissions(&unreadable, perms).unwrap();
            if fs::read(&unreadable).is_err() {
                unreadable_response =
                    Some(http_once(&ctx, &root, &get_req("/unreadable.txt")));
            } else {
                eprintln!("SKIP: wp0a_unreadable_and_missing_files_have_identical_404: current user can read mode 000");
            }
            let mut perms = fs::metadata(&unreadable).unwrap().permissions();
            perms.set_mode(0o600);
            let _ = fs::set_permissions(&unreadable, perms);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // 不共享读/写/删除；同进程后续 CreateFile 也会因共享冲突失败。
            let held = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&unreadable);
            match held {
                Ok(_handle) if fs::read(&unreadable).is_err() => {
                    unreadable_response =
                        Some(http_once(&ctx, &root, &get_req("/unreadable.txt")));
                }
                Ok(_) => eprintln!(
                    "SKIP: wp0a_unreadable_and_missing_files_have_identical_404: share_mode(0) did not block another read"
                ),
                Err(e) => eprintln!(
                    "SKIP: wp0a_unreadable_and_missing_files_have_identical_404: unable to hold file exclusively: {e}"
                ),
            }
        }

        let Some((unreadable_code, unreadable_body)) = unreadable_response else {
            let _ = fs::remove_dir_all(&root);
            return;
        };
        assert_common_static_404("/unreadable.txt", unreadable_code, &unreadable_body);
        assert!(!unreadable_body.contains("UNREADABLE_SECRET"));
        assert!(!unreadable_body.contains("Permission denied"));
        assert!(!unreadable_body.contains("sharing violation"));

        let (missing_code, missing_body) =
            http_once(&ctx, &root, &get_req("/definitely-missing.txt"));
        assert_common_static_404("/definitely-missing.txt", missing_code, &missing_body);
        assert_eq!(unreadable_code, missing_code);
        assert_eq!(unreadable_body, missing_body);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0a_fixture_fallback_and_primary_root_still_serve_files() {
        let root = tmp_root("wp0a-fixture");
        let ctx = test_ctx(&root);
        fs::create_dir_all(root.join("fixtures").join("demo").join("deliverables")).unwrap();
        fs::write(
            root.join("fixtures")
                .join("demo")
                .join("deliverables")
                .join("fallback.json"),
            "FIXTURE_OK",
        )
        .unwrap();
        fs::write(root.join("deliverables").join("primary.json"), "PRIMARY_OK").unwrap();

        let (code, body) = http_once(
            &ctx,
            &root,
            &get_req("/deliverables/fallback.json?project=demo"),
        );
        assert_eq!(code, 200, "{}", body);
        assert!(body.contains("FIXTURE_OK"));

        let (code, body) = http_once(&ctx, &root, &get_req("/deliverables/primary.json"));
        assert_eq!(code, 200, "{}", body);
        assert!(body.contains("PRIMARY_OK"));

        let (code, body) = http_once(&ctx, &root, &get_req("/deliverables/missing.json"));
        assert_common_static_404("/deliverables/missing.json", code, &body);
        assert!(!body.contains(&root.display().to_string()));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0b_dual_root_project_data_and_ui_shell_stay_separate() {
        let project = tmp_root("wp0b-dual-project");
        let ui = tmp_root("wp0b-dual-ui");
        fs::create_dir_all(project.join("ui").join("app")).unwrap();
        fs::create_dir_all(ui.join("ui").join("app")).unwrap();

        // 项目数据只从活动项目 root 取，UI 根的同名文件不能覆盖。
        fs::write(
            project.join("deliverables").join("project-only.txt"),
            "PROJECT_ONLY",
        )
        .unwrap();
        fs::write(
            project.join("deliverables").join("shadow.txt"),
            "PROJECT_WINS",
        )
        .unwrap();
        fs::write(ui.join("deliverables").join("shadow.txt"), "UI_SHADOW_MUST_NOT_WIN").unwrap();

        // `/` 与 `/ui/*` 只认 UI 根；项目 root 中的同名 UI 入口不得顶替。
        fs::write(
            project.join("ui").join("app").join("index.html"),
            "PROJECT_UI_MUST_NOT_BE_SERVED",
        )
        .unwrap();
        fs::write(ui.join("ui").join("app").join("index.html"), "UI_INDEX_OK").unwrap();

        let mut ctx = test_ctx(&project);
        ctx.server_root = ui.clone();
        ctx.project_root = project.clone();

        let (code, body) = http_once(
            &ctx,
            &project,
            &get_req("/deliverables/project-only.txt"),
        );
        assert_eq!(code, 200, "project-only data: {body}");
        assert!(body.contains("PROJECT_ONLY"));

        let (code, body) = http_once(&ctx, &project, &get_req("/deliverables/shadow.txt"));
        assert_eq!(code, 200, "shadow data: {body}");
        assert!(body.contains("PROJECT_WINS"));
        assert!(!body.contains("UI_SHADOW_MUST_NOT_WIN"));

        let (code, body) = http_once(&ctx, &project, &get_req("/ui/app/index.html"));
        assert_eq!(code, 200, "ui entry: {body}");
        assert!(body.contains("UI_INDEX_OK"));
        assert!(!body.contains("PROJECT_UI_MUST_NOT_BE_SERVED"));

        let (code, body) = http_once(&ctx, &project, &get_req("/"));
        assert_eq!(code, 200, "root ui: {body}");
        assert!(body.contains("UI_INDEX_OK"));
        assert!(!body.contains("PROJECT_UI_MUST_NOT_BE_SERVED"));

        let _ = fs::remove_dir_all(&project);
        let _ = fs::remove_dir_all(&ui);
    }

    #[test]
    fn wp0b_public_shell_case_variants_cannot_fall_through_to_project_data() {
        let project = tmp_root("wp0b-shell-case-project");
        let ui = tmp_root("wp0b-shell-case-ui");
        fs::create_dir_all(project.join("M")).unwrap();
        fs::write(project.join("M").join("secret.txt"), "PROJECT_M_SECRET").unwrap();
        fs::create_dir_all(project.join("UI")).unwrap();
        fs::write(project.join("UI").join("secret.txt"), "PROJECT_UI_SECRET").unwrap();
        fs::write(project.join("FAVICON.ICO"), "PROJECT_FAVICON_SECRET").unwrap();
        fs::create_dir_all(ui.join("ui").join("app").join("m")).unwrap();
        fs::write(ui.join("ui").join("app").join("m").join("index.html"), "MOBILE_UI_OK").unwrap();

        let mut ctx = test_ctx(&project);
        ctx.server_root = ui.clone();
        ctx.project_root = project.clone();

        for path in ["/M/secret.txt", "/m/secret.txt", "/UI/secret.txt"] {
            let (code, body) = http_once(&ctx, &project, &get_req(path));
            assert!(
                code == 400 || code == 404,
                "case-variant project shell {path}: {code} {body}"
            );
            assert!(!body.contains("PROJECT_M_SECRET"));
            assert!(!body.contains("PROJECT_UI_SECRET"));
        }
        for path in ["/M/api/cards", "/M/api/ping"] {
            let (code, body) = http_once(&ctx, &project, &anon_get_req(path));
            assert_eq!(code, 403, "{path}: {body}");
            assert!(body.contains("auth_required"), "{path}: {body}");
        }

        let (code, body) = http_once(&ctx, &project, &get_req("/m/"));
        assert_eq!(code, 200, "lowercase mobile shell: {body}");
        assert!(body.contains("MOBILE_UI_OK"));
        let (code, body) = http_once(&ctx, &project, &get_req("/M/"));
        assert_eq!(code, 200, "uppercase mobile shell: {body}");
        assert!(body.contains("MOBILE_UI_OK"));

        let _ = fs::remove_dir_all(&project);
        let _ = fs::remove_dir_all(&ui);
    }

    #[test]
    fn wp0b_dual_fixture_roots_and_missing_project_fallback_are_independent() {
        let project = tmp_root("wp0b-dual-fixture-project");
        let ui = tmp_root("wp0b-dual-fixture-ui");
        fs::create_dir_all(project.join("fixtures").join("demo").join("deliverables")).unwrap();
        fs::create_dir_all(ui.join("fixtures").join("demo").join("deliverables")).unwrap();
        fs::write(
            project
                .join("fixtures")
                .join("demo")
                .join("deliverables")
                .join("project-fixture.json"),
            "PROJECT_FIXTURE_OK",
        )
        .unwrap();
        fs::write(
            ui.join("fixtures")
                .join("demo")
                .join("deliverables")
                .join("ui-fixture.json"),
            "UI_FIXTURE_OK",
        )
        .unwrap();

        let mut ctx = test_ctx(&project);
        ctx.server_root = ui.clone();
        ctx.project_root = project.clone();

        let (code, body) = http_once(
            &ctx,
            &project,
            &get_req("/deliverables/project-fixture.json"),
        );
        assert_eq!(code, 200, "project fixture: {body}");
        assert!(body.contains("PROJECT_FIXTURE_OK"));

        let (code, body) = http_once(
            &ctx,
            &project,
            &get_req("/deliverables/ui-fixture.json"),
        );
        assert_eq!(code, 200, "ui fixture: {body}");
        assert!(body.contains("UI_FIXTURE_OK"));

        // 项目 root 不存在时，不能把整个 UI/发布根当成项目数据根：
        // 配置、运行记录和非演示交付文件都不得借失效项目根被读取。
        let missing_project = project.join("does-not-exist");
        fs::create_dir_all(ui.join("config")).unwrap();
        fs::create_dir_all(ui.join("runs")).unwrap();
        fs::write(ui.join("config").join("agent.json"), "FAKE_CONFIG_MUST_NOT_LEAK").unwrap();
        fs::write(ui.join("runs").join("private.txt"), "FAKE_RUN_MUST_NOT_LEAK").unwrap();
        fs::write(
            ui.join("deliverables").join("not-demo.txt"),
            "NOT_EXPLICIT_DEMO_MUST_NOT_LEAK",
        )
        .unwrap();
        for path in [
            "/config/agent.json",
            "/runs/private.txt",
            "/deliverables/not-demo.txt",
        ] {
            let (code, body) = http_once(&ctx, &missing_project, &get_req(path));
            assert_common_static_404(path, code, &body);
            assert!(!body.contains("MUST_NOT_LEAK"));
        }

        // 只有显式 fixtures/demo 候选仍可提供发布包演示数据。
        fs::write(
            ui.join("fixtures")
                .join("demo")
                .join("deliverables")
                .join("release-demo.json"),
            "RELEASE_DEMO_OK",
        )
        .unwrap();
        let (code, body) = http_once(
            &ctx,
            &missing_project,
            &get_req("/deliverables/release-demo.json"),
        );
        assert_eq!(code, 200, "missing project explicit demo fallback: {body}");
        assert!(body.contains("RELEASE_DEMO_OK"));

        fs::create_dir_all(ui.join("ui").join("app")).unwrap();
        fs::write(ui.join("ui").join("app").join("index.html"), "UI_INDEX_OK").unwrap();
        let (code, body) = http_once(
            &ctx,
            &missing_project,
            &get_req("/ui/app/index.html"),
        );
        assert_eq!(code, 200, "UI shell remains public: {body}");
        assert!(body.contains("UI_INDEX_OK"));

        let _ = fs::remove_dir_all(&project);
        let _ = fs::remove_dir_all(&ui);
    }

    #[test]
    fn wp0f_health_and_project_http_expose_root_and_storage_contract() {
        if !crate::db::available() {
            return;
        }
        let root = tmp_root("wp0f-health");
        let guard = crate::db::TestDbGuard::new("http-health");
        let created = root.join("created-before-root-change");
        let p = crate::store::create_project("失效目录", Some("missing-http"), Some(created.to_string_lossy().as_ref())).unwrap();
        let missing = root.join("never-created-active");
        let conn = crate::db::Conn::open().unwrap();
        conn.exec_params(
            "UPDATE projects SET root=? WHERE slug=?",
            &[Some(&missing.to_string_lossy()), Some(&p.slug)],
        )
        .unwrap();
        drop(conn);
        let ctx = test_ctx(&root);

        let (code, body) = http_once(&ctx, &root, &anon_get_req("/health"));
        assert_eq!(code, 200, "{body}");
        let health = json::parse(&body).unwrap();
        assert_eq!(health.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert!(health.get("db_path").and_then(|x| x.as_str()).is_some());
        assert_eq!(
            health.get("db_path").and_then(|x| x.as_str()),
            crate::db::default_path().to_str()
        );
        assert!(health.get("db_available").and_then(|x| x.as_bool()).unwrap_or(false));
        assert!(health.get("schema_version").and_then(|x| x.as_f64()).is_some());
        assert_eq!(health.get("project").and_then(|x| x.as_str()), Some(p.slug.as_str()));
        assert_eq!(health.get("root_missing").and_then(|x| x.as_bool()), Some(true));
        assert!(health.get("active_project").is_some());

        let (code, body) = http_once(&ctx, &root, &get_req("/project"));
        assert_eq!(code, 200, "{body}");
        let wrap = json::parse(&body).unwrap();
        let current = wrap.get("data").unwrap();
        assert_eq!(current.get("root_missing").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(current.get("projects").and_then(|x| x.as_arr()).map(|x| x.len()), Some(1));
        drop(guard);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wp0f_health_reports_unavailable_db_with_sanitized_error() {
        if !crate::db::available() {
            return;
        }
        let root = tmp_root("wp0f-health-db-down");
        let guard = crate::db::TestDbGuard::new("http-health-down");
        let bad = guard.dir().join("db-path-is-directory");
        fs::create_dir_all(&bad).unwrap();
        crate::db::set_test_db(Some(bad.clone()));
        let ctx = test_ctx(&root);

        let (code, body) = http_once(&ctx, &root, &anon_get_req("/health"));
        assert_eq!(code, 200, "{body}");
        let health = json::parse(&body).unwrap();
        assert_eq!(health.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(health.get("db").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(health.get("db_available").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(health.get("degraded").and_then(|x| x.as_bool()), Some(true));
        assert!(health.get("storage_error").and_then(|x| x.as_str()).is_some());
        assert!(health.get("schema_version").is_some(), "读取失败应显式返回 null");
        assert!(health.get("schema_version").unwrap().is_null());
        assert!(health.get("schema_version_error").and_then(|x| x.as_str()).is_some());
        assert_eq!(
            health.get("db_path").and_then(|x| x.as_str()),
            bad.to_str()
        );
        assert!(!body.contains("SQL:"));
        assert!(!body.contains("api_key"));
        drop(guard);
        let _ = fs::remove_dir_all(&root);
    }
}
