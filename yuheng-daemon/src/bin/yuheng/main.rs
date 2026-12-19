//! yuheng —— 通用本地 agent 内核。
//!
//! 内核只做四件事：agent 循环、工具注册表（内建 + 插件）、HTTP 服务、CLI。
//! 领域能力（门禁 / 试验台 / 仿真 / 链路 / 交付件）由 `yuheng-*.exe` 插件提供。
//!
//! 设计原则：
//! 1. 零第三方依赖，`cargo build --release` 直接出可执行文件；
//! 2. 只读优先，写/执行类工具必须显式 `--yes`；
//! 3. CLI、HTTP、模型 tool-call 全部走同一张动态注册表。

mod agent;
mod approvals;
mod assistant;
mod codeindex;
mod connector;
mod coretools;
mod db;
mod depfetch;
mod doc;
mod doctor;
mod envsetup;
mod evalbench;
mod fsops;
mod fwapproval;
mod local_model;
mod localtools;
mod lsp;
mod mcp;
mod mobile;
mod orchestra;
mod pcbgen;
mod plugin;
mod pluginmeta;
mod plugins;
mod question;
mod rag;
mod registry;
mod selfplugin;
mod server;
mod shellrun;
mod skills;
mod store;
mod team;
mod testrun;
mod tools;
mod vision;
mod voice;
mod websearch;
mod workspace;

pub use yuheng_daemon::{audit, error, fsutil, json, legacy, py, sandbox, spec};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static PANIC_PROJECT_ROOT: OnceLock<PathBuf> = OnceLock::new();

use json::Json;
use registry::Safety;

fn main() {
    install_panic_hook();
    let code = run();
    std::process::exit(code);
}

const PANIC_LOG_MAX_REPORTED_CHARS: usize = 160 * 1024;
const PANIC_LOG_OMITTED: &str = "[panic message omitted: potentially sensitive]";

/// panic 日志候选：显式配置目录优先；设置配置覆盖后不再尝试真实用户目录。
/// 每个候选都只创建自己的 logs/runs 目录，失败由下一个候选接管。
fn panic_log_candidates(
    config_override: Option<&Path>,
    project_root: &Path,
    temp_dir: &Path,
    local_appdata: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = config_override {
        out.push(dir.join("logs").join("panic.log"));
    } else {
        if let Some(base) = local_appdata {
            if !base.as_os_str().is_empty() {
                out.push(base.join("yuheng").join("logs").join("panic.log"));
            }
        }
    }
    out.push(project_root.join("runs").join("panic.log"));
    out.push(temp_dir.join("yuheng").join("panic.log"));
    out
}

/// 不复制 panic 动态消息正文：只识别有限的编译器静态类别并记录消息长度。
/// 这样独立 token、x-api-key、任意 JSON 字段和 query 都不可能通过字符白名单混入日志。
fn sanitize_panic_message(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    let category = if lower.contains("index out of bounds") {
        "index-out-of-bounds"
    } else if lower.contains("assertion") {
        "assertion"
    } else if lower.contains("unwrap") {
        "unwrap-on-none-or-err"
    } else if lower.contains("overflow") {
        "arithmetic-overflow"
    } else if lower.contains("already borrowed") || lower.contains("already mutably borrowed") {
        "refcell-borrow-conflict"
    } else {
        "unclassified"
    };
    format!(
        "category={category} chars={} text={PANIC_LOG_OMITTED}",
        message.chars().count().min(PANIC_LOG_MAX_REPORTED_CHARS)
    )
}

