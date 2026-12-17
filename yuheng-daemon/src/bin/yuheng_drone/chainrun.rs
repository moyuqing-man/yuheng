//! 真跑链路：插件进程起一条独立 worker 进程跑 chain/run_chain.py，
//! worker 把 stdout 逐行落到 ui_progress.log，前端轮询 chain.state 看真实进度。
//!
//! 为什么要 worker：内核每次工具调用都是一个新进程，后台线程活不过这轮调用。
//! 把「跑链路」放进独立 worker，才能做到：启动即返回、关掉内核也能继续跑、
//! 跨进程取消（taskkill /T）、按 offset 增量读日志（chain.stream）。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::tools::ToolError;

/// 给 SSE 用：拿到这次运行的进度日志绝对路径。
#[allow(dead_code)]
pub fn progress_log_path(root: &Path, mode: &str, run: &str) -> PathBuf {
    state_dir(root, mode, run).join("ui_progress.log")
}

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError { code, message: msg.into(), details: None }
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn arg_or<'a>(args: &'a HashMap<String, String>, key: &str, default: &'a str) -> &'a str {
    args.get(key).map(|s| s.as_str()).unwrap_or(default)
}

fn arg_bool(args: &HashMap<String, String>, key: &str, default: bool) -> bool {
    match args.get(key) {
        Some(v) => !(v == "false" || v == "0" || v == "no"),
        None => default,
    }
}

fn js(s: &str) -> Json {
    Json::Str(s.to_string())
}

/// 只允许项目根内的相对路径，挡掉 ../ 与盘符。
fn safe_rel(rel: &str) -> Result<&str, ToolError> {
    if rel.is_empty() || rel.contains("..") || rel.contains(':') || rel.starts_with('/') || rel.starts_with('\\') {
        return Err(terr("path", format!("不接受的路径: {}", rel)));
    }
    Ok(rel)
}

fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains("..")
}

fn sorted_subdirs(root: &Path, rel: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(root.join(rel)) {
        for ent in rd.flatten() {
            if ent.path().is_dir() {
                let name = ent.file_name().to_string_lossy().to_string();
                if is_safe_name(&name) {
                    out.push(name);
                }
            }
        }
    }
    out.sort();
    out
}

fn asset_candidates(root: &Path) -> Vec<String> {
    sorted_subdirs(root, "deliverables")
        .into_iter()
        .filter(|n| root.join("deliverables").join(n).join("asset.json").is_file())
        .collect()
}

fn project_candidates(root: &Path) -> Vec<String> {
    sorted_subdirs(root, "deliverables")
        .into_iter()
        .filter(|n| {
            let p = root.join("deliverables").join(n);
            p.join("chain_report.json").is_file() || p.join("gates").is_dir()
        })
        .collect()
}

/// 未显式指定 deliverable 时：取当前唯一交付包；多个时要求显式选择，不再写死无人机样件。
fn resolve_deliverable(root: &Path, args: &HashMap<String, String>) -> Result<String, ToolError> {
    let d = arg_or(args, "deliverable", "").trim();
    if !d.is_empty() {
        safe_rel(d)?;
        return Ok(d.to_string());
    }
    let assets = asset_candidates(root);
    if assets.len() == 1 {
        return Ok(format!("deliverables/{}", assets[0]));
    }
    let projects = project_candidates(root);
    if projects.len() == 1 {
        return Ok(format!("deliverables/{}", projects[0]));
    }
    if assets.len() > 1 || projects.len() > 1 {
        return Err(terr(
            "arg",
            "当前工作区存在多个交付包，请显式指定 deliverable（例如 deliverables/<name>）",
        ));
    }
    Ok(String::new())
}

fn default_run(root: &Path) -> Option<String> {
    let assets = asset_candidates(root);
    if assets.len() == 1 {
        return Some(format!("runs/{}", assets[0]));
    }
    let projects = project_candidates(root);
    if projects.len() == 1 {
        return Some(format!("runs/{}", projects[0]));
    }
    None
}

