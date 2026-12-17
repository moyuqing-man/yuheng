//! 本地 llama.cpp 运行时：有限发现、Vulkan 枚举、健康检查、日志和受管进程记录。
//! 本模块不读取 agent.json，也不会把任何 Authorization/API Key 写进日志或运行记录。

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::json::Json;
use crate::tools::ToolError;

const DEFAULT_CONTEXT: u32 = 8192;
const START_TIMEOUT: Duration = Duration::from_secs(180);
const DEVICE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LOG_TAIL_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDevice {
    pub id: String,
    pub name: String,
    pub total_mib: u64,
    pub free_mib: u64,
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalStartOptions {
    pub llama_path: String,
    pub model_path: String,
    pub port: u16,
    pub device: String,
    pub gpu_layers: i32,
    pub context_window: u32,
    pub flash_attention: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashSupport {
    On,
    Bare,
    Unsupported,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunRecord {
    pub pid: u32,
    pub port: u16,
    pub model_path: String,
    pub llama_path: String,
    pub device: String,
    pub started_at: f64,
    pub args: Vec<String>,
    pub yuheng_started: bool,
    /// 脚本/兼容启动器的实际进程映像；普通 exe 与 llama_path 相同。
    pub process_path: String,
    pub flash_mode: String,
    pub flash_retry_mode: String,
    pub stale: bool,
}

impl Default for LocalStartOptions {
    fn default() -> Self {
        Self {
            llama_path: String::new(),
            model_path: String::new(),
            port: 8090,
            device: String::new(),
            gpu_layers: 99,
            context_window: DEFAULT_CONTEXT,
            flash_attention: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ServiceInspection {
    pub port_open: bool,
    pub healthy: bool,
    pub llama: bool,
    pub openai: bool,
    pub models: Vec<String>,
    pub model_path: Option<String>,
    pub model_match: Option<bool>,
    pub match_basis: String,
    pub health_status: u16,
    pub detail: String,
}

impl ServiceInspection {
    pub fn compatible(&self) -> bool {
        self.llama || self.openai
    }
}

#[derive(Debug, Clone)]
pub struct StartOutcome {
    pub reused: bool,
    pub record: Option<RunRecord>,
    pub log_path: PathBuf,
    pub warning: String,
    pub flash_retry: bool,
}

#[derive(Debug, Clone)]
pub struct LocalRuntime {
    user_dir: PathBuf,
    start_timeout: Duration,
}

impl LocalRuntime {
    pub fn new(user_dir: PathBuf) -> Self {
        Self {
            user_dir,
            start_timeout: START_TIMEOUT,
        }
    }

    pub fn from_environment() -> Self {
        Self::new(default_user_dir())
    }

    #[cfg(test)]
    pub fn user_dir(&self) -> &Path {
        &self.user_dir
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.user_dir.join("logs")
    }

    pub fn run_dir(&self) -> PathBuf {
        self.user_dir.join("run")
    }

    pub fn log_path(&self, port: u16) -> PathBuf {
        self.logs_dir().join(format!("llama-{port}.log"))
    }

    pub fn device_log_path(&self) -> PathBuf {
        self.logs_dir().join("llama-devices.log")
    }

    pub fn record_path(&self, port: u16) -> PathBuf {
        self.run_dir().join(format!("llama-{port}.json"))
    }
}

pub fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn default_user_dir() -> PathBuf {
    crate::legacy::user_dirs().into_iter().next().unwrap_or_else(|| std::env::temp_dir().join("yuheng"))
}

fn split_path_list(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in value.split([';', '|']) {
        // 非 Windows 也接受 ':' 分隔；Windows 盘符不能拆。
        if cfg!(windows) {
            out.push(part.to_string());
        } else {
            out.extend(part.split(':').map(str::to_string));
        }
    }
    out.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

fn executable_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["llama-server.exe", "llama-server.cmd", "llama-server.bat"]
    } else {
        &["llama-server"]
    }
}

fn as_executable(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if path.is_dir() {
        for name in executable_names() {
            let candidate = path.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        for rel in ["build/bin", "build/Release", "build/bin/Release", "bin/Release", "bin"] {
            let dir = path.join(rel);
            for name in executable_names() {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn push_candidate(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, path: PathBuf) {
    let Some(found) = as_executable(&path) else { return };
    let key = normalize_path_key(&found);
    if seen.insert(key) {
        out.push(found);
    }
}

/// 发现顺序由调用方控制；这里只做有限目录检查，不扫描整盘。
pub fn discover_llama(explicit: Option<&str>, saved_dirs: &[String], project_root: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut seen = HashSet::new();
    if let Some(value) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = as_executable(Path::new(value)) {
            return Some(found);
        }
    }
    for key in ["YUHENG_LLAMA", "LLAMA"] {
        if let Some(value) = crate::legacy::env_var(key) {
            if let Some(found) = as_executable(Path::new(value.trim())) {
                return Some(found);
            }
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        if let Some(text) = path.to_str() {
            for dir in split_path_list(text) {
                push_candidate(&mut candidates, &mut seen, PathBuf::from(dir));
            }
        }
    }
    for dir in saved_dirs {
        // 已保存值可能是完整 exe，也可能是安装目录或上层目录。
        push_candidate(&mut candidates, &mut seen, PathBuf::from(dir));
    }
    if let Some(root) = project_root {
        for rel in ["tools/llama", "tools/llama.cpp", "models"] {
            push_candidate(&mut candidates, &mut seen, root.join(rel));
        }
    }
    if let Some(value) = crate::legacy::env_var("LLAMA_DIR") {
        push_candidate(&mut candidates, &mut seen, PathBuf::from(value.trim()));
    }

    let mut bases = Vec::new();
    for key in ["LOCALAPPDATA", "USERPROFILE", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(value) = std::env::var_os(key) {
            if !value.is_empty() {
                bases.push(PathBuf::from(value));
            }
        }
    }
    for base in bases {
        for rel in [
            "llama.cpp",
            "llama-cpp",
            "Programs/llama.cpp",
            "tools/llama.cpp",
            "tools/llama-vulkan",
            "Downloads/llama.cpp",
        ] {
            push_candidate(&mut candidates, &mut seen, base.join(rel));
        }
        // 只展开一层名称含 llama 的目录，不递归整个用户目录。
        for parent in [base.clone(), base.join("tools"), base.join("Programs")] {
            let Ok(rd) = fs::read_dir(&parent) else { continue };
            for ent in rd.flatten().take(200) {
                let name = ent.file_name().to_string_lossy().to_ascii_lowercase();
                if ent.file_type().map(|t| t.is_dir()).unwrap_or(false) && name.contains("llama") {
                    push_candidate(&mut candidates, &mut seen, ent.path());
                }
            }
        }
    }
    candidates.into_iter().next()
}

fn walk_gguf(dir: &Path, depth: usize, out: &mut Vec<PathBuf>, seen: &mut HashSet<String>) {
    if depth == 0 || out.len() >= 30 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for ent in rd.flatten() {
        let Ok(ft) = ent.file_type() else { continue };
        let path = ent.path();
        if ft.is_dir() {
            walk_gguf(&path, depth - 1, out, seen);
        } else if ft.is_file() && path.extension().map(|x| x.eq_ignore_ascii_case("gguf")).unwrap_or(false) {
            if seen.insert(normalize_path_key(&path)) {
                out.push(path);
                if out.len() >= 30 {
                    return;
                }
            }
        }
    }
}

pub fn discover_models(root: &Path, explicit_model: Option<&str>, saved_paths: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    if let Some(model) = explicit_model.filter(|s| !s.trim().is_empty()) {
        files.push(PathBuf::from(model.trim()));
    }
    if let Some(model) = crate::legacy::env_var("MODEL") {
        files.push(PathBuf::from(model.trim()));
    }
    for saved in saved_paths {
        if !saved.trim().is_empty() {
            files.push(PathBuf::from(saved));
        }
    }
    for file in files {
        if file.is_file() && seen.insert(normalize_path_key(&file)) {
            out.push(file);
        }
    }
    let mut roots = Vec::new();
    if let Some(dirs) = crate::legacy::env_var("MODELS_DIR") {
        for dir in split_path_list(&dirs) {
            roots.push(PathBuf::from(dir));
        }
    }
    roots.push(root.join("models"));
    for dir in roots {
        if dir.is_dir() {
            walk_gguf(&dir, 3, &mut out, &mut seen);
        }
    }
    out.truncate(30);
    out
}

pub fn model_display_name(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "local-model".to_string())
}

pub fn model_group(path: &Path) -> String {
    path.parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "本地模型".to_string())
}

fn normalize_path_key(path: &Path) -> String {
    let text = path.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text).to_string();
    if cfg!(windows) {
        text.replace('/', "\\").to_ascii_lowercase()
    } else {
        text
    }
}

fn parse_u64_before_mib(text: &str) -> u64 {
    let lower = text.to_ascii_lowercase();
    let Some(pos) = lower.find("mib") else { return 0 };
    let prefix = &text[..pos];
    let mut start = prefix.len();
    for (i, ch) in prefix.char_indices().rev() {
        if ch.is_ascii_digit() || ch.is_whitespace() || ch == ',' {
            start = i;
            if ch == ',' { /* 数字千分位，后面统一去掉 */ }
        } else {
            break;
        }
    }
    prefix[start..].chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0)
}

pub fn parse_devices(output: &str) -> Vec<GpuDevice> {
    let mut devices = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        let Some((id, rest)) = line.split_once(':') else { continue };
        let id = id.trim();
        let valid_id = id.strip_prefix("Vulkan").or_else(|| id.strip_prefix("CUDA")).or_else(|| id.strip_prefix("ROCm"))
            .map(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or(false);
        if !valid_id {
            continue;
        }
        let rest = rest.trim();
        let name = rest.split('(').next().unwrap_or("").trim().to_string();
        if name.is_empty() {
            continue;
        }
        let mut total = 0;
        let mut free = 0;
        if let Some(start) = rest.find('(') {
            if let Some(end) = rest[start + 1..].find(')').map(|i| start + 1 + i) {
                let details = &rest[start + 1..end];
                let parts: Vec<&str> = details.split(',').collect();
                total = parts.first().map(|s| parse_u64_before_mib(s)).unwrap_or(0);
                free = parts.get(1).map(|s| parse_u64_before_mib(s)).unwrap_or(0);
            }
        }
        devices.push(GpuDevice { id: id.into(), name, total_mib: total, free_mib: free, recommended: false });
    }
    devices
}

fn is_discrete_gpu(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["RX ", "RTX", "GTX", "GEFORCE", "ARC ", "RADEON PRO", "NVIDIA", "QUADRO"]
        .iter()
        .any(|token| upper.contains(token))
}

pub fn recommend_device(devices: &[GpuDevice], saved: &str, model_size_mib: u64) -> String {
    let saved = saved.trim();
    if saved.eq_ignore_ascii_case("cpu") {
        return "cpu".into();
    }
    if devices.iter().any(|d| d.id.eq_ignore_ascii_case(saved)) {
        return devices.iter().find(|d| d.id.eq_ignore_ascii_case(saved)).unwrap().id.clone();
    }
    let required = model_size_mib.saturating_add(1024);
    if let Some(d) = devices.iter().filter(|d| is_discrete_gpu(&d.name)).max_by_key(|d| (d.total_mib, d.free_mib)) {
        return d.id.clone();
    }
    if let Some(d) = devices
        .iter()
        .filter(|d| required <= 1024 || d.free_mib >= required)
        .max_by_key(|d| d.free_mib)
        .or_else(|| devices.iter().max_by_key(|d| d.free_mib))
    {
        return d.id.clone();
    }
    "cpu".into()
}

fn command_for(program: &Path) -> Command {
    let ext = program.extension().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if cfg!(windows) && matches!(ext.as_str(), "cmd" | "bat") {
        let mut cmd = Command::new(std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into()));
        cmd.arg("/C").arg(program);
        cmd
    } else if cfg!(windows) && ext == "ps1" {
        let powershell = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .map(|root| root.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| "powershell.exe".into());
        let mut cmd = Command::new(powershell);
        cmd.arg("-NoProfile").arg("-ExecutionPolicy").arg("Bypass").arg("-File").arg(program);
        cmd
    } else {
        Command::new(program)
    }
}

fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
}

fn run_capture_with_timeout(mut cmd: Command, timeout: Duration) -> Result<(i32, String), ToolError> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| ToolError::new("llama_spawn_failed", format!("无法执行 llama-server: {e}")))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child.wait_with_output().map_err(|e| ToolError::new("llama_spawn_failed", e.to_string()))?;
                let mut text = String::from_utf8_lossy(&out.stdout).to_string();
                text.push_str(&String::from_utf8_lossy(&out.stderr));
                return Ok((out.status.code().unwrap_or(-1), text));
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let out = child.wait_with_output().ok();
                let text = out.map(|o| {
                    let mut t = String::from_utf8_lossy(&o.stdout).to_string();
                    t.push_str(&String::from_utf8_lossy(&o.stderr));
                    t
                }).unwrap_or_default();
                return Err(ToolError::new("device_probe_timeout", "GPU 枚举超过 10 秒，已终止探测").with_details(Json::Str(text)));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(ToolError::new("llama_spawn_failed", e.to_string())),
        }
    }
}

