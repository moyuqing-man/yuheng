//! agent 运行时：模型配置、OpenAI 兼容调用、工具循环、会话与记忆落盘。
//!
//! 设计取舍：
//! 1. 零依赖前提下做 HTTPS，走系统自带 curl.exe（Win10 1803+ 自带），
//!    请求体从 stdin 灌进去，避免命令行转义问题；
//! 2. key 只落在本机 `config/agent.json`，读接口一律回掩码；
//! 3. 写/执行类工具不自动跑，先挂起成 pending，等前端点「批准」；
//! 4. 会话 JSON 本身就当记忆用：`<工作区>/.yuheng/sessions/<session>.json` 存完整 messages。

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::audit;
use crate::json::{self, Json};
use crate::registry::{self, Safety};
use crate::store::{self, Route};
use crate::tools::{self, ToolError};

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now_ts() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn truncate(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    let mut out: String = chars[..n].iter().collect();
    out.push_str("…（已截断）");
    out
}

/* ------------------------------- 配置 ------------------------------- */

/// 写配置候选：只写新目录（用户目录优先，其次临时目录），最后项目根。
fn config_write_candidates(root: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = crate::legacy::user_dirs()
        .into_iter()
        .map(|d| d.join("agent.json"))
        .collect();
    v.push(root.join("config").join("agent.json"));
    v
}

/// 读配置候选：新目录优先，其次旧目录（只读兼容 1 个版本），最后项目根。
fn config_candidates(root: &Path) -> Vec<PathBuf> {
    let mut v = config_write_candidates(root);
    let root_cfg = v.pop();
    for d in crate::legacy::legacy_user_dirs() {
        v.push(d.join("agent.json"));
    }
    if let Some(p) = root_cfg {
        v.push(p);
    }
    v
}

#[allow(dead_code)]
pub fn config_path(root: &Path) -> PathBuf {
    config_candidates(root)
        .into_iter()
        .next()
        .unwrap_or_else(|| root.join("config").join("agent.json"))
}

/// 读配置：取第一个真实存在的候选，避免存到哪读不到。
fn config_read_path(root: &Path) -> PathBuf {
    let cands = config_candidates(root);
    for p in &cands {
        if p.is_file() {
            return p.clone();
        }
    }
    cands
        .into_iter()
        .next()
        .unwrap_or_else(|| root.join("config").join("agent.json"))
}

pub fn load_config(root: &Path) -> Json {
    let p = config_read_path(root);
    if !p.is_file() {
        return Json::obj();
    }
    fs::read_to_string(&p)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_else(Json::obj)
}

fn is_local_base(base: &str) -> bool {
    base.contains("127.0.0.1") || base.contains("localhost") || base.contains("[::1]") || base.contains("0.0.0.0")
}

fn cfg_str<'a>(cfg: &'a Json, key: &str) -> &'a str {
    cfg.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

fn mask_key(k: &str) -> String {
    let n = k.chars().count();
    if n == 0 {
        return String::new();
    }
    if n <= 8 {
        return "••••••".to_string();
    }
    let head: String = k.chars().take(3).collect();
    let tail: String = k.chars().skip(n - 4).collect();
    format!("{}…{}", head, tail)
}

fn write_config(root: &Path, body: &str) -> Result<PathBuf, ToolError> {
    let mut last = String::new();
    for p in config_write_candidates(root) {
        if let Some(d) = p.parent() {
            let _ = fs::create_dir_all(d);
        }
        match fs::write(&p, body) {
            Ok(_) => return Ok(p),
            Err(e) => last = format!("{}: {}", p.display(), e),
        }
    }
    Err(err("io", format!("写配置失败: {}", last)))
}

fn port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok()
}

fn find_llama() -> Option<PathBuf> {
    if let Some(p) = crate::legacy::env_var("LLAMA") {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Ok(paths) = std::env::var("PATH") {
        for dir in paths.split(';') {
            if dir.trim().is_empty() {
                continue;
            }
            let c = Path::new(dir).join("llama-server.exe");
            if c.is_file() {
                return Some(c);
            }
        }
    }
    // 常见本地安装位置：只在该文件真实存在时才采用，不影响别的机器
    let common = PathBuf::from(r"D:\AI\tools\llama-vulkan\llama-server.exe");
    if common.is_file() {
        return Some(common);
    }
    None
}

fn walk_gguf(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || out.len() >= 30 {
        return;
    }
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            walk_gguf(&p, depth - 1, out);
        } else if p
            .extension()
            .map(|x| x.eq_ignore_ascii_case("gguf"))
            .unwrap_or(false)
        {
            out.push(p);
            if out.len() >= 30 {
                return;
            }
        }
    }
}

fn find_ggufs(root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(m) = crate::legacy::env_var("MODEL") {
        let pb = PathBuf::from(m.trim());
        if pb.is_file() {
            out.push(pb);
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(d) = crate::legacy::env_var("MODELS_DIR") {
        if !d.trim().is_empty() {
            roots.push(PathBuf::from(d.trim()));
        }
    }
    roots.push(PathBuf::from(r"D:\AI\models\llm"));
    roots.push(root.join("models"));
    for r in roots {
        if r.is_dir() {
            walk_gguf(&r, 3, &mut out);
        }
    }
    out.truncate(30);
    out
}

fn model_alias(path: &Path) -> String {
    path.parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "local".to_string())
}

/// 本机模型体检：找 llama-server、扫 .gguf、看端口是否已经在跑。
pub fn agent_local(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cfg = load_config(root);
    let mut out = Json::obj();
    let llama = find_llama();
    let mut lo = Json::obj();
    lo.set("found", Json::Bool(llama.is_some()));
    lo.set(
        "path",
        Json::Str(
            llama
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        ),
    );
    out.set("llama", lo);

    let models: Vec<Json> = find_ggufs(root)
        .into_iter()
        .map(|p| {
            let mut o = Json::obj();
            o.set("path", Json::Str(p.display().to_string()));
            o.set("name", Json::Str(model_alias(&p)));
            o.set(
                "file",
                Json::Str(
                    p.file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default(),
                ),
            );
            let gb = fs::metadata(&p).map(|m| m.len() as f64 / 1073741824.0).unwrap_or(0.0);
            o.set("gb", Json::Num((gb * 100.0).round() / 100.0));
            o
        })
        .collect();
    out.set("count", Json::Num(models.len() as f64));
    out.set("models", Json::Arr(models));

    let running = port_open(8090);
    let mut ro = Json::obj();
    ro.set("port", Json::Num(8090.0));
    ro.set("ok", Json::Bool(running));
    out.set("running", ro);
    out.set("base_url", Json::Str(cfg_str(&cfg, "base_url").to_string()));
    out.set("model", Json::Str(cfg_str(&cfg, "model").to_string()));
    Ok(out)
}

/// 一键启用本地模型：起 llama-server（无窗口），等端口通，把地址写进配置。
pub fn agent_local_start(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let llama = args
        .get("llama")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(find_llama)
        .ok_or_else(|| err("not_found", "没找到 llama-server.exe：装好 llama.cpp，或在设置里手填路径"))?;
    if !llama.is_file() {
        return Err(err("path", format!("llama-server 不存在: {}", llama.display())));
    }
    let model = args
        .get("model")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| err("args", "还没选模型文件（.gguf）"))?;
    if !model.is_file() {
        return Err(err("path", format!("模型文件不存在: {}", model.display())));
    }
    let port: u16 = args
        .get("port")
        .and_then(|s| s.parse().ok())
        .unwrap_or(8090);
    let alias = model_alias(&model);
    let reused = port_open(port);

    if !reused {
        let mut cmd = Command::new(&llama);
        cmd.arg("-m")
            .arg(&model)
            .arg("-ngl")
            .arg("0")
            .arg("-c")
            .arg("8192")
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .arg("--jinja")
            .arg("--alias")
            .arg(&alias)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd.spawn()
            .map_err(|e| err("process", format!("启动 llama-server 失败: {}", e)))?;

        let mut waited = 0u64;
        while waited < 180_000 && !port_open(port) {
            std::thread::sleep(Duration::from_millis(900));
            waited += 900;
        }
        if !port_open(port) {
            return Err(err(
                "timeout",
                "llama-server 180 秒内没起来（模型太大、显存/内存不足，或路径含特殊字符）",
            ));
        }
    }

    let mut cfg = load_config(root);
    cfg.set("base_url", Json::Str(format!("http://127.0.0.1:{}/v1", port)));
    cfg.set("model", Json::Str(alias.clone()));
    let path = write_config(root, &cfg.to_pretty())?;
    // 本地模型也进路由表，排最前（优先级 1）；已有同地址就更新
    let _ = sync_default_route(
        &format!("http://127.0.0.1:{}/v1", port),
        "",
        &alias,
    );

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("reused", Json::Bool(reused));
    out.set("port", Json::Num(port as f64));
    out.set("base_url", Json::Str(format!("http://127.0.0.1:{}/v1", port)));
    out.set("model", Json::Str(alias));
    out.set("config", Json::Str(path.display().to_string()));
    Ok(out)
}

/// 「设置」页保存的单模型 → 路由表里的「默认」条目（priority=1，排最前）。
fn sync_default_route(base: &str, key: &str, model: &str) -> Result<(), String> {
    let routes = store::list_routes(false)?;
    let existing = routes
        .iter()
        .find(|r| r.label == "默认" || r.base_url == base)
        .cloned();
    match existing {
        Some(r) => {
            store::update_route(
                r.id,
                Some("默认"),
                Some(base),
                if key.is_empty() { None } else { Some(key) },
                Some(model),
                Some(1),
                Some(true),
                None,
            )?;
        }
        None => {
            store::add_route("默认", base, key, model, Some(1), None)?;
        }
    }
    Ok(())
}

pub fn agent_config(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let action = args.get("action").map(|s| s.as_str()).unwrap_or("get");
    let mut saved: Option<PathBuf> = None;
    if action == "set" {
        let mut cfg = load_config(root);
        for key in [
            "base_url",
            "api_key",
            "model",
            "temperature",
            "max_steps",
            "rag",
            "rag_k",
            "rag_rerank",
            "mcp",
            "embedding_model",
            "embedding_base_url",
            "context_budget",
        ] {
            if let Some(v) = args.get(key) {
                let v = v.trim();
                if !v.is_empty() {
                    cfg.set(key, Json::Str(v.to_string()));
                }
            }
        }
        saved = Some(write_config(root, &cfg.to_pretty())?);
        // 顺手把「设置」里这一条同步进模型路由表，老界面保存后也能参与降级顺序
        let base = cfg_str(&cfg, "base_url").trim().to_string();
        if !base.is_empty() {
            let key = cfg_str(&cfg, "api_key").trim().to_string();
            let model = cfg_str(&cfg, "model").trim().to_string();
            let _ = sync_default_route(&base, &key, &model);
        }
    } else if action == "clear" {
        saved = Some(write_config(root, "{}\n")?);
        if let Ok(routes) = store::list_routes(false) {
            for r in routes {
                let _ = store::delete_route(r.id);
            }
        }
    }

    let cfg = load_config(root);
    let mut out = Json::obj();
    let shown = saved.unwrap_or_else(|| config_read_path(root));
    out.set("path", Json::Str(shown.display().to_string()));
    out.set(
        "read_path",
        Json::Str(config_read_path(root).display().to_string()),
    );
    let base = cfg_str(&cfg, "base_url").to_string();
    let key = cfg_str(&cfg, "api_key").to_string();
    let local = is_local_base(&base);
    out.set("configured", Json::Bool(!base.is_empty() && (!key.is_empty() || local)));
    out.set("local", Json::Bool(local));
    out.set("base_url", Json::Str(base));
    out.set("model", Json::Str(cfg_str(&cfg, "model").to_string()));
    out.set("api_key", Json::Str(mask_key(&key)));
    out.set(
        "temperature",
        Json::Num(cfg.get("temperature").and_then(|x| x.as_f64()).unwrap_or(0.2)),
    );
    out.set(
        "max_steps",
        Json::Num(cfg.get("max_steps").and_then(|x| x.as_f64()).unwrap_or(6.0)),
    );
    out.set("rag", Json::Bool(config_flag(root, "rag", true)));
    out.set("rag_rerank", Json::Bool(config_flag(root, "rag_rerank", false)));
    out.set(
        "rag_k",
        Json::Num(cfg.get("rag_k").and_then(|x| x.as_f64()).unwrap_or(4.0)),
    );
    out.set("mcp", Json::Bool(config_flag(root, "mcp", true)));
    out.set(
        "embedding_model",
        Json::Str(cfg_str(&cfg, "embedding_model").to_string()),
    );
    out.set(
        "embedding_base_url",
        Json::Str(cfg_str(&cfg, "embedding_base_url").to_string()),
    );
    // 路由视图：界面上「模型路由」列表直接读这里，不需要再请求一次
    let routes = store::list_routes(false).unwrap_or_default();
    let configured_by_route = routes.iter().any(|r| r.enabled);
    if configured_by_route {
        out.set("configured", Json::Bool(true));
    }
    let routes_json: Vec<Json> = routes.iter().map(|r| r.to_json(true)).collect();
    out.set("routes", Json::Arr(routes_json));
    out.set("route_count", Json::Num(routes.len() as f64));
    match store::active_project() {
        Ok(Some(p)) => {
            out.set("project", Json::Str(p.slug));
            out.set("project_root", Json::Str(p.root));
        }
        _ => {}
    }
    Ok(out)
}

/* ------------------------------- HTTP ------------------------------- */

