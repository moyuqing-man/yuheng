//! 自动环境配置：探测本机工具链 → 写入 `<项目>/.yuheng/env.json` → 供
//! `code.diagnostics` / `test.run` / `doc.*` 自动解析可执行文件。
//!
//! 工具：
//! - `env.check`（只读）：列出 python / pylsp / node / cargo / rustc / rust-analyzer / go 是否可用、
//!   代码诊断与测试的运行就绪度，以及可自动安装的动作清单；
//! - `env.setup`（执行类）：重新探测并写 `.yuheng/env.json`（后续调用优先用这份配置）；
//!   传 `install=1`（或逗号分隔的 action id）时在批准后自动安装缺失组件
//!   （rust-analyzer 走 rustup；pytest / python-lsp-server 装进项目 `.venv`，不改系统 Python）。
//!
//! 口径：探测全部在本机完成，不联网上报；未配置 `env.json` 时也按
//! `YUHENG_PYTHON` → 项目 `.venv` → PATH 顺序自动探测，所以「不跑 setup 也能用」。

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use yuheng_daemon::fsutil::safe_new_path;
use yuheng_daemon::json::{self, Json};

use crate::lsp::run_capture;
use crate::tools::ToolError;

pub const ENV_SCHEMA: &str = "yuheng/env@1";
pub const ENV_REL: &str = ".yuheng/env.json";

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn tail_chars(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    chars[chars.len() - n..].iter().collect()
}

/* ------------------------------ 可执行文件解析 ------------------------------ */

#[derive(Debug, Clone)]
pub struct Bin {
    pub program: String,
    pub args: Vec<String>,
    pub source: String,
}

fn which(name: &str) -> Option<String> {
    if name.contains('/') || name.contains('\\') {
        return if Path::new(name).is_file() {
            Some(name.to_string())
        } else {
            None
        };
    }
    let paths = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .ok()
            .map(|s| {
                s.split(';')
                    .map(|x| x.trim().trim_start_matches('.').to_ascii_lowercase())
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec!["exe".into(), "cmd".into(), "bat".into()])
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&paths) {
        for ext in &exts {
            let fname = if ext.is_empty() {
                name.to_string()
            } else {
                format!("{}.{}", name, ext)
            };
            let p = dir.join(&fname);
            if p.is_file() {
                return Some(p.to_string_lossy().to_string());
            }
        }
    }
    None
}

/// 读项目环境配置（`.yuheng/env.json`）；坏文件/版本不符当作没有配置。
pub fn load_config(root: &Path) -> Option<Json> {
    let text = fs::read_to_string(root.join(ENV_REL)).ok()?;
    let v = json::parse(text.trim_start_matches('\u{feff}')).ok()?;
    if v.get("schema").and_then(|x| x.as_str()) != Some(ENV_SCHEMA) {
        return None;
    }
    Some(v)
}

