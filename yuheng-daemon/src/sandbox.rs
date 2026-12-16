//! 项目沙箱（通用内核能力，不含任何领域知识）：agent 的写 / 读 / 执行都锁在
//! `<项目根>/sandbox/` 内。
//!
//! 三层边界（逐层如实标注强度）：
//! 1. 文件层：只接受 sandbox 内的相对路径；`..`、盘符、UNC、符号链接逃逸一律拒绝；
//! 2. 命令层：只放行白名单解释器，cwd 锁死，超时杀进程树，stdout/stderr 截断；
//! 3. 网络层：默认 deny —— 清空环境变量、注入死代理；Python 额外注入
//!    sitecustomize 拦截 socket。`net=allow` 才放行，而该动作本身是 executes 类，
//!    必须先经用户批准。
//!
//! 局限：命令级网络拦截对非 Python 程序只是「策略级」（清凭证 / 清代理），
//! 不是内核级防火墙；返回值里的 `net_enforced` 会写清楚实际强度。

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::audit;
use crate::error::ToolError;
use crate::json::{self, Json};
use crate::py;

/// 沙箱根：固定放在项目内，便于随项目一起备份 / 打包排除。
pub fn sandbox_root(root: &Path) -> PathBuf {
    root.join("sandbox")
}

/// 命令白名单：只允许解释器，不允许 shell 与任意可执行文件。
const ALLOWED_PROGRAMS: &[&str] = &["python", "python3", "py", "node", "deno", "bun"];

/// 单次写入上限，避免模型一口气把几十 MB 塞进沙箱。
const MAX_WRITE_BYTES: usize = 8 * 1024 * 1024;
/// 可模拟样本的尺寸上限。
const MAX_EMULATE_BYTES: u64 = 128 * 1024 * 1024;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

fn arg_usize(args: &HashMap<String, String>, key: &str, default: usize) -> usize {
    arg(args, key)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(default)
}

fn arg_u64(args: &HashMap<String, String>, key: &str, default: u64) -> u64 {
    arg(args, key)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(default)
}

/// 审批来源标签（服务端 / agent 注入的内部字段；客户端不可伪造）。
fn approval_label(args: &HashMap<String, String>) -> String {
    let source = args
        .get("_approval_source")
        .map(|s| s.as_str())
        .unwrap_or("cli");
    match source {
        "ui" => format!(
            "ui:{}",
            args.get("_approval_id").cloned().unwrap_or_default()
        ),
        "rule" => format!(
            "rule:{}",
            args.get("_rule_id").cloned().unwrap_or_default()
        ),
        other => other.to_string(),
    }
}

/// 只允许沙箱内的相对路径：拒绝绝对路径、盘符、`..`、UNC。
fn safe_rel(rel: &str) -> Result<PathBuf, ToolError> {
    if rel.trim().is_empty() {
        return Err(terr("path", "缺少 path（沙箱内相对路径）"));
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(terr("path", format!("沙箱只接受相对路径：{}", rel)));
    }
    for c in p.components() {
        match c {
            Component::Normal(_) | Component::CurDir => {}
            _ => {
                return Err(terr(
                    "path",
                    format!("沙箱拒绝 `{}`：不允许 ..、盘符或 UNC 路径", rel),
                ))
            }
        }
    }
    Ok(p.to_path_buf())
}

/// 确保沙箱根存在，并返回 canonical 形式（用于后续 starts_with 判定）。
fn root_canon(root: &Path) -> Result<PathBuf, ToolError> {
    let dir = sandbox_root(root);
    fs::create_dir_all(&dir)
        .map_err(|e| ToolError::new("io", format!("创建沙箱目录失败 {}: {}", dir.display(), e)))?;
    dir.canonicalize()
        .map_err(|e| ToolError::new("io", format!("沙箱目录不可访问 {}: {}", dir.display(), e)))
}

