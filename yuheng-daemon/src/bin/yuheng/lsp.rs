//! 代码诊断（LSP + 编译器兜底，零第三方依赖）：`code.diagnostics`。
//!
//! 流程：
//! 1. Rust / Python：优先起本机 LSP（rust-analyzer / pylsp），按 JSON-RPC（Content-Length 分帧）
//!    完成 initialize → initialized → didOpen → 收 publishDiagnostics → shutdown；
//! 2. LSP 不在/超时/失败时自动兜底：Rust 用 `cargo check --message-format=json`，
//!    Python 用 `ast.parse`，JavaScript 用 `node --check`；
//! 3. 其他语言返回 supported=false 并说明，不编造诊断。
//!
//! 统一输出 {file,line,col,severity,message,source}，与编辑器「问题」面板同构。

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use yuheng_daemon::fsutil::safe_path;
use yuheng_daemon::json::{self, Json};

use crate::codeindex::lang_of;
use crate::tools::ToolError;

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
}

#[derive(Debug, Clone)]
struct Diag {
    file: String,
    line: usize,
    col: usize,
    severity: &'static str,
    message: String,
    source: String,
}

fn severity_name(n: i64) -> &'static str {
    match n {
        1 => "error",
        2 => "warning",
        3 => "info",
        _ => "hint",
    }
}

fn diag_json(d: &Diag) -> Json {
    let mut o = Json::obj();
    o.set("file", Json::Str(d.file.clone()));
    o.set("line", Json::Num(d.line as f64));
    o.set("col", Json::Num(d.col as f64));
    o.set("severity", Json::Str(d.severity.into()));
    o.set("message", Json::Str(d.message.clone()));
    o.set("source", Json::Str(d.source.clone()));
    o
}

fn normalize_path(p: &str) -> String {
    let s = p.replace('\\', "/");
    let t = s.strip_prefix("//?/").unwrap_or(s.as_str());
    t.to_ascii_lowercase()
}

/* ------------------------------ file URI ------------------------------ */

/// 本地路径 → LSP file URI（Windows 盘符 / 中文路径都做百分号编码）。
pub fn file_uri(path: &Path) -> String {
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut s = canon.to_string_lossy().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    }
    let mut out = String::from("file:///");
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.' | '~' | ':') {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

