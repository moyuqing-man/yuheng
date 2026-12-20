//! 多模态输入（图片）与图片元信息/视觉代理：
//! - `image.info`：零依赖读图片头（PNG/JPEG/GIF/WEBP/BMP），返回格式、尺寸、大小；
//! - `image.describe`：OCR / 图片描述代理——纯文本模型也能看图：按环境变量 `YUHENG_VISION_BASE_URL/
//!   API_KEY/MODEL` 优先，否则找已启用且名字像视觉模型的路由（`model_supports_vision`），走 OpenAI 兼容
//!   `POST {base}/chat/completions`（text + image_url data URL），返回 text/model/endpoint_source；
//!   没有可用视觉配置时返回 `config` 错误并给出配置指引；
//! - `build_user_content`：把聊天里上传的附件（sandbox/uploads/…）转成发给模型的 user 消息：
//!   * 视觉模型（名字含 vl / vision / omni / gpt-4o / claude / gemini 等）→ OpenAI 兼容
//!     `content:[{type:"text"},{type:"image_url",image_url:{url:"data:image/...;base64,..."}}]`；
//!   * 纯文本模型 → 保持字符串内容，附上图片路径与尺寸说明，提示可用 `image.describe` OCR/描述或看元信息。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use yuheng_daemon::fsutil::{safe_new_path, safe_path};
use yuheng_daemon::json::Json;

use crate::tools::ToolError;

const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_IMAGES_PER_MSG: usize = 4;
const DESCRIBE_TIMEOUT_SECS: u64 = 90;
const DESCRIBE_MAX_CHARS: usize = 8000;
const PROMPT_AUTO: &str = "请先逐字提取图片中能看清的文字，再用一两句话客观描述画面内容；看不清或不确定的地方明确标注，不要编造。";
const PROMPT_DESCRIBE: &str = "请客观描述这张图片：主体、布局、颜色、关键细节与可读文字；看不清或不确定的地方明确标注，不要编造。";
const PROMPT_OCR: &str = "请逐字提取图片中的所有文字，尽量保持原有顺序与换行；看不清的字用 [模糊] 标注，不要臆测或补全，不要输出额外解释。";

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

/* ------------------------------ base64 ------------------------------ */

/// 标准 base64 编码（带 = 填充）。
pub fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | data[i + 2] as u32;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push(T[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = (data[i] as u32) << 16;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

/* ------------------------------ 图片头解析 ------------------------------ */

pub fn ext_of(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn is_image_path(path: &str) -> bool {
    matches!(
        ext_of(path).as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    )
}

pub fn mime_of(format: &str) -> &'static str {
    match format {
        "png" => "image/png",
        "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
}

fn be16(b: &[u8], off: usize) -> Option<u32> {
    if off + 2 > b.len() {
        return None;
    }
    Some(((b[off] as u32) << 8) | b[off + 1] as u32)
}

fn be32(b: &[u8], off: usize) -> Option<u32> {
    if off + 4 > b.len() {
        return None;
    }
    Some(
        ((b[off] as u32) << 24)
            | ((b[off + 1] as u32) << 16)
            | ((b[off + 2] as u32) << 8)
            | b[off + 3] as u32,
    )
}

fn le16(b: &[u8], off: usize) -> Option<u32> {
    if off + 2 > b.len() {
        return None;
    }
    Some((b[off] as u32) | ((b[off + 1] as u32) << 8))
}

fn le32(b: &[u8], off: usize) -> Option<u32> {
    if off + 4 > b.len() {
        return None;
    }
    Some(
        (b[off] as u32)
            | ((b[off + 1] as u32) << 8)
            | ((b[off + 2] as u32) << 16)
            | ((b[off + 3] as u32) << 24),
    )
}

/// 返回 (格式, 宽, 高, mime)；解析不了尺寸时宽高为 None。
pub fn parse_image_head(b: &[u8]) -> (&'static str, Option<u32>, Option<u32>) {
    // PNG
    if b.len() >= 24 && &b[..8] == &[137, 80, 78, 71, 13, 10, 26, 10] {
        let w = be32(b, 16);
        let h = be32(b, 20);
        return ("png", w, h);
    }
    // GIF
    if b.len() >= 10 && (&b[..6] == b"GIF87a" || &b[..6] == b"GIF89a") {
        return ("gif", le16(b, 6), le16(b, 8));
    }
    // BMP
    if b.len() >= 26 && &b[..2] == b"BM" {
        let w = le32(b, 18).map(|v| v as i32).map(|v| v.unsigned_abs());
        let h = le32(b, 22).map(|v| v as i32).map(|v| v.unsigned_abs());
        return ("bmp", w, h);
    }
    // WEBP
    if b.len() >= 30 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        match &b[12..16] {
            b"VP8X" => {
                let w = 1 + (b[24] as u32 | (b[25] as u32) << 8 | (b[26] as u32) << 16);
                let h = 1 + (b[27] as u32 | (b[28] as u32) << 8 | (b[29] as u32) << 16);
                return ("webp", Some(w), Some(h));
            }
            b"VP8L" => {
                if b.len() >= 25 && b[20] == 0x2F {
                    let bits = (b[21] as u32) | ((b[22] as u32) << 8) | ((b[23] as u32) << 16)
                        | ((b[24] as u32) << 24);
                    let w = 1 + (bits & 0x3FFF);
                    let h = 1 + ((bits >> 14) & 0x3FFF);
                    return ("webp", Some(w), Some(h));
                }
            }
            b"VP8 " => {
                if b.len() >= 30 {
                    let w = (le16(b, 26).unwrap_or(0)) & 0x3FFF;
                    let h = (le16(b, 28).unwrap_or(0)) & 0x3FFF;
                    return ("webp", Some(w), Some(h));
                }
            }
            _ => {}
        }
        return ("webp", None, None);
    }
    // JPEG：找 SOFn 标记
    if b.len() >= 4 && b[0] == 0xFF && b[1] == 0xD8 {
        let mut i = 2usize;
        while i + 1 < b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            let m = b[i + 1];
            if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) {
                i += 2;
                continue;
            }
            if m == 0xD9 || m == 0xDA {
                break;
            }
            let Some(len) = be16(b, i + 2) else { break };
            if len < 2 {
                break;
            }
            if (0xC0..=0xCF).contains(&m) && m != 0xC4 && m != 0xC8 && m != 0xCC {
                let h = be16(b, i + 5);
                let w = be16(b, i + 7);
                return ("jpeg", w, h);
            }
            i += 2 + len as usize;
        }
        return ("jpeg", None, None);
    }
    ("unknown", None, None)
}