fn bin_from_config(root: &Path, name: &str) -> Option<Bin> {
    let cfg = load_config(root)?;
    let t = cfg.get("tools")?.get(name)?;
    let program = t
        .get("program")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if program.is_empty() {
        return None;
    }
    if (program.contains('/') || program.contains('\\')) && !Path::new(&program).is_file() {
        return None;
    }
    let args = t
        .get("args")
        .and_then(|x| x.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    Some(Bin {
        program,
        args,
        source: "config".into(),
    })
}

/// 解析某个逻辑工具名对应的真实可执行文件：
/// 1) `.yuheng/env.json` 显式覆盖；2) 逻辑默认（python 走 py::candidates：YUHENG_PYTHON → .venv → PATH；
///    pylsp 优先项目 .venv）；3) PATH 探测。
pub fn resolve(root: &Path, name: &str) -> Option<Bin> {
    if let Some(b) = bin_from_config(root, name) {
        return Some(b);
    }
    match name {
        "python" => {
            let configured = std::env::var_os("YUHENG_PYTHON");
            for cand in yuheng_daemon::py::candidates(root) {
                if cand.is_empty() {
                    continue;
                }
                let program = cand[0].to_string_lossy().to_string();
                let args: Vec<String> = cand[1..]
                    .iter()
                    .map(|x| x.to_string_lossy().to_string())
                    .collect();
                let direct = program.contains('/') || program.contains('\\');
                if direct {
                    if !Path::new(&program).is_file() {
                        continue;
                    }
                } else if which(&program).is_none() {
                    continue;
                }
                let from_env = configured
                    .as_ref()
                    .map(|v| v == &cand[0])
                    .unwrap_or(false);
                let source = if from_env {
                    "env"
                } else if program.replace('\\', "/").contains(".venv/") {
                    "venv"
                } else {
                    "path"
                };
                return Some(Bin {
                    program,
                    args,
                    source: source.into(),
                });
            }
            None
        }
        "pylsp" => {
            let venv = if cfg!(windows) {
                root.join(".venv").join("Scripts").join("pylsp.exe")
            } else {
                root.join(".venv").join("bin").join("pylsp")
            };
            if venv.is_file() {
                return Some(Bin {
                    program: venv.to_string_lossy().to_string(),
                    args: vec![],
                    source: "venv".into(),
                });
            }
            which("pylsp").map(|p| Bin {
                program: p,
                args: vec![],
                source: "path".into(),
            })
        }
        other => which(other).map(|p| Bin {
            program: p,
            args: vec![],
            source: "path".into(),
        }),
    }
}

/// 构造已按环境解析好的命令（找不到时回退原名，让 spawn 报错由上层给出 env.setup 提示）。
pub fn command(root: &Path, name: &str) -> Command {
    match resolve(root, name) {
        Some(b) => {
            let mut c = Command::new(&b.program);
            c.args(&b.args);
            c
        }
        None => Command::new(name),
    }
}

/// 给输出/日志用：解析到的程序路径（找不到用逻辑名）。
pub fn display_path(root: &Path, name: &str) -> String {
    resolve(root, name)
        .map(|b| b.program)
        .unwrap_or_else(|| name.to_string())
}

/* ------------------------------ 探测 ------------------------------ */

fn probe_run(program: &str, prefix: &[String], args: &[&str], timeout_ms: u64) -> (bool, String) {
    let mut cmd = Command::new(program);
    cmd.args(prefix);
    cmd.args(args);
    match run_capture(&mut cmd, Duration::from_millis(timeout_ms)) {
        Ok((code, out, err, timed)) => {
            if timed {
                return (false, "超时".into());
            }
            let text = format!("{}\n{}", out.trim(), err.trim());
            let line = text
                .lines()
                .map(|l| l.trim())
                .find(|l| !l.is_empty())
                .unwrap_or("")
                .to_string();
            (code == 0, line)
        }
        Err(e) => (false, e),
    }
}

fn probe_tool(root: &Path, name: &str) -> (Option<Bin>, bool, String) {
    match resolve(root, name) {
        Some(b) => {
            let (ok, ver) = probe_run(&b.program, &b.args, &["--version"], 6000);
            (Some(b), ok, ver)
        }
        None => (None, false, String::new()),
    }
}

fn probe_json(bin: &Option<Bin>, ok: bool, detail: &str, missing_note: &str) -> Json {
    let mut o = Json::obj();
    match bin {
        Some(b) => {
            o.set("found", Json::Bool(ok));
            o.set("path", Json::Str(b.program.clone()));
            o.set("source", Json::Str(b.source.clone()));
            if ok {
                o.set("version", Json::Str(detail.to_string()));
            } else {
                o.set(
                    "note",
                    Json::Str(if detail.is_empty() {
                        "探测失败（--version 无响应）".into()
                    } else {
                        detail.to_string()
                    }),
                );
            }
        }
        None => {
            o.set("found", Json::Bool(false));
            o.set("note", Json::Str(missing_note.to_string()));
        }
    }
    o
}

fn action_json(
    id: &str,
    title: &str,
    reason: &str,
    cmd: &str,
    auto_install: bool,
    needs_network: bool,
) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.into()));
    o.set("title", Json::Str(title.into()));
    o.set("reason", Json::Str(reason.into()));
    o.set("cmd", Json::Str(cmd.into()));
    o.set("auto", Json::Bool(auto_install));
    o.set("needs_network", Json::Bool(needs_network));
    o
}