pub fn uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let raw = rest.strip_prefix("/").filter(|r| r.len() >= 2 && r.as_bytes()[1] == b':').unwrap_or(rest);
    // 上面：/C:/x → C:/x；Unix /home/x → /home/x
    let decoded = percent_decode(if raw.is_empty() { rest } else { raw })?;
    #[cfg(windows)]
    {
        Some(decoded.replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        Some(decoded)
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hi = (b[i + 1] as char).to_digit(16)?;
            let lo = (b[i + 2] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn lang_id(lang: &str) -> &'static str {
    match lang {
        "rust" => "rust",
        "python" => "python",
        "javascript" => "javascript",
        "typescript" => "typescript",
        "go" => "go",
        "c" => "c",
        "cpp" => "cpp",
        "java" => "java",
        "csharp" => "csharp",
        _ => "plaintext",
    }
}

/* ------------------------------ LSP 客户端 ------------------------------ */

struct LspConn {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Json>,
}

impl Drop for LspConn {
    fn drop(&mut self) {
        // 任何提前返回/超时路径都保证 LSP 子进程被回收，避免泄漏常驻进程。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl LspConn {
    fn send(&mut self, msg: &Json) -> Result<(), String> {
        let body = msg.to_compact();
        let frame = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        self.stdin
            .write_all(frame.as_bytes())
            .map_err(|e| format!("写 LSP 请求失败：{}", e))?;
        self.stdin.flush().map_err(|e| format!("flush 失败：{}", e))
    }

    /// 读下一条消息（带超时）。
    fn recv(&self, deadline: Instant) -> Option<Json> {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        self.rx.recv_timeout(deadline - now).ok()
    }

    /// 等待 id 匹配的响应，跳过其它通知/请求。
    fn wait_response(&self, id: i64, deadline: Instant) -> Option<Json> {
        while let Some(v) = self.recv(deadline) {
            let rid = v.get("id").and_then(|x| x.as_f64()).map(|x| x as i64);
            if rid == Some(id) {
                return Some(v);
            }
        }
        None
    }

    fn shutdown(mut self) {
        let _ = self.send(&{
            let mut m = Json::obj();
            m.set("jsonrpc", Json::Str("2.0".into()));
            m.set("id", Json::Num(99.0));
            m.set("method", Json::Str("shutdown".into()));
            m.set("params", Json::Null);
            m
        });
        let _ = self.send(&{
            let mut m = Json::obj();
            m.set("jsonrpc", Json::Str("2.0".into()));
            m.set("method", Json::Str("exit".into()));
            m
        });
        std::thread::sleep(Duration::from_millis(80));
    }
}

fn spawn_lsp(root: &Path, bin: &str) -> Option<LspConn> {
    let b = crate::envsetup::resolve(root, bin)?;
    let mut cmd = Command::new(&b.program);
    cmd.args(&b.args);
    if bin == "pylsp" {
        // 避免载入用户插件带来的噪音/延迟
        cmd.arg("--check-parent-process");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel::<Json>();
    std::thread::spawn(move || {
        let mut rd = BufReader::new(stdout);
        loop {
            let mut len: Option<usize> = None;
            loop {
                let mut line = String::new();
                match rd.read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                let t = line.trim_end_matches(['\r', '\n']);
                if t.is_empty() {
                    break;
                }
                if let Some(rest) = t.strip_prefix("Content-Length:") {
                    len = rest.trim().parse::<usize>().ok();
                }
            }
            let n = match len {
                Some(n) if n <= 32 * 1024 * 1024 => n,
                _ => continue,
            };
            let mut buf = vec![0u8; n];
            if rd.read_exact(&mut buf).is_err() {
                return;
            }
            if let Ok(v) = json::parse(&String::from_utf8_lossy(&buf)) {
                if tx.send(v).is_err() {
                    return;
                }
            }
        }
    });
    Some(LspConn { child, stdin, rx })
}

fn diag_from_lsp_item(item: &Json, source: &str) -> Option<Diag> {
    let msg = item.get("message").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if msg.is_empty() {
        return None;
    }
    let sev = item.get("severity").and_then(|x| x.as_f64()).unwrap_or(1.0) as i64;
    let range = item.get("range");
    let line0 = range
        .and_then(|r| r.get("start"))
        .and_then(|s| s.get("line"))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0) as usize;
    let col0 = range
        .and_then(|r| r.get("start"))
        .and_then(|s| s.get("character"))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0) as usize;
    Some(Diag {
        file: String::new(),
        line: line0 + 1,
        col: col0 + 1,
        severity: severity_name(sev),
        message: msg,
        source: item
            .get("source")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| source.to_string()),
    })
}

/// 起 LSP 对单个文件做诊断，返回 (backend, diagnostics)。失败/超时返回 Err 供上层兜底。
fn lsp_diagnostics(
    bin: &str,
    root: &Path,
    file: &Path,
    lang: &str,
    wait: Duration,
) -> Result<Vec<Diag>, String> {
    let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let canon_file = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
    let text = fs::read(&canon_file)
        .map_err(|e| format!("读文件失败：{}", e))
        .and_then(|b| String::from_utf8(b).map_err(|_| "文件不是 UTF-8，无法送 LSP".to_string()))?;
    let mut conn = spawn_lsp(root, bin).ok_or_else(|| format!("未找到 {}", bin))?;
    let deadline = Instant::now() + wait;

    // initialize
    let mut init = Json::obj();
    init.set("jsonrpc", Json::Str("2.0".into()));
    init.set("id", Json::Num(1.0));
    init.set("method", Json::Str("initialize".into()));
    let mut params = Json::obj();
    params.set("processId", Json::Null);
    params.set("rootUri", Json::Str(file_uri(&canon_root)));
    let mut caps = Json::obj();
    let mut td = Json::obj();
    let mut pd = Json::obj();
    pd.set("relatedInformation", Json::Bool(false));
    td.set("publishDiagnostics", pd);
    caps.set("textDocument", td);
    params.set("capabilities", caps);
    let mut wf = Json::obj();
    wf.set("uri", Json::Str(file_uri(&canon_root)));
    wf.set("name", Json::Str("root".into()));
    params.set("workspaceFolders", Json::Arr(vec![wf]));
    init.set("params", params);
    conn.send(&init)?;
    conn.wait_response(1, deadline)
        .ok_or_else(|| "initialize 超时或失败".to_string())?;

    // initialized
    let mut inited = Json::obj();
    inited.set("jsonrpc", Json::Str("2.0".into()));
    inited.set("method", Json::Str("initialized".into()));
    inited.set("params", Json::obj());
    conn.send(&inited)?;

    // didOpen
    let uri = file_uri(&canon_file);
    let mut did_open = Json::obj();
    did_open.set("jsonrpc", Json::Str("2.0".into()));
    did_open.set("method", Json::Str("textDocument/didOpen".into()));
    let mut dop = Json::obj();
    let mut doc = Json::obj();
    doc.set("uri", Json::Str(uri.clone()));
    doc.set("languageId", Json::Str(lang_id(lang).into()));
    doc.set("version", Json::Num(1.0));
    doc.set("text", Json::Str(text));
    dop.set("textDocument", doc);
    did_open.set("params", dop);
    conn.send(&did_open)?;

    // 收 publishDiagnostics：拿到属于该文件的更新后，再静默收集一小段时间（LSP 可能分批推送）
    let target = normalize_path(&canon_file.to_string_lossy());
    let mut got = false;
    let mut latest: Vec<Json> = Vec::new();
    let quiet = Duration::from_millis(1200);
    let mut quiet_until: Option<Instant> = None;
    loop {
        let now = Instant::now();
        let stop_at = match quiet_until {
            Some(t) if t < deadline => t,
            _ => deadline,
        };
        if now >= stop_at {
            break;
        }
        let Some(v) = conn.recv(stop_at) else { break };
        let method = v.get("method").and_then(|x| x.as_str()).unwrap_or("");
        if method == "textDocument/publishDiagnostics" {
            if let Some(p) = v.get("params") {
                let u = p.get("uri").and_then(|x| x.as_str()).unwrap_or("");
                let same = uri_to_path(u)
                    .map(|path| normalize_path(&path) == target)
                    .unwrap_or(false);
                if same {
                    got = true;
                    latest = p
                        .get("diagnostics")
                        .and_then(|x| x.as_arr())
                        .cloned()
                        .unwrap_or_default();
                    quiet_until = Some(std::cmp::min(deadline, Instant::now() + quiet));
                }
            }
        }
    }
    conn.shutdown();
    if !got {
        return Err(format!("{} 在 {:?} 内没有返回诊断", bin, wait));
    }
    let source = if bin.contains("rust-analyzer") { "rust-analyzer" } else { bin };
    let mut out: Vec<Diag> = Vec::new();
    let rel = canon_file
        .strip_prefix(&canon_root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| canon_file.to_string_lossy().to_string());
    for item in &latest {
        if let Some(mut d) = diag_from_lsp_item(item, source) {
            d.file = rel.clone();
            if !out.iter().any(|x| x.line == d.line && x.col == d.col && x.message == d.message) {
                out.push(d);
            }
        }
    }
    Ok(out)
}

/* ------------------------------ 进程工具（临时文件避免管道阻塞） ------------------------------ */

pub(crate) fn run_capture(cmd: &mut Command, timeout: Duration) -> Result<(i32, String, String, bool), String> {
    let tag = format!(
        "yuheng-diag-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let dir = std::env::temp_dir();
    let out_p = dir.join(format!("{}.out", tag));
    let err_p = dir.join(format!("{}.err", tag));
    let out_f = fs::File::create(&out_p).map_err(|e| format!("建临时文件失败：{}", e))?;
    let err_f = fs::File::create(&err_p).map_err(|e| format!("建临时文件失败：{}", e))?;
    let mut child = cmd
        .stdout(Stdio::from(out_f))
        .stderr(Stdio::from(err_f))
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动进程失败：{}", e))?;
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_tree(&mut child);
                    timed_out = true;
                    break child.wait().map_err(|e| format!("等待进程失败：{}", e))?;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("等待进程失败：{}", e)),
        }
    };
    let stdout = fs::read_to_string(&out_p).unwrap_or_default();
    let stderr = fs::read_to_string(&err_p).unwrap_or_default();
    let _ = fs::remove_file(&out_p);
    let _ = fs::remove_file(&err_p);
    Ok((status.code().unwrap_or(-1), stdout, stderr, timed_out))
}