/* ------------------------------ 图片元信息工具 ------------------------------ */

/// `image.info`：读图片头返回格式/尺寸/大小（只读，零依赖）。
pub fn image_info(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = args
        .get("path")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| terr("bad_args", "缺少 path（项目内图片路径，如 sandbox/uploads/a.png）"))?;
    let p = safe_path(root, rel)?;
    if p.is_dir() {
        return Err(terr("bad_args", format!("{} 是目录，不是图片文件", rel)));
    }
    let meta = fs::metadata(&p).map_err(|e| terr("io", format!("读取失败：{}", e)))?;
    let bytes = fs::read(&p).map_err(|e| terr("io", format!("读取失败：{}", e)))?;
    let (format, w, h) = parse_image_head(&bytes);
    let mut o = Json::obj();
    o.set("ok", Json::Bool(format != "unknown" || is_image_path(rel)));
    o.set("path", Json::Str(rel.to_string()));
    o.set("format", Json::Str(format.into()));
    o.set("mime", Json::Str(mime_of(format).into()));
    o.set("width", w.map(|v| Json::Num(v as f64)).unwrap_or(Json::Null));
    o.set("height", h.map(|v| Json::Num(v as f64)).unwrap_or(Json::Null));
    o.set("bytes", Json::Num(meta.len() as f64));
    if format == "unknown" {
        o.set(
            "note",
            Json::Str("无法识别为常见位图（PNG/JPEG/GIF/WEBP/BMP）；仅返回文件大小".into()),
        );
    }
    Ok(o)
}

/* ------------------------------ 多模态模型判断 ------------------------------ */

/// 常见视觉/多模态模型命名特征（启发式：只有名字明显支持视觉时才发 image_url 内容段）。
pub fn model_supports_vision(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    [
        "vision", "omni", "gpt-4o", "gpt-4.1", "gpt-4.5", "gpt-5", "claude", "gemini", "glm-4v",
        "glm-4.1v", "glm-4.5v", "qwen-vl", "qwen2-vl", "qwen2.5-vl", "qwen3-vl", "internvl",
        "llava", "pixtral", "minicpm-v", "moondream", "step-1v", "yi-vl", "kimi-vl", "vl-",
        "-vl", "doubao-vision", "deepseek-vl", "ernie-vl", "hunyuan-vision",
    ]
    .iter()
    .any(|k| m.contains(k))
}

