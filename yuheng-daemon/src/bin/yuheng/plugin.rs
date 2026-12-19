//! 插件协议（git 风格）：内核不认识任何领域工具，只按约定找 `yuheng-*.exe`。
//!
//! 约定：
//! - `<exe> describe` → 打印一段 JSON（schema = yuheng/plugin@1），内含工具表与 HTTP 路由；
//! - `<exe> call <tool> --root DIR` → 参数 JSON 从 stdin 传入，stdout 回
//!   `{"ok":true,"data":...}` 或 `{"ok":false,"error":{"code","message"}}`。
//!
//! 插件发现位置（按顺序去重）：
//! 1. 内核 exe 同目录下的 `yuheng-*.exe`（cargo 构建后两个 exe 并排）；
//! 2. `<项目根>/plugins/` 下所有 exe；
//! 3. 环境变量 `YUHENG_PLUGINS`（分号分隔的 exe 或目录）。

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use yuheng_daemon::error::ToolError;
use yuheng_daemon::json::{self, Json};
use yuheng_daemon::spec::{ArgSpec, Safety, ToolSpec};

pub const SCHEMA: &str = "yuheng/plugin@1";
pub const LEGACY_MANAGED_SCHEMA: &str = yuheng_daemon::legacy::LEGACY_PLUGIN_SCHEMA;

/// 插件权限声明（manifest.permissions）：fs 路径黑白名单、exec 子进程、net 外网。
#[derive(Debug, Clone)]
pub struct Permissions {
    pub fs_allow: Vec<String>,
    pub fs_deny: Vec<String>,
    pub exec: bool,
    pub net: bool,
}

impl Permissions {
    pub fn to_json(&self) -> Json {
        let mut fs = Json::obj();
        fs.set(
            "allow",
            Json::Arr(self.fs_allow.iter().cloned().map(Json::Str).collect()),
        );
        fs.set(
            "deny",
            Json::Arr(self.fs_deny.iter().cloned().map(Json::Str).collect()),
        );
        let mut o = Json::obj();
        o.set("fs", fs);
        o.set("exec", Json::Bool(self.exec));
        o.set("net", Json::Bool(self.net));
        o
    }
}

/// 已安装插件的 manifest（`<root>/.yuheng/plugins/<id>/manifest.json`）。
#[derive(Debug, Clone)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub protocol: String,
    pub description: String,
    pub entry: String,
    pub permissions: Permissions,
    pub timeout_s: u64,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub name: String,
    pub version: String,
    pub description: String,
    pub exe: PathBuf,
    pub system_hint: &'static str,
    pub tool_count: usize,
    /// 是否通过插件管理安装（有 manifest 与沙箱策略）
    pub managed: bool,
    pub plugin_id: String,
    pub dir: Option<PathBuf>,
    pub manifest: Option<Manifest>,
}

#[derive(Debug, Clone)]
pub struct Route {
    pub method: String,
    pub path: String,
    pub tool: String,
    pub params: Vec<String>,
    pub if_param: Option<String>,
    pub if_tool: Option<String>,
    pub owner: usize,
}

pub struct Descriptor {
    pub info: PluginInfo,
    pub tools: Vec<ToolSpec>,
    pub routes: Vec<Route>,
}

fn no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let _ = cmd;
}

fn exe_suffix() -> &'static str {
    if cfg!(windows) {
        ".exe"
    } else {
        ""
    }
}

/// 去掉 canonicalize 在 Windows 上加的 `\\?\` 前缀，路径展示才干净。
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() > 2 && rest.as_bytes().get(1) == Some(&b':') {
            return PathBuf::from(rest);
        }
    }
    p
}