/// 逐级找到已存在的最深祖先并 canonicalize，确认它仍在沙箱内。
/// 这样既不要求目标文件已存在，也能挡住「沙箱内软链接指向外面」。
fn ensure_ancestor_inside(root_c: &Path, target: &Path) -> Result<(), ToolError> {
    let mut cur = target.parent();
    while let Some(p) = cur {
        if p.exists() {
            let c = p
                .canonicalize()
                .map_err(|e| ToolError::new("io", format!("路径不可访问 {}: {}", p.display(), e)))?;
            if !c.starts_with(root_c) {
                return Err(terr("path", "拒绝访问沙箱之外的路径（疑似符号链接逃逸）"));
            }
            return Ok(());
        }
        cur = p.parent();
    }
    Ok(())
}

/// 解析一个必须已存在的沙箱内路径。
fn resolve_existing(root_c: &Path, rel: &str) -> Result<PathBuf, ToolError> {
    let rp = safe_rel(rel)?;
    let target = root_c.join(&rp);
    if !target.exists() {
        return Err(terr("not_found", format!("沙箱内不存在：{}", rel)));
    }
    let c = target
        .canonicalize()
        .map_err(|e| ToolError::new("io", format!("路径不可访问 {}: {}", rel, e)))?;
    if !c.starts_with(root_c) {
        return Err(terr("path", "拒绝访问沙箱之外的路径（疑似符号链接逃逸）"));
    }
    Ok(c)
}

fn rel_display(root_c: &Path, p: &Path) -> String {
    p.strip_prefix(root_c)
        .map(|x| {
            let s = x.to_string_lossy().replace('\\', "/");
            if s.is_empty() {
                ".".to_string()
            } else {
                s
            }
        })
        .unwrap_or_else(|_| plain_path(p))
}

/// 去掉 Windows 的 `\\?\` 前缀，只用于展示。
fn plain_path(p: &Path) -> String {
    let s = p.to_string_lossy().to_string();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => rest.to_string(),
        None => s,
    }
}

/* ------------------------------ 文件层 ------------------------------ */

pub fn write(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| terr("arg", "缺少 path"))?;
    let content = args
        .get("content")
        .ok_or_else(|| terr("arg", "缺少 content（要写入的完整文本）"))?;
    if content.len() > MAX_WRITE_BYTES {
        return Err(terr(
            "arg",
            format!("内容 {} 字节，超过沙箱单文件上限 {}", content.len(), MAX_WRITE_BYTES),
        ));
    }
    let root_c = root_canon(root)?;
    let rp = safe_rel(rel)?;
    let target = root_c.join(&rp);
    if target.is_dir() {
        return Err(terr("path", format!("目标是目录：{}", rel)));
    }
    if target.exists() {
        let c = target
            .canonicalize()
            .map_err(|e| ToolError::new("io", format!("路径不可访问 {}: {}", rel, e)))?;
        if !c.starts_with(&root_c) {
            return Err(terr("path", "拒绝访问沙箱之外的路径（疑似符号链接逃逸）"));
        }
    }
    ensure_ancestor_inside(&root_c, &target)?;
    let created = !target.exists();
    // 覆盖/删除统一留痕：写前备份 + manifest（哈希/工具/审批来源）
    let approval = approval_label(args);
    let backup = if !created {
        crate::fsutil::backup_before_write(root, &target, "sandbox.write", &approval, "overwrite")
    } else {
        None
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ToolError::new("io", format!("建目录失败 {}: {}", parent.display(), e)))?;
    }
    fs::write(&target, content.as_bytes())
        .map_err(|e| ToolError::new("io", format!("写入失败 {}: {}", rel, e)))?;

    let bytes = content.as_bytes().len();
    let rule_id = args.get("_rule_id").cloned().unwrap_or_default();
    let mut out = Json::obj();
    out.set("path", Json::Str(rel_display(&root_c, &target)));
    out.set("bytes", Json::Num(bytes as f64));
    out.set("lines", Json::Num(content.lines().count() as f64));
    out.set("created", Json::Bool(created));
    out.set("sandbox", Json::Str(plain_path(&root_c)));
    if let Some(b) = &backup {
        out.set("backup_id", Json::Str(b.id.clone()));
    }
    let updated = if created { "create" } else { "overwrite" };
    let backup_id = backup.as_ref().map(|b| b.id.clone()).unwrap_or_default();
    audit::log(
        root,
        "sandbox.write",
        &[
            ("tool", Json::Str("sandbox.write".into())),
            ("path", Json::Str(rel_display(&root_c, &target))),
            ("bytes", Json::Num(bytes as f64)),
            ("op", Json::Str(updated.into())),
            ("backup_id", Json::Str(backup_id)),
            ("approval_source", Json::Str(approval)),
            ("rule_id", Json::Str(rule_id)),
            ("ok", Json::Bool(true)),
        ],
    );
    Ok(out)
}

