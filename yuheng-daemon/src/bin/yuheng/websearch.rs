//! 联网检索（web 插件）：web.search / web.fetch —— 只查东西，不登录、不写入任何外部服务。
//!
//! 零第三方依赖：
//! - HTTPS 走系统自带 `curl.exe`（与模型接口同一套路），不引入 TLS crate；
//! - 必应 / DuckDuckGo 结果页解析、HTML 转正文、实体解码全部自带；
//! - 抓取前拦截本机与内网地址（含重定向后的地址），避免被诱导访问本地服务。

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};

use yuheng_daemon::json::Json;

use crate::tools::ToolError;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
}

fn arg_usize(args: &HashMap<String, String>, key: &str, default: usize) -> usize {
    args.get(key)
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

fn curl_bin() -> &'static str {
    if cfg!(windows) {
        "curl.exe"
    } else {
        "curl"
    }
}

/* ------------------------------ URL 校验 ------------------------------ */

/// 拆出 origin（`scheme://authority`）与剩余路径，只接受 http/https。
fn split_origin(url: &str) -> Option<(String, String)> {
    let lower = url.to_ascii_lowercase();
    let scheme = if lower.starts_with("https://") {
        "https"
    } else if lower.starts_with("http://") {
        "http"
    } else {
        return None;
    };
    let after = &url[scheme.len() + 3..];
    let end = after
        .find(|c| c == '/' || c == '?' || c == '#')
        .unwrap_or(after.len());
    let authority = &after[..end];
    if authority.is_empty() {
        return None;
    }
    Some((format!("{}://{}", scheme, authority), after[end..].to_string()))
}

fn host_of(url: &str) -> Option<String> {
    let (origin, _) = split_origin(url)?;
    let auth = &origin[origin.find("://")? + 3..];
    let hostport = auth.rsplit('@').next().unwrap_or(auth);
    let host = if hostport.starts_with('[') {
        match hostport.find(']') {
            Some(i) => &hostport[..=i],
            None => hostport,
        }
    } else {
        hostport.split(':').next().unwrap_or(hostport)
    };
    Some(host.to_ascii_lowercase())
}

fn blocked_host(host: &str) -> bool {
    let h = host
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    if h.is_empty() {
        return true;
    }
    if h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h == "::1"
        || h == "::"
        || (h.contains(':')
            && (h.starts_with("fc") || h.starts_with("fd") || h.starts_with("fe80")))
    {
        return true;
    }
    let parts: Vec<&str> = h.split('.').collect();
    if parts.len() == 4 {
        let oct: Vec<u16> = parts.iter().filter_map(|p| p.parse::<u16>().ok()).collect();
        if oct.len() == 4 {
            return oct[0] == 0
                || oct[0] == 10
                || oct[0] == 127
                || (oct[0] == 169 && oct[1] == 254)
                || (oct[0] == 172 && (16..=31).contains(&oct[1]))
                || (oct[0] == 192 && oct[1] == 168)
                || oct[0] >= 224;
        }
    }
    false
}

fn validate_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    split_origin(url).ok_or_else(|| "只支持 http/https 链接".to_string())?;
    let host = host_of(url).ok_or_else(|| "链接没有主机名".to_string())?;
    if blocked_host(&host) {
        return Err(format!("出于安全考虑，不抓取本机/内网地址：{}", host));
    }
    Ok(url.to_string())
}

fn resolve_url(base: &str, loc: &str) -> Option<String> {
    let loc = loc.trim();
    if loc.is_empty() {
        return None;
    }
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return Some(loc.to_string());
    }
    let (origin, rest) = split_origin(base)?;
    if loc.starts_with("//") {
        let scheme = origin.split("://").next().unwrap_or("https");
        return Some(format!("{}:{}", scheme, loc));
    }
    if loc.starts_with('/') {
        return Some(format!("{}{}", origin, loc));
    }
    let path = rest.split('?').next().unwrap_or("/");
    let dir = match path.rfind('/') {
        Some(i) => &path[..=i],
        None => "/",
    };
    Some(format!("{}{}{}", origin, dir, loc))
}

/* ------------------------------ 抓取 ------------------------------ */

