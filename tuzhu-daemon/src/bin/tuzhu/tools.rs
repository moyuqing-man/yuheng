//! 内核工具实现：只剩通用能力（fs.*），其余全部转给插件进程。
//!
//! `call` 是唯一入口：先查注册表归属，属于插件就按进程协议转出去。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub use tuzhu_daemon::error::ToolError;
use tuzhu_daemon::fsutil::{backup_file, mtime_secs, safe_new_path, safe_path};
use tuzhu_daemon::json::Json;

use crate::audit;
use crate::registry;

fn perr(message: impl Into<String>) -> ToolError {
    ToolError::new("path", message)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key).map(|s| s.as_str())
}

fn arg_or<'a>(args: &'a HashMap<String, String>, key: &str, default: &'a str) -> &'a str {
    args.get(key).map(|s| s.as_str()).unwrap_or(default)
}

/// 调用者身份：留空 = 你本人；agent 运行时可带 agent_id 过私聊目录守卫。
fn reader_of<'a>(args: &'a HashMap<String, String>) -> &'a str {
    args.get("reader")
        .or_else(|| args.get("agent"))
        .map(|s| s.as_str())
        .unwrap_or("")
}

fn fs_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg_or(args, "path", ".");
    let limit: usize = arg(args, "limit").and_then(|s| s.parse().ok()).unwrap_or(200);
    crate::team::msg::guard_fs(reader_of(args), rel)?;
    let dir = safe_path(root, rel)?;
    if !dir.is_dir() {
        return Err(perr(format!("不是目录: {}", dir.display())));
    }
    let mut rows: Vec<(bool, String, u64, f64)> = Vec::new();
    let rd = fs::read_dir(&dir).map_err(|e| ToolError::new("io", format!("列目录失败: {}", e)))?;
    for ent in rd.flatten() {
        let meta = match ent.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let name = ent.file_name().to_string_lossy().to_string();
        rows.push((
            meta.is_dir(),
            name,
            if meta.is_dir() { 0 } else { meta.len() },
            mtime_secs(&meta),
        ));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let total = rows.len();
    let mut entries = Vec::new();
    for (is_dir, name, size, mtime) in rows.into_iter().take(limit) {
        let mut o = Json::obj();
        o.set("name", Json::Str(name));
        o.set("dir", Json::Bool(is_dir));
        o.set("size", Json::Num(size as f64));
        o.set("mtime", Json::Num(mtime));
        entries.push(o);
    }
    let mut out = Json::obj();
    out.set("path", Json::Str(rel.to_string()));
    out.set("total", Json::Num(total as f64));
    out.set("entries", Json::Arr(entries));
    Ok(out)
}

fn fs_read(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| perr("缺少 path"))?;
    let max_bytes: usize = arg(args, "max_bytes")
        .and_then(|s| s.parse().ok())
        .unwrap_or(65536);
    crate::team::msg::guard_fs(reader_of(args), rel)?;
    let p = safe_path(root, rel)?;
    let meta = fs::metadata(&p).map_err(|e| ToolError::new("io", e.to_string()))?;
    if meta.is_dir() {
        return Err(perr("目标是目录，请用 fs.list"));
    }
    let bytes = fs::read(&p).map_err(|e| ToolError::new("io", format!("读取失败: {}", e)))?;
    let truncated = bytes.len() > max_bytes;
    let slice = if truncated { &bytes[..max_bytes] } else { &bytes[..] };
    let mut out = Json::obj();
    out.set("path", Json::Str(rel.to_string()));
    out.set("size", Json::Num(bytes.len() as f64));
    out.set("truncated", Json::Bool(truncated));
    out.set("content", Json::Str(String::from_utf8_lossy(slice).to_string()));
    Ok(out)
}

fn fs_stat(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| perr("缺少 path"))?;
    crate::team::msg::guard_fs(reader_of(args), rel)?;
    let p = safe_path(root, rel)?;
    let meta = fs::metadata(&p).map_err(|e| ToolError::new("io", e.to_string()))?;
    let mut out = Json::obj();
    out.set("path", Json::Str(rel.to_string()));
    out.set("dir", Json::Bool(meta.is_dir()));
    out.set("size", Json::Num(meta.len() as f64));
    out.set("mtime", Json::Num(mtime_secs(&meta)));
    Ok(out)
}

