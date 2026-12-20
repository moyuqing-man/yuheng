//! agent 运行时：模型配置、OpenAI 兼容调用、工具循环、会话与记忆落盘。
//!
//! 设计取舍：
//! 1. 零依赖前提下做 HTTPS，走系统自带 curl.exe（Win10 1803+ 自带），
//!    请求体从 stdin 灌进去，避免命令行转义问题；
//! 2. key 只落在本机用户配置目录的 `agent.json`，读接口一律回掩码；
//! 3. 写/执行类工具不自动跑，先挂起成 pending，等前端点「批准」；
//! 4. 会话 JSON 本身就当记忆用：`<工作区>/.yuheng/sessions/<session>.json` 存完整 messages。

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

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

#[cfg(test)]
thread_local! {
    /// HTTP 测试在独立连接线程中运行；按线程隔离配置目录，避免读取真实 agent.json。
    static TEST_CONFIG_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub fn set_test_config_dir(path: Option<PathBuf>) {
    TEST_CONFIG_DIR.with(|c| *c.borrow_mut() = path);
}

#[cfg(test)]
pub fn test_config_dir() -> Option<PathBuf> {
    TEST_CONFIG_DIR.with(|c| c.borrow().clone())
}

/// 写配置候选：只写新目录（用户目录优先，其次临时目录），最后项目根。
fn config_write_candidates(root: &Path) -> Vec<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = TEST_CONFIG_DIR.with(|c| c.borrow().clone()) {
        return vec![dir.join("agent.json")];
    }
    let mut v: Vec<PathBuf> = crate::legacy::user_dirs()
        .into_iter()
        .map(|d| d.join("agent.json"))
        .collect();
    if !crate::legacy::config_isolated() {
        v.push(root.join("config").join("agent.json"));
    }
    v
}

/// 读配置候选：新目录优先，其次旧目录（只读兼容 1 个版本），最后项目根。
fn config_candidates(root: &Path) -> Vec<PathBuf> {
    #[cfg(test)]
    if TEST_CONFIG_DIR.with(|c| c.borrow().is_some()) {
        return config_write_candidates(root);
    }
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

fn saved_local_settings() -> Result<(Vec<String>, Vec<String>, String), ToolError> {
    let routes = store::list_routes(false)
        .map_err(|e| err("db", crate::db::public_storage_error(&e)))?;
    let llama = routes.iter().filter(|r| !r.llama_path.is_empty()).map(|r| r.llama_path.clone()).collect();
    let models = routes.iter().filter(|r| !r.model_path.is_empty()).map(|r| r.model_path.clone()).collect();
    let device = routes.iter().find(|r| r.is_local() && !r.gpu_device.is_empty())
        .map(|r| r.gpu_device.clone()).unwrap_or_default();
    Ok((llama, models, device))
}

fn find_llama(explicit: Option<&str>, root: &Path, saved: &[String]) -> Option<PathBuf> {
    crate::local_model::discover_llama(explicit, saved, Some(root))
}

fn find_ggufs(root: &Path, explicit_model: Option<&str>, saved: &[String]) -> Vec<PathBuf> {
    crate::local_model::discover_models(root, explicit_model, saved)
}

fn model_alias(path: &Path) -> String {
    crate::local_model::model_display_name(path)
}

fn route_port(route: &Route) -> Result<u16, ToolError> {
    let base = route.base_url.trim().trim_end_matches('/');
    let authority = base
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("route_port_unknown", "本地路由 base_url 缺少主机与端口"))?;
    let host_port = authority.rsplit_once('@').map(|(_, hp)| hp).unwrap_or(authority);
    let port_text = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once(']')
            .and_then(|(_, after)| after.strip_prefix(':'))
            .map(|s| s.to_string())
    } else {
        host_port.rsplit_once(':').map(|(_, p)| p.to_string())
    };
    let raw = port_text.ok_or_else(|| err("route_port_unknown", "本地路由 base_url 未包含显式端口"))?;
    let value = raw
        .trim()
        .parse::<u32>()
        .map_err(|_| err("invalid_argument", format!("本地路由端口无效: {raw:?}")))?;
    if value == 0 || value > 65535 {
        return Err(err("invalid_argument", format!("本地路由端口必须是 1–65535，收到 {value}")));
    }
    Ok(value as u16)
}

fn current_local_route(root: &Path) -> Result<Option<Route>, ToolError> {
    Ok(route_candidates(root)?.into_iter().find(|r| r.is_local()))
}

fn local_port(root: &Path) -> Result<u16, ToolError> {
    match current_local_route(root)? {
        Some(route) => route_port(&route),
        None => Ok(8090),
    }
}

/// 本机模型体检：发现 llama、扫描 GGUF，并按当前本地路由/运行记录报告状态。
pub fn agent_local(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let cfg = load_config(root);
    let (saved_llama, saved_models, saved_device) = saved_local_settings()?;
    let explicit_llama = args.get("llama_path").or_else(|| args.get("llama")).map(String::as_str);
    let llama = find_llama(explicit_llama, root, &saved_llama);
    let mut out = Json::obj();
    let mut lo = Json::obj();
    lo.set("found", Json::Bool(llama.is_some()));
    lo.set("path", Json::Str(llama.as_ref().map(|p| p.display().to_string()).unwrap_or_default()));
    out.set("llama", lo);
    out.set("llama_path", Json::Str(llama.as_ref().map(|p| p.display().to_string()).unwrap_or_default()));

    let explicit_model = args.get("model_path").or_else(|| args.get("model")).map(String::as_str);
    let models: Vec<Json> = find_ggufs(root, explicit_model, &saved_models)
        .into_iter()
        .map(|p| {
            let mut o = Json::obj();
            o.set("path", Json::Str(p.display().to_string()));
            o.set("name", Json::Str(model_alias(&p)));
            o.set("display_name", Json::Str(model_alias(&p)));
            o.set("group", Json::Str(crate::local_model::model_group(&p)));
            o.set("parent", Json::Str(crate::local_model::model_group(&p)));
            o.set("file", Json::Str(p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()));
            let bytes = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let gb = bytes as f64 / 1073741824.0;
            o.set("gb", Json::Num((gb * 100.0).round() / 100.0));
            o.set("bytes", Json::Num(bytes as f64));
            o
        })
        .collect();
    let model_size_mib = models.first().and_then(|m| m.get("bytes")).and_then(|x| x.as_f64())
        .map(|b| (b / 1048576.0) as u64).unwrap_or(0);
    out.set("count", Json::Num(models.len() as f64));
    out.set("models", Json::Arr(models));

    let route = current_local_route(root)?;
    let default_port = match route.as_ref() {
        Some(r) => Some(route_port(r)?),
        None => Some(8090),
    };
    let port = parse_port(args, default_port)?;
    let runtime = crate::local_model::LocalRuntime::from_environment();
    let expected_model = route.as_ref().map(|r| if r.model_path.is_empty() { r.model.as_str() } else { r.model_path.as_str() }).unwrap_or("");
    let status = crate::local_model::status_json(&runtime, port, expected_model);
    let running = status.get("running").and_then(|x| x.as_bool()).unwrap_or(false);
    let mut ro = Json::obj();
    ro.set("port", Json::Num(port as f64));
    ro.set("ok", Json::Bool(running));
    ro.set("port_open", Json::Bool(status.get("port_open").and_then(|x| x.as_bool()).unwrap_or(false)));
    for key in ["healthy", "compatible", "managed", "can_stop", "external", "pid", "stale", "log_path", "model_match"] {
        if let Some(v) = status.get(key) { ro.set(key, v.clone()); }
    }
    out.set("running", ro);
    out.set("status", status);
    out.set("port", Json::Num(port as f64));
    out.set("base_url", Json::Str(route.as_ref().map(|r| r.base_url.clone()).unwrap_or_else(|| cfg_str(&cfg, "base_url").to_string())));
    out.set("model", Json::Str(route.as_ref().map(|r| r.model.clone()).unwrap_or_else(|| cfg_str(&cfg, "model").to_string())));
    out.set("log_path", Json::Str(runtime.log_path(port).display().to_string()));

    let mut devices = Vec::new();
    let mut warning = String::new();
    let mut backend = "unknown".to_string();
    if args.get("probe_devices").map(|s| s == "1" || s == "true").unwrap_or(false) {
        if let Some(path) = &llama {
            let log = runtime.device_log_path();
            match crate::local_model::probe_devices(path, &log) {
                Ok((mut found, device_warning)) => {
                    let recommended = crate::local_model::recommend_device(&found, &saved_device, model_size_mib);
                    for d in &mut found { d.recommended = d.id == recommended; }
                    devices = found.iter().map(|d| {
                        let mut o = Json::obj();
                        o.set("id", Json::Str(d.id.clone()));
                        o.set("name", Json::Str(d.name.clone()));
                        o.set("total_mib", Json::Num(d.total_mib as f64));
                        o.set("free_mib", Json::Num(d.free_mib as f64));
                        o.set("recommended", Json::Bool(d.recommended));
                        o
                    }).collect();
                    backend = if found.iter().any(|d| d.id.starts_with("Vulkan")) { "vulkan".into() }
                        else if found.iter().any(|d| d.id.starts_with("CUDA")) { "cuda".into() }
                        else if found.iter().any(|d| d.id.starts_with("ROCm")) { "rocm".into() } else { "cpu".into() };
                    warning = device_warning;
                    out.set("recommended_device", Json::Str(recommended));
                    out.set("device_log_path", Json::Str(log.display().to_string()));
                }
                Err(e) => {
                    warning = e.message;
                    out.set("device_error", Json::Str(e.code.into()));
                    out.set("device_log_path", Json::Str(log.display().to_string()));
                }
            }
            out.set("device_log_path", Json::Str(log.display().to_string()));
        } else {
            warning = "未找到 llama-server，无法枚举 GPU".into();
        }
    }
    out.set("backend", Json::Str(backend));
    out.set("devices", Json::Arr(devices));
    out.set("warning", Json::Str(warning));
    out.set("saved_llama_paths", Json::Arr(saved_llama.into_iter().map(Json::Str).collect()));

    let instances: Vec<Json> = crate::local_model::list_records(&runtime).into_iter().map(|r| {
        let p = r.port;
        crate::local_model::status_json(&runtime, p, &r.model_path)
    }).collect();
    out.set("instances", Json::Arr(instances));
    Ok(out)
}

fn parse_port(args: &HashMap<String, String>, default: Option<u16>) -> Result<u16, ToolError> {
    let Some(raw) = args.get("port").map(|s| s.trim()) else {
        return default.ok_or_else(|| err("invalid_argument", "缺少有效端口"));
    };
    if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
        return Err(err("invalid_argument", format!("port 必须是 1–65535 的整数，收到 {raw:?}")));
    }
    let value = raw.parse::<u32>().unwrap_or(u32::MAX);
    if value == 0 || value > 65535 {
        return Err(err("invalid_argument", format!("port 必须是 1–65535 的整数，收到 {raw:?}")));
    }
    Ok(value as u16)
}

fn parse_u32_arg(args: &HashMap<String, String>, keys: &[&str], default: u32) -> Result<u32, ToolError> {
    for key in keys {
        if let Some(value) = args.get(*key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            return value.parse::<u32>().map_err(|_| err("invalid_argument", format!("{key} 必须是非负整数")));
        }
    }
    Ok(default)
}

/// 启动/接入本地模型；只有健康且模型匹配的 llama.cpp/OpenAI 兼容服务才会写入配置。
pub fn agent_local_start(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let port = parse_port(args, Some(local_port(root)?))?;
    let runtime = crate::local_model::LocalRuntime::from_environment();
    let log_path = runtime.log_path(port);
    let llama_arg = args.get("llama_path").or_else(|| args.get("llama")).map(String::as_str);
    let (saved_llama, _, saved_device) = saved_local_settings()?;
    let llama = find_llama(llama_arg, root, &saved_llama).ok_or_else(|| {
        crate::local_model::local_error(
            "llama_not_found",
            "没找到 llama-server：设置 llama_path、YUHENG_LLAMA 或加入 PATH；不会扫描整盘",
            &log_path,
            "安装 llama.cpp 后在参数中填写 llama_path，或设置 YUHENG_LLAMA / 加入 PATH。",
        )
    })?;
    let route_model = match args.get("route_id").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let id = raw.parse::<i64>().map_err(|_| err("invalid_argument", "route_id 必须是整数"))?;
            store::route_by_id(id).map_err(|e| err("db", crate::db::public_storage_error(&e)))?
                .filter(|r| !r.model_path.is_empty()).map(|r| PathBuf::from(r.model_path))
        }
        None => None,
    };
    let model = args.get("model_path").or_else(|| args.get("model"))
        .map(|s| s.trim()).filter(|s| !s.is_empty()).map(PathBuf::from)
        .or(route_model)
        .ok_or_else(|| {
            crate::local_model::local_error(
                "model_not_found",
                "还没选模型文件（.gguf）",
                &log_path,
                "选择 .gguf 模型文件，或先为本地路由保存 model_path。",
            )
        })?;
    if !model.is_file() {
        return Err(crate::local_model::local_error(
            "model_not_found",
            format!("模型文件不存在: {}", model.display()),
            &log_path,
            "检查 GGUF 路径是否存在、文件名是否拼写正确以及磁盘是否可读。",
        ));
    }
    let requested_device = args.get("device").or_else(|| args.get("gpu_device")).map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()).unwrap_or(saved_device);
    let model_size_mib = model.metadata().map(|m| (m.len() / 1048576) as u64).unwrap_or(0);
    let device = if requested_device.is_empty() {
        let log = crate::local_model::LocalRuntime::from_environment().device_log_path();
        match crate::local_model::probe_devices(&llama, &log) {
            Ok((devices, _)) => crate::local_model::recommend_device(&devices, "", model_size_mib),
            Err(_) => "cpu".into(),
        }
    } else {
        requested_device
    };
    let context_window = parse_u32_arg(args, &["context_window", "context"], 8192)?;
    let gpu_layers = parse_u32_arg(args, &["gpu_layers", "ngl"], if device.eq_ignore_ascii_case("cpu") { 0 } else { 99 })? as i32;
    let flash_attention = args.get("flash_attention").or_else(|| args.get("fa"))
        .map(|s| !matches!(s.to_ascii_lowercase().as_str(), "0" | "false" | "off")).unwrap_or(true);
    let opts = crate::local_model::LocalStartOptions {
        llama_path: llama.display().to_string(),
        model_path: model.display().to_string(),
        port,
        device: device.clone(),
        gpu_layers,
        context_window,
        flash_attention,
    };
    let outcome = crate::local_model::start_service(&runtime, opts.clone())?;
    let alias = model_alias(&model);
    let base = format!("http://127.0.0.1:{port}/v1");

    let mut cfg = load_config(root);
    cfg.set("base_url", Json::Str(base.clone()));
    cfg.set("model", Json::Str(alias.clone()));
    let path = write_config(root, &cfg.to_pretty())?;
    let routes = store::list_routes(false).map_err(|e| err("db", crate::db::public_storage_error(&e)))?;
    let existing = routes.iter().find(|r| r.base_url.trim_end_matches('/') == base.trim_end_matches('/'))
        .or_else(|| routes.iter().find(|r| r.label == "默认" && r.is_local()));
    let route = match existing {
        Some(r) => store::update_route_ex(r.id, store::RouteUpdate {
            label: Some(if r.label == "默认" { "默认".into() } else { r.label.clone() }),
            base_url: Some(base.clone()),
            model: Some(alias.clone()),
            priority: Some(1),
            enabled: Some(true),
            provider: Some("llama.cpp".into()),
            context_window: Some(context_window as i64),
            llama_path: Some(llama.display().to_string()),
            model_path: Some(model.display().to_string()),
            gpu_device: Some(device.clone()),
            ..store::RouteUpdate::default()
        }),
        None => store::add_route_ex(store::NewRoute {
            label: "本地".into(),
            base_url: base.clone(),
            model: alias.clone(),
            priority: Some(1),
            provider: Some("llama.cpp".into()),
            context_window: Some(context_window as i64),
            llama_path: Some(llama.display().to_string()),
            model_path: Some(model.display().to_string()),
            gpu_device: Some(device.clone()),
            ..store::NewRoute::default()
        }),
    }.map_err(|e| err("db", crate::db::public_storage_error(&e)))?;

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("reused", Json::Bool(outcome.reused));
    out.set("port", Json::Num(port as f64));
    out.set("base_url", Json::Str(base));
    out.set("model", Json::Str(alias));
    out.set("route_id", Json::Num(route.id as f64));
    out.set("device", Json::Str(device));
    out.set("gpu_layers", Json::Num(gpu_layers as f64));
    out.set("context_window", Json::Num(context_window as f64));
    out.set("flash_attention", Json::Bool(flash_attention));
    out.set("flash_retry", Json::Bool(outcome.flash_retry));
    out.set("log_path", Json::Str(outcome.log_path.display().to_string()));
    out.set("config", Json::Str(path.display().to_string()));
    if let Some(record) = outcome.record {
        out.set("pid", Json::Num(record.pid as f64));
        out.set("managed", Json::Bool(record.yuheng_started));
    }
    if !outcome.warning.is_empty() { out.set("warning", Json::Str(outcome.warning)); }
    Ok(out)
}

pub fn agent_local_stop(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let port = parse_port(args, Some(local_port(root)?))?;
    let runtime = crate::local_model::LocalRuntime::from_environment();
    crate::local_model::stop_record(&runtime, port)
}

pub fn agent_local_status(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let route = match args.get("route_id").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let id = raw.parse::<i64>().map_err(|_| err("invalid_argument", "route_id 必须是整数"))?;
            store::route_by_id(id).map_err(|e| err("db", crate::db::public_storage_error(&e)))?
        }
        None => current_local_route(root)?,
    };
    let default_port = match route.as_ref() {
        Some(r) => Some(route_port(r)?),
        None => Some(8090),
    };
    let port = parse_port(args, default_port)?;
    let runtime = crate::local_model::LocalRuntime::from_environment();
    let expected = route.as_ref().map(|r| if r.model_path.is_empty() { r.model.as_str() } else { r.model_path.as_str() }).unwrap_or("");
    let mut status = crate::local_model::status_json(&runtime, port, expected);
    if let Some(route) = route {
        status.set("route_id", Json::Num(route.id as f64));
        status.set("base_url", Json::Str(route.base_url));
        status.set("model", Json::Str(route.model));
    }
    Ok(status)
}