/* ------------------------------ env.check ------------------------------ */

/// 探测代码相关环境：返回工具清单、就绪度与可执行的修复动作。
pub fn check(root: &Path) -> Json {
    let started = std::time::Instant::now();
    let mut tools = Json::obj();
    let mut actions: Vec<Json> = Vec::new();

    /* python + pytest */
    let py_bin = resolve(root, "python");
    let mut py_obj = Json::obj();
    let mut py_ok = false;
    let mut pytest_ok = false;
    match &py_bin {
        Some(b) => {
            let (ok, ver) = probe_run(&b.program, &b.args, &["--version"], 5000);
            py_ok = ok;
            if ok {
                py_obj.set("found", Json::Bool(true));
                py_obj.set("path", Json::Str(b.program.clone()));
                py_obj.set("source", Json::Str(b.source.clone()));
                py_obj.set("version", Json::Str(ver));
                let (pok, pver) = probe_run(&b.program, &b.args, &["-m", "pytest", "--version"], 8000);
                pytest_ok = pok;
                py_obj.set("pytest", Json::Bool(pok));
                if pok {
                    py_obj.set("pytest_version", Json::Str(pver));
                }
            } else {
                py_obj.set("found", Json::Bool(false));
                py_obj.set("note", Json::Str(format!("{} 不可用：{}", b.program, ver)));
            }
        }
        None => {
            py_obj.set("found", Json::Bool(false));
            py_obj.set(
                "note",
                Json::Str("未找到 Python（可安装 3.11+ 或设置 YUHENG_PYTHON；也可用 env.setup 写配置）".into()),
            );
        }
    }
    tools.set("python", py_obj);

    /* pylsp */
    let pylsp_bin = resolve(root, "pylsp");
    let mut pylsp_obj = Json::obj();
    let mut pylsp_ok = false;
    match &pylsp_bin {
        Some(b) => {
            let (ok, ver) = probe_run(&b.program, &b.args, &["--version"], 8000);
            pylsp_ok = ok;
            pylsp_obj.set("found", Json::Bool(ok));
            pylsp_obj.set("path", Json::Str(b.program.clone()));
            pylsp_obj.set("source", Json::Str(b.source.clone()));
            if ok {
                pylsp_obj.set("version", Json::Str(ver));
            } else {
                pylsp_obj.set("note", Json::Str(format!("不可用：{}", ver)));
            }
        }
        None => {
            pylsp_obj.set("found", Json::Bool(false));
            pylsp_obj.set(
                "note",
                Json::Str("未找到 pylsp；没有它时 Python 语义诊断会退回 python ast 语法快检".into()),
            );
        }
    }
    tools.set("pylsp", pylsp_obj);

    /* node / cargo / rustc / rust-analyzer / go / rustup */
    let (node_bin, node_ok, node_ver) = probe_tool(root, "node");
    tools.set(
        "node",
        probe_json(&node_bin, node_ok, &node_ver, "未找到 Node.js（JS 语法诊断与 node --test 需要）"),
    );
    let (cargo_bin, cargo_ok, cargo_ver) = probe_tool(root, "cargo");
    tools.set(
        "cargo",
        probe_json(&cargo_bin, cargo_ok, &cargo_ver, "未找到 cargo（Rust 编译检查与 cargo test 需要）"),
    );
    let (rustc_bin, rustc_ok, rustc_ver) = probe_tool(root, "rustc");
    tools.set(
        "rustc",
        probe_json(&rustc_bin, rustc_ok, &rustc_ver, "未找到 rustc（安装 Rust 工具链）"),
    );
    let (ra_bin, ra_ok, ra_detail) = probe_tool(root, "rust-analyzer");
    let mut ra_obj = probe_json(&ra_bin, ra_ok, &ra_detail, "未找到 rust-analyzer（Rust 语义诊断会退回 cargo check）");
    if ra_bin.is_some() && !ra_ok {
        ra_obj.set("broken", Json::Bool(true));
        ra_obj.set(
            "note",
            Json::Str(format!(
                "rust-analyzer 存在但不可用（常见于 rustup 占位 shim）：{}",
                if ra_detail.is_empty() { "--version 无响应" } else { ra_detail.as_str() }
            )),
        );
    }
    tools.set("rust_analyzer", ra_obj);
    let (go_bin, go_ok, go_ver) = probe_tool(root, "go");
    tools.set(
        "go",
        probe_json(&go_bin, go_ok, &go_ver, "未找到 Go（go test 需要）"),
    );
    let rustup_bin = resolve(root, "rustup");
    {
        let mut o = Json::obj();
        o.set("found", Json::Bool(rustup_bin.is_some()));
        if let Some(b) = &rustup_bin {
            o.set("path", Json::Str(b.program.clone()));
        }
        tools.set("rustup", o);
    }

    /* 可自动安装的动作 */
    let ra_usable = ra_ok && ra_bin.is_some();
    if !ra_usable && rustup_bin.is_some() {
        let reason = if ra_bin.is_some() {
            "检测到 rust-analyzer 占位 shim 但无法运行，语义诊断目前退回 cargo check"
        } else {
            "未找到 rust-analyzer，语义诊断目前退回 cargo check"
        };
        actions.push(action_json(
            "install_rust_analyzer",
            "安装 rust-analyzer（Rust 语义诊断 LSP）",
            reason,
            "rustup component add rust-analyzer",
            true,
            true,
        ));
    }
    if py_ok && (!pytest_ok || !pylsp_ok) {
        let mut pkgs: Vec<&str> = Vec::new();
        if !pytest_ok {
            pkgs.push("pytest");
        }
        if !pylsp_ok {
            pkgs.push("python-lsp-server");
        }
        let title = format!("在项目 .venv 安装 {}", pkgs.join(" + "));
        let reason = format!(
            "当前 Python 缺 {}；装进项目 .venv 不改系统 Python",
            pkgs.join(" / ")
        );
        let cmd = format!(
            "python -m venv .venv && .venv pip install --quiet {}",
            pkgs.join(" ")
        );
        actions.push(action_json(
            "install_python_dev_tools",
            &title,
            &reason,
            &cmd,
            true,
            true,
        ));
    }
    if !py_ok {
        actions.push(action_json(
            "install_python",
            "安装 Python 3.11+",
            "没有可用 Python：Python 诊断与部分链路不可用（文档渲染/阅读不依赖 Python）",
            "从 python.org 安装 64 位 Python 3.11+，或设置 YUHENG_PYTHON 指向解释器",
            false,
            true,
        ));
    }
    if !node_ok {
        actions.push(action_json(
            "install_node",
            "安装 Node.js 18+",
            "没有可用 Node：JS 语法诊断与 node --test 不可用",
            "安装 Node.js 18+ 后重新运行 env.setup",
            false,
            true,
        ));
    }

    /* 就绪度 */
    let mut readiness = Json::obj();
    let mut cd = Json::obj();
    cd.set("rust", Json::Bool(ra_ok || cargo_ok));
    cd.set("python", Json::Bool(py_ok));
    cd.set("javascript", Json::Bool(node_ok));
    let mut lsp = Json::obj();
    lsp.set("rust_analyzer", Json::Bool(ra_ok));
    lsp.set("pylsp", Json::Bool(pylsp_ok));
    cd.set("lsp", lsp);
    readiness.set("code_diagnostics", cd);
    let mut tr = Json::obj();
    tr.set("cargo", Json::Bool(cargo_ok));
    tr.set("python", Json::Bool(py_ok));
    tr.set("node", Json::Bool(node_ok));
    tr.set("go", Json::Bool(go_ok));
    readiness.set("test_run", tr);
    let mut dr = Json::obj();
    dr.set("md", Json::Bool(true));
    dr.set("html", Json::Bool(true));
    dr.set("txt", Json::Bool(true));
    dr.set("pdf", Json::Bool(true));
    readiness.set("doc_render", dr);

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("schema", Json::Str("yuheng/env-check@1".into()));
    out.set("root", Json::Str(root.display().to_string()));
    out.set(
        "platform",
        Json::Str(format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)),
    );
    out.set("config_exists", Json::Bool(root.join(ENV_REL).is_file()));
    out.set("config_path", Json::Str(ENV_REL.into()));
    out.set("tools", tools);
    out.set("readiness", readiness);
    out.set("actions", Json::Arr(actions));
    out.set("elapsed_ms", Json::Num(started.elapsed().as_millis() as f64));
    let _ = (rustc_bin.is_some(), node_bin.is_some(), cargo_bin.is_some(), go_bin.is_some());
    out
}