fn fs_write(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| perr("缺少 path"))?;
    let content = arg(args, "content").ok_or_else(|| perr("缺少 content"))?;
    crate::team::msg::guard_fs(reader_of(args), rel)?;
    let p = safe_new_path(root, rel)?;
    let existed = p.is_file();
    // 内容没变就不动文件：既不产生无意义的备份，也不刷新 mtime
    if existed {
        if let Ok(old) = fs::read(&p) {
            if old == content.as_bytes() {
                let mut o = Json::obj();
                o.set("path", Json::Str(rel.to_string()));
                o.set("bytes", Json::Num(content.as_bytes().len() as f64));
                o.set("lines", Json::Num(content.lines().count() as f64));
                o.set("changed", Json::Bool(false));
                o.set("note", Json::Str("内容与现有文件一致，未写入".into()));
                return Ok(o);
            }
        }
    }
    // 覆盖前先备份，写坏了可以从 runs/agent/backup 找回
    let backup = if existed { backup_file(root, &p, "write") } else { None };
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| ToolError::new("io", format!("建目录失败: {}", e)))?;
    }
    fs::write(&p, content.as_bytes())
        .map_err(|e| ToolError::new("io", format!("写入失败 {}: {}", p.display(), e)))?;
    let mut o = Json::obj();
    o.set("path", Json::Str(rel.to_string()));
    o.set("bytes", Json::Num(content.as_bytes().len() as f64));
    o.set("lines", Json::Num(content.lines().count() as f64));
    o.set("changed", Json::Bool(true));
    o.set("existed", Json::Bool(existed));
    if let Some(b) = &backup {
        o.set("backup", Json::Str(b.display().to_string()));
    }
    audit::log(
        root,
        "fs.write",
        &[
            ("tool", Json::Str("fs.write".into())),
            ("path", Json::Str(rel.to_string())),
            ("bytes", Json::Num(content.as_bytes().len() as f64)),
            ("existed", Json::Bool(existed)),
            (
                "backup",
                Json::Str(
                    backup
                        .as_ref()
                        .map(|b| b.display().to_string())
                        .unwrap_or_default(),
                ),
            ),
            ("ok", Json::Bool(true)),
        ],
    );
    Ok(o)
}

