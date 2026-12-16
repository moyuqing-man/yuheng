//! MCP 双向接入：
//! 1. 客户端：读 `.trae/mcp.json` / `config/mcp.json`，按 stdio 起 server，
//!    走 JSON-RPC（行分隔 JSON）做 initialize → tools/list → tools/call；
//! 2. 服务端：`yuheng mcp serve` 把本机工具注册表暴露成 MCP server，
//!    写/执行类工具默认拒绝，需要显式设 `YUHENG_MCP_ALLOW_WRITE=1`。
//!
//! 协议版本按 MCP 2024-11-05；不引第三方 crate，进程用 std 管道直连。

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::registry::{self, Safety};
use crate::tools::{self, ToolError};

const PROTOCOL: &str = "2024-11-05";
const CATALOG_REL: &str = "runs/mcp/catalog.json";

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn trunc(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    chars[..n].iter().collect::<String>() + "…"
}

/* ------------------------------ 配置 ------------------------------ */

#[derive(Clone, Debug)]
pub struct ServerSpec {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub read_only: Vec<String>,
    pub enabled: bool,
}

fn parse_servers(v: &Json, out: &mut HashMap<String, ServerSpec>) {
    let servers = match v.get("mcpServers").and_then(|x| x.as_obj()) {
        Some(s) => s,
        None => return,
    };
    for (name, spec) in servers {
        let command = spec.get("command").and_then(|x| x.as_str()).unwrap_or("");
        if command.trim().is_empty() {
            continue;
        }
        let args = spec
            .get("args")
            .and_then(|x| x.as_arr())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let env = spec
            .get("env")
            .and_then(|x| x.as_obj())
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| match v {
                        Json::Str(s) => Some((k.clone(), s.clone())),
                        Json::Num(n) => Some((k.clone(), format!("{}", n))),
                        Json::Bool(b) => Some((k.clone(), b.to_string())),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let read_only = spec
            .get("read_only")
            .and_then(|x| x.as_arr())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let enabled = spec.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
        out.insert(
            name.clone(),
            ServerSpec {
                name: name.clone(),
                command: command.to_string(),
                args,
                env,
                read_only,
                enabled,
            },
        );
    }
}

/// 先读 `.trae/mcp.json`，再用 `config/mcp.json` 覆盖同名 server；
/// 两个文件里的顶层 `mcpReadOnly`（server → 工具名数组）会合并进只读白名单。
pub fn load_servers(root: &Path) -> Vec<ServerSpec> {
    let mut map: HashMap<String, ServerSpec> = HashMap::new();
    let mut ro: HashMap<String, Vec<String>> = HashMap::new();
    for rel in [".trae/mcp.json", "config/mcp.json"] {
        let p = root.join(rel);
        if let Ok(text) = fs::read_to_string(&p) {
            if let Ok(v) = json::parse(text.trim_start_matches('\u{feff}')) {
                parse_servers(&v, &mut map);
                if let Some(Json::Obj(items)) = v.get("mcpReadOnly") {
                    for (server, list) in items {
                        let names: Vec<String> = list
                            .as_arr()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let slot = ro.entry(server.clone()).or_default();
                        for n in names {
                            if !slot.contains(&n) {
                                slot.push(n);
                            }
                        }
                    }
                }
            }
        }
    }
    for (name, names) in ro {
        if let Some(spec) = map.get_mut(&name) {
            for n in names {
                if !spec.read_only.contains(&n) {
                    spec.read_only.push(n);
                }
            }
        }
    }
    let mut out: Vec<ServerSpec> = map.into_values().filter(|s| s.enabled).collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/* ------------------------------ 客户端 ------------------------------ */

struct Client {
    name: String,
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Option<String>>,
    /// 子进程 stderr 的最近若干行：启动失败时直接带进错误信息，不再静默
    err_log: Arc<Mutex<Vec<String>>>,
    next_id: u64,
}

impl Client {
    fn connect(spec: &ServerSpec, root: &Path) -> Result<Client, ToolError> {
        let mut cmd = Command::new(&spec.command);
        cmd.args(&spec.args)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        // Python 子进程在管道里默认按本地代码页（GBK）写 stdout，
        // 中文描述会被按 UTF-8 解码的内核读成非法字节、误判成 EOF。
        // 这里统一给 Python 系 server 打开 UTF-8 模式（对非 Python 进程无副作用）。
        if spec.command.to_ascii_lowercase().contains("python")
            || spec.command.to_ascii_lowercase().ends_with("py.exe")
            || spec.command.eq_ignore_ascii_case("py")
        {
            cmd.env("PYTHONIOENCODING", "utf-8");
            cmd.env("PYTHONUTF8", "1");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().map_err(|e| {
            err(
                "mcp_spawn",
                format!("启动 MCP server「{}」失败（{}）：{}", spec.name, spec.command, e),
            )
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| err("mcp_spawn", "拿不到子进程 stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| err("mcp_spawn", "拿不到子进程 stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| err("mcp_spawn", "拿不到子进程 stderr"))?;
        let err_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let log = err_log.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut buf: Vec<u8> = Vec::new();
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf) {
                        Ok(0) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                            if line.is_empty() {
                                continue;
                            }
                            if let Ok(mut g) = log.lock() {
                                if g.len() >= 30 {
                                    g.remove(0);
                                }
                                g.push(line);
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf: Vec<u8> = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        // 按字节收、再做有损解码：任何非 UTF-8 输出都不会被误判成 EOF
                        let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                        if tx.send(Some(line)).is_err() {
                            return;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = tx.send(None);
        });
        Ok(Client { name: spec.name.clone(), child, stdin, rx, err_log, next_id: 0 })
    }

    fn send(&mut self, v: &Json) -> Result<(), ToolError> {
        let line = v.to_compact();
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| err("mcp_io", format!("{} 写入失败：{}", self.name, e)))
    }

    fn notify(&mut self, method: &str, params: Json) {
        let mut m = Json::obj();
        m.set("jsonrpc", Json::Str("2.0".into()));
        m.set("method", Json::Str(method.into()));
        m.set("params", params);
        let _ = self.send(&m);
    }

    fn request(&mut self, method: &str, params: Json, timeout: Duration) -> Result<Json, ToolError> {
        self.next_id += 1;
        let id = self.next_id;
        let mut m = Json::obj();
        m.set("jsonrpc", Json::Str("2.0".into()));
        m.set("id", Json::Num(id as f64));
        m.set("method", Json::Str(method.into()));
        m.set("params", params);
        self.send(&m)?;

        let deadline = Instant::now() + timeout;
        loop {
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                return Err(err(
                    "mcp_timeout",
                    format!("{} 的 {} 超过 {} 秒没回", self.name, method, timeout.as_secs()),
                ));
            }
            match self.rx.recv_timeout(remain) {
                Ok(Some(line)) => {
                    let text = line.trim();
                    if text.is_empty() {
                        continue;
                    }
                    let v = match json::parse(text) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    let rid = v.get("id").and_then(|x| x.as_f64());
                    if rid != Some(id as f64) {
                        continue;
                    }
                    if let Some(e) = v.get("error") {
                        let msg = e
                            .get("message")
                            .and_then(|x| x.as_str())
                            .unwrap_or("未知错误");
                        return Err(err("mcp", format!("{} {}：{}", self.name, method, msg)));
                    }
                    return v
                        .get("result")
                        .cloned()
                        .ok_or_else(|| err("mcp", format!("{} {} 没有 result", self.name, method)));
                }
                Ok(None) => {
                    // 不要用 wait() 死等：子进程可能已关 stdout 但还在等 stdin。
                    let code = self.child.try_wait().ok().flatten().and_then(|s| s.code());
                    let _ = self.child.kill();
                    let tail = self
                        .err_log
                        .lock()
                        .map(|g| g.join(" ⏎ "))
                        .unwrap_or_default();
                    return Err(err(
                        "mcp_exit",
                        format!(
                            "MCP server「{}」提前退出（exit={}）：{}",
                            self.name,
                            code.map(|c| c.to_string()).unwrap_or_else(|| "仍在运行".into()),
                            if tail.is_empty() { "stderr 为空".to_string() } else { tail }
                        ),
                    ));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(err("mcp_exit", format!("MCP server「{}」连接已断开", self.name)))
                }
            }
        }
    }

    fn initialize(&mut self) -> Result<Json, ToolError> {
        let mut p = Json::obj();
        p.set("protocolVersion", Json::Str(PROTOCOL.into()));
        p.set("capabilities", Json::obj());
        let mut ci = Json::obj();
        ci.set("name", Json::Str("yuheng-daemon".into()));
        ci.set("version", Json::Str(env!("CARGO_PKG_VERSION").into()));
        p.set("clientInfo", ci);
        let r = self.request("initialize", p, Duration::from_secs(25))?;
        self.notify("notifications/initialized", Json::obj());
        Ok(r)
    }

    fn list_tools(&mut self) -> Result<Vec<Json>, ToolError> {
        let r = self.request("tools/list", Json::obj(), Duration::from_secs(20))?;
        Ok(r.get("tools").and_then(|x| x.as_arr()).cloned().unwrap_or_default())
    }

    fn call_tool(&mut self, tool: &str, args: &Json) -> Result<Json, ToolError> {
        let mut p = Json::obj();
        p.set("name", Json::Str(tool.into()));
        p.set("arguments", args.clone());
        let r = self.request("tools/call", p, Duration::from_secs(180))?;
        if r.get("isError").and_then(|x| x.as_bool()).unwrap_or(false) {
            let text = content_text(&r);
            return Err(err(
                "mcp_tool",
                format!("{} 返回错误：{}", tool, trunc(&text, 400)),
            ));
        }
        Ok(r)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn content_text(result: &Json) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(arr) = result.get("content").and_then(|x| x.as_arr()) {
        for c in arr {
            if let Some(t) = c.get("text").and_then(|x| x.as_str()) {
                parts.push(t.to_string());
            }
        }
    }
    if parts.is_empty() {
        result.to_compact()
    } else {
        parts.join("\n")
    }
}

/* ------------------------------ 工具目录 ------------------------------ */

#[derive(Clone)]
pub struct Item {
    pub full: String,
    pub server: String,
    pub tool: String,
    pub description: String,
    pub input_schema: Json,
    pub read_only: bool,
}

fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn tool_read_only(spec: &ServerSpec, tool: &Json) -> bool {
    let name = tool.get("name").and_then(|x| x.as_str()).unwrap_or("");
    if spec.read_only.iter().any(|x| x == name) {
        return true;
    }
    if tool.get("readOnly").and_then(|x| x.as_bool()).unwrap_or(false) {
        return true;
    }
    tool.get("annotations")
        .and_then(|a| a.get("readOnlyHint"))
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
}

fn items_from_catalog(v: &Json, specs: &[ServerSpec]) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    if let Some(servers) = v.get("servers").and_then(|x| x.as_arr()) {
        for s in servers {
            if !s.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
                continue;
            }
            let sname = s.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let spec = specs.iter().find(|x| x.name == sname);
            if let Some(tools) = s.get("tools").and_then(|x| x.as_arr()) {
                for t in tools {
                    let tool = t.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    if tool.is_empty() {
                        continue;
                    }
                    out.push(Item {
                        full: format!("mcp__{}__{}", safe_name(sname), safe_name(tool)),
                        server: sname.to_string(),
                        tool: tool.to_string(),
                        description: t
                            .get("description")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string(),
                        input_schema: t
                            .get("inputSchema")
                            .cloned()
                            .unwrap_or_else(|| {
                                let mut o = Json::obj();
                                o.set("type", Json::Str("object".into()));
                                o.set("properties", Json::obj());
                                o
                            }),
                        read_only: spec.map(|sp| tool_read_only(sp, t)).unwrap_or(false),
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| a.full.cmp(&b.full));
    out
}

/// 连接所有已配置 server，取回工具清单并写入缓存；单个失败不影响其它。
pub fn refresh(root: &Path) -> Result<Json, ToolError> {
    let specs = load_servers(root);
    let mut rows: Vec<Json> = Vec::new();
    let mut total = 0usize;
    for spec in &specs {
        let mut o = Json::obj();
        o.set("name", Json::Str(spec.name.clone()));
        match Client::connect(spec, root).and_then(|mut c| {
            c.initialize()?;
            c.list_tools()
        }) {
            Ok(tools) => {
                total += tools.len();
                let rows: Vec<Json> = tools
                    .iter()
                    .map(|t| {
                        let mut r = Json::obj();
                        r.set(
                            "name",
                            Json::Str(t.get("name").and_then(|x| x.as_str()).unwrap_or("").into()),
                        );
                        r.set(
                            "description",
                            Json::Str(
                                t.get("description")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .into(),
                            ),
                        );
                        r.set(
                            "inputSchema",
                            t.get("inputSchema").cloned().unwrap_or_else(Json::obj),
                        );
                        r.set("readOnly", Json::Bool(tool_read_only(spec, t)));
                        r
                    })
                    .collect();
                o.set("ok", Json::Bool(true));
                o.set("count", Json::Num(rows.len() as f64));
                o.set("tools", Json::Arr(rows));
            }
            Err(e) => {
                o.set("ok", Json::Bool(false));
                o.set("count", Json::Num(0.0));
                o.set("error", Json::Str(trunc(&e.message, 400)));
                o.set("tools", Json::Arr(vec![]));
            }
        }
        rows.push(o);
    }

    let mut doc = Json::obj();
    doc.set("schema", Json::Str("yuheng/mcp-catalog@1".into()));
    doc.set("built_at", Json::Num(now_ts()));
    doc.set("servers", Json::Arr(rows.clone()));
    let p = root.join(CATALOG_REL);
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    fs::write(&p, doc.to_pretty()).map_err(|e| err("io", format!("写 MCP 目录失败: {}", e)))?;

    let mut out = Json::obj();
    out.set("built_at", Json::Num(now_ts()));
    out.set("servers", Json::Num(specs.len() as f64));
    out.set("tools", Json::Num(total as f64));
    out.set("detail", Json::Arr(rows));
    Ok(out)
}

fn read_catalog(root: &Path) -> Option<Json> {
    let p = root.join(CATALOG_REL);
    let text = fs::read_to_string(p).ok()?;
    json::parse(text.trim_start_matches('\u{feff}')).ok()
}

/// agent 一轮里用的连接池：只在真的调用 MCP 工具时才起进程。
pub struct Hub {
    root: PathBuf,
    specs: Vec<ServerSpec>,
    pub items: Vec<Item>,
    clients: HashMap<String, Client>,
}

impl Hub {
    pub fn from_cache(root: &Path) -> Hub {
        let specs = load_servers(root);
        let items = read_catalog(root)
            .map(|v| items_from_catalog(&v, &specs))
            .unwrap_or_default();
        Hub { root: root.to_path_buf(), specs, items, clients: HashMap::new() }
    }

    pub fn find(&self, full: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.full == full)
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// OpenAI tools 数组里的条目（供 agent 拼 schema）。
    pub fn schema_items(&self, lite: bool) -> Vec<Json> {
        let mut out = Vec::new();
        for it in &self.items {
            if lite && !it.read_only {
                continue;
            }
            let mut f = Json::obj();
            f.set("name", Json::Str(it.full.clone()));
            f.set(
                "description",
                Json::Str(format!(
                    "[MCP {}] {}{}",
                    it.server,
                    it.description,
                    if it.read_only { "（只读）" } else { "（需确认）" }
                )),
            );
            f.set("parameters", it.input_schema.clone());
            let mut wrap = Json::obj();
            wrap.set("type", Json::Str("function".into()));
            wrap.set("function", f);
            out.push(wrap);
        }
        out
    }

    fn client(&mut self, server: &str) -> Result<&mut Client, ToolError> {
        if !self.clients.contains_key(server) {
            let spec = self
                .specs
                .iter()
                .find(|s| s.name == server)
                .cloned()
                .ok_or_else(|| err("mcp", format!("没有配置 MCP server「{}」", server)))?;
            let mut c = Client::connect(&spec, &self.root)?;
            c.initialize()?;
            self.clients.insert(server.to_string(), c);
        }
        Ok(self.clients.get_mut(server).expect("刚插入"))
    }

    pub fn call(&mut self, full: &str, args: &Json) -> Result<Json, ToolError> {
        let (server, tool) = {
            let it = self
                .find(full)
                .ok_or_else(|| err("mcp", format!("MCP 工具不存在：{}", full)))?;
            (it.server.clone(), it.tool.clone())
        };
        let c = self.client(&server)?;
        let r = c.call_tool(&tool, args)?;
        let text = content_text(&r);
        let parsed = json::parse(&text).unwrap_or(Json::Str(trunc(&text, 20000)));
        let mut out = Json::obj();
        out.set("server", Json::Str(server));
        out.set("tool", Json::Str(tool));
        out.set("data", parsed);
        Ok(out)
    }
}

/* ------------------------------ 对外工具 ------------------------------ */

fn arg_bool(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        args.get(key).map(|s| s.as_str()),
        Some("1") | Some("true") | Some("yes")
    )
}

pub fn mcp_servers(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let force = arg_bool(args, "refresh");
    let catalog = read_catalog(root);
    let stale = catalog
        .as_ref()
        .and_then(|v| v.get("built_at").and_then(|x| x.as_f64()))
        .map(|t| now_ts() - t > 86400.0)
        .unwrap_or(true);
    let v = if force || stale {
        let r = refresh(root)?;
        read_catalog(root).unwrap_or(r)
    } else {
        catalog.unwrap_or_else(Json::obj)
    };
    let specs = load_servers(root);
    let mut out = Json::obj();
    out.set("configured", Json::Num(specs.len() as f64));
    out.set("config", Json::Str(".trae/mcp.json + config/mcp.json".into()));
    out.set(
        "built_at",
        Json::Num(v.get("built_at").and_then(|x| x.as_f64()).unwrap_or(0.0)),
    );
    if let Some(rows) = v.get("servers").and_then(|x| x.as_arr()) {
        let mut list: Vec<Json> = Vec::new();
        for s in rows {
            let mut o = Json::obj();
            o.set(
                "name",
                Json::Str(s.get("name").and_then(|x| x.as_str()).unwrap_or("").into()),
            );
            o.set("ok", Json::Bool(s.get("ok").and_then(|x| x.as_bool()).unwrap_or(false)));
            o.set(
                "tools",
                Json::Num(s.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0)),
            );
            if let Some(e) = s.get("error") {
                o.set("error", e.clone());
            }
            list.push(o);
        }
        out.set("servers", Json::Arr(list));
    } else {
        out.set("servers", Json::Arr(vec![]));
    }
    Ok(out)
}

pub fn mcp_tools(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let specs = load_servers(root);
    let catalog = read_catalog(root).unwrap_or_else(Json::obj);
    let items = items_from_catalog(&catalog, &specs);
    let rows: Vec<Json> = items
        .iter()
        .map(|i| {
            let mut o = Json::obj();
            o.set("name", Json::Str(i.full.clone()));
            o.set("server", Json::Str(i.server.clone()));
            o.set("tool", Json::Str(i.tool.clone()));
            o.set("description", Json::Str(i.description.clone()));
            o.set("read_only", Json::Bool(i.read_only));
            o
        })
        .collect();
    let mut out = Json::obj();
    out.set("count", Json::Num(rows.len() as f64));
    out.set(
        "built_at",
        Json::Num(catalog.get("built_at").and_then(|x| x.as_f64()).unwrap_or(0.0)),
    );
    out.set("tools", Json::Arr(rows));
    Ok(out)
}

pub fn mcp_call(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let server = args
        .get("server")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("arg", "缺少 server"))?;
    let tool = args
        .get("tool")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("arg", "缺少 tool"))?;
    let payload = args
        .get("args")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .and_then(|s| json::parse(s).ok())
        .unwrap_or_else(Json::obj);

    let mut hub = Hub::from_cache(root);
    let full = format!("mcp__{}__{}", safe_name(server), safe_name(tool));
    if hub.find(&full).is_none() {
        // 缓存里没有就现场发现一次
        refresh(root)?;
        hub = Hub::from_cache(root);
    }
    hub.call(&full, &payload)
}

/* ------------------------------ 服务端 ------------------------------ */

fn mcp_tool_list() -> Json {
    let mut arr: Vec<Json> = Vec::new();
    for t in registry::all() {
        if t.group == "agent" {
            continue;
        }
        let mut props = Json::obj();
        let mut req: Vec<Json> = Vec::new();
        for a in t.args {
            let mut p = Json::obj();
            p.set("type", Json::Str(match a.ty {
                "int" => "integer",
                "bool" => "boolean",
                "number" => "number",
                _ => "string",
            }.into()));
            p.set("description", Json::Str(a.desc.into()));
            props.set(a.name, p);
            if a.required {
                req.push(Json::Str(a.name.into()));
            }
        }
        let mut schema = Json::obj();
        schema.set("type", Json::Str("object".into()));
        schema.set("properties", props);
        schema.set("required", Json::Arr(req));

        let mut o = Json::obj();
        o.set("name", Json::Str(t.name.into()));
        o.set(
            "description",
            Json::Str(format!(
                "[{}] {}{}",
                t.safety.code(),
                t.summary,
                if t.safety == Safety::ReadOnly { "" } else { "（默认拒绝，需 YUHENG_MCP_ALLOW_WRITE=1）" }
            )),
        );
        o.set("inputSchema", schema);
        arr.push(o);
    }
    Json::Arr(arr)
}

fn json_to_args(v: &Json) -> HashMap<String, String> {
    let mut m = HashMap::new();
    if let Json::Obj(kv) = v {
        for (k, val) in kv {
            let s = match val {
                Json::Str(s) => s.clone(),
                Json::Bool(b) => b.to_string(),
                Json::Num(n) => {
                    if n.fract() == 0.0 {
                        format!("{}", *n as i64)
                    } else {
                        format!("{}", n)
                    }
                }
                Json::Null => String::new(),
                other => other.to_compact(),
            };
            m.insert(k.clone(), s);
        }
    }
    m
}

/// `yuheng mcp serve`：stdio MCP server。stdout 只写 JSON-RPC。
pub fn serve_stdio(root: &Path) -> Result<(), String> {
    let allow_write = crate::legacy::env_var("MCP_ALLOW_WRITE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        let msg = match json::parse(text) {
            Ok(v) => v,
            Err(_) => {
                if !write_msg(&mut out, &err_msg(&Json::Null, -32700.0, "Parse error".into())) {
                    break;
                }
                continue;
            }
        };
        let id = msg.get("id").cloned().unwrap_or(Json::Null);
        let method = msg.get("method").and_then(|x| x.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(Json::obj);

        match method {
            "initialize" => {
                let mut r = Json::obj();
                r.set("protocolVersion", Json::Str(PROTOCOL.into()));
                let mut caps = Json::obj();
                caps.set("tools", Json::obj());
                r.set("capabilities", caps);
                let mut info = Json::obj();
                info.set("name", Json::Str("yuheng-daemon".into()));
                info.set("version", Json::Str(env!("CARGO_PKG_VERSION").into()));
                r.set("serverInfo", info);
                if !write_msg(&mut out, &ok_msg(&id, r)) {
                    break;
                }
            }
            "ping" => {
                if !write_msg(&mut out, &ok_msg(&id, Json::obj())) {
                    break;
                }
            }
            "tools/list" => {
                let mut r = Json::obj();
                r.set("tools", mcp_tool_list());
                if !write_msg(&mut out, &ok_msg(&id, r)) {
                    break;
                }
            }
            "resources/list" | "prompts/list" => {
                if !write_msg(&mut out, &ok_msg(&id, Json::obj())) {
                    break;
                }
            }
            "tools/call" => {
                let name = params.get("name").and_then(|x| x.as_str()).unwrap_or("");
                let argv = params.get("arguments").cloned().unwrap_or_else(Json::obj);
                let mut result = Json::obj();
                match registry::find(name) {
                    None => {
                        result.set("content", Json::Arr(vec![text_content(&format!("未知工具：{}", name))]));
                        result.set("isError", Json::Bool(true));
                    }
                    Some(spec) if spec.safety != Safety::ReadOnly && !allow_write => {
                        result.set(
                            "content",
                            Json::Arr(vec![text_content(&format!(
                                "拒绝执行：{} 属于 {}。需要设 YUHENG_MCP_ALLOW_WRITE=1 再启动。",
                                name,
                                spec.safety.code()
                            ))]),
                        );
                        result.set("isError", Json::Bool(true));
                    }
                    Some(_) => {
                        let r = tools::call(root, name, &json_to_args(&argv));
                        let text = match &r {
                            Ok(v) => trunc(&v.to_compact(), 20000),
                            Err(e) => format!("调用失败（{}）：{}", e.code, e.message),
                        };
                        result.set("content", Json::Arr(vec![text_content(&text)]));
                        result.set("isError", Json::Bool(r.is_err()));
                    }
                }
                if !write_msg(&mut out, &ok_msg(&id, result)) {
                    break;
                }
            }
            m if m.starts_with("notifications/") => {}
            _ => {
                if !id.is_null()
                    && !write_msg(
                        &mut out,
                        &err_msg(&id, -32601.0, format!("Method not found: {}", method)),
                    )
                {
                    break;
                }
            }
        }
    }
    Ok(())
}

fn write_msg(out: &mut std::io::Stdout, v: &Json) -> bool {
    out.write_all(v.to_compact().as_bytes()).is_ok()
        && out.write_all(b"\n").is_ok()
        && out.flush().is_ok()
}

fn ok_msg(id: &Json, result: Json) -> Json {
    let mut o = Json::obj();
    o.set("jsonrpc", Json::Str("2.0".into()));
    o.set("id", id.clone());
    o.set("result", result);
    o
}

fn err_msg(id: &Json, code: f64, message: String) -> Json {
    let mut o = Json::obj();
    o.set("jsonrpc", Json::Str("2.0".into()));
    o.set("id", id.clone());
    let mut e = Json::obj();
    e.set("code", Json::Num(code));
    e.set("message", Json::Str(message));
    o.set("error", e);
    o
}

fn text_content(text: &str) -> Json {
    let mut c = Json::obj();
    c.set("type", Json::Str("text".into()));
    c.set("text", Json::Str(text.to_string()));
    c
}


#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> ServerSpec {
        ServerSpec {
            name: name.into(),
            command: "x".into(),
            args: vec![],
            env: vec![],
            read_only: vec![],
            enabled: true,
        }
    }

    #[test]
    fn parses_servers_from_mcp_json() {
        let v = json::parse(
            r#"{"mcpServers":{"designchain":{"command":"py","args":["-3.11","chain/mcp_server.py"],"read_only":["designchain_gates"]}}}"#,
        )
        .unwrap();
        let mut map = HashMap::new();
        parse_servers(&v, &mut map);
        let s = map.get("designchain").unwrap();
        assert_eq!(s.command, "py");
        assert_eq!(s.args.len(), 2);
        assert!(s.read_only.contains(&"designchain_gates".to_string()));
    }

    #[test]
    fn catalog_items_use_safe_names() {
        let v = json::parse(
            r#"{"servers":[{"name":"design chain","ok":true,"count":1,"tools":[{"name":"get.gates","description":"d","inputSchema":{"type":"object"},"readOnly":true}]}]}"#,
        )
        .unwrap();
        let items = items_from_catalog(&v, &[spec("design chain")]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].full, "mcp__design_chain__get_gates");
        assert!(items[0].read_only);
    }

    #[test]
    fn mcp_tool_list_excludes_agent_group() {
        let list = mcp_tool_list();
        let names: Vec<&str> = list
            .as_arr()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("name").and_then(|x| x.as_str()))
            .collect();
        assert!(names.contains(&"fs.read"));
        assert!(!names.iter().any(|n| n.starts_with("agent.")));
    }

    #[test]
    fn json_args_keep_numbers_as_text() {
        let v = json::parse(r#"{"k":6,"fast":true,"path":"a"}"#).unwrap();
        let m = json_to_args(&v);
        assert_eq!(m.get("k").map(|s| s.as_str()), Some("6"));
        assert_eq!(m.get("fast").map(|s| s.as_str()), Some("true"));
    }
}