fn resolve_run(root: &Path, args: &HashMap<String, String>) -> Result<String, ToolError> {
    let raw = arg_or(args, "run", "").trim();
    if !raw.is_empty() {
        safe_rel(raw)?;
        return Ok(raw.to_string());
    }
    default_run(root).ok_or_else(|| {
        terr(
            "no_project",
            "未指定 run，且当前工作区没有唯一可用交付包可推断 runs/<name>；请显式传 run 或先选择项目",
        )
    })
}

fn state_dir(root: &Path, mode: &str, run: &str) -> PathBuf {
    if mode == "all" {
        root.join("work").join("atlas4")
    } else {
        root.join(run).join("chain")
    }
}

fn write_state(
    path: &Path,
    mode: &str,
    run: &str,
    running: bool,
    code: i32,
    started: f64,
    note: &str,
    worker_pid: u32,
    python_pid: u32,
) {
    let mut o = Json::obj();
    o.set("schema", js("yuheng/chain-state@1"));
    o.set("mode", js(mode));
    o.set("run", js(run));
    o.set("running", Json::Bool(running));
    o.set("started_at", Json::Num(started));
    o.set("updated_at", Json::Num(now_secs()));
    if running {
        o.set("finished_at", Json::Null);
        o.set("exit_code", Json::Null);
    } else {
        o.set("finished_at", Json::Num(now_secs()));
        o.set("exit_code", Json::Num(code as f64));
    }
    if worker_pid > 0 {
        o.set("worker_pid", Json::Num(worker_pid as f64));
    }
    if python_pid > 0 {
        o.set("python_pid", Json::Num(python_pid as f64));
    }
    o.set("note", js(note));
    let _ = fs::write(path, o.to_pretty());
}

/// 进程是否还活着：Windows 用 tasklist 精确查，其它平台按状态文件为准。
fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {}", pid), "/NH", "/FO", "CSV"])
            .stdin(Stdio::null())
            .output();
        if let Ok(o) = out {
            let text = String::from_utf8_lossy(&o.stdout);
            return text.contains(&format!("\"{}\"", pid));
        }
        false
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// 读状态文件并判断「真的还在跑」（防止 worker 被硬杀后状态一直卡在 running）。
fn state_running(path: &Path) -> bool {
    let v = match read_json(path) {
        Ok(v) => v,
        Err(_) => return false,
    };
    if !v.get("running").and_then(|x| x.as_bool()).unwrap_or(false) {
        return false;
    }
    let pid = v
        .get("worker_pid")
        .or_else(|| v.get("python_pid"))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0) as u32;
    pid_alive(pid)
}

fn spawn_child(root: &Path, script: &Path, args: &[String]) -> Result<(String, Child), String> {
    let cands: [&[&str]; 3] = [&["python"], &["py", "-3"], &["python3"]];
    let mut last = String::new();
    for cand in cands {
        let mut cmd = Command::new(cand[0]);
        for extra in &cand[1..] {
            cmd.arg(*extra);
        }
        cmd.arg("-u")
            .arg(script)
            .args(args)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match cmd.spawn() {
            Ok(c) => return Ok((cand.join(" "), c)),
            Err(e) => last = format!("{}: {}", cand.join(" "), e),
        }
    }
    Err(format!("无法启动 Python（{}）", last))
}

pub fn chain_run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    chain_run_impl(root, args, false)
}

/// 插件 CLI 用：不另起 worker，当前进程同步跑完（前台调试/一次性审计）。
pub fn chain_run_cli(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    chain_run_impl(root, args, true)
}

