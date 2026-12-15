//! 插件协议（git 风格）：内核不认识任何领域工具，只按约定找 `tuzhu-*.exe`。
//!
//! 约定：
//! - `<exe> describe` → 打印一段 JSON（schema = tuzhu/plugin@1），内含工具表与 HTTP 路由；
//! - `<exe> call <tool> --root DIR` → 参数 JSON 从 stdin 传入，stdout 回
//!   `{"ok":true,"data":...}` 或 `{"ok":false,"error":{"code","message"}}`。
//!
//! 插件发现位置（按顺序去重）：
//! 1. 内核 exe 同目录下的 `tuzhu-*.exe`（cargo 构建后两个 exe 并排）；
//! 2. `<项目根>/plugins/` 下所有 exe；
//! 3. 环境变量 `TUZHU_PLUGINS`（分号分隔的 exe 或目录）。

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tuzhu_daemon::error::ToolError;
use tuzhu_daemon::json::{self, Json};
use tuzhu_daemon::spec::{ArgSpec, Safety, ToolSpec};

pub const SCHEMA: &str = "tuzhu/plugin@1";

#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub name: String,
    pub version: String,
    pub description: String,
    pub exe: PathBuf,
    pub system_hint: &'static str,
    pub tool_count: usize,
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
                        p.extension()
                            .map(|x| x.to_string_lossy().eq_ignore_ascii_case("exe"))
                            .unwrap_or(false)
                    })
                    .filter(|p| {
                        p.file_stem()
                            .map(|s| {
                                let n = s.to_string_lossy();
                                n.starts_with("tuzhu-")
                            })
                            .unwrap_or(false)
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

    if let Ok(env) = std::env::var("TUZHU_PLUGINS") {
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
    if schema != SCHEMA {
        return Err(format!("schema 不支持: {:?}（期望 {}）", schema, SCHEMA));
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
        },
        tools,
        routes,
    })
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// 调插件执行一个工具；写/执行的确认由内核在调用前完成，这里只负责进程协议。
pub fn call(
    root: &Path,
    exe: &Path,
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
    // 输出落临时文件而不是管道：插件可能再拉起独立 worker，
    // worker 会继承父进程的管道写端，导致内核一直等不到 EOF（表现为整轮跑完才返回）。
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let out_path = std::env::temp_dir().join(format!(
        "tuzhu-plugin-{}-{}-out.json",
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
        .env("TUZHU_ROOT", root)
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
    let status = child
        .wait()
        .map_err(|e| ToolError::new("plugin", format!("等待插件失败: {}", e)))?;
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
            "schema":"tuzhu/plugin@1",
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
        let d = parse_descriptor(text, Path::new("tuzhu-demo.exe")).unwrap();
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