/// 扫描插件可执行文件（去重、稳定排序）。
pub fn discover(root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let push = |p: PathBuf, out: &mut Vec<PathBuf>| {
        if !p.is_file() {
            return;
        }
        let canon = strip_verbatim(p.canonicalize().unwrap_or(p));
        if !out.iter().any(|x| x == &canon) {
            out.push(canon);
        }
    };

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Ok(rd) = std::fs::read_dir(dir) {
                let mut list: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        let stem_ok = p
                            .file_name()
                            .map(|s| {
                                let n = s.to_string_lossy();
                                n.starts_with("yuheng-")
                                    || n.starts_with(yuheng_daemon::legacy::LEGACY_PLUGIN_PREFIX)
                            })
                            .unwrap_or(false);
                        if !stem_ok {
                            return false;
                        }
                        if cfg!(windows) {
                            p.extension()
                                .map(|x| x.to_string_lossy().eq_ignore_ascii_case("exe"))
                                .unwrap_or(false)
                        } else {
                            // Unix 上没有 .exe 后缀：同目录下 `yuheng-*` 的普通文件即插件
                            p.is_file()
                        }
                    })
                    .collect();
                list.sort();
                for p in list {
                    push(p, &mut out);
                }
            }
        }
    }

    let dirs = [root.join("plugins")];
    for dir in dirs {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut list: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension()
                        .map(|x| x.to_string_lossy().eq_ignore_ascii_case(exe_suffix().trim_start_matches('.')))
                        .unwrap_or(false)
                })
                .collect();
            list.sort();
            for p in list {
                push(p, &mut out);
            }
        }
    }

    if let Some(env) = yuheng_daemon::legacy::env_var("PLUGINS") {
        for part in env.split(';') {
            let p = PathBuf::from(part.trim());
            if p.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&p) {
                    for e in rd.flatten() {
                        push(e.path(), &mut out);
                    }
                }
            } else if !part.trim().is_empty() {
                push(p, &mut out);
            }
        }
    }
    out
}

