//! 语音输入与语音讨论（PC-33）：上传/录音 → STT 转写（带时间戳）→ LLM 纪要 + opinion.card 选项 → 选择落盘。
//!
//! 约定：
//! - 音频落 `<root>/.yuheng/voice/<id>.<ext>`（≤5 分钟 / ≤20MB），可单独删除或 purge；
//! - STT 适配器：本地 whisper.cpp sidecar 默认（`YUHENG_WHISPER_BIN` / `tools/whisper/` 自动找），
//!   云端需显式同意并先在本地写同意记录（不先记同意就不发请求）；
//! - 无 STT 引擎时返回结构化引导（不静默失败）；无模型时只回转写、不假装总结；
//! - 选择后：决定记录写 `.yuheng/decisions/`，非「不做」选项再建一条任务 `.yuheng/tasks/`。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::tools::ToolError;

pub const MAX_AUDIO_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_AUDIO_SECONDS: f64 = 300.0;
const ALLOWED_EXT: &[&str] = &["wav", "mp3", "m4a", "ogg", "webm", "opus", "flac", "mp4", "aac"];

static SEQ: AtomicU64 = AtomicU64::new(1);

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> &'a str {
    args.get(key).map(|s| s.as_str()).unwrap_or("")
}

fn flag(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        arg(args, key).trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn s<'a>(v: &'a Json, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

fn safe_id(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect()
}

fn gen_id() -> String {
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("v{}_{}", ms % 1_000_000_000, seq)
}

fn write_json(path: &Path, v: &Json) -> Result<(), ToolError> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| err("io", format!("建目录失败: {}", e)))?;
    }
    fs::write(path, v.to_pretty()).map_err(|e| err("io", format!("写文件失败 {}: {}", path.display(), e)))
}

fn read_json(path: &Path) -> Option<Json> {
    let txt = fs::read_to_string(path).ok()?;
    json::parse(txt.trim_start_matches('\u{feff}')).ok()
}

/* ------------------------------ 存储 ------------------------------ */

pub fn voice_dir(root: &Path) -> PathBuf {
    root.join(".yuheng").join("voice")
}

fn meta_path(root: &Path, id: &str) -> PathBuf {
    voice_dir(root).join(format!("{}.json", safe_id(id)))
}

fn card_path(root: &Path, id: &str) -> PathBuf {
    voice_dir(root).join(format!("{}.card.json", safe_id(id)))
}

fn audio_path(root: &Path, meta: &Json) -> PathBuf {
    let f = s(meta, "audio_file").to_string();
    voice_dir(root).join(f)
}

fn load_meta(root: &Path, id: &str) -> Result<Json, ToolError> {
    read_json(&meta_path(root, id)).ok_or_else(|| err("not_found", format!("没有这条语音记录：{}", id)))
}

fn save_meta(root: &Path, meta: &Json) -> Result<(), ToolError> {
    write_json(&meta_path(root, s(meta, "id")), meta)
}

fn ext_of(filename: &str) -> String {
    Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let table: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let clean: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    let mut res = Vec::new();
    let mut i = 0;
    while i + 4 <= clean.len() {
        let mut vals = [0u8; 4];
        let mut pad = 0;
        for k in 0..4 {
            let ch = clean[i + k];
            if ch == '=' {
                pad += 1;
                vals[k] = 0;
            } else {
                vals[k] = table.iter().position(|&t| t == ch as u8)? as u8;
            }
        }
        let triple = ((vals[0] as u32) << 18)
            | ((vals[1] as u32) << 12)
            | ((vals[2] as u32) << 6)
            | (vals[3] as u32);
        res.push(((triple >> 16) & 0xFF) as u8);
        if pad < 2 {
            res.push(((triple >> 8) & 0xFF) as u8);
        }
        if pad < 1 {
            res.push((triple & 0xFF) as u8);
        }
        i += 4;
    }
    Some(res)
}

/// 写一条音频（base64 来自浏览器录音/文件上传）。校验 20MB / 5 分钟（客户端给的时长）。
pub fn upload_bytes(
    root: &Path,
    filename: &str,
    bytes: &[u8],
    duration_s: f64,
    mime: &str,
) -> Result<Json, ToolError> {
    let ext = ext_of(filename);
    if !ALLOWED_EXT.contains(&ext.as_str()) {
        return Err(err(
            "usage",
            format!("不支持的音频格式 .{}（支持 {}）", ext, ALLOWED_EXT.join(" / ")),
        ));
    }
    if bytes.is_empty() {
        return Err(err("usage", "音频内容为空"));
    }
    if bytes.len() > MAX_AUDIO_BYTES {
        return Err(err(
            "too_large",
            format!(
                "音频 {:.1}MB 超过 20MB 上限",
                bytes.len() as f64 / 1048576.0
            ),
        ));
    }
    if duration_s > MAX_AUDIO_SECONDS {
        return Err(err(
            "too_long",
            format!("音频 {:.0} 秒超过 5 分钟（300 秒）上限", duration_s),
        ));
    }
    let id = gen_id();
    let dir = voice_dir(root);
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建 voice 目录失败: {}", e)))?;
    let audio_file = format!("{}.{}", id, ext);
    fs::write(dir.join(&audio_file), bytes).map_err(|e| err("io", format!("写音频失败: {}", e)))?;
    let mut meta = Json::obj();
    meta.set("schema", Json::Str("voice.item@1".into()));
    meta.set("id", Json::Str(id.clone()));
    meta.set("filename", Json::Str(filename.to_string()));
    meta.set("ext", Json::Str(ext.clone()));
    meta.set("mime", Json::Str(mime.to_string()));
    meta.set("bytes", Json::Num(bytes.len() as f64));
    meta.set("duration_s", Json::Num(duration_s));
    meta.set("audio_file", Json::Str(audio_file.clone()));
    meta.set("audio_deleted", Json::Bool(false));
    meta.set("created_at", Json::Num(now_ts()));
    meta.set("consent", Json::Null);
    meta.set("transcript", Json::Null);
    meta.set("summary", Json::Null);
    meta.set("choice", Json::Null);
    save_meta(root, &meta)?;
    crate::audit::log(
        root,
        "voice.upload",
        &[
            ("voice_id", Json::Str(id.clone())),
            ("bytes", Json::Num(bytes.len() as f64)),
            ("duration_s", Json::Num(duration_s)),
            ("format", Json::Str(ext)),
        ],
    );
    Ok(meta)
}