pub fn agent_local_log(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let port = parse_port(args, Some(local_port(root)?))?;
    let runtime = crate::local_model::LocalRuntime::from_environment();
    let path = if args.get("device").map(|s| s == "1" || s == "true").unwrap_or(false) {
        runtime.device_log_path()
    } else {
        runtime.log_path(port)
    };
    let lines = args.get("lines").and_then(|s| s.parse().ok()).unwrap_or(40).min(400);
    let tail = crate::local_model::read_log_tail(&path, lines);
    let mut out = Json::obj();
    out.set("port", Json::Num(port as f64));
    out.set("log_path", Json::Str(path.display().to_string()));
    out.set("log_tail", Json::Str(tail));
    out.set("lines", Json::Num(lines as f64));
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

pub(crate) struct RouteStatusOverview {
    configured: bool,
    usable: Option<bool>,
    usable_known: bool,
    selected: Option<(i64, String, String)>,
    fallback: Option<FallbackSelection>,
    routes: Vec<Json>,
}

impl RouteStatusOverview {
    pub fn apply(&self, out: &mut Json, legacy_configured: Option<bool>) {
        let configured = if self.routes.is_empty() {
            legacy_configured.unwrap_or(false)
        } else {
            self.configured
        };
        out.set("configured", Json::Bool(configured));
        out.set("usable", self.usable.map(Json::Bool).unwrap_or(Json::Null));
        out.set("usable_known", Json::Bool(self.usable_known));
        out.set("reachable", self.usable.map(Json::Bool).unwrap_or(Json::Null));
        out.set("reachable_known", Json::Bool(self.usable_known));
        if let Some((id, model, label)) = &self.selected {
            out.set("selected_route_id", Json::Num(*id as f64));
            out.set("selected_model", Json::Str(model.clone()));
            out.set("selected_label", Json::Str(label.clone()));
        } else {
            out.set("selected_route_id", Json::Null);
            out.set("selected_model", Json::Str(String::new()));
        }
        out.set("active_fallback", Json::Bool(self.fallback.is_some()));
        if let Some(fallback) = &self.fallback {
            for (key, value) in fallback.to_json().as_obj().into_iter().flatten() {
                out.set(key, value.clone());
            }
        }
        out.set("routes", Json::Arr(self.routes.clone()));
    }
}

/// 两个路由读接口的唯一汇总口径：本次本地探测优先于历史状态；
/// 云端没有实时探测时才使用 last_status。混合“已知失败 + 未检测云端”不能判定全挂。
pub(crate) fn route_status_overview(routes: &[Route]) -> RouteStatusOverview {
    struct Eval {
        reachable: Option<bool>,
        known: bool,
        failed: bool,
    }
    let mut evals: HashMap<i64, Eval> = HashMap::new();
    let mut routes_json = Vec::new();
    for r in routes {
        let mut j = r.to_json(true);
        if r.is_local() {
            match route_port(r) {
                Ok(port) => {
                    let expected = if r.model_path.is_empty() { r.model.as_str() } else { r.model_path.as_str() };
                    let live = crate::local_model::inspect_service(port, expected);
                    // 目标路由必须健康、兼容且模型匹配；仅有端口或 OpenAI 响应不算目标可用。
                    let ok = live.healthy && live.compatible() && live.model_match == Some(true);
                    evals.insert(r.id, Eval { reachable: Some(ok), known: true, failed: !ok });
                    j.set("reachable", Json::Bool(ok));
                    j.set("reachable_known", Json::Bool(true));
                    j.set("reachability_source", Json::Str("live".into()));
                    j.set("live_reachable", Json::Bool(ok));
                    j.set("live_checked", Json::Bool(true));
                    j.set("model_match", live.model_match.map(Json::Bool).unwrap_or(Json::Null));
                    j.set("match_basis", Json::Str(live.match_basis));
                    if let Some(path) = live.model_path {
                        j.set("actual_model_path", Json::Str(path));
                    }
                    j.set("live_log_path", Json::Str(crate::local_model::LocalRuntime::from_environment().log_path(port).display().to_string()));
                }
                Err(e) => {
                    // 路由端口配置本身非法：不得探测 8090，按配置错误处理。
                    evals.insert(r.id, Eval { reachable: Some(false), known: true, failed: true });
                    j.set("reachable", Json::Bool(false));
                    j.set("reachable_known", Json::Bool(true));
                    j.set("reachability_source", Json::Str("config_invalid".into()));
                    j.set("live_reachable", Json::Bool(false));
                    j.set("live_checked", Json::Bool(false));
                    j.set("port_error", Json::Str(e.code.to_string()));
                    j.set("port_error_message", Json::Str(e.message));
                }
            }
        } else {
            let known = r.last_status == "ok" || r.last_status == "fail";
            let reachable = if known { Some(r.last_status == "ok") } else { None };
            evals.insert(r.id, Eval { reachable, known, failed: reachable == Some(false) });
            j.set("reachable", reachable.map(Json::Bool).unwrap_or(Json::Null));
            j.set("reachable_known", Json::Bool(known));
            j.set("reachability_source", Json::Str(if known { "last_status" } else { "unverified" }.into()));
            j.set("live_reachable", Json::Null);
            j.set("live_checked", Json::Bool(false));
        }
        routes_json.push(j);
    }

    let enabled: Vec<&Route> = routes.iter().filter(|r| r.enabled).collect();
    let any_ok = enabled.iter().any(|r| evals.get(&r.id).and_then(|e| e.reachable) == Some(true));
    let all_known = enabled.iter().all(|r| evals.get(&r.id).map(|e| e.known).unwrap_or(false));
    let (usable, usable_known) = if any_ok {
        (Some(true), true)
    } else if enabled.is_empty() || all_known {
        (Some(false), true)
    } else {
        // 至少还有一条未检测云端，不能凭已知失败断言没有可用模型。
        (None, false)
    };
    let selected_route = enabled.iter().copied().find(|r| evals.get(&r.id).and_then(|e| e.reachable) == Some(true))
        .or_else(|| enabled.iter().copied().find(|r| evals.get(&r.id).map(|e| !e.failed).unwrap_or(true)));
    let selected = selected_route.map(|r| (r.id, r.model.clone(), r.label.clone()));
    let first = enabled.first().copied();
    let fallback = match (first, selected_route, usable) {
        (Some(first), Some(selected), Some(true)) if first.id != selected.id && evals.get(&first.id).map(|e| e.failed).unwrap_or(false) => {
            Some(FallbackSelection {
                from_id: first.id,
                from_label: first.label.clone(),
                to_id: selected.id,
                to_label: selected.label.clone(),
                step: 0,
                at: now_ts(),
            })
        }
        _ => None,
    };
    RouteStatusOverview {
        configured: !enabled.is_empty(),
        usable: if enabled.is_empty() { Some(false) } else { usable },
        usable_known: if enabled.is_empty() { true } else { usable_known },
        selected,
        fallback,
        routes: routes_json,
    }
}

pub fn agent_config(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let action = args.get("action").map(|s| s.as_str()).unwrap_or("get");
    let mut saved: Option<PathBuf> = None;
    let mut storage_warnings: Vec<String> = Vec::new();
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
            if let Err(error) = sync_default_route(&base, &key, &model) {
                storage_warnings.push(crate::db::public_storage_error(&error));
            }
        }
    } else if action == "clear" {
        saved = Some(write_config(root, "{}\n")?);
        match store::list_routes(false) {
            Ok(routes) => {
                for r in routes {
                    if let Err(error) = store::delete_route(r.id) {
                        storage_warnings.push(crate::db::public_storage_error(&error));
                    }
                }
            }
            Err(error) => storage_warnings.push(crate::db::public_storage_error(&error)),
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
    let legacy_configured = !base.is_empty() && (!key.is_empty() || local);
    out.set("configured", Json::Bool(legacy_configured));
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
        Json::Num(cfg.get("max_steps").and_then(|x| x.as_f64()).unwrap_or(24.0)),
    );
    out.set("rag", Json::Bool(config_flag(root, "rag", false)));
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
    // 路由视图：查询失败必须返回错误，不能把存储故障显示成“没有模型”。
    // 数据库为空时与 /models/routes 一样把旧 agent.json 合成为 legacy 路由（不写库）。
    let routes = routes_for_views(root)?;
    let overview = route_status_overview(&routes);
    overview.apply(&mut out, None);
    // 路由表是唯一真源：有选中路由时顶层 model 也回显该路由，避免 UI 显示遗留 agent.json 里的旧模型名
    if let Some((_id, model, _label)) = &overview.selected {
        out.set("model", Json::Str(model.clone()));
    }
    out.set("route_count", Json::Num(routes.len() as f64));
    out.set("routes_known", Json::Bool(true));
    out.set("degraded", Json::Bool(!storage_warnings.is_empty()));
    if let Some(error) = storage_warnings.first() {
        out.set("storage_error", Json::Str(error.clone()));
    }
    match store::active_project() {
        Ok(Some(p)) => {
            let root_exists = p.root_path().is_dir();
            out.set("project", Json::Str(p.slug));
            out.set("project_root", Json::Str(p.root));
            out.set("root_exists", Json::Bool(root_exists));
            out.set("root_missing", Json::Bool(!root_exists));
        }
        Ok(None) => {}
        Err(error) => {
            out.set("degraded", Json::Bool(true));
            out.set(
                "storage_error",
                Json::Str(crate::db::public_storage_error(&error)),
            );
        }
    }
    Ok(out)
}

/* ------------------------------- HTTP ------------------------------- */