/// 扫描已知状态文件，找出真的还在跑的一轮。
fn find_running(root: &Path) -> Option<(String, String, u32)> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = fs::read_dir(root.join("runs")) {
        for e in rd.flatten() {
            cands.push(e.path().join("chain").join("ui_state.json"));
        }
    }
    cands.push(root.join("work").join("atlas4").join("ui_state.json"));
    for p in cands {
        if !state_running(&p) {
            continue;
        }
        if let Ok(v) = read_json(&p) {
            let mode = v.get("mode").and_then(|x| x.as_str()).unwrap_or("audit").to_string();
            let run = v.get("run").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let pid = v
                .get("worker_pid")
                .or_else(|| v.get("python_pid"))
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0) as u32;
            return Some((mode, run, pid));
        }
    }
    None
}

fn chain_run_impl(
    root: &Path,
    args: &HashMap<String, String>,
    blocking: bool,
) -> Result<Json, ToolError> {
    let mode = arg_or(args, "mode", "audit").to_string();
    if mode != "audit" && mode != "all" {
        return Err(terr("path", "mode 只能是 audit 或 all"));
    }
    let run = resolve_run(root, args)?;
    let deliverable = if mode == "all" {
        String::new()
    } else {
        resolve_deliverable(root, args)?
    };
    let fast = arg_bool(args, "fast", true);

    if let Some((m, r, _)) = find_running(root) {
        return Err(terr(
            "busy",
            format!("已有一轮在跑（{} · {}），等它结束再发", m, r),
        ));
    }

    let script = root.join("chain").join("run_chain.py");
    if !script.is_file() {
        return Err(terr("not_found", "chain/run_chain.py 不存在"));
    }

    let dir = state_dir(root, &mode, &run);
    fs::create_dir_all(&dir).map_err(|e| terr("io", format!("建目录失败: {}", e)))?;
    let log_path = dir.join("ui_progress.log");
    let state_path = dir.join("ui_state.json");
    let _ = File::create(&log_path);
    let started = now_secs();

    let mut py_args: Vec<String> = Vec::new();
    if mode == "all" {
        py_args.push("--all".into());
        if fast {
            py_args.push("--fast".into());
        }
    } else {
        py_args.push("--run".into());
        py_args.push(run.clone());
        if fast {
            py_args.push("--fast".into());
        }
        if root.join(&deliverable).is_dir() {
            py_args.push("--deliverable".into());
            py_args.push(deliverable.clone());
        }
    }

    let worker_pid;
    if blocking {
        worker_pid = std::process::id();
        write_state(
            &state_path,
            &mode,
            &run,
            true,
            -1,
            started,
            "已启动（前台模式），等待第一条输出",
            worker_pid,
            0,
        );
        run_once(
            root,
            &script,
            &py_args,
            &state_path,
            &log_path,
            &mode,
            &run,
            started,
            worker_pid,
        );
    } else {
        let child = spawn_worker(root, &mode, &run, &deliverable, fast)?;
        worker_pid = child.id();
        write_state(
            &state_path,
            &mode,
            &run,
            true,
            -1,
            started,
            "已启动独立 worker，等待第一条输出",
            worker_pid,
            0,
        );
    }

    let mut out = Json::obj();
    out.set("started", Json::Bool(true));
    out.set("mode", js(&mode));
    out.set("run", js(&run));
    out.set("fast", Json::Bool(fast));
    out.set("deliverable", js(&deliverable));
    out.set("state_dir", js(&dir.display().to_string()));
    out.set("progress_log", js(&log_path.display().to_string()));
    out.set("worker_pid", Json::Num(worker_pid as f64));
    out.set(
        "note",
        js(if blocking {
            "前台模式已跑完；chain.state 里有最终结果"
        } else {
            "worker 已起；前端用 chain.stream / chain.state 拿真实进度"
        }),
    );
    Ok(out)
}