/// `voice.upload` 工具入口：args `filename` / `data`(base64) / `duration_s` / `mime`。
pub fn tool_upload(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let filename = arg(args, "filename").trim();
    let filename = if filename.is_empty() { "recording.webm" } else { filename };
    let data = arg(args, "data");
    if data.trim().is_empty() {
        return Err(err("usage", "缺少 data（音频 base64）"));
    }
    let bytes = b64_decode(data).ok_or_else(|| err("usage", "音频 base64 解码失败"))?;
    let duration_s = arg(args, "duration_s").trim().parse::<f64>().unwrap_or(0.0).max(0.0);
    let mime = arg(args, "mime");
    upload_bytes(root, filename, &bytes, duration_s, mime)
}

/* ------------------------------ STT ------------------------------ */

fn which_on_path(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for n in names {
            let p = dir.join(n);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// 找本地 whisper.cpp sidecar：环境变量 → 项目 tools/whisper* → PATH。
fn find_whisper_bin(root: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("YUHENG_WHISPER_BIN") {
        let p = p.trim();
        if !p.is_empty() {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
            let rel = root.join(pb);
            if rel.is_file() {
                return Some(rel);
            }
        }
    }
    let names: Vec<&str> = if cfg!(windows) {
        vec!["whisper-cli.exe", "whisper.exe"]
    } else {
        vec!["whisper-cli", "whisper"]
    };
    for sub in [
        "tools/whisper/whisper-cli.exe",
        "tools/whisper/main.exe",
        "tools/whisper.cpp/whisper-cli.exe",
        "tools/whisper.cpp/build/bin/Release/whisper-cli.exe",
        "tools/whisper.cpp/build/bin/whisper-cli",
    ] {
        let p = root.join(sub);
        if p.is_file() {
            return Some(p);
        }
    }
    which_on_path(&names)
}

fn find_whisper_model(root: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("YUHENG_WHISPER_MODEL") {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(pb);
        }
        let rel = root.join(pb);
        if rel.is_file() {
            return Some(rel);
        }
    }
    for dir in ["tools/whisper", "tools/whisper/models", "tools/whisper.cpp/models"] {
        let d = root.join(dir);
        if let Ok(rd) = fs::read_dir(&d) {
            let mut bins: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .map(|n| {
                            let n = n.to_string_lossy().to_ascii_lowercase();
                            n.starts_with("ggml-") && n.ends_with(".bin")
                        })
                        .unwrap_or(false)
                })
                .collect();
            bins.sort();
            if let Some(p) = bins.into_iter().next() {
                return Some(p);
            }
        }
    }
    None
}

fn stt_guide() -> Json {
    let mut steps = Vec::new();
    steps.push(Json::Str("1. 下载 whisper.cpp 的 Windows 可执行包（whisper-cli.exe）并解压到 <项目根>/tools/whisper/".into()));
    steps.push(Json::Str("2. 下载模型（如 ggml-small.bin 或 ggml-base.bin）放到 <项目根>/tools/whisper/models/".into()));
    steps.push(Json::Str("3. 也可用环境变量 YUHENG_WHISPER_BIN / YUHENG_WHISPER_MODEL 指定完整路径".into()));
    steps.push(Json::Str("4. 重新点击「开始转写」；未安装前不会上传到任何云端，也不会静默失败".into()));
    let mut g = Json::obj();
    g.set("title", Json::Str("未找到本地语音识别引擎（whisper.cpp sidecar）".into()));
    g.set("steps", Json::Arr(steps));
    g.set("source", Json::Str("https://github.com/ggerganov/whisper.cpp/releases".into()));
    g.set("env", Json::Arr(vec![
        Json::Str("YUHENG_WHISPER_BIN".into()),
        Json::Str("YUHENG_WHISPER_MODEL".into()),
    ]));
    g
}

fn parse_ts(v: &Json) -> f64 {
    if let Some(n) = v.as_f64() {
        return n;
    }
    // whisper.cpp 时间戳：00:00:01,500 或 00:01:02.3
    if let Some(t) = v.as_str() {
        let t = t.replace(',', ".");
        let parts: Vec<&str> = t.split(':').collect();
        let mut sec = 0.0f64;
        for p in parts {
            sec = sec * 60.0 + p.trim().parse::<f64>().unwrap_or(0.0);
        }
        return sec;
    }
    0.0
}

/// 解析 whisper.cpp `-oj` 输出：兼容新格式 `transcription[].{timestamps:{from,to},text}` 与旧格式 `segments[].{start,end,text}`。
pub fn parse_whisper_json(v: &Json) -> (String, Vec<Json>) {
    let mut segs: Vec<Json> = Vec::new();
    if let Some(arr) = v.get("transcription").and_then(|x| x.as_arr()) {
        for item in arr {
            let text = s(item, "text").trim().to_string();
            if text.is_empty() {
                continue;
            }
            let off = item.get("offsets");
            let (start, end) = if let Some(o) = off {
                (
                    o.get("from").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1000.0,
                    o.get("to").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1000.0,
                )
            } else if let Some(ts) = item.get("timestamps") {
                (
                    parse_ts(ts.get("from").unwrap_or(&Json::Null)),
                    parse_ts(ts.get("to").unwrap_or(&Json::Null)),
                )
            } else {
                (0.0, 0.0)
            };
            let mut sgm = Json::obj();
            sgm.set("start", Json::Num((start * 100.0).round() / 100.0));
            sgm.set("end", Json::Num((end * 100.0).round() / 100.0));
            sgm.set("text", Json::Str(text));
            segs.push(sgm);
        }
    } else if let Some(arr) = v.get("segments").and_then(|x| x.as_arr()) {
        for item in arr {
            let text = s(item, "text").trim().to_string();
            if text.is_empty() {
                continue;
            }
            let mut sgm = Json::obj();
            sgm.set("start", Json::Num(parse_ts(item.get("start").unwrap_or(&Json::Null))));
            sgm.set("end", Json::Num(parse_ts(item.get("end").unwrap_or(&Json::Null))));
            sgm.set("text", Json::Str(text));
            segs.push(sgm);
        }
    }
    let mut text = s(v, "text").trim().to_string();
    if text.is_empty() {
        text = segs
            .iter()
            .map(|x| s(x, "text").to_string())
            .collect::<Vec<_>>()
            .join(" ");
    }
    (text, segs)
}

