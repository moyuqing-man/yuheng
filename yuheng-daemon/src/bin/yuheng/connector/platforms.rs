//! 其他平台适配：企微群机器人、通用 Webhook（HMAC 出站 + 验签入站）、邮件 SMTP、本机收件箱。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ToolError;
use crate::json::{self, Json};

use super::secrets;
use super::http;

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

fn constant_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/* ------------------------------ 企业微信 ------------------------------ */

pub fn humanize_wecom(errcode: i64, errmsg: &str) -> String {
    let hint = match errcode {
        93000 => "Webhook 地址无效，或群机器人已被移除/重置，请重新复制群机器人地址",
        45009 => "触发企业微信频率限制，请稍后再试",
        40014 | 42001 | 41001 => "access_token 无效或缺失（自建应用桥接时需要）",
        60020 => "本机 IP 不在企业可信 IP 白名单内",
        _ => return format!("企业微信返回错误（errcode {}）：{}", errcode, if errmsg.is_empty() { "未知错误" } else { errmsg }),
    };
    format!("{}（errcode {}：{}）", hint, errcode, truncate(errmsg, 120))
}

/// 企微群机器人出站：`{"msgtype":"text|markdown","text|markdown":{"content":"..."}}`。
pub fn wecom_send(webhook_url: &str, content: &str, markdown: bool) -> Result<Json, ToolError> {
    if webhook_url.trim().is_empty() {
        return Err(err("wecom_config", "缺少企业微信群机器人 Webhook 地址"));
    }
    let mut body = Json::obj();
    if markdown {
        body.set("msgtype", Json::Str("markdown".into()));
        let mut c = Json::obj();
        c.set("content", Json::Str(truncate(content, 3800)));
        body.set("markdown", c);
    } else {
        body.set("msgtype", Json::Str("text".into()));
        let mut c = Json::obj();
        c.set("content", Json::Str(truncate(content, 1900)));
        body.set("text", c);
    }
    let headers = vec![("Content-Type".to_string(), "application/json; charset=utf-8".to_string())];
    let resp = http::request("POST", webhook_url.trim(), &headers, Some(&body.to_compact()), 15)?;
    let v = json::parse(resp.body.trim()).map_err(|e| {
        err(
            "wecom_bad_response",
            format!("企业微信返回不是 JSON（HTTP {}，{}）：{}", resp.status, e, truncate(resp.body.trim(), 120)),
        )
    })?;
    let code = v.get("errcode").and_then(|x| x.as_f64()).unwrap_or(if resp.status < 300 { 0.0 } else { -1.0 }) as i64;
    if code != 0 {
        let msg = v.get("errmsg").and_then(|x| x.as_str()).unwrap_or("");
        return Err(err("wecom_error", humanize_wecom(code, msg)));
    }
    Ok(v)
}

/* ------------------------------ 通用 Webhook ------------------------------ */

pub fn webhook_signature(secret: &str, ts: &str, body: &str) -> String {
    let mac = crate::team::channel::hmac_sha256(secret.as_bytes(), format!("{}.{}", ts, body).as_bytes());
    format!("sha256={}", secrets::hex_encode(&mac))
}

pub fn render_template(template: &str, title: &str, body: &str, at: &str) -> String {
    let t = template.trim();
    if t.is_empty() {
        let mut o = Json::obj();
        o.set("title", Json::Str(title.to_string()));
        o.set("body", Json::Str(body.to_string()));
        o.set("at", Json::Str(at.to_string()));
        o.set("source", Json::Str("yuheng".into()));
        return o.to_compact();
    }
    t.replace("{{title}}", title).replace("{{body}}", body).replace("{{at}}", at)
}

/// 通用 Webhook 出站：POST 渲染后的正文，带时间戳与 HMAC 签名头。
pub fn webhook_send(
    url: &str,
    secret: &str,
    template: &str,
    title: &str,
    body: &str,
) -> Result<Json, ToolError> {
    if url.trim().is_empty() {
        return Err(err("webhook_config", "缺少接收地址 URL"));
    }
    let ts = format!("{}", crate::team::now_ts() as i64);
    let at = crate::team::iso_local(crate::team::now_ts());
    let rendered = render_template(template, title, body, &at);
    let is_json = rendered.trim_start().starts_with('{') || rendered.trim_start().starts_with('[');
    let mut headers = vec![
        ("Content-Type".to_string(), if is_json { "application/json; charset=utf-8".into() } else { "text/plain; charset=utf-8".into() }),
        ("X-Yuheng-Timestamp".to_string(), ts.clone()),
        ("X-Yuheng-Source".to_string(), "yuheng".to_string()),
    ];
    if !secret.trim().is_empty() {
        headers.push(("X-Yuheng-Signature".to_string(), webhook_signature(secret.trim(), &ts, &rendered)));
    }
    let resp = http::request("POST", url.trim(), &headers, Some(&rendered), 15)?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(err(
            "webhook_error",
            format!("Webhook 接收方返回 HTTP {}：{}", resp.status, truncate(resp.body.trim(), 120)),
        ));
    }
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("status", Json::Num(resp.status as f64));
    out.set("bytes", Json::Num(rendered.len() as f64));
    Ok(out)
}