/// 起独立 worker：CREATE_NO_WINDOW | DETACHED_PROCESS，父进程退出也能继续跑。
///
/// 关键点：先把本进程的标准句柄标成「不可继承」。否则 worker（以及它拉起的
/// python）会继承调用方的 stdout 管道写端，调用方（内核/终端管道）就看不到 EOF，
/// 表现为「chain.run 要等整轮跑完才返回」。
fn spawn_worker(
    root: &Path,
    mode: &str,
    run: &str,
    deliverable: &str,
    fast: bool,
) -> Result<Child, ToolError> {
    #[cfg(windows)]
    win::make_stdio_non_inheritable();
    let exe = std::env::current_exe()
        .map_err(|e| terr("process", format!("拿不到插件自身路径: {}", e)))?;
    let mut cmd = Command::new(exe);
    cmd.arg("worker")
        .arg("--root")
        .arg(root)
        .arg("--mode")
        .arg(mode)
        .arg("--run")
        .arg(run)
        .arg("--deliverable")
        .arg(deliverable)
        .arg("--fast")
        .arg(if fast { "true" } else { "false" })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // 优先带 CREATE_BREAKAWAY_FROM_JOB：内核被放进 Job 对象时 worker 也能活下来
        const NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED: u32 = 0x0000_0008;
        const BREAKAWAY: u32 = 0x0100_0000;
        cmd.creation_flags(NO_WINDOW | DETACHED | BREAKAWAY);
        match cmd.spawn() {
            Ok(c) => Ok(c),
            Err(_) => {
                // 某些宿主不允许 breakaway，退回普通分离
                cmd.creation_flags(NO_WINDOW | DETACHED);
                cmd.spawn()
                    .map_err(|e| terr("process", format!("启动 worker 失败: {}", e)))
            }
        }
    }
    #[cfg(not(windows))]
    {
        cmd.spawn()
            .map_err(|e| terr("process", format!("启动 worker 失败: {}", e)))
    }
}

/// worker 子命令入口：同步跑完一轮，进度与最终状态都落盘。
pub fn worker(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mode = arg_or(args, "mode", "audit").to_string();
    if mode != "audit" && mode != "all" {
        return Err(terr("path", "mode 只能是 audit 或 all"));
    }
    let run = resolve_run(root, args)?;
    let deliverable = if mode == "all" {
        String::new()
    } else {
        resolve_deliverable(root, args)?
    };
    let fast = arg_bool(args, "fast", true);

    let script = root.join("chain").join("run_chain.py");
    if !script.is_file() {
        return Err(terr("not_found", "chain/run_chain.py 不存在"));
    }
    let dir = state_dir(root, &mode, &run);
    fs::create_dir_all(&dir).map_err(|e| terr("io", format!("建目录失败: {}", e)))?;
    let log_path = dir.join("ui_progress.log");
    let state_path = dir.join("ui_state.json");
    let started = now_secs();

    let mut py_args: Vec<String> = Vec::new();
    if mode == "all" {
        py_args.push("--all".into());
        if fast {
            py_args.push("--fast".into());
        }
    } else {
        py_args.push("--run".into());
        py_args.push(run.clone());
        if fast {
            py_args.push("--fast".into());
        }
        if root.join(&deliverable).is_dir() {
            py_args.push("--deliverable".into());
            py_args.push(deliverable.clone());
        }
    }

    let me = std::process::id();
    write_state(
        &state_path,
        &mode,
        &run,
        true,
        -1,
        started,
        "worker 已接手，等待第一条输出",
        me,
        0,
    );
    run_once(
        root,
        &script,
        &py_args,
        &state_path,
        &log_path,
        &mode,
        &run,
        started,
        me,
    );
    Ok(read_json(&state_path).unwrap_or_else(|_| Json::obj()))
}