/* ------------------------------ image.describe（OCR / 视觉代理） ------------------------------ */

#[derive(Debug, Clone)]
struct VisionEndpoint {
    base_url: String,
    api_key: String,
    model: String,
    source: &'static str,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn chat_completions_url(base: &str) -> String {
    let b = base.trim().trim_end_matches('/');
    if b.ends_with("/chat/completions") {
        b.to_string()
    } else {
        format!("{}/chat/completions", b)
    }
}

/// 选视觉端点：环境变量 `YUHENG_VISION_BASE_URL/API_KEY/MODEL` 优先，其次已启用的视觉模型路由。
fn choose_endpoint(
    env_base: Option<String>,
    env_key: Option<String>,
    env_model: Option<String>,
    routes: &[(String, String, String)],
) -> Result<VisionEndpoint, ToolError> {
    if let Some(base) = env_base {
        let model = env_model.unwrap_or_else(|| "gpt-4o-mini".to_string());
        return Ok(VisionEndpoint {
            base_url: base,
            api_key: env_key.unwrap_or_default(),
            model,
            source: "env",
        });
    }
    for (base, key, model) in routes {
        if base.trim().is_empty() || model.trim().is_empty() {
            continue;
        }
        if model_supports_vision(model) {
            return Ok(VisionEndpoint {
                base_url: base.clone(),
                api_key: key.clone(),
                model: model.clone(),
                source: "route",
            });
        }
    }
    Err(terr(
        "config",
        "未配置视觉模型：设置环境变量 YUHENG_VISION_BASE_URL（可选 YUHENG_VISION_API_KEY / YUHENG_VISION_MODEL），或在模型中心启用一个视觉模型路由（名字含 vl / vision / gpt-4o / claude / gemini 等）后再调用 image.describe；纯文本模型可先用 image.info 看图片元信息。",
    ))
}

fn vision_endpoint() -> Result<VisionEndpoint, ToolError> {
    let env_base = env_nonempty("YUHENG_VISION_BASE_URL");
    let env_key = env_nonempty("YUHENG_VISION_API_KEY");
    let env_model = env_nonempty("YUHENG_VISION_MODEL");
    let routes: Vec<(String, String, String)> = if env_base.is_some() {
        Vec::new()
    } else {
        crate::store::list_routes(true)
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.base_url, r.api_key, r.model))
            .collect()
    };
    choose_endpoint(env_base, env_key, env_model, &routes)
}

fn extract_content(v: &Json) -> String {
    let Some(content) = v
        .get("choices")
        .and_then(|c| c.as_arr())
        .and_then(|a| a.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
    else {
        return String::new();
    };
    match content {
        Json::Str(s) => s.trim().to_string(),
        Json::Arr(parts) => {
            let mut out = String::new();
            for p in parts {
                if let Some(t) = p.get("text").and_then(|x| x.as_str()) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(t.trim());
                }
            }
            out.trim().to_string()
        }
        _ => String::new(),
    }
}

fn clip_chars(s: &str, max: usize) -> (String, bool) {
    if s.chars().count() <= max {
        (s.to_string(), false)
    } else {
        (s.chars().take(max).collect(), true)
    }
}

