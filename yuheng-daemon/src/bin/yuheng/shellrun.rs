//! shell.run / shell.status（M1）：通用命令执行手脚。
//!
//! 边界：
//! 1. cwd 只能在项目根内（默认项目根），越界即拒；
//! 2. 环境变量清空后只回填系统路径类变量，KEY / TOKEN / 代理一律不下传；
//! 3. 默认断网（死代理 + `YUHENG_SHELL_NET=deny`），这是策略级拦截，返回值里如实说明；
//! 4. 超时按进程树杀，输出按上限截断并标 `truncated`；
//! 5. `background=true` 立刻返回 `task_id`，用 shell.status 轮询 / 增量读 / 停止。
//!
//! 该工具是 executes 类：模型侧调用必须先走审批链（由 agent 循环统一处理）。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use yuheng_daemon::fsutil::safe_path;
use yuheng_daemon::json::Json;

use crate::audit;
use crate::tools::ToolError;

const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const MIN_TIMEOUT_MS: u64 = 1_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_OUTPUT_BYTES: usize = 65_536;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key).map(|s| s.as_str()).filter(|s| !s.trim().is_empty())
}

fn arg_or<'a>(args: &'a HashMap<String, String>, key: &str, default: &'a str) -> &'a str {
    arg(args, key).unwrap_or(default)
}

fn arg_bool(args: &HashMap<String, String>, key: &str, default: bool) -> bool {
    match arg(args, key) {
        Some(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        None => default,
    }
}

fn arg_u64(args: &HashMap<String, String>, key: &str, default: u64) -> u64 {
    arg(args, key).and_then(|s| s.trim().parse().ok()).unwrap_or(default)
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

struct TaskRow {
    id: String,
    cmd: String,
    cwd: String,
    log: String,
    pid: u32,
    started: f64,
    /// -1 = 还在跑；其它 = 退出码
    exit: Arc<AtomicI32>,
    ended: Arc<Mutex<Option<f64>>>,
}

static TASKS: OnceLock<Mutex<HashMap<String, TaskRow>>> = OnceLock::new();
static SEQ: AtomicI32 = AtomicI32::new(1);

fn tasks() -> &'static Mutex<HashMap<String, TaskRow>> {
    TASKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn task_dir(root: &Path) -> PathBuf {
    root.join(".yuheng").join("tasks")
}

fn meta_path(root: &Path, id: &str) -> PathBuf {
    task_dir(root).join(format!("{}.json", id))
}

/// 任务元信息落盘：跨进程（CLI 各跑一次）也能查到状态与增量输出。
fn write_meta(
    root: &Path,
    id: &str,
    cmd: &str,
    cwd: &str,
    pid: u32,
    started: f64,
    log: &str,
    exit: Option<i32>,
    ended: Option<f64>,
) {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.to_string()));
    o.set("cmd", Json::Str(cmd.to_string()));
    o.set("cwd", Json::Str(cwd.to_string()));
    o.set("pid", Json::Num(pid as f64));
    o.set("started", Json::Num(started));
    o.set("log", Json::Str(log.to_string()));
    o.set(
        "status",
        Json::Str(if exit.is_some() { "exited".into() } else { "running".into() }),
    );
    o.set(
        "exit_code",
        exit.map(|c| Json::Num(c as f64)).unwrap_or(Json::Null),
    );
    o.set("ended", ended.map(Json::Num).unwrap_or(Json::Null));
    let _ = fs::write(meta_path(root, id), o.to_compact());
}

fn read_meta(root: &Path, id: &str) -> Option<Json> {
    let text = fs::read_to_string(meta_path(root, id)).ok()?;
    yuheng_daemon::json::parse(text.trim()).ok()
}

/// 进程还活着吗？跨进程查任务时用来判断「running」是不是过期状态
/// （一次性 CLI 进程退出后没人回收子进程，只能按 pid 探活）。
fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        let filter = format!("PID eq {}", pid);
        let out = Command::new("tasklist")
            .args(["/FI", &filter, "/NH"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output();
        match out {
            Ok(o) => {
                let text = String::from_utf8_lossy(&o.stdout);
                // 拿不到输出（受限环境）时按「还活着」处理，交给等待线程回收，避免误报已结束
                if text.trim().is_empty() {
                    true
                } else {
                    text.contains(&pid.to_string())
                }
            }
            Err(_) => true,
        }
    }
    #[cfg(not(windows))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(true)
    }
}