fn run_once(
    root: &Path,
    script: &Path,
    py_args: &[String],
    state: &Path,
    log: &Path,
    mode: &str,
    run: &str,
    started: f64,
    worker_pid: u32,
) {
    let (interp, mut child) = match spawn_child(root, script, py_args) {
        Ok(v) => v,
        Err(e) => {
            if let Ok(mut f) = OpenOptions::new().append(true).create(true).open(log) {
                let _ = writeln!(f, "[daemon] {}", e);
            }
            write_state(state, mode, run, false, -1, started, &e, worker_pid, 0);
            return;
        }
    };
    if let Ok(mut f) = OpenOptions::new().append(true).create(true).open(log) {
        let _ = writeln!(f, "[daemon] interpreter = {}", interp);
        let _ = writeln!(f, "[daemon] mode = {} run = {}", mode, run);
        let _ = writeln!(f, "[daemon] worker_pid = {}", worker_pid);
        let _ = f.flush();
    }
    let python_pid = child.id();
    write_state(
        state,
        mode,
        run,
        true,
        -1,
        started,
        "python 已起，输出逐行落 ui_progress.log",
        worker_pid,
        python_pid,
    );
    let mut handles = Vec::new();
    if let Some(out) = child.stdout.take() {
        handles.push(pump(out, log.to_path_buf(), ""));
    }
    if let Some(err) = child.stderr.take() {
        handles.push(pump(err, log.to_path_buf(), "[err] "));
    }
    let status = child.wait();
    for h in handles {
        let _ = h.join();
    }
    // 取消时 chain.cancel 已经写过「已取消」，不要覆盖成退出码非 0
    if let Ok(v) = read_json(state) {
        let note = v.get("note").and_then(|x| x.as_str()).unwrap_or("");
        if note.starts_with("已取消") {
            return;
        }
    }
    let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
    write_state(
        state,
        mode,
        run,
        false,
        code,
        started,
        if code == 0 {
            "链路跑完，退出码 0"
        } else {
            "链路结束，退出码非 0，看日志尾"
        },
        worker_pid,
        python_pid,
    );
}

struct GateRow {
    id: String,
    name: String,
    status: String,
    severity: String,
    violations: f64,
}

fn parse_gate_line(line: &str) -> Option<GateRow> {
    let t = line.trim();
    if !t.starts_with('G') {
        return None;
    }
    let id_end = t[1..].find(|c: char| !c.is_ascii_digit()).map(|i| i + 1)?;
    let id = &t[..id_end];
    let rest = t[id_end..].trim();
    let (name, tail) = match rest.split_once(": ") {
        Some(v) => v,
        None => return None,
    };
    let status = tail.split_whitespace().next().unwrap_or("").to_string();
    let severity = tail
        .split_once('(')
        .and_then(|(_, r)| r.split_once(')'))
        .map(|(s, _)| s.to_string())
        .unwrap_or_default();
    let violations = tail
        .split_once("violations=")
        .map(|(_, v)| v.trim().parse::<f64>().unwrap_or(0.0))
        .unwrap_or(0.0);
    Some(GateRow {
        id: id.to_string(),
        name: name.trim().to_string(),
        status,
        severity,
        violations,
    })
}

/// 取消当前链路：跨进程找 worker pid，taskkill /T 杀 worker + python 进程树，
/// 并立刻把状态改成“已取消”（worker 若被一起带走，也不会再覆盖这个状态）。
pub fn chain_cancel(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut out = Json::obj();
    let found = match find_running(root) {
        Some(v) => v,
        None => {
            out.set("ok", Json::Bool(false));
            out.set("note", js("当前没有在跑的任务"));
            return Ok(out);
        }
    };
    let (mode, run, pid) = found;
    #[cfg(windows)]
    let status = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .output();
    #[cfg(not(windows))]
    let status = Command::new("kill").args(["-9", &pid.to_string()]).output();
    let killed = status.map(|o| o.status.success()).unwrap_or(false);

    let dir = state_dir(root, &mode, &run);
    let state = dir.join("ui_state.json");
    let started = read_json(&state)
        .ok()
        .and_then(|v| v.get("started_at").and_then(|x| x.as_f64()))
        .unwrap_or_else(now_secs);
    write_state(
        &state,
        &mode,
        &run,
        false,
        -1,
        started,
        "已取消：用户手动停止，进程树已杀",
        pid,
        0,
    );

    out.set("ok", Json::Bool(killed));
    out.set("pid", Json::Num(pid as f64));
    out.set("mode", js(&mode));
    out.set("run", js(&run));
    out.set(
        "note",
        js(if killed {
            "已终止 worker 与 python 进程树"
        } else {
            "taskkill 未成功，进程可能已自己退出"
        }),
    );
    Ok(out)
}