/// `image.describe`：把项目内图片发给视觉模型做 OCR / 描述（只读项目文件；走 curl 调外部/本地视觉端点）。
/// 纯文本模型也能借此「看图」；没有视觉端点时返回 code=config 并给出配置指引。
pub fn image_describe(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = args
        .get("path")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| terr("bad_args", "缺少 path（项目内图片路径，如 sandbox/uploads/a.png）"))?;
    if !is_image_path(rel) {
        return Err(terr(
            "bad_args",
            format!(
                "{} 不是支持的图片格式（png/jpg/jpeg/webp/gif/bmp）；文本/文档请用 doc.read",
                rel
            ),
        ));
    }
    let mode_raw = args
        .get("mode")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let mode = match mode_raw.as_str() {
        "" | "auto" => "auto",
        "describe" | "caption" | "desc" => "describe",
        "ocr" | "text" => "ocr",
        other => {
            return Err(terr(
                "bad_args",
                format!("mode 只支持 auto / describe / ocr，当前「{}」", other),
            ))
        }
    };
    // 先用 safe_new_path 拦越界/绝对路径；再用 safe_path 解析真实位置，文件缺失时报 not_found
    safe_new_path(root, rel)?;
    let p = match safe_path(root, rel) {
        Ok(p) => p,
        Err(e) if e.code == "path" && !root.join(rel).exists() => {
            return Err(terr("not_found", format!("图片不存在：{}", rel)));
        }
        Err(e) => return Err(e),
    };
    if p.is_dir() {
        return Err(terr("bad_args", format!("{} 是目录，不是图片文件", rel)));
    }
    if !p.is_file() {
        return Err(terr("not_found", format!("图片不存在：{}", rel)));
    }
    let meta = fs::metadata(&p).map_err(|e| terr("io", format!("读取失败：{}", e)))?;
    if meta.len() as usize > MAX_IMAGE_BYTES {
        return Err(terr(
            "too_large",
            format!(
                "图片 {} 超过 {}MB 上限，未发送给视觉模型；可先用 image.info 看元信息或压缩图片",
                rel,
                MAX_IMAGE_BYTES / 1024 / 1024
            ),
        ));
    }
    let bytes = fs::read(&p).map_err(|e| terr("io", format!("读取失败：{}", e)))?;
    let (format, w, h) = parse_image_head(&bytes);
    let mime = if format != "unknown" {
        mime_of(format)
    } else {
        match ext_of(rel).as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            _ => "application/octet-stream",
        }
    };
    let ep = vision_endpoint()?;
    let prompt = match args.get("prompt").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(custom) => custom.chars().take(1000).collect::<String>(),
        None => match mode {
            "ocr" => PROMPT_OCR,
            "describe" => PROMPT_DESCRIBE,
            _ => PROMPT_AUTO,
        }
        .to_string(),
    };
    let mut image_url = Json::obj();
    image_url.set("url", Json::Str(data_url(mime, &bytes)));
    let mut img_part = Json::obj();
    img_part.set("type", Json::Str("image_url".into()));
    img_part.set("image_url", image_url);
    let mut text_part = Json::obj();
    text_part.set("type", Json::Str("text".into()));
    text_part.set("text", Json::Str(prompt.clone()));
    let mut message = Json::obj();
    message.set("role", Json::Str("user".into()));
    message.set("content", Json::Arr(vec![text_part, img_part]));
    let mut body = Json::obj();
    body.set("model", Json::Str(ep.model.clone()));
    body.set("messages", Json::Arr(vec![message]));
    let url = chat_completions_url(&ep.base_url);
    let body_text = body.to_compact();
    // 视觉请求同样走瞬断自动重试（连接被重置 / 空响应），避免「到看图这步就报错」
    let (resp, retries) = crate::agent::with_net_retry(|| {
        crate::agent::http_post(&url, &ep.api_key, &body_text, DESCRIBE_TIMEOUT_SECS)
    });
    let resp = resp.map_err(|e| {
        ToolError::new(e.code, crate::agent::with_retry_note(&e.message, retries))
    })?;
    let text_full = extract_content(&resp);
    if text_full.is_empty() {
        return Err(terr(
            "model",
            "视觉模型返回了空内容：请确认该模型支持图片输入，或换一个视觉模型路由/设置 YUHENG_VISION_MODEL",
        ));
    }
    let (text, truncated) = clip_chars(&text_full, DESCRIBE_MAX_CHARS);
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("path", Json::Str(rel.to_string()));
    o.set("format", Json::Str(format.into()));
    o.set("mime", Json::Str(mime.into()));
    o.set("width", w.map(|v| Json::Num(v as f64)).unwrap_or(Json::Null));
    o.set("height", h.map(|v| Json::Num(v as f64)).unwrap_or(Json::Null));
    o.set("bytes", Json::Num(bytes.len() as f64));
    o.set("mode", Json::Str(mode.into()));
    o.set("prompt", Json::Str(prompt));
    o.set("model", Json::Str(ep.model));
    o.set("endpoint_source", Json::Str(ep.source.into()));
    o.set("text", Json::Str(text));
    o.set("chars", Json::Num(text_full.chars().count() as f64));
    o.set("truncated", Json::Bool(truncated));
    o.set(
        "note",
        Json::Str("内容由视觉模型生成：关键数字/文字请以原图为准；需要精确提取文字可用 mode=ocr。".into()),
    );
    Ok(o)
}

/* ------------------------------ 组装用户消息 ------------------------------ */

pub struct PreparedUser {
    pub content: Json,
    pub attachments: Vec<Json>,
    pub notes: Vec<String>,
    pub images_sent: usize,
}