fn http_post(url: &str, key: &str, body: &str, timeout_secs: u64) -> Result<Json, ToolError> {
    let bin = if cfg!(windows) { "curl.exe" } else { "curl" };
    let mut cmd = Command::new(bin);
    cmd.arg("-sS")
        .arg("-X")
        .arg("POST")
        .arg(url)
        .arg("-H")
        .arg("Content-Type: application/json")
        .arg("-H")
        .arg("Accept: application/json")
        .arg("--max-time")
        .arg(timeout_secs.to_string())
        .arg("--data-binary")
        .arg("@-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // 本地模型（127.0.0.1）没有 key，就不发 Authorization，免得被当成非法头
    if !key.is_empty() {
        cmd.arg("-H").arg(format!("Authorization: Bearer {}", key));
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| err("net", format!("调用 curl 失败（系统应自带 curl.exe）: {}", e)))?;
    if let Some(mut si) = child.stdin.take() {
        si.write_all(body.as_bytes())
            .map_err(|e| err("net", format!("发送请求体失败: {}", e)))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| err("net", format!("等待 curl 结束失败: {}", e)))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    if text.trim().is_empty() {
        return Err(err(
            "net",
            format!(
                "模型接口没有返回内容（curl 退出码 {}）：{}",
                out.status.code().unwrap_or(-1),
                truncate(String::from_utf8_lossy(&out.stderr).trim(), 400)
            ),
        ));
    }
    let v = json::parse(&text).map_err(|e| {
        err(
            "json",
            format!("模型返回不是 JSON（{}）：{}", e, truncate(&text, 300)),
        )
    })?;
    if let Some(e) = v.get("error") {
        let msg = e
            .get("message")
            .and_then(|x| x.as_str())
            .or_else(|| e.as_str())
            .unwrap_or("未知错误");
        return Err(err("model", format!("模型返回错误：{}", msg)));
    }
    Ok(v)
}

fn http_get(url: &str, key: &str, timeout_secs: u64) -> Result<String, ToolError> {
    let bin = if cfg!(windows) { "curl.exe" } else { "curl" };
    let mut cmd = Command::new(bin);
    cmd.arg("-sS")
        .arg("--max-time")
        .arg(timeout_secs.to_string())
        .arg("-H")
        .arg("Accept: application/json");
    if !key.is_empty() {
        cmd.arg("-H").arg(format!("Authorization: Bearer {}", key));
    }
    cmd.arg(url);
    let out = cmd
        .output()
        .map_err(|e| err("net", format!("调用 curl 失败: {}", e)))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    if text.trim().is_empty() {
        return Err(err(
            "net",
            format!(
                "{} 没有返回内容：{}",
                url,
                truncate(String::from_utf8_lossy(&out.stderr).trim(), 200)
            ),
        ));
    }
    Ok(text)
}

fn collect_model_ids(v: &Json) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let lists = [
        v.get("data").and_then(|x| x.as_arr()),
        v.get("models").and_then(|x| x.as_arr()),
    ];
    for list in lists.into_iter().flatten() {
        for m in list {
            let id = m
                .get("id")
                .and_then(|x| x.as_str())
                .or_else(|| m.get("name").and_then(|x| x.as_str()))
                .or_else(|| m.get("model").and_then(|x| x.as_str()));
            if let Some(id) = id {
                if !ids.iter().any(|x| x == id) {
                    ids.push(id.to_string());
                }
            }
        }
    }
    ids
}

/// 模型列表：OpenAI `/models`、`/v1/models`、Ollama `/api/tags` 依次试。
pub fn agent_models(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cfg = load_config(root);
    let first_route = store::list_routes(true).unwrap_or_default().into_iter().next();
    let base = args
        .get("base_url")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| match &first_route {
            Some(r) => r.base_url.clone(),
            None => cfg_str(&cfg, "base_url").trim().to_string(),
        });
    let key = args
        .get("api_key")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| match &first_route {
            Some(r) => r.api_key.clone(),
            None => cfg_str(&cfg, "api_key").to_string(),
        });

    let mut out = Json::obj();
    out.set("base_url", Json::Str(base.clone()));
    out.set("local", Json::Bool(is_local_base(&base)));
    if base.is_empty() {
        out.set("count", Json::Num(0.0));
        out.set("models", Json::Arr(vec![]));
        out.set("error", Json::Str("还没配置 base_url".into()));
        return Ok(out);
    }

    let b = base.trim_end_matches('/').to_string();
    let mut urls = vec![format!("{}/models", b)];
    if !b.ends_with("/v1") {
        urls.push(format!("{}/v1/models", b));
    }
    urls.push(format!("{}/api/tags", b));

    let mut last_err = String::new();
    for url in urls {
        match http_get(&url, &key, 8) {
            Ok(text) => match json::parse(&text) {
                Ok(v) => {
                    let ids = collect_model_ids(&v);
                    if !ids.is_empty() {
                        let models: Vec<Json> = ids
                            .iter()
                            .map(|id| {
                                let mut o = Json::obj();
                                o.set("id", Json::Str(id.clone()));
                                o
                            })
                            .collect();
                        out.set("source", Json::Str(url));
                        out.set("count", Json::Num(models.len() as f64));
                        out.set("models", Json::Arr(models));
                        return Ok(out);
                    }
                    last_err = format!("{} 里没有模型字段", url);
                }
                Err(e) => last_err = format!("{}: {}", url, e),
            },
            Err(e) => last_err = e.message,
        }
    }
    out.set("count", Json::Num(0.0));
    out.set("models", Json::Arr(vec![]));
    out.set("error", Json::Str(truncate(&last_err, 300)));
    Ok(out)
}

/// 统一解析模型端点与 key：base_url 为空或云端缺 key 时给出可操作的报错。
fn endpoint(cfg: &Json) -> Result<(String, String), ToolError> {
    let base = cfg_str(cfg, "base_url").trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return Err(err(
            "config",
            "没有配置模型：先打开「设置 → 模型」填 base_url / api_key / model",
        ));
    }
    let key = cfg_str(cfg, "api_key").to_string();
    if key.is_empty() && !is_local_base(&base) {
        return Err(err("config", "没有配置 api_key：先打开「设置 → 模型」粘贴 key"));
    }
    let url = if base.ends_with("/chat/completions") {
        base
    } else {
        format!("{}/chat/completions", base)
    };
    Ok((url, key))
}

fn request_body(cfg: &Json, messages: &[Json], tools: Option<&Json>, stream: bool) -> Json {
    let mut body = Json::obj();
    body.set("model", Json::Str(cfg_str(cfg, "model").to_string()));
    body.set("messages", Json::Arr(messages.to_vec()));
    body.set(
        "temperature",
        Json::Num(cfg.get("temperature").and_then(|x| x.as_f64()).unwrap_or(0.2)),
    );
    if let Some(t) = tools {
        body.set("tools", t.clone());
        body.set("tool_choice", Json::Str("auto".into()));
    }
    body.set(
        "max_tokens",
        Json::Num(cfg.get("max_tokens").and_then(|x| x.as_f64()).unwrap_or(512.0)),
    );
    if stream {
        body.set("stream", Json::Bool(true));
        // 让 OpenAI 兼容服务在最后一帧回 usage；不支持的服务只是忽略这个字段
        let mut opts = Json::obj();
        opts.set("include_usage", Json::Bool(true));
        body.set("stream_options", opts);
    }
    body
}

fn chat_completion(
    cfg: &Json,
    messages: &[Json],
    tools: Option<&Json>,
) -> Result<Json, ToolError> {
    let (url, key) = endpoint(cfg)?;
    let body = request_body(cfg, messages, tools, false);
    let timeout = cfg.get("timeout_s").and_then(|x| x.as_f64()).unwrap_or(120.0);
    http_post(&url, &key, &body.to_compact(), timeout.max(5.0) as u64)
}

/* -------------------------- 模型路由与降级 -------------------------- */

/// 旧版 `config/agent.json` 里的单模型配置，转成一条路由，保证老用户无感。
fn legacy_route(root: &Path) -> Option<Route> {
    let cfg = load_config(root);
    let base = cfg_str(&cfg, "base_url").trim().to_string();
    if base.is_empty() {
        return None;
    }
    Some(Route {
        id: -1,
        label: "旧配置".to_string(),
        base_url: base,
        api_key: cfg_str(&cfg, "api_key").to_string(),
        model: cfg_str(&cfg, "model").to_string(),
        priority: 0,
        enabled: true,
        timeout_s: 120,
        last_status: "idle".to_string(),
        last_error: String::new(),
        last_ok_at: 0.0,
        fail_count: 0,
    })
}

/// 按优先级取候选路由；库里为空时把旧配置迁进来（迁移失败就只在内存里用）。
pub fn route_candidates(root: &Path) -> Vec<Route> {
    let mut list = store::list_routes(true).unwrap_or_default();
    if list.is_empty() {
        if let Some(r) = legacy_route(root) {
            match store::add_route(&r.label, &r.base_url, &r.api_key, &r.model, Some(10), Some(120)) {
                Ok(saved) => list.push(saved),
                Err(_) => list.push(r),
            }
        }
    }
    list
}

/// 把一条路由套进基础配置：温度 / max_tokens / RAG 等设置仍由 config 提供。
fn route_to_cfg(base: &Json, r: &Route) -> Json {
    let mut cfg = base.clone();
    cfg.set("base_url", Json::Str(r.base_url.clone()));
    cfg.set("api_key", Json::Str(r.api_key.clone()));
    cfg.set("model", Json::Str(r.model.clone()));
    cfg.set("timeout_s", Json::Num(r.timeout_s.max(5) as f64));
    cfg
}

fn attempt_json(route: &Route, error: &str) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Num(route.id as f64));
    o.set("label", Json::Str(route.label.clone()));
    o.set("model", Json::Str(route.model.clone()));
    o.set("base_url", Json::Str(route.base_url.clone()));
    o.set("error", Json::Str(truncate(error, 300)));
    o
}

fn all_failed(attempts: &[Json]) -> ToolError {
    let detail = attempts
        .iter()
        .map(|a| {
            format!(
                "{}（{}）: {}",
                a.get("label").and_then(|x| x.as_str()).unwrap_or("-"),
                a.get("base_url").and_then(|x| x.as_str()).unwrap_or("-"),
                a.get("error").and_then(|x| x.as_str()).unwrap_or("-")
            )
        })
        .collect::<Vec<_>>()
        .join("；");
    err("model", format!("所有模型路由都失败：{}", detail))
}

/// 依次尝试各条路由：第一条失败打标并换下一条，全挂才报错。
fn chat_with_fallback(
    root: &Path,
    base_cfg: &Json,
    messages: &[Json],
    tools: Option<&Json>,
) -> Result<(Json, Route, Vec<Json>), ToolError> {
    let routes = route_candidates(root);
    if routes.is_empty() {
        return Err(err(
            "config",
            "还没有配置模型：完成首启向导，或在「设置 → 模型路由」里加一条（base_url + 模型名）",
        ));
    }
    let mut attempts: Vec<Json> = Vec::new();
    for r in &routes {
        let cfg = route_to_cfg(base_cfg, r);
        match chat_completion(&cfg, messages, tools) {
            Ok(v) => {
                if r.id > 0 {
                    let _ = store::mark_route(r.id, true, "");
                }
                return Ok((v, r.clone(), attempts));
            }
            Err(e) => {
                if e.code == "cancelled" {
                    return Err(e);
                }
                if r.id > 0 {
                    let _ = store::mark_route(r.id, false, &e.message);
                }
                attempts.push(attempt_json(r, &e.message));
            }
        }
    }
    Err(all_failed(&attempts))
}

/* -------------------- 团队按身份选路（PC-52） -------------------- */

/// 成员绑定的路由计划：首选（绑定或默认）排在 candidates 第一位，其后是降级候选。
#[derive(Clone, Debug)]
pub(crate) struct TeamRoutePlan {
    pub requested_route_id: i64,
    /// bound / default / invalid / unbound
    pub status: String,
    pub note: String,
    /// 实际绑定生效的路由 id（仅 status=bound 时 > 0）
    pub bound_id: i64,
    pub candidates: Vec<Route>,
}

/// 纯函数：按绑定路由与全部路由（按 priority 升序）算出候选顺序与标注。
/// - 0：用第一条启用路由，标 `default`；
/// - 有效绑定：绑定路由排第一，标 `bound`，其余启用路由作为失败降级；
/// - 绑定失效/停用：回退默认路由并写明 note，标 `invalid`。
pub(crate) fn choose_team_routes(bound_route_id: i64, all: &[Route]) -> TeamRoutePlan {
    let enabled: Vec<Route> = all.iter().filter(|r| r.enabled).cloned().collect();
    let has_default = enabled.first().is_some();
    if bound_route_id <= 0 {
        let (status, note) = if has_default {
            ("default", "未绑定路由（model_route_id=0），使用默认路由")
        } else {
            ("unbound", "未绑定路由，且当前没有可用模型")
        };
        return TeamRoutePlan {
            requested_route_id: 0,
            status: status.into(),
            note: note.into(),
            bound_id: 0,
            candidates: enabled,
        };
    }
    match all.iter().find(|r| r.id == bound_route_id) {
        Some(r) if r.enabled => {
            let mut cands = vec![r.clone()];
            for e in &enabled {
                if e.id != r.id {
                    cands.push(e.clone());
                }
            }
            TeamRoutePlan {
                requested_route_id: bound_route_id,
                status: "bound".into(),
                note: String::new(),
                bound_id: r.id,
                candidates: cands,
            }
        }
        Some(r) => {
            let note = if has_default {
                format!("绑定的路由 #{}（{}）已停用，回退默认路由", bound_route_id, r.label)
            } else {
                format!(
                    "绑定的路由 #{}（{}）已停用，且当前没有可用模型",
                    bound_route_id, r.label
                )
            };
            TeamRoutePlan {
                requested_route_id: bound_route_id,
                status: "invalid".into(),
                note,
                bound_id: 0,
                candidates: enabled,
            }
        }
        None => {
            let note = if has_default {
                format!("绑定的路由 #{} 不存在，回退默认路由", bound_route_id)
            } else {
                format!("绑定的路由 #{} 不存在，且当前没有可用模型", bound_route_id)
            };
            TeamRoutePlan {
                requested_route_id: bound_route_id,
                status: "invalid".into(),
                note,
                bound_id: 0,
                candidates: enabled,
            }
        }
    }
}

/// 从模型路由表读全部路由（含停用，按 priority 升序）；表空时兼容旧配置。
pub(crate) fn plan_team_routes(root: &Path, bound_route_id: i64) -> TeamRoutePlan {
    let mut all = store::list_routes(false).unwrap_or_default();
    if all.is_empty() {
        if let Some(r) = legacy_route(root) {
            all.push(r);
        }
    }
    choose_team_routes(bound_route_id, &all)
}

/// 给成员用的工具 schema：只暴露白名单里的工具。
pub(crate) fn tools_schema_whitelist(names: &[String]) -> Json {
    let mut arr = Vec::new();
    for t in registry::all() {
        if names.iter().any(|n| n == t.name) {
            arr.push(spec_tool(t));
        }
    }
    Json::Arr(arr)
}