fn kill_pid(pid: u32) {    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// 组装命令：环境清空后只回填系统路径类变量；默认断网（策略级）。
fn build_command(cmd: &str, cwd: &Path, net: bool) -> Command {
    let mut c = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(cmd);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(cmd);
        c
    };
    c.current_dir(cwd).stdin(Stdio::null());
    c.env_clear();
    for key in [
        "PATH",
        "PATHEXT",
        "SYSTEMROOT",
        "WINDIR",
        "SYSTEMDRIVE",
        "COMSPEC",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "HOME",
        "LANG",
        "TERM",
    ] {
        if let Ok(v) = std::env::var(key) {
            c.env(key, v);
        }
    }
    c.env("YUHENG_SHELL", "1")
        .env("YUHENG_SHELL_NET", if net { "allow" } else { "deny" });
    if !net {
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            c.env(key, "http://127.0.0.1:9");
        }
    }
    c
}

fn read_capped<R: Read + Send + 'static>(
    mut pipe: R,
    cap: usize,
) -> std::sync::mpsc::Receiver<(String, bool)> {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut truncated = false;
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if buf.len() < cap {
                        let room = cap - buf.len();
                        let take = n.min(room);
                        buf.extend_from_slice(&chunk[..take]);
                        if take < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send((String::from_utf8_lossy(&buf).to_string(), truncated));
    });
    rx
}

fn resolve_cwd(root: &Path, rel: &str) -> Result<PathBuf, ToolError> {
    let p = safe_path(root, rel)?;
    if !p.is_dir() {
        return Err(terr("path", format!("cwd 不是目录：{}", rel)));
    }
    Ok(p)
}

fn run_foreground(
    root: &Path,
    cmd: &str,
    cwd: &Path,
    cwd_rel: &str,
    timeout_ms: u64,
    net: bool,
) -> Result<Json, ToolError> {
    let mut command = build_command(cmd, cwd, net);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| {
        terr(
            "process",
            format!("命令起不来：{}（先确认本机 PATH 里有它）", e),
        )
    })?;
    let out_rx = child.stdout.take().map(|p| read_capped(p, MAX_OUTPUT_BYTES));
    let err_rx = child.stderr.take().map(|p| read_capped(p, MAX_OUTPUT_BYTES));
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if started.elapsed() > Duration::from_millis(timeout_ms) {
                    timed_out = true;
                    kill_pid(child.id());
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(terr("process", format!("等待进程失败：{}", e))),
        }
    };
    let (stdout, out_trunc) = out_rx
        .and_then(|rx| rx.recv_timeout(Duration::from_secs(3)).ok())
        .unwrap_or_default();
    let (stderr, err_trunc) = err_rx
        .and_then(|rx| rx.recv_timeout(Duration::from_secs(3)).ok())
        .unwrap_or_default();
    let exit_code = status.as_ref().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
    let duration_ms = started.elapsed().as_millis() as u64;
    audit::log(
        root,
        "shell.run",
        &[
            ("tool", Json::Str("shell.run".into())),
            ("cmd", Json::Str(cmd.to_string())),
            ("cwd", Json::Str(cwd_rel.to_string())),
            ("exit_code", Json::Num(exit_code as f64)),
            ("timed_out", Json::Bool(timed_out)),
            ("duration_ms", Json::Num(duration_ms as f64)),
            ("ok", Json::Bool(!timed_out && exit_code == 0)),
        ],
    );
    let mut o = Json::obj();
    o.set("cmd", Json::Str(cmd.to_string()));
    o.set("cwd", Json::Str(cwd_rel.to_string()));
    o.set("exit_code", Json::Num(exit_code as f64));
    o.set("stdout", Json::Str(stdout));
    o.set("stderr", Json::Str(stderr));
    o.set("truncated", Json::Bool(out_trunc || err_trunc));
    o.set("timed_out", Json::Bool(timed_out));
    o.set("duration_ms", Json::Num(duration_ms as f64));
    o.set(
        "net_enforced",
        Json::Str(if net { "allow".into() } else { "deny(policy)".into() }),
    );
    Ok(o)
}