/// 超时杀进程树：cargo check/test 会派生 rustc / 测试子进程，只杀父进程会留孤儿。
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let pid = child.id().to_string();
        let _ = Command::new("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/* ------------------------------ 兜底：编译器 / 语法检查 ------------------------------ */

fn find_cargo_manifest(root: &Path, target: &Path) -> Option<PathBuf> {
    let start = if target.is_dir() {
        target.to_path_buf()
    } else {
        target.parent()?.to_path_buf()
    };
    let mut cur: Option<&Path> = Some(&start);
    let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    while let Some(d) = cur {
        if d.join("Cargo.toml").is_file() {
            return Some(d.to_path_buf());
        }
        if d.canonicalize().map(|x| x == canon_root).unwrap_or(false) {
            break;
        }
        cur = d.parent();
    }
    None
}

fn cargo_check(root: &Path, target: &Path, limit: usize, timeout: Duration) -> Result<Vec<Diag>, String> {
    let manifest_dir = find_cargo_manifest(root, target).ok_or_else(|| "找不到 Cargo.toml".to_string())?;
    let mut cmd = crate::envsetup::command(root, "cargo");
    cmd.args(["check", "--message-format=json", "--quiet"]);
    cmd.current_dir(&manifest_dir);
    let (_, stdout, stderr, timed_out) =
        run_capture(&mut cmd, timeout).map_err(|e| format!("cargo 不可用：{}（可运行 env.setup 检查）", e))?;
    if timed_out {
        return Err(format!("cargo check 超过 {}s 被终止", timeout.as_secs()));
    }
    let target_canon = target.canonicalize().unwrap_or_else(|_| target.to_path_buf());
    let scope_is_file = target.is_file();
    let mut out: Vec<Diag> = Vec::new();
    for line in stdout.lines() {
        let Ok(v) = json::parse(line) else { continue };
        if v.get("reason").and_then(|x| x.as_str()) != Some("compiler-message") {
            continue;
        }
        let msg = match v.get("message") {
            Some(m) => m,
            None => continue,
        };
        let level = msg.get("level").and_then(|x| x.as_str()).unwrap_or("error");
        if level == "failure-note" || level == "note" && msg.get("message").and_then(|x| x.as_str()).unwrap_or("").is_empty() {
            continue;
        }
        let text = msg.get("message").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if text.is_empty() {
            continue;
        }
        let spans = msg.get("spans").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
        let mut chosen: Option<(&Json, bool)> = None;
        for sp in &spans {
            let primary = sp.get("is_primary").and_then(|x| x.as_bool()).unwrap_or(false);
            let fname = sp.get("file_name").and_then(|x| x.as_str()).unwrap_or("");
            if fname.is_empty() {
                continue;
            }
            let abs = {
                let p = Path::new(fname);
                let joined = if p.is_absolute() { p.to_path_buf() } else { manifest_dir.join(p) };
                joined.canonicalize().unwrap_or(joined)
            };
            let in_scope = if scope_is_file {
                normalize_path(&abs.to_string_lossy()) == normalize_path(&target_canon.to_string_lossy())
            } else {
                normalize_path(&abs.to_string_lossy()).starts_with(&normalize_path(&target_canon.to_string_lossy()))
            };
            if !in_scope {
                continue;
            }
            chosen = Some((sp, primary));
            if primary {
                break;
            }
        }
        let Some((sp, _)) = chosen else { continue };
        let fname = sp.get("file_name").and_then(|x| x.as_str()).unwrap_or("");
        let abs = {
            let p = Path::new(fname);
            let joined = if p.is_absolute() { p.to_path_buf() } else { manifest_dir.join(p) };
            joined.canonicalize().unwrap_or(joined)
        };
        let rel = abs
            .strip_prefix(root.canonicalize().unwrap_or_else(|_| root.to_path_buf()))
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| abs.to_string_lossy().to_string());
        let d = Diag {
            file: rel,
            line: sp.get("line_start").and_then(|x| x.as_f64()).unwrap_or(1.0) as usize,
            col: sp.get("column_start").and_then(|x| x.as_f64()).unwrap_or(1.0) as usize,
            severity: if level == "error" { "error" } else { "warning" },
            message: text,
            source: msg
                .get("code")
                .and_then(|c| c.get("code").or_else(|| c.as_str().map(|_| c)))
                .and_then(|c| c.as_str())
                .map(|s| format!("rustc[{}]", s))
                .unwrap_or_else(|| "rustc".into()),
        };
        if !out.iter().any(|x| x.file == d.file && x.line == d.line && x.col == d.col && x.message == d.message) {
            out.push(d);
        }
        if out.len() >= limit * 2 {
            break;
        }
    }
    if out.is_empty() && !stderr.trim().is_empty() {
        return Err(stderr.trim().chars().take(300).collect());
    }
    Ok(out)
}