/// 单次 GET（不跟 3xx）：返回 (状态码, Location 头, 响应体字节)。重定向由调用方逐跳校验后再跟。
fn curl_once(url: &str) -> Result<(u16, Option<String>, Vec<u8>), String> {
    let out = Command::new(curl_bin())
        .arg("-sS")
        .arg("-i")
        .arg("--connect-timeout")
        .arg("8")
        .arg("--max-time")
        .arg("20")
        .arg("--max-filesize")
        .arg("3000000")
        .arg("-A")
        .arg("Mozilla/5.0 (Windows NT 10.0; Win64; x64) YuhengBot/0.3")
        .arg("-H")
        .arg("Accept-Language: zh-CN,zh;q=0.9,en;q=0.8")
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("调用 curl 失败（系统应自带 curl.exe）: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "curl 退出码 {:?}: {}",
            out.status.code(),
            err.trim().chars().take(300).collect::<String>()
        ));
    }
    let raw = out.stdout;
    let (head_bytes, body) = if let Some(pos) = find_bytes(&raw, b"\r\n\r\n") {
        (&raw[..pos], &raw[pos + 4..])
    } else if let Some(pos) = find_bytes(&raw, b"\n\n") {
        (&raw[..pos], &raw[pos + 2..])
    } else {
        (&raw[..], &raw[raw.len()..])
    };
    let head = String::from_utf8_lossy(head_bytes);
    let mut status: u16 = 0;
    let mut location: Option<String> = None;
    for (i, line) in head.lines().enumerate() {
        if i == 0 {
            status = line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("Location:").or_else(|| line.strip_prefix("location:")) {
            location = Some(v.trim().to_string());
        }
    }
    Ok((status, location, body.to_vec()))
}

fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// 抓公开页面：最多跟 5 次重定向，每一跳都重新做本机/内网校验。
fn fetch_public(url: &str) -> Result<(String, u16, Vec<u8>), String> {
    let mut cur = validate_url(url)?;
    for _ in 0..5 {
        let (status, loc, body) = curl_once(&cur)?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(l) = loc {
                let next = resolve_url(&cur, &l).ok_or_else(|| "重定向地址无法解析".to_string())?;
                cur = validate_url(&next)?;
                continue;
            }
        }
        return Ok((cur, status, body));
    }
    Err("重定向次数过多".to_string())
}