pub fn shell_run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cmd = arg(args, "cmd")
        .or_else(|| arg(args, "command"))
        .ok_or_else(|| terr("bad_args", "缺少 cmd，如 cargo test --bin yuheng"))?;
    let cwd_rel = arg_or(args, "cwd", ".");
    let cwd = resolve_cwd(root, cwd_rel)?;
    let timeout_ms = arg_u64(args, "timeout_ms", DEFAULT_TIMEOUT_MS).clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
    let net = arg_bool(args, "net", false);
    let background = arg_bool(args, "background", false);
    if !background {
        return run_foreground(root, cmd, &cwd, cwd_rel, timeout_ms, net);
    }

    // 后台：输出直接落文件，进度用 shell.status 轮询
    let dir = task_dir(root);
    fs::create_dir_all(&dir)
        .map_err(|e| terr("io", format!("建任务目录失败：{}", e)))?;
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let id = format!("t{:.0}-{}", now_ms(), seq);
    let log_path = dir.join(format!("{}.log", id));
    let log_file = File::create(&log_path)
        .map_err(|e| terr("io", format!("建日志失败：{}", e)))?;
    let err_file = log_file
        .try_clone()
        .map_err(|e| terr("io", format!("建日志失败：{}", e)))?;
    let mut command = build_command(cmd, &cwd, net);
    command.stdout(Stdio::from(log_file)).stderr(Stdio::from(err_file));
    let mut child: Child = command
        .spawn()
        .map_err(|e| terr("process", format!("命令起不来：{}", e)))?;
    let pid = child.id();
    let started = now_ms();
    let log_rel = log_path
        .strip_prefix(root)
        .unwrap_or(&log_path)
        .to_string_lossy()
        .replace('\\', "/");
    write_meta(root, &id, cmd, cwd_rel, pid, started, &log_rel, None, None);
    let exit = Arc::new(AtomicI32::new(-1));
    let ended: Arc<Mutex<Option<f64>>> = Arc::new(Mutex::new(None));
    let (exit2, ended2) = (exit.clone(), ended.clone());
    let (root2, id2, cmd2, cwd2, log2) = (
        root.to_path_buf(),
        id.clone(),
        cmd.to_string(),
        cwd_rel.to_string(),
        log_rel.clone(),
    );
    thread::spawn(move || {
        let st = child.wait();
        let code = st.map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
        exit2.store(code, Ordering::SeqCst);
        let end = now_ms();
        if let Ok(mut e) = ended2.lock() {
            *e = Some(end);
        }
        write_meta(&root2, &id2, &cmd2, &cwd2, pid, started, &log2, Some(code), Some(end));
    });
    let row = TaskRow {
        id: id.clone(),
        cmd: cmd.to_string(),
        cwd: cwd_rel.to_string(),
        log: log_rel.clone(),
        pid,
        started,
        exit,
        ended,
    };
    if let Ok(mut map) = tasks().lock() {
        map.insert(id.clone(), row);
    }
    audit::log(
        root,
        "shell.run",
        &[
            ("tool", Json::Str("shell.run".into())),
            ("cmd", Json::Str(cmd.to_string())),
            ("cwd", Json::Str(cwd_rel.to_string())),
            ("background", Json::Bool(true)),
            ("task_id", Json::Str(id.clone())),
            ("ok", Json::Bool(true)),
        ],
    );
    let mut o = Json::obj();
    o.set("task_id", Json::Str(id));
    o.set("cmd", Json::Str(cmd.to_string()));
    o.set("cwd", Json::Str(cwd_rel.to_string()));
    o.set("pid", Json::Num(pid as f64));
    o.set("status", Json::Str("running".into()));
    o.set(
        "log",
        Json::Str(log_rel),
    );
    o.set(
        "net_enforced",
        Json::Str(if net { "allow".into() } else { "deny(policy)".into() }),
    );
    Ok(o)
}