pub fn call(root: &Path, name: &str, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    // 插件工具：按注册表里的归属转给对应进程
    if let Some(idx) = registry::owner_of(name) {
        return registry::call_plugin(root, idx, name, args);
    }
    match name {
        "fs.list" => fs_list(root, args),
        "fs.read" => fs_read(root, args),
        "fs.stat" => fs_stat(root, args),
        "fs.write" => fs_write(root, args),
        "agent.config" => crate::agent::agent_config(root, args),
        "agent.models" => crate::agent::agent_models(root, args),
        "agent.local" => crate::agent::agent_local(root, args),
        "agent.local.start" => crate::agent::agent_local_start(root, args),
        "agent.chat" => crate::agent::agent_chat(root, args),
        "agent.run" => crate::agent::agent_run(root, args),
        "agent.cancel" => crate::agent::agent_cancel(root, args),
        "agent.usage" => crate::agent::agent_usage(root, args),
        "agent.memory" => crate::agent::agent_memory(root, args),
        "project.list" => crate::workspace::project_list(root, args),
        "project.current" => crate::workspace::project_current(root, args),
        "project.create" => crate::workspace::project_create(root, args),
        "project.switch" => crate::workspace::project_switch(root, args),
        "model.routes" => crate::workspace::model_routes(root, args),
        "model.route.set" => crate::workspace::model_routes_write(root, args),
        "setup.state" => crate::workspace::setup_state(root, args),
        "setup.complete" => crate::workspace::setup_complete(root, args),
        "session.list" => crate::workspace::session_list(root, args),
        "sandbox.write" => crate::sandbox::write(root, args),
        "sandbox.read" => crate::sandbox::read(root, args),
        "sandbox.list" => crate::sandbox::list(root, args),
        "sandbox.rm" => crate::sandbox::rm(root, args),
        "sandbox.run" => crate::sandbox::run(root, args),
        "sandbox.emulate" => crate::sandbox::emulate(root, args),
        "agent.plan" => crate::orchestra::agent_plan(root, args),
        "agent.orchestrate" => crate::orchestra::agent_orchestrate(root, args),
        "team.state" => crate::team::roster::team_state(root, args),
        "team.agent.hire" => crate::team::roster::agent_hire(root, args),
        "team.slot.assign" => crate::team::roster::slot_assign(root, args),
        "event.push" => crate::team::envelope::event_push(root, args),
        "event.list" => crate::team::envelope::event_list(root, args),
        "mailbox.list" => crate::team::mailbox::mail_list(root, args),
        "mailbox.claim" => crate::team::mailbox::claim(root, args),
        "mailbox.done" => crate::team::mailbox::done(root, args),
        "msg.send" => crate::team::msg::send(root, args),
        "msg.list" => crate::team::msg::list(root, args),
        "msg.rooms" => crate::team::msg::rooms(root, args),
        "plan.cycle" => crate::team::planner::plan_cycle(root, args),
        "plan.result" => crate::team::planner::plan_result(root, args),
        "plan.state" => crate::team::planner::plan_state(root, args),
        "opinion.collect" => crate::team::opinion::collect(root, args),
        "opinion.submit" => crate::team::opinion::submit(root, args),
        "opinion.close" => crate::team::opinion::close(root, args),
        "meeting.open" => crate::team::opinion::meeting_open(root, args),
        "meeting.close" => crate::team::opinion::meeting_close(root, args),
        "decision.create" => crate::team::decision::create(root, args),
        "decision.decide" => crate::team::decision::decide(root, args),
        "decision.pool" => crate::team::decision::pool(root, args),
        "schedule.list" => crate::team::schedule::list(root, args),
        "schedule.save" => crate::team::schedule::save(root, args),
        "schedule.run" => crate::team::schedule::run(root, args),
        "schedule.tick" => crate::team::schedule::tick(root, args),
        "thread.context" => crate::team::thread::context(root, args),
        "thread.list" => crate::team::thread::threads(root, args),
        "thread.replay" => crate::team::thread::replay(root, args),
        "channel.list" => crate::team::channel::list(root, args),
        "channel.save" => crate::team::channel::save(root, args),
        "channel.test" => crate::team::channel::test(root, args),
        "stats.team" => crate::team::stats::team(root, args),
        "audit.list" => {
            let limit = arg(args, "limit").and_then(|s| s.parse().ok()).unwrap_or(50);
            let action = arg(args, "action");
            Ok(audit::read(root, limit, action))
        }
        "rag.search" => crate::rag::rag_search(root, args),
        "rag.stats" => crate::rag::rag_stats(root, args),
        "rag.build" => crate::rag::rag_build(root, args),
        "skill.list" => crate::skills::skill_list(root, args),
        "skill.get" => crate::skills::skill_get(root, args),
        "skill.run" => crate::skills::skill_run(root, args),
        "asset.list" => tuzhu_daemon::asset::list(root),
        "asset.get" => tuzhu_daemon::asset::get(root, args),
        "lab.material" => tuzhu_daemon::lab::material(root, args),
        "lab.mass" => tuzhu_daemon::lab::mass(root, args),
        "lab.case.list" => tuzhu_daemon::lab::case_list(root, args),
        "lab.case.save" => tuzhu_daemon::lab::case_save(root, args),
        "lab.result" => tuzhu_daemon::lab::result_get(root, args),
        "lab.run" => tuzhu_daemon::lab::run(root, args),
        "lab.fea" => tuzhu_daemon::fea::run(root, args),
        "lab.spec" => tuzhu_daemon::lab::spec(root, args),
        "lab.iterate" => tuzhu_daemon::lab::iterate(root, args),
        "lab.env" => tuzhu_daemon::env::profile(root, args),
        "lab.mix" => tuzhu_daemon::env::mix(root, args),
        "lab.evidence" => tuzhu_daemon::env::evidence(root, args),
        "lab.experiment" => tuzhu_daemon::env::experiment(root, args),
        "lab.motion" => tuzhu_daemon::adv3::motion(root, args),
        "lab.transient" => tuzhu_daemon::adv3::transient(root, args),
        "lab.aero" => tuzhu_daemon::adv3::aero(root, args),
        "lab.rainflow" => tuzhu_daemon::adv3::rainflow_tool(root, args),
        "lab.shell" => tuzhu_daemon::shell::run(root, args),
        "lab.advanced" => tuzhu_daemon::adv::run(root, args),
        "asset.annotate" => tuzhu_daemon::annotate::run(root, args),
        "lab.estimate" => tuzhu_daemon::env::estimate(root, args),
        "asset.pack" => tuzhu_daemon::pack::run(root, args),
        "mcp.servers" => crate::mcp::mcp_servers(root, args),
        "mcp.tools" => crate::mcp::mcp_tools(root, args),
        "mcp.refresh" => crate::mcp::refresh(root),
        "mcp.call" => crate::mcp::mcp_call(root, args),
        _ => Err(ToolError::new(
            "unknown_tool",
            format!("未知工具 {}（用 tools 查看注册表）", name),
        )),
    }
}