fn write_probe_log(path: &Path, output: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, output);
}

pub fn probe_devices(llama: &Path, log_path: &Path) -> Result<(Vec<GpuDevice>, String), ToolError> {
    let mut cmd = command_for(llama);
    cmd.arg("--list-devices");
    let result = run_capture_with_timeout(cmd, DEVICE_TIMEOUT);
    let (code, output) = match result {
        Ok(v) => v,
        Err(e) => {
            let text = e.details.as_ref().and_then(|d| d.as_str()).unwrap_or("");
            write_probe_log(log_path, text);
            return Err(e.with_details(Json::obj()));
        }
    };
    write_probe_log(log_path, &output);
    let devices = parse_devices(&output);
    let warning = if devices.is_empty() {
        format!("未解析到 GPU 设备（退出码 {code}）；可手动选择 device=cpu。原始输出已写入日志，MESA 枚举噪声不视为致命错误")
    } else if output.lines().any(|l| l.to_ascii_lowercase().contains("mesa:")) {
        format!("检测到 MESA 枚举警告，但已解析到 {} 个设备；原始输出仅写入日志", devices.len())
    } else if code != 0 {
        format!("设备枚举退出码为 {code}，但解析到 {} 个可用设备；请结合日志确认", devices.len())
    } else {
        String::new()
    };
    Ok((devices, warning))
}

pub fn probe_flash_support(llama: &Path) -> FlashSupport {
    let mut cmd = command_for(llama);
    cmd.arg("--help");
    let Ok((_, output)) = run_capture_with_timeout(cmd, Duration::from_secs(5)) else {
        return FlashSupport::On; // 无法探测：先按新版参数，失败后最多兼容重试一次。
    };
    let lower = output.to_ascii_lowercase();
    let mentions = lower.contains("flash-attn") || lower.contains("-fa");
    if !mentions {
        return FlashSupport::Unsupported;
    }
    if lower.contains("on|off") || lower.contains("on / off") || lower.contains("[on, off]") {
        FlashSupport::On
    } else {
        FlashSupport::Bare
    }
}

pub fn next_flash_mode(current: FlashSupport) -> Option<FlashSupport> {
    match current {
        FlashSupport::On => Some(FlashSupport::Bare),
        FlashSupport::Bare => Some(FlashSupport::Unsupported),
        FlashSupport::Unsupported => None,
    }
}

pub fn build_arguments(opts: &LocalStartOptions, flash: FlashSupport) -> Vec<String> {
    let context = if opts.context_window == 0 { DEFAULT_CONTEXT } else { opts.context_window };
    let mut args = vec![
        "-m".into(), opts.model_path.clone(),
        "--host".into(), "127.0.0.1".into(),
        "--port".into(), opts.port.to_string(),
        "-ngl".into(), opts.gpu_layers.to_string(),
        "-c".into(), context.to_string(),
        "--jinja".into(),
        "--alias".into(), model_display_name(Path::new(&opts.model_path)),
    ];
    if !opts.device.trim().is_empty() && !opts.device.eq_ignore_ascii_case("cpu") {
        args.push("--device".into());
        args.push(opts.device.clone());
    }
    if opts.flash_attention {
        match flash {
            FlashSupport::On => args.extend(["-fa".into(), "on".into()]),
            FlashSupport::Bare => args.push("-fa".into()),
            FlashSupport::Unsupported => {}
        }
    }
    args
}

#[derive(Debug)]
struct MiniHttp {
    status: u16,
    headers_lower: String,
    body: String,
}

fn http_get(port: u16, path: &str, timeout: Duration) -> Result<MiniHttp, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(timeout));
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 2 * 1024 * 1024 {
                    return Err("响应过大".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e.to_string()),
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let Some((head, body)) = text.split_once("\r\n\r\n").or_else(|| text.split_once("\n\n")) else {
        return Err("不是 HTTP 响应".into());
    };
    let status = head.lines().next().and_then(|line| line.split_whitespace().nth(1)).and_then(|s| s.parse().ok()).unwrap_or(0);
    let headers_lower = head.to_ascii_lowercase();
    let body = if headers_lower.contains("transfer-encoding: chunked") {
        decode_chunked(body)
    } else {
        body.to_string()
    };
    Ok(MiniHttp { status, headers_lower, body })
}

