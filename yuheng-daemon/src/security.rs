//! 本地服务安全基线：会话 token、一次性审批令牌、同源校验、参数摘要、上传限制。
//!
//! 设计取舍（零第三方依赖）：
//! 1. session token 在 `serve` 启动时生成，只放 HttpOnly + SameSite=Strict Cookie，
//!    页面脚本读不到，跨站请求也不会自动带上；
//! 2. POST 在 token 之外再校验 `Origin` / `Sec-Fetch-Site`（浏览器跨源 fetch 必带其一）；
//! 3. `confirm=1` 只是一句话，真正的写操作凭证是服务端签发的一次性 approval id：
//!    绑定「工具 + 参数摘要 + 过期时间」，核销后立即失效，重放必然失败；
//! 4. 审计摘要用自带的 SHA-256（不引第三方 crate）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const COOKIE_NAME: &str = "yh_session";
pub const MAX_UPLOAD_BYTES: usize = 24 * 1024 * 1024;
pub const ALLOWED_UPLOAD_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "pdf", "txt", "md", "csv", "json", "zip",
    "glb", "gltf", "stl", "obj", "wav", "mp3", "m4a", "ogg", "webm", "mp4",
    "docx", "xlsx", "pptx",
];

pub fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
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

/* ------------------------------ 随机会话 token ------------------------------ */

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

/// 生成 48 位十六进制 session token。用标准库 `RandomState`（OS 随机种子）+
/// 时间 + 进程内计数混合，零依赖；足够本地会话令牌的不可预测性。
pub fn random_token_hex() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let seq = TOKEN_SEQ.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut out = String::with_capacity(48);
    for round in 0..3u64 {
        let state = RandomState::new();
        let mut h = state.build_hasher();
        h.write_u128(nanos);
        h.write_u64(seq);
        h.write_u32(std::process::id());
        h.write_u64(round);
        out.push_str(&format!("{:016x}", h.finish()));
    }
    out
}

pub fn token_matches(expected: &str, got: Option<&str>) -> bool {
    match got {
        Some(g) => !expected.is_empty() && constant_eq(expected, g),
        None => false,
    }
}

/* ------------------------------ Cookie / 同源 ------------------------------ */