fn write_panic_record(
    candidates: &[PathBuf],
    time: &str,
    thread: &str,
    location: Option<&str>,
    message: &str,
) -> Option<PathBuf> {
    let record = format!(
        "[{}] thread={} location={} message={}\n",
        time,
        thread,
        location.unwrap_or("unknown"),
        sanitize_panic_message(message)
    );
    for path in candidates {
        let Some(parent) = path.parent() else { continue };
        if std::fs::create_dir_all(parent).is_err() {
            continue;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        if let Ok(mut file) = options.open(path) {
            use std::io::Write as _;
            // 显式 write_all + sync_all；忽略单个失败并尝试下一候选，hook 内不 panic。
            if file.write_all(record.as_bytes()).is_ok() && file.sync_all().is_ok() {
                return Some(path.clone());
            }
        }
    }
    None
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(move |info| {
        // 不调用默认 hook：其 stderr 输出可能再次触发格式化/写入问题。
        let config_override = legacy::config_dir_override();
        let root = PANIC_PROJECT_ROOT
            .get()
            .cloned()
            .or_else(|| {
                std::env::var_os("YUHENG_ROOT")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let temp_dir = std::env::temp_dir();
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let candidates = panic_log_candidates(
            config_override.as_deref(),
            &root,
            &temp_dir,
            local.as_deref(),
        );
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("unnamed");
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("Box<dyn Any>");
        let time = crate::team::iso_local(crate::team::now_ts());
        if let Some(path) = write_panic_record(
            &candidates,
            &time,
            thread_name,
            location.as_deref(),
            message,
        ) {
            // 即使 stderr 已关闭，也不能让打印路径在 panic hook 内再次 panic。
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "[yuheng] panic 已写入 {}", path.display());
        }
        // panic=abort 时 hook 返回后进程立即终止；sync_all 已确保记录落盘。
    }));
}

fn run() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let root_env = legacy::env_var("ROOT");
    let mut root = root_env
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut root_explicit = root_env.is_some();
    let mut as_json = false;
    let mut rest: Vec<String> = Vec::new();

    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--root" => {
                i += 1;
                if i < argv.len() {
                    root = PathBuf::from(&argv[i]);
                    root_explicit = true;
                } else {
                    eprintln!("--root 需要一个目录");
                    return 2;
                }
            }
            "--json" => as_json = true,
            "-h" | "--help" => {
                print_help();
                return 0;
            }
            "-V" | "--version" => {
                println!("yuheng-daemon {}", env!("CARGO_PKG_VERSION"));
                return 0;
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }

    if rest.is_empty() {
        print_help();
        return 0;
    }

    // 先归一化成绝对路径：Python 桥会切换 current_dir，相对根会让脚本路径算错。
    // canonicalize 在 Windows 会带 \\?\ 前缀，展示给前端前去掉。
    root = strip_verbatim(root.canonicalize().unwrap_or(root));
    let _ = PANIC_PROJECT_ROOT.set(root.clone());

    // 旧名数据首启迁移：旧 .yuheng/、旧库、旧用户目录复制到新位置（不删旧数据）。
    legacy::migrate(&root);

    // 多项目：首次启动把当前目录登记成项目；之后没显式 --root 就用当前项目根。
    if let Ok(p) = store::ensure_project(&root) {
        if !root_explicit {
            let active = PathBuf::from(&p.root);
            root = strip_verbatim(active.canonicalize().unwrap_or(active));
        }
    }

    // 插件只在这里加载一次；之后的 CLI / HTTP / agent 都读同一张表。
    registry::init(&root);

    let cmd = rest[0].as_str();
    let tail = &rest[1..];
    let (flags, pos) = parse_flags(tail);

    match cmd {
        "version" => {
            println!("yuheng-daemon {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "doctor" => {
            // PC-38 环境自检：检查项 + 原因 + 修复入口；退出码可脚本化（有 fail → 1，无则 0）
            let port: u16 = flags
                .get("port")
                .and_then(|s| s.parse().ok())
                .unwrap_or(7420);
            let redact = flags.contains_key("redact");
            let mut v = doctor::report(&root, port, redact);
            if flags.contains_key("fix") {
                let fx = doctor::fix(&root);
                let mut v2 = doctor::report(&root, port, redact);
                v2.set("fix", fx);
                v = v2;
            }
            if as_json {
                println!("{}", v.to_compact());
            } else {
                doctor::print_report(&v);
            }
            v.get("exit_code")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0) as i32
        }
        "plugins" => {
            let sub = pos.first().map(|s| s.as_str()).unwrap_or("");
            match sub {
                // M2：插件索引（内置按分类顺序，第三方排最后）
                "list" => {
                    let rows = pluginmeta::index(&root);
                    if as_json {
                        println!(
                            "{}",
                            Json::Arr(rows.iter().map(|v| v.to_json()).collect()).to_compact()
                        );
                    } else {
                        println!(
                            "{:<24} {:<22} {:<6} {:<6} {:<6} {:<5} {}",
                            "PLUGIN", "CATEGORY", "PRIO", "TOOLS", "OK", "AUTO", "NAME"
                        );
                        for v in &rows {
                            println!(
                                "{:<24} {:<22} {:<6} {:<6} {:<6} {:<5} {}",
                                v.id,
                                v.category,
                                v.priority,
                                v.tools.len(),
                                if v.ok { "yes" } else { "no" },
                                if v.auto { "yes" } else { "no" },
                                v.name
                            );
                            if !v.ok && !v.reason.is_empty() {
                                println!("{:<24} 不可用：{}", "", v.reason);
                            }
                        }
                        println!("\n共 {} 个插件（内置 {}）", rows.len(), rows.iter().filter(|v| v.builtin).count());
                    }
                    0
                }
                // M2：导出 manifest v2（带当前项目的可用性），可直接交给插件打包工具
                "manifest" => {
                    let only = flags.get("id").cloned().unwrap_or_default();
                    let mut arr: Vec<Json> = Vec::new();
                    for meta in pluginmeta::BUILTIN_PLUGINS {
                        if !only.is_empty() && meta.id != only {
                            continue;
                        }
                        let av = pluginmeta::availability(&root, meta);
                        let mut o = pluginmeta::manifest_json(meta);
                        o.set("available", Json::Bool(av.ok));
                        o.set("auto", Json::Bool(av.auto));
                        if !av.reason.is_empty() {
                            o.set("unavailable_reason", Json::Str(av.reason));
                        }
                        if let Some(r) = pluginmeta::damaged_reason(meta.id) {
                            o.set("damaged_reason", Json::Str(r));
                        }
                        arr.push(o);
                    }
                    if arr.is_empty() {
                        eprintln!("没有这个内置插件：{}（yuheng plugins list 查看）", only);
                        return 2;
                    }
                    let out = if arr.len() == 1 { arr.pop().unwrap() } else { Json::Arr(arr) };
                    println!("{}", if as_json { out.to_compact() } else { out.to_pretty() });
                    0
                }
                // M2：内置插件锁（id/version/sha256/排序位）；--write 重新生成
                "lock" => {
                    let path = match flags.get("path") {
                        Some(p) => std::path::PathBuf::from(p),
                        None => pluginmeta::lock_candidates()
                            .into_iter()
                            .next()
                            .unwrap_or_else(|| root.join("plugins.lock.json")),
                    };
                    if flags.contains_key("write") {
                        match pluginmeta::write_lock(&path) {
                            Ok(v) => {
                                println!("{}", if as_json { v.to_compact() } else { v.to_pretty() });
                                0
                            }
                            Err(e) => {
                                eprintln!("{}", e);
                                1
                            }
                        }
                    } else {
                        let mut v = pluginmeta::lock_json(&pluginmeta::build_lock());
                        let bad: Vec<Json> = pluginmeta::disk_lock_verify()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(id, reason)| {
                                let mut o = Json::obj();
                                o.set("id", Json::Str(id));
                                o.set("reason", Json::Str(reason));
                                o
                            })
                            .collect();
                        v.set("verify", Json::Arr(bad));
                        v.set("path", Json::Str(path.display().to_string()));
                        match pluginmeta::disk_lock_path() {
                            Some(p) => v.set("loaded_from", Json::Str(p.display().to_string())),
                            None => v.set("loaded_from", Json::Null),
                        };
                        println!("{}", if as_json { v.to_compact() } else { v.to_pretty() });
                        0
                    }
                }
                _ => {
                    if as_json {
                        println!("{}", registry::plugins_json().to_compact());
                    } else if registry::plugins().is_empty() {
                        println!("没有加载到插件（期望 exe 同目录或 plugins/ 下的 yuheng-*.exe）");
                    } else {
                        println!("{:<12} {:<10} {:<8} {}", "PLUGIN", "VERSION", "TOOLS", "EXE");
                        for p in registry::plugins() {
                            println!(
                                "{:<12} {:<10} {:<8} {}",
                                p.name,
                                p.version,
                                p.tool_count,
                                p.exe.display()
                            );
                        }
                    }
                    0
                }
            }
        }
        "tools" => {
            if as_json {
                println!("{}", registry::tools_json(&root).to_compact());
            } else {
                println!(
                    "{:<20} {:<8} {:<10} {:<10} {}",
                    "TOOL", "GROUP", "SAFETY", "PLUGIN", "SUMMARY"
                );
                for t in registry::all() {
                    let owner = match registry::owner_of(t.name) {
                        Some(i) => registry::plugin_at(i).map(|p| p.name.as_str()).unwrap_or("?"),
                        None => "core",
                    };
                    println!(
                        "{:<20} {:<8} {:<10} {:<10} {}",
                        t.name,
                        t.group,
                        t.safety.code(),
                        owner,
                        t.summary
                    );
                }
                println!(
                    "\n共 {} 个工具（内建 {} / 插件 {} 个）；写/执行类需 --yes",
                    registry::all().len(),
                    registry::BUILTIN.len(),
                    registry::plugins().len()
                );
            }
            0
        }
        "skills" => {
            let mut a = flags.clone();
            a.remove("yes");
            if let Some(d) = pos.first() {
                a.insert("domain".to_string(), d.clone());
            }
            match skills::skill_list(&root, &a) {
                Ok(v) => {
                    emit(&v, as_json);
                    0
                }
                Err(e) => {
                    eprintln!("{}", e.message);
                    1
                }
            }
        }
        "tool" => {
            let name = match pos.first() {
                Some(n) => n.as_str(),
                None => {
                    eprintln!("用法: yuheng tool <name> [--arg k=v] [--yes]");
                    return 2;
                }
            };
            // 自制工具 local.<name> 不在静态注册表里：按「执行类」处理，同样要 --yes
            let local_tool = crate::localtools::exists(&root, name);
            let spec = match registry::find(name) {
                Some(s) => Some(s),
                None if local_tool => None,
                None => {
                    eprintln!("未知工具: {}（yuheng tools 查看）", name);
                    return 2;
                }
            };
            let safety = spec.map(|s| s.safety).unwrap_or(Safety::Executes);
            if safety != Safety::ReadOnly && !flags.contains_key("yes") {
                eprintln!(
                    "「{}」属于 {} 工具，确认执行请加 --yes",
                    name,
                    safety.code()
                );
                return 2;
            }
            let mut a = flags.clone();
            a.remove("yes");
            match tools::call(&root, name, &a) {
                Ok(v) => {
                    emit(&v, as_json);
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "projects" => {
            match tools::call(&root, "project.list", &HashMap::new()) {
                Ok(v) => {
                    if as_json {
                        println!("{}", v.to_compact());
                    } else {
                        print_projects(&v);
                    }
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "project" => {
            let sub = pos.first().map(|s| s.as_str()).unwrap_or("ls");
            let tool = match sub {
                "ls" | "list" | "" => "project.list",
                "add" | "create" | "new" => "project.create",
                "use" | "switch" => "project.switch",
                "current" => "project.current",
                _ => {
                    eprintln!("用法: yuheng project ls | add --name X [--slug s] [--path D:\\dir] --yes | use <slug> --yes");
                    return 2;
                }
            };
            let spec = registry::find(tool).expect("项目工具已注册");
            if spec.safety != Safety::ReadOnly && !flags.contains_key("yes") {
                eprintln!("「{}」会改项目登记，确认执行请加 --yes", tool);
                return 2;
            }
            let mut a = flags.clone();
            a.remove("yes");
            // use <slug>：位置参数直接当 slug
            if tool == "project.switch" {
                if let Some(s) = pos.get(1) {
                    a.insert("slug".to_string(), s.clone());
                }
            }
            match tools::call(&root, tool, &a) {
                Ok(v) => {
                    if as_json {
                        println!("{}", v.to_compact());
                    } else if tool == "project.list" {
                        print_projects(&v);
                    } else {
                        emit(&v, false);
                    }
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "models" => match tools::call(&root, "model.routes", &HashMap::new()) {
            Ok(v) => {
                if as_json {
                    println!("{}", v.to_compact());
                } else {
                    print_routes(&v);
                }
                0
            }
            Err(e) => fail(&e),
        },
        "model" => {
            let sub = pos.first().map(|s| s.as_str()).unwrap_or("ls");
            let action = match sub {
                "ls" | "list" => {
                    return match tools::call(&root, "model.routes", &HashMap::new()) {
                        Ok(v) => {
                            if as_json {
                                println!("{}", v.to_compact());
                            } else {
                                print_routes(&v);
                            }
                            0
                        }
                        Err(e) => fail(&e),
                    }
                }
                "add" => "add",
                "rm" | "del" | "remove" => "delete",
                "up" => "move",
                "down" => "move",
                "test" => "test",
                "on" | "off" => "update",
                _ => {
                    eprintln!("用法: yuheng model ls | add --base_url U --model M [--api_key K] [--priority 10] --yes | rm --id N --yes | up|down --id N --yes | test [--id N] --yes");
                    return 2;
                }
            };
            let mut a = flags.clone();
            a.remove("yes");
            a.insert("action".to_string(), action.to_string());
            if let Some(s) = pos.get(1) {
                if !a.contains_key("id") && s.chars().all(|c| c.is_ascii_digit()) {
                    a.insert("id".to_string(), s.clone());
                }
            }
            if sub == "up" {
                a.insert("dir".to_string(), "up".to_string());
            } else if sub == "down" {
                a.insert("dir".to_string(), "down".to_string());
            } else if sub == "on" {
                a.insert("enabled".to_string(), "1".to_string());
            } else if sub == "off" {
                a.insert("enabled".to_string(), "0".to_string());
            }
            if let Some(u) = a.remove("url") {
                a.insert("base_url".to_string(), u);
            }
            match tools::call(&root, "model.route.set", &a) {
                Ok(v) => {
                    emit(&v, as_json);
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "setup" => {
            let sub = pos.first().map(|s| s.as_str()).unwrap_or("state");
            match sub {
                "state" | "status" => match tools::call(&root, "setup.state", &HashMap::new()) {
                    Ok(v) => {
                        if as_json {
                            println!("{}", v.to_compact());
                        } else {
                            print_setup(&v);
                        }
                        0
                    }
                    Err(e) => fail(&e),
                },
                "done" | "complete" => {
                    if !flags.contains_key("yes") {
                        eprintln!("setup done 会把向导标记为完成，确认请加 --yes");
                        return 2;
                    }
                    match tools::call(&root, "setup.complete", &HashMap::new()) {
                        Ok(v) => {
                            emit(&v, as_json);
                            0
                        }
                        Err(e) => fail(&e),
                    }
                }
                _ => {
                    eprintln!("用法: yuheng setup [state] | done --yes");
                    2
                }
            }
        }
        "agent" => {
            let sub = pos.first().map(|s| s.as_str()).unwrap_or("");
            let tool = match sub {
                "config" => "agent.config",
                "chat" => "agent.chat",
                "run" => "agent.run",
                "cancel" => "agent.cancel",
                "usage" => "agent.usage",
                "memory" => "agent.memory",
                "plan" => "agent.plan",
                "orchestrate" => "agent.orchestrate",
                _ => {
                    eprintln!("用法: yuheng agent config|chat|run|cancel|usage|memory|plan|orchestrate [--k v] [--yes]");
                    return 2;
                }
            };
            let spec = registry::find(tool).expect("agent 工具已注册");
            if spec.safety != Safety::ReadOnly && !flags.contains_key("yes") {
                eprintln!("「{}」属于 {} 工具，确认执行请加 --yes", tool, spec.safety.code());
                return 2;
            }
            let mut a = flags.clone();
            a.remove("yes");
            match tools::call(&root, tool, &a) {
                Ok(v) => {
                    emit(&v, as_json);
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "rag" => {
            let sub = pos.first().map(|s| s.as_str()).unwrap_or("");
            let tool = match sub {
                "build" => "rag.build",
                "search" => "rag.search",
                "stats" => "rag.stats",
                _ => {
                    eprintln!("用法: yuheng rag build|search|stats [--query 词] [--k 6] [--yes]");
                    return 2;
                }
            };
            let spec = registry::find(tool).expect("rag 工具已注册");
            if spec.safety != Safety::ReadOnly && !flags.contains_key("yes") {
                eprintln!("「{}」属于 {} 工具，确认执行请加 --yes", tool, spec.safety.code());
                return 2;
            }
            let mut a = flags.clone();
            a.remove("yes");
            if let Some(q) = a.remove("q") {
                a.insert("query".to_string(), q);
            }
            match tools::call(&root, tool, &a) {
                Ok(v) => {
                    emit(&v, as_json);
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "mcp" => {
            let sub = pos.first().map(|s| s.as_str()).unwrap_or("list");
            if sub == "serve" {
                return match mcp::serve_stdio(&root) {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("MCP server 退出：{}", e);
                        1
                    }
                };
            }
            let tool = match sub {
                "list" | "servers" => "mcp.servers",
                "tools" => "mcp.tools",
                "refresh" => "mcp.refresh",
                "call" => "mcp.call",
                _ => {
                    eprintln!("用法: yuheng mcp list|tools|refresh|call|serve [--server s --tool t --args '{{}}']");
                    return 2;
                }
            };
            let spec = registry::find(tool).expect("mcp 工具已注册");
            if spec.safety != Safety::ReadOnly && !flags.contains_key("yes") {
                eprintln!("「{}」属于 {} 工具，确认执行请加 --yes", tool, spec.safety.code());
                return 2;
            }
            let mut a = flags.clone();
            a.remove("yes");
            match tools::call(&root, tool, &a) {
                Ok(v) => {
                    emit(&v, as_json);
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "audit" => {
            let mut a = HashMap::new();
            if let Some(l) = flags.get("limit") {
                a.insert("limit".to_string(), l.clone());
            }
            if let Some(x) = flags.get("action") {
                a.insert("action".to_string(), x.clone());
            }
            match tools::call(&root, "audit.list", &a) {
                Ok(v) => {
                    if as_json {
                        println!("{}", v.to_compact());
                    } else {
                        print_audit(&v);
                    }
                    0
                }
                Err(e) => fail(&e),
            }
        }
        "serve" => {
            let port: u16 = flags
                .get("port")
                .and_then(|s| s.parse().ok())
                .unwrap_or(7420);
            // 测试/便携模式可只把静态 UI 根指向发布目录；项目与工具仍用 --root。
            let ui_root = flags
                .get("ui-root")
                .cloned()
                .or_else(|| legacy::env_var("UI_ROOT"))
                .map(PathBuf::from)
                .map(|p| strip_verbatim(p.canonicalize().unwrap_or(p)));
            match server::serve(root, port, ui_root) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("{}", e);
                    1
                }
            }
        }
        other => {
            eprintln!("未知命令: {}", other);
            print_help();
            2
        }
    }
}

fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() > 2 && rest.as_bytes().get(1) == Some(&b':') {
            return PathBuf::from(rest);
        }
    }
    p
}

fn parse_flags(items: &[String]) -> (HashMap<String, String>, Vec<String>) {
    let mut map = HashMap::new();
    let mut pos = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let a = &items[i];
        if let Some(stripped) = a.strip_prefix("--") {
            if let Some((k, v)) = stripped.split_once('=') {
                map.insert(k.to_string(), v.to_string());
            } else if i + 1 < items.len() && !items[i + 1].starts_with("--") {
                map.insert(stripped.to_string(), items[i + 1].clone());
                i += 1;
            } else {
                map.insert(stripped.to_string(), "true".to_string());
            }
        } else {
            pos.push(a.clone());
        }
        i += 1;
    }
    (map, pos)
}

fn emit(v: &Json, as_json: bool) {
    if as_json {
        println!("{}", v.to_compact());
    } else {
        println!("{}", v.to_pretty());
    }
}

fn fail(e: &tools::ToolError) -> i32 {
    eprintln!("[{}] {}", e.code, e.message);
    if let Some(details) = &e.details {
        if let Some(tail) = details.get("log_tail").and_then(|x| x.as_str()) {
            if !tail.trim().is_empty() {
                eprintln!("--- llama log tail ---\n{tail}");
            }
        }
    }
    1
}

fn print_projects(v: &Json) {
    let db = v.get("db").and_then(|x| x.as_bool()).unwrap_or(false);
    let active = v.get("active").and_then(|x| x.as_str()).unwrap_or("");
    println!(
        "项目 {} 个 · 当前 {} · 存储 {}",
        v.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0),
        if active.is_empty() { "-" } else { active },
        if db { "SQLite" } else { "文件兜底" }
    );
    if let Some(path) = v.get("db_path").and_then(|x| x.as_str()) {
        println!("库: {}", path);
    }
    println!("\n{:<4} {:<16} {:<22} {:<8} {}", "", "SLUG", "NAME", "交付", "ROOT");
    if let Some(rows) = v.get("projects").and_then(|x| x.as_arr()) {
        for p in rows {
            let is_active = p.get("active").and_then(|x| x.as_bool()).unwrap_or(false);
            println!(
                "{:<4} {:<16} {:<22} {:<8} {}",
                if is_active { "*" } else { "" },
                p.get("slug").and_then(|x| x.as_str()).unwrap_or("-"),
                p.get("name").and_then(|x| x.as_str()).unwrap_or("-"),
                format!(
                    "{}/{}",
                    p.get("deliverable_pass").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    p.get("deliverable_count").and_then(|x| x.as_f64()).unwrap_or(0.0)
                ),
                p.get("root").and_then(|x| x.as_str()).unwrap_or("")
            );
        }
    }
}

fn print_routes(v: &Json) {
    println!("模型路由（按优先级降级）：");
    println!(
        "\n{:<4} {:<10} {:<18} {:<24} {:<6} {:<6} {}",
        "ID", "LABEL", "MODEL", "BASE_URL", "PRIO", "STATE", "LAST"
    );
    if let Some(rows) = v.get("routes").and_then(|x| x.as_arr()) {
        for r in rows {
            let on = r.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false);
            println!(
                "{:<4} {:<10} {:<18} {:<24} {:<6} {:<6} {}",
                r.get("id").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64,
                r.get("label").and_then(|x| x.as_str()).unwrap_or("-"),
                r.get("model").and_then(|x| x.as_str()).unwrap_or("-"),
                r.get("base_url").and_then(|x| x.as_str()).unwrap_or("-"),
                r.get("priority").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64,
                if on { "on" } else { "off" },
                r.get("last_status").and_then(|x| x.as_str()).unwrap_or("idle")
            );
        }
        if rows.is_empty() {
            println!("（还没有路由：yuheng model add --base_url http://127.0.0.1:8090/v1 --model coder3b --yes）");
        }
    }
}

fn print_setup(v: &Json) {
    let steps = v.get("steps");
    println!(
        "首启向导: {}",
        if v.get("done").and_then(|x| x.as_bool()).unwrap_or(false) { "已完成" } else { "未完成" }
    );
    println!(
        "  项目 {} · 模型 {}",
        if steps.and_then(|s| s.get("project")).and_then(|x| x.as_bool()).unwrap_or(false) { "OK" } else { "缺" },
        if steps.and_then(|s| s.get("model")).and_then(|x| x.as_bool()).unwrap_or(false) { "OK" } else { "缺" }
    );
    if let Some(h) = v.get("hint").and_then(|x| x.as_str()) {
        println!("  {}", h);
    }
    if let Some(db) = v.get("db") {
        println!(
            "  存储: {} {}",
            db.get("path").and_then(|x| x.as_str()).unwrap_or("-"),
            if db.get("available").and_then(|x| x.as_bool()).unwrap_or(false) { "" } else { "（不可用，退回文件）" }
        );
    }
}

#[allow(dead_code)]
fn doctor(root: &Path) -> Json {
    let mut o = Json::obj();
    o.set("daemon", Json::Str(env!("CARGO_PKG_VERSION").into()));
    o.set("root", Json::Str(root.display().to_string()));
    o.set(
        "exe",
        Json::Str(
            std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        ),
    );
    o.set("tool_count", Json::Num(registry::all().len() as f64));
    o.set("builtin_count", Json::Num(registry::BUILTIN.len() as f64));
    o.set("plugins", registry::plugins_json());
    let mut py = Json::obj();
    match python_version() {
        Some((cmd, ver)) => {
            py.set("found", Json::Bool(true));
            py.set("cmd", Json::Str(cmd));
            py.set("version", Json::Str(ver));
        }
        None => {
            py.set("found", Json::Bool(false));
        }
    }
    o.set("python", py);
    o
}

#[allow(dead_code)]
fn python_version() -> Option<(String, String)> {
    for cmd in [("python", Vec::<&str>::new()), ("py", vec!["-3"])] {
        let mut c = std::process::Command::new(cmd.0);
        for a in &cmd.1 {
            c.arg(a);
        }
        if let Ok(out) = c.arg("--version").output() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let text = if text.is_empty() {
                String::from_utf8_lossy(&out.stderr).trim().to_string()
            } else {
                text
            };
            if out.status.success() || !text.is_empty() {
                let name = if cmd.1.is_empty() {
                    cmd.0.to_string()
                } else {
                    format!("{} {}", cmd.0, cmd.1.join(" "))
                };
                return Some((name, text));
            }
        }
    }
    None
}

#[allow(dead_code)]
fn print_doctor(v: &Json) {
    println!(
        "yuheng-daemon {}  项目根: {}",
        v.get("daemon").and_then(|x| x.as_str()).unwrap_or("-"),
        v.get("root").and_then(|x| x.as_str()).unwrap_or("-")
    );
    println!(
        "可执行: {}",
        v.get("exe").and_then(|x| x.as_str()).unwrap_or("-")
    );
    println!(
        "工具: {} 个（内建 {}）",
        v.get("tool_count").and_then(|x| x.as_f64()).unwrap_or(0.0),
        v.get("builtin_count").and_then(|x| x.as_f64()).unwrap_or(0.0)
    );
    if let Some(py) = v.get("python") {
        if py.get("found").and_then(|x| x.as_bool()).unwrap_or(false) {
            println!(
                "Python: OK  {}  ({})",
                py.get("version").and_then(|x| x.as_str()).unwrap_or("-"),
                py.get("cmd").and_then(|x| x.as_str()).unwrap_or("-")
            );
        } else {
            println!("Python: MISS 未找到 python / py -3（链路与建模类工具不可用）");
        }
    }
    println!("\n插件:");
    if let Some(rows) = v.get("plugins").and_then(|x| x.as_arr()) {
        if rows.is_empty() {
            println!("  （无）把 yuheng-*.exe 放到内核同目录或 plugins/ 下");
        }
        for p in rows {
            println!(
                "  {:<12} {:<10} 工具 {:<4} {}",
                p.get("name").and_then(|x| x.as_str()).unwrap_or("-"),
                p.get("version").and_then(|x| x.as_str()).unwrap_or("-"),
                p.get("tools").and_then(|x| x.as_f64()).unwrap_or(0.0),
                p.get("exe").and_then(|x| x.as_str()).unwrap_or("")
            );
        }
    }
}

fn print_audit(v: &Json) {
    println!(
        "审计日志: {} 条（共 {}，{}）",
        v.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0),
        v.get("total").and_then(|x| x.as_f64()).unwrap_or(0.0),
        v.get("path").and_then(|x| x.as_str()).unwrap_or("-")
    );
    println!("\n{:<20} {:<16} {}", "TIME", "ACTION", "DETAIL");
    if let Some(rows) = v.get("entries").and_then(|x| x.as_arr()) {
        for r in rows {
            let ts = r.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let action = r.get("action").and_then(|x| x.as_str()).unwrap_or("-");
            let detail = r
                .get("tool")
                .and_then(|x| x.as_str())
                .or_else(|| r.get("path").and_then(|x| x.as_str()))
                .or_else(|| r.get("session").and_then(|x| x.as_str()))
                .unwrap_or("");
            println!("{:<20.3} {:<16} {}", ts, action, detail);
        }
    }
}

fn print_help() {
    let root = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| ".".into());
    println!(
        r#"yuheng-daemon {} — 通用本地 agent 内核（零依赖）

用法:
  yuheng [--root DIR] [--json] <command> [args]

命令:
  doctor                          内核自检：工具数 / 插件 / Python
  plugins                         列出已加载插件
  tools                           列出工具注册表（内建 + 插件）
  tool <name> [--arg k=v] [--yes] 调用工具（写/执行需 --yes）
  projects                        列出已登记的项目（SQLite）与交付状态
  project ls                      同上
  project add --name X [--slug s] [--path D:\dir] --yes
                                  新建项目目录并设为当前
  project use <slug> --yes        切换当前项目
  models                          列出模型路由（按优先级降级顺序）
  model add --base_url U --model M [--api_key K] [--priority 10] --yes
  model rm|up|down --id N --yes   删除 / 调整降级顺序
  model test [--id N] --yes       逐条测试连通性并回耗时
  tool deps.catalog               依赖清单：本机 llama-server / GGUF 现状 + 可自动获取项（只读）
  tool deps.fetch --id <ID> --yes 按多源兜底下载依赖（GitHub → 镜像 → 代理），可走审批
  setup                           首启状态：项目 / 模型两步是否就绪
  setup done --yes                把向导标记为完成
  agent config --base_url U --api_key K --model M --yes
                                  写本机模型配置（config/agent.json）
  agent chat --message "..."      单轮问模型（连通性测试）
  agent run --message "..." --session main --yes
                                  工具循环：模型自己查文件、给结论
  agent cancel --yes              取消正在跑的 agent 轮次
  agent plan --message "..."      主管只拆任务（不执行，便宜）
  agent orchestrate --message "..." --session main --yes
                                  主从编排：主管派活 → 子 agent 只读查证 → 主管汇总
  agent memory --text "..." --yes 追加一条长期记忆
  rag build --yes                 重建本机文档检索索引（BM25）
  rag search --query "门禁" --k 6  检索文档片段（带路径与行号）
  rag stats                       索引状态（文件数 / 块数 / 是否过期）
  mcp list [--refresh]            列出 .trae/mcp.json 的 server 与工具数
  mcp tools                       列出发现到的 MCP 工具全名
  mcp refresh --yes               重新起 server 做 initialize + tools/list
  mcp call --server S --tool T --args '{{"k":1}}' --yes
                                  直接调一个 MCP 工具
  mcp serve                       把本机工具注册表暴露成 MCP server（stdio）
  audit [--limit 20] [--action fs.write]
                                  审计日志：写文件 / 执行 / 审批 / 取消 / 压缩
  serve [--port 7420] [--ui-root DIR]
                                  本地 HTTP/JSON 服务；--ui-root 仅分离静态 UI 根（亦可用 YUHENG_UI_ROOT）
  version

领域命令（gates / bench / chain）由插件提供：
  yuheng-drone gates
  yuheng-drone bench --case BC-01
  yuheng-drone chain run --mode all

插件约定:
  与 yuheng.exe 同目录（或 plugins/ 下）的 yuheng-*.exe 会自动加载；
  插件需实现 describe 与 call <tool> 两个子命令。

示例:
  yuheng doctor
  yuheng tools
  yuheng tool gate.get --gate G10
  yuheng serve --port 7420

项目根默认: {}（可用 --root 或 YUHENG_ROOT 覆盖）
"#,
        env!("CARGO_PKG_VERSION"),
        root
    );
}

#[cfg(test)]
mod wp0c_panic_tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "yuheng-wp0c-panic-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn wp0c_panic_candidates_honor_config_override_without_real_user_dir() {
        let base = temp("candidates");
        let cfg = base.join("isolated-config");
        let root = base.join("project");
        let temp_dir = base.join("temp");
        let local = base.join("real-local-appdata-must-not-be-used");
        let candidates = panic_log_candidates(Some(&cfg), &root, &temp_dir, Some(&local));
        assert_eq!(candidates[0], cfg.join("logs").join("panic.log"));
        assert!(candidates.contains(&root.join("runs").join("panic.log")));
        assert!(candidates.contains(&temp_dir.join("yuheng").join("panic.log")));
        assert!(!candidates.iter().any(|p| p.starts_with(&local)));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn wp0c_panic_record_keeps_safe_message_summary() {
        let base = temp("write");
        let path = base.join("logs").join("panic.log");
        let safe_message = "index out of bounds: len=4, index=9";
        let written = write_panic_record(
            &[path.clone()],
            "2026-12-16T00:00:00+08:00",
            "wp0c-thread",
            Some("server.rs:12:34"),
            safe_message,
        );
        assert_eq!(written.as_deref(), Some(path.as_path()));
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("2026-12-16T00:00:00+08:00"));
        assert!(text.contains("wp0c-thread"));
        assert!(text.contains("server.rs:12:34"));
        assert!(text.contains("category=index-out-of-bounds"));
        assert!(text.contains(&format!("chars={}", safe_message.chars().count())));
        assert!(!text.contains(safe_message));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn wp0c_panic_redacts_each_request_secret_independently() {
        let cases = [
            ("query", "GET /health?token=QUERY_SECRET HTTP/1.1"),
            ("cookie", "Cookie: yh_session=COOKIE_SECRET"),
            ("token", "token=TOKEN_SECRET"),
            ("bare-token", "sk-THIS_IS_A_BARE_SECRET_VALUE"),
            ("x-api-key", "x-api-key: API_KEY_SECRET"),
            ("json-body", r#"{"message":"JSON_BODY_SECRET"}"#),
            ("authorization", "Authorization: Bearer BEARER_SECRET"),
        ];
        for (name, message) in cases {
            let safe = sanitize_panic_message(message);
            assert!(
                safe.contains("[panic message omitted: potentially sensitive]"),
                "{name} must be wholly omitted, got {safe:?}"
            );
            assert!(safe.starts_with("category=unclassified chars="), "{name}: {safe}");
            for secret in [
                "QUERY_SECRET",
                "COOKIE_SECRET",
                "TOKEN_SECRET",
                "THIS_IS_A_BARE_SECRET_VALUE",
                "API_KEY_SECRET",
                "JSON_BODY_SECRET",
                "BEARER_SECRET",
            ] {
                assert!(!safe.contains(secret), "{name} leaked {secret}");
            }
        }
    }

    #[test]
    fn wp0c_panic_write_falls_back_to_next_candidate() {
        let base = temp("fallback");
        // 用普通文件占据父路径，令 `first/logs` 目录创建必然失败。
        let blocker = base.join("not-a-directory");
        std::fs::write(&blocker, b"x").unwrap();
        let first = blocker.join("logs").join("panic.log");
        let second = base.join("runs").join("panic.log");
        let written = write_panic_record(
            &[first.clone(), second.clone()],
            "t",
            "th",
            None,
            "safe panic",
        );
        assert_eq!(written.as_deref(), Some(second.as_path()));
        assert!(!first.exists());
        let text = std::fs::read_to_string(second).unwrap();
        assert!(text.contains("category=unclassified"));
        assert!(text.contains(PANIC_LOG_OMITTED));
        assert!(!text.contains("safe panic"));
        let _ = std::fs::remove_dir_all(base);
    }
}