fn decode_chunked(body: &str) -> String {
    let mut rest = body;
    let mut out = String::new();
    loop {
        let Some(line_end) = rest.find(['\r', '\n']) else { break };
        let size_text = rest[..line_end].split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else { break };
        if size == 0 { break; }
        let after = &rest[line_end..];
        let Some(data_start) = after.find('\n').map(|i| i + 1) else { break };
        let data = &after[data_start..];
        if data.len() < size { out.push_str(data); break; }
        out.push_str(&data[..size]);
        rest = &data[size..];
    }
    out
}

fn ids_from_models_json(v: &Json) -> Vec<String> {
    let mut ids = Vec::new();
    for key in ["data", "models"] {
        let Some(list) = v.get(key).and_then(|x| x.as_arr()) else { continue };
        for item in list {
            let id = item.get("id").and_then(|x| x.as_str())
                .or_else(|| item.get("name").and_then(|x| x.as_str()))
                .or_else(|| item.get("model").and_then(|x| x.as_str()));
            if let Some(id) = id {
                if !ids.iter().any(|x| x == id) { ids.push(id.to_string()); }
            }
        }
    }
    ids
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelIdentityMatch {
    pub matched: Option<bool>,
    pub basis: &'static str,
}

/// 期望值是完整路径时必须比较完整路径；服务未提供路径时返回 unknown（除非显式允许按 ID 兜底）。
/// 期望值是别名/模型 ID 时允许与 /props.model_alias、/v1/models 的 id 及文件名主干比较。
pub fn compare_model_identity(
    expected: &str,
    actual_path: Option<&str>,
    ids: &[String],
    allow_id_fallback: bool,
) -> ModelIdentityMatch {
    let expected = expected.trim();
    if expected.is_empty() {
        return ModelIdentityMatch { matched: None, basis: "none" };
    }
    let expected_path = Path::new(expected);
    let expected_is_path = expected_path.is_absolute()
        || expected.contains('/')
        || expected.contains('\\')
        || expected.to_ascii_lowercase().ends_with(".gguf");
    if expected_is_path {
        if let Some(actual) = actual_path.map(str::trim).filter(|s| !s.is_empty()) {
            let matched = normalize_path_key(expected_path) == normalize_path_key(Path::new(actual));
            return ModelIdentityMatch { matched: Some(matched), basis: "path" };
        }
        if !allow_id_fallback {
            return ModelIdentityMatch { matched: None, basis: "path_unverified" };
        }
        let matched = id_tokens_match(expected_path, ids);
        return ModelIdentityMatch { matched: Some(matched), basis: "id" };
    }

    // 期望值是别名或模型 ID。
    if let Some(actual) = actual_path.map(str::trim).filter(|s| !s.is_empty()) {
        let actual_obj = Path::new(actual);
        let actual_is_path = actual_obj.is_absolute() || actual.contains('/') || actual.contains('\\');
        if !actual_is_path {
            return ModelIdentityMatch {
                matched: Some(actual.eq_ignore_ascii_case(expected)),
                basis: "alias",
            };
        }
        let stem = model_display_name(actual_obj);
        if stem.eq_ignore_ascii_case(expected) || ids.iter().any(|id| id.eq_ignore_ascii_case(expected)) {
            return ModelIdentityMatch { matched: Some(true), basis: "alias" };
        }
        return ModelIdentityMatch { matched: Some(false), basis: "alias" };
    }
    if ids.is_empty() {
        return ModelIdentityMatch { matched: None, basis: "alias" };
    }
    let exact_id = ids.iter().any(|id| id.eq_ignore_ascii_case(expected));
    let matched = exact_id
        || ids.iter().any(|id| {
            let id_path = Path::new(id);
            model_display_name(id_path).eq_ignore_ascii_case(expected)
                || id_path
                    .file_name()
                    .map(|f| f.to_string_lossy().eq_ignore_ascii_case(expected))
                    .unwrap_or(false)
        });
    let basis = if exact_id { "id" } else { "filename" };
    ModelIdentityMatch { matched: Some(matched), basis }
}

fn id_tokens_match(expected_path: &Path, ids: &[String]) -> bool {
    let stem = model_display_name(expected_path);
    let file = expected_path.file_name().map(|f| f.to_string_lossy().to_string());
    let full = expected_path.to_string_lossy().to_string();
    ids.iter().any(|id| {
        id.eq_ignore_ascii_case(&stem)
            || file.as_ref().map(|f| id.eq_ignore_ascii_case(f)).unwrap_or(false)
            || id.eq_ignore_ascii_case(&full)
    })
}

pub fn inspect_service(port: u16, expected_model: &str) -> ServiceInspection {
    let mut result = ServiceInspection { port_open: port_open(port), ..ServiceInspection::default() };
    if !result.port_open {
        return result;
    }
    let health = http_get(port, "/health", Duration::from_millis(900));
    let props = http_get(port, "/props", Duration::from_millis(900));
    let models = http_get(port, "/v1/models", Duration::from_millis(900));
    if let Ok(h) = &health {
        result.health_status = h.status;
        result.healthy = (200..300).contains(&h.status) && json_status_ok(&h.body);
        if h.headers_lower.contains("server: llama.cpp") {
            result.llama = true;
        }
        if !(200..300).contains(&h.status) {
            result.detail = format!("/health HTTP {}", h.status);
        }
    } else if let Err(e) = &health {
        result.detail = format!("/health: {e}");
    }
    if let Ok(p) = &props {
        if (200..300).contains(&p.status) {
            if let Ok(v) = crate::json::parse(&p.body) {
                let looks_llama = v.get("model_path").is_some() || v.get("model_alias").is_some()
                    || v.get("default_generation_settings").is_some() || v.get("total_slots").is_some();
                if looks_llama {
                    result.llama = true;
                    if let Some(path) = v.get("model_path").and_then(|x| x.as_str()) {
                        result.model_path = Some(path.to_string());
                        result.models.push(path.to_string());
                    }
                    if let Some(alias) = v.get("model_alias").and_then(|x| x.as_str()) {
                        result.models.push(alias.to_string());
                    }
                }
            }
        }
    }
    if let Ok(m) = &models {
        if (200..300).contains(&m.status) {
            if let Ok(v) = crate::json::parse(&m.body) {
                let ids = ids_from_models_json(&v);
                if !ids.is_empty() || v.get("data").and_then(|x| x.as_arr()).is_some() {
                    result.openai = true;
                }
                for id in ids {
                    if !result.models.iter().any(|x| x == &id) { result.models.push(id); }
                }
            }
        }
    }
    let identity = compare_model_identity(expected_model, result.model_path.as_deref(), &result.models, false);
    result.model_match = identity.matched;
    result.match_basis = identity.basis.to_string();
    result
}

fn json_status_ok(body: &str) -> bool {
    let Ok(v) = crate::json::parse(body) else { return false };
    match v.get("status").and_then(|x| x.as_str()) {
        Some(status) => status.eq_ignore_ascii_case("ok") || status.eq_ignore_ascii_case("healthy"),
        None => v.get("error").is_none(),
    }
}

pub fn port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(350)).is_ok()
}

pub fn read_log_tail(path: &Path, max_lines: usize) -> String {
    let Ok(meta) = fs::metadata(path) else { return String::new() };
    let len = meta.len().min(MAX_LOG_TAIL_BYTES as u64);
    let Ok(mut file) = fs::File::open(path) else { return String::new() };
    if len < meta.len() {
        use std::io::Seek;
        let _ = file.seek(std::io::SeekFrom::Start(meta.len() - len));
    }
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

pub fn classify_failure(log: &str) -> Option<&'static str> {
    let lower = log.to_ascii_lowercase();
    if lower.contains("out of memory") || lower.contains("out_of_device_memory")
        || lower.contains("cuda_error_out_of_memory") || lower.contains("insufficient memory")
        || lower.contains("failed to allocate") && lower.contains("vulkan")
    {
        return Some("out_of_memory");
    }
    if lower.contains("address already in use") || lower.contains("only one usage of each socket")
        || lower.contains("failed to bind") || lower.contains("bind error") || lower.contains("port already in use")
    {
        return Some("port_conflict");
    }
    if lower.contains("invalid device") || lower.contains("device not found")
        || lower.contains("unsupported device") || lower.contains("no such device")
        || lower.contains("device vulkan") && lower.contains("not found")
    {
        return Some("device_unsupported");
    }
    if lower.contains("unknown option") && (lower.contains("flash") || lower.contains("-fa"))
        || lower.contains("invalid value") && lower.contains("flash")
        || lower.contains("unrecognized option") && lower.contains("-fa")
    {
        return Some("flash_unsupported");
    }
    if lower.contains("error loading model") || lower.contains("failed to load model")
        || lower.contains("unable to load model") || lower.contains("model file not found")
        || lower.contains("no such file") && lower.contains(".gguf")
        || lower.contains("failed to open") && lower.contains(".gguf")
    {
        return Some("model_not_found");
    }
    None
}