pub(crate) fn http_post(url: &str, key: &str, body: &str, timeout_secs: u64) -> Result<Json, ToolError> {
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
        .arg("-H")
        .arg("Expect:")
        .arg("--http1.1")
        .arg("--connect-timeout")
        .arg("20")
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
    let first_route = store::list_routes(true)
        .map_err(|e| err("db", crate::db::public_storage_error(&e)))?
        .into_iter()
        .next();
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

/// 发给模型的消息副本：历史里残留的规范工具名（带点）统一换成出站别名，
/// 严格校验 function.name 的服务（DeepSeek）重放旧会话时才不会 400。
fn wire_messages(messages: &[Json]) -> Vec<Json> {
    let mut out: Vec<Json> = messages
        .iter()
        .map(|m| {
            let mut out = m.clone();
            let calls: Vec<Json> = match out.get("tool_calls") {
                Some(Json::Arr(a)) => a.clone(),
                _ => Vec::new(),
            };
            if !calls.is_empty() {
                let fixed: Vec<Json> = calls
                    .into_iter()
                    .map(|c| {
                        let mut c2 = c;
                        let mut f = c2.get("function").cloned().unwrap_or_else(Json::obj);
                        if let Some(n) = f.get("name").and_then(|x| x.as_str()).map(|s| s.to_string()) {
                            f.set("name", Json::Str(wire_tool_name(&n)));
                            c2.set("function", f);
                        }
                        c2
                    })
                    .collect();
                out.set("tool_calls", Json::Arr(fixed));
            }
            if out.get("role").and_then(|x| x.as_str()) == Some("tool") {
                if let Some(n) = out.get("name").and_then(|x| x.as_str()).map(|s| s.to_string()) {
                    out.set("name", Json::Str(wire_tool_name(&n)));
                }
            }
            // 思考过程只用于本机展示，不回传给模型：DeepSeek 等会拒绝历史里的 reasoning_content。
            if let Json::Obj(items) = &out {
                let kept: Vec<(String, Json)> = items
                    .iter()
                    .filter(|(k, _)| {
                        k != "reasoning"
                            && k != "reasoning_content"
                            && k != "attachments"
                    })
                    .cloned()
                    .collect();
                out = Json::Obj(kept);
            }
            out
        })
        .collect();
    // 空 assistant（正文空、也没有 tool_calls）不携带任何信息，但严格校验的服务会判 400：
    // "content, tool_calls or reasoning_content must be set"。思考只写进 reasoning 的那一轮
    // 就会留下这种消息，续聊时被重新发出去就整段会话卡死。这里直接丢掉，旧会话也能自愈。
    out.retain(|m| {
        if m.get("role").and_then(|x| x.as_str()) != Some("assistant") {
            return true;
        }
        let has_text = m
            .get("content")
            .and_then(|x| x.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let has_calls = matches!(m.get("tool_calls"), Some(Json::Arr(a)) if !a.is_empty());
        has_text || has_calls
    });
    out
}

fn request_body(cfg: &Json, messages: &[Json], tools: Option<&Json>, stream: bool) -> Json {
    let mut body = Json::obj();
    body.set("model", Json::Str(cfg_str(cfg, "model").to_string()));
    body.set("messages", Json::Arr(wire_messages(messages)));
    body.set(
        "temperature",
        Json::Num(cfg.get("temperature").and_then(|x| x.as_f64()).unwrap_or(0.2)),
    );
    if let Some(t) = tools {
        body.set("tools", t.clone());
        body.set("tool_choice", Json::Str("auto".into()));
    }
    let numeric_or_string = |key: &str| -> f64 {
        cfg.get(key).and_then(|x| x.as_f64())
            .or_else(|| cfg_str(cfg, key).trim().parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    let route_output = numeric_or_string("max_output_tokens");
    let explicit_output = numeric_or_string("max_tokens");
    // WP2 只迁移并传递预算；完整上下文压缩由 WP4 实现。
    let max_output = if route_output > 0.0 {
        route_output
    } else if explicit_output > 0.0 {
        explicit_output
    } else {
        8192.0
    };
    body.set("max_tokens", Json::Num(max_output));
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
        id: 0,
        label: "旧配置".to_string(),
        base_url: base.clone(),
        api_key: cfg_str(&cfg, "api_key").to_string(),
        model: cfg_str(&cfg, "model").to_string(),
        priority: 0,
        enabled: true,
        timeout_s: 120,
        last_status: "idle".to_string(),
        last_error: String::new(),
        last_ok_at: 0.0,
        fail_count: 0,
        provider: if is_local_base(&base) { "llama.cpp" } else { "openai-compatible" }.to_string(),
        context_window: 0,
        max_output_tokens: 0,
        context_auto: true,
        llama_path: String::new(),
        model_path: String::new(),
        gpu_device: String::new(),
        legacy: true,
    })
}

/// 两个读接口统一的路由列表：数据库为空时把旧 agent.json 合成一条仅内存的
/// legacy 路由（id=0），不写库、不泄漏明文 Key，保证 `/agent/config` 与 `/models/routes` 同口径。
pub(crate) fn routes_for_views(root: &Path) -> Result<Vec<Route>, ToolError> {
    let mut list = store::list_routes(false)
        .map_err(|e| err("db", crate::db::public_storage_error(&e)))?;
    if list.is_empty() {
        if let Some(r) = legacy_route(root) {
            list.push(r);
        }
    }
    Ok(list)
}

/// 按优先级取候选路由；库里为空时把旧配置迁进来（迁移失败就只在内存里用）。
pub fn route_candidates(root: &Path) -> Result<Vec<Route>, ToolError> {
    let mut list = store::list_routes(true)
        .map_err(|e| err("db", crate::db::public_storage_error(&e)))?;
    if list.is_empty() && store::list_routes(false)?.is_empty() {
        if let Some(r) = legacy_route(root) {
            match store::add_route(&r.label, &r.base_url, &r.api_key, &r.model, Some(10), Some(120)) {
                Ok(saved) => list.push(saved),
                Err(_) => list.push(r),
            }
        }
    }
    Ok(list)
}

fn apply_route_budget(cfg: &mut Json, r: &Route) {
    cfg.set("provider", Json::Str(r.provider.clone()));
    cfg.set("context_window", Json::Num(r.context_window as f64));
    cfg.set("max_output_tokens", Json::Num(r.max_output_tokens as f64));
    cfg.set("context_auto", Json::Bool(r.context_auto));
}

/// 把一条路由套进基础配置：温度 / max_tokens / RAG 等设置仍由 config 提供。
fn route_to_cfg(base: &Json, r: &Route) -> Json {
    let mut cfg = base.clone();
    apply_route_budget(&mut cfg, r);
    cfg.set("base_url", Json::Str(r.base_url.clone()));
    cfg.set("api_key", Json::Str(r.api_key.clone()));
    cfg.set("model", Json::Str(r.model.clone()));
    cfg.set("provider", Json::Str(r.provider.clone()));
    cfg.set("context_window", Json::Num(r.context_window as f64));
    cfg.set("max_output_tokens", Json::Num(r.max_output_tokens as f64));
    cfg.set("context_auto", Json::Bool(r.context_auto));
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

#[derive(Debug, Clone, PartialEq)]
pub struct FallbackSelection {
    pub from_id: i64,
    pub from_label: String,
    pub to_id: i64,
    pub to_label: String,
    pub step: usize,
    pub at: f64,
}

#[derive(Debug, Clone, Default)]
pub struct RequestRouteTrace {
    pub attempts: Vec<Json>,
    pub first: Option<FallbackSelection>,
    pub last: Option<FallbackSelection>,
    pub count: usize,
}

impl RequestRouteTrace {
    pub fn record(&mut self, _route_id: i64, fallback: Option<FallbackSelection>, step: usize) {
        if let Some(mut fallback) = fallback {
            fallback.step = step;
            if fallback.at == 0.0 {
                fallback.at = now_ts();
            }
            if self.first.is_none() {
                self.first = Some(fallback.clone());
            }
            self.last = Some(fallback);
            self.count += 1;
        }
    }

    pub fn extend_attempts(&mut self, attempts: Vec<Json>) {
        self.attempts.extend(attempts);
    }

    /// 合并另一个请求/worker 已应用在 JSON 上的累计轨迹，保留首次降级并累计次数。
    pub fn merge_json(&mut self, v: &Json, step: usize) {
        if let Some(arr) = v.get("route_attempts").and_then(|x| x.as_arr()) {
            self.attempts.extend(arr.iter().cloned());
        }
        let count = v.get("fallback_count").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
        if count == 0 {
            return;
        }
        let first = FallbackSelection {
            from_id: v.get("fallback_from").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64,
            from_label: v.get("fallback_from_label").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            to_id: v.get("fallback_to").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64,
            to_label: v.get("fallback_to_label").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            step,
            at: v.get("last_fallback_at").and_then(|x| x.as_f64()).unwrap_or(0.0),
        };
        if self.first.is_none() {
            self.first = Some(first.clone());
        }
        let last = FallbackSelection {
            from_id: v.get("last_fallback_from").and_then(|x| x.as_f64()).unwrap_or(first.from_id as f64) as i64,
            from_label: v
                .get("last_fallback_from_label")
                .and_then(|x| x.as_str())
                .unwrap_or(&first.from_label)
                .to_string(),
            to_id: v.get("last_fallback_to").and_then(|x| x.as_f64()).unwrap_or(first.to_id as f64) as i64,
            to_label: v
                .get("last_fallback_to_label")
                .and_then(|x| x.as_str())
                .unwrap_or(&first.to_label)
                .to_string(),
            step: v.get("last_fallback_step").and_then(|x| x.as_f64()).unwrap_or(step as f64) as usize,
            at: v.get("last_fallback_at").and_then(|x| x.as_f64()).unwrap_or(first.at),
        };
        self.last = Some(last);
        self.count += count;
    }

    pub fn active_fallback(&self) -> bool {
        self.first.is_some()
    }

    pub fn apply_json(&self, out: &mut Json) {
        out.set("active_fallback", Json::Bool(self.active_fallback()));
        out.set("fallback_count", Json::Num(self.count as f64));
        out.set("route_attempts", Json::Arr(self.attempts.clone()));
        if let Some(first) = &self.first {
            for (key, value) in first.to_json().as_obj().into_iter().flatten() {
                out.set(key, value.clone());
            }
        }
        if let Some(last) = &self.last {
            out.set("last_fallback_from", Json::Num(last.from_id as f64));
            out.set("last_fallback_from_label", Json::Str(last.from_label.clone()));
            out.set("last_fallback_to", Json::Num(last.to_id as f64));
            out.set("last_fallback_to_label", Json::Str(last.to_label.clone()));
            out.set("last_fallback_step", Json::Num(last.step as f64));
            out.set("last_fallback_at", Json::Num(last.at));
        }
    }
}

impl FallbackSelection {
    fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("fallback_from", Json::Num(self.from_id as f64));
        o.set("fallback_from_label", Json::Str(self.from_label.clone()));
        o.set("fallback_to", Json::Num(self.to_id as f64));
        o.set("fallback_to_label", Json::Str(self.to_label.clone()));
        o
    }
}

fn fallback_for(selected: &Route, attempts: &[Json]) -> Option<FallbackSelection> {
    if attempts.is_empty() {
        return None;
    }
    let from_id = attempts.first().and_then(|a| a.get("id")).and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
    let from_label = attempts.first().and_then(|a| a.get("label")).and_then(|x| x.as_str()).unwrap_or("首选").to_string();
    if from_id == selected.id {
        return None;
    }
    Some(FallbackSelection {
        from_id,
        from_label,
        to_id: selected.id,
        to_label: selected.label.clone(),
        step: 0,
        at: now_ts(),
    })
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

/// 网络瞬断判定：上游连接被重置 / 超时 / 空响应（curl 退出码 7/18/28/35/52/55/56 等），
/// 以及上游限流/过载类提示（rate limit / overloaded / server busy 等）。
/// 这类错误通常是链路抖动或短暂拥堵，同一路由自动重试即可恢复；配置/鉴权/模型参数错误不在此列。
fn is_transient_net_error(e: &ToolError) -> bool {
    if e.code == "cancelled" {
        return false;
    }
    if e.code == "net" {
        return true;
    }
    let lower = e.message.to_ascii_lowercase();
    lower.contains("connection was reset")
        || lower.contains("connection reset")
        || lower.contains("recv failure")
        || lower.contains("send failure")
        || lower.contains("empty reply")
        || lower.contains("timed out")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("overloaded")
        || lower.contains("server busy")
        || lower.contains("temporarily unavailable")
        || lower.contains("service unavailable")
        || lower.contains("bad gateway")
        || lower.contains("模型返回了空内容")
}

/// 同一路由瞬断自动重试次数（不含首次）；重试前退避 400ms / 900ms / 1800ms。
const NET_RETRY_TIMES: usize = 3;

fn net_retry_pause(attempt: usize) {
    // 400, 900, 1800ms：指数退避，给本机网络/上游抖动或短暂限流一点恢复时间
    let ms = 400u64.saturating_mul(1u64 << (attempt.saturating_sub(1).min(4)));
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// 把一次路由调用包进「瞬断自动重试」：只在瞬断、且还没向外输出任何内容时重试。
pub(crate) fn with_net_retry<T>(mut call: impl FnMut() -> Result<T, ToolError>) -> (Result<T, ToolError>, usize) {
    let mut retries = 0usize;
    loop {
        match call() {
            Ok(v) => return (Ok(v), retries),
            Err(e) => {
                if is_transient_net_error(&e) && retries < NET_RETRY_TIMES {
                    retries += 1;
                    net_retry_pause(retries);
                    continue;
                }
                return (Err(e), retries);
            }
        }
    }
}

pub(crate) fn with_retry_note(msg: &str, retries: usize) -> String {
    if retries == 0 {
        msg.to_string()
    } else {
        format!("{}（已自动重试 {} 次仍失败）", msg, retries)
    }
}

/// 依次尝试各条路由：第一条失败打标并换下一条，全挂才报错。
fn chat_with_fallback(
    root: &Path,
    base_cfg: &Json,
    messages: &[Json],
    tools: Option<&Json>,
) -> Result<(Json, Route, Vec<Json>, Option<FallbackSelection>), ToolError> {
    let routes = route_candidates(root)?;
    if routes.is_empty() {
        return Err(err(
            "config",
            "还没有配置模型：完成首启向导，或在「设置 → 模型路由」里加一条（base_url + 模型名）",
        ));
    }
    let mut attempts: Vec<Json> = Vec::new();
    for r in &routes {
        let cfg = route_to_cfg(base_cfg, r);
        let (res, retries) = with_net_retry(|| chat_completion(&cfg, messages, tools));
        match res {
            Ok(v) => {
                if r.id > 0 {
                    let _ = store::mark_route(r.id, true, "");
                }
                let fallback = fallback_for(r, &attempts);
                return Ok((v, r.clone(), attempts, fallback));
            }
            Err(e) => {
                if e.code == "cancelled" {
                    return Err(e);
                }
                if r.id > 0 {
                    let _ = store::mark_route(r.id, false, &e.message);
                }
                attempts.push(attempt_json(r, &with_retry_note(&e.message, retries)));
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
pub(crate) fn plan_team_routes(root: &Path, bound_route_id: i64) -> Result<TeamRoutePlan, ToolError> {
    let mut all = store::list_routes(false)
        .map_err(|e| err("db", crate::db::public_storage_error(&e)))?;
    if all.is_empty() {
        if let Some(r) = legacy_route(root) {
            all.push(r);
        }
    }
    Ok(choose_team_routes(bound_route_id, &all))
}

/// 给成员用的工具 schema：只暴露白名单里的工具（管理面与不可用的领域工具仍然排除）。
pub(crate) fn tools_schema_whitelist(root: &Path, names: &[String]) -> Json {
    let mut arr = Vec::new();
    for t in registry::all() {
        if !names.iter().any(|n| n == t.name) {
            continue;
        }
        let st = crate::pluginmeta::tool_state(root, t.name);
        if st.admin || !st.ok {
            continue;
        }
        arr.push(spec_tool(t));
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
        let (res, retries) = with_net_retry(|| chat_completion(&cfg, messages, tools));
        match res {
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
                attempts.push(attempt_json(r, &with_retry_note(&e.message, retries)));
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
    let plan = plan_team_routes(root, bound_route_id)?;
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

/* ---------------------- WP4 上下文预算（纯函数） ---------------------- */

/// 未知窗口时的保守临时预算（计划 4.1）：先用它，等用户填写真实窗口。
pub(crate) const CONTEXT_UNKNOWN_WINDOW: u32 = 12_000;
/// 固定安全余量（计划 4.1 建议 256）。
pub(crate) const CONTEXT_SAFETY_MARGIN: u32 = 256;
/// token → 字符预算的估算系数：中文约 1 字 1 token，英文约 4 字符 1 token，取中位 3。
const CONTEXT_CHARS_PER_TOKEN: usize = 3;

/// 一次模型调用前的上下文预算（单位 token），字段命名与计划 4.1 对齐。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContextPlan {
    pub context_window: u32,
    pub window_known: bool,
    pub window_estimated: bool,
    pub output_reserve: u32,
    pub system_tools_tokens: u32,
    pub safety_margin: u32,
    pub available_input: i64,
    pub history_limit: u32,
    pub history_limit_source: &'static str,
    pub context_auto: bool,
    pub history_input_tokens: u32,
}

impl ContextPlan {
    pub fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("context_window", Json::Num(self.context_window as f64));
        o.set("window_known", Json::Bool(self.window_known));
        o.set("window_estimated", Json::Bool(self.window_estimated));
        o.set("output_reserve", Json::Num(self.output_reserve as f64));
        o.set("system_tools_tokens", Json::Num(self.system_tools_tokens as f64));
        o.set("safety_margin", Json::Num(self.safety_margin as f64));
        o.set("available_input", Json::Num(self.available_input as f64));
        o.set("history_limit", Json::Num(self.history_limit as f64));
        o.set(
            "history_limit_source",
            Json::Str(self.history_limit_source.to_string()),
        );
        o.set(
            "history_input_tokens",
            Json::Num(self.history_input_tokens as f64),
        );
        o.set("context_auto", Json::Bool(self.context_auto));
        o
    }
}

/// 输出预留：显式 max_output_tokens 优先；否则取窗口 25%，夹在 [256, 2048]。
fn output_reserve_for(context_window: u32, max_output_tokens: u32) -> u32 {
    if max_output_tokens > 0 {
        return max_output_tokens;
    }
    ((context_window as f64 * 0.25).floor() as u32).clamp(256, 2048)
}

/// 计划 4.1 的预算公式。`history_input_tokens>0` 表示手动历史上限。
/// `available_input<=0` 说明窗口放不下系统/工具注入，调用方必须拒绝本次请求并返回
/// `context_config_invalid`，不允许静默截断或硬塞。
pub(crate) fn plan_context(
    context_window: u32,
    max_output_tokens: u32,
    context_auto: bool,
    history_input_tokens: u32,
    system_tools_tokens: u32,
) -> Result<ContextPlan, ToolError> {
    let window_known = context_window > 0;
    let window = if window_known {
        context_window
    } else {
        CONTEXT_UNKNOWN_WINDOW
    };
    let output_reserve = output_reserve_for(window, max_output_tokens);
    let available_input = window as i64
        - output_reserve as i64
        - system_tools_tokens as i64
        - CONTEXT_SAFETY_MARGIN as i64;
    if available_input <= 0 {
        return Err(err(
            "context_config_invalid",
            format!(
                "上下文配置无效：窗口 {} tokens，输出预留 {}，系统/工具 {}，安全余量 {}，可用输入为 {}。请调大上下文窗口，或减少工具/RAG 注入后重试。",
                window, output_reserve, system_tools_tokens, CONTEXT_SAFETY_MARGIN, available_input
            ),
        ));
    }
    let (history_limit, history_limit_source) = if history_input_tokens > 0 {
        (
            (history_input_tokens as i64).min(available_input) as u32,
            "manual",
        )
    } else {
        ((available_input as f64 * 0.85).floor() as u32, "auto")
    };
    Ok(ContextPlan {
        context_window: window,
        window_known,
        window_estimated: !window_known,
        output_reserve,
        system_tools_tokens,
        safety_margin: CONTEXT_SAFETY_MARGIN,
        available_input,
        history_limit: history_limit.max(1),
        history_limit_source,
        context_auto,
        history_input_tokens,
    })
}

/// token 预算换成 `compress_history` 使用的字符预算（估算口径，界面需标注“估算”）。
pub(crate) fn context_chars_budget(tokens: u32) -> usize {
    (tokens as usize)
        .saturating_mul(CONTEXT_CHARS_PER_TOKEN)
        .max(4000)
}

/// 一轮模型输出的归一化结果：文本 + 工具调用 + 思考过程 + 用量。
pub(crate) struct Turn {
    pub content: String,
    pub calls: Vec<Json>,
    pub reasoning: String,
    pub usage: Option<Usage>,
}

/// 流式增量类别：思考过程（CoT）或最终回答正文。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeltaKind {
    Think,
    Content,
}

/// 流式/非流式思考标签（think 开闭标签）；用 unicode 转义写出，避免被上游模板系统误吞。
const THINK_OPEN: &str = "\u{3c}think\u{3e}";
const THINK_CLOSE: &str = "\u{3c}/think\u{3e}";

/// 把非流式回答里以 think 开标签包住的思考段拆出来；不以开标签开头时原样返回。
fn split_inline_think(text: &str) -> (String, String) {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix(THINK_OPEN) {
        if let Some(pos) = rest.find(THINK_CLOSE) {
            let reasoning = rest[..pos].to_string();
            let content = rest[pos + THINK_CLOSE.len()..].trim_start().to_string();
            return (reasoning, content);
        }
        return (rest.to_string(), String::new());
    }
    (String::new(), text.to_string())
}

/// 流式拆分：仅当输出以 think 开标签开头时，把标签内文本当思考过程，
/// 否则按正文原样透传，避免回答里提到标签时被误拆。
struct InlineThinkSplitter {
    decided: bool,
    in_think: bool,
    buf: String,
}

enum ThinkPart {
    Think(String),
    Content(String),
}

/// 返回 buf 末尾可能是 tag 前缀的最长字节数（tag 为纯 ASCII）。
fn trailing_tag_prefix_len(buf: &str, tag: &str) -> usize {
    let max = (tag.len() - 1).min(buf.len());
    for k in (1..=max).rev() {
        if buf.as_bytes().ends_with(&tag.as_bytes()[..k]) {
            return k;
        }
    }
    0
}

impl InlineThinkSplitter {
    fn new() -> Self {
        InlineThinkSplitter {
            decided: false,
            in_think: false,
            buf: String::new(),
        }
    }

    fn feed(&mut self, chunk: &str) -> Vec<ThinkPart> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        if !self.decided {
            let lead = self.buf.len() - self.buf.trim_start().len();
            let rest = &self.buf[lead..];
            if rest.is_empty() {
                return out;
            }
            if rest.starts_with(THINK_OPEN) {
                self.decided = true;
                self.in_think = true;
                let cut = lead + THINK_OPEN.len();
                self.buf = self.buf[cut..].to_string();
            } else if THINK_OPEN.starts_with(rest) {
                // 目前只是开标签的前缀，等后续分片再判断
                return out;
            } else {
                self.decided = true;
                self.in_think = false;
                let b = std::mem::take(&mut self.buf);
                if !b.is_empty() {
                    out.push(ThinkPart::Content(b));
                }
                return out;
            }
        }
        if self.in_think {
            if let Some(pos) = self.buf.find(THINK_CLOSE) {
                let before = self.buf[..pos].to_string();
                let after = self.buf[pos + THINK_CLOSE.len()..].to_string();
                if !before.is_empty() {
                    out.push(ThinkPart::Think(before));
                }
                self.in_think = false;
                self.buf = after;
                if !self.buf.is_empty() {
                    out.push(ThinkPart::Content(std::mem::take(&mut self.buf)));
                }
            } else {
                let keep = trailing_tag_prefix_len(&self.buf, THINK_CLOSE);
                let split = self.buf.len() - keep;
                if split > 0 {
                    out.push(ThinkPart::Think(self.buf[..split].to_string()));
                    self.buf = self.buf[split..].to_string();
                }
            }
        } else {
            let b = std::mem::take(&mut self.buf);
            if !b.is_empty() {
                out.push(ThinkPart::Content(b));
            }
        }
        out
    }

    fn finish(&mut self) -> Vec<ThinkPart> {
        let b = std::mem::take(&mut self.buf);
        if b.is_empty() {
            return Vec::new();
        }
        if self.in_think {
            vec![ThinkPart::Think(b)]
        } else {
            vec![ThinkPart::Content(b)]
        }
    }
}


/// 编排/摘要等辅助调用也走统一路由选择，避免继续使用旧 cfg 的单一模型覆盖。
pub(crate) fn chat_once_routed(
    root: &Path,
    cfg: &Json,
    messages: &[Json],
    tools: Option<&Json>,
) -> Result<(Turn, Route, Option<FallbackSelection>), ToolError> {
    let (turn, route, _attempts, fallback) = chat_once_routed_full(root, cfg, messages, tools)?;
    Ok((turn, route, fallback))
}

/// 与 `chat_once_routed` 相同，但额外返回失败尝试轨迹，供编排层累计降级事实。
pub(crate) fn chat_once_routed_full(
    root: &Path,
    cfg: &Json,
    messages: &[Json],
    tools: Option<&Json>,
) -> Result<(Turn, Route, Vec<Json>, Option<FallbackSelection>), ToolError> {
    let (response, route, attempts, fallback) = chat_with_fallback(root, cfg, messages, tools)?;
    let turn = turn_from_response(&response)?;
    Ok((turn, route, attempts, fallback))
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
    let mut content = m
        .get("content")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    // 支持可见思考的模型：DeepSeek/Qwen 等把思考放在 reasoning_content / reasoning；
    // 部分本地服务把 think 标签直接拼在 content 开头，这里统一拆出思考过程。
    let mut reasoning = m
        .get("reasoning_content")
        .and_then(|x| x.as_str())
        .or_else(|| m.get("reasoning").and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string();
    if reasoning.is_empty() {
        let (r, c) = split_inline_think(&content);
        if !r.is_empty() {
            reasoning = r;
            content = c;
        }
    }
    let calls = m
        .get("tool_calls")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    // 整包响应同样不允许「什么都没有」被当成成功（否则界面会静默空白）
    if content.trim().is_empty() && calls.is_empty() && reasoning.trim().is_empty() {
        return Err(err(
            "model",
            "模型返回了空内容：响应里没有正文、思考或工具调用（上游异常时可稍后重试）",
        ));
    }
    Ok(Turn {
        content,
        calls,
        reasoning,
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

/// 用 curl 流式读 SSE：逐块把思考/正文增量交给回调（DeltaKind 区分），同时合并 tool_calls。
/// 回调返回 false（前端断开）或全局取消标记置位时，立即杀掉 curl 并返回 cancelled。
fn chat_completion_stream(
    cfg: &Json,
    messages: &[Json],
    tools: Option<&Json>,
    on_delta: &mut dyn FnMut(DeltaKind, &str) -> bool,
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
        // 关掉 Expect: 100-continue（部分代理/安全软件会让大请求体卡住或被重置）；
        // 固定 HTTP/1.1，避免某些中间设备对 HTTP/2 长流式连接的 Reset。
        .arg("-H")
        .arg("Expect:")
        .arg("--http1.1")
        .arg("--connect-timeout")
        .arg("20")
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
    let mut reasoning = String::new();
    let mut calls: Vec<Json> = Vec::new();
    let mut usage: Option<Usage> = None;
    let mut raw = String::new();
    let mut sse_seen = false;
    let mut cancelled = false;
    let mut splitter = InlineThinkSplitter::new();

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
            // 可见思考字段：OpenAI 兼容的 reasoning_content / reasoning
            if let Some(rt) = d
                .get("reasoning_content")
                .and_then(|x| x.as_str())
                .or_else(|| d.get("reasoning").and_then(|x| x.as_str()))
            {
                if !rt.is_empty() {
                    reasoning.push_str(rt);
                    if !on_delta(DeltaKind::Think, rt) {
                        cancelled = true;
                        break;
                    }
                }
            }
            if let Some(t) = d.get("content").and_then(|x| x.as_str()) {
                if !t.is_empty() {
                    for part in splitter.feed(t) {
                        match part {
                            ThinkPart::Think(x) => {
                                reasoning.push_str(&x);
                                if !on_delta(DeltaKind::Think, &x) {
                                    cancelled = true;
                                    break;
                                }
                            }
                            ThinkPart::Content(x) => {
                                content.push_str(&x);
                                if !on_delta(DeltaKind::Content, &x) {
                                    cancelled = true;
                                    break;
                                }
                            }
                        }
                    }
                    if cancelled {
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
    // 冲掉流式拆分器里可能残留的标签前缀/尾段
    if !cancelled {
        for part in splitter.finish() {
            match part {
                ThinkPart::Think(x) => {
                    reasoning.push_str(&x);
                    if !on_delta(DeltaKind::Think, &x) {
                        cancelled = true;
                        break;
                    }
                }
                ThinkPart::Content(x) => {
                    content.push_str(&x);
                    if !on_delta(DeltaKind::Content, &x) {
                        cancelled = true;
                        break;
                    }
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
    let exit_code = status.code().unwrap_or(-1);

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
                exit_code,
                truncate(stderr.trim(), 300)
            ),
        ));
    }
    // 流已经开始但异常结束（中途被重置/断开）：不能把半截内容当成正常完成，
    // 明确报 net 错误——上层在还没往外吐过字时可以自动重试，已吐过字也能让用户看到中断原因。
    if exit_code != 0 {
        return Err(err(
            "net",
            format!(
                "模型流式响应中断（curl 退出码 {}）：{}",
                exit_code,
                truncate(stderr.trim(), 300)
            ),
        ));
    }
    // 流正常结束却什么都没给（无正文 / 无思考 / 无工具调用）：以前会静默以空回复结束，
    // 现在明确报错，避免用户看到「已完成」但一片空白。
    if content.trim().is_empty() && calls.is_empty() && reasoning.trim().is_empty() {
        return Err(err(
            "model",
            "模型返回了空内容：流式响应没有正文、思考或工具调用（上游异常或网络中断时会出现，可稍后重试）",
        ));
    }
    Ok(Turn {
        content,
        calls,
        reasoning,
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
) -> Result<(Turn, Route, Vec<Json>, Option<FallbackSelection>), ToolError> {
    let routes = route_candidates(root)?;
    if routes.is_empty() {
        return Err(err(
            "config",
            "还没有配置模型：完成首启向导，或在「设置 → 模型路由」里加一条（base_url + 模型名）",
        ));
    }
    let mut attempts: Vec<Json> = Vec::new();
    for r in &routes {
        let cfg = route_to_cfg(base_cfg, r);
        let mut retries = 0usize;
        loop {
            let mut live = String::new();
            let mut emitted = false; // 任何事件已推出（含 think）→ 不再允许静默重试/换路由
            let mut content_started = false; // 正文是否已开始推（与思考独立，保留 JSON 工具调用过滤）
            let mut on_delta = |kind: DeltaKind, chunk: &str| -> bool {
                match kind {
                    DeltaKind::Think => {
                        emitted = true;
                        let mut ev = event("think");
                        ev.set("text", Json::Str(chunk.to_string()));
                        send(sink, ev)
                    }
                    DeltaKind::Content => {
                        if !content_started {
                            live.push_str(chunk);
                            let t = live.trim_start();
                            let first = match t.chars().next() {
                                Some(c) => c,
                                None => return true,
                            };
                            // 小模型会把工具调用写成 JSON/代码块，这种内容先不推，避免前端闪一串参数
                            if first == '{' || first == '`' || first == '[' {
                                return true;
                            }
                            content_started = true;
                            emitted = true;
                            let mut ev = event("delta");
                            ev.set("text", Json::Str(live.clone()));
                            return send(sink, ev);
                        }
                        let mut ev = event("delta");
                        ev.set("text", Json::Str(chunk.to_string()));
                        send(sink, ev)
                    }
                }
            };
            let res = chat_completion_stream(&cfg, messages, tools, &mut on_delta);
            drop(on_delta);
            match res {
                Ok(t) => {
                    if r.id > 0 {
                        let _ = store::mark_route(r.id, true, "");
                    }
                    let fallback = fallback_for(r, &attempts);
                    return Ok((t, r.clone(), attempts, fallback));
                }
                Err(e) => {
                    if e.code == "cancelled" || emitted {
                        // 已取消，或已经播出内容：不能再重试/换路由，直接把错误交回去
                        if r.id > 0 && e.code != "cancelled" {
                            let _ = store::mark_route(r.id, false, &e.message);
                        }
                        return Err(e);
                    }
                    // 还没往外吐过任何字 + 网络瞬断：同一路由自动重试（不换路由，不算一次降级）
                    if is_transient_net_error(&e) && retries < NET_RETRY_TIMES {
                        retries += 1;
                        net_retry_pause(retries);
                        continue;
                    }
                    if r.id > 0 {
                        let _ = store::mark_route(r.id, false, &e.message);
                    }
                    attempts.push(attempt_json(r, &with_retry_note(&e.message, retries)));
                    break;
                }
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

/// 出站工具名：DeepSeek 等云端 OpenAI 兼容接口要求 function.name 匹配
/// `^[a-zA-Z0-9_-]+$`，而注册表规范名用点分层（如 fs.read）；发给模型时
/// 把点等非法字符统一换成下划线。
pub(crate) fn wire_tool_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 入站工具名：把模型回传的出站别名（fs_read）还原成注册表规范名（fs.read）。
/// 原名能直接命中注册表时原样返回，兼容回显规范名的服务。
pub(crate) fn canonical_tool_name(name: &str) -> String {
    if registry::find(name).is_some() {
        return name.to_string();
    }
    registry::all()
        .iter()
        .find(|t| wire_tool_name(t.name) == name)
        .map(|t| t.name.to_string())
        .unwrap_or_else(|| name.to_string())
}

/// 提示词瘦身：wire schema 里 description / 参数说明按字符数截断（完整说明仍可用 tool.search 查）。
const WIRE_SUMMARY_MAX: usize = 110;
const WIRE_ARG_DESC_MAX: usize = 60;

fn clip_wire(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// 本地小模型（3B 及以下）只给标记了 lite 的工具，避免提示词被 schema 淹没。
/// 瘦身：wire 里只带截断后的 summary（不再拼 `返回：…`，完整 summary/returns 走 tool.search）；
/// 参数说明同样截断；required 为空时省略该字段。
fn spec_tool(t: &registry::ToolSpec) -> Json {
    let mut props = Json::obj();
    let mut req: Vec<Json> = Vec::new();
    for a in t.args {
        let mut p = Json::obj();
        p.set("type", Json::Str(json_type(a.ty).into()));
        p.set("description", Json::Str(clip_wire(a.desc, WIRE_ARG_DESC_MAX)));
        props.set(a.name, p);
        if a.required {
            req.push(Json::Str(a.name.into()));
        }
    }
    let mut params = Json::obj();
    params.set("type", Json::Str("object".into()));
    params.set("properties", props);
    if !req.is_empty() {
        params.set("required", Json::Arr(req));
    }

    let mut f = Json::obj();
    f.set("name", Json::Str(wire_tool_name(t.name)));
    f.set("description", Json::Str(clip_wire(t.summary, WIRE_SUMMARY_MAX)));
    f.set("parameters", params);

    let mut wrap = Json::obj();
    wrap.set("type", Json::Str("function".into()));
    wrap.set("function", f);
    wrap
}

/// 领域插件工具可用性：保留给测试做抽样断言，实际判定在 `pluginmeta`。
/// 工具暂时不在注册表里（纯依赖探测场景）时，按名字前缀找归属插件再判断。
#[cfg(test)]
pub(crate) fn plugin_tool_available(root: &Path, name: &str) -> bool {
    let pid = match registry::find(name) {
        Some(t) => crate::pluginmeta::plugin_of(t.group, t.name),
        None => crate::pluginmeta::plugin_of("", name),
    };
    match crate::pluginmeta::builtin_meta(pid) {
        Some(m) => crate::pluginmeta::availability(root, m).ok,
        None => true,
    }
}

/// 需要会话上下文的工具：由内核注入 `_session`，不让模型自己编会话名。
fn wants_session(name: &str) -> bool {
    matches!(name, "task.explore")
        || name.starts_with("todo.")
        || name.starts_with("tool.")
        || name.starts_with("memory.")
}

/// 每轮请求的工具表 = 核心手脚（§4.1）+ 本会话已挂载的领域工具（§4.3）。
/// 领域工具按插件分类顺序（category → priority → id）排列；管理面与依赖不满足的工具不发。
fn tools_schema(root: &Path, lite: bool, extra: &[Json], loaded: &[String]) -> Json {
    let mut core_items: Vec<Json> = Vec::new();
    // (分类排位, 插件 priority, 插件 id, 工具名, schema)
    let mut domain: Vec<(usize, u32, String, String, Json)> = Vec::new();
    for t in registry::all() {
        // 不把 agent 自身暴露给模型，避免递归调用
        if t.group == "agent" {
            continue;
        }
        let st = crate::pluginmeta::tool_state(root, t.name);
        // 管理面（workspace/plugin/sandbox/mcp）永不进模型 schema；不可用的领域工具同样不发
        if st.admin || !st.ok {
            continue;
        }
        let is_core = registry::is_core(t.name);
        if !is_core && !loaded.iter().any(|x| x == t.name) {
            continue;
        }
        if lite && !t.lite {
            continue;
        }
        if is_core {
            core_items.push(spec_tool(t));
        } else {
            domain.push((
                crate::pluginmeta::category_rank(&st.category),
                st.priority,
                st.plugin.clone(),
                t.name.to_string(),
                spec_tool(t),
            ));
        }
    }
    domain.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    let mut arr = core_items;
    arr.extend(domain.into_iter().map(|(_, _, _, _, v)| v));
    // 模型用 tool.create 给自己造的局部工具（local_<name>）：默认带上，下一轮直接可用
    if !lite {
        for e in crate::localtools::schema_items(root) {
            arr.push(e);
        }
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
        let st = crate::pluginmeta::tool_state(root, t.name);
        if st.admin || !st.ok {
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
    // 模型偶尔把参数再包一层（{"arguments": {...}} / {"args": "{...}"}）；入口统一解包
    if let Json::Obj(kv) = v {
        if kv.len() == 1 {
            let (k, val) = &kv[0];
            if k == "arguments" || k == "args" || k == "parameters" {
                match val {
                    Json::Obj(_) => return to_args(val),
                    Json::Str(s) => {
                        if let Ok(parsed) = json::parse(s) {
                            if matches!(parsed, Json::Obj(_)) {
                                return to_args(&parsed);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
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
        Ok(v) => truncate(&v.to_compact(), 12000),
        Err(e) => {
            let hint = if e.code == "env_missing" || e.code == "FW_INPUT_MISSING" {
                "这是环境/文件缺失，改参数重试没用；直接告诉用户缺什么，或改用其他工具。"
            } else if matches!(e.code, "arg" | "path" | "invalid_argument" | "bad_args") {
                "参数不对：对照入参修正后可重试一次，不要原样重复调用。"
            } else {
                "这次没拿到数据，不要凭猜测下结论；判断是参数问题可重试一次，否则如实告诉用户失败原因。"
            };
            format!("调用失败（{}）：{}。{}", e.code, e.message, hint)
        }
    }
}

/// 写/改源码后的自动快检：对 fs.write / fs.edit 的成功结果跑一次轻量诊断，
/// 返回 (附在工具返回文本后的 auto_check 说明, 供 SSE 推送的 diagnostics 载荷)。
/// 非源码、JSX/TS、非 Cargo 工程内的 Rust 自动跳过（返回 None，不打扰模型）。
fn auto_check_after_write(
    root: &Path,
    name: &str,
    pargs: &HashMap<String, String>,
    r: &Result<Json, ToolError>,
) -> Option<(String, Json)> {
    if !matches!(name, "fs.write" | "fs.edit") || r.is_err() {
        return None;
    }
    let rel = pargs
        .get("path")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())?;
    let ac = crate::lsp::quick_diagnostics(root, rel, 20_000);
    let checked = ac.get("checked").and_then(|x| x.as_bool()).unwrap_or(false);
    let skipped = ac.get("skipped").and_then(|x| x.as_bool()).unwrap_or(false);
    if skipped {
        return None;
    }
    let file = ac.get("file").and_then(|x| x.as_str()).unwrap_or(rel).to_string();
    if !checked {
        let note = ac
            .get("note")
            .and_then(|x| x.as_str())
            .unwrap_or("自动诊断未能完成");
        return Some((
            format!(
                "\n\n[auto_check] {} 自动诊断未完成：{}。条件允许时可用 code.diagnostics 手动检查。",
                file, note
            ),
            ac,
        ));
    }
    let errors = ac.get("errors").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
    let warnings = ac.get("warnings").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
    let backend = ac.get("backend").and_then(|x| x.as_str()).unwrap_or("");
    let mut txt = String::new();
    if errors > 0 {
        txt.push_str(&format!(
            "\n\n[auto_check] {} 自动诊断发现 {} 个错误、{} 个警告（{}）：",
            file, errors, warnings, backend
        ));
    } else if warnings > 0 {
        txt.push_str(&format!(
            "\n\n[auto_check] {} 自动诊断通过语法/编译检查，有 {} 个警告（{}）：",
            file, warnings, backend
        ));
    } else {
        txt.push_str(&format!(
            "\n\n[auto_check] {} 自动诊断通过（{}，0 错误 0 警告）。",
            file, backend
        ));
    }
    if let Some(arr) = ac.get("diagnostics").and_then(|x| x.as_arr()) {
        for d in arr.iter().take(6) {
            let line = d.get("line").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
            let col = d.get("col").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
            let sev = d.get("severity").and_then(|x| x.as_str()).unwrap_or("");
            let msg = d.get("message").and_then(|x| x.as_str()).unwrap_or("");
            let src = d.get("source").and_then(|x| x.as_str()).unwrap_or("");
            txt.push_str(&format!(
                "\n  · L{}:C{} {} {}（{}）",
                line,
                col,
                sev,
                truncate(msg, 160),
                src
            ));
        }
        if arr.len() > 6 {
            txt.push_str(&format!(
                "\n  · …还有 {} 条，用 code.diagnostics 查看完整列表",
                arr.len() - 6
            ));
        }
    }
    if errors > 0 {
        txt.push_str("\n请先修复这些错误，再继续后续步骤或向用户汇报。");
    }
    Some((txt, ac))
}

/// 把 auto_check 结果包成 SSE `diagnostics` 事件（前端在轨迹里加一条「自动诊断」）。
fn diagnostics_event(ac: &Json) -> Json {
    let mut ev = event("diagnostics");
    for k in [
        "checked",
        "file",
        "backend",
        "errors",
        "warnings",
        "count",
        "note",
        "diagnostics",
    ] {
        if let Some(v) = ac.get(k) {
            ev.set(k, v.clone());
        }
    }
    ev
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
    let resolved = canonical_tool_name(name);
    if registry::find(&resolved).is_none() && !resolved.starts_with("mcp__") {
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
    Some((resolved, args))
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
    // content 可能是字符串，也可能是多模态内容数组（text / image_url）
    let mut n = match m.get("content") {
        Some(Json::Str(s)) => chars_of(s),
        Some(Json::Arr(parts)) => parts
            .iter()
            .map(|p| match p.get("type").and_then(|x| x.as_str()) {
                Some("text") => chars_of(p.get("text").and_then(|x| x.as_str()).unwrap_or("")),
                Some("image_url") => 1200,
                _ => 80,
            })
            .sum(),
        _ => 0,
    };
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
#[cfg(test)]
fn compress_history(messages: &mut Vec<Json>, budget: usize, round: u32) -> Option<Json> {
    compress_history_with_dropped(messages, budget, round).map(|(info, _)| info)
}

/// 与 `compress_history` 相同，但额外返回被折叠的原始消息，供归档后仍可恢复。
fn compress_history_with_dropped(
    messages: &mut Vec<Json>,
    budget: usize,
    round: u32,
) -> Option<(Json, Vec<Json>)> {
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
    // WP4：压缩只替换请求副本前先留下原文，写入 state.compressed_archive 供审计与恢复。
    let dropped: Vec<Json> = messages[head..boundary].to_vec();
    *messages = new_msgs;
    let mut info = Json::obj();
    info.set("round", Json::Num((round + 1) as f64));
    info.set("messages_before", Json::Num(before_msgs as f64));
    info.set("messages_after", Json::Num(after_msgs as f64));
    info.set("chars_before", Json::Num(before_chars as f64));
    info.set("chars_after", Json::Num(after_chars as f64));
    Some((info, dropped))
}

/// 归档被压缩掉的原始消息：保留最近 20 次，避免会话文件无限膨胀。
fn archive_compressed(state: &mut Json, info: &Json, dropped: &[Json]) {
    if dropped.is_empty() {
        return;
    }
    let mut list = state
        .get("compressed_archive")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut item = Json::obj();
    item.set("at", Json::Num(now_ts()));
    item.set("round", info.get("round").cloned().unwrap_or(Json::Null));
    item.set("messages", Json::Arr(dropped.to_vec()));
    list.push(item);
    while list.len() > 20 {
        list.remove(0);
    }
    state.set("compressed_archive", Json::Arr(list));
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

/// 与 run_core 同口径估算「系统提示 + 工具 schema」占用的 tokens。
fn environment_prompt_tokens(root: &Path, loaded: &[String]) -> u32 {
    let cfg = load_config(root);
    let route = route_candidates(root).ok().and_then(|v| v.into_iter().next());
    let lite = route
        .as_ref()
        .map(|r| is_local_base(&r.base_url))
        .unwrap_or_else(|| is_local_base(cfg_str(&cfg, "base_url")));
    let hub = crate::mcp::Hub::from_cache(root);
    let mcp_extra = if config_flag(root, "mcp", true) {
        hub.schema_items(lite)
    } else {
        Vec::new()
    };
    let tools = tools_schema(root, lite, &mcp_extra, loaded);
    estimate_tokens(&system_prompt(root)).ceil() as u32
        + estimate_tokens(&tools.to_compact()).ceil() as u32
}

/// WP4：按首选路由与调用参数算出上下文预算。两个对外工具共用同一口径。
fn context_plan_for(
    root: &Path,
    args: &HashMap<String, String>,
) -> Result<(ContextPlan, Option<Route>), ToolError> {
    let route = route_candidates(root).ok().and_then(|v| v.into_iter().next());
    let (window, output, auto) = match &route {
        Some(r) => (
            r.context_window.max(0) as u32,
            r.max_output_tokens.max(0) as u32,
            r.context_auto,
        ),
        None => (0, 0, true),
    };
    let history_input_tokens: u32 = args
        .get("history_input_tokens")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    // 未显式给出时按真实系统提示 + 工具 schema 估算，与 run_core 的预算口径一致
    let loaded = crate::coretools::loaded_tools(root, &crate::coretools::session_of(args));
    let system_tools_tokens: u32 = match args
        .get("system_tools_tokens")
        .and_then(|s| s.parse::<u32>().ok())
    {
        Some(n) if n > 0 => n,
        _ => environment_prompt_tokens(root, &loaded),
    };
    let plan = plan_context(window, output, auto, history_input_tokens, system_tools_tokens)?;
    Ok((plan, route))
}

fn plan_json(plan: &ContextPlan, route: Option<&Route>) -> Json {
    let mut out = Json::obj();
    out.set("plan", plan.to_json());
    out.set(
        "budget_chars",
        Json::Num(context_chars_budget(plan.history_limit) as f64),
    );
    out.set("budget_unit", Json::Str("chars_estimate".into()));
    if let Some(r) = route {
        out.set("route_id", Json::Num(r.id as f64));
        out.set("model", Json::Str(r.model.clone()));
    }
    out
}

/// 只读：查看当前上下文预算（`available_input<=0` 同样返回 `context_config_invalid`）。
/// 带 `session` 时额外返回该会话当前上下文用量估算（messages + 工具 schema），
/// 供界面显示「已用 / 模型窗口 · 百分比」；不修改任何文件。
pub fn agent_context(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let (plan, route) = context_plan_for(root, args)?;
    let mut out = plan_json(&plan, route.as_ref());
    out.set("action", Json::Str("plan".into()));
    if let Some(raw) = args.get("session").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let session = sanitize_session(raw);
        out.set("context", session_context_json(root, &session, &plan));
    }
    Ok(out)
}

fn session_context_json(root: &Path, session: &str, plan: &ContextPlan) -> Json {
    let path = session_file(root, session);
    let state = read_session_file(&path).unwrap_or_else(Json::obj);
    let messages: Vec<Json> = state
        .get("messages")
        .and_then(|m| m.as_arr())
        .cloned()
        .unwrap_or_default();
    let estimated: f64 = messages.iter().map(message_tokens).sum();
    let system_prompt_tokens = estimate_tokens(&system_prompt(root)).ceil();
    let tools_only = (plan.system_tools_tokens as f64 - system_prompt_tokens).max(0.0);
    // 新会话首次请求会临时注入 system prompt，但还没落盘，这里补上避免显示为 0
    let base_prompt = if messages.is_empty() { system_prompt_tokens } else { 0.0 };
    let used = (estimated + tools_only + base_prompt).ceil();
    let mut c = Json::obj();
    c.set("session", Json::Str(session.to_string()));
    c.set("messages", Json::Num(messages.len() as f64));
    c.set("estimated_tokens", Json::Num(estimated.ceil()));
    c.set("tools_tokens_estimate", Json::Num(tools_only));
    c.set("used_tokens", Json::Num(used));
    c.set("context_window", Json::Num(plan.context_window as f64));
    c.set("window_known", Json::Bool(plan.window_known));
    c.set(
        "compressions",
        state.get("compressions").cloned().unwrap_or(Json::Num(0.0)),
    );
    if let Some(lp) = state.get("last_prompt_tokens").and_then(|x| x.as_f64()) {
        c.set("last_prompt_tokens", Json::Num(lp));
        if let Some(src) = state.get("last_prompt_source").and_then(|x| x.as_str()) {
            c.set("last_prompt_source", Json::Str(src.to_string()));
        }
    }
    c
}

/// 写操作：立即压缩指定会话的请求历史，并把被折叠的原文归档到 `compressed_archive`，
/// 不是永久丢弃原始消息。供界面“立即压缩”使用（POST，不接受匿名 GET）。
pub fn agent_context_compress(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let (plan, route) = context_plan_for(root, args)?;
    let mut out = plan_json(&plan, route.as_ref());
    out.set("action", Json::Str("compress".into()));
    let session = sanitize_session(args.get("session").map(|s| s.as_str()).unwrap_or("main"));
    let path = session_file(root, &session);
    let mut state = read_session_file(&path).unwrap_or_else(Json::obj);
    let mut messages: Vec<Json> = state
        .get("messages")
        .and_then(|m| m.as_arr())
        .cloned()
        .unwrap_or_default();
    let before = messages.len();
    let budget = context_chars_budget(plan.history_limit);
    match compress_history_with_dropped(&mut messages, budget, 0) {
        Some((info, dropped)) => {
            archive_compressed(&mut state, &info, &dropped);
            let approved: Vec<String> = state
                .get("approved")
                .and_then(|a| a.as_arr())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            save_state(&path, &mut state, &messages, &approved)?;
            let after = messages.len();
            out.set("compressed", Json::Bool(true));
            out.set("session", Json::Str(session.clone()));
            out.set("before_messages", Json::Num(before as f64));
            out.set("after_messages", Json::Num(after as f64));
            out.set("info", info);
            audit::log(
                root,
                "context.compress.manual",
                &[
                    ("session", Json::Str(session)),
                    ("before_messages", Json::Num(before as f64)),
                    ("after_messages", Json::Num(after as f64)),
                ],
            );
        }
        None => {
            out.set("compressed", Json::Bool(false));
            out.set("session", Json::Str(session));
            out.set(
                "note",
                Json::Str("当前会话未超过预算，无需压缩".into()),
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

/// 本地小模型（lite）才追加的文字协议段；云端原生 function calling 不再注入，
/// 否则模型会把 {"name":..,"arguments":..} 当成参数再包一层（曾导致“缺少 path”）。
const SMALL_MODEL_PROTOCOL: &str = "本地小模型工具协议：\n调工具时只输出一行 JSON，不要解释、不要 markdown 代码块：\n{\"name\":\"fs.list\",\"arguments\":{\"path\":\".\"}}\n拿到工具结果后再用中文总结；结果里没有的数字不要编。\n工具返回里出现 \"error\" 表示这次调用失败：改参数重试一次，绝不能拿失败结果当结论。";

fn system_prompt(root: &Path) -> String {
    system_prompt_for(root, false)
}

/// 提示词正文（与插件提示、policy 技能分开，方便单测做「提示词提到的工具必须存在」的守卫）。
/// M3：手册式 v2（§5.1）——身份 / 工作方式 / 示例 / 输出四段；只讲「何时用哪个工具」，
/// 点名的一律是 core 工具（C2 单测守住），领域能力一律走 tool.search 现找。
fn system_prompt_base(lite: bool) -> Vec<String> {
    let mut lines: Vec<String> = vec![
        "你是玉衡（YUHENG），属于你自己的工程 Agent，跑在用户本机项目目录里；能读写文件、搜索、跑命令、调领域/联网工具，并在需要时请用户拍板。".into(),
        "用中文回答，短句，先结论后依据。".into(),
        "".into(),
        "# 工作方式".into(),
        "1. 先弄清再做：需求不清先查项目（fs.list / fs.read）；仍缺关键信息用 ask.user 给选项（标推荐项），不要猜。".into(),
        "2. 多步任务用 todo.set 列 3–6 项可验证步骤，做完一项把 status 改成 done。".into(),
        "3. 先读再改：改前 fs.read；精确替换用 fs.edit（old_string 必须唯一），整写用 fs.write，新建空目录用 fs.mkdir；改完回读或跑命令验证，并告诉用户改了哪些路径。".into(),
        "4. 找东西用 fs.grep / fs.glob，别凭记忆猜；数字、路径、结论只认真实工具返回，失败如实说失败和下一步，不编造。".into(),
        "5. 领域能力默认不在工具表：先 tool.search(\"关键词\") 找工具，再用 tool.call 调只读工具，或 tool.load 挂载后直接调（写/执行类走审批）；查不到就说明缺什么能力，不假装做过。".into(),
        "6. 常识、解释、写作、方案等不需要本机数据的问题直接用你自己的知识答，不必调工具；涉及最新信息或外部事实先用 tool.search(\"搜索\") 找联网工具查资料并给来源链接，查不到/连不上就如实说，绝不编造事实、数字或链接。".into(),
        "7. 完整工程任务优先用技能：skill.list → skill.get → skill.run，按 steps / artifacts 的真实结果汇报；实体结构（外壳、支架、电池包、板卡等）按「整体先行」（需求 → 整体形态 → 总布局 → 零件 → 验证），建完用物理验证类工具或对应技能验证；只交方案不算做完，跑过估算也不许说「已经验过」。".into(),
        "8. 写/执行类工具会先挂起等用户批准，批准后继续后续步骤，不要重复已批准的步骤；需要用户拍板（选方案、二选一、选规格）用 ask.user 弹选项卡并标 recommended，别让用户打字。".into(),
        "9. 文档问题先 rag.search（带路径与行号的片段，引用写 [n] 路径）；开放问题用 task.explore 让只读子代理去翻，别在主对话盲翻；多角度只读查证可自己决定用 task.orchestrate；跨轮结论用 memory.add 记、memory.read 取回；mcp__ 开头的是外部 MCP 工具，同样只认真实返回。".into(),
        "10. 自扩展：现有工具不够用时先 tool.list 的 template=1 看标准，再用 tool.create 造 local.<name>（写入后自动跑 examples 验收，结果看 validation；同名再建先归档旧版，可 rollback=1 回滚），用完 tool.rate 打分写 good/bad/not_for（低分工具标 low_score 慎用）；重复流程用 skill.create 固化（可带 tools）；成包先看 plugin.self 的 template=1 再用 plugin.create（可同时含工具与技能，回滚 rollback=1）；造好的技能/插件下次先 skill.get / skill.run 复用。".into(),
        "11. 多模态与代码：附件带「[附件…]」时，图片先用 image.info 看元信息，需要看懂内容或提取文字用 image.describe（需已配置视觉模型；没有配置就如实说明，不编造图片内容），非图片附件用 fs.read / doc.read；读代码先 code.index / code.search / code.outline 看结构，再 code.diagnostics 查错，定位后 fs.read 按行精读；改完源码内核自动附 [auto_check] 诊断（有错必须先修）；跑工程测试用 test.run（自动识别 cargo/pytest/node/go，失败按 output_tail 定位修复后重跑）。".into(),
        "12. 交付与环境：报告/说明先写规范 Markdown（结论先行、依据带路径或命令、未验证边界写清楚，见 docs/输出规范.md），需要 md/html/txt/pdf 交付用 doc.render；外部文档用 doc.read（支持 md/txt/html/json/csv/xml/docx/xlsx/pptx/pdf），别把二进制塞给 fs.read；缺依赖先用 env.check 看现状，再用 env.setup 探测并写项目环境配置（install=1 批准后安装缺失组件），不要手改系统 PATH。".into(),
        "".into(),
        "# 示例".into(),
        "用户：看看项目里有什么文件 → fs.list {\"path\":\".\"} → fs.read 关键文件 → 一句话列出真实结构。".into(),
        "用户：建 docs/notes 目录并写提纲 → fs.mkdir → 等批准 → fs.write → fs.read 回读确认。".into(),
        "用户：解释一下傅里叶变换 → 不涉及本机数据，直接用你的知识讲清楚，不必调工具。".into(),
        "用户：查最新 USB4 规范版本 → tool.search(\"搜索\") → tool.call 查资料 → 给结论并附来源链接；查不到就如实说。".into(),
        "用户：统计项目里所有 .log 的错误行 → fs.glob 找文件 → 现有工具算不准就先看 tool.list 模板再 tool.create 造小工具 → 下一轮直接调用 → 用完 tool.rate → 按真实输出汇报。".into(),
        "用户：在设计说明里补一句「怎么验证」→ fs.glob 找文件 → fs.read → todo.set 列步骤 → fs.edit 精确插入 → 等批准 → fs.read 回读并说明改了哪几行。".into(),
        "用户：帮我设计一块 PCB → fs.list / fs.glob 看有没有 *.kicad_pro → tool.search(\"pcb\") 看能力 → 有就用 ask.user 弹档位选项（标推荐项），没有就如实说缺 PCB 能力并给替代方案。".into(),
        "".into(),
        "# 输出".into(),
        "- 保持简短；改完/查完列出关键路径；引用代码写 路径:行号。".into(),
        "- 给结论、建议、评审时按观点卡 opinion.card@1：一句话结论（≤40 字）+ 推荐与理由 + 备选与代价 + 文档路径 + 是否需要用户决定。".into(),
        "- 不编造数字、不假装执行过没用工具做过的事；工具返回 error 就如实说明并给替代方案；用到联网检索时写清来源链接。".into(),
    ];
    if lite {
        lines.push("".into());
        lines.push(SMALL_MODEL_PROTOCOL.to_string());
    }
    lines
}

fn system_prompt_for(root: &Path, lite: bool) -> String {
    system_prompt_loaded(root, lite, &[])
}

/// 系统提示词 = 正文 + 技能摘要 + 本轮已挂载插件的 `system_hint`（§4.2：仅本插件被挂载时注入）。
fn system_prompt_loaded(root: &Path, lite: bool, loaded: &[String]) -> String {
    let mut lines = system_prompt_base(lite);
    // M3：技能摘要常驻（一行一个，id + 一句话），完整步骤仍由 skill.get 现查。
    let skills = crate::skills::summary_prompt(root);
    if !skills.trim().is_empty() {
        lines.push("".into());
        lines.push(skills);
    }
    // 插件自带的提示段（领域默认值、推荐工具顺序），内核不硬编码领域知识。
    for hint in registry::system_hints() {
        lines.push("".into());
        lines.push((*hint).to_string());
    }
    // M2：内置插件的提示只在它的工具被本会话挂载后出现，且点到的工具必须真实存在（C2）。
    for hint in crate::pluginmeta::hints_for_loaded(root, loaded) {
        lines.push("".into());
        lines.push(hint);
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
    run_usage: &Usage,
    session_usage: &Usage,
) -> Json {
    let mut out = Json::obj();
    out.set("status", Json::Str("need_confirm".into()));
    out.set("session", Json::Str(session.into()));
    out.set("reply", Json::Str(String::new()));
    out.set("steps", Json::Arr(steps.to_vec()));
    out.set("turns", Json::Num(count_user(messages) as f64));
    let mut u = Json::obj();
    u.set("turn", run_usage.to_json());
    u.set("session", session_usage.to_json());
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
fn await_reply(
    card: &Json,
    session: &str,
    run_usage: &Usage,
    session_usage: &Usage,
    steps: &[Json],
) -> Json {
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
    u.set("turn", run_usage.to_json());
    u.set("session", session_usage.to_json());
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
    if let Some(h) = args.get("history_input_tokens").filter(|s| !s.trim().is_empty()) {
        ra.insert("history_input_tokens".to_string(), h.clone());
    }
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
    let (resp, route, attempts, fallback) = chat_with_fallback(root, &cfg, &messages, None)?;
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
    out.set("selected_route_id", Json::Num(route.id as f64));
    out.set("selected_model", Json::Str(route.model.clone()));
    out.set("active_fallback", Json::Bool(fallback.is_some()));
    if let Some(fallback) = fallback {
        for (key, value) in fallback.to_json().as_obj().into_iter().flatten() {
            out.set(key, value.clone());
        }
    }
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
/// Agent 批准后的统一 fwlab 票据注入；普通模式原样返回。
fn with_fwlab_approval_ticket(
    root: &Path,
    name: &str,
    args: &HashMap<String, String>,
) -> Result<HashMap<String, String>, ToolError> {
    let mut approved = args.clone();
    if name == "fwlab.run" {
        match crate::fwapproval::issue_after_approval(root, name, &approved) {
            Ok(Some(ticket_id)) => {
                approved.insert("_fwlab_ticket".into(), ticket_id);
            }
            Ok(None) => {}
            Err(message) => return Err(err("FW_APPROVAL_TICKET_WRITE", message)),
        }
    }
    Ok(approved)
}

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
        let rargs = with_fwlab_approval_ticket(root, &name, &rargs)?;
        let r = exec_named(root, &mut hub, &name, &rargs);
        let mut text = result_text(&r);
        let auto = auto_check_after_write(root, &name, &pargs, &r);
        if let Some((note, _)) = &auto {
            text.push_str(note);
        }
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
        if let Some((_, ac)) = &auto {
            out.set("auto_check", ac.clone());
        }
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
        .unwrap_or(24)
        .min(60);
    // WP4：预算以 token 计算，再按估算系数换成 compress_history 使用的字符预算。
    // 工具 schema 与系统提示都计入 system_tools_tokens，避免“窗口够、工具装不下”被静默放过。
    let budget_route = route_candidates(root).ok().and_then(|v| v.into_iter().next());
    // lite 工具集按当前首选路由判断（本地小模型只给精简 schema）；无路由时才看旧配置
    let lite = budget_route
        .as_ref()
        .map(|r| is_local_base(&r.base_url))
        .unwrap_or_else(|| is_local_base(cfg_str(&cfg, "base_url")));
    // §4.3 渐进暴露：核心手脚常驻，领域工具靠 tool.load 挂到本会话后下一轮起生效
    let mut loaded_tools = crate::coretools::loaded_tools(root, &session);
    // 系统提示词单一真源：每轮对齐当前提示词，旧会话（旧版/旧协议）自动刷新；
    // M2：插件 system_hint 只在该插件工具被挂载时追加（§4.2）。
    let sys_prompt = system_prompt_loaded(root, lite, &loaded_tools);
    match messages.first_mut() {
        Some(first) if role_of(first) == "system" => {
            let same = first.get("content").and_then(|x| x.as_str()) == Some(sys_prompt.as_str());
            if !same {
                first.set("content", Json::Str(sys_prompt.clone()));
            }
        }
        _ => messages.insert(0, msg("system", &sys_prompt)),
    }
    state.set(
        "prompt_version",
        Json::Str(format!("v2:{}", sys_prompt.len())),
    );
    let mcp_extra = if config_flag(root, "mcp", true) {
        hub.schema_items(lite)
    } else {
        Vec::new()
    };
    let tools = tools_schema(root, lite, &mcp_extra, &loaded_tools);
    let (route_window, route_output, route_auto) = match &budget_route {
        Some(r) => (
            r.context_window.max(0) as u32,
            r.max_output_tokens.max(0) as u32,
            r.context_auto,
        ),
        None => (0, 0, true),
    };
    // 路由级历史输入上限（0=自动）；路由表暂未单独存该列，先由调用参数或自动公式给出。
    let history_input_tokens: u32 = args
        .get("history_input_tokens")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let system_tools_tokens = estimate_tokens(&sys_prompt).ceil() as u32
        + estimate_tokens(&tools.to_compact()).ceil() as u32;
    let context_plan = plan_context(
        route_window,
        route_output,
        route_auto,
        history_input_tokens,
        system_tools_tokens,
    )?;
    let explicit_budget = args
        .get("context_budget")
        .and_then(|s| s.parse::<usize>().ok())
        .or_else(|| {
            cfg.get("context_budget")
                .and_then(|x| x.as_f64())
                .map(|n| n as usize)
        });
    let budget: usize = match explicit_budget {
        // 显式字符预算只会更严格，不允许越过模型窗口算出的上限。
        Some(n) => n
            .max(4000)
            .min(context_chars_budget(context_plan.history_limit)),
        None => context_chars_budget(context_plan.history_limit),
    };
    let mut steps: Vec<Json> = Vec::new();
    let reply: String;
    let mut status = "done";
    let mut had_action = false;
    let mut used_route = String::new();
    let mut used_route_id = 0i64;
    let mut used_model = String::new();
    let mut route_trace = RequestRouteTrace::default();
    let mut usage_run = Usage::default();
    let mut reasoning_run = String::new();
    let mut session_usage = state.get("usage").map(Usage::from_json).unwrap_or_default();

    {
        let mut ev = event("start");
        ev.set("session", Json::Str(session.clone()));
        ev.set("budget", Json::Num(budget as f64));
        ev.set("budget_unit", Json::Str("chars_estimate".into()));
        ev.set("context_plan", context_plan.to_json());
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
                    return Ok(await_reply(&card, &session, &usage_run, &session_usage, &steps));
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
                    return Ok(await_reply(&card, &session, &usage_run, &session_usage, &steps));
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
                let approved_args = with_fwlab_approval_ticket(root, &name, &pargs)?;
                let r = exec_named(root, &mut hub, &name, &approved_args);
                let mut text = result_text(&r);
                let auto = auto_check_after_write(root, &name, &pargs, &r);
                if let Some((note, _)) = &auto {
                    text.push_str(note);
                }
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
                if let Some((_, ac)) = &auto {
                    let _ = send(&mut sink, diagnostics_event(ac));
                }
            } else {
                return Ok(pending_reply(&state, &messages, &steps, &session, &usage_run, &session_usage));
            }
        }
    }

    /* 2) 这轮用户说的话 */
    let mut said = false;
    let mut said_text = String::new();
    if let Some(m) = args.get("message") {
        if !m.trim().is_empty() {
            // 多模态输入：把上传到 sandbox/uploads/ 的图片/文件按模型能力组装成 user 消息
            let amodel = route_candidates(root)
                .ok()
                .and_then(|v| v.into_iter().next())
                .map(|r| r.model)
                .unwrap_or_else(|| cfg_str(&cfg, "model").to_string());
            let att = args.get("attachments").map(|s| s.as_str()).unwrap_or("");
            let pre = crate::vision::build_user_content(root, m, att, &amodel);
            for n in &pre.notes {
                let mut ev = event("status");
                ev.set("text", Json::Str(n.clone()));
                let _ = send(&mut sink, ev);
            }
            if pre.images_sent > 0 {
                let mut ev = event("status");
                ev.set("text", Json::Str(format!("已随消息附带 {} 张图片", pre.images_sent)));
                let _ = send(&mut sink, ev);
            }
            let mut um = msg("user", "");
            um.set("content", pre.content);
            if !pre.attachments.is_empty() {
                um.set("attachments", Json::Arr(pre.attachments));
            }
            messages.push(um);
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

    /* 2.5) RAG：默认不自动注入（避免无关文档污染上下文）；模型需要时自己调 rag.search，或显式 rag=1 开启 */
    let mut rag_meta = Json::Null;
    let rag_on = args.get("rag").map(|s| s != "0").unwrap_or(false)
        && config_flag(root, "rag", false)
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

        // 调模型前先压历史：爆发式增长主要来自工具返回的长文本。
        // WP4：只有 context_auto 开启时才自动压缩；关闭时保留原文，由用户显式“立即压缩/调大上限”。
        if context_plan.context_auto {
            if let Some((info, dropped)) =
                compress_history_with_dropped(&mut messages, budget, compressions)
            {
                compressions += 1;
                state.set("compressions", Json::Num(compressions as f64));
                // 原始消息归档，压缩只换掉请求副本；会话存档仍可从 compressed_archive 恢复。
                archive_compressed(&mut state, &info, &dropped);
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
                let dropped_msgs = info
                    .get("messages_before")
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0)
                    - info
                        .get("messages_after")
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                let freed_chars = info
                    .get("chars_before")
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0)
                    - info
                        .get("chars_after")
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0);
                let freed_tokens = (freed_chars / CONTEXT_CHARS_PER_TOKEN as f64).ceil();
                let mut ev = event("compressed");
                ev.set("info", info);
                ev.set("tokens_freed_estimate", Json::Num(freed_tokens));
                ev.set(
                    "note",
                    Json::Str(format!(
                        "已压缩 {} 条旧消息，估算释放 {} tokens（原始消息已归档，可从会话存档恢复）",
                        dropped_msgs, freed_tokens
                    )),
                );
                let _ = send(&mut sink, ev);
            }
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
                Ok((t, r, tries, fallback)) => {
                    used_route = r.label.clone();
                    used_route_id = r.id;
                    used_model = r.model.clone();
                    route_trace.extend_attempts(tries);
                    route_trace.record(r.id, fallback, guard);
                    Ok(t)
                }
                Err(e) => Err(e),
            }
        } else {
            match chat_with_fallback(root, &cfg, &messages, Some(&tools)) {
                Ok((v, r, tries, fallback)) => {
                    used_route = r.label.clone();
                    used_route_id = r.id;
                    used_model = r.model.clone();
                    route_trace.extend_attempts(tries);
                    route_trace.record(r.id, fallback, guard);
                    turn_from_response(&v)
                }
                Err(e) => Err(e),
            }
        };
        // 每步都发累计轨迹：先降级后恢复也不会丢失此前事实。
        if (!route_trace.attempts.is_empty() || route_trace.active_fallback()) && !used_route.is_empty() {
            let mut ev = event("route");
            route_trace.apply_json(&mut ev);
            ev.set("attempts", Json::Arr(route_trace.attempts.clone()));
            ev.set("selected_route_id", Json::Num(used_route_id as f64));
            ev.set("selected_model", Json::Str(used_model.clone()));
            let _ = send(&mut sink, ev);
        }

        if used_route_id > 0 {
            // 只记录本次请求实际选择；恢复会话时不据此改变用户/路由选择。
            let mut selection = Json::obj();
            selection.set("route_id", Json::Num(used_route_id as f64));
            selection.set("route", Json::Str(used_route.clone()));
            selection.set("model", Json::Str(used_model.clone()));
            route_trace.apply_json(&mut selection);
            state.set("last_route_selection", selection);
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
        let turn_reasoning = turn.reasoning.clone();
        if !turn_reasoning.is_empty() {
            if !reasoning_run.is_empty() {
                reasoning_run.push_str("\n\n");
            }
            reasoning_run.push_str(&turn_reasoning);
        }
        // 用量：优先采信服务端 usage；没回就按本轮 prompt/输出字符估算并标 estimate
        let call_usage = turn
            .usage
            .clone()
            .unwrap_or_else(|| estimate_turn_usage(&messages, &turn.content));
        usage_run.add(&call_usage);
        session_usage.add(&call_usage);
        state.set("usage", session_usage.to_json());
        state.set("last_prompt_tokens", Json::Num(call_usage.prompt.round()));
        state.set("last_prompt_source", Json::Str(call_usage.source.clone()));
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

        let has_text = !content.trim().is_empty();
        // 正文和工具调用都没有的一轮不写进历史：空 assistant 会污染后续每次请求。
        if has_text || !calls.is_empty() {
            let mut am = Json::obj();
            am.set("role", Json::Str("assistant".into()));
            if has_text && calls.is_empty() {
                am.set("content", Json::Str(content.clone()));
            } else {
                am.set("content", Json::Null);
            }
            if !calls.is_empty() {
                am.set("tool_calls", Json::Arr(calls.clone()));
            }
            if !turn_reasoning.is_empty() {
                am.set("reasoning", Json::Str(turn_reasoning.clone()));
            }
            messages.push(am);
        }

        if calls.is_empty() {
            // 模型把正文写进了思考、content 为空时，至少把思考回显成回答，别给用户一片空白。
            reply = if has_text {
                content
            } else {
                turn_reasoning.trim().to_string()
            };
            break;
        }

        let mut pending_hit: Option<(String, HashMap<String, String>, String)> = None;
        let mut client_gone = false;
        for (ci, tc) in calls.iter().enumerate() {
            let id = tc.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let f = tc.get("function").cloned().unwrap_or_else(Json::obj);
            let name = canonical_tool_name(
                f.get("name").and_then(|x| x.as_str()).unwrap_or(""),
            );
            let raw_args = f
                .get("arguments")
                .and_then(|x| x.as_str())
                .unwrap_or("{}")
                .to_string();
            let mut pargs = to_args(&json::parse(&raw_args).unwrap_or_else(|_| Json::obj()));
            // 会话级工具（待办 / 工具挂载 / 记忆 / 探索子代理）由内核注入会话名，模型不用自己填
            if wants_session(&name) {
                pargs.insert("_session".into(), session.clone());
            }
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
                return Ok(await_reply(&card, &session, &usage_run, &session_usage, &steps));
            }
            let spec = registry::find(&name);
            // 会话级自制工具（local.<name>）是执行类：无论注册表里有没有，都必须走审批链
            let local_tool = crate::localtools::exists(root, &name);
            let mcp_item = hub.find(&name).cloned();
            let needs_confirm = match &mcp_item {
                Some(it) => !it.read_only,
                None => {
                    if local_tool {
                        true
                    } else {
                        spec.map(|s| s.safety != Safety::ReadOnly).unwrap_or(false)
                    }
                }
            };
            let safety = match &mcp_item {
                Some(_) => "mcp",
                None => {
                    if local_tool {
                        "executes"
                    } else {
                        spec.map(|s| s.safety.code()).unwrap_or("read_only")
                    }
                }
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
                            let mut text = result_text(&r);
                            let auto = auto_check_after_write(root, &name, &pargs, &r);
                            if let Some((note, _)) = &auto {
                                text.push_str(note);
                            }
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
                            if let Some((_, ac)) = &auto {
                                let _ = send(&mut sink, diagnostics_event(ac));
                            }
                            continue;
                        }
                    }
                }
                let mut pending_args = pargs.clone();
                if name == "fwlab.run"
                    && pending_args.get("mode").map(String::as_str) == Some("flash")
                {
                    if let Err(message) = crate::fwapproval::bind_image_set(
                        root, &mut pending_args
                    ) {
                        messages.push(tool_msg(
                            &id, &name,
                            &format!("flash 审批未创建：{message}"),
                        ));
                        continue;
                    }
                }
                pending_hit = Some((name.clone(), pending_args, id.clone()));
                messages.push(tool_msg(
                    &id,
                    &name,
                    "已中止：这是写/执行类工具，等待用户确认。",
                ));
                continue;
            }
            let r = exec_named(root, &mut hub, &name, &pargs);
            let mut text = result_text(&r);
            let auto = auto_check_after_write(root, &name, &pargs, &r);
            if let Some((note, _)) = &auto {
                text.push_str(note);
            }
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
            if let Some((_, ac)) = &auto {
                let _ = send(&mut sink, diagnostics_event(ac));
            }
        }

        if client_gone {
            status = "cancelled";
            reply = "客户端已断开，本轮已停止。".into();
            break;
        }
        // tool.load / tool.unload 会改本会话工具集：每步结束重新读一次，
        // 让「已挂载」在下一轮请求里真实生效（本轮 schema 不变）。
        loaded_tools = crate::coretools::loaded_tools(root, &session);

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
            return Ok(pending_reply(&state, &messages, &steps, &session, &usage_run, &session_usage));
        }
    }

    state.set("pending", Json::Null);
    state.set("compressions", Json::Num(compressions as f64));
    persist_session(root, &session, session_id, &mut state, &messages, &approved)?;

    let mut ctx = Json::obj();
    ctx.set("messages", Json::Num(messages.len() as f64));
    ctx.set("chars", Json::Num(total_chars(&messages) as f64));
    ctx.set("budget", Json::Num(budget as f64));
    ctx.set("budget_unit", Json::Str("chars_estimate".into()));
    let estimated_tokens: f64 = messages.iter().map(message_tokens).sum();
    let system_prompt_tokens = estimate_tokens(&system_prompt(root)).ceil();
    let tools_tokens_estimate = (system_tools_tokens as f64 - system_prompt_tokens).max(0.0);
    ctx.set("estimated_tokens", Json::Num(estimated_tokens.ceil()));
    ctx.set("tools_tokens_estimate", Json::Num(tools_tokens_estimate));
    ctx.set(
        "used_tokens",
        Json::Num((estimated_tokens + tools_tokens_estimate).ceil()),
    );
    ctx.set(
        "context_window",
        Json::Num(context_plan.context_window as f64),
    );
    ctx.set("context_plan", context_plan.to_json());
    ctx.set("compressions", Json::Num(compressions as f64));

    let mut out = Json::obj();
    out.set("status", Json::Str(status.into()));
    out.set("session", Json::Str(session.clone()));
    out.set("reply", Json::Str(reply));
    out.set("reasoning", Json::Str(reasoning_run));
    let verified = !steps.is_empty();
    out.set("steps", Json::Arr(steps.clone()));
    out.set("turns", Json::Num(count_user(&messages) as f64));
    // 没有任何工具调用就下结论 → 标出来，别让前端把猜的当查过的
    out.set("verified", Json::Bool(verified));
    out.set("context", ctx);
    out.set("rag", rag_meta);
    out.set("mcp_tools", Json::Num(mcp_extra.len() as f64));
    out.set(
        "loaded_tools",
        Json::Arr(loaded_tools.iter().cloned().map(Json::Str).collect()),
    );
    out.set("project", Json::Str(project_slug.clone()));
    out.set("route", Json::Str(used_route.clone()));
    out.set("route_id", Json::Num(used_route_id as f64));
    out.set("selected_route_id", Json::Num(used_route_id as f64));
    out.set("selected_model", Json::Str(if used_model.is_empty() { model_name(&cfg) } else { used_model.clone() }));
    route_trace.apply_json(&mut out);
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
    fn config_clear_reports_route_delete_failure() {
        let guard = crate::db::TestDbGuard::new("agent-clear-db-error");
        let root = guard.dir().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        set_test_config_dir(Some(guard.dir().join("config")));
        crate::store::add_route("A", "http://127.0.0.1:9/v1", "", "m", Some(1), None).unwrap();
        let conn = crate::db::Conn::open().unwrap();
        conn.exec(
            "CREATE TRIGGER reject_route_delete BEFORE DELETE ON model_routes \
             BEGIN SELECT RAISE(ABORT, 'forced route delete failure'); END;",
        )
        .unwrap();
        drop(conn);
        let mut args = HashMap::new();
        args.insert("action".into(), "clear".into());
        let out = agent_config(&root, &args).unwrap();
        assert_eq!(out.get("degraded").and_then(|x| x.as_bool()), Some(true));
        assert!(out.get("storage_error").and_then(|x| x.as_str()).is_some());
        assert!(crate::store::list_routes(false).unwrap().len() == 1);
        set_test_config_dir(None);
    }

    #[test]
    fn explicit_config_override_is_used_and_project_config_is_ignored() {
        let _env_lock = crate::legacy::config_env_lock();
        let old_config = std::env::var_os("YUHENG_CONFIG_DIR");
        let old_user = std::env::var_os("YUHENG_USER_DIR");
        let old_test = test_config_dir();
        set_test_config_dir(None);
        let base = std::env::temp_dir().join(format!(
            "yuheng-agent-env-override-{}-{}",
            std::process::id(),
            yuheng_daemon::security::random_token_hex()
        ));
        let isolated = base.join("user-config");
        let project = base.join("project");
        fs::create_dir_all(project.join("config")).unwrap();
        fs::write(
            project.join("config").join("agent.json"),
            r#"{"base_url":"http://project-must-not-load.invalid"}"#,
        )
        .unwrap();
        std::env::set_var("YUHENG_CONFIG_DIR", &isolated);
        std::env::remove_var("YUHENG_USER_DIR");

        assert_eq!(config_path(&project), isolated.join("agent.json"));
        let written = write_config(&project, r#"{"base_url":"http://isolated.invalid"}"#).unwrap();
        assert_eq!(written, isolated.join("agent.json"));
        assert!(isolated.join("agent.json").is_file());
        assert_eq!(
            load_config(&project).get("base_url").and_then(|x| x.as_str()),
            Some("http://isolated.invalid")
        );
        assert_eq!(
            fs::read_to_string(project.join("config").join("agent.json")).unwrap(),
            r#"{"base_url":"http://project-must-not-load.invalid"}"#
        );

        match old_config {
            Some(v) => std::env::set_var("YUHENG_CONFIG_DIR", v),
            None => std::env::remove_var("YUHENG_CONFIG_DIR"),
        }
        match old_user {
            Some(v) => std::env::set_var("YUHENG_USER_DIR", v),
            None => std::env::remove_var("YUHENG_USER_DIR"),
        }
        set_test_config_dir(old_test);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn approved_fwlab_flash_gets_ticket_but_visual_and_simulate_do_not() {
        let root = std::env::temp_dir().join(format!(
            "yuheng-agent-fwlab-ticket-{}-{}",
            std::process::id(),
            yuheng_daemon::security::random_token_hex()
        ));
        fs::create_dir_all(&root).unwrap();
        let mut args = HashMap::from([
            ("target".to_string(), "atl-fc405".to_string()),
            ("work".to_string(), "work/atlas4".to_string()),
            ("physical_confirm".to_string(), "true".to_string()),
        ]);
        args.insert("mode".into(), "flash".into());
        let fwlab = root.join("work/atlas4/firmware/fwlab");
        fs::create_dir_all(&fwlab).unwrap();
        let image_set = "a".repeat(64);
        fs::write(
            fwlab.join("prepare.json"),
            format!(r#"{{"image_set_sha256":"{image_set}"}}"#),
        )
        .unwrap();
        args.insert("_fwlab_image_set".into(), image_set);
        let flash = with_fwlab_approval_ticket(&root, "fwlab.run", &args).unwrap();
        assert!(flash.get("_fwlab_ticket").is_some());
        assert!(root.join("work/atlas4/firmware/fwlab/approvals").is_dir());
        for mode in ["visual", "simulate"] {
            args.insert("mode".into(), mode.into());
            let normal = with_fwlab_approval_ticket(&root, "fwlab.run", &args).unwrap();
            assert!(!normal.contains_key("_fwlab_ticket"));
        }
        let _ = fs::remove_dir_all(root);
    }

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
    fn wire_tool_names_match_cloud_pattern_and_roundtrip() {
        // DeepSeek 等要求 function.name 匹配 ^[a-zA-Z0-9_-]+$：规范名带点，出站换下划线
        let name = wire_tool_name("fs.read");
        assert_eq!(name, "fs_read");
        assert!(name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        assert_eq!(canonical_tool_name("fs_read"), "fs.read");
        // 原样回显规范名也能还原；未知名字原样返回
        assert_eq!(canonical_tool_name("fs.read"), "fs.read");
        assert_eq!(canonical_tool_name("nope"), "nope");
    }

    #[test]
    fn request_body_sends_wire_safe_tool_names() {
        let cfg = json::parse(
            r#"{"model":"deepseek-flash","base_url":"https://api.deepseek.com/v1","api_key":"k"}"#,
        )
        .unwrap();
        let tool = spec_tool(registry::find("fs.read").unwrap());
        assert_eq!(
            tool.get("function").and_then(|f| f.get("name")).and_then(|x| x.as_str()),
            Some("fs_read")
        );
        let msgs = json::parse(
            r#"[{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"fs.read","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","name":"fs.read","content":"ok"}]"#,
        )
        .unwrap();
        let body = request_body(
            &cfg,
            msgs.as_arr().unwrap(),
            Some(&Json::Arr(vec![tool])),
            false,
        );
        let arr = body.get("messages").and_then(|x| x.as_arr()).unwrap();
        let call_name = arr[0]
            .get("tool_calls")
            .and_then(|t| t.as_arr())
            .and_then(|a| a.get(0))
            .and_then(|c| c.get("function"))
            .and_then(|f| f.get("name"))
            .and_then(|x| x.as_str());
        assert_eq!(call_name, Some("fs_read"));
        assert_eq!(arr[1].get("name").and_then(|x| x.as_str()), Some("fs_read"));
        let schema_name = body
            .get("tools")
            .and_then(|t| t.as_arr())
            .and_then(|a| a.get(0))
            .and_then(|t| t.get("function"))
            .and_then(|f| f.get("name"))
            .and_then(|x| x.as_str());
        assert_eq!(schema_name, Some("fs_read"));
    }

    #[test]
    fn text_call_accepts_wire_alias() {
        let (name, _) = parse_text_call(r#"{"name":"fs_read","arguments":{}}"#).unwrap();
        assert_eq!(name, "fs.read");
    }

    #[test]
    fn to_args_unwraps_nested_arguments_wrapper() {
        let v = json::parse(r#"{"arguments":{"path":"deliverables"}}"#).unwrap();
        let args = to_args(&v);
        assert_eq!(args.get("path").map(String::as_str), Some("deliverables"));
        assert!(args.get("arguments").is_none());
        // 字符串形式的嵌套 JSON 同样解包
        let v2 = json::parse(r#"{"args":"{\"path\":\"models\"}"}"#).unwrap();
        assert_eq!(to_args(&v2).get("path").map(String::as_str), Some("models"));
        // 正常参数不被误伤
        let v3 = json::parse(r#"{"path":"a.txt","limit":"5"}"#).unwrap();
        assert_eq!(to_args(&v3).get("path").map(String::as_str), Some("a.txt"));
    }

    #[test]
    fn cloud_prompt_has_no_small_model_json_protocol() {
        let root = std::env::temp_dir().join(format!("yuheng-prompt-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        let cloud = system_prompt_for(&root, false);
        assert!(!cloud.contains("只输出一行 JSON"));
        let lite = system_prompt_for(&root, true);
        assert!(lite.contains("只输出一行 JSON"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_tool_availability_follows_project_files() {
        let root = std::env::temp_dir().join(format!("yuheng-avail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert!(!plugin_tool_available(&root, "fwlab.targets"));
        assert!(plugin_tool_available(&root, "fs.read"));
        let dir = root.join("chain").join("fwlab");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("cli.py"), "# stub").unwrap();
        assert!(plugin_tool_available(&root, "fwlab.targets"));
        let _ = fs::remove_dir_all(&root);
    }

    /// 提示词里形似「域.动作」的词（全小写、段非空）。
    fn tool_like_tokens(line: &str) -> Vec<String> {
        fn flush(cur: &mut String, out: &mut Vec<String>) {
            let ok = cur.contains('.')
                && !cur.starts_with('.')
                && !cur.ends_with('.')
                && !cur.contains("..")
                && cur
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
                && cur.chars().next().map_or(false, |c| c.is_ascii_lowercase());
            if ok {
                out.push(cur.clone());
            }
            cur.clear();
        }
        let mut out: Vec<String> = Vec::new();
        let mut cur = String::new();
        for ch in line.chars() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
                cur.push(ch);
            } else {
                flush(&mut cur, &mut out);
            }
        }
        flush(&mut cur, &mut out);
        out
    }

    #[test]
    fn prompt_only_mentions_tools_present_in_the_same_turn() {
        // C2：提示词说的工具必须当轮真实在 schema 里（历史 bug B2：提示词写 fs.list，schema 没有）
        let root = std::env::temp_dir().join(format!("yuheng-c2-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        let schema = tools_schema(&root, false, &[], &[]);
        let names: Vec<String> = schema
            .as_arr()
            .unwrap()
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string())
            })
            .collect();
        assert!(!names.is_empty(), "空项目也必须有核心工具");
        // 形似工具名但其实是契约名的例外
        let contracts = ["opinion.card"];
        for line in system_prompt_base(false) {
            for token in tool_like_tokens(&line) {
                if contracts.contains(&token.as_str()) {
                    continue;
                }
                assert!(
                    names.contains(&wire_tool_name(&token)),
                    "提示词提到了当轮不存在的工具：{}（schema 里只有 {:?}）",
                    token,
                    names
                );
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn core_schema_keeps_domain_tools_out_until_loaded() {
        let root = std::env::temp_dir().join(format!("yuheng-core-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        let names: Vec<String> = tools_schema(&root, false, &[], &[])
            .as_arr()
            .unwrap()
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string())
            })
            .collect();
        // 核心手脚一个都不少
        for core in registry::CORE_TOOLS {
            assert!(
                names.contains(&wire_tool_name(core)),
                "核心工具缺失：{}",
                core
            );
        }
        // 领域工具不挂载就不出现
        for domain in ["lab_estimate", "lab_experiment", "gate_brief", "team_state", "asset_pack"] {
            assert!(!names.contains(&domain.to_string()), "领域工具不该常驻：{}", domain);
        }
        // 新增 test.run / doc.read / doc.render / env.check / env.setup 后上限放到 44
        assert!(names.len() <= 44, "核心 schema 太大：{} 个", names.len());
        // 显式挂载后出现
        let with_loaded = tools_schema(&root, false, &[], &["lab.estimate".to_string()]);
        let loaded_names: Vec<String> = with_loaded
            .as_arr()
            .unwrap()
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string())
            })
            .collect();
        assert!(loaded_names.contains(&"lab_estimate".to_string()));
        // --nocapture 时把空项目 schema 原样打出来（阶段验收留证）
        println!("空项目 schema（{} 个）：{:?}", names.len(), names);
        let _ = fs::remove_dir_all(&root);
    }

    fn schema_names(v: &Json) -> Vec<String> {
        v.as_arr()
            .unwrap()
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string())
            })
            .collect()
    }

    #[test]
    fn schema_excludes_admin_and_unavailable_domain_tools() {
        let root = std::env::temp_dir().join(format!("yuheng-m2-schema-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        let loaded = vec![
            "sandbox.run".to_string(),
            "project.list".to_string(),
            "team.state".to_string(),
            "lab.estimate".to_string(),
        ];
        let names = schema_names(&tools_schema(&root, false, &[], &loaded));
        assert!(!names.contains(&"sandbox_run".to_string()), "管理面工具不该进 schema");
        assert!(!names.contains(&"project_list".to_string()), "管理面工具不该进 schema");
        assert!(!names.contains(&"team_state".to_string()), "触发条件没命中不该进 schema");
        assert!(names.contains(&"lab_estimate".to_string()), "可按需发现的领域工具应能挂载");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn schema_orders_loaded_tools_by_plugin_category() {
        let root = std::env::temp_dir().join(format!("yuheng-m2-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".yuheng").join("team")).unwrap();
        let loaded = vec!["team.state".to_string(), "lab.estimate".to_string()];
        let names = schema_names(&tools_schema(&root, false, &[], &loaded));
        let i_lab = names.iter().position(|n| n == "lab_estimate").unwrap();
        let i_team = names.iter().position(|n| n == "team_state").unwrap();
        assert!(i_lab < i_team, "physics.lab 应排在 team 之前：{:?}", names);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_hint_only_appears_after_tool_mounted() {
        let root = std::env::temp_dir().join(format!("yuheng-m2-hint-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        let before = system_prompt_loaded(&root, false, &[]);
        assert!(!before.contains("lab.estimate"));
        let after = system_prompt_loaded(&root, false, &["lab.estimate".to_string()]);
        assert!(after.contains("lab.estimate"), "挂载后应注入插件提示");
        let _ = fs::remove_dir_all(&root);
    }

    /// M3：技能摘要常驻提示词，且摘要里点到的「形似工具名」只能是真实工具或真实技能 id。
    #[test]
    fn skill_summary_is_resident_and_only_names_real_skills() {
        let root = std::env::temp_dir().join(format!("yuheng-m3-skills-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("skills")).unwrap();

        // 空项目：没有技能就不产出技能段，也不报错
        let empty = system_prompt_loaded(&root, false, &[]);
        assert!(!empty.contains("可用技能"), "空项目不该有技能段");

        let sk = r#"{
  "schema": "yuheng/skill@1",
  "id": "demo.workflow",
  "name": "演示流程",
  "version": "0.1.0",
  "domain": "demo",
  "kind": "workflow",
  "weight": 0,
  "source": "builtin",
  "author": "workspace",
  "direction": "demo.workflow",
  "domains": ["demo"],
  "summary": "列目录并回报告",
  "when": "用户问项目里有什么",
  "steps": [{"id": "list", "tool": "fs.list", "args": {"path": "."}, "on_error": "stop"}],
  "expects": ["runs/demo"],
  "risk": {"writes": false, "executes": false, "needs_confirm": false}
}"#;
        fs::write(root.join("skills").join("demo.workflow.json"), sk).unwrap();
        yuheng_daemon::skill::write_lock(&root).unwrap();

        let prompt = system_prompt_loaded(&root, false, &[]);
        assert!(
            prompt.contains("- demo.workflow（workflow · 演示流程）：列目录并回报告"),
            "技能摘要没进提示词"
        );

        // 技能段里的 token 只能是：本行技能 id / 当轮 schema 里的工具 / 契约名
        let start = prompt.find("可用技能").unwrap();
        let section = &prompt[start..];
        let section = section.split("\n\n").next().unwrap_or(section);
        let names: Vec<String> = tools_schema(&root, false, &[], &[])
            .as_arr()
            .unwrap()
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string())
            })
            .collect();
        let contracts = ["opinion.card"];
        for line in section.lines().skip(1) {
            let id = line
                .trim_start_matches("- ")
                .split('（')
                .next()
                .unwrap_or("")
                .to_string();
            for token in tool_like_tokens(line) {
                if token == id || contracts.contains(&token.as_str()) {
                    continue;
                }
                assert!(
                    names.contains(&wire_tool_name(&token)),
                    "技能摘要提到了当轮不存在的工具：{}（行：{}）",
                    token,
                    line
                );
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// M3：skill.run 仍走审批链（写/执行类先挂起），list/get 只读免批。
    #[test]
    fn skill_tools_keep_the_approval_chain() {
        assert!(
            registry::find("skill.run").map(|s| s.safety) != Some(Safety::ReadOnly),
            "skill.run 会写文件/起进程，必须走审批"
        );
        for ro in ["skill.list", "skill.get"] {
            assert_eq!(
                registry::find(ro).map(|s| s.safety),
                Some(Safety::ReadOnly),
                "{} 应只读免批",
                ro
            );
        }
    }

    /// M3：云端提示词是手册式（有示例段），lite 才追加小模型 JSON 协议。
    /// P2-4 上下文瘦身守卫：相对瘦身前基线（wire schema 23248 字 / 提示词 3638 字）至少缩减 15% / 20%，
    /// 且被裁掉的信息仍能从 tool.search 拿回（full summary + returns）。
    #[test]
    fn schema_and_prompt_are_slimmed_without_losing_discovery() {
        let root = std::env::temp_dir().join(format!("yuheng-slim-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        let schema = tools_schema(&root, false, &[], &[]);
        let schema_txt = schema.to_compact();
        let prompt = system_prompt_base(false).join("\n");
        let lite_schema_txt = tools_schema(&root, true, &[], &[]).to_compact();
        let lite_prompt = system_prompt_base(true).join("\n");
        let schema_chars = schema_txt.chars().count();
        let prompt_chars = prompt.chars().count();
        println!(
            "slim: schema {} chars / prompt {} chars / lite schema {} / lite prompt {}",
            schema_chars,
            prompt_chars,
            lite_schema_txt.chars().count(),
            lite_prompt.chars().count()
        );
        assert!(
            schema_chars < 23248 * 85 / 100,
            "wire schema 缩减不足 15%：{} 字符",
            schema_chars
        );
        assert!(
            prompt_chars < 3638 * 80 / 100,
            "提示词缩减不足 20%：{} 字符",
            prompt_chars
        );
        // wire schema：description 截断、不再内嵌「返回：」、参数说明截断、空 required 省略
        for item in schema.as_arr().unwrap() {
            let f = item.get("function").unwrap();
            let desc = f.get("description").and_then(|x| x.as_str()).unwrap_or("");
            assert!(!desc.is_empty());
            assert!(
                desc.chars().count() <= WIRE_SUMMARY_MAX,
                "description 超长：{}",
                desc
            );
            assert!(!desc.contains("返回："), "wire 描述不应再拼返回：{}", desc);
            let params = f.get("parameters").unwrap();
            if let Some(props) = params.get("properties").and_then(|x| x.as_obj()) {
                for (_, p) in props {
                    let d = p.get("description").and_then(|x| x.as_str()).unwrap_or("");
                    assert!(
                        d.chars().count() <= WIRE_ARG_DESC_MAX,
                        "参数说明超长：{}",
                        d
                    );
                }
            }
            let req = params.get("required").and_then(|x| x.as_arr());
            assert!(
                req.map(|a| !a.is_empty()).unwrap_or(true),
                "空 required 应省略：{}",
                f.get("name").and_then(|x| x.as_str()).unwrap_or("")
            );
        }
        // 被裁掉的信息可从 tool.search 拿回（完整 summary + returns）
        let mut a: HashMap<String, String> = HashMap::new();
        a.insert("query".into(), "image.info".into());
        a.insert("limit".into(), "5".into());
        let found = crate::coretools::tool_search(&root, &a).unwrap();
        let item = found
            .get("tools")
            .and_then(|x| x.as_arr())
            .unwrap()
            .iter()
            .find(|t| t.get("name").and_then(|x| x.as_str()) == Some("image.info"))
            .expect("tool.search 应能找到 image.info");
        assert!(item
            .get("returns")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("width"));
        // 提示词保留自扩展验收/回滚与新工具说明
        assert!(prompt.contains("image.describe"));
        assert!(prompt.contains("validation"));
        assert!(prompt.contains("rollback=1"));
        // lite 仍显著小于 full，且只有 lite 带小模型协议
        assert!(
            lite_schema_txt.chars().count() < schema_chars / 2 + 100,
            "lite schema 不够精简"
        );
        assert!(lite_prompt.contains("只输出一行 JSON"));
        assert!(!prompt.contains("只输出一行 JSON"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prompt_v2_is_manual_style() {
        let cloud = system_prompt_base(false).join("\n");
        for section in ["# 工作方式", "# 示例", "# 输出"] {
            assert!(cloud.contains(section), "提示词缺段落：{}", section);
        }
        assert!(!cloud.contains("只输出一行 JSON"));
        let lite = system_prompt_base(true).join("\n");
        assert!(lite.contains("只输出一行 JSON"));
    }

    #[test]
    fn policy_skill_rules_are_injected_into_system_prompt() {
        // 回归：报错先分层 / 产物门槛这类行为约定只走 policy 注入这一条通路。
        // 注入被删、技能被改名或规则被删干净，这条测试先挂（2026-12 曾出现「样式缺陷被当写作问题，另写一份规范」）。
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        if !root.join("skills").is_dir() {
            return;
        }
        let full = system_prompt(&root);
        for want in [
            "guard.layer",
            "故障先分层",
            "只修定位到的层",
            "产物门槛",
            "规则必须可判定",
            "违规示例",
            "guard.act",
            "想到就去做",
            "愿望就是任务",
            "自己跑过才算做完",
            "guard.scope",
            "落点与所有权",
            "动了就说",
            "不冒名",
            "拿不准就问一句",
        ] {
            assert!(full.contains(want), "系统提示词缺少行为约定：{}", want);
        }
    }

    #[test]
    fn wire_messages_drops_empty_assistant_turns() {
        // 回归：模型把正文写进 reasoning、content 为空的那一轮，历史里会留下
        // {"role":"assistant","content":null}。DeepSeek 收到它会 400（content/tool_calls/
        // reasoning_content 都没有），整段会话续聊就卡死。
        let mut blank = Json::obj();
        blank.set("role", Json::Str("assistant".into()));
        blank.set("content", Json::Null);
        blank.set("reasoning", Json::Str("只想没说".into()));

        let mut with_calls = Json::obj();
        with_calls.set("role", Json::Str("assistant".into()));
        with_calls.set("content", Json::Null);
        let mut tc = Json::obj();
        tc.set("id", Json::Str("call_1".into()));
        with_calls.set("tool_calls", Json::Arr(vec![tc]));

        let wired = wire_messages(&[
            msg("system", "sys"),
            msg("user", "hi"),
            blank,
            msg("user", "继续"),
            with_calls,
        ]);
        assert_eq!(
            wired.len(),
            4,
            "空 assistant 应被丢弃、带 tool_calls 的必须保留: {}",
            Json::Arr(wired.clone()).to_compact()
        );
        let roles: Vec<String> = wired
            .iter()
            .map(|m| {
                m.get("role")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        assert_eq!(roles, vec!["system", "user", "user", "assistant"]);
        assert!(wired[3].get("tool_calls").is_some());
    }

    #[test]
    fn result_text_distinguishes_env_missing_from_bad_args() {
        let env_err: Result<Json, ToolError> =
            Err(err("FW_INPUT_MISSING", "chain/fwlab/cli.py 不存在"));
        let text = result_text(&env_err);
        assert!(text.contains("环境/文件缺失"));
        assert!(!text.contains("改参数重试一次"));
        let bad: Result<Json, ToolError> = Err(err("path", "缺少 path"));
        let text = result_text(&bad);
        assert!(text.contains("参数不对"));
    }

    #[test]
    fn auto_check_after_write_attaches_diagnostics_only_for_source_edits() {
        if std::process::Command::new("python").arg("--version").output().is_err() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "yuheng-autocheck-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("bad.py"), "def f(:\n    pass\n").unwrap();
        fs::write(root.join("good.py"), "print('ok')\n").unwrap();
        fs::write(root.join("notes.md"), "# hi\n").unwrap();
        let ok: Result<Json, ToolError> = Ok(Json::obj());
        let err_rs: Result<Json, ToolError> = Err(err("io", "boom"));

        // 写入坏 Python：附上错误摘要
        let args = [("path".to_string(), "bad.py".to_string())]
            .into_iter()
            .collect::<HashMap<String, String>>();
        let (note, ac) = auto_check_after_write(&root, "fs.write", &args, &ok).expect("应触发自动诊断");
        assert!(note.contains("[auto_check]"), "note={}", note);
        assert!(note.contains("自动诊断发现 1 个错误"), "note={}", note);
        assert!(note.contains("L1:C"), "note 应带行列：{}", note);
        assert_eq!(ac.get("file").and_then(|x| x.as_str()), Some("bad.py"));
        assert!(ac.get("errors").and_then(|x| x.as_f64()).unwrap() >= 1.0);
        let ev = diagnostics_event(&ac);
        assert_eq!(ev.get("event").and_then(|x| x.as_str()), Some("diagnostics"));
        assert!(ev.get("errors").and_then(|x| x.as_f64()).unwrap() >= 1.0);

        // 修改好 Python：通过
        let args_good = [("path".to_string(), "good.py".to_string())]
            .into_iter()
            .collect::<HashMap<String, String>>();
        let (note_good, _) =
            auto_check_after_write(&root, "fs.edit", &args_good, &ok).expect("好文件也应回报通过");
        assert!(note_good.contains("自动诊断通过"), "note={}", note_good);

        // 只读工具 / 失败结果 / 非源码：不触发
        assert!(auto_check_after_write(&root, "fs.read", &args, &ok).is_none());
        assert!(auto_check_after_write(&root, "fs.write", &args, &err_rs).is_none());
        let args_md = [("path".to_string(), "notes.md".to_string())]
            .into_iter()
            .collect::<HashMap<String, String>>();
        assert!(auto_check_after_write(&root, "fs.write", &args_md, &ok).is_none());
        let _ = fs::remove_dir_all(&root);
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
            provider: String::new(),
            context_window: 0,
            max_output_tokens: 0,
            context_auto: true,
            llama_path: String::new(),
            model_path: String::new(),
            gpu_device: String::new(),
            legacy: false,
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

    #[test]
    fn wp2_output_budget_prefers_route_then_explicit_value_then_safe_default() {
        let mut r = test_route(1, "http://127.0.0.1:8090/v1", "m", true);
        r.max_output_tokens = 4096;
        let cfg = route_to_cfg(&Json::obj(), &r);
        let body = request_body(&cfg, &[msg("user", "hi")], None, false);
        assert_eq!(body.get("max_tokens").and_then(|x| x.as_f64()), Some(4096.0));

        r.max_output_tokens = 0;
        let mut explicit = Json::obj();
        explicit.set("max_tokens", Json::Str("777".into()));
        let cfg = route_to_cfg(&explicit, &r);
        let body = request_body(&cfg, &[msg("user", "hi")], None, false);
        assert_eq!(body.get("max_tokens").and_then(|x| x.as_f64()), Some(777.0));

        let cfg = route_to_cfg(&Json::obj(), &r);
        let body = request_body(&cfg, &[msg("user", "hi")], None, false);
        assert_eq!(body.get("max_tokens").and_then(|x| x.as_f64()), Some(8192.0));
    }

    #[test]
    fn wp4_output_reserve_prefers_explicit_then_quarter_window() {
        // 显式 max_output_tokens 优先
        let p = plan_context(8192, 2048, true, 0, 1000).unwrap();
        assert_eq!(p.output_reserve, 2048);
        assert_eq!(p.available_input, 8192 - 2048 - 1000 - 256);
        assert_eq!(
            p.history_limit,
            ((8192 - 2048 - 1000 - 256) as f64 * 0.85).floor() as u32
        );
        assert_eq!(p.history_limit_source, "auto");

        // 0 = 自动：窗口 25%，夹在 [256, 2048]
        assert_eq!(plan_context(8192, 0, true, 0, 0).unwrap().output_reserve, 2048);
        assert_eq!(plan_context(2000, 0, true, 0, 0).unwrap().output_reserve, 500);
        assert_eq!(plan_context(800, 0, true, 0, 0).unwrap().output_reserve, 256);
    }

    #[test]
    fn wp4_manual_history_limit_capped_by_available_input() {
        let p = plan_context(8192, 2048, true, 99_999, 1000).unwrap();
        assert_eq!(p.history_limit_source, "manual");
        assert_eq!(p.history_limit, p.available_input as u32);
    }

    #[test]
    fn wp4_invalid_config_reports_context_config_invalid() {
        let e = plan_context(1000, 900, true, 0, 500).unwrap_err();
        assert_eq!(e.code, "context_config_invalid");
        assert!(e.message.contains("可用输入"));
    }

    #[test]
    fn wp4_unknown_window_uses_conservative_estimate() {
        let p = plan_context(0, 0, true, 0, 0).unwrap();
        assert!(!p.window_known);
        assert!(p.window_estimated);
        assert_eq!(p.context_window, CONTEXT_UNKNOWN_WINDOW);
    }

    #[test]
    fn wp4_compress_returns_dropped_messages_for_archive() {
        let long = "早".repeat(600);
        let mut msgs = vec![
            msg("system", "你是助手"),
            msg("user", &long),
            msg("assistant", "收到"),
            msg("user", "第二问"),
            msg("assistant", "第二答"),
            msg("user", "第三问"),
        ];
        let (info, dropped) =
            compress_history_with_dropped(&mut msgs, 10, 0).expect("应当触发压缩");
        assert!(!dropped.is_empty());
        assert!(dropped.iter().any(|m| role_of(m) == "user"));
        assert_eq!(info.get("round").and_then(|x| x.as_f64()), Some(1.0));
        let before = info.get("messages_before").and_then(|x| x.as_f64()).unwrap();
        let after = info.get("messages_after").and_then(|x| x.as_f64()).unwrap();
        assert!(before > after, "压缩后条数应减少");
    }

    #[test]
    fn wp2_config_status_distinguishes_unknown_failed_and_active_fallback() {
        let guard = crate::db::TestDbGuard::new("wp2-config-status");
        let root = guard.dir().join("workspace");
        fs::create_dir_all(&root).unwrap();
        set_test_config_dir(Some(guard.dir().join("config")));
        let first = store::add_route("首选", "https://first.invalid/v1", "", "first", Some(1), Some(5)).unwrap();
        let second = store::add_route("备用", "https://second.invalid/v1", "", "second", Some(2), Some(5)).unwrap();

        let out = agent_config(&root, &HashMap::new()).unwrap();
        assert_eq!(out.get("configured").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("usable_known").and_then(|x| x.as_bool()), Some(false));
        assert!(out.get("usable").map(|x| x.is_null()).unwrap_or(false));

        store::mark_route(first.id, false, "down").unwrap();
        store::mark_route(second.id, true, "").unwrap();
        let out = agent_config(&root, &HashMap::new()).unwrap();
        assert_eq!(out.get("usable").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("selected_route_id").and_then(|x| x.as_f64()), Some(second.id as f64));
        assert_eq!(out.get("selected_model").and_then(|x| x.as_str()), Some("second"));
        assert_eq!(out.get("active_fallback").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("fallback_from").and_then(|x| x.as_f64()), Some(first.id as f64));
        assert_eq!(out.get("fallback_to").and_then(|x| x.as_f64()), Some(second.id as f64));

        store::mark_route(second.id, false, "also down").unwrap();
        let out = agent_config(&root, &HashMap::new()).unwrap();
        assert_eq!(out.get("configured").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("usable").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(out.get("active_fallback").and_then(|x| x.as_bool()), Some(false));
        set_test_config_dir(None);
    }

    #[test]
    fn wp2r_closed_local_port_overrides_history_and_both_route_views_agree() {
        let guard = crate::db::TestDbGuard::new("wp2r-live-priority");
        let root = guard.dir().join("workspace");
        fs::create_dir_all(&root).unwrap();
        set_test_config_dir(Some(guard.dir().join("config")));
        let port = free_test_port();
        let route = store::add_route(
            "本地",
            &format!("http://127.0.0.1:{port}/v1"),
            "",
            "same-q4",
            Some(1),
            Some(5),
        ).unwrap();
        store::mark_route(route.id, true, "").unwrap();

        let config = agent_config(&root, &HashMap::new()).unwrap();
        let routes_view = crate::workspace::model_routes(&root, &HashMap::new()).unwrap();
        for key in ["configured", "usable", "usable_known", "reachable", "reachable_known", "selected_route_id", "selected_model", "active_fallback"] {
            assert_eq!(config.get(key), routes_view.get(key), "两接口字段 {key} 不一致");
        }
        assert_eq!(config.get("usable").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(config.get("reachable").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(config.get("reachable_known").and_then(|x| x.as_bool()), Some(true));
        assert!(config.get("selected_route_id").map(|x| x.is_null()).unwrap_or(false));
        let route_json = config.get("routes").and_then(|x| x.as_arr()).unwrap()[0].clone();
        assert_eq!(route_json.get("live_reachable").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(route_json.get("reachable").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(route_json.get("reachable_known").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(config.get("routes"), routes_view.get("routes"));

        let cloud = store::add_route("云端", "https://cloud.invalid/v1", "", "cloud-model", Some(2), Some(5)).unwrap();
        store::mark_route(cloud.id, true, "").unwrap();
        let config = agent_config(&root, &HashMap::new()).unwrap();
        assert_eq!(config.get("usable").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(config.get("selected_route_id").and_then(|x| x.as_f64()), Some(cloud.id as f64));
        assert_eq!(config.get("selected_model").and_then(|x| x.as_str()), Some("cloud-model"));
        assert_eq!(config.get("active_fallback").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(config.get("fallback_from").and_then(|x| x.as_f64()), Some(route.id as f64));
        assert_eq!(config.get("fallback_to").and_then(|x| x.as_f64()), Some(cloud.id as f64));

        store::mark_route(cloud.id, false, "down").unwrap();
        let config = agent_config(&root, &HashMap::new()).unwrap();
        assert_eq!(config.get("usable").and_then(|x| x.as_bool()), Some(false));
        assert!(config.get("selected_route_id").map(|x| x.is_null()).unwrap_or(false));
        set_test_config_dir(None);
    }

    #[test]
    fn wp2r_unknown_cloud_keeps_overall_usable_unknown_after_local_failure() {
        let local = test_route(1, "http://127.0.0.1:1/v1", "local", true);
        let cloud = test_route(2, "https://cloud.invalid/v1", "cloud", true);
        let mut local = local;
        local.last_status = "ok".into(); // 历史 ok 不得覆盖实时端口失败。
        let overview = route_status_overview(&[local, cloud]);
        let mut out = Json::obj();
        overview.apply(&mut out, None);
        assert_eq!(out.get("usable").map(|x| x.is_null()), Some(true));
        assert_eq!(out.get("usable_known").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(out.get("selected_route_id").and_then(|x| x.as_f64()), Some(2.0));
        let routes = out.get("routes").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(routes[0].get("reachable").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(routes[1].get("reachable").map(|x| x.is_null()), Some(true));
        assert_eq!(routes[1].get("reachable_known").and_then(|x| x.as_bool()), Some(false));
    }

    #[test]
    fn wp2s_invalid_saved_route_port_never_falls_back_to_8090() {
        let mut route = test_route(1, "http://127.0.0.1:99999/v1", "m", true);
        let err = route_port(&route).unwrap_err();
        assert!(matches!(err.code, "invalid_argument" | "route_port_unknown"));
        route.base_url = "not-a-url".into();
        assert!(route_port(&route).is_err());
        route.base_url = "http://127.0.0.1:8090/v1".into();
        assert_eq!(route_port(&route).unwrap(), 8090);
    }

    #[test]
    fn wp2s_legacy_empty_table_is_same_route_in_both_views_without_leaking_key() {
        let guard = crate::db::TestDbGuard::new("wp2s-legacy-views");
        let root = guard.dir().join("workspace");
        fs::create_dir_all(&root).unwrap();
        let cfg_dir = guard.dir().join("config");
        set_test_config_dir(Some(cfg_dir.clone()));
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(cfg_dir.join("agent.json"), r#"{"base_url":"https://cloud.invalid/v1","model":"legacy-model","api_key":"sk-legacy-secret-123456"}"#).unwrap();

        let config = agent_config(&root, &HashMap::new()).unwrap();
        let routes = crate::workspace::model_routes(&root, &HashMap::new()).unwrap();
        for key in ["configured", "usable", "usable_known", "selected_route_id", "selected_model"] {
            assert_eq!(config.get(key), routes.get(key), "legacy 字段 {key} 不一致");
        }
        assert_eq!(config.get("configured").and_then(|x| x.as_bool()), Some(true));
        let cr = config.get("routes").and_then(|x| x.as_arr()).unwrap();
        let rr = routes.get("routes").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(cr.len(), 1);
        assert_eq!(rr.len(), 1);
        assert_eq!(cr[0].get("legacy").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(cr[0].get("id").and_then(|x| x.as_f64()), Some(0.0));
        assert_eq!(cr[0].get("api_key").and_then(|x| x.as_str()), Some("sk-…3456"));
        let serialized = config.to_compact();
        assert!(!serialized.contains("sk-legacy-secret-123456"));
        // 仅内存合成，不能让后续 update/delete 误把 0 当真实 DB id。
        assert!(store::list_routes(false).unwrap().is_empty());
        set_test_config_dir(None);
    }

    #[test]
    fn wp2r_explicit_invalid_ports_are_rejected_by_all_local_tools() {
        let guard = crate::db::TestDbGuard::new("wp2r-port-validation");
        let root = guard.dir().join("workspace");
        fs::create_dir_all(&root).unwrap();
        set_test_config_dir(Some(guard.dir().join("config")));
        for invalid in ["abc", "-1", "0", "65536", "80901"] {
            let mut args = HashMap::from([("port".to_string(), invalid.to_string())]);
            let err = agent_local_stop(&root, &args).unwrap_err();
            assert_eq!(err.code, "invalid_argument", "stop port={invalid}");
            let err = agent_local_status(&root, &args).unwrap_err();
            assert_eq!(err.code, "invalid_argument", "status port={invalid}");
            let err = agent_local_log(&root, &args).unwrap_err();
            assert_eq!(err.code, "invalid_argument", "log port={invalid}");
            let err = agent_local_start(&root, &args).unwrap_err();
            assert_eq!(err.code, "invalid_argument", "start port={invalid}");
            args.remove("port");
        }
        set_test_config_dir(None);
    }

    #[test]
    fn wp2r_fallback_trace_keeps_first_and_last_across_tool_steps() {
        let mut trace = RequestRouteTrace::default();
        trace.record(2, Some(test_fallback(1, "first", 2, "second")), 1);
        trace.record(3, Some(test_fallback(2, "second", 3, "third")), 3);
        assert_eq!(trace.count, 2);
        assert_eq!(trace.attempts.len(), 0, "未传入失败 attempts 时只累计 fallback 事件");
        assert_eq!(trace.first.as_ref().unwrap().from_id, 1);
        assert_eq!(trace.first.as_ref().unwrap().to_id, 2);
        assert_eq!(trace.last.as_ref().unwrap().from_id, 2);
        assert_eq!(trace.last.as_ref().unwrap().to_id, 3);
        assert_eq!(trace.last.as_ref().unwrap().step, 3);
        assert!(trace.active_fallback());
    }

    fn test_fallback(from_id: i64, from_label: &str, to_id: i64, to_label: &str) -> FallbackSelection {
        FallbackSelection {
            from_id,
            from_label: from_label.into(),
            to_id,
            to_label: to_label.into(),
            step: 0,
            at: now_ts(),
        }
    }

    fn free_test_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    #[test]
    fn wp2_disabled_routes_stay_disabled_instead_of_legacy_reenable() {
        let guard = crate::db::TestDbGuard::new("wp2-disabled-routes");
        let root = guard.dir().join("workspace");
        fs::create_dir_all(&root).unwrap();
        set_test_config_dir(Some(guard.dir().join("config")));
        let config_dir = test_config_dir().unwrap();
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(config_dir.join("agent.json"), r#"{"base_url":"http://127.0.0.1:8090/v1","model":"legacy"}"#).unwrap();
        let route = store::add_route("停用", "http://127.0.0.1:8090/v1", "", "m", Some(1), Some(5)).unwrap();
        store::update_route(route.id, None, None, None, None, None, Some(false), None).unwrap();

        let candidates = route_candidates(&root).unwrap();
        assert!(candidates.is_empty(), "不得用旧 agent.json 重新插入启用路由");
        assert_eq!(store::list_routes(false).unwrap().len(), 1);
        let cfg = agent_config(&root, &HashMap::new()).unwrap();
        assert_eq!(cfg.get("configured").and_then(|x| x.as_bool()), Some(false));
        set_test_config_dir(None);
    }

    #[test]
    fn wp2_fallback_result_carries_first_and_actual_route() {
        let guard = crate::db::TestDbGuard::new("wp2-fallback");
        let root = guard.dir().join("workspace");
        fs::create_dir_all(&root).unwrap();
        set_test_config_dir(Some(guard.dir().join("config")));
        let bad = r#"{"error":{"message":"first route down"}}"#;
        let good = r#"{"choices":[{"message":{"content":"second route ok"}}]}"#;
        let (bad_base, bad_h) = spawn_mock(bad);
        let (good_base, good_h) = spawn_mock(good);
        let first = store::add_route("首选", &bad_base, "", "first-model", Some(1), Some(5)).unwrap();
        let second = store::add_route("备用", &good_base, "", "second-model", Some(2), Some(5)).unwrap();

        let (_resp, route, attempts, fallback) =
            chat_with_fallback(&root, &Json::obj(), &[msg("user", "hi")], None).unwrap();
        bad_h.join().unwrap();
        good_h.join().unwrap();
        assert_eq!(route.id, second.id);
        assert_eq!(attempts.len(), 1);
        let fallback = fallback.expect("应返回首选到备用的降级信息");
        assert_eq!(fallback.from_id, first.id);
        assert_eq!(fallback.from_label, "首选");
        assert_eq!(fallback.to_id, second.id);
        assert_eq!(fallback.to_label, "备用");
        set_test_config_dir(None);
    }
    fn sse_delta_line(delta: Json) -> String {
        let mut choice = Json::obj();
        choice.set("delta", delta);
        let mut v = Json::obj();
        v.set("choices", Json::Arr(vec![choice]));
        format!("data: {}\n\n", v.to_compact())
    }

    fn spawn_sse_mock(body: String) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 16384];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{}/v1", addr), handle)
    }

    #[test]
    fn transient_connection_reset_is_classified_and_retried_to_success() {
        // 分类：网络瞬断可重试；取消 / 鉴权 / 配置错误不重试
        assert!(is_transient_net_error(&err(
            "net",
            "模型流式接口没有返回内容（curl 退出码 56）：curl: (56) Recv failure: Connection was reset"
        )));
        assert!(is_transient_net_error(&err("model", "upstream: Connection was reset")));
        assert!(!is_transient_net_error(&err("cancelled", "本轮已被用户取消")));
        assert!(!is_transient_net_error(&err("model", "模型返回错误：invalid api key")));
        assert!(!is_transient_net_error(&err("config", "还没有配置模型")));
        assert_eq!(with_retry_note("boom", 0), "boom");
        assert_eq!(with_retry_note("boom", 2), "boom（已自动重试 2 次仍失败）");

        // 第一次连接 accept 后立刻断开（模拟 Connection reset），第二次正常回 SSE
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut body = String::new();
        let mut d = Json::obj();
        d.set("content", Json::Str("网络恢复".into()));
        body.push_str(&sse_delta_line(d));
        body.push_str("data: [DONE]\n\n");
        let handle = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 16384];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        let cfg = json::parse(&format!(r#"{{"base_url":"http://{}/v1","model":"m"}}"#, addr)).unwrap();
        let msgs = vec![msg("user", "hi")];
        let mut on_delta = |_k: DeltaKind, _t: &str| -> bool { true };
        let (res, retries) = with_net_retry(|| chat_completion_stream(&cfg, &msgs, None, &mut on_delta));
        handle.join().unwrap();
        let turn = res.expect("第一次连接被重置后应自动重试并成功");
        assert_eq!(retries, 1);
        assert_eq!(turn.content, "网络恢复");
    }

    #[test]
    fn truncated_or_empty_stream_is_reported_instead_of_silent_success() {
        // 1) 流中途断开（Content-Length 未读满 → curl 非 0 退出）：必须报 net 错误，而不是把半截内容当完成
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 16384];
                let _ = stream.read(&mut buf);
                let mut d = Json::obj();
                d.set("content", Json::Str("半截".into()));
                let body = sse_delta_line(d);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 99999\r\nConnection: close\r\n\r\n{}",
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        let cfg = json::parse(&format!(r#"{{"base_url":"http://{}/v1","model":"m"}}"#, addr)).unwrap();
        let mut seen: Vec<String> = Vec::new();
        let mut on_delta = |_k: DeltaKind, t: &str| -> bool { seen.push(t.to_string()); true };
        let e1 = match chat_completion_stream(&cfg, &[msg("user", "hi")], None, &mut on_delta) {
            Ok(_) => panic!("中途断开的流不应被当成正常完成"),
            Err(e) => e,
        };
        handle.join().unwrap();
        assert_eq!(e1.code, "net");
        assert!(e1.message.contains("流式响应中断"), "{}", e1.message);
        assert!(is_transient_net_error(&e1));
        assert!(!seen.is_empty(), "半截内容在中断前应该已推给前端");

        // 2) 流正常结束但没有任何正文/思考/工具调用：报「空内容」错误，不再静默以空回复收尾
        let body = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n";
        let (base, handle2) = spawn_sse_mock(body.to_string());
        let cfg2 = json::parse(&format!(r#"{{"base_url":"{}","model":"m"}}"#, base)).unwrap();
        let mut on_delta2 = |_k: DeltaKind, _t: &str| -> bool { true };
        let err2 = match chat_completion_stream(&cfg2, &[msg("user", "hi")], None, &mut on_delta2) {
            Ok(_) => panic!("空内容的流不应被当成正常完成"),
            Err(e) => e,
        };
        handle2.join().unwrap();
        assert_eq!(err2.code, "model");
        assert!(err2.message.contains("空内容"), "{}", err2.message);
        assert!(is_transient_net_error(&err2));

        // 3) 上游限流 / 过载文案同样按瞬断重试；鉴权/参数错误不重试
        assert!(is_transient_net_error(&err("model", "模型返回错误：Rate limit reached for requests")));
        assert!(is_transient_net_error(&err("model", "模型返回错误：The engine is overloaded, please try again")));
        assert!(!is_transient_net_error(&err("model", "模型返回错误：invalid api key")));
        assert!(!is_transient_net_error(&err("arg", "缺少 path")));
    }

    #[test]
    fn streaming_reasoning_content_and_inline_think_are_observable() {
        // 1) reasoning_content 字段：分片思考 + 正文 + usage
        let mut body = String::new();
        let mut d1 = Json::obj();
        d1.set("reasoning_content", Json::Str("先想".into()));
        body.push_str(&sse_delta_line(d1));
        let mut d2 = Json::obj();
        d2.set("reasoning_content", Json::Str("一步".into()));
        body.push_str(&sse_delta_line(d2));
        let mut d3 = Json::obj();
        d3.set("content", Json::Str("你好".into()));
        body.push_str(&sse_delta_line(d3));
        let mut u = Json::obj();
        u.set("prompt_tokens", Json::Num(10.0));
        u.set("completion_tokens", Json::Num(5.0));
        u.set("total_tokens", Json::Num(15.0));
        let mut tail = Json::obj();
        tail.set("choices", Json::Arr(vec![]));
        tail.set("usage", u);
        body.push_str(&format!("data: {}\n\n", tail.to_compact()));
        body.push_str("data: [DONE]\n\n");
        let (base, handle) = spawn_sse_mock(body);
        let cfg = json::parse(&format!(r#"{{"base_url":"{}","model":"m"}}"#, base)).unwrap();
        let mut kinds: Vec<(DeltaKind, String)> = Vec::new();
        let mut on_delta = |k: DeltaKind, t: &str| -> bool {
            kinds.push((k, t.to_string()));
            true
        };
        let turn = chat_completion_stream(&cfg, &[msg("user", "hi")], None, &mut on_delta).unwrap();
        handle.join().unwrap();
        assert_eq!(turn.reasoning, "先想一步");
        assert_eq!(turn.content, "你好");
        let usage = turn.usage.expect("应当解析出 usage");
        assert_eq!(usage.prompt, 10.0);
        assert_eq!(usage.completion, 5.0);
        assert_eq!(kinds[0], (DeltaKind::Think, "先想".to_string()));
        assert_eq!(kinds[kinds.len() - 1].0, DeltaKind::Content);

        // 2) 本地模型把 think 标签拼在 content 里，且标签被分片切断
        let chunks = [
            THINK_OPEN[..2].to_string(),
            format!("{}思考{}", &THINK_OPEN[2..], &THINK_CLOSE[..3]),
            format!("{}答案", &THINK_CLOSE[3..]),
        ];
        let mut body2 = String::new();
        for c in chunks {
            let mut d = Json::obj();
            d.set("content", Json::Str(c));
            body2.push_str(&sse_delta_line(d));
        }
        body2.push_str("data: [DONE]\n\n");
        let (base2, handle2) = spawn_sse_mock(body2);
        let cfg2 = json::parse(&format!(r#"{{"base_url":"{}","model":"m"}}"#, base2)).unwrap();
        let mut think_seen = String::new();
        let mut on2 = |k: DeltaKind, t: &str| -> bool {
            if k == DeltaKind::Think {
                think_seen.push_str(t);
            }
            true
        };
        let turn2 = chat_completion_stream(&cfg2, &[msg("user", "hi")], None, &mut on2).unwrap();
        handle2.join().unwrap();
        assert_eq!(think_seen, "思考");
        assert_eq!(turn2.reasoning, "思考");
        assert_eq!(turn2.content, "答案");
    }

    #[test]
    fn reasoning_fields_are_extracted_and_never_sent_back() {
        let v = json::parse(&format!(
            r#"{{"choices":[{{"message":{{"content":"{}想一下{}答案"}}}}]}}"#,
            THINK_OPEN, THINK_CLOSE
        ))
        .unwrap();
        let t = turn_from_response(&v).unwrap();
        assert_eq!(t.reasoning, "想一下");
        assert_eq!(t.content, "答案");

        let v2 = json::parse(
            r#"{"choices":[{"message":{"content":"答案","reasoning_content":"原生思考"}}]}"#,
        )
        .unwrap();
        let t2 = turn_from_response(&v2).unwrap();
        assert_eq!(t2.reasoning, "原生思考");
        assert_eq!(t2.content, "答案");

        // 普通正文里出现标签字样（不在开头）不拆
        let (r, c) = split_inline_think("正文里讲 think 标签");
        assert!(r.is_empty());
        assert_eq!(c, "正文里讲 think 标签");

        // 历史消息里带 reasoning 字段，出站时必须剥离，避免服务端 400
        let msgs = json::parse(
            r#"[{"role":"assistant","content":"答","reasoning":"思考","reasoning_content":"思考2"}]"#,
        )
        .unwrap();
        let w = wire_messages(msgs.as_arr().unwrap());
        assert!(w[0].get("reasoning").is_none());
        assert!(w[0].get("reasoning_content").is_none());
        assert_eq!(w[0].get("content").and_then(|x| x.as_str()), Some("答"));
    }

    #[test]
    fn context_session_info_reports_estimated_usage_against_window() {
        let guard = crate::db::TestDbGuard::new("ctx-session-info");
        let root = guard.dir().join("workspace");
        fs::create_dir_all(root.join(".yuheng").join("sessions")).unwrap();
        let mut state = Json::obj();
        state.set(
            "messages",
            Json::Arr(vec![
                msg("system", "sys"),
                msg("user", "查一下门禁"),
                msg("assistant", "通过了"),
            ]),
        );
        state.set("compressions", Json::Num(2.0));
        state.set("last_prompt_tokens", Json::Num(1234.0));
        state.set("last_prompt_source", Json::Str("api".into()));
        fs::write(
            root.join(".yuheng").join("sessions").join("main.json"),
            state.to_pretty(),
        )
        .unwrap();
        let plan = ContextPlan {
            context_window: 8192,
            window_known: true,
            window_estimated: false,
            output_reserve: 2048,
            system_tools_tokens: 1000,
            safety_margin: CONTEXT_SAFETY_MARGIN,
            available_input: 8192 - 2048 - 1000 - 256,
            history_limit: 4000,
            history_limit_source: "manual",
            context_auto: true,
            history_input_tokens: 4000,
        };
        let c = session_context_json(&root, "main", &plan);
        assert_eq!(c.get("messages").and_then(|x| x.as_f64()), Some(3.0));
        assert_eq!(c.get("compressions").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(c.get("last_prompt_tokens").and_then(|x| x.as_f64()), Some(1234.0));
        assert_eq!(
            c.get("last_prompt_source").and_then(|x| x.as_str()),
            Some("api")
        );
        let used = c.get("used_tokens").and_then(|x| x.as_f64()).unwrap();
        assert!(used > 3.0 && used < 8192.0, "used={used}");
        assert_eq!(c.get("context_window").and_then(|x| x.as_f64()), Some(8192.0));
    }
}
