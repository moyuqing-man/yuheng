//! 零 crate 外部请求：HTTPS 走系统自带 curl.exe（与 agent.rs 同一路数），SMTP 也走 curl。
//!
//! 这样内核不引入 TLS/HTTP 依赖，单元测试用本地 127.0.0.1 mock HTTP 服务即可闭环。

use std::io::Write;
use std::process::{Command, Stdio};

use crate::error::ToolError;
use crate::json::{self, Json};

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn truncate(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        chars[..n].iter().collect::<String>() + "…"
    }
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

pub fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

#[derive(Debug, Clone)]
pub struct HttpResp {
    pub status: u16,
    pub body: String,
}

fn curl_bin() -> &'static str {
    if cfg!(windows) {
        "curl.exe"
    } else {
        "curl"
    }
}

/// 发一个 HTTP(S) 请求。网络层失败返回 `Err("net")`；HTTP 非 2xx 仍返回 `Ok(HttpResp)` 交给调用方解析/人话化。
pub fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    timeout_secs: u64,
) -> Result<HttpResp, ToolError> {
    if url.trim().is_empty() {
        return Err(err("net", "请求地址为空"));
    }
    // 只允许 http/https，避免 curl 解释成 file:// 之类的本地协议
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(err("net", format!("只支持 http/https 地址: {}", truncate(url, 80))));
    }
    let timeout = timeout_secs.clamp(2, 60);
    let mut cmd = Command::new(curl_bin());
    cmd.arg("-sS")
        .arg("-X")
        .arg(method)
        .arg("--max-time")
        .arg(timeout.to_string())
        .arg("-H")
        .arg("Expect:")
        .arg("-w")
        .arg("\n%{http_code}");
    for (k, v) in headers {
        cmd.arg("-H").arg(format!("{}: {}", k, v));
    }
    // 请求体写临时文件再 @file：curl 能带准确 Content-Length（@- 在未知长度时会用 chunked，
    // 本机 mock 服务/部分网关不友好）。
    let mut tmp_body: Option<std::path::PathBuf> = None;
    if let Some(b) = body {
        let p = std::env::temp_dir().join(format!(
            "yuheng_req_{}_{}.bin",
            std::process::id(),
            crate::connector::secrets::random_hex(4)
        ));
        std::fs::write(&p, b.as_bytes())
            .map_err(|e| err("io", format!("写请求临时文件失败: {}", e)))?;
        cmd.arg("--data-binary").arg(format!("@{}", p.display()));
        tmp_body = Some(p);
    }
    cmd.arg("--").arg(url);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let out = cmd
        .output()
        .map_err(|e| err("net", format!("调用 curl 失败（系统应自带 curl.exe）: {}", e)))?;
    if let Some(p) = tmp_body {
        let _ = std::fs::remove_file(p);
    }
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let (resp_body, code_text) = match text.rsplit_once('\n') {
        Some((b, c)) => (b.to_string(), c.trim().to_string()),
        None => (String::new(), text.trim().to_string()),
    };
    let status: u16 = code_text.parse().unwrap_or(0);
    if status == 0 {
        return Err(err(
            "net",
            format!(
                "网络请求失败（curl 退出码 {}）：{}",
                out.status.code().unwrap_or(-1),
                truncate(if stderr.is_empty() { "无响应" } else { &stderr }, 240)
            ),
        ));
    }
    Ok(HttpResp {
        status,
        body: resp_body,
    })
}

pub fn request_json(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    timeout_secs: u64,
) -> Result<(u16, Json), ToolError> {
    let resp = request(method, url, headers, body, timeout_secs)?;
    let v = json::parse(resp.body.trim()).map_err(|e| {
        err(
            "bad_response",
            format!(
                "平台返回不是 JSON（HTTP {}，{}）：{}",
                resp.status,
                e,
                truncate(resp.body.trim(), 160)
            ),
        )
    })?;
    Ok((resp.status, v))
}

/* ------------------------------ SMTP（curl） ------------------------------ */

#[derive(Debug, Clone)]
pub struct SmtpCfg {
    pub host: String,
    pub port: u16,
    /// ssl（465 隐式 TLS）/ starttls（587）/ plain（25 或本地 mock）
    pub security: String,
    pub username: String,
    pub password: String,
    pub from: String,
    pub to: String,
}