fn run_whisper_local(root: &Path, audio: &Path, lang: &str) -> Result<Json, ToolError> {
    let bin = find_whisper_bin(root);
    let model = find_whisper_model(root);
    let (bin, model) = match (bin, model) {
        (Some(b), Some(m)) => (b, m),
        _ => {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(false));
            o.set("code", Json::Str("stt_unavailable".into()));
            o.set("message", Json::Str("未找到本地 whisper.cpp 引擎或模型".into()));
            o.set("guide", stt_guide());
            return Ok(o);
        }
    };
    let out_dir = std::env::temp_dir().join(format!("yuheng-whisper-{}", gen_id()));
    let _ = fs::create_dir_all(&out_dir);
    let of_prefix = out_dir.join("out");
    let mut cmd: Command;
    let ext = bin.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "py" {
        cmd = Command::new("python");
        cmd.arg(&bin);
    } else if ext == "cmd" || ext == "bat" {
        cmd = Command::new("cmd");
        cmd.arg("/C").arg(&bin);
    } else {
        cmd = Command::new(&bin);
    }
    cmd.arg("-m")
        .arg(&model)
        .arg("-f")
        .arg(audio)
        .arg("-oj")
        .arg("-of")
        .arg(&of_prefix)
        .arg("-l")
        .arg(if lang.is_empty() { "auto" } else { lang })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| {
        let _ = fs::remove_dir_all(&out_dir);
        err("stt_failed", format!("启动 whisper 失败 {}: {}", bin.display(), e))
    })?;
    let json_path = of_prefix.with_extension("json");
    let parsed = read_json(&json_path);
    let _ = fs::remove_dir_all(&out_dir);
    match parsed {
        Some(v) => {
            let (text, segs) = parse_whisper_json(&v);
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("engine", Json::Str("local".into()));
            o.set("model", Json::Str(model.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default()));
            o.set("text", Json::Str(text));
            o.set("segments", Json::Arr(segs));
            Ok(o)
        }
        None => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let tail: String = stderr.chars().rev().take(600).collect::<String>().chars().rev().collect();
            Err(err(
                "stt_failed",
                format!(
                    "whisper.cpp 未产出 JSON（退出码 {:?}）：{}",
                    out.status.code(),
                    tail.trim()
                ),
            ))
        }
    }
}

fn cloud_cfg(root: &Path) -> Option<(String, String, String)> {
    let v = read_json(&root.join("config").join("voice.json"))
        .or_else(|| read_json(&root.join(".yuheng").join("voice.json")))?;
    let c = v.get("cloud")?;
    let base = s(c, "base_url").trim().trim_end_matches('/').to_string();
    let key = s(c, "api_key").trim().to_string();
    let model = s(c, "model").trim().to_string();
    if base.is_empty() || model.is_empty() {
        return None;
    }
    Some((base, key, model))
}

fn run_cloud(root: &Path, audio: &Path) -> Result<Json, ToolError> {
    let (base, key, model) = match cloud_cfg(root) {
        Some(c) => c,
        None => {
            let mut o = Json::obj();
            o.set("ok", Json::Bool(false));
            o.set("code", Json::Str("stt_unavailable".into()));
            o.set("message", Json::Str("已记录云端同意，但未配置云端 STT（config/voice.json 的 cloud.base_url / api_key / model）".into()));
            return Ok(o);
        }
    };
    let url = format!("{}/audio/transcriptions", base);
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "--max-time", "120", "-X", "POST", &url, "-H"])
        .arg(format!("Authorization: Bearer {}", key))
        .arg("-F")
        .arg(format!("file=@{}", audio.display()))
        .arg("-F")
        .arg(format!("model={}", model))
        .arg("-F")
        .arg("response_format=verbose_json");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| err("stt_failed", format!("调用云端 STT 失败: {}", e)))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let v = json::parse(text.trim()).map_err(|e| {
        err(
            "stt_failed",
            format!("云端 STT 返回不是 JSON（{}）：{}", e, text.chars().take(200).collect::<String>()),
        )
    })?;
    let (plain, segs) = parse_whisper_json(&v);
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("engine", Json::Str("cloud".into()));
    o.set("model", Json::Str(model));
    o.set("text", Json::Str(plain));
    o.set("segments", Json::Arr(segs));
    Ok(o)
}

/// `voice.transcribe`：转写一条音频（默认本地 sidecar；云端需显式同意并写同意记录）。
pub fn transcribe(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = arg(args, "id").trim().to_string();
    if id.is_empty() {
        return Err(err("usage", "缺少 id"));
    }
    let mut meta = load_meta(root, &id)?;
    if meta.get("audio_deleted").and_then(|x| x.as_bool()) == Some(true) {
        return Err(err("gone", "这条语音的音频已被删除，无法再转写"));
    }
    let audio = audio_path(root, &meta);
    if !audio.is_file() {
        return Err(err("gone", format!("音频文件不存在：{}", audio.display())));
    }
    let engine = arg(args, "engine").trim().to_ascii_lowercase();
    let engine = if engine.is_empty() { "local".to_string() } else { engine };
    let mut consent_note: Option<String> = None;
    if engine == "cloud" {
        // 云端转写：必须显式同意，并先落同意记录再发请求
        let already = meta
            .get("consent")
            .and_then(|c| c.get("granted"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        if !already {
            if !flag(args, "consent") {
                return Err(err(
                    "consent_required",
                    "云端转写需要显式同意：请先勾选「同意将音频发送到已配置的云端 STT」或在请求里传 consent=1（同意记录会落在本地 .yuheng/voice/ 与审计日志）",
                ));
            }
            let mut c = Json::obj();
            c.set("granted", Json::Bool(true));
            c.set("engine", Json::Str("cloud".into()));
            c.set("at", Json::Num(now_ts()));
            c.set("by", Json::Str(if arg(args, "by").is_empty() { "owner".into() } else { arg(args, "by").to_string() }));
            c.set("note", Json::Str("用户显式同意云端 STT".into()));
            meta.set("consent", c);
            save_meta(root, &meta)?;
            crate::audit::log(
                root,
                "voice.consent",
                &[("voice_id", Json::Str(id.clone())), ("engine", Json::Str("cloud".into()))],
            );
            consent_note = Some("已记录云端转写同意".into());
        }
    }
    let res = if engine == "cloud" {
        run_cloud(root, &audio)?
    } else if engine == "local" || engine == "auto" {
        // auto：本地优先，本地不可用也不偷偷走云端（云端必须显式同意）
        let lang = arg(args, "lang");
        run_whisper_local(root, &audio, lang)?
    } else {
        return Err(err("usage", "engine 只能是 local / cloud / auto"));
    };
    if res.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        return Ok(res);
    }
    let mut tr = Json::obj();
    tr.set("engine", res.get("engine").cloned().unwrap_or(Json::Str("local".into())));
    tr.set("model", res.get("model").cloned().unwrap_or(Json::Str(String::new())));
    tr.set("text", res.get("text").cloned().unwrap_or(Json::Str(String::new())));
    tr.set("segments", res.get("segments").cloned().unwrap_or(Json::Arr(Vec::new())));
    tr.set("at", Json::Num(now_ts()));
    meta.set("transcript", tr.clone());
    save_meta(root, &meta)?;
    crate::audit::log(
        root,
        "voice.transcribe",
        &[
            ("voice_id", Json::Str(id.clone())),
            ("engine", Json::Str(s(&tr, "engine").to_string())),
            (
                "segments",
                Json::Num(tr.get("segments").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0) as f64),
            ),
        ],
    );
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("id", Json::Str(id));
    out.set("engine", Json::Str(s(&tr, "engine").to_string()));
    out.set("model", Json::Str(s(&tr, "model").to_string()));
    out.set("text", Json::Str(s(&tr, "text").to_string()));
    out.set("segments", tr.get("segments").cloned().unwrap_or(Json::Arr(Vec::new())));
    out.set("audio_deleted_at", Json::Str(String::new()));
    if let Some(n) = consent_note {
        out.set("consent_note", Json::Str(n));
    }
    Ok(out)
}