pub fn read(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| terr("arg", "缺少 path"))?;
    let max_bytes = arg_usize(args, "max_bytes", 65536).min(MAX_WRITE_BYTES);
    let root_c = root_canon(root)?;
    let p = resolve_existing(&root_c, rel)?;
    let meta = fs::metadata(&p).map_err(|e| ToolError::new("io", e.to_string()))?;
    if meta.is_dir() {
        return Err(terr("path", "目标是目录，请用 sandbox.list"));
    }
    let bytes = fs::read(&p).map_err(|e| ToolError::new("io", format!("读取失败: {}", e)))?;
    let truncated = bytes.len() > max_bytes;
    let slice = if truncated { &bytes[..max_bytes] } else { &bytes[..] };
    let mut out = Json::obj();
    out.set("path", Json::Str(rel_display(&root_c, &p)));
    out.set("size", Json::Num(bytes.len() as f64));
    out.set("truncated", Json::Bool(truncated));
    out.set("content", Json::Str(String::from_utf8_lossy(slice).to_string()));
    Ok(out)
}

pub fn list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").unwrap_or(".");
    let limit = arg_usize(args, "limit", 200).clamp(1, 1000);
    let root_c = root_canon(root)?;
    let dir = if rel == "." {
        root_c.clone()
    } else {
        resolve_existing(&root_c, rel)?
    };
    if !dir.is_dir() {
        return Err(terr("path", format!("不是目录：{}", rel)));
    }
    let rd = fs::read_dir(&dir).map_err(|e| ToolError::new("io", format!("列目录失败: {}", e)))?;
    let mut rows: Vec<(bool, String, u64)> = Vec::new();
    for ent in rd.flatten() {
        let meta = match ent.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let name = ent.file_name().to_string_lossy().to_string();
        rows.push((meta.is_dir(), name, if meta.is_dir() { 0 } else { meta.len() }));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let total = rows.len();
    let entries: Vec<Json> = rows
        .into_iter()
        .take(limit)
        .map(|(is_dir, name, size)| {
            let mut o = Json::obj();
            o.set("name", Json::Str(name));
            o.set("dir", Json::Bool(is_dir));
            o.set("size", Json::Num(size as f64));
            o
        })
        .collect();
    let mut out = Json::obj();
    out.set("path", Json::Str(rel_display(&root_c, &dir)));
    out.set("total", Json::Num(total as f64));
    out.set("entries", Json::Arr(entries));
    Ok(out)
}

pub fn rm(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| terr("arg", "缺少 path"))?;
    if rel == "." || rel == "./" {
        return Err(terr("path", "拒绝删除沙箱根目录本身"));
    }
    let root_c = root_canon(root)?;
    let p = resolve_existing(&root_c, rel)?;
    if p == root_c {
        return Err(terr("path", "拒绝删除沙箱根目录本身"));
    }
    let is_dir = p.is_dir();
    let approval = approval_label(args);
    let rule_id = args.get("_rule_id").cloned().unwrap_or_default();
    let backup = if !is_dir {
        crate::fsutil::backup_before_write(root, &p, "sandbox.rm", &approval, "delete")
    } else {
        None
    };
    if is_dir {
        fs::remove_dir(&p)
            .map_err(|e| ToolError::new("io", format!("删除目录失败（只删空目录）{}: {}", rel, e)))?;
    } else {
        fs::remove_file(&p)
            .map_err(|e| ToolError::new("io", format!("删除文件失败 {}: {}", rel, e)))?;
    }
    let backup_id = backup.as_ref().map(|b| b.id.clone()).unwrap_or_default();
    let mut out = Json::obj();
    out.set("path", Json::Str(rel_display(&root_c, &p)));
    out.set("dir", Json::Bool(is_dir));
    out.set("removed", Json::Bool(true));
    if let Some(b) = &backup {
        out.set("backup_id", Json::Str(b.id.clone()));
    }
    audit::log(
        root,
        "sandbox.rm",
        &[
            ("tool", Json::Str("sandbox.rm".into())),
            ("path", Json::Str(rel_display(&root_c, &p))),
            ("backup_id", Json::Str(backup_id)),
            ("approval_source", Json::Str(approval)),
            ("rule_id", Json::Str(rule_id)),
            ("ok", Json::Bool(true)),
        ],
    );
    Ok(out)
}