/// 构造 RFC 5322 邮件文本（UTF-8 正文 base64，主题 RFC2047 编码，避免中文乱码）。
pub fn build_mail(from: &str, to: &str, subject: &str, body_text: &str) -> String {
    use crate::connector::secrets::b64_encode;
    let subject_enc = format!("=?UTF-8?B?{}?=", b64_encode(subject.as_bytes()));
    let body_b64 = b64_encode(body_text.as_bytes());
    let mut wrapped = String::new();
    for chunk in body_b64.as_bytes().chunks(76) {
        wrapped.push_str(&String::from_utf8_lossy(chunk));
        wrapped.push_str("\r\n");
    }
    format!(
        "From: {}\r\nTo: {}\r\nSubject: {}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\nDate: {}\r\n\r\n{}",
        from,
        to,
        subject_enc,
        http_date_now(),
        wrapped
    )
}

fn http_date_now() -> String {
    // 仅用于邮件头；取固定格式即可（不参与校验）
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("Thu, 01 Jan 1970 00:00:00 +0000 (epoch {})", secs)
}

/// 通过 curl 发 SMTP 邮件。错误人话化，绝不把授权码写进日志/错误信息。
pub fn send_smtp(cfg: &SmtpCfg, subject: &str, body_text: &str, to_override: Option<&str>) -> Result<(), ToolError> {
    if cfg.host.trim().is_empty() {
        return Err(err("smtp_config", "缺少 SMTP 服务器地址"));
    }
    let to = to_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| cfg.to.trim().to_string());
    if to.is_empty() {
        return Err(err("smtp_config", "缺少收件人地址（to）"));
    }
    if cfg.from.trim().is_empty() {
        return Err(err("smtp_config", "缺少发件人地址（from）"));
    }
    let port = if cfg.port == 0 {
        match cfg.security.as_str() {
            "ssl" => 465,
            "starttls" => 587,
            _ => 25,
        }
    } else {
        cfg.port
    };
    let scheme = if cfg.security == "ssl" { "smtps" } else { "smtp" };
    let url = format!("{}://{}:{}", scheme, cfg.host.trim(), port);

    let mail = build_mail(cfg.from.trim(), &to, subject, body_text);
    let tmp = std::env::temp_dir().join(format!(
        "yuheng_mail_{}_{}.eml",
        std::process::id(),
        crate::connector::secrets::random_hex(4)
    ));
    std::fs::write(&tmp, mail.as_bytes()).map_err(|e| err("io", format!("写临时邮件失败: {}", e)))?;

    let mut cmd = Command::new(curl_bin());
    cmd.arg("-sS")
        .arg("--max-time")
        .arg("25")
        .arg("--url")
        .arg(&url)
        .arg("--mail-from")
        .arg(cfg.from.trim())
        .arg("--mail-rcpt")
        .arg(&to)
        .arg("--upload-file")
        .arg(&tmp);
    if cfg.security == "starttls" {
        cmd.arg("--ssl-reqd");
    }
    if !cfg.username.trim().is_empty() {
        cmd.arg("-u").arg(format!("{}:{}", cfg.username.trim(), cfg.password));
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd
        .output()
        .map_err(|e| err("net", format!("调用 curl 发信失败: {}", e)))?;
    let _ = std::fs::remove_file(&tmp);
    if !out.status.success() {
        let se = String::from_utf8_lossy(&out.stderr);
        let se = if se.contains(&cfg.password) && !cfg.password.is_empty() {
            "（已脱敏）".to_string()
        } else {
            truncate(se.trim(), 240)
        };
        return Err(err(
            "smtp",
            format!(
                "SMTP 发信失败（退出码 {}）：{}。请检查服务器/端口/加密方式，以及授权码是否有效。",
                out.status.code().unwrap_or(-1),
                se
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_encode_escapes() {
        assert_eq!(form_encode(&[("a", "b c"), ("x", "1/2")]), "a=b%20c&x=1%2F2");
    }

    #[test]
    fn mail_has_encoded_subject_and_body() {
        let m = build_mail("a@example.com", "b@example.com", "询价单 RFQ", "你好，报价");
        assert!(m.contains("From: a@example.com"));
        assert!(m.contains("Subject: =?UTF-8?B?"));
        assert!(m.contains("Content-Transfer-Encoding: base64"));
        assert!(!m.contains("你好，报价"));
    }
}