fn attachment_rel(item: &Json) -> Option<String> {
    let raw = match item {
        Json::Str(s) => s.clone(),
        Json::Obj(_) => {
            if let Some(p) = item.get("path").and_then(|x| x.as_str()) {
                p.to_string()
            } else if let Some(u) = item.get("url").and_then(|x| x.as_str()) {
                u.to_string()
            } else if let Some(n) = item.get("name").and_then(|x| x.as_str()) {
                format!("sandbox/uploads/{}", n)
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let mut rel = raw.trim().replace('\\', "/");
    if let Some(rest) = rel.strip_prefix('/') {
        rel = rest.to_string();
    }
    // 只接受 sandbox/uploads/ 下的上传附件，防越界读任意文件
    if !rel.starts_with("sandbox/uploads/") || rel.contains("..") {
        return None;
    }
    Some(rel)
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{};base64,{}", mime, base64_encode(bytes))
}

/// 把用户文本 + attachments（JSON 数组或单个路径）组装成发给模型的 content。
/// 视觉模型：text + image_url 内容段；纯文本模型：文本 + 附件说明（不假装能看图）。
pub fn build_user_content(
    root: &Path,
    text: &str,
    attachments_json: &str,
    model: &str,
) -> PreparedUser {
    let mut notes: Vec<String> = Vec::new();
    let mut metas: Vec<Json> = Vec::new();
    let mut image_parts: Vec<Json> = Vec::new();
    let mut images_sent = 0usize;
    let mut extra_notes: Vec<String> = Vec::new();
    let vision = model_supports_vision(model);
    let raw = attachments_json.trim();
    if !raw.is_empty() {
        let parsed = yuheng_daemon::json::parse(raw).ok();
        let items: Vec<Json> = match parsed {
            Some(Json::Arr(a)) => a,
            Some(Json::Str(s)) => vec![Json::Str(s)],
            Some(Json::Obj(_)) => vec![parsed.unwrap_or_else(Json::obj)],
            _ => Vec::new(),
        };
        let mut img_count = 0usize;
        for item in items {
            let Some(rel) = attachment_rel(&item) else {
                notes.push(format!("附件路径不在 sandbox/uploads/ 下，已忽略：{}", item.to_compact()));
                continue;
            };
            let img = is_image_path(&rel);
            let p = match safe_path(root, &rel) {
                Ok(p) if p.is_file() => p,
                _ => {
                    notes.push(format!("附件不存在，已忽略：{}", rel));
                    continue;
                }
            };
            let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            let name = Path::new(&rel)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| rel.clone());
            if img {
                if img_count >= MAX_IMAGES_PER_MSG {
                    notes.push(format!("单条消息最多 {} 张图片，{} 已忽略", MAX_IMAGES_PER_MSG, name));
                    continue;
                }
                match fs::read(&p) {
                    Ok(bytes) => {
                        let (format, w, h) = parse_image_head(&bytes);
                        let mime = mime_of(format);
                        let mut meta = Json::obj();
                        meta.set("kind", Json::Str("image".into()));
                        meta.set("name", Json::Str(name.clone()));
                        meta.set("path", Json::Str(rel.clone()));
                        meta.set("mime", Json::Str(mime.into()));
                        meta.set("bytes", Json::Num(bytes.len() as f64));
                        if let Some(w) = w {
                            meta.set("width", Json::Num(w as f64));
                        }
                        if let Some(h) = h {
                            meta.set("height", Json::Num(h as f64));
                        }
                        metas.push(meta);
                        let dim = match (w, h) {
                            (Some(w), Some(h)) => format!("{}x{}", w, h),
                            _ => "尺寸未知".to_string(),
                        };
                        if vision {
                            if bytes.len() > MAX_IMAGE_BYTES {
                                notes.push(format!(
                                    "图片 {} 超过 {}MB，未发给模型；可用 image.info 看元信息",
                                    name,
                                    MAX_IMAGE_BYTES / 1024 / 1024
                                ));
                                extra_notes.push(format!("[附件图片 {} 已上传到 {}（{}），但超过大小上限未随消息发送]", name, rel, dim));
                            } else {
                                img_count += 1;
                                let mut iu = Json::obj();
                                iu.set("url", Json::Str(data_url(mime, &bytes)));
                                let mut part = Json::obj();
                                part.set("type", Json::Str("image_url".into()));
                                part.set("image_url", iu);
                                image_parts.push(part);
                                images_sent += 1;
                                extra_notes.push(format!("[附件图片 {}：{}，{} 字节，已随消息附上]", name, dim, bytes.len()));
                            }
                        } else {
                            notes.push(format!(
                                "当前模型 {} 为纯文本模型，图片 {} 未随消息发送；可用 image.info 看尺寸/格式，或用 image.describe 让已配置的视觉模型 OCR/描述，或切换支持视觉的模型",
                                model, name
                            ));
                            extra_notes.push(format!(
                                "[附件图片 {} 已上传到 {}（{}，{} 字节）；当前模型 {} 不支持直接看图：可用 image.info 查看元信息，或用 image.describe 让已配置的视觉模型 OCR/描述（没有视觉配置就如实告诉用户需要切换模型或配置 YUHENG_VISION_BASE_URL），不要编造图片内容]",
                                name, rel, dim, bytes.len(), model
                            ));
                        }
                    }
                    Err(e) => notes.push(format!("读取图片 {} 失败：{}", name, e)),
                }
            } else {
                let mut meta = Json::obj();
                meta.set("kind", Json::Str("file".into()));
                meta.set("name", Json::Str(name.clone()));
                meta.set("path", Json::Str(rel.clone()));
                meta.set("bytes", Json::Num(size as f64));
                metas.push(meta);
                extra_notes.push(format!("[附件 {} 已上传到 {}（{} 字节），需要时用 fs.read 读取]", name, rel, size));
            }
        }
    }

    let full_text = if extra_notes.is_empty() {
        text.to_string()
    } else {
        format!("{}\n\n{}", text, extra_notes.join("\n"))
    };
    let content = if !image_parts.is_empty() {
        let mut parts: Vec<Json> = Vec::new();
        let mut t = Json::obj();
        t.set("type", Json::Str("text".into()));
        t.set("text", Json::Str(full_text));
        parts.push(t);
        parts.extend(image_parts);
        Json::Arr(parts)
    } else {
        Json::Str(full_text)
    };
    PreparedUser {
        content,
        attachments: metas,
        notes,
        images_sent,
    }
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_root(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "yuheng-vision-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(d.join("sandbox").join("uploads")).unwrap();
        d
    }

    fn tiny_png() -> Vec<u8> {
        // 最小 PNG 头：8 字节签名 + IHDR（宽 2 高 3）
        let mut b = vec![137, 80, 78, 71, 13, 10, 26, 10];
        b.extend_from_slice(&[0, 0, 0, 13]);
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&2u32.to_be_bytes());
        b.extend_from_slice(&3u32.to_be_bytes());
        b.extend_from_slice(&[8, 2, 0, 0, 0]);
        b.extend_from_slice(&[0, 0, 0, 0]);
        b
    }

    #[test]
    fn base64_encode_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn image_head_parses_png_gif_bmp_and_jpeg() {
        let (fmt, w, h) = parse_image_head(&tiny_png());
        assert_eq!((fmt, w, h), ("png", Some(2), Some(3)));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&10u16.to_le_bytes());
        gif.extend_from_slice(&20u16.to_le_bytes());
        gif.extend_from_slice(&[0; 4]);
        assert_eq!(parse_image_head(&gif), ("gif", Some(10), Some(20)));

        // JPEG：SOI + SOF0(高 480 宽 640) + EOI
        let jpg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xD9];
        assert_eq!(parse_image_head(&jpg), ("jpeg", Some(640), Some(480)));
    }

    #[test]
    fn image_info_tool_reads_header_and_rejects_missing() {
        let root = tmp_root("info");
        fs::write(root.join("sandbox/uploads/a.png"), tiny_png()).unwrap();
        let args: HashMap<String, String> =
            [("path".to_string(), "sandbox/uploads/a.png".to_string())].into_iter().collect();
        let out = image_info(&root, &args).unwrap();
        assert_eq!(out.get("format").and_then(|x| x.as_str()), Some("png"));
        assert_eq!(out.get("width").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(out.get("height").and_then(|x| x.as_f64()), Some(3.0));
        assert!(out.get("mime").and_then(|x| x.as_str()) == Some("image/png"));
        let missing: HashMap<String, String> =
            [("path".to_string(), "sandbox/uploads/nope.png".to_string())].into_iter().collect();
        assert!(image_info(&root, &missing).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn vision_model_heuristic() {
        for m in ["qwen2.5-vl-72b", "gpt-4o-mini", "claude-3-7-sonnet", "gemini-2.5-pro", "glm-4v-plus", "doubao-vision-pro"] {
            assert!(model_supports_vision(m), "应识别为视觉模型: {}", m);
        }
        for m in ["deepseek-flash", "deepseek-chat", "deepseek-reasoner", "qwen-max", "llama-3-8b"] {
            assert!(!model_supports_vision(m), "不应识别为视觉模型: {}", m);
        }
    }

    #[test]
    fn build_user_content_text_model_gets_note_not_image_parts() {
        let root = tmp_root("textmodel");
        fs::write(root.join("sandbox/uploads/pic.png"), tiny_png()).unwrap();
        let p = build_user_content(
            &root,
            "看看这张图",
            r#"[{"path":"sandbox/uploads/pic.png"}]"#,
            "deepseek-flash",
        );
        // 纯文本模型：content 仍是字符串，带图片路径/尺寸说明，不伪造看图能力
        assert!(matches!(p.content, Json::Str(_)));
        let s = p.content.as_str().unwrap_or("");
        assert!(s.contains("sandbox/uploads/pic.png"));
        assert!(s.contains("2x3"));
        assert!(s.contains("不支持直接看图"));
        assert_eq!(p.attachments.len(), 1);
        assert_eq!(p.images_sent, 0);
        assert!(p.notes.iter().any(|n| n.contains("纯文本模型")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_user_content_vision_model_gets_image_url_parts() {
        let root = tmp_root("visionmodel");
        fs::write(root.join("sandbox/uploads/pic.png"), tiny_png()).unwrap();
        let p = build_user_content(
            &root,
            "看看这张图",
            r#"[{"path":"sandbox/uploads/pic.png"}]"#,
            "qwen2.5-vl-72b",
        );
        let arr = p.content.as_arr().expect("视觉模型应发内容数组");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0].get("type").and_then(|x| x.as_str()), Some("text"));
        assert_eq!(arr[1].get("type").and_then(|x| x.as_str()), Some("image_url"));
        let url = arr[1]
            .get("image_url")
            .and_then(|x| x.get("url"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        assert!(url.starts_with("data:image/png;base64,"), "url={}", url);
        assert_eq!(p.images_sent, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_user_content_blocks_path_traversal_and_missing() {
        let root = tmp_root("guard");
        fs::write(root.join("secret.txt"), "top").unwrap();
        let p = build_user_content(
            &root,
            "hi",
            r#"[{"path":"../secret.txt"},{"path":"sandbox/uploads/none.png"},{"path":"secret.txt"}]"#,
            "qwen2.5-vl-72b",
        );
        assert!(matches!(p.content, Json::Str(_)), "没有有效图片时应回字符串");
        assert!(p.attachments.is_empty());
        assert!(p.notes.len() >= 3, "notes={:?}", p.notes);
        let _ = fs::remove_dir_all(&root);
    }

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn choose_endpoint_prefers_env_then_vision_route_and_errors_without_config() {
        // 环境变量优先（即使路由里也有视觉模型）
        let routes = vec![(
            "http://route/v1".to_string(),
            "route-key".to_string(),
            "qwen2.5-vl-72b".to_string(),
        )];
        let ep = choose_endpoint(
            Some("http://env:8000/v1".into()),
            Some("env-key".into()),
            None,
            &routes,
        )
        .unwrap();
        assert_eq!(ep.source, "env");
        assert_eq!(ep.model, "gpt-4o-mini");
        assert_eq!(chat_completions_url(&ep.base_url), "http://env:8000/v1/chat/completions");
        // 已带 /chat/completions 不重复拼
        assert_eq!(chat_completions_url("http://x/v1/chat/completions"), "http://x/v1/chat/completions");

        // 没有环境变量时，从已启用路由里挑第一个视觉模型
        let ep2 = choose_endpoint(None, None, None, &routes).unwrap();
        assert_eq!(ep2.source, "route");
        assert_eq!(ep2.model, "qwen2.5-vl-72b");
        assert_eq!(ep2.api_key, "route-key");

        // 只有纯文本模型路由 → config 错误并给出配置指引
        let text_only = vec![(
            "http://route/v1".to_string(),
            "k".to_string(),
            "deepseek-flash".to_string(),
        )];
        let e = choose_endpoint(None, None, None, &text_only).unwrap_err();
        assert_eq!(e.code, "config");
        assert!(e.message.contains("YUHENG_VISION_BASE_URL"), "msg={}", e.message);
    }

    #[test]
    fn extract_content_reads_string_and_parts() {
        let a = yuheng_daemon::json::parse(
            r#"{"choices":[{"message":{"role":"assistant","content":"  你好  "}}]}"#,
        )
        .unwrap();
        assert_eq!(extract_content(&a), "你好");
        let b = yuheng_daemon::json::parse(
            r#"{"choices":[{"message":{"content":[{"type":"text","text":"第一段"},{"type":"text","text":"第二段"}]}}]}"#,
        )
        .unwrap();
        assert_eq!(extract_content(&b), "第一段\n第二段");
        let c = yuheng_daemon::json::parse(r#"{"choices":[]}"#).unwrap();
        assert_eq!(extract_content(&c), "");
    }

    #[test]
    fn image_describe_guards_paths_and_mode_before_endpoint() {
        let root = tmp_root("describe-guard");
        fs::write(root.join("sandbox/uploads/pic.png"), tiny_png()).unwrap();
        fs::write(root.join("sandbox/uploads/a.txt"), "hi").unwrap();
        // 越界 / 非图片 / 目录 / 非法 mode：都在解析视觉端点之前就报错（不依赖本机配置）
        let e = image_describe(&root, &amap(&[("path", "../escape.png")])).unwrap_err();
        assert_eq!(e.code, "path");
        let e = image_describe(&root, &amap(&[("path", "sandbox/uploads/a.txt")])).unwrap_err();
        assert_eq!(e.code, "bad_args");
        let e = image_describe(&root, &amap(&[("path", "sandbox/uploads")])).unwrap_err();
        assert_eq!(e.code, "bad_args");
        let e = image_describe(
            &root,
            &amap(&[("path", "sandbox/uploads/pic.png"), ("mode", "weird")]),
        )
        .unwrap_err();
        assert_eq!(e.code, "bad_args");
        let e = image_describe(&root, &amap(&[("path", "sandbox/uploads/none.png")])).unwrap_err();
        assert_eq!(e.code, "not_found");
        let _ = fs::remove_dir_all(&root);
    }

    fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    #[test]
    fn image_describe_posts_data_url_to_openai_compatible_endpoint() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;
        use std::time::Duration;

        let curl = if cfg!(windows) { "curl.exe" } else { "curl" };
        if std::process::Command::new(curl).arg("--version").output().is_err() {
            return;
        }
        let root = tmp_root("describe-http");
        fs::write(root.join("sandbox/uploads/pic.png"), tiny_png()).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
            let mut buf: Vec<u8> = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end: Option<usize> = None;
            let mut content_len = 0usize;
            loop {
                let n = match stream.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                        if head.contains("expect: 100-continue") {
                            let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                        }
                        for line in head.lines() {
                            if let Some(rest) = line.strip_prefix("content-length:") {
                                content_len = rest.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
                if let Some(he) = header_end {
                    if buf.len() >= he + content_len {
                        break;
                    }
                }
            }
            let he = header_end.unwrap_or(buf.len());
            let body = String::from_utf8_lossy(&buf[he.min(buf.len())..]).to_string();
            let _ = tx.send(body);
            let resp_body = r#"{"id":"mock","choices":[{"index":0,"message":{"role":"assistant","content":"图片文字：你好\n描述：一张测试图"}}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        });

        let env_base = format!("http://{}/v1", addr);
        std::env::set_var("YUHENG_VISION_BASE_URL", &env_base);
        std::env::set_var("YUHENG_VISION_API_KEY", "sk-test");
        std::env::set_var("YUHENG_VISION_MODEL", "mock-vl");
        let args = amap(&[("path", "sandbox/uploads/pic.png"), ("mode", "ocr")]);
        let res = image_describe(&root, &args);
        std::env::remove_var("YUHENG_VISION_BASE_URL");
        std::env::remove_var("YUHENG_VISION_API_KEY");
        std::env::remove_var("YUHENG_VISION_MODEL");

        let out = res.expect("mock 视觉端点应返回成功");
        assert_eq!(
            out.get("text").and_then(|x| x.as_str()),
            Some("图片文字：你好\n描述：一张测试图")
        );
        assert_eq!(out.get("mode").and_then(|x| x.as_str()), Some("ocr"));
        assert_eq!(out.get("model").and_then(|x| x.as_str()), Some("mock-vl"));
        assert_eq!(out.get("endpoint_source").and_then(|x| x.as_str()), Some("env"));
        assert_eq!(out.get("format").and_then(|x| x.as_str()), Some("png"));
        assert_eq!(out.get("width").and_then(|x| x.as_f64()), Some(2.0));

        let body = rx.recv_timeout(Duration::from_secs(10)).unwrap_or_default();
        assert!(body.contains("\"model\":\"mock-vl\""), "body={}", body);
        assert!(body.contains("data:image/png;base64,"), "应带图片 data URL：{}", body);
        assert!(body.contains("逐字提取"), "ocr 模式应使用 OCR 提示词：{}", body);
        let _ = handle.join();
        let _ = fs::remove_dir_all(&root);
    }
}