fn failure_suggestion(code: &str) -> &'static str {
    match code {
        "model_not_found" => "检查 GGUF 路径是否存在、是否可读，以及文件是否完整。",
        "port_conflict" => "换一个端口，或先停止占用该端口的其他程序；玉衡不会接管未知服务。",
        "device_unsupported" => "在 device 中填写 --list-devices 列出的 VulkanN，或改用 cpu。",
        "out_of_memory" => "换更小量化模型、降低 context_window/gpu_layers，或改选可用显存更大的设备。",
        "health_timeout" => "查看日志末尾；首次加载大模型可能较慢，也可能是显存不足或模型模板不兼容。",
        "model_mismatch" => "端口上的服务不是所选模型；请换端口，或接入匹配的已有 llama.cpp 服务。",
        "model_unverified" => "服务兼容但无法确认模型身份；请升级 llama.cpp 以提供 /props.model_path，或改走可验证的本地端口。",
        _ => "查看日志最后 40 行；确认 llama.cpp 版本、模型文件和 Vulkan 驱动。",
    }
}

pub(crate) fn local_error(code: &'static str, message: impl Into<String>, log_path: &Path, suggestion: &str) -> ToolError {
    let tail = read_log_tail(log_path, 40);
    let mut details = Json::obj();
    details.set("log_path", Json::Str(log_path.display().to_string()));
    details.set("log_tail", Json::Str(tail.clone()));
    details.set("suggestion", Json::Str(suggestion.to_string()));
    details.set("retryable", Json::Bool(false));
    let message = format!("{}；日志: {}；建议: {}", message.into(), log_path.display(), suggestion);
    ToolError::new(code, message).with_details(details)
}

fn ensure_log_file(path: &Path) -> Result<fs::File, ToolError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            local_error("log_io", format!("创建日志目录失败: {e}"), path, "检查 YUHENG_CONFIG_DIR/用户日志目录是否可写。")
        })?;
    }
    OpenOptions::new().create(true).append(true).open(path).map_err(|e| {
        local_error("log_io", format!("打开 llama 日志失败: {e}"), path, "检查日志文件是否被只读占用，或更换可写配置目录。")
    })
}

fn save_record(runtime: &LocalRuntime, record: &RunRecord) -> Result<PathBuf, ToolError> {
    let dir = runtime.run_dir();
    fs::create_dir_all(&dir).map_err(|e| ToolError::new("run_record_io", e.to_string()))?;
    let path = runtime.record_path(record.port);
    fs::write(&path, record_to_json(record).to_pretty())
        .map_err(|e| ToolError::new("run_record_io", format!("写运行记录失败: {e}")))?;
    Ok(path)
}

fn record_to_json(record: &RunRecord) -> Json {
    let mut o = Json::obj();
    o.set("pid", Json::Num(record.pid as f64));
    o.set("port", Json::Num(record.port as f64));
    o.set("model_path", Json::Str(record.model_path.clone()));
    o.set("llama_path", Json::Str(record.llama_path.clone()));
    o.set("process_path", Json::Str(record.process_path.clone()));
    o.set("flash_mode", Json::Str(record.flash_mode.clone()));
    o.set("flash_retry_mode", Json::Str(record.flash_retry_mode.clone()));
    o.set("device", Json::Str(record.device.clone()));
    o.set("started_at", Json::Num(record.started_at));
    o.set("args", Json::Arr(record.args.iter().cloned().map(Json::Str).collect()));
    o.set("yuheng_started", Json::Bool(record.yuheng_started));
    o.set("stale", Json::Bool(record.stale));
    o
}

fn json_str(v: &Json, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

pub fn parse_record(v: &Json) -> Option<RunRecord> {
    let pid = v.get("pid").and_then(|x| x.as_f64())? as u32;
    let port = v.get("port").and_then(|x| x.as_f64())? as u16;
    let args = v.get("args").and_then(|x| x.as_arr()).map(|a| {
        a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()
    }).unwrap_or_default();
    Some(RunRecord {
        pid,
        port,
        model_path: json_str(v, "model_path"),
        llama_path: json_str(v, "llama_path"),
        device: json_str(v, "device"),
        started_at: v.get("started_at").and_then(|x| x.as_f64()).unwrap_or(0.0),
        args,
        yuheng_started: v.get("yuheng_started").and_then(|x| x.as_bool()).unwrap_or(false),
        process_path: json_str(v, "process_path"),
        flash_mode: json_str(v, "flash_mode"),
        flash_retry_mode: json_str(v, "flash_retry_mode"),
        stale: v.get("stale").and_then(|x| x.as_bool()).unwrap_or(false),
    })
}

pub fn load_record(runtime: &LocalRuntime, port: u16) -> Option<RunRecord> {
    let text = fs::read_to_string(runtime.record_path(port)).ok()?;
    parse_record(&crate::json::parse(&text).ok()?)
}

pub fn list_records(runtime: &LocalRuntime) -> Vec<RunRecord> {
    let Ok(rd) = fs::read_dir(runtime.run_dir()) else { return Vec::new() };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        if ent.path().extension().map(|e| e.eq_ignore_ascii_case("json")).unwrap_or(false) {
            if let Ok(text) = fs::read_to_string(ent.path()) {
                if let Ok(v) = crate::json::parse(&text) {
                    if let Some(record) = parse_record(&v) { out.push(record); }
                }
            }
        }
    }
    out.sort_by_key(|r| r.port);
    out
}

fn mark_stale(runtime: &LocalRuntime, record: &mut RunRecord) {
    record.stale = true;
    let _ = save_record(runtime, record);
}

#[cfg(windows)]
mod process_win {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::process::CommandExt as _;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    type Handle = *mut std::ffi::c_void;
    #[repr(C)]
    struct FileTime { low: u32, high: u32 }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn QueryFullProcessImageNameW(handle: Handle, flags: u32, buf: *mut u16, len: *mut u32) -> i32;
        fn GetProcessTimes(handle: Handle, creation: *mut FileTime, exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
        fn TerminateProcess(handle: Handle, code: u32) -> i32;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    }
    const QUERY_LIMITED: u32 = 0x1000;
    const TERMINATE: u32 = 0x0001;
    const SYNCHRONIZE: u32 = 0x00100000;
    pub struct ProcessInfo { pub exe: PathBuf, pub created_unix: f64 }

    fn open(pid: u32, access: u32) -> Option<Handle> {
        unsafe {
            let h = OpenProcess(access, 0, pid);
            if h.is_null() { None } else { Some(h) }
        }
    }

    pub fn command_line(pid: u32) -> Option<String> {
        let script = format!(
            "$p = Get-CimInstance Win32_Process -Filter 'ProcessId={pid}'; if ($p) {{ [Console]::Out.Write($p.CommandLine) }}"
        );
        let powershell = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .map(|root| root.join("System32").join("WindowsPowerShell").join("v1.0").join("powershell.exe"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| "powershell.exe".into());
        let output = Command::new(powershell)
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script])
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .output().ok()?;
        if !output.status.success() { return None; }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if text.is_empty() { None } else { Some(text) }
    }

    pub fn info(pid: u32) -> Option<ProcessInfo> {
        unsafe {
            let h = open(pid, QUERY_LIMITED)?;
            let mut buf = [0u16; 32768];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
            let mut creation = FileTime { low: 0, high: 0 };
            let mut exit = FileTime { low: 0, high: 0 };
            let mut kernel = FileTime { low: 0, high: 0 };
            let mut user = FileTime { low: 0, high: 0 };
            let times_ok = GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user);
            let _ = CloseHandle(h);
            if ok == 0 || times_ok == 0 || len == 0 { return None; }
            let text = OsString::from_wide(&buf[..len as usize]).to_string_lossy().to_string();
            let ticks = ((creation.high as u64) << 32) | creation.low as u64;
            let unix = ticks as f64 / 10_000_000.0 - 11_644_473_600.0;
            Some(ProcessInfo { exe: PathBuf::from(text), created_unix: unix.max(0.0) })
        }
    }

    pub fn terminate_tree(pid: u32) -> bool {
        // taskkill /T 同时回收脚本启动器产生的 PowerShell/python 子进程；
        // 调用前必须已完成 PID/映像/启动时间身份核验。
        let output = std::process::Command::new("taskkill.exe")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if output.map(|s| s.success()).unwrap_or(false) {
            return true;
        }
        unsafe {
            let Some(h) = open(pid, TERMINATE | SYNCHRONIZE) else { return false };
            let ok = TerminateProcess(h, 1) != 0;
            if ok { WaitForSingleObject(h, 5000); }
            let _ = CloseHandle(h);
            ok
        }
    }
}