/* ------------------------------ 命令层 ------------------------------ */

/// 生成 Python 的断网守卫（sitecustomize），返回可挂到 PYTHONPATH 的目录。
fn ensure_net_guard(root_c: &Path) -> Result<PathBuf, ToolError> {
    let dir = root_c.join(".guard");
    fs::create_dir_all(&dir)
        .map_err(|e| ToolError::new("io", format!("创建守卫目录失败: {}", e)))?;
    let body = r#"# 由 yuheng-daemon 生成：沙箱默认断网（YUHENG_SANDBOX_NET=deny）
import socket


def _yuheng_blocked(*args, **kwargs):
    raise OSError("沙箱默认禁止网络外联；需要联网请在批准时设置 net=allow")


try:
    socket.socket = _yuheng_blocked
    socket.create_connection = _yuheng_blocked
    socket.getaddrinfo = _yuheng_blocked
    socket.gethostbyname = _yuheng_blocked
except Exception:
    pass
"#;
    let f = dir.join("sitecustomize.py");
    let same = fs::read_to_string(&f)
        .map(|old| old == body)
        .unwrap_or(false);
    if !same {
        fs::write(&f, body)
            .map_err(|e| ToolError::new("io", format!("写网络守卫失败: {}", e)))?;
    }
    Ok(dir)
}

fn parse_argv(raw: Option<&String>) -> Result<Vec<String>, ToolError> {
    let s = match raw {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => return Ok(Vec::new()),
    };
    let v = json::parse(s).map_err(|e| {
        terr(
            "arg",
            format!("args 需要 JSON 数组，如 [\"-c\",\"print(1)\"]：{}", e),
        )
    })?;
    match v {
        Json::Arr(items) => items
            .iter()
            .map(|x| {
                x.as_str()
                    .map(|s| s.to_string())
                    .ok_or_else(|| terr("arg", "args 数组的元素必须是字符串"))
            })
            .collect(),
        Json::Str(one) => Ok(vec![one]),
        _ => Err(terr("arg", "args 需要 JSON 数组（字符串）")),
    }
}