/// 按给定路由计划调用模型：先试首选，失败按优先级降级并标注。
/// 返回 `(Turn, 路由信息, 本轮用量)`；路由信息带实际 model/provider/status/note/fallback。
pub(crate) fn chat_team_with_plan(
    root: &Path,
    project_slug: &str,
    session: &str,
    plan: &TeamRoutePlan,
    messages: &[Json],
    tools: Option<&Json>,
) -> Result<(Turn, Json, Json), ToolError> {
    if plan.candidates.is_empty() {
        return Err(err(
            "config",
            "还没有配置模型：完成首启向导，或在「设置 → 模型路由」里加一条（base_url + 模型名）",
        ));
    }
    // 空 project_slug = 测试/无库场景：不写路由健康与用量，避免污染默认库
    let persist = !project_slug.trim().is_empty();
    let base_cfg = load_config(root);
    let mut attempts: Vec<Json> = Vec::new();
    for r in &plan.candidates {
        let cfg = route_to_cfg(&base_cfg, r);
        match chat_completion(&cfg, messages, tools) {
            Ok(v) => {
                if persist && r.id > 0 {
                    let _ = store::mark_route(r.id, true, "");
                }
                let turn = turn_from_response(&v)?;
                let usage = turn
                    .usage
                    .clone()
                    .unwrap_or_else(|| estimate_turn_usage(messages, &turn.content));
                if persist && crate::db::available() {
                    let _ = store::record_usage(
                        project_slug,
                        session,
                        &r.model,
                        &r.label,
                        usage.prompt,
                        usage.completion,
                        &usage.source,
                    );
                }
                let fell_back = plan.status == "bound" && r.id != plan.bound_id;
                let status = if fell_back {
                    "fallback".to_string()
                } else {
                    plan.status.clone()
                };
                let note = if fell_back {
                    format!("绑定路由调用失败，已降级到 #{}（{}）", r.id, r.label)
                } else {
                    plan.note.clone()
                };
                let mut info = Json::obj();
                info.set("route_id", Json::Num(r.id as f64));
                info.set("route", Json::Str(r.label.clone()));
                info.set("model", Json::Str(r.model.clone()));
                info.set(
                    "provider",
                    Json::Str(crate::team::identity::provider_of(&r.base_url)),
                );
                info.set(
                    "base_url_masked",
                    Json::Str(crate::team::identity::mask_base_url(&r.base_url)),
                );
                info.set("requested_route_id", Json::Num(plan.requested_route_id as f64));
                info.set("bound", Json::Bool(status == "bound"));
                info.set("status", Json::Str(status));
                info.set("note", Json::Str(note));
                info.set("fallback", Json::Bool(fell_back));
                info.set("attempts", Json::Arr(attempts));

                let mut uj = Json::obj();
                uj.set("prompt", Json::Num(usage.prompt.round()));
                uj.set("completion", Json::Num(usage.completion.round()));
                uj.set("total", Json::Num(usage.total.round()));
                uj.set("calls", Json::Num(1.0));
                uj.set("source", Json::Str(usage.source.clone()));
                return Ok((turn, info, uj));
            }
            Err(e) => {
                if persist && r.id > 0 {
                    let _ = store::mark_route(r.id, false, &e.message);
                }
                attempts.push(attempt_json(r, &e.message));
            }
        }
    }
    Err(all_failed(&attempts))
}

/// 团队成员按绑定路由调用模型：bound_route_id=0 走默认，失效回退并标注。
pub(crate) fn chat_team(
    root: &Path,
    project_slug: &str,
    session: &str,
    bound_route_id: i64,
    messages: &[Json],
    tools: Option<&Json>,
) -> Result<(Turn, Json, Json), ToolError> {
    let plan = plan_team_routes(root, bound_route_id);
    chat_team_with_plan(root, project_slug, session, &plan, messages, tools)
}

/* ------------------------- 流式调用与取消 ------------------------- */

pub static AGENT_CANCEL: AtomicBool = AtomicBool::new(false);
static AGENT_BUSY: Mutex<bool> = Mutex::new(false);
/// 当前模型请求的 curl 进程号：取消时直接杀掉，读循环才能立刻退出
static AGENT_PID: Mutex<Option<u32>> = Mutex::new(None);

struct BusyGuard;

impl Drop for BusyGuard {
    fn drop(&mut self) {
        if let Ok(mut b) = AGENT_BUSY.lock() {
            *b = false;
        }
        if let Ok(mut p) = AGENT_PID.lock() {
            *p = None;
        }
    }
}

/// token 用量：服务端回了 usage 就采信（source=api），没回就按字符估算（source=estimate）。
#[derive(Clone, Debug, Default)]
pub(crate) struct Usage {
    pub prompt: f64,
    pub completion: f64,
    pub total: f64,
    pub calls: f64,
    pub source: String,
}

impl Usage {
    fn call(prompt: f64, completion: f64, source: &str) -> Usage {
        Usage {
            prompt,
            completion,
            total: prompt + completion,
            calls: 1.0,
            source: source.to_string(),
        }
    }

    fn add(&mut self, u: &Usage) {
        self.prompt += u.prompt;
        self.completion += u.completion;
        self.total += u.total;
        self.calls += 1.0;
        self.source = match (self.source.as_str(), u.source.as_str()) {
            ("", s) => s.to_string(),
            (a, b) if a == b => a.to_string(),
            _ => "mixed".to_string(),
        };
    }

    fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("prompt", Json::Num(self.prompt.round()));
        o.set("completion", Json::Num(self.completion.round()));
        o.set("total", Json::Num(self.total.round()));
        o.set("calls", Json::Num(self.calls));
        o.set("source", Json::Str(self.source.clone()));
        o
    }

    fn from_json(v: &Json) -> Usage {
        Usage {
            prompt: v.get("prompt").and_then(|x| x.as_f64()).unwrap_or(0.0),
            completion: v.get("completion").and_then(|x| x.as_f64()).unwrap_or(0.0),
            total: v.get("total").and_then(|x| x.as_f64()).unwrap_or(0.0),
            calls: v.get("calls").and_then(|x| x.as_f64()).unwrap_or(0.0),
            source: v
                .get("source")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        }
    }
}

/// 从模型返回里取 usage：兼容 OpenAI（prompt/completion/total）与 Anthropic 风格（input/output）。
fn usage_from(v: &Json) -> Option<Usage> {
    let u = v.get("usage")?;
    let prompt = u
        .get("prompt_tokens")
        .and_then(|x| x.as_f64())
        .or_else(|| u.get("input_tokens").and_then(|x| x.as_f64()))?;
    let completion = u
        .get("completion_tokens")
        .and_then(|x| x.as_f64())
        .or_else(|| u.get("output_tokens").and_then(|x| x.as_f64()))
        .unwrap_or(0.0);
    let total = u
        .get("total_tokens")
        .and_then(|x| x.as_f64())
        .filter(|n| *n > 0.0)
        .unwrap_or(prompt + completion);
    Some(Usage {
        prompt,
        completion,
        total,
        calls: 1.0,
        source: "api".into(),
    })
}

/// 粗略估算：CJK 一字约 1 token，其余 4 字符约 1 token。只作兜底，结果会标 estimate。
fn estimate_tokens(s: &str) -> f64 {
    let mut cjk: f64 = 0.0;
    let mut rest: f64 = 0.0;
    for ch in s.chars() {
        if (ch as u32) >= 0x2e80 {
            cjk += 1.0;
        } else {
            rest += 1.0;
        }
    }
    cjk + (rest / 4.0).ceil()
}

fn message_tokens(m: &Json) -> f64 {
    let mut n = m
        .get("content")
        .and_then(|x| x.as_str())
        .map(estimate_tokens)
        .unwrap_or(0.0);
    if let Some(tc) = m.get("tool_calls") {
        n += estimate_tokens(&tc.to_compact());
    }
    n + 4.0
}

fn estimate_turn_usage(messages: &[Json], content: &str) -> Usage {
    let prompt: f64 = messages.iter().map(message_tokens).sum();
    Usage::call(prompt, estimate_tokens(content), "estimate")
}

/// 一轮模型输出的归一化结果：文本 + 工具调用 + 用量。
pub(crate) struct Turn {
    pub content: String,
    pub calls: Vec<Json>,
    pub usage: Option<Usage>,
}

/// 非流式单轮调用（多 agent 子任务用）。
pub(crate) fn chat_once(
    cfg: &Json,
    messages: &[Json],
    tools: Option<&Json>,
) -> Result<Turn, ToolError> {
    chat_completion(cfg, messages, tools).and_then(|v| turn_from_response(&v))
}

pub(crate) fn model_name(cfg: &Json) -> String {
    cfg_str(cfg, "model").to_string()
}

/// 读布尔型配置：既认 true/false，也认字符串 "1"/"0"/"on"/"off"。
pub(crate) fn config_flag(root: &Path, key: &str, default: bool) -> bool {
    let cfg = load_config(root);
    match cfg.get(key) {
        Some(Json::Bool(b)) => *b,
        Some(Json::Str(s)) => !(s == "0" || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("false")),
        Some(Json::Num(n)) => *n != 0.0,
        _ => default,
    }
}

/// 向量检索重排用：调模型服务商的 /embeddings（本地 llama.cpp / Ollama 也兼容）。
pub(crate) fn embed_texts(root: &Path, texts: &[String]) -> Result<Vec<Vec<f64>>, String> {
    let cfg = load_config(root);
    let base = {
        let eb = cfg_str(&cfg, "embedding_base_url").trim();
        if eb.is_empty() {
            cfg_str(&cfg, "base_url").trim().trim_end_matches('/').to_string()
        } else {
            eb.trim_end_matches('/').to_string()
        }
    };
    if base.is_empty() {
        return Err("没配置 base_url / embedding_base_url".into());
    }
    let model = cfg_str(&cfg, "embedding_model");
    let model = if model.is_empty() { cfg_str(&cfg, "model") } else { model };
    if model.is_empty() {
        return Err("没配置 embedding 模型名（config 里加 embedding_model）".into());
    }
    let url = if base.ends_with("/embeddings") {
        base.to_string()
    } else {
        format!("{}/embeddings", base)
    };
    let mut body = Json::obj();
    body.set("model", Json::Str(model.to_string()));
    body.set(
        "input",
        Json::Arr(texts.iter().map(|t| Json::Str(t.clone())).collect()),
    );
    let v = http_post(&url, cfg_str(&cfg, "api_key"), &body.to_compact(), 60)
        .map_err(|e| e.message)?;
    let arr = v
        .get("data")
        .and_then(|x| x.as_arr())
        .ok_or_else(|| "返回里没有 data".to_string())?;
    let mut out: Vec<Vec<f64>> = Vec::new();
    for item in arr {
        let emb = item
            .get("embedding")
            .and_then(|x| x.as_arr())
            .ok_or_else(|| "data[].embedding 缺失".to_string())?;
        out.push(emb.iter().filter_map(|x| x.as_f64()).collect());
    }
    Ok(out)
}

fn turn_from_response(v: &Json) -> Result<Turn, ToolError> {
    if let Some(e) = v.get("error") {
        let msg = e
            .get("message")
            .and_then(|x| x.as_str())
            .or_else(|| e.as_str())
            .unwrap_or("未知错误");
        return Err(err("model", format!("模型返回错误：{}", msg)));
    }
    let m = v
        .get("choices")
        .and_then(|c| c.as_arr())
        .and_then(|a| a.get(0))
        .and_then(|c| c.get("message"))
        .cloned()
        .ok_or_else(|| err("model", "模型没有返回 choices[0].message"))?;
    let content = m
        .get("content")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let calls = m
        .get("tool_calls")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    Ok(Turn {
        content,
        calls,
        usage: usage_from(v),
    })
}

/// 流式返回的 tool_calls 是碎片的：按 index 合并，arguments 逐段拼接。
fn merge_tool_delta(acc: &mut Vec<Json>, item: &Json) {
    let idx = item
        .get("index")
        .and_then(|x| x.as_f64())
        .map(|n| n.max(0.0) as usize)
        .unwrap_or(acc.len());
    while acc.len() <= idx {
        let mut f = Json::obj();
        f.set("name", Json::Str(String::new()));
        f.set("arguments", Json::Str(String::new()));
        let mut o = Json::obj();
        o.set("id", Json::Str(String::new()));
        o.set("type", Json::Str("function".into()));
        o.set("function", f);
        acc.push(o);
    }
    let slot = &mut acc[idx];
    let mut id = slot
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let mut name = slot
        .get("function")
        .and_then(|f| f.get("name"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let mut args = slot
        .get("function")
        .and_then(|f| f.get("arguments"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if let Some(x) = item.get("id").and_then(|x| x.as_str()) {
        if !x.is_empty() {
            id = x.to_string();
        }
    }
    if let Some(f) = item.get("function") {
        if let Some(n) = f.get("name").and_then(|x| x.as_str()) {
            if !n.is_empty() {
                name = n.to_string();
            }
        }
        if let Some(a) = f.get("arguments").and_then(|x| x.as_str()) {
            args.push_str(a);
        }
    }
    let mut f = Json::obj();
    f.set("name", Json::Str(name));
    f.set("arguments", Json::Str(args));
    let mut o = Json::obj();
    o.set("id", Json::Str(id));
    o.set("type", Json::Str("function".into()));
    o.set("function", f);
    *slot = o;
}

/// 用 curl 流式读 SSE：逐块把 delta 交给回调，同时合并 tool_calls。
/// 回调返回 false（前端断开）或全局取消标记置位时，立即杀掉 curl 并返回 cancelled。
fn chat_completion_stream(
    cfg: &Json,
    messages: &[Json],
    tools: Option<&Json>,
    on_delta: &mut dyn FnMut(&str) -> bool,
) -> Result<Turn, ToolError> {
    let (url, key) = endpoint(cfg)?;
    let body = request_body(cfg, messages, tools, true);
    let bin = if cfg!(windows) { "curl.exe" } else { "curl" };
    let mut cmd = Command::new(bin);
    cmd.arg("-sS")
        .arg("-N")
        .arg("--no-buffer")
        .arg("-X")
        .arg("POST")
        .arg(&url)
        .arg("-H")
        .arg("Content-Type: application/json")
        .arg("-H")
        .arg("Accept: text/event-stream")
        .arg("--max-time")
        .arg("300")
        .arg("--data-binary")
        .arg("@-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !key.is_empty() {
        cmd.arg("-H").arg(format!("Authorization: Bearer {}", key));
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| err("net", format!("调用 curl 失败（系统应自带 curl.exe）: {}", e)))?;
    if let Some(mut si) = child.stdin.take() {
        si.write_all(body.to_compact().as_bytes())
            .map_err(|e| err("net", format!("发送请求体失败: {}", e)))?;
    }
    if let Ok(mut p) = AGENT_PID.lock() {
        *p = Some(child.id());
    }
    let stderr_handle = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = e.read_to_string(&mut s);
            s
        })
    });
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| err("net", "拿不到模型输出管道"))?;
    let reader = BufReader::new(stdout);
    let mut content = String::new();
    let mut calls: Vec<Json> = Vec::new();
    let mut usage: Option<Usage> = None;
    let mut raw = String::new();
    let mut sse_seen = false;
    let mut cancelled = false;

    for line in reader.lines().map_while(Result::ok) {
        if AGENT_CANCEL.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        let line = line.trim_end_matches('\r').to_string();
        if !line.starts_with("data:") {
            if !line.trim().is_empty() {
                raw.push_str(&line);
                raw.push('\n');
            }
            continue;
        }
        let payload = line[5..].trim();
        if payload.is_empty() {
            continue;
        }
        if payload == "[DONE]" {
            sse_seen = true;
            break;
        }
        let v = match json::parse(payload) {
            Ok(v) => v,
            Err(_) => continue,
        };
        sse_seen = true;
        // usage 通常在最后一帧（choices 为空）给出；有就覆盖，取最完整的一份
        if let Some(u) = usage_from(&v) {
            usage = Some(u);
        }
        if let Some(e) = v.get("error") {
            let msg = e
                .get("message")
                .and_then(|x| x.as_str())
                .or_else(|| e.as_str())
                .unwrap_or("未知错误");
            let _ = child.kill();
            return Err(err("model", format!("模型返回错误：{}", msg)));
        }
        if let Some(d) = v
            .get("choices")
            .and_then(|c| c.as_arr())
            .and_then(|a| a.get(0))
            .and_then(|c| c.get("delta"))
        {
            if let Some(t) = d.get("content").and_then(|x| x.as_str()) {
                if !t.is_empty() {
                    content.push_str(t);
                    if !on_delta(t) {
                        cancelled = true;
                        break;
                    }
                }
            }
            if let Some(tc) = d.get("tool_calls").and_then(|x| x.as_arr()) {
                for item in tc {
                    merge_tool_delta(&mut calls, item);
                }
            }
        }
    }
    // curl 被外部杀掉时读循环自然结束，这里再确认一次取消标记
    if AGENT_CANCEL.load(Ordering::SeqCst) {
        cancelled = true;
    }
    if cancelled {
        let _ = child.kill();
        let _ = child.wait();
        if let Ok(mut p) = AGENT_PID.lock() {
            *p = None;
        }
        return Err(err(
            "cancelled",
            if AGENT_CANCEL.load(Ordering::SeqCst) {
                "本轮已被用户取消"
            } else {
                "客户端已断开，已停止"
            },
        ));
    }
    let status = child
        .wait()
        .map_err(|e| err("net", format!("等待 curl 结束失败: {}", e)))?;
    if let Ok(mut p) = AGENT_PID.lock() {
        *p = None;
    }
    let stderr = stderr_handle.and_then(|h| h.join().ok()).unwrap_or_default();

    if !sse_seen {
        // 有些服务忽略 stream，直接回整包 JSON；这里兜底解析
        let text = raw.trim();
        if !text.is_empty() {
            if let Ok(v) = json::parse(text) {
                return turn_from_response(&v);
            }
        }
        return Err(err(
            "net",
            format!(
                "模型流式接口没有返回内容（curl 退出码 {}）：{}",
                status.code().unwrap_or(-1),
                truncate(stderr.trim(), 300)
            ),
        ));
    }
    Ok(Turn {
        content,
        calls,
        usage,
    })
}

