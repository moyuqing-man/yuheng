//! 内核工具实现：只剩通用能力（fs.*），其余全部转给插件进程。
//!
//! `call` 是唯一入口：先查注册表归属，属于插件就按进程协议转出去。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub use yuheng_daemon::error::ToolError;
use yuheng_daemon::fsutil::{backup_before_write, mtime_secs, safe_new_path, safe_path};
use yuheng_daemon::json::Json;
use yuheng_daemon::security::sha256_hex;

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
    // 落点建议（软纪律）：不拦新建，但落点不当时要求汇报里交代理由
    let scope_note = crate::fsops::scope_note(
        root,
        rel,
        existed,
        arg(args, "allow_scope").map(|v| v == "1" || v == "true").unwrap_or(false),
    );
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
    // 审批来源（服务端注入，客户端不可伪造）：ui:<approval_id> / rule:<rule_id> / cli
    let source = args
        .get("_approval_source")
        .map(|s| s.as_str())
        .unwrap_or("cli");
    let rule_id = args.get("_rule_id").cloned().unwrap_or_default();
    let approval = match source {
        "ui" => format!(
            "ui:{}",
            args.get("_approval_id").cloned().unwrap_or_default()
        ),
        "rule" => format!("rule:{}", rule_id),
        other => other.to_string(),
    };
    // 覆盖前统一备份（带 manifest：路径/时间/工具/审批来源/哈希），写坏了可一键恢复
    let backup = if existed {
        backup_before_write(root, &p, "fs.write", &approval, "overwrite")
    } else {
        None
    };
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| ToolError::new("io", format!("建目录失败: {}", e)))?;
    }
    fs::write(&p, content.as_bytes())
        .map_err(|e| ToolError::new("io", format!("写入失败 {}: {}", p.display(), e)))?;
    let new_sha = sha256_hex(content.as_bytes());
    let backup_id = backup.as_ref().map(|b| b.id.clone()).unwrap_or_default();
    let old_sha = backup.as_ref().map(|b| b.sha256.clone()).unwrap_or_default();
    let backup_rel = backup.as_ref().map(|b| b.backup.clone()).unwrap_or_default();
    let mut o = Json::obj();
    o.set("path", Json::Str(rel.to_string()));
    o.set("bytes", Json::Num(content.as_bytes().len() as f64));
    o.set("lines", Json::Num(content.lines().count() as f64));
    o.set("changed", Json::Bool(true));
    o.set("existed", Json::Bool(existed));
    o.set("sha256", Json::Str(new_sha.clone()));
    o.set("approval_source", Json::Str(approval.clone()));
    if !rule_id.is_empty() {
        o.set("rule_id", Json::Str(rule_id.clone()));
    }
    if let Some(b) = &backup {
        o.set("backup", Json::Str(root.join(&b.backup).display().to_string()));
        o.set("backup_rel", Json::Str(b.backup.clone()));
        o.set("backup_id", Json::Str(b.id.clone()));
    }
    let mut fields: Vec<(&str, Json)> = vec![
        ("tool", Json::Str("fs.write".into())),
        ("path", Json::Str(rel.to_string())),
        ("bytes", Json::Num(content.as_bytes().len() as f64)),
        ("existed", Json::Bool(existed)),
        ("backup", Json::Str(backup_rel)),
        ("backup_id", Json::Str(backup_id)),
        ("old_sha256", Json::Str(old_sha)),
        ("new_sha256", Json::Str(new_sha)),
        ("approval_source", Json::Str(approval)),
        ("ok", Json::Bool(true)),
    ];
    if !rule_id.is_empty() {
        fields.push(("rule_id", Json::Str(rule_id)));
    }
    if let Some(n) = &scope_note {
        fields.push(("scope_note", Json::Str(n.clone())));
        o.set("scope_note", Json::Str(n.clone()));
    }
    audit::log(root, "fs.write", &fields);
    Ok(o)
}