pub fn shell_status(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let action = arg_or(args, "action", "status");
    let task_id = arg(args, "task_id").or_else(|| arg(args, "id"));
    if let Some(id) = task_id {
        let row = match tasks().lock() {
            Ok(map) => map.get(id).map(|r| {
                (
                    r.cmd.clone(),
                    r.cwd.clone(),
                    r.log.clone(),
                    r.pid,
                    r.started,
                    r.exit.load(Ordering::SeqCst),
                    r.ended.lock().ok().and_then(|e| *e),
                )
            }),
            Err(_) => None,
        };
        // 内存里没有（换了进程）就读落盘的元信息
        let row = row.or_else(|| {
            let m = read_meta(root, id)?;
            Some((
                m.get("cmd").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                m.get("cwd").and_then(|x| x.as_str()).unwrap_or(".").to_string(),
                m.get("log").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                m.get("pid").and_then(|x| x.as_f64()).unwrap_or(0.0) as u32,
                m.get("started").and_then(|x| x.as_f64()).unwrap_or(0.0),
                m.get("exit_code").and_then(|x| x.as_f64()).map(|c| c as i32).unwrap_or(-1),
                m.get("ended").and_then(|x| x.as_f64()),
            ))
        });
        let Some((cmd, cwd, log, pid, started, exit, ended)) = row else {
            return Err(terr(
                "not_found",
                format!(
                    "没有这个后台任务：{}（任务元信息与日志在 .yuheng/tasks/，可查 task_id）",
                    id
                ),
            ));
        };
        if action == "stop" {
            if exit < 0 {
                kill_pid(pid);
            }
        }
        let log_path = root.join(log.replace('/', std::path::MAIN_SEPARATOR_STR));
        let mut text = fs::read_to_string(&log_path).unwrap_or_default();
        let alive = pid_alive(pid);
        // 进程刚退出的瞬间，日志可能有几十毫秒的落盘延迟：空读时补一次
        if text.is_empty() && (exit >= 0 || !alive) {
            thread::sleep(Duration::from_millis(80));
            text = fs::read_to_string(&log_path).unwrap_or_default();
        }
        let offset = arg_u64(args, "offset", 0) as usize;
        let tail: String = text.chars().skip(offset).take(6000).collect();
        let next = offset + tail.chars().count();
        // pid 已消失但没记到退出码（一次性 CLI 进程先退了）：如实说「已结束、退出码未知」
        let (status, exit_code) = if exit >= 0 {
            ("exited", Some(exit))
        } else if alive {
            ("running", None)
        } else {
            ("exited", None)
        };
        let mut o = Json::obj();
        o.set("task_id", Json::Str(id.to_string()));
        o.set("cmd", Json::Str(cmd));
        o.set("cwd", Json::Str(cwd));
        o.set("pid", Json::Num(pid as f64));
        o.set("status", Json::Str(status.into()));
        o.set(
            "exit_code",
            exit_code.map(|c| Json::Num(c as f64)).unwrap_or(Json::Null),
        );
        o.set("started", Json::Num(started));
        o.set(
            "ended",
            ended.map(Json::Num).unwrap_or(Json::Null),
        );
        o.set("duration_ms", Json::Num(ended.map(|e| e - started).unwrap_or(now_ms() - started)));
        o.set("log", Json::Str(log));
        o.set("output", Json::Str(tail));
        o.set("offset_next", Json::Num(next as f64));
        o.set("truncated", Json::Bool(text.chars().count() > next));
        if action == "stop" {
            o.set("stopped", Json::Bool(true));
        }
        return Ok(o);
    }
    // 没给 task_id：列最近的后台任务（内存表 + 落盘元信息）
    let mut rows: Vec<Json> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    if let Ok(map) = tasks().lock() {
        let mut all: Vec<&TaskRow> = map.values().collect();
        all.sort_by(|a, b| b.started.partial_cmp(&a.started).unwrap_or(std::cmp::Ordering::Equal));
        for r in all.into_iter().take(20) {
            let exit = r.exit.load(Ordering::SeqCst);
            let mut o = Json::obj();
            o.set("task_id", Json::Str(r.id.clone()));
            o.set("cmd", Json::Str(r.cmd.clone()));
            o.set("cwd", Json::Str(r.cwd.clone()));
            o.set("pid", Json::Num(r.pid as f64));
            o.set("started", Json::Num(r.started));
            o.set("status", Json::Str(if exit >= 0 { "exited".into() } else { "running".into() }));
            o.set("exit_code", if exit >= 0 { Json::Num(exit as f64) } else { Json::Null });
            o.set("log", Json::Str(r.log.clone()));
            seen.push(r.id.clone());
            rows.push(o);
        }
    }
    if let Ok(rd) = fs::read_dir(task_dir(root)) {
        let mut metas: Vec<Json> = rd
            .flatten()
            .filter(|e| e.path().extension().map_or(false, |x| x == "json"))
            .filter_map(|e| {
                let text = fs::read_to_string(e.path()).ok()?;
                yuheng_daemon::json::parse(text.trim()).ok()
            })
            .collect();
        metas.sort_by(|a, b| {
            b.get("started")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0)
                .partial_cmp(&a.get("started").and_then(|x| x.as_f64()).unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for m in metas.into_iter().take(20) {
            let id = m.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if id.is_empty() || seen.iter().any(|s| s == &id) {
                continue;
            }
            let mut o = Json::obj();
            o.set("task_id", Json::Str(id));
            o.set("cmd", m.get("cmd").cloned().unwrap_or(Json::Str(String::new())));
            o.set("cwd", m.get("cwd").cloned().unwrap_or(Json::Str(String::new())));
            o.set("pid", m.get("pid").cloned().unwrap_or(Json::Null));
            o.set("started", m.get("started").cloned().unwrap_or(Json::Null));
            let pid = m.get("pid").and_then(|x| x.as_f64()).unwrap_or(0.0) as u32;
            let recorded = m.get("status").and_then(|x| x.as_str()).unwrap_or("unknown");
            let st = if recorded == "running" && !pid_alive(pid) {
                "exited"
            } else {
                recorded
            };
            o.set("status", Json::Str(st.into()));
            o.set("exit_code", m.get("exit_code").cloned().unwrap_or(Json::Null));
            o.set("log", m.get("log").cloned().unwrap_or(Json::Str(String::new())));
            rows.push(o);
        }
    }
    let mut o = Json::obj();
    o.set("count", Json::Num(rows.len() as f64));
    o.set("tasks", Json::Arr(rows));
    Ok(o)
}

#[cfg(test)]
mod cross_process_tests {
    use super::*;

    /// 跨进程查任务：元信息落盘后，新进程也能读到状态与增量输出。
    #[test]
    fn status_reads_meta_from_disk() {
        let root = std::env::temp_dir().join(format!("yuheng-shell-meta-{}", std::process::id()));
        let _ = fs::create_dir_all(task_dir(&root));
        let id = "t-meta-1";
        write_meta(&root, id, "echo x", ".", 4242, 1.0, ".yuheng/tasks/t-meta-1.log", Some(0), Some(2.0));
        fs::write(task_dir(&root).join("t-meta-1.log"), "hello-from-log").unwrap();
        let out = shell_status(&root, &super::tests::args(&[("task_id", id)])).unwrap();
        assert_eq!(out.get("status").and_then(|x| x.as_str()), Some("exited"));
        assert_eq!(out.get("exit_code").and_then(|x| x.as_f64()), Some(0.0));
        assert!(out
            .get("output")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("hello-from-log"));
        let list = shell_status(&root, &HashMap::new()).unwrap();
        assert!(list.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0) >= 1.0);
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-shell-{}-{}-{}",
            tag,
            std::process::id(),
            now_ms() as u64
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(super) fn args(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn run_foreground_returns_exit_code_and_output() {
        let root = tmp_root("fg");
        let out = shell_run(&root, &args(&[("cmd", "echo yuheng-ok")])).unwrap();
        assert_eq!(out.get("exit_code").and_then(|x| x.as_f64()), Some(0.0));
        assert!(out
            .get("stdout")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("yuheng-ok"));
        assert_eq!(out.get("timed_out").and_then(|x| x.as_bool()), Some(false));
        let audit = crate::audit::read(&root, 5, Some("shell.run"));
        assert_eq!(audit.get("count").and_then(|x| x.as_f64()), Some(1.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn run_rejects_cwd_outside_project() {
        let root = tmp_root("cwd");
        let e = shell_run(&root, &args(&[("cmd", "echo x"), ("cwd", "../")])).unwrap_err();
        assert_eq!(e.code, "path");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn secrets_are_stripped_from_child_env() {
        let root = tmp_root("env");
        std::env::set_var("YUHENG_TEST_ONLY_SECRET", "leak-me");
        let out = shell_run(
            &root,
            &args(&[("cmd", "echo secret=[%YUHENG_TEST_ONLY_SECRET%]")]),
        )
        .unwrap();
        let stdout = out.get("stdout").and_then(|x| x.as_str()).unwrap_or("");
        assert!(!stdout.contains("leak-me"), "子进程不应看到宿主密钥：{}", stdout);
        std::env::remove_var("YUHENG_TEST_ONLY_SECRET");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn timeout_marks_timed_out() {
        let root = tmp_root("timeout");
        let out = shell_run(
            &root,
            &args(&[("cmd", "ping -n 6 127.0.0.1"), ("timeout_ms", "1000")]),
        )
        .unwrap();
        assert_eq!(out.get("timed_out").and_then(|x| x.as_bool()), Some(true));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn background_task_can_be_polled() {
        let root = tmp_root("bg");
        let started = shell_run(
            &root,
            &args(&[("cmd", "echo bg-ok"), ("background", "1")]),
        )
        .unwrap();
        let id = started.get("task_id").and_then(|x| x.as_str()).unwrap().to_string();
        let mut saw_output = false;
        for _ in 0..100 {
            let st = shell_status(&root, &args(&[("task_id", &id)])).unwrap();
            if st.get("status").and_then(|x| x.as_str()) == Some("exited") {
                if st
                    .get("output")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .contains("bg-ok")
                {
                    saw_output = true;
                    break;
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(saw_output, "后台任务结束后应能读到输出");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn status_without_id_lists_tasks() {
        let root = tmp_root("list");
        let out = shell_status(&root, &HashMap::new()).unwrap();
        assert!(out.get("tasks").and_then(|x| x.as_arr()).is_some());
        let _ = fs::remove_dir_all(&root);
    }
}