#[cfg(not(windows))]
mod process_win {
    use std::path::PathBuf;
    pub struct ProcessInfo { pub exe: PathBuf, pub created_unix: f64 }
    pub fn info(_pid: u32) -> Option<ProcessInfo> { None }
    pub fn command_line(_pid: u32) -> Option<String> { None }
    pub fn terminate_tree(pid: u32) -> bool {
        std::process::Command::new("kill").arg("-TERM").arg(pid.to_string()).status().map(|s| s.success()).unwrap_or(false)
    }
}

fn same_path(a: &str, b: &Path) -> bool {
    if a.trim().is_empty() { return false; }
    normalize_path_key(Path::new(a)) == normalize_path_key(b)
}

/// Windows 命令行分词：支持双引号、反斜杠转义和单引号（测试/PowerShell 常见形式）。
pub fn split_command_line(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars().peekable();
    let mut in_quotes: Option<char> = None;
    let mut started = false;
    while let Some(ch) = chars.next() {
        if let Some(quote) = in_quotes {
            if ch == '\\' && chars.peek() == Some(&quote) {
                current.push(chars.next().unwrap());
            } else if ch == quote {
                in_quotes = None;
            } else {
                current.push(ch);
            }
            started = true;
        } else if ch == '"' || ch == '\'' {
            in_quotes = Some(ch);
            started = true;
        } else if ch.is_whitespace() {
            if started {
                args.push(std::mem::take(&mut current));
                started = false;
            }
        } else {
            current.push(ch);
            started = true;
        }
    }
    if started {
        args.push(current);
    }
    args
}

fn argv_path_value<'a>(args: &'a [String], names: &[&str]) -> Option<&'a str> {
    for (i, arg) in args.iter().enumerate() {
        for name in names {
            if arg == name {
                return args.get(i + 1).map(String::as_str);
            }
            if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
                return Some(value);
            }
        }
    }
    None
}

fn record_identity_matches(record: &RunRecord, actual_exe: &Path, actual_command: &str) -> bool {
    let exe_matches = same_path(&record.process_path, actual_exe)
        || same_path(&record.llama_path, actual_exe)
        || normalize_path_key(Path::new(&record.llama_path)) == normalize_path_key(actual_exe);
    if !exe_matches || !record.yuheng_started {
        return false;
    }
    let args = split_command_line(actual_command);
    let model = argv_path_value(&args, &["-m", "--model"]);
    let script = argv_path_value(&args, &["-File", "--file"]);
    let model_ok = model.map(|model| {
        normalize_path_key(Path::new(model)) == normalize_path_key(Path::new(&record.model_path))
    }).unwrap_or(false);
    let script_ok = script.map(|script| {
        normalize_path_key(Path::new(script)) == normalize_path_key(Path::new(&record.llama_path))
    }).unwrap_or(false);
    let Some(port) = argv_path_value(&args, &["--port", "-Port"]) else { return false };
    let port_ok = port.parse::<u16>().ok() == Some(record.port) && port == record.port.to_string();
    port_ok && (model_ok || script_ok)
}

fn verify_running_record(record: &RunRecord) -> Result<process_win::ProcessInfo, &'static str> {
    let info = process_win::info(record.pid).ok_or("missing")?;
    let expected_exe = if record.process_path.is_empty() { &record.llama_path } else { &record.process_path };
    let command_line = process_win::command_line(record.pid).ok_or("unverifiable")?;
    // PowerShell/cmd 启动器的实际映像可以是解释器；此时用命令行中的脚本路径核对。
    let launcher_interpreter = ["powershell.exe", "pwsh.exe", "cmd.exe"]
        .iter().any(|name| info.exe.file_name().map(|n| n.to_string_lossy().eq_ignore_ascii_case(name)).unwrap_or(false));
    let command_norm = normalize_path_key(Path::new(&command_line.to_ascii_lowercase()));
    let llama_norm = normalize_path_key(Path::new(&record.llama_path.to_ascii_lowercase()));
    let exe_ok = same_path(expected_exe, &info.exe) || same_path(&record.llama_path, &info.exe)
        || launcher_interpreter && command_norm.contains(&llama_norm);
    if !exe_ok {
        return Err("mismatch");
    }
    // PID 复用：新进程的创建时间会显著晚于玉衡记录。允许 5 秒时钟/文件时间误差，
    // 上界只用于识别“记录很旧、PID 却刚创建”，不限制重启后仍运行的旧进程。
    if info.created_unix + 5.0 < record.started_at || info.created_unix > record.started_at + 300.0 {
        return Err("mismatch");
    }
    if !record_identity_matches(record, &info.exe, &command_line) {
        return Err("mismatch");
    }
    Ok(info)
}

pub fn stop_record(runtime: &LocalRuntime, port: u16) -> Result<Json, ToolError> {
    let mut record = load_record(runtime, port).ok_or_else(|| {
        ToolError::new("not_managed", "没有该端口的玉衡运行记录；不会停止用户已有服务")
    })?;
    if !record.yuheng_started {
        return Err(ToolError::new("external_not_stopped", "该服务不是由玉衡启动，只支持接入，不支持由玉衡停止"));
    }
    if let Err(kind) = verify_running_record(&record) {
        mark_stale(runtime, &mut record);
        let code = match kind {
            "missing" => "stale_process",
            "unverifiable" => "identity_unverifiable",
            _ => "identity_mismatch",
        };
        return Err(ToolError::new(code, "PID 不存在，或进程路径/启动时间/命令行与运行记录不匹配/无法核验；已标记 stale，未终止任何同名进程"));
    }
    if !process_win::terminate_tree(record.pid) {
        return Err(ToolError::new("stop_failed", "终止进程失败；请查看系统进程状态和日志"));
    }
    let path = runtime.record_path(port);
    let _ = fs::remove_file(path);
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("stopped", Json::Bool(true));
    out.set("pid", Json::Num(record.pid as f64));
    out.set("port", Json::Num(port as f64));
    Ok(out)
}

fn spawn_llama(runtime: &LocalRuntime, opts: &LocalStartOptions, args: &[String]) -> Result<(Child, PathBuf), ToolError> {
    let log = runtime.log_path(opts.port);
    let file = ensure_log_file(&log)?;
    let stderr = file.try_clone().map_err(|e| ToolError::new("log_io", e.to_string()))?;
    let mut cmd = command_for(Path::new(&opts.llama_path));
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::from(file)).stderr(Stdio::from(stderr));
    configure_no_window(&mut cmd);
    let child = cmd.spawn().map_err(|e| {
        local_error("llama_spawn_failed", format!("启动 llama-server 失败: {e}"), &log, "检查 llama_path 是否可执行，以及系统是否安装 Vulkan 驱动。")
    })?;
    Ok((child, log))
}