/* ------------------------------ 文本处理 ------------------------------ */

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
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

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s.as_bytes()[i] == b'&' {
            if let Some(rel) = s[i..].find(';') {
                let semi = i + rel;
                let ent = &s[i + 1..semi];
                if ent.len() <= 10 && !ent.is_empty() {
                    let rep: Option<String> = match ent {
                        "amp" => Some("&".into()),
                        "lt" => Some("<".into()),
                        "gt" => Some(">".into()),
                        "quot" => Some("\"".into()),
                        "apos" | "#39" => Some("'".into()),
                        "nbsp" | "ensp" | "emsp" => Some(" ".into()),
                        "hellip" => Some("…".into()),
                        "mdash" => Some("—".into()),
                        "ndash" => Some("–".into()),
                        "middot" => Some("·".into()),
                        "ldquo" => Some("“".into()),
                        "rdquo" => Some("”".into()),
                        "lsquo" => Some("‘".into()),
                        "rsquo" => Some("’".into()),
                        "copy" => Some("©".into()),
                        _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                            u32::from_str_radix(&ent[2..], 16)
                                .ok()
                                .and_then(char::from_u32)
                                .map(|c| c.to_string())
                        }
                        _ if ent.starts_with('#') => ent[1..]
                            .parse::<u32>()
                            .ok()
                            .and_then(char::from_u32)
                            .map(|c| c.to_string()),
                        _ => None,
                    };
                    if let Some(r) = rep {
                        out.push_str(&r);
                        i = semi + 1;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        if ch == '<' {
            in_tag = true;
            continue;
        }
        if ch == '>' {
            in_tag = false;
            out.push(' ');
            continue;
        }
        if !in_tag {
            out.push(ch);
        }
    }
    out
}

fn clean_inline(s: &str) -> String {
    decode_entities(&strip_tags(s))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn remove_block(html: &str, tag: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{}", tag);
    let close = format!("</{}", tag);
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    while let Some(p) = lower[i..].find(&open) {
        let start = i + p;
        out.push_str(&html[i..start]);
        match lower[start..].find(&close) {
            Some(c) => {
                let end_tag = start + c;
                let end = lower[end_tag..]
                    .find('>')
                    .map(|x| end_tag + x + 1)
                    .unwrap_or(lower.len());
                i = end;
            }
            None => {
                i = html.len();
                break;
            }
        }
    }
    if i < html.len() {
        out.push_str(&html[i..]);
    }
    out
}

fn remove_comments(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(a) = rest.find("<!--") {
        out.push_str(&rest[..a]);
        match rest[a..].find("-->") {
            Some(b) => rest = &rest[a + b + 3..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// HTML → 可读纯文本：去脚本/样式/注释，块级标签换行，解码实体，压缩空行。
fn html_to_text(html: &str) -> String {
    let mut h = remove_comments(html);
    for tag in ["script", "style", "noscript", "svg"] {
        h = remove_block(&h, tag);
    }
    let mut out = String::new();
    let mut tag = String::new();
    let mut in_tag = false;
    for ch in h.chars() {
        if in_tag {
            if ch == '>' {
                let t = tag.trim().to_ascii_lowercase();
                let name = t
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("");
                let is_break = name == "br"
                    || (t.starts_with('/')
                        && matches!(
                            name,
                            "p" | "div"
                                | "li"
                                | "ul"
                                | "ol"
                                | "h1"
                                | "h2"
                                | "h3"
                                | "h4"
                                | "h5"
                                | "h6"
                                | "tr"
                                | "table"
                                | "section"
                                | "article"
                                | "header"
                                | "footer"
                                | "blockquote"
                                | "pre"
                        ));
                out.push(if is_break { '\n' } else { ' ' });
                tag.clear();
                in_tag = false;
            } else {
                tag.push(ch);
            }
        } else if ch == '<' {
            in_tag = true;
        } else {
            out.push(ch);
        }
    }
    let decoded = decode_entities(&out);
    let mut lines: Vec<String> = Vec::new();
    for line in decoded.lines() {
        let t = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() {
            if lines.last().map(|l: &String| !l.is_empty()).unwrap_or(false) {
                lines.push(String::new());
            }
        } else {
            lines.push(t);
        }
    }
    lines.join("\n").trim().to_string()
}

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'-' | b'+' => Some(62),
            b'_' | b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for b in bytes {
        let v = val(b)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// 必应偶尔把结果链接包成 `/ck/a?...&u=a1<base64url>`，这里还原真实地址。
fn decode_bing_redirect(href: &str) -> String {
    if href.contains("bing.com/ck/a") || href.starts_with("/ck/a") {
        if let Some(pos) = href.find("u=a1") {
            let rest = &href[pos + 4..];
            let b64: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if let Some(bytes) = b64url_decode(&b64) {
                if let Ok(s) = String::from_utf8(bytes) {
                    if s.starts_with("http") {
                        return s;
                    }
                }
            }
        }
    }
    href.to_string()
}

/* ------------------------------ 结果页解析 ------------------------------ */

fn parse_bing(html: &str, limit: usize) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut from = 0usize;
    while out.len() < limit {
        let Some(rel) = html[from..].find("class=\"b_algo\"") else {
            break;
        };
        let start = from + rel;
        let next = html[start + 10..]
            .find("class=\"b_algo\"")
            .map(|x| start + 10 + x)
            .unwrap_or(html.len());
        let block = &html[start..next.min(start + 20000)];
        from = if next > start { next } else { html.len() };

        let Some(h2s) = block.find("<h2") else { continue };
        let Some(h2e_rel) = block[h2s..].find("</h2>") else {
            continue;
        };
        let h2 = &block[h2s..h2s + h2e_rel + 5];
        let Some(ae) = h2.find("<a ") else { continue };
        let a = &h2[ae..];
        let Some(hp) = a.find("href=\"") else { continue };
        let hrest = &a[hp + 6..];
        let Some(he) = hrest.find('"') else { continue };
        let raw_href = &hrest[..he];
        let url = decode_bing_redirect(&decode_entities(raw_href));
        let after_href = &hrest[he + 1..];
        let Some(gt) = after_href.find('>') else { continue };
        let text_start = hp + 6 + he + 1 + gt + 1;
        let Some(te) = a[text_start..].find("</a>") else {
            continue;
        };
        let title = clean_inline(&a[text_start..text_start + te]);
        let after_h2 = &block[h2s + h2e_rel + 5..];
        let snippet = match after_h2.find("<p") {
            Some(ps) => {
                let p = &after_h2[ps..];
                match p.find('>') {
                    Some(g2) => {
                        let body = &p[g2 + 1..];
                        match body.find("</p>") {
                            Some(pe) => clean_inline(&body[..pe]),
                            None => String::new(),
                        }
                    }
                    None => String::new(),
                }
            }
            None => String::new(),
        };
        if url.starts_with("http")
            && !title.is_empty()
            && !out.iter().any(|(_, u, _)| u == &url)
        {
            out.push((title, url, snippet));
        }
    }
    out
}

fn parse_ddg(html: &str, limit: usize) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    let mut from = 0usize;
    while out.len() < limit {
        let Some(rel) = html[from..].find("class=\"result__a\"") else {
            break;
        };
        let start = from + rel;
        let slice = &html[start..];
        let Some(href_rel) = slice.find("href=\"") else {
            from = start + 10;
            continue;
        };
        let hrest = &slice[href_rel + 6..];
        let Some(he) = hrest.find('"') else { break };
        let mut url = hrest[..he].to_string();
        if let Some(pos) = url.find("uddg=") {
            let enc = &url[pos + 5..];
            let enc = enc.split('&').next().unwrap_or(enc);
            if let Some(dec) = percent_decode(enc) {
                url = dec;
            }
        }
        if url.starts_with("//") {
            url = format!("https:{}", url);
        }
        let after_href = &hrest[he + 1..];
        let Some(gt) = after_href.find('>') else {
            from = start + 10;
            continue;
        };
        let text_start = href_rel + 6 + he + 1 + gt + 1;
        let Some(te) = slice[text_start..].find("</a>") else {
            break;
        };
        let title = clean_inline(&slice[text_start..text_start + te]);
        let snippet = match slice[text_start + te..].find("result__snippet") {
            Some(ss) => {
                let s2 = &slice[text_start + te + ss..];
                match s2.find('>') {
                    Some(g2) => {
                        let body = &s2[g2 + 1..];
                        let end = body
                            .find("</a>")
                            .or_else(|| body.find("</div>"))
                            .unwrap_or(body.len().min(400));
                        clean_inline(&body[..end])
                    }
                    None => String::new(),
                }
            }
            None => String::new(),
        };
        if url.starts_with("http") && !title.is_empty() {
            out.push((title, url, snippet));
        }
        from = start + text_start + te;
    }
    out
}

/* ------------------------------ 工具入口 ------------------------------ */

/// `web.search`：按关键词搜公开网页（只读，不写盘）。
pub fn web_search(_root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let query = arg(args, "query")
        .ok_or_else(|| terr("bad_args", "缺少 query"))?
        .trim()
        .to_string();
    let count = arg_usize(args, "count", 8).clamp(1, 20);
    let engine = arg(args, "engine").unwrap_or("auto").to_ascii_lowercase();
    let mut errors: Vec<String> = Vec::new();
    let mut picked: Option<(&'static str, Vec<(String, String, String)>)> = None;

    if engine.is_empty() || engine == "auto" || engine == "bing" {
        let url = format!(
            "https://cn.bing.com/search?q={}&count={}&setlang=zh-CN",
            url_encode(&query),
            count
        );
        match fetch_public(&url) {
            Ok((_, status, body)) if (200..300).contains(&status) => {
                let html = String::from_utf8_lossy(&body);
                let res = parse_bing(&html, count);
                if res.is_empty() {
                    errors.push(format!("bing: 页面回来了但没解析出结果（HTTP {}，可能被验证码/改版）", status));
                } else {
                    picked = Some(("bing", res));
                }
            }
            Ok((_, status, _)) => errors.push(format!("bing: HTTP {}", status)),
            Err(e) => errors.push(format!("bing: {}", e)),
        }
    }
    if picked.is_none() && (engine.is_empty() || engine == "auto" || engine == "ddg") {
        let url = format!("https://html.duckduckgo.com/html/?q={}", url_encode(&query));
        match fetch_public(&url) {
            Ok((_, status, body)) if (200..300).contains(&status) => {
                let html = String::from_utf8_lossy(&body);
                let res = parse_ddg(&html, count);
                if res.is_empty() {
                    errors.push(format!("ddg: 页面回来了但没解析出结果（HTTP {}）", status));
                } else {
                    picked = Some(("duckduckgo", res));
                }
            }
            Ok((_, status, _)) => errors.push(format!("ddg: HTTP {}", status)),
            Err(e) => errors.push(format!("ddg: {}", e)),
        }
    }

    let Some((engine_name, list)) = picked else {
        return Err(terr(
            "net",
            format!(
                "联网搜索失败（{}）；请如实告诉用户搜索不可用，不要编造结果",
                errors.join("；")
            ),
        ));
    };
    let results: Vec<Json> = list
        .into_iter()
        .map(|(title, url, snippet)| {
            let mut o = Json::obj();
            o.set("title", Json::Str(title));
            o.set("url", Json::Str(url));
            o.set("snippet", Json::Str(snippet));
            o
        })
        .collect();
    let n = results.len();
    let mut out = Json::obj();
    out.set("query", Json::Str(query));
    out.set("engine", Json::Str(engine_name.into()));
    out.set("count", Json::Num(n as f64));
    out.set("results", Json::Arr(results));
    out.set(
        "note",
        Json::Str("结果来自公开搜索引擎页面，只是摘要；需要原文细节时用 web.fetch 读对应 url；回答里请给出 url 来源。".into()),
    );
    if !errors.is_empty() {
        out.set(
            "fallback_errors",
            Json::Arr(errors.into_iter().map(Json::Str).collect()),
        );
    }
    Ok(out)
}

/// `web.fetch`：抓公开网页并转成纯文本（只读，不写盘）。
pub fn web_fetch(_root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let raw = arg(args, "url").ok_or_else(|| terr("bad_args", "缺少 url"))?.trim();
    let url = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{}", raw)
    };
    let max_chars = arg_usize(args, "max_chars", 6000).clamp(500, 20000);
    let (final_url, status, body) =
        fetch_public(&url).map_err(|e| terr("net", format!("读取网页失败：{}", e)))?;
    if status >= 400 {
        return Err(terr(
            "net",
            format!("网页返回 HTTP {}：{}", status, final_url),
        ));
    }
    if body.contains(&0u8) {
        return Err(terr(
            "net",
            format!("这个链接不是文本网页（含二进制内容）：{}", final_url),
        ));
    }
    let text_all = String::from_utf8_lossy(&body);
    let lower = text_all.to_ascii_lowercase();
    let is_html =
        lower.contains("<html") || lower.contains("<!doctype") || lower.contains("<body");
    let full = if is_html {
        html_to_text(&text_all)
    } else {
        text_all.trim().to_string()
    };
    let chars_total = full.chars().count();
    let truncated = chars_total > max_chars;
    let text: String = full.chars().take(max_chars).collect();
    let mut out = Json::obj();
    out.set("url", Json::Str(url));
    out.set("final_url", Json::Str(final_url));
    out.set("status", Json::Num(status as f64));
    out.set("chars", Json::Num(chars_total as f64));
    out.set("truncated", Json::Bool(truncated));
    out.set("text", Json::Str(text));
    out.set(
        "note",
        Json::Str("正文由网页 HTML 抽取为纯文本；引用时请写 final_url。".into()),
    );
    Ok(out)
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn url_encode_handles_chinese_and_spaces() {
        assert_eq!(url_encode("rust lang"), "rust%20lang");
        assert_eq!(url_encode("充电板"), "%E5%85%85%E7%94%B5%E6%9D%BF");
    }

    #[test]
    fn validate_url_blocks_local_private_and_non_http() {
        for bad in [
            "http://127.0.0.1:7431/health",
            "http://localhost:8080/",
            "http://192.168.1.5/admin",
            "http://10.0.0.1/",
            "http://172.20.1.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/",
            "file:///C:/Windows/win.ini",
            "ftp://example.com/a",
        ] {
            assert!(validate_url(bad).is_err(), "应拒绝：{}", bad);
        }
        assert_eq!(
            validate_url("https://example.com/a?b=1").unwrap(),
            "https://example.com/a?b=1"
        );
    }

    #[test]
    fn resolve_url_handles_absolute_root_and_relative() {
        let base = "https://example.com/docs/page.html?x=1";
        assert_eq!(
            resolve_url(base, "https://other.org/z").unwrap(),
            "https://other.org/z"
        );
        assert_eq!(resolve_url(base, "/new").unwrap(), "https://example.com/new");
        assert_eq!(
            resolve_url(base, "sub/a.html").unwrap(),
            "https://example.com/docs/sub/a.html"
        );
        assert_eq!(
            resolve_url(base, "//cdn.example.com/x").unwrap(),
            "https://cdn.example.com/x"
        );
    }

    #[test]
    fn parse_bing_extracts_title_url_snippet() {
        let html = r#"
        <ol id="b_results">
        <li class="b_algo" data-id iid=SERP.1>
          <h2><a target="_blank" href="https://rust-lang.org/zh-CN/"><strong>Rust</strong> 程序设计语言</a></h2>
          <p class="b_lineclamp2">1 天前&#0183;&#0183;生产环境中的<strong> Rust</strong> 已被广泛使用&hellip;<a href="x">阅读更多</a></p>
        </li>
        <li class="b_algo">
          <h2><a href="https://www.bing.com/ck/a?u=a1aHR0cHM6Ly9leGFtcGxlLmNvbS9wYWdl&ntb=1">示例 &amp; 文档</a></h2>
          <p>第二<strong>条</strong>摘要</p>
        </li>
        </ol>"#;
        let res = parse_bing(html, 8);
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].0, "Rust 程序设计语言");
        assert_eq!(res[0].1, "https://rust-lang.org/zh-CN/");
        assert!(res[0].2.contains("生产环境中的 Rust 已被广泛使用…"), "snippet={}", res[0].2);
        assert_eq!(res[1].0, "示例 & 文档");
        assert_eq!(res[1].1, "https://example.com/page");
        assert_eq!(res[1].2, "第二 条 摘要");
    }

    #[test]
    fn html_to_text_drops_scripts_and_keeps_blocks() {
        let html = r#"<!doctype html><html><head><title>t</title><style>.x{color:red}</style>
        <script>alert("no")</script></head><body><h1>标题</h1><p>第一段 <b>加粗</b> &nbsp;结束</p>
        <!-- 注释 --><div>第二段<br>换行</div><noscript>别显示</noscript></body></html>"#;
        let text = html_to_text(html);
        assert!(!text.contains("alert"), "text={}", text);
        assert!(!text.contains("color:red"));
        assert!(!text.contains("注释"));
        assert!(!text.contains("别显示"));
        assert!(text.contains("标题"));
        assert!(text.contains("第一段 加粗 结束"));
        assert!(text.contains("第二段"));
        assert!(text.contains("换行"));
    }

    #[test]
    fn parse_ddg_extracts_results() {
        let html = r#"
        <div class="result">
          <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa&amp;rut=1">Example <b>A</b></a>
          <a class="result__snippet">摘要一 &amp; 说明</a>
        </div>"#;
        let res = parse_ddg(html, 5);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].0, "Example A");
        assert_eq!(res[0].1, "https://example.com/a");
        assert_eq!(res[0].2, "摘要一 & 说明");
    }

    #[test]
    fn b64_and_bing_redirect_decode() {
        assert_eq!(
            decode_bing_redirect("https://www.bing.com/ck/a?u=a1aHR0cHM6Ly9leGFtcGxlLmNvbS9wYWdl&ntb=1"),
            "https://example.com/page"
        );
        assert_eq!(decode_bing_redirect("https://plain.example/x"), "https://plain.example/x");
    }

    #[test]
    fn fetch_rejects_loopback_before_touching_network() {
        let root = std::env::temp_dir();
        let err = web_fetch(&root, &amap(&[("url", "http://127.0.0.1:7431/health")])).unwrap_err();
        assert_eq!(err.code, "net");
        assert!(err.message.contains("本机/内网"), "err={}", err.message);
        let err = web_search(&root, &amap(&[("query", "x"), ("engine", "file")])).unwrap_err();
        // engine=file 既不匹配 bing 也不匹配 ddg → 直接报搜索失败，不发请求
        assert_eq!(err.code, "net");
    }
}