/* ------------------------------ env.setup ------------------------------ */

fn build_env_config(root: &Path, check_json: &Json) -> Json {
    let mut tools_out = Json::obj();
    for n in [
        "python",
        "pylsp",
        "node",
        "cargo",
        "rustc",
        "rust-analyzer",
        "go",
        "rustup",
    ] {
        let Some(b) = resolve(root, n) else { continue };
        let mut o = Json::obj();
        o.set("program", Json::Str(b.program.clone()));
        if !b.args.is_empty() {
            o.set(
                "args",
                Json::Arr(b.args.iter().map(|s| Json::Str(s.clone())).collect()),
            );
        }
        o.set("source", Json::Str(b.source.clone()));
        let key = n.replace('-', "_");
        if let Some(v) = check_json
            .get("tools")
            .and_then(|t| t.get(&key))
            .and_then(|t| t.get("version"))
            .and_then(|x| x.as_str())
        {
            o.set("version", Json::Str(v.to_string()));
        }
        tools_out.set(n, o);
    }
    let mut cfg = Json::obj();
    cfg.set("schema", Json::Str(ENV_SCHEMA.into()));
    cfg.set("updated_at", Json::Num(now_ts()));
    cfg.set("root", Json::Str(root.display().to_string()));
    cfg.set("tools", tools_out);
    if let Some(r) = check_json.get("readiness") {
        cfg.set("readiness", r.clone());
    }
    cfg.set(
        "note",
        Json::Str("由 env.setup 自动生成；可手动改 program/args，删除本文件会回到自动探测。".into()),
    );
    cfg
}