fn spawn_capture<R: Read + Send + 'static>(
    mut pipe: R,
    cap: usize,
) -> mpsc::Receiver<(String, bool)> {
    let (tx, rx) = mpsc::channel();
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

fn kill_tree(child: &mut Child) {
    let pid = child.id();
    #[cfg(windows)]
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
    let _ = child.kill();
}

pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let program = arg(args, "program")
        .or_else(|| arg(args, "cmd"))
        .or_else(|| arg(args, "command"))
        .ok_or_else(|| terr("arg", "缺少 program（python / py / node / deno / bun）"))?;
    let stem = program
        .to_ascii_lowercase()
        .trim_end_matches(".exe")
        .to_string();
    if program.contains('/') || program.contains('\\') {
        return Err(terr("safety", "program 只写解释器名，不要带路径"));
    }
    if !ALLOWED_PROGRAMS.contains(&stem.as_str()) {
        return Err(terr(
            "safety",
            format!(
                "命令不在白名单：{}（只允许 {}）",
                program,
                ALLOWED_PROGRAMS.join(" / ")
            ),
        ));
    }
    let argv = parse_argv(args.get("args").or_else(|| args.get("argv")))?;
    let net = arg(args, "net")
        .map(|s| s.eq_ignore_ascii_case("allow"))
        .unwrap_or(false);
    let timeout_s = arg_u64(args, "timeout", 30).clamp(1, 300);
    let max_output = arg_usize(args, "max_output", 65536).clamp(1024, 1024 * 1024);

    let root_c = root_canon(root)?;
    let cwd_rel = arg(args, "cwd").unwrap_or(".");
    let cwd = if cwd_rel == "." {
        root_c.clone()
    } else {
        resolve_existing(&root_c, cwd_rel)?
    };
    if !cwd.is_dir() {
        return Err(terr("path", format!("cwd 不是目录：{}", cwd_rel)));
    }
    let tmp = root_c.join(".tmp");
    fs::create_dir_all(&tmp)
        .map_err(|e| ToolError::new("io", format!("创建临时目录失败: {}", e)))?;

    let guard = if !net && stem.starts_with("py") {
        Some(ensure_net_guard(&root_c)?)
    } else {
        None
    };

    let mut cmd = Command::new(&program);
    cmd.args(&argv)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // 默认不继承调用方环境：key / token / 代理都不往下传
    cmd.env_clear();
    for key in [
        "PATH",
        "PATHEXT",
        "SYSTEMROOT",
        "WINDIR",
        "SYSTEMDRIVE",
        "COMSPEC",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
    ] {
        if let Ok(v) = std::env::var(key) {
            cmd.env(key, v);
        }
    }
    cmd.env("TEMP", &tmp)
        .env("TMP", &tmp)
        .env("HOME", &root_c)
        .env("USERPROFILE", &root_c)
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("YUHENG_SANDBOX", "1")
        .env("YUHENG_SANDBOX_ROOT", root_c.display().to_string())
        .env("YUHENG_SANDBOX_NET", if net { "allow" } else { "deny" });
    if let Some(g) = &guard {
        cmd.env("PYTHONPATH", g.display().to_string());
    }
    if !net {
        // 第二道（弱）闸：即使程序不认 sitecustomize，也让它默认打到死端口
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env(key, "http://127.0.0.1:9");
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        ToolError::new(
            "process",
            format!("无法启动 {}：{}（确认它在本机 PATH 里）", program, e),
        )
    })?;
    let out_rx = child.stdout.take().map(|p| spawn_capture(p, max_output));
    let err_rx = child.stderr.take().map(|p| spawn_capture(p, max_output));

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if started.elapsed() > Duration::from_secs(timeout_s) {
                    kill_tree(&mut child);
                    let _ = child.wait();
                    timed_out = true;
                    break None;
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(terr("process", format!("等待进程失败: {}", e))),
        }
    };

    let (stdout, out_trunc) = out_rx
        .and_then(|rx| rx.recv_timeout(Duration::from_secs(3)).ok())
        .unwrap_or_default();
    let (stderr, err_trunc) = err_rx
        .and_then(|rx| rx.recv_timeout(Duration::from_secs(3)).ok())
        .unwrap_or_default();
    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    let ms = started.elapsed().as_millis() as f64;

    let mut out = Json::obj();
    out.set("program", Json::Str(program.to_string()));
    out.set(
        "args",
        Json::Arr(argv.iter().map(|s| Json::Str(s.clone())).collect()),
    );
    out.set("cwd", Json::Str(rel_display(&root_c, &cwd)));
    out.set("exit_code", Json::Num(code as f64));
    out.set("timed_out", Json::Bool(timed_out));
    out.set("ms", Json::Num(ms.round()));
    out.set("net", Json::Str(if net { "allow" } else { "deny" }.into()));
    out.set(
        "net_enforced",
        Json::Str(if net {
            "off"
        } else if guard.is_some() {
            "python-sitecustomize+env"
        } else {
            "env-only"
        }
        .into()),
    );
    out.set("stdout", Json::Str(stdout));
    out.set("stderr", Json::Str(stderr));
    out.set("stdout_truncated", Json::Bool(out_trunc));
    out.set("stderr_truncated", Json::Bool(err_trunc));
    out.set("sandbox", Json::Str(plain_path(&root_c)));

    audit::log(
        root,
        "sandbox.run",
        &[
            ("tool", Json::Str("sandbox.run".into())),
            ("program", Json::Str(program.to_string())),
            ("argc", Json::Num(argv.len() as f64)),
            ("net", Json::Str(if net { "allow" } else { "deny" }.into())),
            ("exit", Json::Num(code as f64)),
            ("timed_out", Json::Bool(timed_out)),
            ("ok", Json::Bool(!timed_out && code == 0)),
        ],
    );
    Ok(out)
}