fn history_row(p: &Path) -> Option<(f64, Json)> {
    let text = fs::read_to_string(p).ok()?;
    let v = json::parse(text.trim_start_matches('\u{feff}')).ok()?;
    let num = |k: &str| v.get(k).and_then(|x| x.as_f64());
    let started = num("started_at").unwrap_or(0.0);
    let finished = num("finished_at").unwrap_or(0.0);
    let mut o = Json::obj();
    for k in ["mode", "run", "running", "exit_code", "note", "started_at", "finished_at"] {
        if let Some(x) = v.get(k) {
            o.set(k, x.clone());
        }
    }
    o.set(
        "duration_s",
        Json::Num(if finished > started { finished - started } else { 0.0 }),
    );
    o.set("state_path", js(&p.display().to_string()));
    if let Some(dir) = p.parent() {
        let rep = dir.join("chain_report.json");
        if let Ok(t) = fs::read_to_string(&rep) {
            if let Ok(rv) = json::parse(t.trim_start_matches('\u{feff}')) {
                let (pass, fail, skip) = {
                    let mut p = 0i32;
                    let mut f = 0i32;
                    let mut s = 0i32;
                    let mut tally = |g: &Json| {
                        let st = g.get("status").and_then(|x| x.as_str()).unwrap_or("");
                        if st == "pass" {
                            p += 1;
                        } else if st == "skipped" {
                            s += 1;
                        } else {
                            f += 1;
                        }
                    };
                    match rv.get("gates") {
                        Some(Json::Arr(list)) => {
                            for g in list {
                                tally(g);
                            }
                        }
                        Some(Json::Obj(map)) => {
                            for (_, g) in map {
                                tally(g);
                            }
                        }
                        _ => {}
                    }
                    (p, f, s)
                };
                let mut s = Json::obj();
                s.set("pass", Json::Num(pass as f64));
                s.set("fail", Json::Num(fail as f64));
                s.set("skipped", Json::Num(skip as f64));
                o.set("gates", s);
            }
        }
    }
    Some((started, o))
}

/// 运行历史：扫 runs/*/chain 和 work/atlas4 的 ui_state.json，按时间倒序。
pub fn task_history(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let limit: usize = args
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let mut rows: Vec<(f64, Json)> = Vec::new();
    if let Ok(rd) = fs::read_dir(root.join("runs")) {
        for e in rd.flatten() {
            let p = e.path().join("chain").join("ui_state.json");
            if let Some(r) = history_row(&p) {
                rows.push(r);
            }
        }
    }
    if let Some(r) = history_row(&root.join("work").join("atlas4").join("ui_state.json")) {
        rows.push(r);
    }
    rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let n = rows.len();
    let list: Vec<Json> = rows.into_iter().take(limit).map(|(_, v)| v).collect();
    let mut out = Json::obj();
    out.set("count", Json::Num(n as f64));
    out.set("items", Json::Arr(list));
    Ok(out)
}