pub fn call(root: &Path, name: &str, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    // PC-27：solo（单模型个人模式）下团队协作类工具明确提示不可用
    if let Err(e) = crate::assistant::mode::guard_tool(root, name) {
        return Err(e);
    }
    // 插件工具：按注册表里的归属转给对应进程
    if let Some(idx) = registry::owner_of(name) {
        return registry::call_plugin(root, idx, name, args);
    }
    // 会话级自制工具（tool.create 造出来的 local.<name>）：主循环已先过审批链
    if name.starts_with("local.") || name.starts_with("local_") {
        return crate::localtools::run(root, name, args);
    }
    match name {
        "assistant.state" => crate::assistant::triggers::state_tool(root, args),
        "assistant.route" => crate::assistant::triggers::route(root),
        "assistant.suggest" => crate::assistant::suggest::suggest_tool(root, args),
        "assistant.remind" => crate::assistant::remind::reminder_tool(root, args),
        "assistant.goal" => crate::assistant::state::goal_tool(root, args),
        "assistant.mode" => crate::assistant::mode::mode_tool(root, args),
        "assistant.tick" => crate::assistant::triggers::tick(root),
        "channel.status" => crate::team::channel::status(root, args),
        "fs.list" => fs_list(root, args),
        "fs.read" => fs_read(root, args),
        "fs.stat" => fs_stat(root, args),
        "fs.write" => fs_write(root, args),
        "fs.edit" => crate::fsops::fs_edit(root, args),
        "fs.grep" => crate::fsops::fs_grep(root, args),
        "fs.glob" => crate::fsops::fs_glob(root, args),
        "fs.mv" => crate::fsops::fs_mv(root, args),
        "fs.rm" => crate::fsops::fs_rm(root, args),
        "fs.mkdir" => crate::fsops::fs_mkdir(root, args),
        "web.search" => crate::websearch::web_search(root, args),
        "web.fetch" => crate::websearch::web_fetch(root, args),
        "image.info" => crate::vision::image_info(root, args),
        "image.describe" => crate::vision::image_describe(root, args),
        "code.index" => crate::codeindex::code_index(root, args),
        "code.search" => crate::codeindex::code_search(root, args),
        "code.outline" => crate::codeindex::code_outline(root, args),
        "code.diagnostics" => crate::lsp::code_diagnostics(root, args),
        "test.run" => crate::testrun::test_run(root, args),
        "doc.read" => crate::doc::doc_read(root, args),
        "doc.render" => crate::doc::doc_render(root, args),
        "env.check" => crate::envsetup::env_check(root, args),
        "env.setup" => crate::envsetup::env_setup(root, args),
        "eval.run" => crate::evalbench::eval_run(root, args),
        "pcb.lib" => crate::pcbgen::pcb_lib(root, args),
        "pcb.sch" => crate::pcbgen::pcb_sch(root, args),
        "pcb.route" => crate::pcbgen::pcb_route(root, args),
        "pcb.dfm" => crate::pcbgen::pcb_dfm(root, args),
        "pcb.pack" => crate::pcbgen::pcb_pack(root, args),
        "shell.run" => crate::shellrun::shell_run(root, args),
        "shell.status" => crate::shellrun::shell_status(root, args),
        "todo.set" => crate::coretools::todo_set(root, args),
        "todo.get" => crate::coretools::todo_get(root, args),
        "memory.add" => crate::coretools::memory_add(root, args),
        "memory.read" => crate::coretools::memory_read(root, args),
        "tool.search" => crate::coretools::tool_search(root, args),
        "tool.load" => crate::coretools::tool_load(root, args),
        "tool.unload" => crate::coretools::tool_unload(root, args),
        "tool.call" => crate::coretools::tool_call(root, args),
        "tool.create" => crate::localtools::tool_create(root, args),
        "tool.list" => crate::localtools::tool_list(root, args),
        "tool.rate" => crate::localtools::tool_rate(root, args),
        "plugin.create" => crate::selfplugin::plugin_create(root, args),
        "plugin.self" => crate::selfplugin::plugin_self(root, args),
        "skill.create" => crate::skills::skill_create(root, args),
        "task.explore" => crate::orchestra::task_explore(root, args),
        "task.orchestrate" => crate::orchestra::task_orchestrate(root, args),
        "agent.config" => crate::agent::agent_config(root, args),
        "agent.context" => crate::agent::agent_context(root, args),
        "agent.context.compress" => crate::agent::agent_context_compress(root, args),
        "agent.models" => crate::agent::agent_models(root, args),
        "agent.local" => crate::agent::agent_local(root, args),
        "agent.local.start" => crate::agent::agent_local_start(root, args),
        "agent.local.stop" => crate::agent::agent_local_stop(root, args),
        "agent.local.status" => crate::agent::agent_local_status(root, args),
        "agent.local.log" => crate::agent::agent_local_log(root, args),
        "deps.catalog" => crate::depfetch::deps_catalog(root, args),
        "deps.fetch" => crate::depfetch::deps_fetch(root, args),
        "agent.chat" => crate::agent::agent_chat(root, args),
        "agent.run" => crate::agent::agent_run(root, args),
        "agent.cancel" => crate::agent::agent_cancel(root, args),
        "agent.usage" => crate::agent::agent_usage(root, args),
        "agent.memory" => crate::agent::agent_memory(root, args),
        "agent.answer" => crate::agent::agent_answer(root, args),
        "ask.user" => Err(ToolError::new(
            "usage",
            "ask.user 只能由 agent 工具循环调用（界面外请用 question.list / agent.answer）",
        )),
        "question.list" => crate::question::tool_list(root, args),
        "question.get" => crate::question::tool_get(root, args),
        "question.pending" => crate::question::tool_pending(root, args),
        "plugin.list" => crate::plugins::list(root, args),
        "plugin.install" => crate::plugins::install(root, args),
        "plugin.update" => crate::plugins::update(root, args),
        "plugin.uninstall" => crate::plugins::uninstall(root, args),
        "plugin.enable" => crate::plugins::set_enabled(root, args, true),
        "plugin.disable" => crate::plugins::set_enabled(root, args, false),
        "plugin.health" => crate::plugins::health(root, args),
        "plugin.logs" => crate::plugins::logs(root, args),
        "voice.upload" => crate::voice::tool_upload(root, args),
        "voice.transcribe" => crate::voice::transcribe(root, args),
        "voice.summarize" => crate::voice::summarize(root, args),
        "voice.list" => crate::voice::list(root, args),
        "voice.get" => crate::voice::get(root, args),
        "voice.choose" => crate::voice::choose(root, args),
        "voice.delete" => crate::voice::delete(root, args),
        "device.pair.start" => crate::mobile::tool_pair_start(root, args),
        "device.pair.claim" => crate::mobile::pair_claim(root, args),
        "device.list" => crate::mobile::tool_devices(root, args),
        "device.revoke" => crate::mobile::tool_revoke(root, args),
        "mobile.cards" => crate::mobile::tool_cards(root, args),
        "mobile.decide" => crate::mobile::tool_decide(root, args),
        "mobile.signed_link" => crate::mobile::tool_signed_link(root, args),
        "mobile.card_text" => crate::mobile::tool_card_text(root, args),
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
        "team.identity" => crate::team::roster::identity_get(root, args),
        "team.agent.hire" => crate::team::roster::agent_hire(root, args),
        "team.slot.assign" => crate::team::roster::slot_assign(root, args),
        "event.push" => crate::team::envelope::event_push(root, args),
        "event.list" => crate::team::envelope::event_list(root, args),
        "mailbox.list" => crate::team::mailbox::mail_list(root, args),
        "mailbox.claim" => crate::team::mailbox::claim(root, args),
        "mailbox.done" => crate::team::mailbox::done(root, args),
        "msg.send" => crate::team::msg::send(root, args),
        "msg.ask" => crate::team::msg::ask(root, args),
        "msg.list" => crate::team::msg::list(root, args),
        "msg.rooms" => crate::team::msg::rooms(root, args),
        "plan.cycle" => crate::team::planner::plan_cycle(root, args),
        "plan.result" => crate::team::planner::plan_result(root, args),
        "plan.state" => crate::team::planner::plan_state(root, args),
        "opinion.collect" => crate::team::opinion::collect(root, args),
        "opinion.submit" => crate::team::opinion::submit(root, args),
        "opinion.close" => crate::team::opinion::close(root, args),
        "meeting.open" => crate::team::opinion::meeting_open(root, args),
        "meeting.speak" => crate::team::opinion::meeting_speak(root, args),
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
        "skill.dryrun" => crate::skills::skill_dryrun(root, args),
        "skill.import" => crate::skills::skill_import(root, args),
        "skill.export" => crate::skills::skill_export(root, args),
        "skill.review" => crate::skills::skill_review(root, args),
        "skill.delete_draft" => crate::skills::skill_delete_draft(root, args),
        "skill.audit" => crate::skills::skill_audit(root, args),
        "skill.lock" => crate::skills::skill_lock(root, args),
        "skill.merge" => crate::skills::skill_merge(root, args),
        "asset.list" => yuheng_daemon::asset::list(root),
        "asset.get" => yuheng_daemon::asset::get(root, args),
        "lab.material" => yuheng_daemon::lab::material(root, args),
        "lab.mass" => yuheng_daemon::lab::mass(root, args),
        "lab.case.list" => yuheng_daemon::lab::case_list(root, args),
        "lab.case.save" => yuheng_daemon::lab::case_save(root, args),
        "lab.result" => yuheng_daemon::lab::result_get(root, args),
        "lab.run" => yuheng_daemon::lab::run(root, args),
        "lab.fea" => yuheng_daemon::fea::run(root, args),
        "lab.spec" => yuheng_daemon::lab::spec(root, args),
        "lab.iterate" => yuheng_daemon::lab::iterate(root, args),
        "lab.env" => yuheng_daemon::env::profile(root, args),
        "lab.mix" => yuheng_daemon::env::mix(root, args),
        "lab.evidence" => yuheng_daemon::env::evidence(root, args),
        "lab.experiment" => yuheng_daemon::env::experiment(root, args),
        "lab.motion" => yuheng_daemon::adv3::motion(root, args),
        "lab.transient" => yuheng_daemon::adv3::transient(root, args),
        "lab.aero" => yuheng_daemon::adv3::aero(root, args),
        "lab.rainflow" => yuheng_daemon::adv3::rainflow_tool(root, args),
        "lab.shell" => yuheng_daemon::shell::run(root, args),
        "lab.advanced" => yuheng_daemon::adv::run(root, args),
        "assembly.check" => yuheng_daemon::assembly::check_tool(root, args),
        "lab.assembly" => yuheng_daemon::assembly_solver::run(root, args),
        "lab.multibody" => yuheng_daemon::multibody::run(root, args),
        "lab.part_fea" => yuheng_daemon::fea::part_run(root, args),
        "assembly.view" => yuheng_daemon::annotate::view(root, args),
        "asset.annotate" => yuheng_daemon::annotate::run(root, args),
        "lab.estimate" => yuheng_daemon::env::estimate(root, args),
        "asset.pack" => yuheng_daemon::pack::run(root, args),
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