/// 问插件要描述；超时 8 秒直接判失败，避免一个坏插件拖住内核启动。
pub fn describe(exe: &Path) -> Result<Descriptor, String> {
    let mut cmd = Command::new(exe);
    cmd.arg("describe")
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("启动失败: {}", e))?;

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if started.elapsed() > Duration::from_secs(8) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("describe 超时（8s）".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(format!("等待 describe 失败: {}", e)),
        }
    };
    let out = child
        .wait_with_output()
        .map_err(|e| format!("读取 describe 输出失败: {}", e))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    if !status.success() && text.trim().is_empty() {
        return Err(format!(
            "describe 退出码 {:?}: {}",
            status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    parse_descriptor(&text, exe)
}

/// 纯解析：便于单测，不碰进程。
pub fn parse_descriptor(text: &str, exe: &Path) -> Result<Descriptor, String> {
    let v = json::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("describe 不是 JSON: {}", e))?;
    let schema = v.get("schema").and_then(|x| x.as_str()).unwrap_or("");
    if schema != SCHEMA && schema != yuheng_daemon::legacy::LEGACY_PLUGIN_SCHEMA {
        return Err(format!(
            "schema 不支持: {:?}（期望 {}，兼容旧 {}）",
            schema,
            SCHEMA,
            yuheng_daemon::legacy::LEGACY_PLUGIN_SCHEMA
        ));
    }
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or("缺少 name")?
        .to_string();
    let version = v.get("version").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let description = v
        .get("description")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let hint = v
        .get("system_hint")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();

    let mut tools: Vec<ToolSpec> = Vec::new();
    if let Some(list) = v.get("tools").and_then(|x| x.as_arr()) {
        for t in list {
            let tname = match t.get("name").and_then(|x| x.as_str()) {
                Some(s) if !s.trim().is_empty() => s.to_string(),
                _ => return Err("工具缺少 name".into()),
            };
            let mut args: Vec<ArgSpec> = Vec::new();
            if let Some(items) = t.get("args").and_then(|x| x.as_arr()) {
                for a in items {
                    let an = a
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    if an.is_empty() {
                        continue;
                    }
                    args.push(ArgSpec {
                        name: leak(an),
                        ty: leak(
                            a.get("type")
                                .and_then(|x| x.as_str())
                                .unwrap_or("string")
                                .to_string(),
                        ),
                        required: a.get("required").and_then(|x| x.as_bool()).unwrap_or(false),
                        default: leak(
                            a.get("default")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string(),
                        ),
                        desc: leak(
                            a.get("desc")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_string(),
                        ),
                    });
                }
            }
            let args: &'static [ArgSpec] = Box::leak(args.into_boxed_slice());
            tools.push(ToolSpec {
                name: leak(tname),
                group: leak(
                    t.get("group")
                        .and_then(|x| x.as_str())
                        .unwrap_or("plugin")
                        .to_string(),
                ),
                summary: leak(
                    t.get("summary")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                ),
                safety: Safety::parse(t.get("safety").and_then(|x| x.as_str()).unwrap_or("")),
                args,
                returns: leak(
                    t.get("returns")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                ),
                lite: t.get("lite").and_then(|x| x.as_bool()).unwrap_or(false),
            });
        }
    }

    let mut routes: Vec<Route> = Vec::new();
    if let Some(list) = v.get("http").and_then(|x| x.as_arr()) {
        for r in list {
            let path = r.get("path").and_then(|x| x.as_str()).unwrap_or("");
            let tool = r.get("tool").and_then(|x| x.as_str()).unwrap_or("");
            if path.is_empty() || tool.is_empty() {
                continue;
            }
            let params = r
                .get("params")
                .and_then(|x| x.as_arr())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            routes.push(Route {
                method: r
                    .get("method")
                    .and_then(|x| x.as_str())
                    .unwrap_or("GET")
                    .to_uppercase(),
                path: path.to_string(),
                tool: tool.to_string(),
                params,
                if_param: r.get("if_param").and_then(|x| x.as_str()).map(|s| s.to_string()),
                if_tool: r.get("if_tool").and_then(|x| x.as_str()).map(|s| s.to_string()),
                owner: 0,
            });
        }
    }

    Ok(Descriptor {
        info: PluginInfo {
            name,
            version,
            description,
            exe: exe.to_path_buf(),
            system_hint: leak(hint),
            tool_count: 0,
            managed: false,
            plugin_id: String::new(),
            dir: None,
            manifest: None,
        },
        tools,
        routes,
    })
}

/* ------------------------------ 已安装插件 manifest / 沙箱（PC-20） ------------------------------ */

/// 管理式插件根目录：`<root>/.yuheng/plugins/<id>/`（每个插件独立目录）。
pub fn managed_root(root: &Path) -> PathBuf {
    root.join(".yuheng").join("plugins")
}

pub fn is_disabled_marker(dir: &Path) -> bool {
    dir.join(".disabled").exists()
}

fn str_list_of(v: Option<&Json>) -> Vec<String> {
    v.and_then(|x| x.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// 校验 manifest（`yuheng/plugin@1`，兼容旧协议 1 个版本）。返回规范化结构或明确错误。
pub fn parse_manifest(v: &Json) -> Result<Manifest, String> {
    if !matches!(v, Json::Obj(_)) {
        return Err("manifest 顶层必须是对象".into());
    }
    let schema = v.get("schema").and_then(|x| x.as_str()).unwrap_or("");
    if schema != SCHEMA && schema != LEGACY_MANAGED_SCHEMA {
        return Err(format!(
            "schema 必须是 {}（或旧 {}），实际是 {:?}",
            SCHEMA, LEGACY_MANAGED_SCHEMA, schema
        ));
    }
    let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if id.is_empty()
        || id.len() > 40
        || !id.chars().next().map(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).unwrap_or(false)
        || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_' || c == '-')
    {
        return Err("id 只能是小写字母/数字/._-，1–40 位，且以字母或数字开头".into());
    }
    let version = v.get("version").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if version.is_empty() {
        return Err("缺少 version".into());
    }
    let protocol = v.get("protocol").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if protocol.is_empty() {
        return Err("缺少 protocol".into());
    }
    let entry = v.get("entry").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if entry.is_empty() {
        return Err("缺少 entry（插件目录内的可执行文件相对路径）".into());
    }
    if entry.starts_with('/') || entry.starts_with('\\') || entry.contains("..") || entry.contains(':') {
        return Err("entry 必须是插件目录内的相对路径，禁止绝对路径或 ..".into());
    }
    let perms_v = v.get("permissions").ok_or("缺少 permissions（fs/exec/net）")?;
    if !matches!(perms_v, Json::Obj(_)) {
        return Err("permissions 必须是对象 {fs, exec, net}".into());
    }
    let fs_v = perms_v.get("fs");
    let (fs_allow, fs_deny) = match fs_v {
        Some(Json::Obj(_)) => (
            str_list_of(fs_v.and_then(|f| f.get("allow"))),
            str_list_of(fs_v.and_then(|f| f.get("deny"))),
        ),
        Some(Json::Bool(b)) => (if *b { vec!["**".to_string()] } else { Vec::new() }, Vec::new()),
        _ => (Vec::new(), Vec::new()),
    };
    for pat in fs_allow.iter().chain(fs_deny.iter()) {
        if pat.starts_with('/') || pat.contains("..") {
            return Err(format!("fs 路径规则必须是项目根内的相对 glob: {}", pat));
        }
    }
    let exec = perms_v.get("exec").and_then(|x| x.as_bool()).unwrap_or(false);
    let net = perms_v.get("net").and_then(|x| x.as_bool()).unwrap_or(false);
    let timeout_s = v
        .get("timeout_s")
        .and_then(|x| x.as_f64())
        .unwrap_or(20.0)
        .clamp(1.0, 300.0) as u64;
    let enabled = v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
    let description = v.get("description").and_then(|x| x.as_str()).unwrap_or("").to_string();
    Ok(Manifest {
        id,
        version,
        protocol,
        description,
        entry: entry.replace('\\', "/"),
        permissions: Permissions {
            fs_allow,
            fs_deny,
            exec,
            net,
        },
        timeout_s,
        enabled,
    })
}

/// 读插件目录下的 manifest.json。
pub fn read_manifest(dir: &Path) -> Result<Manifest, String> {
    let p = dir.join("manifest.json");
    let text = std::fs::read_to_string(&p).map_err(|e| format!("读 manifest 失败 {}: {}", p.display(), e))?;
    let v = json::parse(text.trim_start_matches('\u{feff}')).map_err(|e| format!("manifest 不是合法 JSON: {}", e))?;
    parse_manifest(&v)
}

/// 扫描 `<root>/.yuheng/plugins/*/manifest.json`，返回 (目录, manifest, 入口 exe 绝对路径)。
/// 不在这里过滤 disabled（由调用方决定是否跳过，管理页要能列出已停用插件）。
pub fn discover_managed(root: &Path) -> Vec<(PathBuf, Manifest, PathBuf)> {
    let mut out = Vec::new();
    let base = managed_root(root);
    let rd = match std::fs::read_dir(&base) {
        Ok(r) => r,
        Err(_) => return out,
    };
    let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    for dir in dirs {
        if let Ok(m) = read_manifest(&dir) {
            let entry = dir.join(m.entry.replace('/', std::path::MAIN_SEPARATOR_STR));
            out.push((dir.clone(), m, entry));
        }
    }
    out
}

/// 简易 glob：`**` 跨目录任意串，`*` 同层任意串，`?` 单字符。
pub fn glob_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.replace('\\', "/").chars().collect();
    let t: Vec<char> = text.replace('\\', "/").chars().collect();
    fn go(p: &[char], t: &[char]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        if p.len() >= 2 && p[0] == '*' && p[1] == '*' {
            // `**/` 可以匹配零层目录
            if p.len() >= 3 && p[2] == '/' && go(&p[3..], t) {
                return true;
            }
            for i in 0..=t.len() {
                if go(&p[2..], &t[i..]) {
                    return true;
                }
            }
            return false;
        }
        match p[0] {
            '*' => {
                for i in 0..=t.len() {
                    if i > 0 && t[i - 1] == '/' {
                        break;
                    }
                    if go(&p[1..], &t[i..]) {
                        return true;
                    }
                }
                false
            }
            '?' => !t.is_empty() && t[0] != '/' && go(&p[1..], &t[1..]),
            c => !t.is_empty() && t[0] == c && go(&p[1..], &t[1..]),
        }
    }
    go(&p, &t)
}

/// 路径参数是否在权限内：`None` = 允许；`Some(reason)` = 越权拒绝的原因。
pub fn path_denied_reason(perms: &Permissions, raw: &str) -> Option<String> {
    let norm = raw.trim().replace('\\', "/");
    if norm.is_empty() {
        return None;
    }
    if norm.starts_with('/') || norm.contains(':') || norm.contains("..") {
        return Some(format!("路径越界（禁止绝对路径 / .. / 盘符）: {}", raw));
    }
    let norm = norm.trim_start_matches("./").to_string();
    for d in &perms.fs_deny {
        if glob_match(d, &norm) {
            return Some(format!("命中 deny 规则 {}: {}", d, raw));
        }
    }
    if perms.fs_allow.is_empty() {
        return Some(format!("插件未声明 fs.allow，拒绝访问路径参数: {}", raw));
    }
    if perms.fs_allow.iter().any(|a| glob_match(a, &norm)) {
        None
    } else {
        Some(format!(
            "不在 fs.allow 白名单内（{}）: {}",
            perms.fs_allow.join(", "),
            raw
        ))
    }
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs_f64() * 1000.0).round() / 1000.0)
        .unwrap_or(0.0)
}