fn write_config(root: &Path, cfg: &Json) -> Result<bool, ToolError> {
    let p = safe_new_path(root, ENV_REL)?;
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| ToolError::new("io", format!("建配置目录失败：{}", e)))?;
    }
    fs::write(&p, cfg.to_pretty())
        .map_err(|e| ToolError::new("io", format!("写环境配置失败：{}", e)))?;
    Ok(true)
}

fn exec_step(cmd: &mut Command, display: &str, timeout_ms: u64) -> Json {
    match run_capture(cmd, Duration::from_millis(timeout_ms)) {
        Ok((code, out, err, timed)) => {
            let text = format!("{}\n{}", out.trim(), err.trim());
            let mut o = Json::obj();
            o.set("cmd", Json::Str(display.into()));
            o.set("exit_code", Json::Num(code as f64));
            o.set("timed_out", Json::Bool(timed));
            o.set("ok", Json::Bool(code == 0 && !timed));
            o.set("output_tail", Json::Str(tail_chars(&text, 600)));
            o
        }
        Err(e) => {
            let mut o = Json::obj();
            o.set("cmd", Json::Str(display.into()));
            o.set("exit_code", Json::Num(-1.0));
            o.set("timed_out", Json::Bool(false));
            o.set("ok", Json::Bool(false));
            o.set("output_tail", Json::Str(format!("启动失败：{}", e)));
            o
        }
    }
}