pub fn chain_state(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mode = arg_or(args, "mode", "audit").to_string();
    let run = match arg_or(args, "run", "").trim() {
        "" => default_run(root).unwrap_or_else(|| "runs".to_string()),
        r => {
            safe_rel(r)?;
            r.to_string()
        }
    };
    let dir = state_dir(root, &mode, &run);

    let mut running = false;
    let mut started = 0.0;
    let mut finished = 0.0;
    let mut exit_code = -1.0;
    let mut note = String::new();
    let state_path = dir.join("ui_state.json");
    if state_path.is_file() {
        if let Ok(v) = read_json(&state_path) {
            // 状态文件说 running 还不够：worker 可能被硬杀，pid 不在就按已结束算
            running = v.get("running").and_then(|x| x.as_bool()).unwrap_or(false)
                && {
                    let pid = v
                        .get("worker_pid")
                        .or_else(|| v.get("python_pid"))
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0) as u32;
                    pid_alive(pid)
                };
            started = v.get("started_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
            finished = v.get("finished_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
            exit_code = v.get("exit_code").and_then(|x| x.as_f64()).unwrap_or(-1.0);
            note = v.get("note").and_then(|x| x.as_str()).unwrap_or("").to_string();
        }
    }

    let mut lines: Vec<Json> = Vec::new();
    let mut gates: Vec<GateRow> = Vec::new();
    let mut step_lines = 0usize;
    let log_path = dir.join("ui_progress.log");
    if let Ok(text) = fs::read_to_string(&log_path) {
        let all: Vec<&str> = text.lines().collect();
        let keep = all.len().saturating_sub(120);
        for line in &all[keep..] {
            lines.push(js(line));
        }
        for line in &all {
            if let Some(g) = parse_gate_line(line) {
                if !gates.iter().any(|x| x.id == g.id) {
                    gates.push(g);
                }
            }
            if line.contains("[onecmd]") && (line.contains('√') || line.contains('×')) {
                step_lines += 1;
            }
        }
    }

    let report_path = if mode == "all" {
        dir.join("onecmd_report.json")
    } else {
        dir.join("chain_report.json")
    };
    // all 模式下 onecmd 只汇总 G7–G13；G0–G6 在 audit 步骤写的 chain_report 里，合并成 14 门全景
    if mode == "all" && !running {
        let audit = root.join(&run).join("chain").join("chain_report.json");
        if let Ok(v) = read_json(&audit) {
            if let Some(map) = v.get("gates") {
                if let Json::Obj(items) = map {
                    for (k, g) in items {
                        if gates.iter().any(|x| &x.id == k) {
                            continue;
                        }
                        let n = g.get("violations").and_then(|x| x.as_arr()).map(|a| a.len() as f64).unwrap_or(0.0);
                        gates.push(GateRow {
                            id: k.clone(),
                            name: g.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                            status: g
                                .get("status")
                                .and_then(|x| x.as_str())
                                .unwrap_or(if g.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) {
                                    "pass"
                                } else {
                                    "fail"
                                })
                                .to_string(),
                            severity: g.get("severity").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                            violations: n,
                        });
                    }
                }
            }
        }
        gates.sort_by_key(|g| g.id.trim_start_matches('G').parse::<u32>().unwrap_or(99));
    }
    let mut report = Json::Null;
    let mut pass = false;
    if report_path.is_file() && !running {
        if let Ok(v) = read_json(&report_path) {
            pass = v.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
            let mut r = Json::obj();
            for k in ["schema", "generated_at", "pass", "fast", "plan", "interpreter"] {
                if let Some(x) = v.get(k) {
                    r.set(k, x.clone());
                }
            }
            if let Some(s) = v.get("summary") {
                r.set("summary", s.clone());
            }
            if let Some(g) = v.get("gates") {
                r.set("gates", g.clone());
            }
            if let Some(s) = v.get("steps").and_then(|x| x.as_arr()) {
                let mut rows = Vec::new();
                for step in s {
                    let mut o = Json::obj();
                    for k in ["id", "name", "status", "code", "seconds", "reason"] {
                        if let Some(x) = step.get(k) {
                            o.set(k, x.clone());
                        }
                    }
                    rows.push(o);
                }
                r.set("steps", Json::Arr(rows));
            }
            if let Some(s) = v.get("gate_index") {
                r.set("gate_index", s.clone());
            }
            report = r;
        }
    }

    let total_gates = 8.0;
    let pct = if mode == "all" {
        let steps_total = 12.0;
        if running {
            (step_lines as f64 / steps_total * 100.0).min(99.0)
        } else if report_path.is_file() {
            100.0
        } else {
            (step_lines as f64 / steps_total * 100.0).min(99.0)
        }
    } else if !gates.is_empty() {
        (gates.len() as f64 / total_gates * 100.0).min(100.0)
    } else if report_path.is_file() && !running {
        100.0
    } else {
        0.0
    };

    let mut rows = Vec::new();
    for g in &gates {
        let mut o = Json::obj();
        o.set("id", js(&g.id));
        o.set("name", js(&g.name));
        o.set("status", js(&g.status));
        o.set("severity", js(&g.severity));
        o.set("violations", Json::Num(g.violations));
        rows.push(o);
    }

    let mut out = Json::obj();
    out.set("schema", js("yuheng/chain-state@1"));
    out.set("mode", js(&mode));
    out.set("run", js(&run));
    out.set("state_dir", js(&dir.display().to_string()));
    out.set("running", Json::Bool(running));
    out.set("started_at", Json::Num(started));
    out.set("finished_at", Json::Num(finished));
    out.set("exit_code", Json::Num(exit_code));
    out.set("note", js(&note));
    out.set("pass", Json::Bool(pass));
    out.set("progress_pct", Json::Num((pct * 10.0).round() / 10.0));
    out.set("gates", Json::Arr(rows));
    out.set("lines", Json::Arr(lines));
    out.set("report", report);
    Ok(out)
}