/* ---------------------------- 二进制模拟层 ---------------------------- */

fn tail(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        chars[chars.len() - n..].iter().collect()
    }
}

fn default_xzb_dir() -> String {
    crate::legacy::env_var("XZB").unwrap_or_else(|| r"C:\Users\29427\Desktop\xzb-sandbox".to_string())
}

pub fn emulate(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| terr("arg", "缺少 path（sandbox 内的 PE 文件）"))?;
    let root_c = root_canon(root)?;
    let sample = resolve_existing(&root_c, rel)?;
    if !sample.is_file() {
        return Err(terr("path", format!("不是文件：{}", rel)));
    }
    let meta = fs::metadata(&sample).map_err(|e| ToolError::new("io", e.to_string()))?;
    if meta.len() > MAX_EMULATE_BYTES {
        return Err(terr(
            "arg",
            format!("样本 {} 字节，超过模拟上限 {}", meta.len(), MAX_EMULATE_BYTES),
        ));
    }

    let steps = arg_u64(args, "steps", 2_000_000).clamp(1_000, 50_000_000);
    let timeout_s = arg_u64(args, "timeout", 120).clamp(5, 600);
    let adapter = crate::legacy::env_var("XZB_ADAPTER")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("tools").join("sandbox").join("xzb_adapter.py"));
    if !adapter.is_file() {
        return Err(terr(
            "not_found",
            format!("缺少模拟适配器：{}", adapter.display()),
        ));
    }
    let xzb_dir = arg(args, "xzb_dir")
        .map(|s| s.to_string())
        .unwrap_or_else(default_xzb_dir);

    let sample_s = sample.to_string_lossy().to_string();
    let steps_s = steps.to_string();
    let timeout_s_s = timeout_s.to_string();
    let out = py::run_script(
        root,
        &adapter,
        &[
            "--sample",
            &sample_s,
            "--xzb-dir",
            &xzb_dir,
            "--steps",
            &steps_s,
            "--timeout",
            &timeout_s_s,
        ],
        timeout_s + 30,
    )?;
    let text = py::last_json(&out.stdout).ok_or_else(|| {
        ToolError::new(
            "process",
            format!(
                "模拟器没有返回 JSON（exit={}）\n{}",
                out.code,
                tail(&out.stderr, 600)
            ),
        )
    })?;
    let mut v = json::parse(text).map_err(|e| ToolError::new("json", e))?;
    let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
    if !ok {
        let code = v.get("code").and_then(|x| x.as_str()).unwrap_or("process");
        let msg = v
            .get("error")
            .and_then(|x| x.as_str())
            .unwrap_or("模拟失败");
        let install = v.get("install").and_then(|x| x.as_str()).unwrap_or("");
        let full = if install.is_empty() {
            msg.to_string()
        } else {
            format!("{}（{}）", msg, install)
        };
        let static_code: &'static str = match code {
            "not_pe" | "io" => "arg",
            "deps_missing" => "process",
            _ => "process",
        };
        return Err(terr(static_code, full));
    }

    // API 序列可能很长：只回前 200 条，其余给计数
    if let Some(Json::Arr(seq)) = v.get("api_seq").cloned() {
        let total = seq.len();
        let kept: Vec<Json> = seq.into_iter().take(200).collect();
        v.set("api_seq", Json::Arr(kept));
        v.set("api_total", Json::Num(total as f64));
        v.set("api_truncated", Json::Bool(total > 200));
    }
    v.set("sample", Json::Str(rel_display(&root_c, &sample)));
    v.set(
        "disclaimer",
        Json::Str("xzb-sandbox 是不完整工具：只能观察壳的初始化行为，不能证明样本无害。".into()),
    );

    audit::log(
        root,
        "sandbox.emulate",
        &[
            ("tool", Json::Str("sandbox.emulate".into())),
            ("path", Json::Str(rel_display(&root_c, &sample))),
            ("steps", Json::Num(steps as f64)),
            ("ok", Json::Bool(true)),
        ],
    );
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p = std::env::temp_dir().join(format!(
            "yuheng-sandbox-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn rejects_parent_and_absolute() {
        assert!(safe_rel("../x").is_err());
        assert!(safe_rel("a/../../x").is_err());
        assert!(safe_rel("C:/Windows").is_err());
        assert!(safe_rel("/etc/passwd").is_err());
        assert!(safe_rel("a/b.txt").is_ok());
    }

    #[test]
    fn write_read_roundtrip_stays_inside() {
        let dir = tmpdir("rw");
        let a = amap(&[("path", "notes/a.txt"), ("content", "hello\n沙箱\n")]);
        let w = write(&dir, &a).unwrap();
        assert_eq!(w.get("bytes").and_then(|x| x.as_f64()), Some(13.0));
        let r = read(&dir, &amap(&[("path", "notes/a.txt")])).unwrap();
        assert_eq!(r.get("content").and_then(|x| x.as_str()), Some("hello\n沙箱\n"));
        assert!(dir.join("sandbox").join("notes").join("a.txt").is_file());
    }

    #[test]
    fn refuses_escape_via_symlink_when_available() {
        let dir = tmpdir("sym");
        let root_c = root_canon(&dir).unwrap();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(std::env::temp_dir(), root_c.join("escape")).is_ok();
        #[cfg(not(windows))]
        let made = std::os::unix::fs::symlink(std::env::temp_dir(), root_c.join("escape")).is_ok();
        if made {
            let r = write(
                &dir,
                &amap(&[("path", "escape/pwn.txt"), ("content", "x")]),
            );
            assert!(r.is_err(), "软链接逃逸必须被拒绝");
        }
    }

    #[test]
    fn refuses_rm_root() {
        let dir = tmpdir("rm");
        assert!(rm(&dir, &amap(&[("path", ".")])).is_err());
    }

    #[test]
    fn rejects_program_outside_whitelist() {
        let dir = tmpdir("prog");
        let a = amap(&[("program", "powershell"), ("args", "[\"-c\",\"echo 1\"]")]);
        let e = run(&dir, &a).unwrap_err();
        assert_eq!(e.code, "safety");
    }

    #[test]
    fn python_net_denied_by_default_and_allowed_on_request() {
        let dir = tmpdir("net");
        let deny = amap(&[
            ("program", "python"),
            ("args", "[\"-c\",\"import socket;s=socket.socket();s.close();print('open')\"]"),
        ]);
        match run(&dir, &deny) {
            Ok(v) => {
                let code = v.get("exit_code").and_then(|x| x.as_f64()).unwrap_or(0.0);
                assert_ne!(code, 0.0, "默认断网时 socket 不应创建成功");
                let err = v.get("stderr").and_then(|x| x.as_str()).unwrap_or("");
                assert!(
                    err.contains("沙箱") || err.contains("OSError"),
                    "stderr={}",
                    err
                );
            }
            Err(_) => return, // 本机没有 python，跳过
        }

        let allow = amap(&[
            ("program", "python"),
            ("args", "[\"-c\",\"import socket;s=socket.socket();s.close();print('open')\"]"),
            ("net", "allow"),
        ]);
        if let Ok(v) = run(&dir, &allow) {
            assert_eq!(v.get("exit_code").and_then(|x| x.as_f64()), Some(0.0));
        }
    }

    #[test]
    fn timeout_kills_process() {
        let dir = tmpdir("timeout");
        let a = amap(&[
            ("program", "python"),
            ("args", "[\"-c\",\"import time;time.sleep(5)\"]"),
            ("timeout", "1"),
        ]);
        if let Ok(v) = run(&dir, &a) {
            assert_eq!(v.get("timed_out").and_then(|x| x.as_bool()), Some(true));
        }
    }
}