fn run_install_action(root: &Path, id: &str) -> Json {
    let started = std::time::Instant::now();
    let mut steps: Vec<Json> = Vec::new();
    let mut ok = true;
    match id {
        "install_rust_analyzer" => {
            let b = resolve(root, "rustup");
            let mut cmd = Command::new(
                b.as_ref()
                    .map(|x| x.program.as_str())
                    .unwrap_or("rustup"),
            );
            if let Some(b) = &b {
                cmd.args(&b.args);
            }
            cmd.args(["component", "add", "rust-analyzer"]);
            cmd.current_dir(root);
            let r = exec_step(&mut cmd, "rustup component add rust-analyzer", 180_000);
            ok = r.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
            steps.push(r);
        }
        "install_python_dev_tools" => {
            let py = resolve(root, "python");
            let (base_prog, base_args) = py
                .as_ref()
                .map(|b| (b.program.clone(), b.args.clone()))
                .unwrap_or_else(|| ("python".to_string(), Vec::new()));
            let venv_py = if cfg!(windows) {
                root.join(".venv").join("Scripts").join("python.exe")
            } else {
                root.join(".venv").join("bin").join("python")
            };
            if !venv_py.is_file() {
                let mut cmd = Command::new(&base_prog);
                cmd.args(&base_args);
                cmd.args(["-m", "venv", ".venv"]);
                cmd.current_dir(root);
                let r = exec_step(&mut cmd, "python -m venv .venv", 120_000);
                ok = r.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                steps.push(r);
            }
            if ok && venv_py.is_file() {
                // 以当前 Python（刚建好的 .venv 会被优先解析）判断缺什么，缺哪个装哪个
                let chk = check(root);
                let pytest_ok = chk
                    .get("tools")
                    .and_then(|t| t.get("python"))
                    .and_then(|p| p.get("pytest"))
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                let pylsp_ok = chk
                    .get("tools")
                    .and_then(|t| t.get("pylsp"))
                    .and_then(|p| p.get("found"))
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false);
                let mut pkgs: Vec<&str> = Vec::new();
                if !pytest_ok {
                    pkgs.push("pytest");
                }
                if !pylsp_ok {
                    pkgs.push("python-lsp-server");
                }
                if pkgs.is_empty() {
                    pkgs.push("pytest");
                }
                let mut cmd = Command::new(&venv_py);
                cmd.args(["-m", "pip", "install", "--disable-pip-version-check", "--quiet"])
                    .args(&pkgs);
                cmd.current_dir(root);
                let r = exec_step(
                    &mut cmd,
                    &format!(".venv python -m pip install {}", pkgs.join(" ")),
                    300_000,
                );
                ok = r.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                steps.push(r);
            } else if ok {
                ok = false;
                steps.push(exec_step(
                    &mut Command::new("python"),
                    "未找到 .venv 内的 python，无法继续安装",
                    1_000,
                ));
            }
        }
        other => {
            ok = false;
            let mut o = Json::obj();
            o.set("cmd", Json::Str(format!("未知或不可自动安装的 action：{}", other)));
            o.set("exit_code", Json::Num(-1.0));
            o.set("timed_out", Json::Bool(false));
            o.set("ok", Json::Bool(false));
            o.set("output_tail", Json::Str(String::new()));
            steps.push(o);
        }
    }
    let mut o = Json::obj();
    o.set("id", Json::Str(id.into()));
    o.set("ok", Json::Bool(ok));
    o.set("steps", Json::Arr(steps));
    o.set("elapsed_ms", Json::Num(started.elapsed().as_millis() as f64));
    o
}