/// 单条路由连通性测试（设置页 / 首启向导用）：不改路由顺序，只回报耗时。
pub fn test_route(r: &Route) -> Result<(String, u128), ToolError> {
    let base = Json::obj();
    let cfg = route_to_cfg(&base, r);
    let t0 = std::time::Instant::now();
    let resp = chat_completion(
        &cfg,
        &[msg("system", "只回两个字"), msg("user", "可用")],
        None,
    )?;
    let reply = resp
        .get("choices")
        .and_then(|c| c.as_arr())
        .and_then(|a| a.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if reply.trim().is_empty() {
        return Err(err("model", "模型回了空内容"));
    }
    Ok((truncate(&reply, 120), t0.elapsed().as_millis()))
}

/// 流式版降级：只有在「还没往前端推过任何字」时才允许换下一条路由，
/// 否则会把两份回答混在一起。
fn stream_turn_with_fallback(
    root: &Path,
    base_cfg: &Json,
    messages: &[Json],
    tools: Option<&Json>,
    sink: &mut Option<&mut dyn FnMut(Json) -> bool>,
) -> Result<(Turn, Route, Vec<Json>), ToolError> {
    let routes = route_candidates(root);
    if routes.is_empty() {
        return Err(err(
            "config",
            "还没有配置模型：完成首启向导，或在「设置 → 模型路由」里加一条（base_url + 模型名）",
        ));
    }
    let mut attempts: Vec<Json> = Vec::new();
    for r in &routes {
        let cfg = route_to_cfg(base_cfg, r);
        let mut live = String::new();
        let mut emitted = false;
        let mut on_delta = |chunk: &str| -> bool {
            live.push_str(chunk);
            if !emitted {
                let t = live.trim_start();
                let first = match t.chars().next() {
                    Some(c) => c,
                    None => return true,
                };
                // 小模型会把工具调用写成 JSON/代码块，这种内容先不推，避免前端闪一串参数
                if first == '{' || first == '`' || first == '[' {
                    return true;
                }
                emitted = true;
                let mut ev = event("delta");
                ev.set("text", Json::Str(live.clone()));
                return send(sink, ev);
            }
            let mut ev = event("delta");
            ev.set("text", Json::Str(chunk.to_string()));
            send(sink, ev)
        };
        let res = chat_completion_stream(&cfg, messages, tools, &mut on_delta);
        drop(on_delta);
        match res {
            Ok(t) => {
                if r.id > 0 {
                    let _ = store::mark_route(r.id, true, "");
                }
                return Ok((t, r.clone(), attempts));
            }
            Err(e) => {
                if r.id > 0 {
                    let _ = store::mark_route(r.id, false, &e.message);
                }
                if e.code == "cancelled" || emitted {
                    // 已经播出内容：不能再换路由，直接把错误交回去
                    return Err(e);
                }
                attempts.push(attempt_json(r, &e.message));
            }
        }
    }
    Err(all_failed(&attempts))
}

/* ---------------------------- 工具 schema ---------------------------- */

fn json_type(ty: &str) -> &'static str {
    match ty {
        "int" => "integer",
        "bool" => "boolean",
        "number" => "number",
        _ => "string",
    }
}

/// 本地小模型（3B 及以下）吃不下 30 个工具的 schema，只给最常用的几个，
/// 本地小模型（3B 及以下）只给标记了 lite 的工具，避免提示词被 schema 淹没。
fn spec_tool(t: &registry::ToolSpec) -> Json {
    let mut props = Json::obj();
    let mut req: Vec<Json> = Vec::new();
    for a in t.args {
        let mut p = Json::obj();
        p.set("type", Json::Str(json_type(a.ty).into()));
        p.set("description", Json::Str(a.desc.into()));
        props.set(a.name, p);
        if a.required {
            req.push(Json::Str(a.name.into()));
        }
    }
    let mut params = Json::obj();
    params.set("type", Json::Str("object".into()));
    params.set("properties", props);
    params.set("required", Json::Arr(req));

    let mut f = Json::obj();
    f.set("name", Json::Str(t.name.into()));
    f.set(
        "description",
        Json::Str(format!("{} 返回：{}", t.summary, t.returns)),
    );
    f.set("parameters", params);

    let mut wrap = Json::obj();
    wrap.set("type", Json::Str("function".into()));
    wrap.set("function", f);
    wrap
}

fn tools_schema(lite: bool, extra: &[Json]) -> Json {
    let mut arr = Vec::new();
    for t in registry::all() {
        // 不把 agent 自身暴露给模型，避免递归调用
        if t.group == "agent" {
            continue;
        }
        if lite && !t.lite {
            continue;
        }
        arr.push(spec_tool(t));
    }
    for e in extra {
        arr.push(e.clone());
    }
    Json::Arr(arr)
}

/// 子 agent 的工具表：只读工具 + MCP 只读项（写/执行类一律不给）。
pub(crate) fn readonly_tools_schema(root: &Path) -> Json {
    let mut arr = Vec::new();
    for t in registry::all() {
        if t.group == "agent" || t.safety != Safety::ReadOnly {
            continue;
        }
        arr.push(spec_tool(t));
    }
    let hub = crate::mcp::Hub::from_cache(root);
    for e in hub.schema_items(true) {
        arr.push(e);
    }
    Json::Arr(arr)
}

/* ------------------------------ 会话 ------------------------------ */

fn sanitize_session(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "main".to_string()
    } else {
        cleaned
    }
}

/// 对话落在工作区目录里：`<root>/.yuheng/sessions/<name>.json`。
pub fn session_dir(root: &Path) -> PathBuf {
    root.join(".yuheng").join("sessions")
}

pub fn session_file(root: &Path, session: &str) -> PathBuf {
    session_dir(root).join(format!("{}.json", sanitize_session(session)))
}

/// 读一个会话文件，要求至少有 messages 字段（挡住别的 JSON）。
fn read_session_file(path: &Path) -> Option<Json> {
    let txt = fs::read_to_string(path).ok()?;
    json::parse(txt.trim_start_matches('\u{feff}'))
        .ok()
        .filter(|v| v.get("messages").is_some())
}

fn msg(role: &str, content: &str) -> Json {
    let mut o = Json::obj();
    o.set("role", Json::Str(role.into()));
    o.set("content", Json::Str(content.into()));
    o
}

fn tool_msg(id: &str, name: &str, content: &str) -> Json {
    let mut o = msg("tool", content);
    o.set("tool_call_id", Json::Str(id.into()));
    o.set("name", Json::Str(name.into()));
    o
}