pub fn start_service(runtime: &LocalRuntime, mut opts: LocalStartOptions) -> Result<StartOutcome, ToolError> {
    let log = runtime.log_path(opts.port);
    if !Path::new(&opts.model_path).is_file() {
        return Err(local_error("model_not_found", format!("模型文件不存在: {}", opts.model_path), &log, failure_suggestion("model_not_found")));
    }
    if !Path::new(&opts.llama_path).is_file() {
        return Err(local_error("llama_not_found", format!("llama-server 不存在: {}", opts.llama_path), &log, "检查 llama_path/YUHENG_LLAMA/PATH；不会扫描整盘。"));
    }
    let existing = inspect_service(opts.port, &opts.model_path);
    if existing.port_open {
        if existing.healthy && existing.compatible() && existing.model_match == Some(true) {
            return Ok(StartOutcome { reused: true, record: load_record(runtime, opts.port), log_path: log, warning: String::new(), flash_retry: false });
        }
        let code = if existing.compatible() && existing.model_match == Some(false) {
            "model_mismatch"
        } else if existing.compatible() && existing.model_match.is_none() {
            "model_unverified"
        } else {
            "port_conflict"
        };
        let suggestion = failure_suggestion(code);
        return Err(local_error(code, format!("端口 {} 已被占用或模型不匹配，未写入路由配置", opts.port), &log, suggestion));
    }

    if opts.context_window == 0 { opts.context_window = DEFAULT_CONTEXT; }
    if opts.device.trim().is_empty() { opts.device = "cpu".into(); }
    if opts.device.eq_ignore_ascii_case("cpu") { opts.gpu_layers = 0; }
    let help_flash = probe_flash_support(Path::new(&opts.llama_path));
    let mut flash = help_flash;
    let mut retried_flash = false;
    let mut flash_retry_mode = String::new();
    // 不能可靠保存 PID/参数时就不启动，避免产生无法停止的玉衡受管进程。
    fs::create_dir_all(runtime.run_dir()).map_err(|e| {
        local_error("record_write_failed", format!("创建运行记录目录失败: {e}"), &log, "检查 YUHENG_CONFIG_DIR/用户目录是否可写，或改用可写的便携配置目录。")
    })?;
    ensure_log_file(&log)?;

    loop {
        let args = build_arguments(&opts, flash);
        let started_at = now_ts();
        let (mut child, log_path) = spawn_llama(runtime, &opts, &args)?;
        let pid = child.id();
        let mut record = RunRecord {
            pid,
            port: opts.port,
            model_path: opts.model_path.clone(),
            llama_path: opts.llama_path.clone(),
            device: opts.device.clone(),
            started_at,
            args: args.clone(),
            yuheng_started: true,
            process_path: String::new(),
            flash_mode: format!("{flash:?}"),
            flash_retry_mode: flash_retry_mode.clone(),
            stale: false,
        };
        if let Err(error) = save_record(runtime, &record) {
            let _ = process_win::terminate_tree(pid);
            let _ = child.kill();
            let _ = child.wait();
            let mut details = Json::obj();
            details.set("log_path", Json::Str(log_path.display().to_string()));
            details.set("log_tail", Json::Str(read_log_tail(&log_path, 40)));
            details.set("suggestion", Json::Str("运行记录无法写入；已终止刚启动的进程。请修复用户/配置目录写权限后重试。".into()));
            return Err(ToolError::new("record_write_failed", format!("保存 PID 运行记录失败，已终止受管进程: {}", error.message)).with_details(details));
        }
        let deadline = Instant::now() + runtime.start_timeout;
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => {}
            }
            let inspection = inspect_service(opts.port, &opts.model_path);
            if inspection.healthy && inspection.compatible() && inspection.model_match == Some(true) {
                record.process_path = process_win::info(pid).map(|p| p.exe.display().to_string()).unwrap_or_default();
                if let Err(error) = save_record(runtime, &record) {
                    let _ = process_win::terminate_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = fs::remove_file(runtime.record_path(opts.port));
                    return Err(local_error("record_write_failed", format!("更新 PID 进程信息失败，已终止受管进程: {}", error.message), &log_path, "修复运行目录写权限后重试。"));
                }
                return Ok(StartOutcome { reused: false, record: Some(record), log_path, warning: String::new(), flash_retry: retried_flash });
            }
            if Instant::now() >= deadline {
                let _ = process_win::terminate_tree(pid);
                let _ = child.kill();
                let _ = child.wait();
                let _ = fs::remove_file(runtime.record_path(opts.port));
                return Err(local_error("health_timeout", "llama-server 进程仍在，但健康检查/模型识别在等待时间内未通过", &log_path, failure_suggestion("health_timeout")));
            }
            std::thread::sleep(Duration::from_millis(700));
        }
        let exit = child.wait();
        let _ = fs::remove_file(runtime.record_path(opts.port));
        let tail = read_log_tail(&log_path, 40);
        let last_class = classify_failure(&tail).unwrap_or("start_failed");
        let exit_code = exit.ok().and_then(|s| s.code());
        let last_line = tail.lines().last().unwrap_or("").trim();
        let last_message = if last_line.is_empty() {
            format!("llama-server 启动后提前退出（exit={exit_code:?}），日志无输出")
        } else {
            format!("exit={exit_code:?}: {last_line}")
        };
        let can_retry_flash = opts.flash_attention && last_class == "flash_unsupported" && !retried_flash;
        if can_retry_flash {
            if let Some(next) = next_flash_mode(flash) {
                flash_retry_mode = format!("{flash:?}->{next:?}");
                flash = next;
                retried_flash = true;
                continue;
            }
        }
        return Err(local_error(last_class, format!("llama-server 启动失败: {}", truncate_chars(&last_message, 300)), &log_path, failure_suggestion(last_class)));
    }
}

fn truncate_chars(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n { s.to_string() } else { chars[..n].iter().collect() }
}