pub fn setup(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let before = check(root);
    let install_arg = args
        .get("install")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let want: Vec<String> = if install_arg.is_empty()
        || install_arg == "0"
        || install_arg.eq_ignore_ascii_case("false")
    {
        Vec::new()
    } else if install_arg == "1"
        || install_arg.eq_ignore_ascii_case("all")
        || install_arg.eq_ignore_ascii_case("true")
    {
        before
            .get("actions")
            .and_then(|x| x.as_arr())
            .map(|arr| {
                arr.iter()
                    .filter(|a| a.get("auto").and_then(|x| x.as_bool()).unwrap_or(false))
                    .filter_map(|a| {
                        a.get("id")
                            .and_then(|x| x.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        install_arg
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let mut installed: Vec<Json> = Vec::new();
    for id in &want {
        installed.push(run_install_action(root, id));
    }
    let after = if installed.is_empty() {
        before
    } else {
        check(root)
    };
    let cfg = build_env_config(root, &after);
    let written = write_config(root, &cfg)?;
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("schema", Json::Str("yuheng/env-setup@1".into()));
    out.set("config_path", Json::Str(ENV_REL.into()));
    out.set("written", Json::Bool(written));
    out.set("installed", Json::Arr(installed));
    out.set("env", after);
    out.set(
        "note",
        Json::Str("环境已探测并写入项目配置；后续代码诊断/测试会自动使用解析到的可执行文件。".into()),
    );
    Ok(out)
}

/* ------------------------------ 工具入口 ------------------------------ */

pub fn env_check(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    Ok(check(root))
}

pub fn env_setup(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    setup(root, args)
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "yuheng-envsetup-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn check_reports_tools_readiness_and_actions_shape() {
        let root = tmp("check");
        let out = check(&root);
        assert_eq!(out.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("schema").and_then(|x| x.as_str()), Some("yuheng/env-check@1"));
        let tools = out.get("tools").unwrap();
        for k in ["python", "pylsp", "node", "cargo", "rust-analyzer"] {
            let key = k.replace('-', "_");
            assert!(tools.get(&key).is_some(), "缺工具项 {}", key);
        }
        let rd = out.get("readiness").unwrap();
        assert!(rd.get("code_diagnostics").is_some());
        assert!(rd.get("test_run").is_some());
        assert_eq!(
            rd.get("doc_render").and_then(|d| d.get("pdf")).and_then(|x| x.as_bool()),
            Some(true)
        );
        // 顶层是动作数组（可能为空，但字段必须存在）
        assert!(out.get("actions").map(|a| a.as_arr().is_some()).unwrap_or(false));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn setup_writes_config_and_config_override_takes_priority() {
        let root = tmp("setup");
        let out = setup(&root, &amap(&[("install", "0")])).unwrap();
        assert_eq!(out.get("written").and_then(|x| x.as_bool()), Some(true));
        let cfg_path = root.join(ENV_REL);
        assert!(cfg_path.is_file(), "应写入 .yuheng/env.json");
        let parsed = json::parse(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(parsed.get("schema").and_then(|x| x.as_str()), Some(ENV_SCHEMA));
        assert!(parsed.get("tools").is_some());

        // 显式覆盖：把 node 指到一个真实存在的可执行文件（用 python 占位即可）
        if let Some(py) = resolve(&root, "python") {
            let mut tools = Json::obj();
            let mut node = Json::obj();
            node.set("program", Json::Str(py.program.clone()));
            node.set("args", Json::Arr(vec![Json::Str("--version".into())]));
            tools.set("node", node);
            let mut cfg = Json::obj();
            cfg.set("schema", Json::Str(ENV_SCHEMA.into()));
            cfg.set("tools", tools);
            fs::write(&cfg_path, cfg.to_pretty()).unwrap();
            let got = resolve(&root, "node").expect("应读到配置覆盖");
            assert_eq!(got.source, "config");
            assert_eq!(got.program, py.program);
            assert_eq!(got.args, vec!["--version".to_string()]);
        }
        // 删除配置文件后回到自动探测（不再抛错）
        let _ = fs::remove_file(&cfg_path);
        assert!(resolve(&root, "node").map(|b| b.source != "config").unwrap_or(true));
        let _ = fs::remove_dir_all(&root);
    }
}