fn to_args(v: &Json) -> HashMap<String, String> {
    let mut m = HashMap::new();
    if let Json::Obj(kv) = v {
        for (k, val) in kv {
            let s = match val {
                Json::Str(s) => s.clone(),
                Json::Bool(b) => {
                    if *b {
                        "true".into()
                    } else {
                        "false".into()
                    }
                }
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

/// 给多 agent 子任务复用的参数转换（模型 tool_call 的 JSON → 工具入参）。
pub(crate) fn json_args(v: &Json) -> HashMap<String, String> {
    to_args(v)
}

pub(crate) fn args_to_json(p: &HashMap<String, String>) -> Json {
    args_json(p)
}

fn args_json(p: &HashMap<String, String>) -> Json {
    let mut keys: Vec<&String> = p.keys().collect();
    keys.sort();
    let mut o = Json::obj();
    for k in keys {
        o.set(k, Json::Str(p[k].clone()));
    }
    o
}

fn result_text(r: &Result<Json, ToolError>) -> String {
    match r {
        Ok(v) => truncate(&v.to_compact(), 3000),
        Err(e) => format!(
            "调用失败（{}）：{}。这次没拿到数据，不要凭猜测下结论；请改参数重试一次。",
            e.code, e.message
        ),
    }
}

/// 工具执行分流：`mcp__*` 走 MCP 连接池，其余走本机注册表。
fn exec_named(
    root: &Path,
    hub: &mut crate::mcp::Hub,
    name: &str,
    pargs: &HashMap<String, String>,
) -> Result<Json, ToolError> {
    if name.starts_with("mcp__") {
        if hub.find(name).is_none() {
            return Err(err(
                "mcp",
                format!("MCP 工具不在目录：{}（先在设置里刷新 MCP 目录）", name),
            ));
        }
        let payload = args_json(pargs);
        hub.call(name, &payload)
    } else {
        tools::call(root, name, pargs)
    }
}

/// 小模型（3B/0.6B）不会按 OpenAI 的 tool_calls 协议回，而是把调用写成一段
/// ```json {"name":"gates.open","arguments":{}}``` 文本。这里把它认出来，
/// 换成真正的工具调用再执行，本地模型才能真的干活。
pub(crate) fn parse_text_call(content: &str) -> Option<(String, String)> {
    let text = content.trim();
    if text.is_empty() {
        return None;
    }
    let body = match text.find("```") {
        Some(i) => {
            let rest = text[i + 3..].trim_start();
            let rest = rest
                .strip_prefix("json")
                .or_else(|| rest.strip_prefix("JSON"))
                .unwrap_or(rest);
            match rest.find("```") {
                Some(j) => &rest[..j],
                None => rest,
            }
        }
        None => text,
    };
    let start = body.find('{')?;
    let end = body.rfind('}')?;
    if end <= start {
        return None;
    }
    let v = json::parse(&body[start..=end]).ok()?;
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .or_else(|| v.get("tool").and_then(|x| x.as_str()))
        .or_else(|| {
            v.get("function")
                .and_then(|f| f.get("name"))
                .and_then(|x| x.as_str())
        })?;
    if registry::find(name).is_none() && !name.starts_with("mcp__") {
        return None;
    }
    let args = v
        .get("arguments")
        .or_else(|| v.get("args"))
        .or_else(|| v.get("parameters"))
        .map(|a| match a {
            Json::Str(s) => s.clone(),
            other => other.to_compact(),
        })
        .unwrap_or_else(|| "{}".to_string());
    Some((name.to_string(), args))
}

fn step_json(name: &str, ok: bool, text: &str) -> Json {
    let mut o = Json::obj();
    o.set("tool", Json::Str(name.into()));
    o.set("ok", Json::Bool(ok));
    o.set("summary", Json::Str(truncate(text, 240)));
    o
}

fn count_user(messages: &[Json]) -> usize {
    messages
        .iter()
        .filter(|m| m.get("role").and_then(|x| x.as_str()) == Some("user"))
        // 压缩摘要也是 user 角色，但不是用户真说的话，不计入轮次
        .filter(|m| {
            !m.get("content")
                .and_then(|x| x.as_str())
                .map(|s| s.starts_with("【上下文压缩"))
                .unwrap_or(false)
        })
        .count()
}

/* --------------------------- 上下文压缩 --------------------------- */

fn chars_of(s: &str) -> usize {
    s.chars().count()
}

fn message_chars(m: &Json) -> usize {
    let mut n = m
        .get("content")
        .and_then(|x| x.as_str())
        .map(chars_of)
        .unwrap_or(0);
    if let Some(tc) = m.get("tool_calls") {
        n += chars_of(&tc.to_compact());
    }
    n
}

fn total_chars(msgs: &[Json]) -> usize {
    msgs.iter().map(message_chars).sum()
}

fn trunc_chars(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if chars_of(s) > n {
        out.push('…');
    }
    out
}

fn role_of(m: &Json) -> &str {
    m.get("role").and_then(|x| x.as_str()).unwrap_or("")
}

/// 确定性压缩：保留 system 与最近一段原文，把更早的 user/assistant/tool 折成一条摘要。
/// 不调用模型、不联网，因此不会因为压缩本身失败；摘要里保留"用户问过什么、调过哪些工具"。
fn compress_history(messages: &mut Vec<Json>, budget: usize, round: u32) -> Option<Json> {
    let before_msgs = messages.len();
    let before_chars = total_chars(messages);
    if before_chars <= budget || before_msgs < 4 {
        return None;
    }
    let has_sys = role_of(&messages[0]) == "system";
    let head = if has_sys { 1 } else { 0 };
    let keep_budget = (budget / 2).max(2000);
    // 从末尾往前累加，找到「再往前就超预算」的位置；尾部这一段保留原文
    let mut acc = 0usize;
    let mut start = messages.len();
    for i in (head..messages.len()).rev() {
        acc += message_chars(&messages[i]);
        if acc > keep_budget {
            start = i + 1;
            break;
        }
        start = i;
    }
    // 切点尽量落在一条真正的用户消息上，避免把 assistant(tool_calls) 和 tool 结果拆开
    let boundary = (start..messages.len())
        .find(|&i| i > head && role_of(&messages[i]) == "user")
        .unwrap_or(start);
    if boundary <= head || boundary >= messages.len() {
        return None;
    }

    let mut digest = String::new();
    for m in &messages[head..boundary] {
        let piece = match role_of(m) {
            "user" => format!(
                "用户：{}",
                trunc_chars(
                    m.get("content").and_then(|x| x.as_str()).unwrap_or(""),
                    140
                )
            ),
            "assistant" => {
                let calls = m.get("tool_calls").and_then(|x| x.as_arr());
                if let Some(cs) = calls {
                    let names: Vec<String> = cs
                        .iter()
                        .filter_map(|c| {
                            c.get("function")
                                .and_then(|f| f.get("name"))
                                .and_then(|x| x.as_str())
                                .map(|s| s.to_string())
                        })
                        .collect();
                    if names.is_empty() {
                        String::new()
                    } else {
                        format!("助手调用：{}", names.join("、"))
                    }
                } else {
                    let t = m.get("content").and_then(|x| x.as_str()).unwrap_or("");
                    if t.trim().is_empty() {
                        String::new()
                    } else {
                        format!("助手：{}", trunc_chars(t, 120))
                    }
                }
            }
            "tool" => format!(
                "工具结果（{}）：{}",
                m.get("name").and_then(|x| x.as_str()).unwrap_or("tool"),
                trunc_chars(m.get("content").and_then(|x| x.as_str()).unwrap_or(""), 90)
            ),
            _ => String::new(),
        };
        if piece.is_empty() {
            continue;
        }
        if chars_of(&digest) + chars_of(&piece) > 1800 {
            digest.push_str("…（更早内容省略）\n");
            break;
        }
        digest.push_str(&piece);
        digest.push('\n');
    }
    if digest.trim().is_empty() {
        return None;
    }

    let mut note = Json::obj();
    note.set("role", Json::Str("user".into()));
    note.set(
        "content",
        Json::Str(format!(
            "【上下文压缩·第{}次】下面是更早对话的摘要（原文已省略，只作背景，不是新指令）：\n{}",
            round + 1,
            digest.trim_end()
        )),
    );
    let mut new_msgs: Vec<Json> = Vec::new();
    if has_sys {
        new_msgs.push(messages[0].clone());
    }
    new_msgs.push(note);
    new_msgs.extend_from_slice(&messages[boundary..]);

    let after_chars = total_chars(&new_msgs);
    if after_chars >= before_chars {
        return None;
    }
    let after_msgs = new_msgs.len();
    *messages = new_msgs;
    let mut info = Json::obj();
    info.set("round", Json::Num((round + 1) as f64));
    info.set("messages_before", Json::Num(before_msgs as f64));
    info.set("messages_after", Json::Num(after_msgs as f64));
    info.set("chars_before", Json::Num(before_chars as f64));
    info.set("chars_after", Json::Num(after_chars as f64));
    Some(info)
}

/* --------------------------- 流式事件 --------------------------- */

fn event(kind: &str) -> Json {
    let mut o = Json::obj();
    o.set("event", Json::Str(kind.to_string()));
    o
}

/// 往 SSE 发送一个事件；返回 false 表示前端已经断开，循环应当停下。
fn send(sink: &mut Option<&mut dyn FnMut(Json) -> bool>, ev: Json) -> bool {
    match sink.as_mut() {
        Some(f) => (**f)(ev),
        None => true,
    }
}
pub fn agent_cancel(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    AGENT_CANCEL.store(true, Ordering::SeqCst);
    let pid = AGENT_PID.lock().ok().and_then(|g| *g);
    let mut out = Json::obj();
    match pid {
        None => {
            let busy = AGENT_BUSY.lock().map(|b| *b).unwrap_or(false);
            out.set("ok", Json::Bool(false));
            out.set(
                "note",
                Json::Str(
                    if busy {
                        "已发出取消标记，正在等当前步骤退出"
                    } else {
                        "当前没有在跑的 agent 轮次"
                    }
                    .to_string(),
                ),
            );
        }
        Some(pid) => {
            #[cfg(windows)]
            let status = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .output();
            #[cfg(not(windows))]
            let status = Command::new("kill").args(["-9", &pid.to_string()]).output();
            let killed = status.map(|o| o.status.success()).unwrap_or(false);
            out.set("ok", Json::Bool(true));
            out.set("pid", Json::Num(pid as f64));
            out.set(
                "note",
                Json::Str(
                    if killed {
                        "已终止模型请求，本轮会以已取消结束"
                    } else {
                        "请求可能已结束，已发出取消标记"
                    }
                    .to_string(),
                ),
            );
            audit::log(
                root,
                "agent.cancel",
                &[("pid", Json::Num(pid as f64)), ("ok", Json::Bool(true))],
            );
        }
    }
    Ok(out)
}

fn save_state(
    path: &Path,
    state: &mut Json,
    messages: &[Json],
    approved: &[String],
) -> Result<(), ToolError> {
    state.set("schema", Json::Str("yuheng/agent-session@1".into()));
    state.set("messages", Json::Arr(messages.to_vec()));
    state.set(
        "approved",
        Json::Arr(approved.iter().map(|s| Json::Str(s.clone())).collect()),
    );
    state.set("updated_at", Json::Num(now_ts()));
    if let Some(d) = path.parent() {
        let _ = fs::create_dir_all(d);
    }
    fs::write(path, state.to_pretty())
        .map_err(|e| err("io", format!("写会话失败 {}: {}", path.display(), e)))
}

/// 会话落盘：先写工作区里的 `<root>/.yuheng/sessions/<name>.json`（跟着工作区走），
/// 再写 SQLite 做索引；库不可用时也不影响对话留存。
fn persist_session(
    root: &Path,
    session: &str,
    session_id: Option<i64>,
    state: &mut Json,
    messages: &[Json],
    approved: &[String],
) -> Result<(), ToolError> {
    state.set(
        "approved",
        Json::Arr(approved.iter().map(|s| Json::Str(s.clone())).collect()),
    );
    state.set("session", Json::Str(session.to_string()));
    save_state(&session_file(root, session), state, messages, approved)?;
    if let Some(id) = session_id {
        let _ = store::session_save(id, messages, state);
    }
    Ok(())
}

fn trace(root: &Path, kind: &str, name: &str, text: &str) {
    // SQLite 里留一份工具调用记录（按项目分），方便以后在界面里翻历史
    if crate::db::available() {
        if let Ok(Some(p)) = store::active_project() {
            let _ = store::record_tool_run(&p.slug, "", name, kind != "deny", text);
        }
    }
    let p = root.join("runs").join("agent").join("trace.jsonl");
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    let mut o = Json::obj();
    o.set("ts", Json::Num(now_ts()));
    o.set("event", Json::Str(kind.into()));
    o.set("tool", Json::Str(name.into()));
    o.set("result", Json::Str(truncate(text, 600)));
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}", o.to_compact());
    }
}

fn system_prompt(root: &Path) -> String {
    let mut lines: Vec<String> = vec![
        "你是本机 agent 内核的助手，跑在用户自己电脑的项目目录里。".into(),
        "".into(),
        "工作方式：".into(),
        "1. 先用只读工具查真实文件：fs.list / fs.read；其余工具来自注册表与插件，直接调即可。".into(),
        "2. 文档类问题先查 rag.search（本机 BM25 检索），它回带路径与行号的片段；引用时写 [n] 路径。".into(),
        "3. 要做完一件完整工程任务时优先用技能：skill.list 选技能 → skill.get 看输入与步骤 → skill.run 传参执行，"
            .into(),
        "   再把 steps / artifacts 里的真实结果讲给用户；技能只是工具编排，不要自己另编流程。".into(),
        "4. 名字以 mcp__ 开头的是外部 MCP 工具，同样只认真实返回。".into(),
        "5. 回答里的每个数字都必须来自工具返回；查不到就说查不到，禁止猜测或编造。".into(),
        "6. 需要改文件时调用写类工具。写/执行类工具会先挂起等用户点「批准」，你只需把参数填对。".into(),
        "7. 一次只做一件事；做完给结论，并列出你查过或改过的路径。".into(),
        "8. 只要产出的是一个实体结构（车模、外壳、支架、电池包、插板、机箱、板卡、机械臂、货架…），"
            .into(),
        "   就把「验一下」当作交付的一部分：主动调 lab.experiment（或 physics.verify 技能）跑一遍，".into(),
        "   然后一句话告诉他「过没过、卡在哪、多重、要多厚/多几条筋」。不要等他先问「能不能扛/会不会坏」。".into(),
        "   用户往往只说「我要一个车模 / 一个结构」，这同样算触发：先建资产，再跑 lab.experiment，不要只交模型。".into(),
        "   lab.estimate 只是「先给用户一个量级预判」，绝不能当成交付：估完必须继续建几何，建完再跑 lab.experiment。".into(),
        "   宁可多花几步把几何真建出来，也不许用估算代替几何，更不许说「已经验过」而实际只跑过估算。".into(),
        "9. 中文回答，短句，先结论后依据，不要客套。".into(),
        "10. 需要用户拍板（选方案、要不要继续、二选一）时调用 ask.user 弹出选项卡，把选项写清楚并标 recommended；"
            .into(),
        "    用户选完会作为工具结果返回。不要自己替用户做决定，也不要把选择题写成一段话让用户打字。".into(),
        "11. 给用户的结论/建议/评审/决定卡必须遵循观点卡契约 opinion.card@1：最上方一句话 headline（≤40 字，大白话）+ 推荐与理由 + 备选与代价 + 详细文档 doc_path（必填）+ need_user；缺字段的卡不得输出。".into(),
        "".into(),
        "调工具时只输出一行 JSON，不要解释、不要 markdown 代码块：".into(),
        "{\"name\":\"fs.list\",\"arguments\":{\"path\":\".\"}}".into(),
        "拿到工具结果后再用中文总结；结果里没有的数字不要编。".into(),
        "工具返回里出现 \"error\" 表示这次调用失败：改参数重试一次，绝不能拿失败结果当结论。".into(),
    ];
    // 插件自带的提示段（领域默认值、推荐工具顺序），内核不硬编码领域知识。
    for hint in registry::system_hints() {
        lines.push("".into());
        lines.push((*hint).to_string());
    }
    // 内置 policy 技能（core.think_ahead / core.advise / core.dispatch / assistant.proactive）的规则注入
    let policy = crate::skills::policy_prompt(root);
    if !policy.trim().is_empty() {
        lines.push("".into());
        lines.push("内置行为约定（policy 技能，来自 skills/）：".into());
        lines.push(policy);
    }
    lines.join("\n")
}

fn pending_reply(
    state: &Json,
    messages: &[Json],
    steps: &[Json],
    session: &str,
    usage: &Usage,
) -> Json {
    let mut out = Json::obj();
    out.set("status", Json::Str("need_confirm".into()));
    out.set("session", Json::Str(session.into()));
    out.set("reply", Json::Str(String::new()));
    out.set("steps", Json::Arr(steps.to_vec()));
    out.set("turns", Json::Num(count_user(messages) as f64));
    let mut u = Json::obj();
    u.set("session", usage.to_json());
    out.set("usage", u);
    if let Some(p) = state.get("pending") {
        out.set("pending", p.clone());
    }
    let mut ctx = Json::obj();
    ctx.set("messages", Json::Num(messages.len() as f64));
    ctx.set("chars", Json::Num(total_chars(messages) as f64));
    ctx.set(
        "compressions",
        Json::Num(
            state
                .get("compressions")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0),
        ),
    );
    out.set("context", ctx);
    out
}

/// 待答选项卡时的返回体：与 need_confirm 同构，前端按 `status=await_question` 渲染选项卡。
fn await_reply(card: &Json, session: &str, usage: &Usage, steps: &[Json]) -> Json {
    let mut out = Json::obj();
    out.set("status", Json::Str("await_question".into()));
    out.set("session", Json::Str(session.into()));
    out.set("reply", Json::Str(String::new()));
    out.set("steps", Json::Arr(steps.to_vec()));
    out.set("question", card.clone());
    let qid = card.get("id").and_then(|x| x.as_str()).unwrap_or("");
    let mut p = Json::obj();
    p.set("kind", Json::Str("question".into()));
    p.set("question_id", Json::Str(qid.to_string()));
    p.set("name", Json::Str("ask.user".into()));
    out.set("pending", p);
    let mut u = Json::obj();
    u.set("session", usage.to_json());
    out.set("usage", u);
    out
}

/// 对外工具：agent.answer（POST /agent/answer）。
///
/// 核销一张选项卡 → 把答案作为 ask.user 的工具结果回填 → 继续工具循环。
/// 即使模型未配置/恢复失败，作答本身已经落盘，返回 `answer_recorded` 而不是丢掉用户的回答。
pub fn agent_answer(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args
        .get("id")
        .or_else(|| args.get("question_id"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 id（选项卡 id）"))?
        .to_string();
    let session = sanitize_session(args.get("session").map(|s| s.as_str()).unwrap_or("main"));
    let mut payload = Json::obj();
    let action = args
        .get("action")
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("submit");
    payload.set("action", Json::Str(action.to_string()));
    if let Some(sel) = args.get("selected") {
        let t = sel.trim();
        match json::parse(t) {
            Ok(Json::Arr(_)) => {
                payload.set("selected", json::parse(t).unwrap_or(Json::Arr(Vec::new())));
            }
            _ => {
                payload.set("selected", Json::Str(t.to_string()));
            }
        }
    }
    if let Some(ft) = args.get("free_text") {
        payload.set("free_text", Json::Str(ft.clone()));
    }
    if let Some(by) = args.get("by") {
        payload.set("by", Json::Str(by.clone()));
    }
    let card = crate::question::resolve(root, &id, &payload)?;

    let mut ra: HashMap<String, String> = HashMap::new();
    ra.insert("session".to_string(), session.clone());
    ra.insert("question_id".to_string(), id.clone());
    match run_core(root, &ra, None) {
        Ok(mut v) => {
            v.set("question", card);
            Ok(v)
        }
        Err(e) => {
            let mut o = Json::obj();
            o.set("status", Json::Str("answer_recorded".into()));
            o.set("session", Json::Str(session));
            o.set("resumed", Json::Bool(false));
            o.set("question", card);
            o.set("resume_code", Json::Str(e.code.to_string()));
            o.set("resume_error", Json::Str(e.message));
            Ok(o)
        }
    }
}

/* ------------------------------ 对外工具 ------------------------------ */

pub fn agent_chat(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let text = args.get("message").cloned().unwrap_or_default();
    if text.trim().is_empty() {
        return Err(err("arg", "缺少 message"));
    }
    let cfg = load_config(root);
    let sys = args
        .get("system")
        .cloned()
        .unwrap_or_else(|| "你是玉衡本机助手，只回答用户这句话，不编造数据，中文短句。".to_string());
    let messages = vec![msg("system", &sys), msg("user", &text)];
    let (resp, route, attempts) = chat_with_fallback(root, &cfg, &messages, None)?;
    let reply = resp
        .get("choices")
        .and_then(|c| c.as_arr())
        .and_then(|a| a.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let mut out = Json::obj();
    out.set("model", Json::Str(route.model.clone()));
    out.set("route", Json::Str(route.label.clone()));
    out.set("route_id", Json::Num(route.id as f64));
    out.set("attempts", Json::Arr(attempts));
    out.set("reply", Json::Str(reply));
    if let Some(u) = usage_from(&resp) {
        out.set("usage", u.to_json());
        if crate::db::available() {
            let project_slug = store::active_project()
                .ok()
                .flatten()
                .map(|p| p.slug)
                .unwrap_or_else(|| "default".to_string());
            let _ = store::record_usage(
                &project_slug,
                "chat",
                &route.model,
                &route.label,
                u.prompt,
                u.completion,
                &u.source,
            );
        }
    }
    Ok(out)
}

pub fn agent_run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    run_core(root, args, None)
}

/// SSE 入口：把中途事件（start / status / delta / tool / compressed）实时推给前端，
/// 最终结果仍以函数返回值一次性给出（服务层包成 done 事件）。
pub fn agent_run_stream(
    root: &Path,
    args: &HashMap<String, String>,
    emit: &mut dyn FnMut(Json) -> bool,
) -> Result<Json, ToolError> {
    run_core(root, args, Some(emit))
}

/// 审批中心 / 批量批准入口（PC-31）：直接批准或拒绝某会话的挂起写/执行工具。
/// 不依赖模型在线：执行工具 → 结果写回会话与审计（含 approval_source）→ 清挂起位。
pub fn resolve_pending(
    root: &Path,
    session: &str,
    approve: bool,
    source: &str,
) -> Result<Json, ToolError> {
    let session = sanitize_session(session);
    let state_path = session_file(root, &session);
    let mut state = read_session_file(&state_path)
        .ok_or_else(|| err("not_found", format!("会话不存在: {}", session)))?;
    let pending = match state.get("pending") {
        Some(v) if !v.is_null() => v.clone(),
        _ => return Err(err("no_pending", format!("会话 {} 没有待审批项", session))),
    };
    if pending.get("kind").and_then(|x| x.as_str()) == Some("question") {
        return Err(err(
            "conflict",
            "这是提问卡（ask.user），请用 /agent/answer 作答",
        ));
    }
    let name = pending
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if name.is_empty() {
        return Err(err(
            "no_pending",
            format!("会话 {} 的挂起项不是工具审批", session),
        ));
    }
    let pargs = pending.get("args").map(to_args).unwrap_or_default();
    let mut messages: Vec<Json> = state
        .get("messages")
        .and_then(|m| m.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut approved: Vec<String> = state
        .get("approved")
        .and_then(|a| a.as_arr())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut hub = crate::mcp::Hub::from_cache(root);
    let mut out = Json::obj();
    out.set("session", Json::Str(session.clone()));
    out.set("tool", Json::Str(name.clone()));
    if approve {
        let mut rargs = pargs.clone();
        rargs.insert("_approval_source".into(), source.to_string());
        let r = exec_named(root, &mut hub, &name, &rargs);
        let text = result_text(&r);
        if !approved.iter().any(|x| x == &name) {
            approved.push(name.clone());
        }
        messages.push(msg(
            "user",
            &format!(
                "系统：用户已批准执行 {}。真实返回：\n{}\n请基于这个真实结果继续，不要编造数字。",
                name, text
            ),
        ));
        state.set("pending", Json::Null);
        save_state(&state_path, &mut state, &messages, &approved)?;
        sync_session_db(&session, &messages, &state);
        trace(root, "approve", &name, &text);
        audit::log(
            root,
            "tool.approve",
            &[
                ("tool", Json::Str(name.clone())),
                ("ok", Json::Bool(r.is_ok())),
                (
                    "args",
                    Json::Str(truncate(&args_json(&pargs).to_compact(), 300)),
                ),
                ("session", Json::Str(session.clone())),
                ("approval_source", Json::Str(source.to_string())),
            ],
        );
        out.set("status", Json::Str("approved".into()));
        out.set("ok", Json::Bool(r.is_ok()));
        out.set("result", Json::Str(text));
        if let Ok(v) = r {
            out.set("data", v);
        }
    } else {
        messages.push(msg(
            "user",
            &format!(
                "系统：用户拒绝执行 {}，未做任何改动。请换一个不写文件的方案，或说明为什么必须执行。",
                name
            ),
        ));
        state.set("pending", Json::Null);
        save_state(&state_path, &mut state, &messages, &approved)?;
        sync_session_db(&session, &messages, &state);
        trace(root, "deny", &name, "");
        audit::log(
            root,
            "tool.deny",
            &[
                ("tool", Json::Str(name.clone())),
                ("session", Json::Str(session.clone())),
                ("approval_source", Json::Str(source.to_string())),
            ],
        );
        out.set("status", Json::Str("denied".into()));
        out.set("ok", Json::Bool(true));
    }
    Ok(out)
}

/// 审批中心改过会话文件后，同步一份到 SQLite 会话索引（库不可用则跳过）。
fn sync_session_db(session: &str, messages: &[Json], state: &Json) {
    if !crate::db::available() {
        return;
    }
    let project_slug = store::active_project()
        .ok()
        .flatten()
        .map(|p| p.slug)
        .unwrap_or_else(|| "default".to_string());
    if let Ok(id) = store::session_get_or_create(&project_slug, session) {
        let _ = store::session_save(id, messages, state);
    }
}

fn run_core(
    root: &Path,
    args: &HashMap<String, String>,
    mut sink: Option<&mut dyn FnMut(Json) -> bool>,
) -> Result<Json, ToolError> {
    // 同一时间只允许一轮：并发写同一个会话文件会互相覆盖
    {
        let mut busy = AGENT_BUSY.lock().map_err(|_| err("state", "内部锁失败"))?;
        if *busy {
            return Err(err(
                "busy",
                "已有一轮 agent 在跑：先等它结束，或点「停止」取消后再发",
            ));
        }
        *busy = true;
    }
    let _guard = BusyGuard;
    AGENT_CANCEL.store(false, Ordering::SeqCst);

    let session = sanitize_session(args.get("session").map(|s| s.as_str()).unwrap_or("main"));
    // 会话文件放在工作区里（跟着工作区走），runs/agent 只留旧版文件做迁移。
    let legacy_dir = root.join("runs").join("agent");
    let _ = fs::create_dir_all(&legacy_dir);
    let state_path = session_file(root, &session);
    let legacy_path = legacy_dir.join(format!("{}.json", session));
    // 会话优先落 SQLite（按项目隔离）；没有数据库时退回 JSON 文件。
    let project_slug = store::active_project()
        .ok()
        .flatten()
        .map(|p| p.slug)
        .unwrap_or_else(|| "default".to_string());
    let mut session_id: Option<i64> = None;
    let mut state = Json::obj();
    let mut messages: Vec<Json> = Vec::new();
    if crate::db::available() {
        match store::session_get_or_create(&project_slug, &session) {
            Ok(id) => {
                session_id = Some(id);
                if let Ok(Some(s)) = store::session_load(&project_slug, &session) {
                    state = s.state;
                    messages = s.messages;
                }
            }
            Err(e) => eprintln!("[warn] 会话库不可用，改用文件：{}", e),
        }
    }
    // 工作区里的会话文件是事实来源：有就以它为准（每次保存都会同步写回这里）。
    if let Some(file) = read_session_file(&state_path) {
        let file_msgs = file
            .get("messages")
            .and_then(|m| m.as_arr())
            .cloned()
            .unwrap_or_default();
        if !file_msgs.is_empty() {
            messages = file_msgs;
            state = file;
        }
    }
    // 老版本把会话写在 runs/agent/<session>.json：文件与库都为空时读进来，下次保存自动迁移。
    if messages.is_empty() {
        if let Some(legacy) = read_session_file(&legacy_path) {
            messages = legacy
                .get("messages")
                .and_then(|m| m.as_arr())
                .cloned()
                .unwrap_or_default();
            if state.len() == 0 {
                state = legacy;
            }
        }
    }
    if messages.is_empty() {
        messages.push(msg("system", &system_prompt(root)));
    }
    let cfg = load_config(root);
    // MCP 工具目录只从缓存读（不在这里起子进程）；真调用时才连 server。
    let mut hub = crate::mcp::Hub::from_cache(root);
    let mut approved: Vec<String> = state
        .get("approved")
        .and_then(|a| a.as_arr())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut compressions: u32 = state
        .get("compressions")
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0) as u32;
    let max_steps: usize = args
        .get("max_steps")
        .and_then(|s| s.parse().ok())
        .unwrap_or(6)
        .min(12);
    // 上下文预算按字符算：超过就压缩，避免本地小模型爆窗口、会话文件无限长
    let budget: usize = args
        .get("context_budget")
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            cfg.get("context_budget")
                .and_then(|x| x.as_f64())
                .map(|n| n as usize)
        })
        .unwrap_or(20000)
        .max(4000);
    let mut steps: Vec<Json> = Vec::new();
    let reply: String;
    let mut status = "done";
    let mut had_action = false;
    let mut used_route = String::new();
    let mut used_model = String::new();
    let mut route_attempts: Vec<Json> = Vec::new();
    let mut usage_run = Usage::default();
    let mut session_usage = state.get("usage").map(Usage::from_json).unwrap_or_default();

    {
        let mut ev = event("start");
        ev.set("session", Json::Str(session.clone()));
        ev.set("budget", Json::Num(budget as f64));
        let _ = send(&mut sink, ev);
    }

    /* 0) 待答选项卡（ask.user）：刷新恢复 / 新消息取消旧题 / 作答后回填工具结果继续 */
    if let Some(pend) = state.get("pending").cloned() {
        if pend.get("kind").and_then(|x| x.as_str()) == Some("question") {
            let qid = pend
                .get("question_id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let call_id = pend
                .get("tool_call_id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let resuming = args
                .get("question_id")
                .map(|s| s.as_str() == qid.as_str())
                .unwrap_or(false);
            let said_new = args
                .get("message")
                .map(|m| !m.trim().is_empty())
                .unwrap_or(false);
            if resuming {
                let card = crate::question::get_live(root, &qid).unwrap_or(Json::Null);
                let st = card.get("status").and_then(|x| x.as_str()).unwrap_or("expired");
                if st == "pending" {
                    return Ok(await_reply(&card, &session, &session_usage, &steps));
                }
                let result = crate::question::tool_result(&card);
                messages.push(tool_msg(&call_id, "ask.user", &result));
                state.set("pending", Json::Null);
                had_action = true;
                let mut ev = event("tool");
                ev.set("tool", Json::Str("ask.user".into()));
                ev.set("ok", Json::Bool(true));
                ev.set("safety", Json::Str("read_only".into()));
                ev.set("summary", Json::Str(truncate(&result, 240)));
                let _ = send(&mut sink, ev);
            } else if said_new {
                // 用户没答旧题直接说新话：旧题按取消收口，不挡新消息
                let mut cancel = Json::obj();
                cancel.set("action", Json::Str("cancel".into()));
                let _ = crate::question::resolve(root, &qid, &cancel);
                state.set("pending", Json::Null);
            } else {
                // 刷新恢复：重新读卡（含超时收口）
                let card = crate::question::get_live(root, &qid).unwrap_or(Json::Null);
                let st = card.get("status").and_then(|x| x.as_str()).unwrap_or("expired");
                if st == "pending" {
                    let mut ev = event("question");
                    ev.set("question", card.clone());
                    let _ = send(&mut sink, ev);
                    return Ok(await_reply(&card, &session, &session_usage, &steps));
                }
                let result = crate::question::tool_result(&card);
                messages.push(tool_msg(&call_id, "ask.user", &result));
                state.set("pending", Json::Null);
                had_action = true;
            }
        }
    }

    /* 1) 先处理上一轮的挂起项 */
    if let Some(pending) = state.get("pending").cloned() {
        let name = pending
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            state.set("pending", Json::Null);
        } else {
            let pargs = pending
                .get("args")
                .map(to_args)
                .unwrap_or_else(HashMap::new);
            let deny = args.get("deny").map(|s| s.as_str()) == Some("1");
            let approve = args.get("approve").map(|s| s.as_str()) == Some("1");
            if deny {
                messages.push(msg(
                    "user",
                    &format!(
                        "系统：用户拒绝执行 {}，未做任何改动。请换一个不写文件的方案，或说明为什么必须执行。",
                        name
                    ),
                ));
                state.set("pending", Json::Null);
                trace(root, "deny", &name, "");
                audit::log(
                    root,
                    "tool.deny",
                    &[
                        ("tool", Json::Str(name.clone())),
                        ("session", Json::Str(session.clone())),
                    ],
                );
                had_action = true;
            } else if approve {
                let r = exec_named(root, &mut hub, &name, &pargs);
                let text = result_text(&r);
                if !approved.iter().any(|x| x == &name) {
                    approved.push(name.clone());
                }
                messages.push(msg(
                    "user",
                    &format!(
                        "系统：用户已批准执行 {}。真实返回：\n{}\n请基于这个真实结果继续，不要编造数字。",
                        name, text
                    ),
                ));
                steps.push(step_json(&name, r.is_ok(), &text));
                state.set("pending", Json::Null);
                trace(root, "approve", &name, &text);
                audit::log(
                    root,
                    "tool.approve",
                    &[
                        ("tool", Json::Str(name.clone())),
                        ("ok", Json::Bool(r.is_ok())),
                        (
                            "args",
                            Json::Str(truncate(&args_json(&pargs).to_compact(), 300)),
                        ),
                        ("session", Json::Str(session.clone())),
                        ("approval_source", Json::Str("chat".into())),
                    ],
                );
                had_action = true;
                let mut ev = event("tool");
                ev.set("tool", Json::Str(name.clone()));
                ev.set("ok", Json::Bool(r.is_ok()));
                ev.set("summary", Json::Str(truncate(&text, 240)));
                let _ = send(&mut sink, ev);
            } else {
                return Ok(pending_reply(&state, &messages, &steps, &session, &session_usage));
            }
        }
    }

    /* 2) 这轮用户说的话 */
    let mut said = false;
    let mut said_text = String::new();
    if let Some(m) = args.get("message") {
        if !m.trim().is_empty() {
            messages.push(msg("user", m));
            said = true;
            said_text = m.clone();
        }
    }
    if !said && !had_action {
        return Err(err(
            "arg",
            "没有可执行的内容：给 message，或对挂起项写 approve=1 / deny=1",
        ));
    }

    /* 2.5) RAG：先检索本机文档，把带引用的片段插在用户问题前面 */
    let mut rag_meta = Json::Null;
    let rag_on = args.get("rag").map(|s| s != "0").unwrap_or(true)
        && config_flag(root, "rag", true)
        && !said_text.trim().is_empty();
    if rag_on {
        let k = cfg
            .get("rag_k")
            .and_then(|x| x.as_f64())
            .unwrap_or(4.0)
            .clamp(1.0, 8.0) as usize;
        if let Some((ctx_text, meta)) = crate::rag::context_for(root, &said_text, k) {
            let idx = messages.len().saturating_sub(1);
            messages.insert(idx, msg("system", &ctx_text));
            rag_meta = meta;
            let mut ev = event("rag");
            ev.set("info", rag_meta.clone());
            let _ = send(&mut sink, ev);
        }
    }

    /* 3) 工具循环 */
    let lite = is_local_base(cfg_str(&cfg, "base_url"));
    let mcp_extra = if config_flag(root, "mcp", true) {
        hub.schema_items(lite)
    } else {
        Vec::new()
    };
    let tools = tools_schema(lite, &mcp_extra);
    let streaming = sink.is_some();
    let mut guard = 0;
    loop {
        guard += 1;
        if guard > max_steps {
            status = "max_steps";
            reply = "这一轮工具调用已达上限，先停在这里。把要解决的问题说小一点，我再继续。".into();
            break;
        }
        if AGENT_CANCEL.load(Ordering::SeqCst) {
            status = "cancelled";
            reply = "本轮已停止。已完成的工具结果仍保留在会话里。".into();
            break;
        }

        // 调模型前先压历史：爆发式增长主要来自工具返回的长文本
        if let Some(info) = compress_history(&mut messages, budget, compressions) {
            compressions += 1;
            state.set("compressions", Json::Num(compressions as f64));
            audit::log(
                root,
                "context.compress",
                &[
                    ("session", Json::Str(session.clone())),
                    ("round", Json::Num(compressions as f64)),
                    (
                        "messages_before",
                        info.get("messages_before").cloned().unwrap_or(Json::Null),
                    ),
                    (
                        "messages_after",
                        info.get("messages_after").cloned().unwrap_or(Json::Null),
                    ),
                    (
                        "chars_before",
                        info.get("chars_before").cloned().unwrap_or(Json::Null),
                    ),
                    (
                        "chars_after",
                        info.get("chars_after").cloned().unwrap_or(Json::Null),
                    ),
                ],
            );
            let mut ev = event("compressed");
            ev.set("info", info);
            let _ = send(&mut sink, ev);
        }

        {
            let mut ev = event("status");
            ev.set(
                "text",
                Json::Str(format!("模型思考中（第 {} 步）", guard)),
            );
            let _ = send(&mut sink, ev);
        }

        let turn: Result<Turn, ToolError> = if streaming {
            match stream_turn_with_fallback(root, &cfg, &messages, Some(&tools), &mut sink) {
                Ok((t, r, tries)) => {
                    used_route = r.label.clone();
                    used_model = r.model.clone();
                    route_attempts = tries;
                    Ok(t)
                }
                Err(e) => Err(e),
            }
        } else {
            match chat_with_fallback(root, &cfg, &messages, Some(&tools)) {
                Ok((v, r, tries)) => {
                    used_route = r.label.clone();
                    used_model = r.model.clone();
                    route_attempts = tries;
                    turn_from_response(&v)
                }
                Err(e) => Err(e),
            }
        };
        // 降级发生过就告诉前端：这次答案不是首选模型给的
        if !route_attempts.is_empty() && !used_route.is_empty() {
            let mut ev = event("route");
            ev.set("attempts", Json::Arr(route_attempts.clone()));
            let _ = send(&mut sink, ev);
        }

        let turn = match turn {
            Ok(t) => t,
            Err(e) => {
                if e.code == "cancelled" {
                    status = "cancelled";
                    reply = "本轮已停止。已完成的工具结果仍保留在会话里。".into();
                    break;
                }
                let _ = persist_session(root, &session, session_id, &mut state, &messages, &approved);
                return Err(e);
            }
        };
        // 用量：优先采信服务端 usage；没回就按本轮 prompt/输出字符估算并标 estimate
        let call_usage = turn
            .usage
            .clone()
            .unwrap_or_else(|| estimate_turn_usage(&messages, &turn.content));
        usage_run.add(&call_usage);
        session_usage.add(&call_usage);
        state.set("usage", session_usage.to_json());
        if crate::db::available() {
            let model = if used_model.is_empty() {
                model_name(&cfg)
            } else {
                used_model.clone()
            };
            let _ = store::record_usage(
                &project_slug,
                &session,
                &model,
                &used_route,
                call_usage.prompt,
                call_usage.completion,
                &call_usage.source,
            );
        }
        let content = turn.content;
        let mut calls = turn.calls;
        // 小模型把工具调用当文本吐出来时，转成真正的调用
        if calls.is_empty() {
            if let Some((name, raw_args)) = parse_text_call(&content) {
                let mut f = Json::obj();
                f.set("name", Json::Str(name));
                f.set("arguments", Json::Str(raw_args));
                let mut tc = Json::obj();
                tc.set("id", Json::Str(format!("call_text_{}", guard)));
                tc.set("type", Json::Str("function".into()));
                tc.set("function", f);
                calls.push(tc);
            }
        }

        let mut am = Json::obj();
        am.set("role", Json::Str("assistant".into()));
        if content.is_empty() || !calls.is_empty() {
            am.set("content", Json::Null);
        } else {
            am.set("content", Json::Str(content.clone()));
        }
        if !calls.is_empty() {
            am.set("tool_calls", Json::Arr(calls.clone()));
        }
        messages.push(am);

        if calls.is_empty() {
            reply = content;
            break;
        }

        let mut pending_hit: Option<(String, HashMap<String, String>, String)> = None;
        let mut client_gone = false;
        for (ci, tc) in calls.iter().enumerate() {
            let id = tc.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let f = tc.get("function").cloned().unwrap_or_else(Json::obj);
            let name = f.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let raw_args = f
                .get("arguments")
                .and_then(|x| x.as_str())
                .unwrap_or("{}")
                .to_string();
            let pargs = to_args(&json::parse(&raw_args).unwrap_or_else(|_| Json::obj()));
            // ask.user：不执行，生成选项卡、挂起本轮；其余同轮工具调用补一条跳过结果，保持 tool_calls 配对
            if name == "ask.user" {
                for rest in calls.iter().skip(ci + 1) {
                    let rid = rest.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let rf = rest.get("function").cloned().unwrap_or_else(Json::obj);
                    let rname = rf.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    messages.push(tool_msg(
                        &rid,
                        &rname,
                        "已跳过：本轮先等待用户回答 ask.user 选项卡，稍后可重新调用。",
                    ));
                }
                let card = crate::question::create(root, &session, &id, &pargs)?;
                let qid = card
                    .get("id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let mut p = Json::obj();
                p.set("kind", Json::Str("question".into()));
                p.set("question_id", Json::Str(qid.clone()));
                p.set("tool_call_id", Json::Str(id.clone()));
                p.set("session", Json::Str(session.clone()));
                p.set("name", Json::Str("ask.user".into()));
                state.set("pending", p);
                persist_session(root, &session, session_id, &mut state, &messages, &approved)?;
                steps.push(step_json("ask.user", true, "已弹出选项卡，等待用户选择"));
                let mut ev = event("question");
                ev.set("question", card.clone());
                let _ = send(&mut sink, ev);
                return Ok(await_reply(&card, &session, &session_usage, &steps));
            }
            let spec = registry::find(&name);
            let mcp_item = hub.find(&name).cloned();
            let needs_confirm = match &mcp_item {
                Some(it) => !it.read_only,
                None => spec.map(|s| s.safety != Safety::ReadOnly).unwrap_or(false),
            };
            let safety = match &mcp_item {
                Some(_) => "mcp",
                None => spec.map(|s| s.safety.code()).unwrap_or("read_only"),
            };
            let auto = approved.iter().any(|x| x == &name);
            if needs_confirm && !auto && pending_hit.is_none() {
                // PC-31 自动审批规则：默认关闭；只读始终自动；命中显式规则才免弹窗并写审计（含规则 id）
                if mcp_item.is_none() {
                    if let Some(spec) = spec {
                        if let Some(rule) =
                            yuheng_daemon::rules::match_rule(root, &name, spec.safety.code(), &pargs)
                        {
                            let mut rargs = pargs.clone();
                            rargs.insert("_approval_source".into(), "rule".into());
                            rargs.insert("_rule_id".into(), rule.id.clone());
                            let r = exec_named(root, &mut hub, &name, &rargs);
                            let text = result_text(&r);
                            steps.push(step_json(&name, r.is_ok(), &text));
                            trace(root, "tool", &name, &text);
                            audit::log(
                                root,
                                "tool.call",
                                &[
                                    ("tool", Json::Str(name.clone())),
                                    ("safety", Json::Str(safety.into())),
                                    ("ok", Json::Bool(r.is_ok())),
                                    (
                                        "args",
                                        Json::Str(truncate(&args_json(&pargs).to_compact(), 300)),
                                    ),
                                    ("session", Json::Str(session.clone())),
                                    ("approval_source", Json::Str("rule".into())),
                                    ("rule_id", Json::Str(rule.id.clone())),
                                ],
                            );
                            messages.push(tool_msg(&id, &name, &text));
                            let mut ev = event("tool");
                            ev.set("tool", Json::Str(name.clone()));
                            ev.set("ok", Json::Bool(r.is_ok()));
                            ev.set("safety", Json::Str(safety.into()));
                            ev.set("rule_id", Json::Str(rule.id.clone()));
                            ev.set("summary", Json::Str(truncate(&text, 240)));
                            if !send(&mut sink, ev) {
                                client_gone = true;
                                break;
                            }
                            continue;
                        }
                    }
                }
                pending_hit = Some((name.clone(), pargs.clone(), id.clone()));
                messages.push(tool_msg(
                    &id,
                    &name,
                    "已中止：这是写/执行类工具，等待用户确认。",
                ));
                continue;
            }
            let r = exec_named(root, &mut hub, &name, &pargs);
            let text = result_text(&r);
            steps.push(step_json(&name, r.is_ok(), &text));
            trace(root, "tool", &name, &text);
            audit::log(
                root,
                "tool.call",
                &[
                    ("tool", Json::Str(name.clone())),
                    ("safety", Json::Str(safety.into())),
                    ("ok", Json::Bool(r.is_ok())),
                    (
                        "args",
                        Json::Str(truncate(&args_json(&pargs).to_compact(), 300)),
                    ),
                    ("session", Json::Str(session.clone())),
                ],
            );
            messages.push(tool_msg(&id, &name, &text));
            let mut ev = event("tool");
            ev.set("tool", Json::Str(name.clone()));
            ev.set("ok", Json::Bool(r.is_ok()));
            ev.set("safety", Json::Str(safety.into()));
            ev.set("summary", Json::Str(truncate(&text, 240)));
            if !send(&mut sink, ev) {
                client_gone = true;
                break;
            }
        }

        if client_gone {
            status = "cancelled";
            reply = "客户端已断开，本轮已停止。".into();
            break;
        }

        if let Some((name, pargs, id)) = pending_hit {
            let mut p = Json::obj();
            p.set("name", Json::Str(name.clone()));
            p.set("args", args_json(&pargs));
            p.set("tool_call_id", Json::Str(id));
            p.set("reason", Json::Str(truncate(&content, 500)));
            let safety = if hub.find(&name).is_some() {
                "mcp"
            } else {
                registry::find(&name)
                    .map(|s| s.safety.code())
                    .unwrap_or("read_only")
            };
            p.set("safety", Json::Str(safety.into()));
            state.set("pending", p);
            persist_session(root, &session, session_id, &mut state, &messages, &approved)?;
            // PC-32：待审批进本地通知中心（同 key 30 分钟内去重；免打扰由前端决定是否弹桌面通知）
            let args_preview = truncate(&args_json(&pargs).to_compact(), 600);
            let _ = yuheng_daemon::notify::add(
                root,
                "approval",
                &format!("待审批：{}", name),
                &format!("{} 等待你的批准（会话 {}）", name, session),
                &args_preview,
                &format!("chat:{}", session),
                "high",
                &format!(
                    "approval:{}:{}:{}",
                    session,
                    name,
                    yuheng_daemon::security::args_digest(&name, &pargs)
                ),
            );
            return Ok(pending_reply(&state, &messages, &steps, &session, &session_usage));
        }
    }

    state.set("pending", Json::Null);
    state.set("compressions", Json::Num(compressions as f64));
    persist_session(root, &session, session_id, &mut state, &messages, &approved)?;

    let mut ctx = Json::obj();
    ctx.set("messages", Json::Num(messages.len() as f64));
    ctx.set("chars", Json::Num(total_chars(&messages) as f64));
    ctx.set("budget", Json::Num(budget as f64));
    ctx.set("compressions", Json::Num(compressions as f64));

    let mut out = Json::obj();
    out.set("status", Json::Str(status.into()));
    out.set("session", Json::Str(session.clone()));
    out.set("reply", Json::Str(reply));
    let verified = !steps.is_empty();
    out.set("steps", Json::Arr(steps.clone()));
    out.set("turns", Json::Num(count_user(&messages) as f64));
    // 没有任何工具调用就下结论 → 标出来，别让前端把猜的当查过的
    out.set("verified", Json::Bool(verified));
    out.set("context", ctx);
    out.set("rag", rag_meta);
    out.set("mcp_tools", Json::Num(mcp_extra.len() as f64));
    out.set("project", Json::Str(project_slug.clone()));
    out.set("route", Json::Str(used_route.clone()));
    out.set("route_attempts", Json::Arr(route_attempts.clone()));
    let mut usage = Json::obj();
    usage.set("turn", usage_run.to_json());
    usage.set("session", session_usage.to_json());
    usage.set(
        "model",
        Json::Str(if used_model.is_empty() {
            model_name(&cfg)
        } else {
            used_model.clone()
        }),
    );
    out.set("usage", usage);
    out.set(
        "session_store",
        Json::Str(if session_id.is_some() { "sqlite" } else { "file" }.into()),
    );

    audit::log(
        root,
        "agent.run",
        &[
            ("session", Json::Str(session)),
            ("status", Json::Str(status.into())),
            ("steps", Json::Num(steps.len() as f64)),
            ("compressions", Json::Num(compressions as f64)),
            ("tokens", Json::Num(usage_run.total)),
        ],
    );
    Ok(out)
}

/// token 用量统计：按项目（或指定会话）累计 prompt / completion / total 与调用次数。
pub fn agent_usage(_root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let session = args.get("session").cloned().unwrap_or_default();
    let limit = args
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(10)
        .clamp(1, 100);
    if !crate::db::available() {
        return Err(err(
            "db",
            "本机没有 winsqlite3.dll，读不到历史 token 用量；单轮结果里的 usage 字段仍然可用",
        ));
    }
    let project_slug = store::active_project()
        .ok()
        .flatten()
        .map(|p| p.slug)
        .unwrap_or_else(|| "default".to_string());
    let mut out = store::usage_summary(&project_slug, &session, limit)
        .map_err(|e| err("db", format!("读 token 用量失败：{}", e)))?;
    out.set("store", Json::Str("sqlite".into()));
    out.set("db", Json::Str(crate::db::default_path().display().to_string()));
    Ok(out)
}

pub fn agent_memory(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let path = root.join("runs").join("agent").join("memory.jsonl");
    let action = args.get("action").map(|s| s.as_str()).unwrap_or("list");
    let project_slug = store::active_project()
        .ok()
        .flatten()
        .map(|p| p.slug)
        .unwrap_or_else(|| "default".to_string());
    let db_ok = crate::db::available();
    if action == "append" {
        let text = args.get("text").cloned().unwrap_or_default();
        if text.trim().is_empty() {
            return Err(err("arg", "缺少 text"));
        }
        if db_ok && store::memory_add(&project_slug, &text).is_ok() {
            // 已落库；再往 JSONL 追加一份，方便老脚本继续 grep
        } else {
            if let Some(d) = path.parent() {
                let _ = fs::create_dir_all(d);
            }
            let mut o = Json::obj();
            o.set("ts", Json::Num(now_ts()));
            o.set("text", Json::Str(text.clone()));
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|e| err("io", format!("打开记忆文件失败: {}", e)))?;
            writeln!(f, "{}", o.to_compact()).map_err(|e| err("io", e.to_string()))?;
        }
    }

    let keep = 50usize;
    let mut out = Json::obj();
    out.set("project", Json::Str(project_slug.clone()));
    if db_ok {
        if let Ok(rows) = store::memory_list(&project_slug, keep) {
            out.set("store", Json::Str("sqlite".into()));
            out.set("path", Json::Str(crate::db::default_path().display().to_string()));
            out.set("count", Json::Num(rows.len() as f64));
            out.set("entries", Json::Arr(rows));
            return Ok(out);
        }
    }

    let mut rows: Vec<Json> = Vec::new();
    if path.is_file() {
        if let Ok(text) = fs::read_to_string(&path) {
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                if let Ok(v) = json::parse(line) {
                    rows.push(v);
                }
            }
        }
    }
    let start = rows.len().saturating_sub(keep);
    out.set("store", Json::Str("file".into()));
    out.set("path", Json::Str(path.display().to_string()));
    out.set("count", Json::Num(rows.len() as f64));
    out.set("entries", Json::Arr(rows[start..].to_vec()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_session_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!("yuheng-session-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut state = Json::obj();
        let messages = vec![msg("user", "你好"), msg("assistant", "在")];
        persist_session(&dir, "unit", None, &mut state, &messages, &[]).unwrap();
        let path = session_file(&dir, "unit");
        assert!(path.ends_with(Path::new(".yuheng").join("sessions").join("unit.json")));
        assert!(path.is_file());
        let back = read_session_file(&path).expect("会话文件应能读回");
        assert_eq!(
            back.get("messages").and_then(|m| m.as_arr()).map(|m| m.len()),
            Some(2)
        );
        assert_eq!(back.get("session").and_then(|s| s.as_str()), Some("unit"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn text_call_reads_plain_json() {
        let (name, args) = parse_text_call(r#"{"name":"fs.read","arguments":{}}"#).unwrap();
        assert_eq!(name, "fs.read");
        assert_eq!(args, "{}");
    }

    #[test]
    fn text_call_reads_fenced_and_tool_key() {
        let s = "先查一下\n```json\n{\"tool\":\"fs.list\",\"args\":{}}\n```";
        let (name, _) = parse_text_call(s).unwrap();
        assert_eq!(name, "fs.list");
    }

    #[test]
    fn text_call_skips_unknown_tool() {
        assert!(parse_text_call(r#"{"name":"nope.tool","arguments":{}}"#).is_none());
    }

    #[test]
    fn text_call_accepts_mcp_names() {
        let (name, _) =
            parse_text_call(r#"{"name":"mcp__designchain__designchain_gates","arguments":{}}"#)
                .unwrap();
        assert_eq!(name, "mcp__designchain__designchain_gates");
    }

    #[test]
    fn text_call_skips_plain_text() {
        assert!(parse_text_call("G6 没过").is_none());
        assert!(parse_text_call("").is_none());
    }

    #[test]
    fn model_ids_read_both_protocols() {
        let openai = json::parse(r#"{"data":[{"id":"a"},{"id":"b"}]}"#).unwrap();
        assert_eq!(collect_model_ids(&openai), vec!["a", "b"]);
        let ollama = json::parse(r#"{"models":[{"name":"x"}]}"#).unwrap();
        assert_eq!(collect_model_ids(&ollama), vec!["x"]);
        let empty = json::parse("{}").unwrap();
        assert!(collect_model_ids(&empty).is_empty());
    }

    #[test]
    fn local_base_detection() {
        assert!(is_local_base("http://127.0.0.1:8090/v1"));
        assert!(is_local_base("http://localhost:1234/v1"));
        assert!(!is_local_base("http://ark.cn-beijing.volces.com/api/v3"));
        assert!(!is_local_base("https://ark.cn-beijing.volces.com/api/v3"));
    }

    #[test]
    fn compress_keeps_system_and_recent_turns() {
        let mut msgs = vec![msg("system", "你是助手")];
        for i in 0..30 {
            msgs.push(msg("user", &format!("第 {} 个问题：{}", i, "细节".repeat(40))));
            msgs.push(msg("assistant", &format!("第 {} 个回答：{}", i, "结论".repeat(40))));
        }
        let before = total_chars(&msgs);
        let info = compress_history(&mut msgs, 4000, 0).expect("应当触发压缩");
        assert!(total_chars(&msgs) < before);
        assert_eq!(role_of(&msgs[0]), "system");
        // 压缩后的第一条是摘要，且轮次统计不把摘要算成用户提问
        assert!(msgs[1]
            .get("content")
            .and_then(|x| x.as_str())
            .unwrap()
            .starts_with("【上下文压缩"));
        assert!(info.get("messages_after").and_then(|x| x.as_f64()).unwrap() < 61.0);
        // 摘要本身也是 user 角色，但轮次统计要排除它
        let raw_users = msgs.iter().filter(|m| role_of(m) == "user").count();
        assert_eq!(count_user(&msgs), raw_users - 1);
    }

    #[test]
    fn compress_is_noop_under_budget() {
        let mut msgs = vec![msg("system", "sys"), msg("user", "hi"), msg("assistant", "ok")];
        assert!(compress_history(&mut msgs, 4000, 0).is_none());
        assert_eq!(msgs.len(), 3);
    }

    #[test]
    fn tool_calls_merge_by_index() {
        let mut acc: Vec<Json> = Vec::new();
        let a = json::parse(
            r#"{"index":0,"id":"call_1","function":{"name":"fs.read","arguments":"{\"pa"}}"#,
        )
        .unwrap();
        let b = json::parse(r#"{"index":0,"function":{"arguments":"th\":\"a.txt\"}"}}"#).unwrap();
        let c = json::parse(r#"{"index":1,"id":"call_2","function":{"name":"gates.open","arguments":"{}"}}"#).unwrap();
        merge_tool_delta(&mut acc, &a);
        merge_tool_delta(&mut acc, &b);
        merge_tool_delta(&mut acc, &c);
        assert_eq!(acc.len(), 2);
        assert_eq!(
            acc[0]
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|x| x.as_str()),
            Some(r#"{"path":"a.txt"}"#)
        );
        assert_eq!(
            acc[1].get("function").and_then(|f| f.get("name")).and_then(|x| x.as_str()),
            Some("gates.open")
        );
    }

    #[test]
    fn turn_reads_plain_response() {
        let v = json::parse(r#"{"choices":[{"message":{"content":"hi","tool_calls":[]}}]}"#).unwrap();
        let t = turn_from_response(&v).unwrap();
        assert_eq!(t.content, "hi");
        assert!(t.calls.is_empty());
        assert!(t.usage.is_none());
    }

    #[test]
    fn usage_parsed_from_openai_response() {
        let v = json::parse(
            r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":12,"completion_tokens":8,"total_tokens":20}}"#,
        )
        .unwrap();
        let t = turn_from_response(&v).unwrap();
        let u = t.usage.expect("应当解析出 usage");
        assert_eq!(u.prompt, 12.0);
        assert_eq!(u.completion, 8.0);
        assert_eq!(u.total, 20.0);
        assert_eq!(u.source, "api");
    }

    #[test]
    fn usage_estimation_and_accumulation() {
        // 中文一字约 1 token，ASCII 4 字符约 1 token
        assert!((estimate_tokens("门禁通过") - 4.0).abs() < 0.01);
        assert!((estimate_tokens("gate") - 1.0).abs() < 0.01);

        let msgs = vec![msg("user", "查一下 G10 门禁")];
        let u = estimate_turn_usage(&msgs, "没过");
        assert_eq!(u.source, "estimate");
        assert!(u.prompt > 0.0 && u.completion >= 2.0);

        let mut sum = Usage::default();
        sum.add(&u);
        sum.add(&Usage::call(10.0, 5.0, "api"));
        assert_eq!(sum.calls, 2.0);
        assert_eq!(sum.total, u.total + 15.0);
        assert_eq!(sum.source, "mixed");
    }

    fn test_route(id: i64, base: &str, model: &str, enabled: bool) -> Route {
        Route {
            id,
            label: format!("路由{}", id),
            base_url: base.into(),
            api_key: String::new(),
            model: model.into(),
            priority: id,
            enabled,
            timeout_s: 5,
            last_status: "idle".into(),
            last_error: String::new(),
            last_ok_at: 0.0,
            fail_count: 0,
        }
    }

    /// 起一个只回一次的假 OpenAI 服务（零依赖，仅测试用）。
    fn spawn_mock(reply: &str) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let reply = reply.to_string();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 16384];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.len(),
                    reply
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{}/v1", addr), handle)
    }

    #[test]
    fn team_route_plan_marks_bound_default_and_invalid() {
        let all = vec![
            test_route(1, "http://127.0.0.1:1/v1", "default-m", true),
            test_route(2, "http://127.0.0.1:2/v1", "bound-m", true),
            test_route(3, "http://127.0.0.1:3/v1", "disabled-m", false),
        ];
        let p = choose_team_routes(2, &all);
        assert_eq!(p.status, "bound");
        assert_eq!(p.candidates.len(), 2);
        assert_eq!(p.candidates[0].id, 2);
        assert_eq!(p.candidates[1].id, 1);
        let p0 = choose_team_routes(0, &all);
        assert_eq!(p0.status, "default");
        assert_eq!(p0.candidates[0].id, 1);
        let pi = choose_team_routes(3, &all);
        assert_eq!(pi.status, "invalid");
        assert!(pi.note.contains("已停用"));
        assert_eq!(pi.candidates[0].id, 1);
        let pn = choose_team_routes(99, &all);
        assert_eq!(pn.status, "invalid");
        assert!(pn.note.contains("不存在"));
        let none = vec![test_route(3, "http://127.0.0.1:3/v1", "x", false)];
        assert_eq!(choose_team_routes(0, &none).status, "unbound");
    }

    #[test]
    fn team_chat_uses_bound_route_and_records_model() {
        let body = r#"{"choices":[{"message":{"content":"绑定模型答"}}],"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}"#;
        let (base, handle) = spawn_mock(body);
        let all = vec![
            test_route(1, "http://127.0.0.1:9/v1", "default-m", true),
            test_route(2, &base, "bound-m", true),
        ];
        let plan = choose_team_routes(2, &all);
        let (turn, info, usage) = chat_team_with_plan(
            Path::new("."),
            "",
            "team:agent_a",
            &plan,
            &[msg("user", "你好")],
            None,
        )
        .unwrap();
        handle.join().unwrap();
        assert_eq!(turn.content, "绑定模型答");
        assert_eq!(info.get("model").and_then(|x| x.as_str()), Some("bound-m"));
        assert_eq!(info.get("status").and_then(|x| x.as_str()), Some("bound"));
        assert_eq!(info.get("fallback").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(info.get("route_id").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(usage.get("total").and_then(|x| x.as_f64()), Some(8.0));
    }

    #[test]
    fn team_chat_falls_back_and_annotates_when_bound_route_fails() {
        let bad = r#"{"error":{"message":"bound route down"}}"#;
        let good = r#"{"choices":[{"message":{"content":"备用模型答"}}]}"#;
        let (bad_base, bad_h) = spawn_mock(bad);
        let (good_base, good_h) = spawn_mock(good);
        let all = vec![
            test_route(1, &good_base, "fallback-m", true),
            test_route(2, &bad_base, "bound-m", true),
        ];
        let plan = choose_team_routes(2, &all);
        let (turn, info, _) = chat_team_with_plan(
            Path::new("."),
            "",
            "team:agent_a",
            &plan,
            &[msg("user", "你好")],
            None,
        )
        .unwrap();
        bad_h.join().unwrap();
        good_h.join().unwrap();
        assert_eq!(turn.content, "备用模型答");
        assert_eq!(info.get("model").and_then(|x| x.as_str()), Some("fallback-m"));
        assert_eq!(info.get("status").and_then(|x| x.as_str()), Some("fallback"));
        assert_eq!(info.get("fallback").and_then(|x| x.as_bool()), Some(true));
        assert!(info
            .get("note")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("降级"));
        assert_eq!(
            info.get("attempts").and_then(|x| x.as_arr()).map(|a| a.len()),
            Some(1)
        );
    }
}