pub fn status_json(runtime: &LocalRuntime, port: u16, expected_model: &str) -> Json {
    let inspection = inspect_service(port, expected_model);
    let record = load_record(runtime, port);
    let target_model_specified = !expected_model.trim().is_empty();
    let target_ok = inspection.healthy && inspection.compatible()
        && (!target_model_specified || inspection.model_match == Some(true));
    let mut o = Json::obj();
    o.set("port", Json::Num(port as f64));
    o.set("ok", Json::Bool(target_ok));
    o.set("running", Json::Bool(target_ok));
    o.set("port_open", Json::Bool(inspection.port_open));
    o.set("healthy", Json::Bool(inspection.healthy));
    o.set("compatible", Json::Bool(inspection.compatible()));
    o.set("managed", Json::Bool(record.as_ref().map(|r| r.yuheng_started).unwrap_or(false)));
    o.set("can_stop", Json::Bool(record.as_ref().map(|r| r.yuheng_started).unwrap_or(false)));
    o.set("external", Json::Bool(port_open(port) && record.is_none()));
    o.set("log_path", Json::Str(runtime.log_path(port).display().to_string()));
    o.set("models", Json::Arr(inspection.models.iter().cloned().map(Json::Str).collect()));
    match inspection.model_match {
        Some(v) => o.set("model_match", Json::Bool(v)),
        None => o.set("model_match", Json::Null),
    };
    o.set("match_basis", Json::Str(inspection.match_basis.clone()));
    if let Some(path) = inspection.model_path.as_ref() {
        o.set("actual_model_path", Json::Str(path.clone()));
    }
    if let Some(mut record) = record {
        let alive = verify_running_record(&record).is_ok();
        if !alive && !record.stale {
            // 只读状态也更新 stale 标记；不会终止进程。
            mark_stale(runtime, &mut record);
        }
        o.set("pid", Json::Num(record.pid as f64));
        o.set("stale", Json::Bool(record.stale || !alive));
        o.set("record", record_to_json(&record));
    } else {
        o.set("pid", Json::Null);
        o.set("stale", Json::Bool(false));
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_devices() -> Vec<GpuDevice> {
        parse_devices(
            "MESA: error: ID3D12DeviceFactory::CreateDevice failed\n\
             Vulkan0: AMD Radeon RX 7600M XT (8176 MiB, 7363 MiB free)\n\
             Vulkan1: AMD Radeon 780M (9075 MiB, 8621 MiB free)\n",
        )
    }

    #[test]
    fn parses_vulkan_devices_and_ignores_mesa_noise() {
        let devices = fixture_devices();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].id, "Vulkan0");
        assert_eq!(devices[0].name, "AMD Radeon RX 7600M XT");
        assert_eq!(devices[0].total_mib, 8176);
        assert_eq!(devices[0].free_mib, 7363);
        assert_eq!(devices[1].id, "Vulkan1");
        assert_eq!(devices[1].free_mib, 8621);
    }

    #[test]
    fn recommends_discrete_gpu_before_larger_integrated_free_memory() {
        let devices = fixture_devices();
        assert_eq!(recommend_device(&devices, "", 4096), "Vulkan0");
        assert_eq!(recommend_device(&devices, "Vulkan1", 4096), "Vulkan1");
        assert_eq!(recommend_device(&devices, "cpu", 4096), "cpu");
    }

    #[test]
    fn vulkan_and_cpu_arguments_follow_device_capabilities() {
        let opts = LocalStartOptions {
            llama_path: "llama-server.exe".into(),
            model_path: r"C:\models\q4.gguf".into(),
            port: 8090,
            device: "Vulkan0".into(),
            gpu_layers: 99,
            context_window: 8192,
            flash_attention: true,
        };
        let args = build_arguments(&opts, FlashSupport::On);
        for expected in [
            "-m",
            r"C:\models\q4.gguf",
            "--host",
            "127.0.0.1",
            "--port",
            "8090",
            "-ngl",
            "99",
            "--device",
            "Vulkan0",
            "-c",
            "8192",
            "--jinja",
            "-fa",
            "on",
        ] {
            assert!(args.iter().any(|x| x == expected), "缺少参数 {expected}: {args:?}");
        }

        let mut cpu = opts.clone();
        cpu.device = "cpu".into();
        cpu.gpu_layers = 0;
        let cpu_args = build_arguments(&cpu, FlashSupport::On);
        assert!(cpu_args.windows(2).any(|w| w == ["-ngl", "0"]));
        assert!(!cpu_args.iter().any(|x| x == "--device"));

        let legacy = build_arguments(&opts, FlashSupport::Bare);
        assert!(legacy.iter().any(|x| x == "-fa"));
        assert!(!legacy.iter().any(|x| x == "on"));
        let unsupported = build_arguments(&opts, FlashSupport::Unsupported);
        assert!(!unsupported.iter().any(|x| x == "-fa"));
    }

    #[test]
    fn explicit_llama_directory_and_saved_path_are_discovered_without_d_drive() {
        let runtime = LocalRuntime::new(temp_dir("discover"));
        let saved_dir = runtime.user_dir().join("saved-llama");
        fs::create_dir_all(saved_dir.join("build").join("bin")).unwrap();
        let exe = saved_dir.join("build").join("bin").join("llama-server.exe");
        fs::write(&exe, b"fake").unwrap();
        let found = discover_llama(Some(saved_dir.to_string_lossy().as_ref()), &[], None).unwrap();
        assert_eq!(normalize_path_key(&found), normalize_path_key(&exe));
        let found = discover_llama(None, &[exe.display().to_string()], None).unwrap();
        assert_eq!(normalize_path_key(&found), normalize_path_key(&exe));
        let _ = fs::remove_dir_all(runtime.user_dir());
    }

    #[test]
    fn model_name_is_file_stem_and_parent_is_group() {
        let p = Path::new(r"D:\models\Qwen3-4B\Qwen3-4B-Q4_K_M.gguf");
        assert_eq!(model_display_name(p), "Qwen3-4B-Q4_K_M");
        assert_eq!(model_group(p), "Qwen3-4B");
    }

    #[test]
    fn pid_record_matches_exact_port_model_and_executable() {
        let record = RunRecord {
            pid: 4242,
            port: 8090,
            model_path: r"C:\models\q4.gguf".into(),
            llama_path: r"C:\llama\llama-server.exe".into(),
            yuheng_started: true,
            ..RunRecord::default()
        };
        assert!(record_identity_matches(
            &record,
            Path::new(r"C:\llama\llama-server.exe"),
            r#"C:\llama\llama-server.exe -m C:\models\q4.gguf --port 8090"#
        ));
        assert!(!record_identity_matches(
            &record,
            Path::new(r"C:\llama\llama-server.exe"),
            r#"C:\llama\llama-server.exe -m C:\models\other.gguf --port 8090"#
        ));
        assert!(!record_identity_matches(
            &record,
            Path::new(r"C:\llama\llama-server.exe"),
            r#"C:\llama\llama-server.exe -m C:\models\q4.gguf --port 8080"#
        ));
        assert!(!record_identity_matches(
            &record,
            Path::new(r"C:\other\llama-server.exe"),
            r#"C:\other\llama-server.exe -m C:\models\q4.gguf --port 8090"#
        ));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-local-{tag}-{}-{}",
            std::process::id(),
            yuheng_daemon::security::random_token_hex()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn wp2r_plain_http_service_is_not_reported_as_running_target() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = "<html>ordinary app</html>";
                let _ = stream.write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                ).as_bytes());
            }
        });
        let runtime = LocalRuntime::new(temp_dir("plain-http-status"));
        let status = status_json(&runtime, port, "expected.gguf");
        assert_eq!(status.get("port_open").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(status.get("running").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(status.get("ok").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(status.get("compatible").and_then(|x| x.as_bool()), Some(false));
        let _ = fs::remove_dir_all(runtime.user_dir());
        handle.join().unwrap();
    }

    #[test]
    fn occupied_non_llama_port_is_conflict_and_never_reused() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            // 第一次显式检查 + start_service 内再次检查，保持端口占用到测试结束。
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = "<html>not llama</html>";
                let _ = stream.write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body
                ).as_bytes());
            }
        });
        let inspection = inspect_service(port, "any-model");
        assert!(inspection.port_open);
        assert!(!inspection.compatible());
        assert!(!inspection.healthy);
        let runtime = LocalRuntime::new(temp_dir("port-conflict"));
        let model = runtime.user_dir().join("model.gguf");
        fs::write(&model, b"fake gguf").unwrap();
        let llama = runtime.user_dir().join("llama-server.exe");
        fs::write(&llama, b"not executable").unwrap();
        let err = start_service(&runtime, LocalStartOptions {
            llama_path: llama.display().to_string(),
            model_path: model.display().to_string(),
            port,
            ..LocalStartOptions::default()
        }).unwrap_err();
        assert_eq!(err.code, "port_conflict");
        assert!(err.details.is_some());
        handle.join().unwrap();
        let _ = fs::remove_dir_all(runtime.user_dir());
    }

    #[test]
    fn external_record_is_never_stopped_and_stale_pid_is_not_killed() {
        let runtime = LocalRuntime::new(temp_dir("stop-guard"));
        fs::create_dir_all(runtime.run_dir()).unwrap();
        let external = RunRecord {
            pid: std::process::id(),
            port: 18081,
            llama_path: std::env::current_exe().unwrap().display().to_string(),
            yuheng_started: false,
            ..RunRecord::default()
        };
        fs::write(runtime.record_path(external.port), record_to_json(&external).to_pretty()).unwrap();
        let err = stop_record(&runtime, external.port).unwrap_err();
        assert_eq!(err.code, "external_not_stopped");

        let stale = RunRecord {
            pid: u32::MAX - 7,
            port: 18082,
            llama_path: "C:\\llama\\llama-server.exe".into(),
            started_at: now_ts(),
            yuheng_started: true,
            ..RunRecord::default()
        };
        fs::write(runtime.record_path(stale.port), record_to_json(&stale).to_pretty()).unwrap();
        let err = stop_record(&runtime, stale.port).unwrap_err();
        assert!(matches!(err.code, "stale_process" | "identity_mismatch"));
        assert!(load_record(&runtime, stale.port).unwrap().stale);
        let _ = fs::remove_dir_all(runtime.user_dir());
    }

    #[test]
    fn fake_llama_is_healthy_model_matched_logged_and_restart_record_is_readable() {
        // 仅 Windows 用 .cmd 启动器；其他平台用 shell 脚本。测试不加载模型。
        let runtime = LocalRuntime::new(temp_dir("fake-start"));
        let model = runtime.user_dir().join("same-q4.gguf");
        fs::write(&model, b"fake gguf").unwrap();
        let port = free_port();
        let script = if cfg!(windows) {
            let path = fake_server_script(&runtime, port);
            path
        } else {
            PathBuf::from("/bin/true")
        };
        if !cfg!(windows) { return; }
        let opts = LocalStartOptions {
            llama_path: script.display().to_string(),
            model_path: model.display().to_string(),
            port,
            device: "Vulkan0".into(),
            gpu_layers: 99,
            context_window: 8192,
            flash_attention: true,
        };
        let outcome = start_service(&runtime, opts).unwrap();
        assert!(!outcome.reused);
        let record = outcome.record.unwrap();
        assert!(record.yuheng_started);
        assert!(record.pid > 0);
        let saved = load_record(&runtime, port).unwrap();
        assert_eq!(saved.pid, record.pid);
        assert_eq!(saved.port, port);
        assert!(runtime.log_path(port).is_file());
        let expected_path = runtime.user_dir().join("same-q4.gguf");
        let status = status_json(&runtime, port, &expected_path.display().to_string());
        assert_eq!(status.get("model_match").and_then(|x| x.as_bool()), Some(true));
        stop_record(&runtime, port).unwrap();
        assert!(load_record(&runtime, port).is_none());
        let _ = fs::remove_dir_all(runtime.user_dir());
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    fn fake_server_script(runtime: &LocalRuntime, port: u16) -> PathBuf {
        let path = runtime.user_dir().join("fake-llama.ps1");
        let script = r#"param([int]$Port, [string]$ModelAlias)
$listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $Port)
$listener.Start()
Write-Output "fake llama listening $Port"
while ($true) {
  $client = $listener.AcceptTcpClient()
  $stream = $client.GetStream()
  $reader = New-Object System.IO.StreamReader($stream)
  $line = $reader.ReadLine()
  while (($header = $reader.ReadLine()) -ne "") { if ($null -eq $header) { break } }
  $path = "/"
  if ($line -match "^GET (\S+)") { $path = $Matches[1] }
  $body = "{}"
  if ($path.StartsWith("/health")) { $body = '{"status":"ok"}' }
  elseif ($path.StartsWith("/props")) { $body = '{"model_path":"same-q4.gguf","model_alias":"same-q4"}' }
  elseif ($path.StartsWith("/v1/models")) { $body = '{"object":"list","data":[{"id":"same-q4"}]}' }
  $bytes = [System.Text.Encoding]::UTF8.GetBytes($body)
  $head = "HTTP/1.1 200 OK`r`nContent-Type: application/json`r`nContent-Length: $($bytes.Length)`r`nConnection: close`r`n`r`n"
  $headBytes = [System.Text.Encoding]::ASCII.GetBytes($head)
  $stream.Write($headBytes, 0, $headBytes.Length)
  $stream.Write($bytes, 0, $bytes.Length)
  $stream.Close()
  $client.Close()
}
"#;
        // 能力探测必须立即退出；正式启动参数里有模型路径和端口。
        let script = script.replace(
            "param([int]$Port, [string]$ModelAlias)",
            &format!("param([int]$Port = {port}, [string]$ModelAlias = 'same-q4', [Parameter(ValueFromRemainingArguments=$true)][string[]]$Rest)\nif ($Rest -contains '--help') {{ '-fa, --flash-attn [on, off]'; exit 0 }}\nif ($Rest -contains '--list-devices') {{ 'Vulkan0: AMD Radeon RX 7600M XT (8176 MiB, 7363 MiB free)'; exit 0 }}")
        );
        let model_path = runtime.user_dir().join("same-q4.gguf");
        let script = script.replace("same-q4.gguf", &model_path.display().to_string().replace('\\', "\\\\"));
        fs::write(&path, script).unwrap();
        path
    }

    #[test]
    fn wp2r_model_identity_prefers_full_path_and_normalizes_windows_forms() {
        let runtime = LocalRuntime::new(temp_dir("model-identity"));
        let expected = runtime.user_dir().join("models").join("Qwen").join("same-q4.gguf");
        let other = runtime.user_dir().join("models").join("Other").join("same-q4.gguf");
        let verbatim = format!(r"\\?\{}", expected.display().to_string().replace('/', "\\").to_ascii_uppercase());
        let ids = vec!["same-q4".to_string()];

        let same = compare_model_identity(&expected.display().to_string(), Some(&verbatim), &ids, false);
        assert_eq!(same.matched, Some(true));
        assert_eq!(same.basis, "path");
        let different = compare_model_identity(&expected.display().to_string(), Some(&other.display().to_string()), &ids, false);
        assert_eq!(different.matched, Some(false), "同名不同目录不能因 alias 相同而匹配");
        assert_eq!(different.basis, "path");

        // 严格模式：期望完整路径但服务不提供路径时不能凭同名文件冒充，必须 unknown。
        let fallback = compare_model_identity(&expected.display().to_string(), None, &ids, false);
        assert_eq!(fallback.matched, None);
        assert_eq!(fallback.basis, "path_unverified");
        // 显式允许按 ID 兜底时才比较模型 ID / 文件主干。
        let relaxed = compare_model_identity(&expected.display().to_string(), None, &ids, true);
        assert_eq!(relaxed.matched, Some(true));
        assert_eq!(relaxed.basis, "id");
        let unknown = compare_model_identity(&expected.display().to_string(), None, &["other-q4".into()], true);
        assert_eq!(unknown.matched, Some(false));
        assert!(matches!(unknown.basis, "id" | "filename"));
        let unspecified = compare_model_identity("", Some(&expected.display().to_string()), &ids, false);
        assert_eq!(unspecified.matched, None);
        assert_eq!(unspecified.basis, "none");
        let _ = fs::remove_dir_all(runtime.user_dir());
    }

    #[test]
    fn wp2s_alias_expected_uses_alias_id_but_path_expected_requires_path() {
        let ids = vec!["qwen2.5-coder-3b-instruct-q4".to_string()];
        let alias = compare_model_identity("qwen2.5-coder", Some("qwen2.5-coder"), &ids, false);
        assert_eq!(alias.matched, Some(true));
        assert_eq!(alias.basis, "alias");

        let alias_file = compare_model_identity("qwen2.5-coder", None, &["qwen2.5-coder".into()], false);
        assert_eq!(alias_file.matched, Some(true));
        assert!(matches!(alias_file.basis, "id" | "filename" | "alias"));

        // 期望完整路径，但服务只给 alias/id：必须 unknown，不能拿 filename 冒充 path。
        let strict = compare_model_identity(r"C:\models\qwen2.5-coder.gguf", None, &ids, false);
        assert_eq!(strict.matched, None);
        assert_eq!(strict.basis, "path_unverified");

        let relaxed = compare_model_identity(
            r"C:\models\qwen2.5-coder.gguf",
            None,
            &ids,
            true,
        );
        assert_eq!(relaxed.matched, Some(false), "ID 不匹配时仍应明确拒绝");
        assert_eq!(relaxed.basis, "id");
        let relaxed_same = compare_model_identity(
            r"C:\models\qwen2.5-coder.gguf",
            None,
            &["qwen2.5-coder".into()],
            true,
        );
        assert_eq!(relaxed_same.matched, Some(true));
        assert_eq!(relaxed_same.basis, "id");
    }

    #[test]
    fn wp2r_identity_argv_uses_exact_model_path_and_port_arguments() {
        let record = RunRecord {
            pid: 4242,
            port: 8090,
            model_path: r"C:\models\same-q4.gguf".into(),
            llama_path: r"C:\llama\llama-server.exe".into(),
            yuheng_started: true,
            ..RunRecord::default()
        };
        let exe = Path::new(r"C:\llama\llama-server.exe");
        assert!(record_identity_matches(&record, exe, r#"llama-server.exe -m "C:\models\same-q4.gguf" --port 8090"#));
        assert!(record_identity_matches(&record, exe, r#"llama-server.exe --model=C:\models\same-q4.gguf --port=8090"#));
        assert!(!record_identity_matches(&record, exe, r#"llama-server.exe -m C:\models\same-q4.gguf.pending --port 8090"#));
        assert!(!record_identity_matches(&record, exe, r#"llama-server.exe -m C:\models\same-q4.gguf --port 80901"#));
        assert!(!record_identity_matches(&record, exe, r#"llama-server.exe -m C:\models\same-q4.gguf --port=18090"#));
        assert!(!record_identity_matches(&record, exe, r#"llama-server.exe -m C:\models\same-q4.gguf --port"#));
    }

    #[test]
    fn wp2r_flash_retry_moves_to_distinct_mode_and_eventually_omits_flag() {
        assert_eq!(next_flash_mode(FlashSupport::On), Some(FlashSupport::Bare));
        assert_eq!(next_flash_mode(FlashSupport::Bare), Some(FlashSupport::Unsupported));
        assert_eq!(next_flash_mode(FlashSupport::Unsupported), None);
        let opts = LocalStartOptions::default();
        let args = build_arguments(&opts, FlashSupport::Unsupported);
        assert!(!args.iter().any(|x| x == "-fa" || x == "--flash-attn"));
    }

    #[test]
    fn wp2s_early_missing_paths_have_stable_structured_log_details() {
        let runtime = LocalRuntime::new(temp_dir("early-errors"));
        let err = start_service(&runtime, LocalStartOptions {
            llama_path: runtime.user_dir().join("missing-llama.exe").display().to_string(),
            model_path: runtime.user_dir().join("missing-model.gguf").display().to_string(),
            port: free_port(),
            ..LocalStartOptions::default()
        }).unwrap_err();
        assert_eq!(err.code, "model_not_found");
        let d = err.details.as_ref().unwrap();
        assert!(d.get("log_path").and_then(|x| x.as_str()).is_some());
        assert_eq!(d.get("log_tail").and_then(|x| x.as_str()), Some(""));
        assert!(d.get("suggestion").and_then(|x| x.as_str()).is_some());

        let existing_model = runtime.user_dir().join("model.gguf");
        fs::write(&existing_model, b"fake").unwrap();
        let err = start_service(&runtime, LocalStartOptions {
            llama_path: runtime.user_dir().join("missing-llama.exe").display().to_string(),
            model_path: existing_model.display().to_string(),
            port: free_port(),
            ..LocalStartOptions::default()
        }).unwrap_err();
        assert_eq!(err.code, "llama_not_found");
        assert!(err.details.as_ref().unwrap().get("log_path").is_some());
        let _ = fs::remove_dir_all(runtime.user_dir());
    }

    #[test]
    fn wp2r_record_directory_failure_happens_before_spawn_and_has_log_details() {
        let runtime = LocalRuntime::new(temp_dir("record-failure"));
        fs::create_dir_all(runtime.user_dir()).unwrap();
        // run 路径是普通文件：日志目录可建，但运行记录目录不可建。
        fs::write(runtime.run_dir(), b"blocked").unwrap();
        let model = runtime.user_dir().join("model.gguf");
        let llama = runtime.user_dir().join("llama-server.exe");
        fs::write(&model, b"fake").unwrap();
        fs::write(&llama, b"fake").unwrap();
        let err = start_service(&runtime, LocalStartOptions {
            llama_path: llama.display().to_string(),
            model_path: model.display().to_string(),
            port: free_port(),
            ..LocalStartOptions::default()
        }).unwrap_err();
        assert_eq!(err.code, "record_write_failed");
        let details = err.details.expect("应返回结构化诊断");
        assert!(details.get("log_path").and_then(|x| x.as_str()).is_some());
        assert!(details.get("suggestion").and_then(|x| x.as_str()).is_some());
        let _ = fs::remove_dir_all(runtime.user_dir());
    }

    #[test]
    fn log_errors_are_classified_instead_of_all_timeout() {
        assert_eq!(classify_failure("error loading model: No such file"), Some("model_not_found"));
        assert_eq!(classify_failure("VK_ERROR_OUT_OF_DEVICE_MEMORY"), Some("out_of_memory"));
        assert_eq!(classify_failure("bind: Address already in use"), Some("port_conflict"));
        assert_eq!(classify_failure("Invalid device Vulkan9"), Some("device_unsupported"));
        assert_eq!(classify_failure("unknown option: --flash-attn"), Some("flash_unsupported"));
        assert_eq!(classify_failure("some unrelated crash"), None);
    }
}