/// 通用 Webhook 入站验签：±5 分钟时间窗 + HMAC 签名。
pub fn webhook_verify(secret: &str, headers: &HashMap<String, String>, raw: &str) -> Result<(), ToolError> {
    if secret.trim().is_empty() {
        return Err(err("no_secret", "未配置共享密钥，拒绝入站 Webhook"));
    }
    let ts = headers.get("x-yuheng-timestamp").map(|s| s.trim()).unwrap_or("");
    let sig = headers.get("x-yuheng-signature").map(|s| s.trim()).unwrap_or("");
    if ts.is_empty() || sig.is_empty() {
        return Err(err("bad_signature", "缺少 X-Yuheng-Timestamp / X-Yuheng-Signature"));
    }
    let ts_n: i64 = ts.parse().map_err(|_| err("bad_signature", "X-Yuheng-Timestamp 不是整数秒"))?;
    if (crate::team::now_ts() - ts_n as f64).abs() > 300.0 {
        return Err(err("expired", "时间戳超出 ±5 分钟窗口"));
    }
    let expect = webhook_signature(secret.trim(), ts, raw);
    if !constant_eq(&expect, sig) {
        return Err(err("bad_signature", "Webhook 签名不匹配"));
    }
    Ok(())
}

/* ------------------------------ 本机收件箱 ------------------------------ */

pub fn local_inbox_dir(root: &Path) -> PathBuf {
    root.join(".yuheng").join("team").join("inbox").join("local")
}

pub fn local_inbox(root: &Path, title: &str, body: &str, kind: &str) -> Result<Json, ToolError> {
    let dir = local_inbox_dir(root);
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建本机收件箱失败: {}", e)))?;
    let ts = crate::team::now_ts();
    let id = format!("{}_{}", (ts * 1000.0) as i64, secrets::random_hex(3));
    let mut card = Json::obj();
    card.set("v", Json::Num(1.0));
    card.set("id", Json::Str(id.clone()));
    card.set("kind", Json::Str(kind.to_string()));
    card.set("title", Json::Str(title.to_string()));
    card.set("body", Json::Str(body.to_string()));
    card.set("at", Json::Str(crate::team::iso_local(ts)));
    let p = dir.join(format!("{}.json", id));
    fs::write(&p, card.to_pretty()).map_err(|e| err("io", format!("写本机收件箱失败: {}", e)))?;
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("id", Json::Str(id));
    out.set("path", Json::Str(crate::team::rel(root, &p)));
    Ok(out)
}

/// 汇总一条出站摘要文本（给企微/邮件复用）。
pub fn summary_text(title: &str, body: &str) -> String {
    if body.trim().is_empty() {
        title.to_string()
    } else {
        format!("{}\n{}", title, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_sign_and_verify_roundtrip() {
        let ts = format!("{}", crate::team::now_ts() as i64);
        let body = r#"{"title":"t","body":"b"}"#;
        let sig = webhook_signature("s3cret", &ts, body);
        let mut h = HashMap::new();
        h.insert("x-yuheng-timestamp".to_string(), ts);
        h.insert("x-yuheng-signature".to_string(), sig);
        assert!(webhook_verify("s3cret", &h, body).is_ok());
        assert!(webhook_verify("other", &h, body).is_err());
        assert!(webhook_verify("", &h, body).is_err());
    }

    #[test]
    fn template_placeholders() {
        let s = render_template(r#"{"text":"{{title}}: {{body}} @ {{at}}"}"#, "标题", "正文", "2026");
        assert_eq!(s, r#"{"text":"标题: 正文 @ 2026"}"#);
        let d = render_template("", "标题", "正文", "2026");
        assert!(json::parse(&d).is_ok());
    }

    #[test]
    fn local_inbox_writes_file() {
        let dir = std::env::temp_dir().join(format!("yuheng-inbox-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let r = local_inbox(&dir, "测试", "正文", "test").unwrap();
        let rel = r.get("path").and_then(|x| x.as_str()).unwrap();
        assert!(dir.join(rel).is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