/// 从 `Cookie: a=1; yh_session=xxx` 里取指定 cookie。
pub fn parse_cookie(header: &str, name: &str) -> Option<String> {
    for part in header.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if k.trim() == name {
                let v = v.trim().trim_matches('"');
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

pub fn is_same_origin_value(origin: &str, port: u16) -> bool {
    let o = origin.trim().trim_end_matches('/').to_ascii_lowercase();
    if port == 80 {
        return matches!(o.as_str(), "http://127.0.0.1" | "http://localhost" | "http://[::1]");
    }
    let allowed = [
        format!("http://127.0.0.1:{}", port),
        format!("http://localhost:{}", port),
        format!("http://[::1]:{}", port),
    ];
    allowed.iter().any(|x| x == &o)
}

/// 校验 `Origin` 与 `Sec-Fetch-Site`：
/// - 跨站浏览器的 POST 会带 `Origin: http://evil...` 或 `Sec-Fetch-Site: cross-site` → 拒；
/// - 同源页面（或 curl 等无这两个头的本机客户端）通过，后续还要过 token 校验。
pub fn same_origin_ok(origin: Option<&str>, sec_fetch_site: Option<&str>, port: u16) -> bool {
    if let Some(site) = sec_fetch_site {
        let s = site.trim().to_ascii_lowercase();
        if !(s.is_empty() || s == "same-origin" || s == "none") {
            return false;
        }
    }
    match origin.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => true,
        Some("null") => false,
        Some(o) => is_same_origin_value(o, port),
    }
}

/* ------------------------------ 参数摘要 ------------------------------ */

fn is_internal_key(k: &str) -> bool {
    matches!(k, "confirm" | "approval" | "approval_id") || k.starts_with('_')
}

/// 工具 + 参数的规范化摘要：键排序、与 HashMap 顺序无关；一次性审批按它绑定。
pub fn args_digest(tool: &str, args: &HashMap<String, String>) -> String {
    let mut parts: Vec<String> = args
        .iter()
        .filter(|(k, _)| !is_internal_key(k))
        .map(|(k, v)| format!("{}\u{1f}{}", k, v))
        .collect();
    parts.sort();
    let mut buf: Vec<u8> = Vec::new();
    buf.extend_from_slice(tool.as_bytes());
    buf.push(b'\n');
    for p in parts {
        buf.extend_from_slice(p.as_bytes());
        buf.push(b'\n');
    }
    sha256_hex(&buf)
}

/* ------------------------------ 上传限制 ------------------------------ */

/// `/agent/upload` 的扩展名 / 大小限制。返回 (错误码, 说明)。
pub fn validate_upload(filename: &str, size: usize) -> Result<(), (&'static str, String)> {
    if size == 0 {
        return Err(("empty", "文件为空".to_string()));
    }
    if size > MAX_UPLOAD_BYTES {
        return Err((
            "too_large",
            format!(
                "文件 {} 字节，超过上限 {} MB",
                size,
                MAX_UPLOAD_BYTES / 1024 / 1024
            ),
        ));
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext.is_empty() || !ALLOWED_UPLOAD_EXT.iter().any(|x| *x == ext) {
        return Err((
            "ext",
            format!(
                "不支持的文件类型 {}（允许：{}）",
                if ext.is_empty() { "(无扩展名)".to_string() } else { ext },
                ALLOWED_UPLOAD_EXT.join(" / ")
            ),
        ));
    }
    Ok(())
}

/* ------------------------------ 一次性审批令牌 ------------------------------ */

#[derive(Debug, Clone)]
pub struct Approval {
    pub id: String,
    pub tool: String,
    pub digest: String,
    pub created_at: f64,
    pub expires_at: f64,
    /// 0 表示尚未核销
    pub used_at: f64,
    pub note: String,
}

impl Approval {
    pub fn to_json(&self) -> crate::json::Json {
        let mut o = crate::json::Json::obj();
        o.set("id", crate::json::Json::Str(self.id.clone()));
        o.set("tool", crate::json::Json::Str(self.tool.clone()));
        o.set("digest", crate::json::Json::Str(self.digest.clone()));
        o.set("created_at", crate::json::Json::Num(self.created_at));
        o.set("expires_at", crate::json::Json::Num(self.expires_at));
        o.set("used", crate::json::Json::Bool(self.used_at > 0.0));
        o.set("used_at", crate::json::Json::Num(self.used_at));
        o.set("note", crate::json::Json::Str(self.note.clone()));
        o
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalError {
    NotFound,
    Used,
    Expired,
    ToolMismatch,
    Mismatch,
}

impl ApprovalError {
    pub fn code(&self) -> &'static str {
        match self {
            ApprovalError::NotFound => "approval_not_found",
            ApprovalError::Used => "approval_used",
            ApprovalError::Expired => "approval_expired",
            ApprovalError::ToolMismatch => "approval_tool_mismatch",
            ApprovalError::Mismatch => "approval_mismatch",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            ApprovalError::NotFound => "审批令牌不存在",
            ApprovalError::Used => "审批令牌已使用（一次性，不能重放）",
            ApprovalError::Expired => "审批令牌已过期，请重新确认",
            ApprovalError::ToolMismatch => "审批令牌绑定的工具不一致",
            ApprovalError::Mismatch => "审批令牌与本次参数不一致（参数摘要不匹配）",
        }
    }
}

/// 服务端一次性审批令牌表。TTL 默认 120 秒。
pub struct ApprovalStore {
    inner: Mutex<HashMap<String, Approval>>,
    ttl_s: f64,
    seq: AtomicU64,
}

impl ApprovalStore {
    pub fn new(ttl_s: f64) -> Self {
        ApprovalStore {
            inner: Mutex::new(HashMap::new()),
            ttl_s: if ttl_s > 0.0 { ttl_s } else { 120.0 },
            seq: AtomicU64::new(1),
        }
    }

    pub fn issue(
        &self,
        tool: &str,
        args: &HashMap<String, String>,
        note: &str,
    ) -> Approval {
        self.issue_with_now(tool, args, note, now_secs(), None)
    }

    pub fn issue_with_now(
        &self,
        tool: &str,
        args: &HashMap<String, String>,
        note: &str,
        now: f64,
        ttl_override: Option<f64>,
    ) -> Approval {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst);
        let id = format!(
            "ap-{:x}-{:x}-{:x}",
            (now * 1000.0) as u64,
            seq,
            std::process::id()
        );
        let ttl = ttl_override.unwrap_or(self.ttl_s);
        let a = Approval {
            id: id.clone(),
            tool: tool.to_string(),
            digest: args_digest(tool, args),
            created_at: now,
            expires_at: now + ttl,
            used_at: 0.0,
            note: note.to_string(),
        };
        if let Ok(mut map) = self.inner.lock() {
            // 顺手清理过期项，避免表无限长
            map.retain(|_, v| v.used_at == 0.0 && now <= v.expires_at);
            map.insert(id, a.clone());
        }
        a
    }

    pub fn redeem(
        &self,
        id: &str,
        tool: &str,
        args: &HashMap<String, String>,
    ) -> Result<Approval, ApprovalError> {
        self.redeem_at(id, tool, args, now_secs())
    }

    pub fn redeem_at(
        &self,
        id: &str,
        tool: &str,
        args: &HashMap<String, String>,
        now: f64,
    ) -> Result<Approval, ApprovalError> {
        let mut map = self.inner.lock().map_err(|_| ApprovalError::NotFound)?;
        let a = map.get_mut(id).ok_or(ApprovalError::NotFound)?;
        if a.used_at > 0.0 {
            return Err(ApprovalError::Used);
        }
        if now > a.expires_at {
            return Err(ApprovalError::Expired);
        }
        if a.tool != tool {
            return Err(ApprovalError::ToolMismatch);
        }
        if a.digest != args_digest(tool, args) {
            return Err(ApprovalError::Mismatch);
        }
        a.used_at = now;
        Ok(a.clone())
    }

    pub fn revoke(&self, id: &str) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(id);
        }
    }

    pub fn pending_count(&self) -> usize {
        self.inner
            .lock()
            .map(|m| m.values().filter(|a| a.used_at == 0.0).count())
            .unwrap_or(0)
    }
}