fn python_syntax_diagnostics(
    root: &Path,
    file: &Path,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<Diag>, String> {
    let script = "import ast,sys,json\ntry:\n    ast.parse(open(sys.argv[1],encoding='utf-8').read())\n    print('[]')\nexcept SyntaxError as e:\n    print(json.dumps([{'line': e.lineno or 1, 'col': (e.offset or 1), 'msg': e.msg or str(e)}], ensure_ascii=False))\n";
    let mut cmd = crate::envsetup::command(root, "python");
    cmd.arg("-c").arg(script).arg(file);
    let (_, stdout, stderr, timed_out) = run_capture(&mut cmd, timeout)
        .map_err(|e| format!("python 不可用：{}（可运行 env.setup 自动配置）", e))?;
    if timed_out {
        return Err("python ast 检查超时".into());
    }
    let Ok(v) = json::parse(stdout.trim()) else {
        return Err(format!("python 输出无法解析：{}", stderr.trim().chars().take(200).collect::<String>()));
    };
    let mut out: Vec<Diag> = Vec::new();
    for it in v.as_arr().cloned().unwrap_or_default().into_iter().take(limit) {
        out.push(Diag {
            file: String::new(),
            line: it.get("line").and_then(|x| x.as_f64()).unwrap_or(1.0) as usize,
            col: it.get("col").and_then(|x| x.as_f64()).unwrap_or(1.0) as usize,
            severity: "error",
            message: it.get("msg").and_then(|x| x.as_str()).unwrap_or("语法错误").to_string(),
            source: "python-ast".into(),
        });
    }
    Ok(out)
}

fn node_check_diagnostics(root: &Path, file: &Path, timeout: Duration) -> Result<Vec<Diag>, String> {
    let mut cmd = crate::envsetup::command(root, "node");
    cmd.arg("--check").arg(file);
    let (code, _stdout, stderr, timed_out) = run_capture(&mut cmd, timeout)
        .map_err(|e| format!("node 不可用：{}（可运行 env.setup 检查）", e))?;
    if timed_out {
        return Err("node --check 超时".into());
    }
    if code == 0 {
        return Ok(Vec::new());
    }
    let mut line = 1usize;
    let mut msg = String::new();
    for l in stderr.lines() {
        let t = l.trim();
        if t.is_empty() {
            continue;
        }
        // 形如 `C:\path\a.js:3` 的行给出行号
        if let Some((_, after)) = t.rsplit_once(':') {
            if let Ok(n) = after.trim().parse::<usize>() {
                line = n;
                continue;
            }
        }
        if t.contains("Error") {
            msg = t.to_string();
            break;
        }
        if msg.is_empty() {
            msg = t.to_string();
        }
    }
    Ok(vec![Diag {
        file: String::new(),
        line,
        col: 1,
        severity: "error",
        message: if msg.is_empty() { "JavaScript 语法错误".into() } else { msg },
        source: "node-check".into(),
    }])
}

/* ------------------------------ 工具入口 ------------------------------ */

pub fn code_diagnostics(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let started = Instant::now();
    let rel = arg(args, "path").unwrap_or(".");
    let p = safe_path(root, rel)?;
    let limit = args
        .get("limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(30)
        .clamp(1, 200);
    let timeout = Duration::from_millis(
        args.get("timeout_ms")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(45_000)
            .clamp(3_000, 300_000),
    );
    let is_file = p.is_file();
    let lang = if is_file {
        lang_of(rel).unwrap_or("")
    } else {
        // 目录：仅 Rust（Cargo 工程）支持 cargo check
        if p.join("Cargo.toml").is_file() || root.join("Cargo.toml").is_file() {
            "rust"
        } else {
            ""
        }
    };
    if lang.is_empty() {
        let mut o = Json::obj();
        o.set("ok", Json::Bool(true));
        o.set("supported", Json::Bool(false));
        o.set("path", Json::Str(rel.to_string()));
        o.set("diagnostics", Json::Arr(Vec::new()));
        o.set(
            "note",
            Json::Str(format!(
                "暂不支持对该目标做静态诊断（{}）：给单个源码文件（.rs/.py/.js）或 Rust 工程目录",
                rel
            )),
        );
        return Ok(o);
    }

    let mut backend = String::new();
    let mut diags: Vec<Diag> = Vec::new();
    let mut note = String::new();
    // LSP 冷启动较慢（本机实测 pylsp 首次 initialize 约 10s、诊断再 5–10s），
    // 把整段 timeout 都给 LSP；拿不到响应再走快速本地兜底。
    let lsp_wait = std::cmp::min(timeout, Duration::from_millis(60_000));
    match lang {
        "rust" => {
            if is_file {
                if let Ok(ds) = lsp_diagnostics("rust-analyzer", root, &p, "rust", lsp_wait) {
                    backend = "lsp:rust-analyzer".into();
                    diags = ds;
                }
            }
            if backend.is_empty() {
                match cargo_check(root, &p, limit, timeout) {
                    Ok(ds) => {
                        backend = "cargo-check".into();
                        diags = ds;
                        note = "rust-analyzer 未返回，已用 cargo check 兜底".into();
                    }
                    Err(e) => {
                        backend = "none".into();
                        note = format!("rust-analyzer 与 cargo check 都不可用：{}", e);
                    }
                }
            }
        }
        "python" => {
            // 先用 python ast 做毫秒级语法快检：有语法错就直接返回（错误级别确定、不必等 LSP 冷启动）；
            // 语法干净时才起 pylsp 补充语义/lint 诊断（本机冷启动约 15–30s，所以放在快检之后）。
            let mut fast_ok = false;
            if is_file {
                match python_syntax_diagnostics(root, &p, limit, timeout) {
                    Ok(ds) if !ds.is_empty() => {
                        backend = "python-ast".into();
                        diags = ds;
                        note = "python ast 语法快检发现语法错误，未再等待 LSP".into();
                    }
                    Ok(_) => {
                        fast_ok = true;
                        if let Ok(ds) = lsp_diagnostics("pylsp", root, &p, "python", lsp_wait) {
                            backend = "lsp:pylsp".into();
                            diags = ds;
                        }
                    }
                    Err(_) => {
                        if let Ok(ds) = lsp_diagnostics("pylsp", root, &p, "python", lsp_wait) {
                            backend = "lsp:pylsp".into();
                            diags = ds;
                        }
                    }
                }
            }
            if backend.is_empty() {
                if fast_ok {
                    backend = "python-ast".into();
                    diags = Vec::new();
                    note = "pylsp 未返回，python ast 语法快检通过（未发现语法错误）".into();
                } else {
                    match python_syntax_diagnostics(root, &p, limit, timeout) {
                        Ok(ds) => {
                            backend = "python-ast".into();
                            diags = ds;
                            note = "pylsp 未返回，已用 python ast 兜底".into();
                        }
                        Err(e) => {
                            backend = "none".into();
                            note = format!("pylsp 与 python 都不可用：{}", e);
                        }
                    }
                }
            }
        }
        "javascript" => {
            if is_file {
                match node_check_diagnostics(root, &p, timeout) {
                    Ok(ds) => {
                        backend = "node-check".into();
                        diags = ds;
                        note = "JavaScript 用 node --check 做语法诊断".into();
                    }
                    Err(e) => {
                        backend = "none".into();
                        note = format!("node --check 不可用：{}", e);
                    }
                }
            }
        }
        _ => {}
    }

    let file_rel = if is_file {
        rel.replace('\\', "/")
    } else {
        String::new()
    };
    for d in &mut diags {
        if d.file.is_empty() && is_file {
            d.file = file_rel.clone();
        }
    }
    let total = diags.len();
    let truncated = total > limit;
    diags.truncate(limit);
    let errors = diags.iter().filter(|d| d.severity == "error").count();
    let warnings = diags.iter().filter(|d| d.severity == "warning").count();

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("supported", Json::Bool(backend != "none"));
    out.set("path", Json::Str(rel.to_string()));
    out.set("lang", Json::Str(lang.into()));
    out.set("backend", Json::Str(backend));
    out.set("count", Json::Num(diags.len() as f64));
    out.set("total", Json::Num(total as f64));
    out.set("errors", Json::Num(errors as f64));
    out.set("warnings", Json::Num(warnings as f64));
    out.set("truncated", Json::Bool(truncated));
    out.set("elapsed_ms", Json::Num(started.elapsed().as_millis() as f64));
    out.set(
        "diagnostics",
        Json::Arr(diags.iter().map(diag_json).collect()),
    );
    if !note.is_empty() {
        out.set("note", Json::Str(note));
    }
    Ok(out)
}

/* ------------------------------ 编辑后自动快检 ------------------------------ */

fn qd_result(
    rel: &str,
    started: Instant,
    checked: bool,
    skipped: bool,
    backend: &str,
    ds: Vec<Diag>,
    note: &str,
) -> Json {
    let errors = ds.iter().filter(|d| d.severity == "error").count();
    let warnings = ds.iter().filter(|d| d.severity == "warning").count();
    let mut out = Json::obj();
    out.set("checked", Json::Bool(checked));
    out.set("skipped", Json::Bool(skipped));
    out.set("file", Json::Str(rel.to_string()));
    out.set("backend", Json::Str(backend.into()));
    out.set("errors", Json::Num(errors as f64));
    out.set("warnings", Json::Num(warnings as f64));
    out.set("count", Json::Num(ds.len() as f64));
    out.set("elapsed_ms", Json::Num(started.elapsed().as_millis() as f64));
    out.set("diagnostics", Json::Arr(ds.iter().map(diag_json).collect()));
    if !note.is_empty() {
        out.set("note", Json::Str(note.into()));
    }
    out
}

/// 编辑后快检（`quick_diagnostics`）：只做毫秒级的语法/编译检查，不等 LSP 冷启动。
/// - Rust：`cargo check`（仅 Cargo 工程内；不在工程内 / 超时标记 skipped / checked=false）
/// - Python：`python ast` 语法检查
/// - JavaScript（.js/.mjs/.cjs）：`node --check`
/// - 其它语言、JSX/TS：skipped=true，交给手动 `code.diagnostics`
///
/// 返回 `{checked,skipped,file,backend,errors,warnings,count,diagnostics,elapsed_ms,note?}`。
pub fn quick_diagnostics(root: &Path, rel: &str, timeout_ms: u64) -> Json {
    let started = Instant::now();
    let rel_norm = rel.trim().replace('\\', "/");
    let budget = Duration::from_millis(timeout_ms.clamp(1_000, 120_000));
    let lang = match lang_of(&rel_norm) {
        Some(l) => l,
        None => {
            return qd_result(&rel_norm, started, false, true, "", Vec::new(), "非源码文件，跳过自动诊断")
        }
    };
    let p = match safe_path(root, &rel_norm) {
        Ok(p) if p.is_file() => p,
        Ok(_) => {
            return qd_result(&rel_norm, started, false, true, "", Vec::new(), "目标不是文件，跳过自动诊断")
        }
        Err(e) => {
            return qd_result(
                &rel_norm,
                started,
                false,
                true,
                "",
                Vec::new(),
                &format!("路径不可访问：{}", e.message),
            )
        }
    };
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (backend, res): (&str, Result<Vec<Diag>, String>) = match lang {
        "python" => ("python-ast", python_syntax_diagnostics(root, &p, 20, budget)),
        "javascript" if matches!(ext.as_str(), "js" | "mjs" | "cjs") => {
            ("node-check", node_check_diagnostics(root, &p, budget))
        }
        "javascript" | "typescript" => {
            return qd_result(
                &rel_norm,
                started,
                false,
                true,
                "",
                Vec::new(),
                "JSX/TS 暂未纳入自动快检，可用 code.diagnostics 手动检查",
            )
        }
        "rust" => {
            if find_cargo_manifest(root, &p).is_none() {
                return qd_result(
                    &rel_norm,
                    started,
                    false,
                    true,
                    "cargo-check",
                    Vec::new(),
                    "不在 Cargo 工程内，跳过自动诊断",
                );
            }
            ("cargo-check", cargo_check(root, &p, 20, budget))
        }
        _ => {
            return qd_result(
                &rel_norm,
                started,
                false,
                true,
                "",
                Vec::new(),
                "该语言暂不支持自动快检，可用 code.diagnostics 手动检查",
            )
        }
    };
    match res {
        Ok(mut ds) => {
            for d in &mut ds {
                if d.file.is_empty() {
                    d.file = rel_norm.clone();
                }
            }
            qd_result(&rel_norm, started, true, false, backend, ds, "")
        }
        Err(e) => qd_result(
            &rel_norm,
            started,
            false,
            false,
            backend,
            Vec::new(),
            &format!("自动诊断未能完成：{}", e),
        ),
    }
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "yuheng-lsp-{}-{}-{}",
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
    fn uri_roundtrip_encodes_non_ascii() {
        let root = tmp_root("uri");
        let f = root.join("中文 文件.rs");
        fs::write(&f, "fn main() {}\n").unwrap();
        let uri = file_uri(&f);
        assert!(uri.starts_with("file:///"), "uri={}", uri);
        assert!(uri.contains('%'), "应编码中文/空格：{}", uri);
        assert!(!uri.contains('\\'));
        let back = uri_to_path(&uri).unwrap();
        assert_eq!(
            normalize_path(&back),
            normalize_path(&f.canonicalize().unwrap().to_string_lossy())
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn severity_and_diag_json_shape() {
        assert_eq!(severity_name(1), "error");
        assert_eq!(severity_name(2), "warning");
        assert_eq!(severity_name(3), "info");
        assert_eq!(severity_name(99), "hint");
        let d = Diag {
            file: "src/a.rs".into(),
            line: 3,
            col: 5,
            severity: "error",
            message: "发生了错误".into(),
            source: "rustc".into(),
        };
        let j = diag_json(&d);
        let keys: Vec<String> = match &j {
            Json::Obj(kv) => kv.iter().map(|(k, _)| k.clone()).collect(),
            _ => Vec::new(),
        };
        for k in ["file", "line", "col", "severity", "message", "source"] {
            assert!(keys.contains(&k.to_string()), "缺字段 {}", k);
        }
    }

    #[test]
    fn python_syntax_fallback_reports_error_line() {
        if Command::new("python").arg("--version").output().is_err() {
            return;
        }
        let root = tmp_root("py");
        fs::write(root.join("bad.py"), "def ok():\n    pass\n\nprint('x'\n").unwrap();
        fs::write(root.join("good.py"), "print('x')\n").unwrap();
        // 单测只验证兜底链路（pylsp 冷启动偏慢时给它 3s 预算，不足则自动降级到 python ast）
        let bad = code_diagnostics(&root, &amap(&[("path", "bad.py"), ("timeout_ms", "3000")])).unwrap();
        assert_eq!(bad.get("ok").and_then(|x| x.as_bool()), Some(true));
        let diags = bad.get("diagnostics").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
        // 有 pylsp 时走 LSP，没有时走 python-ast；两种情况都必须报出语法错
        assert!(!diags.is_empty(), "应报语法错误：{}", bad.to_compact());
        let first = &diags[0];
        assert_eq!(first.get("severity").and_then(|x| x.as_str()), Some("error"));
        assert!(first.get("line").and_then(|x| x.as_f64()).unwrap_or(0.0) >= 3.0, "行号应指向出错处");
        let good = code_diagnostics(&root, &amap(&[("path", "good.py"), ("timeout_ms", "3000")])).unwrap();
        let gd = good.get("diagnostics").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
        assert!(gd.is_empty(), "正常文件不应报错：{}", good.to_compact());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn node_check_fallback_and_unsupported_targets() {
        if Command::new("node").arg("--version").output().is_err() {
            return;
        }
        let root = tmp_root("node");
        fs::write(root.join("bad.js"), "function x( {\n").unwrap();
        fs::write(root.join("good.js"), "const x = 1;\n").unwrap();
        let bad = code_diagnostics(&root, &amap(&[("path", "bad.js")])).unwrap();
        let diags = bad.get("diagnostics").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
        assert!(!diags.is_empty(), "应报 JS 语法错误：{}", bad.to_compact());
        let good = code_diagnostics(&root, &amap(&[("path", "good.js")])).unwrap();
        assert!(good.get("diagnostics").and_then(|x| x.as_arr()).unwrap().is_empty());

        // 文本文件/空目录：supported=false，不编造诊断
        fs::write(root.join("notes.md"), "# hi\n").unwrap();
        let md = code_diagnostics(&root, &amap(&[("path", "notes.md")])).unwrap();
        assert_eq!(md.get("supported").and_then(|x| x.as_bool()), Some(false));
        assert!(md.get("diagnostics").and_then(|x| x.as_arr()).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn quick_diagnostics_covers_python_js_and_skips_non_source() {
        if Command::new("python").arg("--version").output().is_err() {
            return;
        }
        let root = tmp_root("quick");
        fs::write(root.join("bad.py"), "def f(:\n    pass\n").unwrap();
        fs::write(root.join("good.py"), "print('ok')\n").unwrap();
        fs::write(root.join("bad.js"), "function x( {\n").unwrap();
        fs::write(root.join("notes.md"), "# hi\n").unwrap();
        fs::write(root.join("app.tsx"), "const x: number = 1;\n").unwrap();
        fs::write(root.join("solo.rs"), "fn main() {}\n").unwrap();

        let py_bad = quick_diagnostics(&root, "bad.py", 5000);
        assert_eq!(py_bad.get("checked").and_then(|x| x.as_bool()), Some(true), "{}", py_bad.to_compact());
        assert_eq!(py_bad.get("skipped").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(py_bad.get("backend").and_then(|x| x.as_str()), Some("python-ast"));
        assert!(py_bad.get("errors").and_then(|x| x.as_f64()).unwrap() >= 1.0);
        let first = &py_bad.get("diagnostics").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(first.get("file").and_then(|x| x.as_str()), Some("bad.py"));
        assert_eq!(first.get("severity").and_then(|x| x.as_str()), Some("error"));

        let py_good = quick_diagnostics(&root, "good.py", 5000);
        assert_eq!(py_good.get("checked").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(py_good.get("errors").and_then(|x| x.as_f64()), Some(0.0));

        if Command::new("node").arg("--version").output().is_ok() {
            let js = quick_diagnostics(&root, "bad.js", 5000);
            assert_eq!(js.get("checked").and_then(|x| x.as_bool()), Some(true), "{}", js.to_compact());
            assert!(js.get("errors").and_then(|x| x.as_f64()).unwrap() >= 1.0);
        }

        // 非源码 / JSX / 非 Cargo 工程的 .rs：跳过快检，不算错误
        for rel in ["notes.md", "app.tsx", "solo.rs"] {
            let r = quick_diagnostics(&root, rel, 5000);
            assert_eq!(
                r.get("skipped").and_then(|x| x.as_bool()),
                Some(true),
                "{} 应标 skipped：{}",
                rel,
                r.to_compact()
            );
            assert_eq!(r.get("checked").and_then(|x| x.as_bool()), Some(false));
        }
        // 路径越界：按 skipped 返回，不读取项目外文件
        let t = quick_diagnostics(&root, "../outside.py", 5000);
        assert_eq!(t.get("checked").and_then(|x| x.as_bool()), Some(false));
        let _ = fs::remove_dir_all(&root);
    }
}
