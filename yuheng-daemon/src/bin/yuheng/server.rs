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
    server_root: PathBuf,
}

impl Ctx {
    fn new(server_root: PathBuf, port: u16) -> Ctx {
        Ctx {
            token: security::random_token_hex(),
            approvals: Arc::new(ApprovalStore::new(120.0)),
            port,
            server_root,
        }
    }
}

pub fn serve(root: PathBuf, port: u16) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("端口 {} 绑定失败: {}", port, e))?;
    let ctx = Ctx::new(root.clone(), port);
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
    {
        let mr = root.clone();
        let msr = root.clone();
        let mport: u16 = std::env::var("YUHENG_MOBILE_PORT")
            .ok()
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
                thread::spawn(move || {
                    let _ = handle(s, &c);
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

fn handle(stream: TcpStream, ctx: &Ctx) -> std::io::Result<()> {
    // 静态界面永远从启动目录取；工具调用则跟随「当前项目」根目录。
    let active_root = active_project_root(&ctx.server_root);
    handle_at(stream, ctx, &active_root)
}

/// 处理一个 HTTP 连接：`root` 是工具调用用的项目根（单测可直接指定，不碰全局当前项目）。
fn handle_at(mut stream: TcpStream, ctx: &Ctx, root: &PathBuf) -> std::io::Result<()> {
    let (method, target, body, headers) = match read_http(&mut stream)? {
        Some(x) => x,
        None => return Ok(()),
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
        // —— 外部回调：独立分支，只认签名 + 时间窗 + 幂等，不走会话令牌 / confirm 闸门（签名逻辑保留）
        if let Some(token) = path.strip_prefix("/channel/callback/") {
            return match crate::team::channel::callback(root, token, &headers, body.trim()) {
                Ok(v) => respond_json(&mut stream, 200, &v),
                Err(e) => respond_json(&mut stream, 400, &err_json(e.code, &e.message)),
            };
        }
        // —— 统一连接器 / 采购授权（S8）：独立路由，鉴权/验签/限流/幂等在模块内
        if let Some((code, v)) =
            crate::connector::routes::handle(root, "POST", path, query, &headers, body.trim())
        {
            return respond_json(&mut stream, code, &v);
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
        let params = parse_query(query);
        let tool = match path {
            "/agent/stream" => "agent.stream".to_string(),
            "/agent/run" => "agent.run".to_string(),
            "/agent/orchestrate" => "agent.orchestrate".to_string(),
            "/agent/cancel" => "agent.cancel".to_string(),
            "/agent/config" => "agent.config".to_string(),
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
            "/rag/build" => "rag.build".to_string(),
            "/sandbox/run" => "sandbox.run".to_string(),
            "/mcp/refresh" => "mcp.refresh".to_string(),
            "/fs/write" => "fs.write".to_string(),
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
            if k != "confirm" && k != "approval" && k != "approval_id" {
                a.insert(k.clone(), v.clone());
            }
        }
        if let Ok(v) = json::parse(body.trim()) {
            if let Some(kv) = v.as_obj() {
                for (k, val) in kv {
                    if k != "confirm" && k != "approval" && k != "approval_id" {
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
    if path == "/favicon.ico" {
        return respond(&mut stream, 204, "", "text/plain");
    }
    // —— 手机端 PWA 静态页（主端口也托管一份，方便本机预览；手机走独立局域网端口）
    if path == "/m" || path == "/m/" || path.starts_with("/m/") {
        let rel = if path == "/m" || path == "/m/" {
            "index.html"
        } else {
            path.trim_start_matches("/m/")
        };
        if !rel.contains("..") {
            let file = server_root.join("ui").join("app").join("m").join(rel);
            if file.is_file() {
                return serve_static(&mut stream, &file, None);
            }
        }
        return respond_json(&mut stream, 404, &err_json("not_found", "手机端页面不存在（ui/app/m/）"));
    }
    // —— 静态文件服务：root 下的非 API 路径直接返回文件
    let api_prefixes = [
        "/api", "/exec", "/agent", "/project", "/fs", "/model", "/models",
        "/health", "/bench", "/physics", "/rig", "/gates", "/setup", "/mcp",
        "/tools", "/events", "/lint", "/audit", "/spec", "/workspace",
        "/skills", "/skill", "/asset", "/team", "/connectors", "/pricing",
        "/notifications", "/approval", "/approvals", "/backup", "/doctor",
    ];
    let is_api = api_prefixes.iter().any(|p| path.starts_with(p));
    if !is_api && path.len() > 1 {
        let rel = path.trim_start_matches('/');
        // 防路径穿越：归一化后不能以 .. 开头
        if !rel.contains("..") {
            let mut file = server_root.join(rel);
            // PC-06：项目里没有 deliverables/ 或 output/ 时，回退到最小演示数据
            if !file.is_file() {
                let fb = server_root.join("fixtures").join("demo").join(rel);
                if fb.is_file() {
                    file = fb;
                }
            }
            if let Ok(meta) = fs::metadata(&file) {
                if meta.is_file() {
                    return serve_static(&mut stream, &file, Some(&ctx.token));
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

/// 托管 `ui/app/index.html`。找不到时回一份中文说明页，而不是 404。
fn serve_ui(
    stream: &mut TcpStream,
    root: &PathBuf,
    cookie_token: Option<&str>,
) -> std::io::Result<()> {
    let p = root.join("ui").join("app").join("index.html");
    match std::fs::read_to_string(&p) {
        Ok(html) => respond_with(stream, 200, &html, "text/html; charset=utf-8", cookie_token),
        Err(e) => {
            let msg = format!(
                "<!doctype html><meta charset=\"utf-8\">\
                 <body style=\"font:14px/1.9 system-ui;padding:48px;color:#d8d8d8;background:#15161a;max-width:760px\">\
                 <h2 style=\"color:#fff\">没找到界面文件</h2>\
                 <p>期望路径：<code>{}</code></p>\
                 <p>读取失败：{}</p>\
                 <p>把 <code>ui/app/index.html</code> 和 <code>yuheng.exe</code> 放在同一个项目目录里，\
                 或者启动时加 <code>--root 项目根</code>。</p></body>",
                p.display(),
                e
            );
            respond_with(stream, 200, &msg, "text/html; charset=utf-8", cookie_token)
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

/// 静态文件服务：读 root 下的文件，按扩展名猜 MIME。
fn serve_static(
    stream: &mut TcpStream,
    file: &Path,
    cookie_token: Option<&str>,
) -> std::io::Result<()> {
    let bytes = match fs::read(file) {
        Ok(b) => b,
        Err(e) => {
            return respond(stream, 500, &format!("{{\"error\":\"read_failed\",\"msg\":\"{}\"}}", e), "application/json");
        }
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
        413 => "Payload Too Large",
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
    let mut m = parse_query(query);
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
        "/agent/memory" => "agent.memory",
        "/agent/answer" => "agent.answer",
        "/plugin/install" => "plugin.install",
        "/plugin/update" => "plugin.update",
        "/plugin/uninstall" => "plugin.uninstall",
        "/plugin/enable" => "plugin.enable",
        "/plugin/disable" => "plugin.disable",
        "/agent/local/start" => "agent.local.start",
        "/rag/build" => "rag.build",
        "/sandbox/run" => "sandbox.run",
        "/mcp/refresh" => "mcp.refresh",
        "/fs/write" => "fs.write",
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
    if let Some(id) = approval_id {
        match ctx.approvals.redeem(id, tool, raw_args) {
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

fn handle_approval_issue(ctx: &Ctx, root: &Path, body: &str) -> Json {
    let v = json::parse(body.trim()).unwrap_or_else(|_| Json::obj());
    let mut tool = String::new();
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
    let ap = ctx.approvals.issue(&tool, &args, "");
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("tool", Json::Str(tool));
    o.set("approval_id", Json::Str(ap.id));
    o.set("digest", Json::Str(ap.digest));
    o.set("expires_at", Json::Num(ap.expires_at));
    o.set("ttl_s", Json::Num(120.0));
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
        }
    }

    fn http_raw(ctx: &Ctx, root: &PathBuf, req: &str) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let c = ctx.clone();
        let r = root.clone();
        let h = thread::spawn(move || {
            if let Ok((s, _)) = listener.accept() {
                let _ = handle_at(s, &c, &r);
            }
        });
        let mut cl = TcpStream::connect(addr).unwrap();
        cl.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        cl.write_all(req.as_bytes()).unwrap();
        cl.flush().unwrap();
        let mut buf = Vec::new();
        let _ = cl.read_to_end(&mut buf);
        h.join().unwrap();
        String::from_utf8_lossy(&buf).to_string()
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
            "OPTIONS /fs/write HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        assert!(raw_opt.contains("204"));
        assert!(!raw_opt.to_ascii_lowercase().contains("access-control-allow-origin"));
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
        let raw = http_raw(&ctx, &root, "GET /approvals HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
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
        let raw2 = http_raw(&ctx, &root, "GET /approvals HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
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
        let raw = http_raw(&ctx, &root, "GET /notifications HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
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
        let raw2 = http_raw(&ctx, &root, "GET /notifications?unread=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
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
            "GET /audit?action=fs.write&limit=10 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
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
                "GET /audit/detail?line={} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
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
            "GET /audit/export?format=csv&action=fs.write HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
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
        let raw = http_raw(&ctx, &root, "GET /doctor HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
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
        let raw2 = http_raw(&ctx, &root, "GET /doctor HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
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
        let req_get = "GET /agent/questions?session=main HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        let (code3, resp3) = http_once(&ctx, &root, req_get);
        assert_eq!(code3, 200);
        let g = crate::json::parse(&resp3).unwrap();
        assert_eq!(
            g.get("data").and_then(|d| d.get("count")).and_then(|x| x.as_f64()),
            Some(1.0)
        );
        let _ = fs::remove_dir_all(&root);
    }
}