/// 链路日志增量：内核 `/events?tool=chain.stream` 每 600ms 调一次。
/// 只回「完整行」，offset 停在上一个换行处，避免把半行推给前端。
pub fn chain_stream(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mode = arg_or(args, "mode", "audit").to_string();
    let run = match arg_or(args, "run", "").trim() {
        "" => default_run(root).unwrap_or_else(|| "runs".to_string()),
        r => {
            safe_rel(r)?;
            r.to_string()
        }
    };
    let offset: usize = arg_or(args, "offset", "0").trim().parse().unwrap_or(0);
    let dir = state_dir(root, &mode, &run);
    let log = dir.join("ui_progress.log");

    let text = fs::read_to_string(&log).unwrap_or_default();
    let mut new_offset = offset.min(text.len());
    let mut lines: Vec<Json> = Vec::new();
    if text.len() > new_offset {
        let chunk = &text[new_offset..];
        if let Some(pos) = chunk.rfind('\n') {
            for line in chunk[..pos].lines() {
                lines.push(js(line));
            }
            new_offset += pos + 1;
        }
    }
    let running = state_running(&dir.join("ui_state.json"));

    let mut out = Json::obj();
    out.set("offset", Json::Num(new_offset as f64));
    out.set("lines", Json::Arr(lines));
    out.set("running", Json::Bool(running));
    Ok(out)
}

fn read_json(path: &Path) -> Result<Json, ToolError> {
    let text = fs::read_to_string(path).map_err(|e| terr("io", e.to_string()))?;
    json::parse(text.trim_start_matches('\u{feff}')).map_err(|e| terr("json", e))
}

/// 逐行把子进程输出追加到进度文件；每行都 flush，前端轮询才看得到「正在跑」。
fn pump<R: Read + Send + 'static>(pipe: R, log: PathBuf, prefix: &'static str) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let rd = BufReader::new(pipe);
        for line in rd.lines().map_while(Result::ok) {
            if let Ok(mut f) = OpenOptions::new().append(true).create(true).open(&log) {
                let _ = writeln!(f, "{}{}", prefix, line);
                let _ = f.flush();
            }
        }
    })
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut c_void;
        fn SetHandleInformation(h: *mut c_void, mask: u32, flags: u32) -> i32;
    }

    const STD_INPUT: u32 = -10i32 as u32;
    const STD_OUTPUT: u32 = -11i32 as u32;
    const STD_ERROR: u32 = -12i32 as u32;
    const HANDLE_FLAG_INHERIT: u32 = 1;

    /// 清掉本进程标准句柄的「可继承」位，避免子进程持有调用方的管道写端。
    pub fn make_stdio_non_inheritable() {
        for id in [STD_INPUT, STD_OUTPUT, STD_ERROR] {
            let h = unsafe { GetStdHandle(id) };
            if h.is_null() {
                continue;
            }
            unsafe {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}