/* ------------------------------ 纪要 + 观点卡 ------------------------------ */

fn extract_json_object(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let start = text.find('{')?;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for i in start..bytes.len() {
        let c = bytes[i] as char;
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn fmt_ts(sec: f64) -> String {
    let s = sec.max(0.0);
    let m = (s / 60.0).floor() as i64;
    let r = s - (m as f64) * 60.0;
    format!("{:02}:{:04.1}", m, r)
}

/// 整理并校验模型给的纪要 JSON → opinion.card@1；不合法就报错，不编造。
fn build_opinion_card(model_json: &Json, id: &str, doc_path: &str) -> Result<Json, String> {
    let headline = model_json
        .get("headline")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if headline.is_empty() {
        return Err("模型返回缺少 headline".into());
    }
    let headline: String = headline.chars().take(40).collect();
    let summary = s(model_json, "summary").trim().to_string();
    let options_in = model_json
        .get("options")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    if options_in.is_empty() {
        return Err("模型返回缺少 options".into());
    }
    let mut options: Vec<Json> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for (i, o) in options_in.iter().enumerate() {
        if options.len() >= 8 {
            break;
        }
        let oid = {
            let raw = s(o, "id").trim().to_string();
            if raw.is_empty() { format!("opt{}", i + 1) } else { raw }
        };
        let label = s(o, "label").trim().to_string();
        if label.is_empty() {
            return Err(format!("options[{}] 缺少 label", i));
        }
        if ids.iter().any(|x| x == &oid) {
            continue;
        }
        let opinion = s(o, "opinion").trim().to_string();
        if opinion.is_empty() {
            return Err(format!("options[{}]（{}）缺少一句简明意见 opinion", i, oid));
        }
        ids.push(oid.clone());
        let mut x = Json::obj();
        x.set("id", Json::Str(oid));
        x.set("label", Json::Str(label));
        x.set("desc", Json::Str(s(o, "desc").trim().to_string()));
        x.set("opinion", Json::Str(opinion));
        x.set(
            "recommended",
            Json::Bool(o.get("recommended").and_then(|v| v.as_bool()).unwrap_or(false)),
        );
        options.push(x);
    }
    if options.is_empty() {
        return Err("模型返回的 options 全部不合法".into());
    }
    let mut rec = s(model_json, "recommendation").trim().to_string();
    if rec.is_empty() || !ids.iter().any(|x| x == &rec) {
        rec = options
            .iter()
            .find(|o| o.get("recommended").and_then(|x| x.as_bool()) == Some(true))
            .map(|o| s(o, "id").to_string())
            .unwrap_or_else(|| ids[0].clone());
    }
    for o in options.iter_mut() {
        if s(o, "id") == rec {
            o.set("recommended", Json::Bool(true));
        }
    }
    let risks: Vec<Json> = model_json
        .get("risks")
        .and_then(|x| x.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(|x| Json::Str(x.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut card = Json::obj();
    card.set("schema", Json::Str("opinion.card@1".into()));
    card.set("id", Json::Str(format!("voice-{}", id)));
    card.set("headline", Json::Str(headline));
    card.set("summary", Json::Str(summary));
    card.set("recommendation", Json::Str(rec));
    card.set("options", Json::Arr(options));
    card.set("risks", Json::Arr(risks));
    card.set("doc_path", Json::Str(doc_path.to_string()));
    card.set("need_user", Json::Bool(true));
    card.set("source", Json::Str("voice".into()));
    card.set("created_at", Json::Num(now_ts()));
    Ok(card)
}

fn render_doc(meta: &Json, tr: &Json, card: &Json, risks: &[Json]) -> String {
    let mut md = String::new();
    md.push_str(&format!("# 语音讨论纪要 · {}\n\n", s(card, "id")));
    md.push_str(&format!("- 一句话结论：{}\n", s(card, "headline")));
    md.push_str(&format!("- 音频文件：{}（{:.1} 秒）\n", s(meta, "filename"), meta.get("duration_s").and_then(|x| x.as_f64()).unwrap_or(0.0)));
    md.push_str(&format!("- 转写引擎：{}（{}）\n", s(tr, "engine"), s(tr, "model")));
    md.push_str(&format!("- 生成时间：{}\n\n", (now_ts() as i64)));
    if !s(card, "summary").is_empty() {
        md.push_str("## 摘要\n\n");
        md.push_str(s(card, "summary"));
        md.push_str("\n\n");
    }
    md.push_str("## 转写全文（带时间戳）\n\n");
    if let Some(segs) = tr.get("segments").and_then(|x| x.as_arr()) {
        for sg in segs {
            md.push_str(&format!(
                "- [{} – {}] {}\n",
                fmt_ts(sg.get("start").and_then(|x| x.as_f64()).unwrap_or(0.0)),
                fmt_ts(sg.get("end").and_then(|x| x.as_f64()).unwrap_or(0.0)),
                s(sg, "text")
            ));
        }
    }
    if s(tr, "text").is_empty() == false && tr.get("segments").and_then(|x| x.as_arr()).map(|a| a.is_empty()).unwrap_or(true) {
        md.push_str(s(tr, "text"));
        md.push('\n');
    }
    md.push_str("\n## 观点卡选项（opinion.card@1）\n\n");
    if let Some(opts) = card.get("options").and_then(|x| x.as_arr()) {
        for o in opts {
            md.push_str(&format!(
                "- {} **{}**（{}）— 意见：{}\n",
                if o.get("recommended").and_then(|x| x.as_bool()) == Some(true) { "★" } else { "-" },
                s(o, "label"),
                s(o, "id"),
                s(o, "opinion")
            ));
        }
    }
    if !risks.is_empty() {
        md.push_str("\n## 风险与代价\n\n");
        for r in risks {
            if let Some(t) = r.as_str() {
                md.push_str(&format!("- {}\n", t));
            }
        }
    }
    md.push_str("\n> 本纪要与选项由模型基于转写文本生成，仅供参考；选择后写入本地决定/任务记录。\n");
    md
}

/// `voice.summarize`：转写 → LLM 纪要 + opinion.card@1 选项 + 详细文档。
/// 无模型时返回 `{ok:false, code:"no_model", transcript_only:true, ...}`，不假装总结。
pub fn summarize(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = arg(args, "id").trim().to_string();
    if id.is_empty() {
        return Err(err("usage", "缺少 id"));
    }
    let mut meta = load_meta(root, &id)?;
    let tr = meta.get("transcript").cloned().unwrap_or(Json::Null);
    if tr.is_null() || s(&tr, "text").trim().is_empty() {
        return Err(err("usage", "这条语音还没有转写文本：请先调 voice.transcribe"));
    }
    let text = s(&tr, "text").trim().to_string();
    let system = "你是工程讨论纪要助手。只输出一个 JSON 对象，不要 markdown 代码块、不要解释。";
    let prompt = format!(
        "下面是会议/语音讨论的转写文本。请输出观点卡 JSON，字段：\n\
         {{\"headline\":\"一句话结论≤40字\",\"summary\":\"2-3句摘要\",\"recommendation\":\"推荐选项id\",\
         \"options\":[{{\"id\":\"do\",\"label\":\"做\",\"desc\":\"具体做什么\",\"opinion\":\"一句话简明意见\",\"recommended\":true}},\
         {{\"id\":\"not_do\",\"label\":\"不做\",\"desc\":\"不做的话怎样\",\"opinion\":\"一句话简明意见\"}},\
         {{\"id\":\"plan_b\",\"label\":\"方案B\",\"desc\":\"替代方案\",\"opinion\":\"一句话简明意见\"}}],\
         \"risks\":[\"风险或代价\"]}}\n\
         必须严格给 do / not_do / plan_b 三个选项，每项都要有一句简明意见 opinion。不要编造转写里没有的事实。\n\n转写文本：\n{}",
        text
    );
    let mut ca = HashMap::new();
    ca.insert("message".to_string(), prompt);
    ca.insert("system".to_string(), system.to_string());
    let chat = crate::agent::agent_chat(root, &ca);
    let reply = match chat {
        Ok(v) => s(&v, "reply").to_string(),
        Err(e) => {
            let no_model = e.code == "config" || e.code == "not_configured" || e.message.contains("未配置") || e.message.contains("config");
            let mut o = Json::obj();
            o.set("ok", Json::Bool(false));
            o.set("code", Json::Str(if no_model { "no_model".into() } else { e.code.to_string() }));
            o.set("transcript_only", Json::Bool(true));
            o.set("message", Json::Str(format!(
                "{}：只给出转写，不假装总结。{}",
                if no_model { "未配置可用模型" } else { "模型调用失败（路由不可用/网络失败）" },
                e.message
            )));
            o.set("id", Json::Str(id));
            o.set("text", Json::Str(text));
            o.set("segments", tr.get("segments").cloned().unwrap_or(Json::Arr(Vec::new())));
            return Ok(o);
        }
    };
    let json_part = extract_json_object(&reply).ok_or_else(|| {
        err(
            "summary_invalid",
            format!("模型返回里没有 JSON 对象：{}", reply.chars().take(200).collect::<String>()),
        )
    })?;
    let model_json = json::parse(json_part).map_err(|e| err("summary_invalid", format!("模型返回 JSON 解析失败: {}", e)))?;
    let rel_doc = format!("docs/voice/{}-discussion.md", safe_id(&id));
    let card = build_opinion_card(&model_json, &id, &rel_doc).map_err(|e| err("summary_invalid", e))?;
    let risks = card.get("risks").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    let doc = render_doc(&meta, &tr, &card, &risks);
    let doc_abs = root.join(&rel_doc);
    if let Some(p) = doc_abs.parent() {
        fs::create_dir_all(p).map_err(|e| err("io", format!("建文档目录失败: {}", e)))?;
    }
    fs::write(&doc_abs, doc).map_err(|e| err("io", format!("写纪要文档失败: {}", e)))?;
    write_json(&card_path(root, &id), &card)?;
    meta.set("summary", card.clone());
    save_meta(root, &meta)?;
    crate::audit::log(
        root,
        "voice.summarize",
        &[
            ("voice_id", Json::Str(id.clone())),
            ("doc", Json::Str(rel_doc.clone())),
            ("headline", Json::Str(s(&card, "headline").to_string())),
        ],
    );
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("id", Json::Str(id));
    o.set("card", card);
    o.set("doc_path", Json::Str(rel_doc));
    Ok(o)
}

/// `voice.list`：列出语音记录（不含大字段音频，只给元信息摘要）。
pub fn list(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut rows: Vec<Json> = Vec::new();
    if let Ok(rd) = fs::read_dir(voice_dir(root)) {
        for ent in rd.flatten() {
            let p = ent.path();
            let name = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
            if !name.ends_with(".json") || name.ends_with(".card.json") {
                continue;
            }
            if let Some(v) = read_json(&p) {
                if s(&v, "schema") != "voice.item@1" {
                    continue;
                }
                let mut o = Json::obj();
                for k in ["id", "filename", "ext", "mime", "bytes", "duration_s", "audio_deleted", "created_at"] {
                    if let Some(x) = v.get(k) {
                        o.set(k, x.clone());
                    }
                }
                o.set("has_transcript", Json::Bool(!v.get("transcript").map(|x| x.is_null()).unwrap_or(true)));
                o.set("has_summary", Json::Bool(!v.get("summary").map(|x| x.is_null()).unwrap_or(true)));
                o.set("has_choice", Json::Bool(!v.get("choice").map(|x| x.is_null()).unwrap_or(true)));
                o.set(
                    "headline",
                    Json::Str(v.get("summary").and_then(|x| x.get("headline")).and_then(|x| x.as_str()).unwrap_or("").to_string()),
                );
                o.set(
                    "chosen",
                    Json::Str(v.get("choice").and_then(|x| x.get("option")).and_then(|x| x.as_str()).unwrap_or("").to_string()),
                );
                rows.push(o);
            }
        }
    }
    rows.sort_by(|a, b| {
        let ta = a.get("created_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let tb = b.get("created_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        tb.partial_cmp(&ta).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut out = Json::obj();
    out.set("dir", Json::Str(voice_dir(root).display().to_string()));
    out.set("count", Json::Num(rows.len() as f64));
    out.set("items", Json::Arr(rows));
    out.set("limits", {
        let mut l = Json::obj();
        l.set("max_bytes", Json::Num(MAX_AUDIO_BYTES as f64));
        l.set("max_seconds", Json::Num(MAX_AUDIO_SECONDS));
        l
    });
    Ok(out)
}

/// `voice.get`：一条语音的完整元信息（转写/纪要/选择）。
pub fn get(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = arg(args, "id").trim();
    if id.is_empty() {
        return Err(err("usage", "缺少 id"));
    }
    load_meta(root, id)
}

/// `voice.choose`：把观点卡的选择落成决定记录（+ 非「不做」选项建任务）。
pub fn choose(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut id = arg(args, "id").trim().to_string();
    if let Some(rest) = id.strip_prefix("voice-") {
        id = rest.to_string();
    }
    if id.is_empty() {
        return Err(err("usage", "缺少 id"));
    }
    let mut meta = load_meta(root, &id)?;
    let card = meta.get("summary").cloned().unwrap_or(Json::Null);
    if card.is_null() {
        return Err(err("usage", "这条语音还没有观点卡：请先调 voice.summarize"));
    }
    let option = {
        let o = arg(args, "option").trim();
        if !o.is_empty() {
            o.to_string()
        } else {
            // 兼容 selected='["do"]'
            let sel = arg(args, "selected").trim();
            let v = json::parse(sel).ok();
            v.as_ref()
                .and_then(|x| x.get("selected"))
                .and_then(|x| x.as_arr())
                .and_then(|a| a.first())
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    sel.trim_matches(|c| c == '[' || c == ']' || c == '"').split(',').next().map(|s| s.trim().trim_matches('"').to_string())
                })
                .unwrap_or_default()
        }
    };
    let opts = card.get("options").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    let hit = opts.iter().find(|o| s(o, "id") == option).cloned().ok_or_else(|| {
        let ids: Vec<String> = opts.iter().map(|o| s(o, "id").to_string()).collect();
        err("usage", format!("选项「{}」不在观点卡里（可选：{}）", option, ids.join(" / ")))
    })?;
    let free_text = arg(args, "free_text").trim().to_string();
    let by = if arg(args, "by").trim().is_empty() { "owner" } else { arg(args, "by").trim() }.to_string();
    let now = now_ts();
    let label = s(&hit, "label").to_string();
    let opinion = s(&hit, "opinion").to_string();

    // 1) 决定记录
    let mut decision = Json::obj();
    decision.set("schema", Json::Str("decision.record@1".into()));
    decision.set("id", Json::Str(format!("dec-{}", safe_id(&id))));
    decision.set("source", Json::Str("voice".into()));
    decision.set("voice_id", Json::Str(id.clone()));
    decision.set("question", Json::Str(s(&card, "headline").to_string()));
    decision.set("option", Json::Str(option.clone()));
    decision.set("label", Json::Str(label.clone()));
    decision.set("opinion", Json::Str(opinion.clone()));
    decision.set("free_text", Json::Str(free_text.clone()));
    decision.set("decided_at", Json::Num(now));
    decision.set("decided_by", Json::Str(by.clone()));
    decision.set("doc_path", Json::Str(s(&card, "doc_path").to_string()));
    let dec_path = root.join(".yuheng").join("decisions").join(format!("dec-{}.json", safe_id(&id)));
    write_json(&dec_path, &decision)?;

    // 2) 任务：非「不做」选项才建任务
    let is_not_do = {
        let oid = option.to_ascii_lowercase();
        oid.contains("not") || oid.contains("skip") || oid.contains("no") || label.contains("不做") || label.contains("先不")
    };
    let mut task_path_str = Json::Null;
    if !is_not_do {
        let mut task = Json::obj();
        task.set("schema", Json::Str("task.record@1".into()));
        task.set("id", Json::Str(format!("task-{}", safe_id(&id))));
        task.set("title", Json::Str(format!("{}（来自语音讨论 {}-{}）", label, id, option)));
        task.set("source", Json::Str("voice".into()));
        task.set("voice_id", Json::Str(id.clone()));
        task.set("option", Json::Str(option.clone()));
        task.set("option_label", Json::Str(label.clone()));
        task.set("opinion", Json::Str(opinion.clone()));
        task.set("detail", Json::Str(s(&hit, "desc").to_string()));
        task.set("status", Json::Str("open".into()));
        task.set("created_at", Json::Num(now));
        task.set("doc_path", Json::Str(s(&card, "doc_path").to_string()));
        let tp = root.join(".yuheng").join("tasks").join(format!("task-{}.json", safe_id(&id)));
        write_json(&tp, &task)?;
        task_path_str = Json::Str(tp.display().to_string());
    }

    let mut choice = Json::obj();
    choice.set("option", Json::Str(option.clone()));
    choice.set("label", Json::Str(label.clone()));
    choice.set("opinion", Json::Str(opinion.clone()));
    choice.set("free_text", Json::Str(free_text));
    choice.set("by", Json::Str(by));
    choice.set("decided_at", Json::Num(now));
    choice.set("decision_path", Json::Str(dec_path.display().to_string()));
    choice.set("task_path", task_path_str.clone());
    meta.set("choice", choice.clone());
    save_meta(root, &meta)?;
    crate::audit::log(
        root,
        "voice.choose",
        &[
            ("voice_id", Json::Str(id.clone())),
            ("option", Json::Str(option.clone())),
            ("decision", Json::Str(dec_path.display().to_string())),
            ("task_created", Json::Bool(!task_path_str.is_null())),
        ],
    );
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("id", Json::Str(id));
    out.set("choice", choice);
    out.set("decision_path", Json::Str(dec_path.display().to_string()));
    out.set("task_path", task_path_str);
    Ok(out)
}

/// `voice.delete`：删除音频文件（默认只删音频；purge=1 连元信息/观点卡/文档一起删）。
pub fn delete(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = arg(args, "id").trim().to_string();
    if id.is_empty() {
        return Err(err("usage", "缺少 id"));
    }
    let dir = voice_dir(root);
    let mut deleted_audio = false;
    let mut deleted_files: Vec<Json> = Vec::new();
    let meta = read_json(&meta_path(root, &id));
    if let Some(m) = &meta {
        let ap = audio_path(root, m);
        if ap.is_file() {
            fs::remove_file(&ap).map_err(|e| err("io", format!("删除音频失败: {}", e)))?;
            deleted_audio = true;
            deleted_files.push(Json::Str(ap.display().to_string()));
        }
    }
    // 兜底：没 meta 也按 id.* 找音频文件删掉
    if !deleted_audio {
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                let name = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                let stem = p.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                let e = p.extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                if stem == safe_id(&id) && ALLOWED_EXT.contains(&e.as_str()) && name.rsplit('.').count() == 2 {
                    let _ = fs::remove_file(&p);
                    deleted_audio = true;
                    deleted_files.push(Json::Str(p.display().to_string()));
                }
            }
        }
    }
    if let Some(mut m) = meta {
        if flag(args, "purge") {
            let mp = meta_path(root, &id);
            if mp.is_file() {
                let _ = fs::remove_file(&mp);
                deleted_files.push(Json::Str(mp.display().to_string()));
            }
            let cp = card_path(root, &id);
            if cp.is_file() {
                let _ = fs::remove_file(&cp);
                deleted_files.push(Json::Str(cp.display().to_string()));
            }
            let doc = m
                .get("summary")
                .and_then(|x| x.get("doc_path"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if !doc.is_empty() && !doc.contains("..") {
                let dp = root.join(doc);
                if dp.is_file() {
                    let _ = fs::remove_file(&dp);
                    deleted_files.push(Json::Str(dp.display().to_string()));
                }
            }
        } else {
            m.set("audio_deleted", Json::Bool(true));
            m.set("audio_file", Json::Str(String::new()));
            m.set("bytes", Json::Num(0.0));
            m.set("audio_deleted_at", Json::Num(now_ts()));
            save_meta(root, &m)?;
            deleted_files.push(Json::Str(meta_path(root, &id).display().to_string()));
        }
    }
    if !deleted_audio && deleted_files.is_empty() {
        return Err(err("not_found", format!("没有可删除的语音记录：{}", id)));
    }
    crate::audit::log(
        root,
        "voice.delete",
        &[
            ("voice_id", Json::Str(id.clone())),
            ("audio_deleted", Json::Bool(deleted_audio)),
            ("purge", Json::Bool(flag(args, "purge"))),
        ],
    );
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("id", Json::Str(id));
    out.set("audio_deleted", Json::Bool(deleted_audio));
    out.set("purge", Json::Bool(flag(args, "purge")));
    out.set("deleted", Json::Arr(deleted_files));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct VoiceTestEnv {
        root: PathBuf,
        #[allow(dead_code)]
        db: crate::db::TestDbGuard,
        config: Option<PathBuf>,
        channels: Option<PathBuf>,
        secrets: Option<PathBuf>,
    }

    impl VoiceTestEnv {
        fn new(tag: &str) -> Self {
            let db = crate::db::TestDbGuard::new(tag);
            let root = db.dir().join("workspace");
            fs::create_dir_all(&root).unwrap();
            let config = crate::agent::test_config_dir();
            let channels = crate::team::channel::test_channels_path();
            let secrets = crate::connector::secrets::test_path();
            crate::agent::set_test_config_dir(Some(db.dir().join("config")));
            crate::team::channel::set_test_channels_path(Some(db.dir().join("channels.json")));
            crate::connector::secrets::set_test_path(Some(db.dir().join("secrets.dat")));
            Self { root, db, config, channels, secrets }
        }

        fn root(&self) -> &Path {
            &self.root
        }
    }

    impl Drop for VoiceTestEnv {
        fn drop(&mut self) {
            crate::agent::set_test_config_dir(self.config.take());
            crate::team::channel::set_test_channels_path(self.channels.take());
            crate::connector::secrets::set_test_path(self.secrets.take());
        }
    }

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn upload_limits_and_delete() {
        let env = VoiceTestEnv::new("limits");
        let root = env.root();
        // 扩展名校验
        assert_eq!(upload_bytes(&root, "a.txt", b"x", 1.0, "").unwrap_err().code, "usage");
        // 超时长
        assert_eq!(
            upload_bytes(&root, "a.wav", b"RIFF", 301.0, "audio/wav").unwrap_err().code,
            "too_long"
        );
        // 正常上传（时长 12 秒）
        let meta = upload_bytes(&root, "meeting.wav", b"RIFFxxxx", 12.0, "audio/wav").unwrap();
        let id = meta.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        assert!(voice_dir(&root).join(format!("{}.wav", id)).is_file());
        // 列表
        let l = list(&root, &HashMap::new()).unwrap();
        assert_eq!(l.get("count").and_then(|x| x.as_f64()), Some(1.0));
        // 删除音频：文件真的没了，记录标记 audio_deleted
        let d = delete(&root, &amap(&[("id", &id)])).unwrap();
        assert_eq!(d.get("audio_deleted").and_then(|x| x.as_bool()), Some(true));
        assert!(!voice_dir(&root).join(format!("{}.wav", id)).is_file());
        let back = load_meta(&root, &id).unwrap();
        assert_eq!(back.get("audio_deleted").and_then(|x| x.as_bool()), Some(true));
        // 已删音频不能再转写
        let tr = transcribe(&root, &amap(&[("id", &id)])).unwrap_err();
        assert_eq!(tr.code, "gone");
        // purge 连记录一起删
        let p = delete(&root, &amap(&[("id", &id), ("purge", "1")])).unwrap();
        assert_eq!(p.get("purge").and_then(|x| x.as_bool()), Some(true));
        assert!(!meta_path(&root, &id).exists());
    }

    #[test]
    fn cloud_requires_consent_recorded_before_call() {
        let env = VoiceTestEnv::new("consent");
        let root = env.root();
        let meta = upload_bytes(&root, "a.wav", b"RIFFxxxx", 3.0, "audio/wav").unwrap();
        let id = meta.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        // 不带同意 → consent_required，且不留同意记录
        let e = transcribe(&root, &amap(&[("id", &id), ("engine", "cloud")])).unwrap_err();
        assert_eq!(e.code, "consent_required");
        assert!(load_meta(&root, &id).unwrap().get("consent").unwrap().is_null());
        // 带 consent=1 → 先记同意，再看云端配置（未配置给引导，不假装成功）
        let r = transcribe(&root, &amap(&[("id", &id), ("engine", "cloud"), ("consent", "1")])).unwrap();
        assert_eq!(r.get("ok").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(r.get("code").and_then(|x| x.as_str()), Some("stt_unavailable"));
        let m2 = load_meta(&root, &id).unwrap();
        assert_eq!(
            m2.get("consent").and_then(|c| c.get("granted")).and_then(|x| x.as_bool()),
            Some(true)
        );
        // 审计里有 voice.consent
        let aud = crate::audit::read(&root, 20, Some("voice.consent"));
        assert!(aud.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0) >= 1.0);
    }

    #[test]
    fn no_engine_returns_guide_not_silent() {
        let env = VoiceTestEnv::new("guide");
        let root = env.root();
        // 清空环境变量并确保项目里没有 whisper
        std::env::remove_var("YUHENG_WHISPER_BIN");
        std::env::remove_var("YUHENG_WHISPER_MODEL");
        let meta = upload_bytes(&root, "a.wav", b"RIFFxxxx", 3.0, "audio/wav").unwrap();
        let id = meta.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        let r = transcribe(&root, &amap(&[("id", &id), ("engine", "local")])).unwrap();
        // 找不到引擎时才断言引导；机器上真装了 whisper 则忽略（外部环境）
        if r.get("ok").and_then(|x| x.as_bool()) == Some(false) {
            assert_eq!(r.get("code").and_then(|x| x.as_str()), Some("stt_unavailable"));
            let g = r.get("guide").unwrap();
            assert!(g.get("steps").and_then(|x| x.as_arr()).map(|a| !a.is_empty()).unwrap_or(false));
        }
    }

    #[test]
    fn parse_whisper_formats() {
        let new_fmt = json::parse(
            r#"{"transcription":[{"timestamps":{"from":"00:00:00,000","to":"00:00:02,500"},"text":"第一句"},{"offsets":{"from":2500,"to":4200},"text":"第二句"}]}"#,
        )
        .unwrap();
        let (text, segs) = parse_whisper_json(&new_fmt);
        assert_eq!(text, "第一句 第二句");
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].get("end").and_then(|x| x.as_f64()), Some(2.5));
        assert_eq!(segs[1].get("start").and_then(|x| x.as_f64()), Some(2.5));
        let old = json::parse(r#"{"segments":[{"start":1.0,"end":2.2,"text":"旧格式"}],"text":"旧格式"}"#).unwrap();
        let (t2, s2) = parse_whisper_json(&old);
        assert_eq!(t2, "旧格式");
        assert_eq!(s2.len(), 1);
    }

    #[test]
    fn summary_without_model_only_returns_transcript() {
        let env = VoiceTestEnv::new("nomodel");
        let root = env.root();
        let meta = upload_bytes(&root, "a.wav", b"RIFFxxxx", 3.0, "audio/wav").unwrap();
        let id = meta.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        let mut m = load_meta(&root, &id).unwrap();
        let mut tr = Json::obj();
        tr.set("engine", Json::Str("local".into()));
        tr.set("text", Json::Str("我们讨论要不要加一个提手".into()));
        tr.set("segments", Json::Arr(vec![{
            let mut sg = Json::obj();
            sg.set("start", Json::Num(0.0));
            sg.set("end", Json::Num(2.0));
            sg.set("text", Json::Str("我们讨论要不要加一个提手".into()));
            sg
        }]));
        m.set("transcript", tr);
        save_meta(&root, &m).unwrap();
        // 没有可用模型 / 模型调用失败时：只回转写，不假装总结（本机 DB 里可能残留不可用路由，故 code 允许 model）
        let r = summarize(&root, &amap(&[("id", &id)])).unwrap();
        if r.get("ok").and_then(|x| x.as_bool()) == Some(false) {
            let code = r.get("code").and_then(|x| x.as_str()).unwrap_or("");
            assert!(code == "no_model" || code == "model", "code={}", code);
            assert_eq!(r.get("transcript_only").and_then(|x| x.as_bool()), Some(true));
            assert!(r.get("card").is_none());
            assert!(r.get("text").and_then(|x| x.as_str()).unwrap_or("").contains("提手"));
            assert!(load_meta(&root, &id).unwrap().get("summary").unwrap().is_null());
            assert!(!root.join("docs/voice").exists());
        }
    }

    #[test]
    fn opinion_card_validation_and_choose_persists() {
        let env = VoiceTestEnv::new("choose");
        let root = env.root();
        let meta = upload_bytes(&root, "a.wav", b"RIFFxxxx", 3.0, "audio/wav").unwrap();
        let id = meta.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        // 模型 JSON 校验：缺 opinion 必须报错
        let bad = json::parse(r#"{"headline":"加提手","options":[{"id":"do","label":"做"}]}"#).unwrap();
        assert!(build_opinion_card(&bad, &id, "docs/x.md").is_err());
        let good = json::parse(
            r#"{"headline":"建议加装可拆提手","summary":"讨论认为便于携带","recommendation":"do",
               "options":[{"id":"do","label":"做","desc":"加提手","opinion":"成本低收益高","recommended":true},
                          {"id":"not_do","label":"不做","opinion":"携带体验差"},
                          {"id":"plan_b","label":"方案B：加挂环","opinion":"更便宜但不够稳"}],
               "risks":["增加约 12g"]}"#,
        )
        .unwrap();
        let card = build_opinion_card(&good, &id, &format!("docs/voice/{}-discussion.md", id)).unwrap();
        assert_eq!(card.get("schema").and_then(|x| x.as_str()), Some("opinion.card@1"));
        assert!(s(&card, "headline").chars().count() <= 40);
        assert_eq!(card.get("doc_path").and_then(|x| x.as_str()), Some(format!("docs/voice/{}-discussion.md", id).as_str()));
        // 写入 meta 模拟 summarize 完成
        let mut m = load_meta(&root, &id).unwrap();
        let mut tr = Json::obj();
        tr.set("engine", Json::Str("local".into()));
        tr.set("text", Json::Str("加提手吧".into()));
        tr.set("segments", Json::Arr(vec![]));
        m.set("transcript", tr.clone());
        m.set("summary", card.clone());
        save_meta(&root, &m).unwrap();
        // 选「做」→ 决定 + 任务都落盘
        let ch = choose(&root, &amap(&[("id", &id), ("option", "do"), ("free_text", "今天做")])).unwrap();
        assert!(root.join(".yuheng/decisions").join(format!("dec-{}.json", id)).is_file());
        let tp = ch.get("task_path").and_then(|x| x.as_str()).unwrap_or("").to_string();
        assert!(Path::new(&tp).is_file());
        assert_eq!(load_meta(&root, &id).unwrap().get("choice").and_then(|c| c.get("option")).and_then(|x| x.as_str()), Some("do"));
        // 选「不做」→ 只有决定，不建任务
        let ch2 = choose(&root, &amap(&[("id", &id), ("option", "not_do")])).unwrap();
        assert!(ch2.get("task_path").unwrap().is_null());
        // 非法选项被拒
        assert_eq!(choose(&root, &amap(&[("id", &id), ("option", "nope")])).unwrap_err().code, "usage");
    }

    #[test]
    fn summary_doc_renders_timestamps() {
        let meta = json::parse(r#"{"filename":"m.wav","duration_s":8.5}"#).unwrap();
        let tr = json::parse(r#"{"engine":"local","model":"ggml-base.bin","text":"你好","segments":[{"start":0.0,"end":2.5,"text":"你好"}]}"#).unwrap();
        let card = json::parse(r#"{"id":"voice-v1","headline":"结论","summary":"摘要","options":[{"id":"do","label":"做","opinion":"值得"}],"doc_path":"docs/voice/v1-discussion.md"}"#).unwrap();
        let md = render_doc(&meta, &tr, &card, &[Json::Str("风险1".into())]);
        assert!(md.contains("[00:00.0 – 00:02.5] 你好"));
        assert!(md.contains("opinion.card@1"));
        assert!(md.contains("风险1"));
    }
}