/* ------------------------------ SHA-256 ------------------------------ */

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());

    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut s = String::with_capacity(64);
    for b in sha256(data) {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn tokens_are_unique_and_long() {
        let a = random_token_hex();
        let b = random_token_hex();
        assert_eq!(a.len(), 48);
        assert_ne!(a, b);
        assert!(token_matches(&a, Some(&a)));
        assert!(!token_matches(&a, Some(&b)));
        assert!(!token_matches(&a, None));
    }

    #[test]
    fn cookie_parser_picks_named_cookie() {
        let h = "foo=1; yh_session=abc123; bar=2";
        assert_eq!(parse_cookie(h, COOKIE_NAME).as_deref(), Some("abc123"));
        assert_eq!(parse_cookie("foo=1", COOKIE_NAME), None);
    }

    #[test]
    fn origin_and_sec_fetch_site_checks() {
        let port = 7420;
        assert!(same_origin_ok(None, None, port));
        assert!(same_origin_ok(Some("http://127.0.0.1:7420"), Some("same-origin"), port));
        assert!(same_origin_ok(Some("http://localhost:7420"), None, port));
        assert!(!same_origin_ok(Some("http://evil.example"), None, port));
        assert!(!same_origin_ok(Some("http://127.0.0.1:7421"), None, port));
        assert!(!same_origin_ok(None, Some("cross-site"), port));
        assert!(!same_origin_ok(Some("null"), None, port));
    }

    #[test]
    fn digest_is_order_independent_and_param_sensitive() {
        let a = map(&[("path", "deliverables/a.txt"), ("content", "hi")]);
        let mut b = HashMap::new();
        b.insert("content".to_string(), "hi".to_string());
        b.insert("path".to_string(), "deliverables/a.txt".to_string());
        assert_eq!(args_digest("fs.write", &a), args_digest("fs.write", &b));
        let c = map(&[("path", "deliverables/b.txt"), ("content", "hi")]);
        assert_ne!(args_digest("fs.write", &a), args_digest("fs.write", &c));
        assert_ne!(args_digest("fs.write", &a), args_digest("fs.read", &a));
        // confirm / approval / 内部字段不参与摘要
        let d = map(&[
            ("path", "deliverables/a.txt"),
            ("content", "hi"),
            ("confirm", "1"),
            ("approval", "ap-x"),
            ("_approval_source", "ui"),
        ]);
        assert_eq!(args_digest("fs.write", &a), args_digest("fs.write", &d));
    }

    #[test]
    fn approval_is_one_time_and_bound() {
        let store = ApprovalStore::new(60.0);
        let args = map(&[("path", "a.txt"), ("content", "v1")]);
        let a = store.issue_with_now("fs.write", &args, "test", 1000.0, None);
        // 核销一次成功
        let got = store.redeem_at(&a.id, "fs.write", &args, 1001.0).unwrap();
        assert_eq!(got.id, a.id);
        // 第二次重放失败
        assert_eq!(
            store.redeem_at(&a.id, "fs.write", &args, 1002.0).unwrap_err(),
            ApprovalError::Used
        );
    }

    #[test]
    fn approval_rejects_expired_or_tampered() {
        let store = ApprovalStore::new(5.0);
        let args = map(&[("path", "a.txt"), ("content", "v1")]);
        let a = store.issue_with_now("fs.write", &args, "", 1000.0, None);
        // 过期
        assert_eq!(
            store.redeem_at(&a.id, "fs.write", &args, 1006.0).unwrap_err(),
            ApprovalError::Expired
        );
        // 参数被改
        let other = map(&[("path", "b.txt"), ("content", "v1")]);
        let b = store.issue_with_now("fs.write", &args, "", 1000.0, None);
        assert_eq!(
            store.redeem_at(&b.id, "fs.write", &other, 1001.0).unwrap_err(),
            ApprovalError::Mismatch
        );
        // 工具不一致
        assert_eq!(
            store.redeem_at(&b.id, "sandbox.run", &args, 1001.0).unwrap_err(),
            ApprovalError::ToolMismatch
        );
        // 不存在
        assert_eq!(
            store.redeem_at("nope", "fs.write", &args, 1001.0).unwrap_err(),
            ApprovalError::NotFound
        );
    }

    #[test]
    fn upload_validation_enforces_ext_and_size() {
        assert!(validate_upload("a.png", 100).is_ok());
        assert!(validate_upload("a.PDF", 100).is_ok());
        assert!(validate_upload("evil.html", 100).is_err());
        assert!(validate_upload("evil.exe", 100).is_err());
        assert!(validate_upload("noext", 100).is_err());
        assert!(validate_upload("a.png", 0).is_err());
        assert!(validate_upload("a.png", MAX_UPLOAD_BYTES + 1).is_err());
        assert!(validate_upload("a.png", MAX_UPLOAD_BYTES).is_ok());
    }
}