/// 追加一条插件日志（`.yuheng/plugins/<id>/logs/calls.jsonl`），管理页的日志/健康读它。
pub fn log_event(dir: &Path, mut entry: Json) {
    let p = dir.join("logs").join("calls.jsonl");
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    entry.set("ts", Json::Num(now_ms() / 1000.0));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}", entry.to_compact());
    }
}

const PATH_ARG_KEYS: &[&str] = &["path", "file", "dir", "target", "output", "out", "input", "src", "dest", "cwd"];

/// 管理式插件调用：独立 cwd、超时终止、默认禁网（不可用代理）、路径黑白名单；越权拒绝并写审计+插件日志。
pub fn call_managed(
    root: &Path,
    dir: &Path,
    m: &Manifest,
    exe: &Path,
    tool: &str,
    args: &HashMap<String, String>,
) -> Result<Json, ToolError> {
    call_managed_with_timeout(root, dir, m, exe, tool, args, m.timeout_s.max(1))
}

/// 同 call_managed，但允许特定长任务（fwlab --wait）覆盖插件超时。
pub fn call_managed_with_timeout(
    root: &Path,
    dir: &Path,
    m: &Manifest,
    exe: &Path,
    tool: &str,
    args: &HashMap<String, String>,
    timeout_s: u64,
) -> Result<Json, ToolError> {
    let started = Instant::now();
    for key in PATH_ARG_KEYS {
        if let Some(raw) = args.get(*key) {
            if let Some(reason) = path_denied_reason(&m.permissions, raw) {
                let mut ev = Json::obj();
                ev.set("kind", Json::Str("deny".into()));
                ev.set("tool", Json::Str(tool.to_string()));
                ev.set("arg", Json::Str((*key).to_string()));
                ev.set("value", Json::Str(raw.clone()));
                ev.set("reason", Json::Str(reason.clone()));
                log_event(dir, ev);
                crate::audit::log(
                    root,
                    "plugin.deny",
                    &[
                        ("plugin", Json::Str(m.id.clone())),
                        ("tool", Json::Str(tool.to_string())),
                        ("arg", Json::Str((*key).to_string())),
                        ("reason", Json::Str(reason.clone())),
                    ],
                );
                return Err(ToolError::new(
                    "denied",
                    format!("插件 {} 越权被拒：{}", m.id, reason),
                ));
            }
        }
    }
    let mut envs: Vec<(String, String)> = vec![
        ("YUHENG_PLUGIN_ID".into(), m.id.clone()),
        ("YUHENG_PERM_EXEC".into(), if m.permissions.exec { "1".into() } else { "0".into() }),
        ("YUHENG_PERM_NET".into(), if m.permissions.net { "1".into() } else { "0".into() }),
    ];
    if !m.permissions.net {
        // 默认禁网（尽力而为）：把常用代理/镜像变量指到不可用端口，避免子进程悄悄走直连默认代理
        for k in [
            "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy",
        ] {
            envs.push((k.into(), "http://127.0.0.1:9".into()));
        }
        envs.push(("NO_PROXY".into(), String::new()));
        envs.push(("no_proxy".into(), String::new()));
    }
    let res = call_inner(root, exe, Some(dir), Some(timeout_s.max(1)), &envs, tool, args);
    let mut ev = Json::obj();
    ev.set("kind", Json::Str("call".into()));
    ev.set("tool", Json::Str(tool.to_string()));
    ev.set("ok", Json::Bool(res.is_ok()));
    ev.set("ms", Json::Num(started.elapsed().as_secs_f64() * 1000.0));
    match &res {
        Ok(_) => {}
        Err(e) => {
            ev.set("code", Json::Str(e.code.to_string()));
            ev.set("error", Json::Str(e.message.chars().take(200).collect::<String>()));
        }
    }
    log_event(dir, ev);
    if let Err(e) = &res {
        if e.code == "timeout" {
            crate::audit::log(
                root,
                "plugin.timeout",
                &[
                    ("plugin", Json::Str(m.id.clone())),
                    ("tool", Json::Str(tool.to_string())),
                    ("timeout_s", Json::Num(m.timeout_s as f64)),
                ],
            );
        }
    }
    res
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// 调插件执行一个工具；写/执行的确认由内核在调用前完成，这里只负责进程协议。
#[allow(dead_code)]
pub fn call(
    root: &Path,
    exe: &Path,
    tool: &str,
    args: &HashMap<String, String>,
) -> Result<Json, ToolError> {
    call_inner(root, exe, None, None, &[], tool, args)
}

/// 非管理式插件的长超时调用；None 保持默认 60 秒。
pub fn call_with_timeout(
    root: &Path,
    exe: &Path,
    tool: &str,
    args: &HashMap<String, String>,
    timeout_s: Option<u64>,
) -> Result<Json, ToolError> {
    call_inner(root, exe, None, timeout_s, &[], tool, args)
}

/// 进程协议公共实现：可选 cwd（独立目录）、超时（到点杀进程）、附加环境变量。
fn call_inner(
    root: &Path,
    exe: &Path,
    cwd: Option<&Path>,
    timeout_s: Option<u64>,
    envs: &[(String, String)],
    tool: &str,
    args: &HashMap<String, String>,
) -> Result<Json, ToolError> {
    let mut keys: Vec<&String> = args.keys().collect();
    keys.sort();
    let mut payload = Json::obj();
    for k in keys {
        payload.set(k, Json::Str(args[k].clone()));
    }

    let mut cmd = Command::new(exe);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    // 输出落临时文件而不是管道：插件可能再拉起独立 worker，
    // worker 会继承父进程的管道写端，导致内核一直等不到 EOF（表现为整轮跑完才返回）。
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let out_path = std::env::temp_dir().join(format!(
        "yuheng-plugin-{}-{}-out.json",
        std::process::id(),
        stamp
    ));
    let err_path = out_path.with_extension("err");
    let out_file = std::fs::File::create(&out_path)
        .map_err(|e| ToolError::new("plugin", format!("建临时输出文件失败: {}", e)))?;
    let err_file = std::fs::File::create(&err_path)
        .map_err(|e| ToolError::new("plugin", format!("建临时错误文件失败: {}", e)))?;
    cmd.arg("call")
        .arg(tool)
        .arg("--root")
        .arg(root)
        .env("YUHENG_ROOT", root)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file));
    no_window(&mut cmd);
    #[cfg(windows)]
    win::make_stdio_non_inheritable();
    let mut child = cmd
        .spawn()
        .map_err(|e| ToolError::new("plugin", format!("启动插件 {} 失败: {}", exe.display(), e)))?;
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(payload.to_compact().as_bytes());
    }
    let limit = timeout_s.unwrap_or(60);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if started.elapsed() > Duration::from_secs(limit) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&out_path);
                    let _ = std::fs::remove_file(&err_path);
                    return Err(ToolError::new(
                        "timeout",
                        format!("插件 {} 调用 {} 超时（{}s），已终止", exe.display(), tool, limit),
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(ToolError::new("plugin", format!("等待插件失败: {}", e))),
        }
    };
    let text = std::fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);
    let v = json::parse(text.trim()).map_err(|e| {
        ToolError::new(
            "plugin",
            format!(
                "插件输出不是 JSON（退出码 {:?}，{}）：{}",
                status.code(),
                e,
                stderr.trim()
            ),
        )
    })?;
    if v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
        Ok(v.get("data").cloned().unwrap_or(Json::Null))
    } else {
        let err = v.get("error").cloned().unwrap_or(Json::Null);
        let code = err.get("code").and_then(|x| x.as_str()).unwrap_or("plugin");
        let msg = err
            .get("message")
            .and_then(|x| x.as_str())
            .unwrap_or("插件返回失败");
        Err(ToolError::new(
            Box::leak(code.to_string().into_boxed_str()),
            msg.to_string(),
        ))
    }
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

    /// 清掉本进程标准句柄的「可继承」位。
    /// 否则调用方（终端管道）的写端会被插件、worker、python 一路继承，
    /// 调用方看不到 EOF，表现为「chain.run 要等整轮跑完才返回」。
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_descriptor() {
        let text = r#"{
            "schema":"yuheng/plugin@1",
            "name":"demo",
            "version":"0.1.0",
            "system_hint":"默认 project = demo",
            "tools":[
                {"name":"demo.ping","group":"demo","summary":"ping","safety":"read_only",
                 "returns":"{pong}", "lite":true,
                 "args":[{"name":"x","type":"string","required":false,"default":"1","desc":"参数"}]}
            ],
            "http":[{"method":"GET","path":"/ping","tool":"demo.ping","params":["x"]}]
        }"#;
        let d = parse_descriptor(text, Path::new("yuheng-demo.exe")).unwrap();
        assert_eq!(d.info.name, "demo");
        assert_eq!(d.tools.len(), 1);
        assert_eq!(d.tools[0].name, "demo.ping");
        assert!(d.tools[0].lite);
        assert_eq!(d.tools[0].args[0].name, "x");
        assert_eq!(d.routes.len(), 1);
        assert_eq!(d.routes[0].tool, "demo.ping");
    }

    #[test]
    fn rejects_wrong_schema() {
        let err = parse_descriptor(r#"{"schema":"nope","name":"x"}"#, Path::new("x.exe"));
        assert!(err.is_err());
    }
}
