//! 通道与授权板（PLAN_v1 §11）。
//!
//! 边界：内核只做「出站卡片入队 + 入站回调验签」，不实现各家 IM 的网络协议。
//! 出站卡片写成文件（`.yuheng/team/outbox/<channel_id>/<outbox_id>.json`），
//! 由外部桥接程序取走投递；入站回调走 `POST /channel/callback/<token>`，
//! 校验 HMAC-SHA256 签名 + ±5 分钟时间窗 + `reply_id` 幂等。
//!
//! 凭据不进项目目录：落在 `%LOCALAPPDATA%\yuheng\channels.json`，读接口只回掩码。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::{self, Json};

use crate::team::{self, decision, repo};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

pub const KINDS: [&str; 6] = ["feishu", "wecom", "douyin", "webhook", "email", "local"];
const REPLAY_WINDOW_S: f64 = 300.0;

/* ------------------------------ SHA-256 / HMAC ------------------------------ */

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

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    for b in k.iter() {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(msg);
    let ih = sha256(&inner);
    let mut outer = Vec::with_capacity(96);
    for b in k.iter() {
        outer.push(b ^ 0x5c);
    }
    outer.extend_from_slice(&ih);
    sha256(&outer)
}

/// 回调签名口径（外部桥接照这个算）：`hex(hmac_sha256(secret, "<ts>.<body>"))`。
pub fn sign(secret: &str, ts: i64, body: &str) -> String {
    hex(&hmac_sha256(secret.as_bytes(), format!("{}.{}", ts, body).as_bytes()))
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

/* ------------------------------ 凭据文件 ------------------------------ */

#[cfg(test)]
thread_local! {
    static TEST_CHANNELS_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub fn set_test_channels_path(p: Option<PathBuf>) {
    TEST_CHANNELS_PATH.with(|c| *c.borrow_mut() = p);
}

#[cfg(test)]
pub fn test_channels_path() -> Option<PathBuf> {
    TEST_CHANNELS_PATH.with(|c| c.borrow().clone())
}

pub fn channels_path() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = test_channels_path() {
        return p;
    }
    crate::legacy::user_dirs()
        .into_iter()
        .next()
        .map(|d| d.join("channels.json"))
        .unwrap_or_else(|| Path::new(".").join("yuheng").join("channels.json"))
}

fn read_secrets() -> Json {
    let mut p = channels_path();
    #[cfg(test)]
    let allow_legacy_fallback = test_channels_path().is_none();
    #[cfg(not(test))]
    let allow_legacy_fallback = true;
    if !p.is_file() && allow_legacy_fallback {
        // 旧目录只读兼容 1 个版本；测试显式隔离时不得回退真实旧目录。
        for d in crate::legacy::legacy_user_dirs() {
            let cand = d.join("channels.json");
            if cand.is_file() {
                p = cand;
                break;
            }
        }
    }
    fs::read_to_string(&p)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        .filter(|v| matches!(v, Json::Obj(_)))
        .unwrap_or_else(|| {
            let mut o = Json::obj();
            o.set("v", Json::Num(1.0));
            o.set("seed", Json::Str(random_seed()));
            o.set("refs", Json::obj());
            o
        })
}

fn write_secrets(v: &Json) -> Result<(), ToolError> {
    let p = channels_path();
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| err("io", format!("建凭据目录失败: {}", e)))?;
    }
    fs::write(&p, v.to_pretty()).map_err(|e| err("io", format!("写凭据失败: {}", e)))
}

/// 零依赖随机源：时间纳秒 + 栈地址 + 进程号，够生成 token，不当密码学随机数。
fn random_seed() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stack = &nanos as *const u128 as usize;
    hex(&sha256(
        format!("{}|{}|{}", nanos, stack, std::process::id()).as_bytes(),
    ))
}

fn seed_of(v: &Json) -> String {
    v.get("seed")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(random_seed)
}

fn make_token(seed: &str, secret_ref: &str) -> String {
    hex(&sha256(format!("{}|{}", seed, secret_ref).as_bytes()))[..32].to_string()
}

fn ref_entry(v: &Json, reference: &str) -> Option<Json> {
    v.get("refs").and_then(|x| x.get(reference)).cloned()
}

fn set_ref(secret_ref: &str, secret: &str, token: &str) -> Result<(), ToolError> {
    let mut v = read_secrets();
    let seed = seed_of(&v);
    v.set("seed", Json::Str(seed.clone()));
    let mut e = Json::obj();
    e.set("secret", Json::Str(secret.to_string()));
    e.set("token", Json::Str(if token.is_empty() {
        make_token(&seed, secret_ref)
    } else {
        token.to_string()
    }));
    e.set("at", Json::Num(team::now_ts()));
    let refs = v.get("refs").and_then(|x| x.as_obj()).map(|kv| kv.to_vec()).unwrap_or_default();
    let mut out: Vec<(String, Json)> = refs.into_iter().filter(|(k, _)| k != secret_ref).collect();
    out.push((secret_ref.to_string(), e));
    let mut obj = Json::obj();
    for (k, val) in out {
        obj.set(&k, val);
    }
    v.set("refs", obj);
    write_secrets(&v)
}

fn drop_ref(secret_ref: &str) -> Result<(), ToolError> {
    let mut v = read_secrets();
    let refs = v.get("refs").and_then(|x| x.as_obj()).map(|kv| kv.to_vec()).unwrap_or_default();
    let mut obj = Json::obj();
    for (k, val) in refs {
        if k != secret_ref {
            obj.set(&k, val);
        }
    }
    v.set("refs", obj);
    write_secrets(&v)
}

/* ------------------------------ 工具入口 ------------------------------ */

fn s(v: &Json, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> &'a str {
    args.get(key).map(|x| x.trim()).unwrap_or("")
}

fn flag(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        args.get(key).map(|x| x.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

fn mask(secret: &str) -> String {
    if secret.is_empty() {
        return String::new();
    }
    let tail: String = secret.chars().rev().take(4).collect::<Vec<char>>().into_iter().rev().collect();
    format!("****{}", tail)
}

fn parse_caps(raw: &str, kind: &str) -> Json {
    let mut o = Json::obj();
    let text = raw.trim();
    if text.starts_with('{') {
        if let Ok(Json::Obj(kv)) = json::parse(text) {
            for (k, v) in kv {
                o.set(&k, v);
            }
        }
    } else if !text.is_empty() {
        let lower = text.to_ascii_lowercase();
        o.set("can_reply", Json::Bool(lower.contains("reply")));
        o.set("can_exec", Json::Bool(lower.contains("exec")));
    }
    if o.get("can_reply").is_none() {
        o.set("can_reply", Json::Bool(kind != "douyin"));
    }
    if o.get("can_exec").is_none() {
        o.set("can_exec", Json::Bool(false));
    }
    if o.get("max_len").is_none() {
        o.set("max_len", Json::Num(1200.0));
    }
    // 抖音只做通知（v1 §11.3），不允许回执
    if kind == "douyin" {
        o.set("can_reply", Json::Bool(false));
    }
    o
}

fn channel_view(row: &Json, secrets: &Json) -> Json {
    let mut o = row.clone();
    let secret_ref = s(row, "secret_ref");
    let entry = ref_entry(secrets, &secret_ref);
    let secret = entry.as_ref().map(|e| s(e, "secret")).unwrap_or_default();
    let token = entry.as_ref().map(|e| s(e, "token")).unwrap_or_default();
    o.set("secret", Json::Str(mask(&secret)));
    o.set("secret_set", Json::Bool(!secret.is_empty()));
    o.set("token", Json::Str(token.clone()));
    o.set(
        "callback",
        Json::Str(if token.is_empty() {
            String::new()
        } else {
            format!("/channel/callback/{}", token)
        }),
    );
    o
}

pub fn list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let rows = repo::channels(&c, &project)?;
    let secrets = read_secrets();
    let mut items = Vec::new();
    for row in rows {
        let mut v = channel_view(&row, &secrets);
        let id = v.get("id").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
        v.set(
            "outbox",
            Json::Arr(repo::outbox_for_channel(&c, id, 5).unwrap_or_default()),
        );
        items.push(v);
    }
    let mut out = Json::obj();
    out.set("project", Json::Str(project));
    out.set("count", Json::Num(items.len() as f64));
    out.set("channels", Json::Arr(items));
    out.set("kinds", Json::Arr(KINDS.iter().map(|k| Json::Str(k.to_string())).collect()));
    out.set(
        "secrets_path",
        Json::Str(channels_path().to_string_lossy().to_string()),
    );
    let limit: usize = arg(args, "limit").parse().unwrap_or(20);
    out.set("outbox", Json::Arr(repo::outbox_recent(&c, limit)?));
    // PC-22：团队通知走真实连接器；旧 channels/outbox 仅兼容保留，不再产生假投递
    let real = real_status(root);
    out.set(
        "connected",
        Json::Bool(real.get("connected").and_then(|x| x.as_bool()).unwrap_or(false)),
    );
    out.set("real", real);
    out.set("deliveries", Json::Arr(recent_deliveries(root, limit)));
    out.set(
        "note",
        Json::Str("团队决定卡/通知走真实飞书连接器；旧版自定义通道（outbox 桥接）仅兼容保留，不再用于决定卡外发。".into()),
    );
    Ok(out)
}

pub fn save(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let want = arg(args, "id");
    let id: i64 = want.parse().unwrap_or(0);
    let rows = repo::channels(&c, &project)?;
    let existing = rows
        .iter()
        .find(|r| r.get("id").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64 == id);

    if flag(args, "delete") {
        if id <= 0 {
            return Err(err("usage", "删除时缺少 id"));
        }
        let row = existing.ok_or_else(|| err("not_found", format!("没有这个通道：{}", id)))?;
        repo::delete_channel(&c, id)?;
        let _ = drop_ref(&s(row, "secret_ref"));
        crate::audit::log(root, "team.channel.delete", &[("id", Json::Num(id as f64))]);
        let mut out = Json::obj();
        out.set("deleted", Json::Bool(true));
        out.set("id", Json::Num(id as f64));
        return Ok(out);
    }

    let kind = {
        let v = arg(args, "kind");
        if v.is_empty() {
            existing.map(|r| s(r, "kind")).unwrap_or_default()
        } else {
            v.to_string()
        }
    };
    if !KINDS.contains(&kind.as_str()) {
        return Err(err(
            "channel_invalid",
            format!("kind 只能是 {}", KINDS.join(" / ")),
        ));
    }
    let label = {
        let v = arg(args, "label");
        if v.is_empty() {
            existing.map(|r| s(r, "label")).unwrap_or_default()
        } else {
            v.to_string()
        }
    };
    if label.trim().is_empty() {
        return Err(err("usage", "缺少 label"));
    }
    let target = if args.contains_key("target") {
        arg(args, "target").to_string()
    } else {
        existing.map(|r| s(r, "target")).unwrap_or_default()
    };
    let secret_ref = {
        let v = arg(args, "secret_ref");
        if !v.is_empty() {
            v.to_string()
        } else {
            existing
                .map(|r| s(r, "secret_ref"))
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| format!("chan_{}", team::stable_hash(&label).rsplit(':').next().unwrap_or("0")))
        }
    };
    let caps = if args.contains_key("caps") {
        parse_caps(arg(args, "caps"), &kind)
    } else {
        existing
            .map(|r| r.get("caps").cloned().unwrap_or_else(Json::obj))
            .unwrap_or_else(|| parse_caps("", &kind))
    };
    let caps = parse_caps(&caps.to_compact(), &kind);
    let enabled = if args.contains_key("enabled") {
        flag(args, "enabled")
    } else {
        existing.and_then(|r| r.get("enabled")).and_then(|x| x.as_bool()).unwrap_or(true)
    };

    let secret = arg(args, "secret");
    let mut v = read_secrets();
    let seed = seed_of(&v);
    v.set("seed", Json::Str(seed.clone()));
    write_secrets(&v)?;
    if !secret.is_empty() {
        set_ref(&secret_ref, secret, "")?;
    } else if ref_entry(&read_secrets(), &secret_ref).is_none() {
        set_ref(&secret_ref, "", "")?;
    }

    let id = repo::upsert_channel(
        &c,
        id,
        &project,
        &kind,
        label.trim(),
        &target,
        &secret_ref,
        &caps.to_compact(),
        enabled,
    )?;
    crate::audit::log(
        root,
        "team.channel.save",
        &[
            ("id", Json::Num(id as f64)),
            ("kind", Json::Str(kind.clone())),
            ("enabled", Json::Bool(enabled)),
        ],
    );

    let rows = repo::channels(&c, &project)?;
    let row = rows
        .into_iter()
        .find(|r| r.get("id").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64 == id)
        .unwrap_or_else(Json::obj);
    let mut out = channel_view(&row, &read_secrets());
    out.set("saved", Json::Bool(true));
    out.set("created", Json::Bool(existing.is_none()));
    Ok(out)
}

#[allow(dead_code)]
fn card_payload(kind: &str, title: &str, body: &str, decision_id: &str, caps: &Json) -> Json {
    let max_len = caps
        .get("max_len")
        .and_then(|x| x.as_f64())
        .unwrap_or(1200.0)
        .max(80.0) as usize;
    let mut o = Json::obj();
    o.set("v", Json::Num(1.0));
    o.set("kind", Json::Str(kind.to_string()));
    o.set("title", Json::Str(team::truncate_chars(title, 60)));
    o.set("body", Json::Str(team::truncate_chars(body, max_len)));
    o.set("decision_id", Json::Str(decision_id.to_string()));
    o.set("at", Json::Str(team::iso_local(team::now_ts())));
    o.set(
        "reply_hint",
        Json::Str("POST /channel/callback/<token>，body {reply_id,decision_id,option}，头 x-yuheng-timestamp / x-yuheng-signature".into()),
    );
    o
}

#[allow(dead_code)]
fn write_card(root: &Path, channel_id: i64, outbox_id: i64, card: &Json) -> Result<PathBuf, ToolError> {
    let dir = team::team_dir(root).join("outbox").join(format!("{}", channel_id));
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建 outbox 失败: {}", e)))?;
    let p = dir.join(format!("{}.json", outbox_id));
    fs::write(&p, card.to_pretty()).map_err(|e| err("io", format!("写卡片失败: {}", e)))?;
    Ok(p)
}

/// PC-22：测试通道改为走真实连接器（飞书），不再写假 outbox。
pub fn test(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let _ = args;
    let status = real_status(root);
    if !status.get("connected").and_then(|x| x.as_bool()).unwrap_or(false) {
        return Err(err(
            "not_connected",
            format!("未连接飞书：{}", s(&status, "note")),
        ));
    }
    let r = crate::connector::test(root, "feishu", &Json::obj())?;
    crate::audit::log(
        root,
        "team.channel.test",
        &[("provider", Json::Str("feishu".into())), ("ok", Json::Bool(true))],
    );
    let mut out = Json::obj();
    out.set("connected", Json::Bool(true));
    out.set("provider", Json::Str("feishu".into()));
    out.set("result", r);
    out.set(
        "note",
        Json::Str("已通过真实飞书连接器发送测试卡片/消息（不再写假 outbox）".into()),
    );
    Ok(out)
}

/* --------------------- PC-22：真实飞书通道（出站 + 状态 + 通知） --------------------- */

fn mask_target(t: &str) -> String {
    let chars: Vec<char> = t.trim().chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() <= 6 {
        return "***".into();
    }
    format!(
        "{}***{}",
        chars[..3].iter().collect::<String>(),
        chars[chars.len() - 3..].iter().collect::<String>()
    )
}

fn entry_mode(entry: &Json) -> String {
    let m = s(entry, "mode");
    if m.is_empty() { "webhook".to_string() } else { m }
}

fn resolve_target(entry: &Json) -> String {
    let cfg = entry.get("config").cloned().unwrap_or_else(Json::obj);
    let t = s(&cfg, "target");
    if !t.trim().is_empty() {
        return t.trim().to_string();
    }
    entry
        .get("whitelist")
        .and_then(|x| x.get("chats"))
        .and_then(|x| x.as_arr())
        .and_then(|a| a.first())
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

/// 当前真实通道状态（飞书连接器）：给团队通道页与助手使用；未连接时明确标注。
pub fn real_status(root: &Path) -> Json {
    let entry = crate::connector::state::get(root, "feishu");
    let st = crate::connector::state::state_of(&entry);
    let mode = entry_mode(&entry);
    let connected = st == "connected";
    let supports_callback = connected && mode == "app_credentials";
    let target = resolve_target(&entry);
    let note = if connected {
        if supports_callback {
            "飞书已连接（企业自建应用）：决定卡带选项按钮，回调确认后卡状态自动更新".to_string()
        } else {
            "飞书已连接（群自定义机器人）：仅出站通知，卡片按钮只能打开玉衡；决定请在决定池里做".to_string()
        }
    } else {
        format!(
            "未连接：飞书连接器状态为「{}」。团队决定卡不会外发，也不会产生假 outbox；请到上方「通道平台」连接飞书。",
            crate::connector::state::state_label(&st)
        )
    };
    let mut o = Json::obj();
    o.set("schema", Json::Str("team.channel@1".into()));
    o.set("provider", Json::Str("feishu".into()));
    o.set("connected", Json::Bool(connected));
    o.set("state", Json::Str(st.clone()));
    o.set("state_label", Json::Str(crate::connector::state::state_label(&st).into()));
    o.set("mode", Json::Str(mode.clone()));
    o.set(
        "mode_label",
        Json::Str(
            if mode == "app_credentials" {
                "企业自建应用（长连接 + 交互卡片回调）"
            } else {
                "群自定义机器人 Webhook（仅出站）"
            }
            .into(),
        ),
    );
    o.set("supports_callback", Json::Bool(supports_callback));
    o.set("target_masked", Json::Str(if connected { mask_target(&target) } else { String::new() }));
    o.set("note", Json::Str(note));
    o
}

fn delivery_log_path(root: &Path) -> PathBuf {
    team::team_dir(root).join("channel_log.jsonl")
}

fn append_delivery_log(root: &Path, rec: &Json) {
    let p = delivery_log_path(root);
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        use std::io::Write as _;
        let _ = writeln!(f, "{}", rec.to_compact());
    }
}

/// 真实投递记录（最新在前）。
pub fn recent_deliveries(root: &Path, limit: usize) -> Vec<Json> {
    let text = fs::read_to_string(delivery_log_path(root)).unwrap_or_default();
    let mut out: Vec<Json> = Vec::new();
    for line in text.lines().rev() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(v) = json::parse(line) {
            out.push(v);
        }
        if out.len() >= limit.max(1) {
            break;
        }
    }
    out
}

/// `channel.status` 工具：真实通道状态 + 最近投递记录。
pub fn status(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let limit: usize = arg(args, "limit").parse().unwrap_or(20).clamp(1, 100);
    let mut out = real_status(root);
    out.set("deliveries", Json::Arr(recent_deliveries(root, limit)));
    let legacy = repo::open()
        .ok()
        .map(|c| {
            let p = repo::project_slug();
            repo::channels(&c, &p).map(|r| r.len()).unwrap_or(0)
        })
        .unwrap_or(0);
    out.set("legacy_channel_count", Json::Num(legacy as f64));
    Ok(out)
}

fn msg_id_of(resp: &Json) -> String {
    let d = resp.get("data").cloned().unwrap_or_else(Json::obj);
    let m = s(&d, "message_id");
    if m.is_empty() { s(resp, "message_id") } else { m }
}

fn feishu_text_card(title: &str, body: &str) -> Json {
    let mut header = Json::obj();
    let mut ht = Json::obj();
    ht.set("tag", Json::Str("plain_text".into()));
    ht.set("content", Json::Str(team::truncate_chars(title, 60)));
    header.set("title", ht);
    header.set("template", Json::Str("blue".into()));
    let mut md = Json::obj();
    md.set("tag", Json::Str("div".into()));
    let mut txt = Json::obj();
    txt.set("tag", Json::Str("lark_md".into()));
    txt.set("content", Json::Str(format!("{}\n\n_来自玉衡助手/团队的提醒_", body)));
    md.set("text", txt);
    let mut body_obj = Json::obj();
    body_obj.set("elements", Json::Arr(vec![md]));
    let mut card = Json::obj();
    card.set("schema", Json::Str("2.0".into()));
    let mut cfg = Json::obj();
    cfg.set("update_multi", Json::Bool(true));
    card.set("config", cfg);
    card.set("header", header);
    card.set("body", body_obj);
    card
}

fn feishu_decision_card(card: &Json, decision_id: &str) -> Json {
    let headline = s(card, "headline");
    let question = s(card, "question");
    let rec = s(card, "recommendation");
    let mut md_text = String::new();
    if !headline.is_empty() {
        md_text.push_str(&format!("**{}**\n", headline));
    }
    if !question.is_empty() {
        md_text.push_str(&format!(
            "{}\n",
            team::truncate_chars(&question, 300)
        ));
    }
    if !rec.is_empty() {
        md_text.push_str(&format!(
            "\n推荐：{}\n",
            team::truncate_chars(&rec, 240)
        ));
    }
    let opts = card
        .get("options")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    if !opts.is_empty() {
        let lines: Vec<String> = opts
            .iter()
            .take(6)
            .map(|o| format!("{}. {}", s(o, "id"), s(o, "label")))
            .collect();
        md_text.push_str(&format!("选项：{}\n", lines.join(" / ")));
    }
    md_text.push_str("\n_点击按钮即裁决；回调经飞书回到玉衡并更新卡片状态。_");

    let mut header = Json::obj();
    let mut ht = Json::obj();
    ht.set("tag", Json::Str("plain_text".into()));
    ht.set("content", Json::Str("玉衡 · 待你决定".into()));
    header.set("title", ht);
    header.set("template", Json::Str("blue".into()));

    let mut md = Json::obj();
    md.set("tag", Json::Str("div".into()));
    let mut txt = Json::obj();
    txt.set("tag", Json::Str("lark_md".into()));
    txt.set("content", Json::Str(md_text));
    md.set("text", txt);
    let mut elements: Vec<Json> = vec![md];

    let default_opt = s(card, "default");
    let mut buttons: Vec<Json> = Vec::new();
    for o in opts.iter().take(4) {
        let oid = s(o, "id");
        let label = {
            let l = s(o, "label");
            if l.is_empty() { oid.clone() } else { l }
        };
        let mut b = Json::obj();
        b.set("tag", Json::Str("button".into()));
        b.set(
            "type",
            Json::Str(if oid == default_opt { "primary".into() } else { "default".into() }),
        );
        let mut bt = Json::obj();
        bt.set("tag", Json::Str("plain_text".into()));
        bt.set("content", Json::Str(team::truncate_chars(&label, 24)));
        b.set("text", bt);
        let mut val = Json::obj();
        val.set("act", Json::Str("decide".into()));
        val.set("decision_id", Json::Str(decision_id.to_string()));
        val.set("option", Json::Str(oid));
        let mut bh = Json::obj();
        bh.set("type", Json::Str("callback".into()));
        bh.set("value", val);
        b.set("behaviors", Json::Arr(vec![bh]));
        buttons.push(b);
    }
    let mut open = Json::obj();
    open.set("tag", Json::Str("button".into()));
    open.set("type", Json::Str("default".into()));
    let mut ot = Json::obj();
    ot.set("tag", Json::Str("plain_text".into()));
    ot.set("content", Json::Str("打开玉衡".into()));
    open.set("text", ot);
    let mut mu = Json::obj();
    mu.set("url", Json::Str("http://127.0.0.1:7420/#team".into()));
    open.set("multi_url", mu);
    buttons.push(open);

    let mut cols = Json::obj();
    cols.set("tag", Json::Str("column_set".into()));
    cols.set("flex_mode", Json::Str("none".into()));
    let mut col = Json::obj();
    col.set("tag", Json::Str("column".into()));
    col.set("width", Json::Str("auto".into()));
    col.set("elements", Json::Arr(buttons));
    cols.set("columns", Json::Arr(vec![col]));
    elements.push(cols);

    let mut body = Json::obj();
    body.set("elements", Json::Arr(elements));
    let mut fc = Json::obj();
    fc.set("schema", Json::Str("2.0".into()));
    let mut cfg = Json::obj();
    cfg.set("update_multi", Json::Bool(true));
    fc.set("config", cfg);
    fc.set("header", header);
    fc.set("body", body);
    fc
}

fn feishu_webhook_decision_card(title: &str, body_md: &str, app_url: &str) -> Json {
    let mut header = Json::obj();
    let mut ht = Json::obj();
    ht.set("tag", Json::Str("plain_text".into()));
    ht.set("content", Json::Str(team::truncate_chars(title, 60)));
    header.set("title", ht);
    header.set("template", Json::Str("blue".into()));
    let mut div = Json::obj();
    div.set("tag", Json::Str("div".into()));
    let mut dt = Json::obj();
    dt.set("tag", Json::Str("lark_md".into()));
    dt.set("content", Json::Str(format!(
        "{}\n\n_群自定义机器人仅出站、无按钮回调；请回玉衡决定池裁决。_",
        body_md
    )));
    div.set("text", dt);
    let mut btn = Json::obj();
    btn.set("tag", Json::Str("button".into()));
    btn.set("type", Json::Str("primary".into()));
    let mut bt = Json::obj();
    bt.set("tag", Json::Str("plain_text".into()));
    bt.set("content", Json::Str("打开玉衡决定池".into()));
    btn.set("text", bt);
    let mut u = Json::obj();
    u.set("url", Json::Str(app_url.to_string()));
    u.set("pc_url", Json::Str(app_url.to_string()));
    u.set("android_url", Json::Str(app_url.to_string()));
    u.set("ios_url", Json::Str(app_url.to_string()));
    btn.set("multi_url", u);
    let mut action = Json::obj();
    action.set("tag", Json::Str("action".into()));
    action.set("actions", Json::Arr(vec![btn]));
    let mut card = Json::obj();
    card.set("header", header);
    card.set("elements", Json::Arr(vec![div, action]));
    card
}

/// 通过真实飞书连接器发一条文字提醒；未连接/失败由调用方决定落本地收件箱。
pub fn send_notice(root: &Path, title: &str, body: &str) -> Json {
    let entry = crate::connector::state::get(root, "feishu");
    let st = crate::connector::state::state_of(&entry);
    let mut out = Json::obj();
    out.set("provider", Json::Str("feishu".into()));
    if st != "connected" {
        out.set("configured", Json::Bool(false));
        out.set("ok", Json::Bool(false));
        out.set("error", Json::Str(String::new()));
        out.set("note", Json::Str("未配置/未连接飞书通道".into()));
        return out;
    }
    out.set("configured", Json::Bool(true));
    let mode = entry_mode(&entry);
    let fields = crate::connector::secrets::get_fields("feishu");
    let res: Result<String, ToolError> = if mode == "app_credentials" {
        let cfg = entry.get("config").cloned().unwrap_or_else(Json::obj);
        let api_base = {
            let b = s(&cfg, "api_base");
            if b.is_empty() { "https://open.feishu.cn".to_string() } else { b }
        };
        let app_id = s(&cfg, "app_id");
        let app_secret = fields.get("app_secret").cloned().unwrap_or_default();
        let target = resolve_target(&entry);
        let id_type = if target.starts_with("ou_") { "open_id" } else { "chat_id" };
        if target.is_empty() {
            Err(err("feishu_target", "缺少接收群 chat_id：请在飞书连接器里填目标群或白名单"))
        } else {
            crate::connector::feishu::fetch_tenant_token(&api_base, &app_id, &app_secret).and_then(|(token, _)| {
                let card = feishu_text_card(title, body);
                crate::connector::feishu::send_app_card(&api_base, &token, &target, id_type, &card)
                    .map(|resp| msg_id_of(&resp))
            })
        }
    } else {
        let url = fields.get("webhook_url").cloned().unwrap_or_default();
        let secret = fields.get("secret").cloned().unwrap_or_default();
        let msg = format!("【玉衡】{}\n{}", team::truncate_chars(title, 60), team::truncate_chars(body, 800));
        crate::connector::feishu::send_bot(&url, &secret, &crate::connector::feishu::text_payload(&msg), 12)
            .map(|resp| msg_id_of(&resp))
    };
    match res {
        Ok(mid) => {
            out.set("ok", Json::Bool(true));
            out.set("msg_id", Json::Str(mid));
            out.set("note", Json::Str("已通过飞书发送".into()));
        }
        Err(e) => {
            out.set("ok", Json::Bool(false));
            out.set("error", Json::Str(e.message));
            out.set("note", Json::Str("飞书发送失败".into()));
        }
    }
    out
}

fn send_feishu_decision(root: &Path, entry: &Json, card: &Json, decision_id: &str) -> Result<(String, bool), ToolError> {
    let mode = entry_mode(entry);
    let fields = crate::connector::secrets::get_fields("feishu");
    if mode == "app_credentials" {
        let cfg = entry.get("config").cloned().unwrap_or_else(Json::obj);
        let api_base = {
            let b = s(&cfg, "api_base");
            if b.is_empty() { "https://open.feishu.cn".to_string() } else { b }
        };
        let app_id = s(&cfg, "app_id");
        let app_secret = fields.get("app_secret").cloned().unwrap_or_default();
        let target = resolve_target(entry);
        if target.is_empty() {
            return Err(err(
                "feishu_target",
                "缺少接收群 chat_id：请在飞书连接器里填目标群或白名单群",
            ));
        }
        let id_type = if target.starts_with("ou_") { "open_id" } else { "chat_id" };
        let (token, _) = crate::connector::feishu::fetch_tenant_token(&api_base, &app_id, &app_secret)?;
        let fc = feishu_decision_card(card, decision_id);
        let resp = crate::connector::feishu::send_app_card(&api_base, &token, &target, id_type, &fc)?;
        let _ = root;
        Ok((msg_id_of(&resp), true))
    } else {
        let url = fields.get("webhook_url").cloned().unwrap_or_default();
        let secret = fields.get("secret").cloned().unwrap_or_default();
        let headline = s(card, "headline");
        let title = {
            let h = if headline.is_empty() { s(card, "question") } else { headline };
            format!("待裁决：{}", h)
        };
        let mut body_md = String::new();
        if !s(card, "question").is_empty() {
            body_md.push_str(&format!("{}\n", team::truncate_chars(&s(card, "question"), 240)));
        }
        if !s(card, "recommendation").is_empty() {
            body_md.push_str(&format!("推荐：{}\n", team::truncate_chars(&s(card, "recommendation"), 200)));
        }
        let opts = card.get("options").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
        if !opts.is_empty() {
            let lines: Vec<String> = opts.iter().map(|o| format!("{}.{}", s(o, "id"), s(o, "label"))).collect();
            body_md.push_str(&format!("选项：{}", lines.join(" / ")));
        }
        let wc = feishu_webhook_decision_card(&title, &body_md, "http://127.0.0.1:7420/#team");
        let payload = crate::connector::feishu::interactive_payload(&wc);
        let resp = crate::connector::feishu::send_bot(&url, &secret, &payload, 12)?;
        let _ = root;
        Ok((msg_id_of(&resp), false))
    }
}

fn write_card_file(root: &Path, decision_id: &str, card: &Json) {
    let dir = team::team_dir(root).join("decisions");
    let _ = fs::create_dir_all(&dir);
    let p = dir.join(format!("{}.json", team::safe_seg(decision_id)));
    let tmp = p.with_extension("json.tmp");
    if fs::write(&tmp, card.to_pretty()).is_ok() {
        let _ = fs::rename(&tmp, &p);
    }
}

/// PC-22：决定卡出站走真实飞书连接器。
/// 未连接时明确返回 connected=false 且不写任何假 outbox 文件；已连接时真实发送并把投递状态写回卡文件。
pub fn fanout_decision(root: &Path, decision_id: &str) -> Result<Json, ToolError> {
    let card_path = team::team_dir(root)
        .join("decisions")
        .join(format!("{}.json", team::safe_seg(decision_id)));
    let mut card = fs::read_to_string(&card_path)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_else(Json::obj);
    let status = real_status(root);
    let connected = status.get("connected").and_then(|x| x.as_bool()).unwrap_or(false);
    let now = team::now_ts();
    let supports_callback = status.get("supports_callback").and_then(|x| x.as_bool()).unwrap_or(false);

    let mut out = Json::obj();
    out.set("decision_id", Json::Str(decision_id.to_string()));
    out.set("provider", Json::Str("feishu".into()));
    out.set("mode", Json::Str(s(&status, "mode")));
    out.set("supports_callback", Json::Bool(supports_callback));

    if !connected {
        let mut d = Json::obj();
        d.set("connected", Json::Bool(false));
        d.set("ok", Json::Bool(false));
        d.set("state", Json::Str("not_connected".into()));
        d.set("provider", Json::Str("feishu".into()));
        d.set("note", Json::Str("未连接：决定卡未外发，不写假 outbox".into()));
        d.set("at", Json::Num(now));
        d.set("at_iso", Json::Str(team::iso_local(now)));
        card.set("delivery", d.clone());
        write_card_file(root, decision_id, &card);
        out.set("connected", Json::Bool(false));
        out.set("count", Json::Num(0.0));
        out.set("sent", Json::Arr(vec![]));
        out.set("note", Json::Str(s(&status, "note")));
        out.set("delivery", d);
        return Ok(out);
    }

    let entry = crate::connector::state::get(root, "feishu");
    let mode = entry_mode(&entry);
    match send_feishu_decision(root, &entry, &card, decision_id) {
        Ok((msg_id, cb)) => {
            let mut d = Json::obj();
            d.set("connected", Json::Bool(true));
            d.set("ok", Json::Bool(true));
            d.set("state", Json::Str("sent".into()));
            d.set("provider", Json::Str("feishu".into()));
            d.set("mode", Json::Str(mode.clone()));
            d.set("callback", Json::Bool(cb));
            d.set("msg_id", Json::Str(msg_id.clone()));
            d.set("target_masked", Json::Str(s(&status, "target_masked")));
            d.set("at", Json::Num(now));
            d.set("at_iso", Json::Str(team::iso_local(now)));
            d.set(
                "note",
                Json::Str(if cb {
                    "已发送飞书交互卡片（带选项按钮），等待回调确认".into()
                } else {
                    "已发送飞书群卡片（仅通知，无按钮回调）；请在决定池裁决".into()
                }),
            );
            card.set("delivery", d.clone());
            write_card_file(root, decision_id, &card);
            let mut rec = Json::obj();
            rec.set("decision_id", Json::Str(decision_id.to_string()));
            rec.set("provider", Json::Str("feishu".into()));
            rec.set("mode", Json::Str(mode.clone()));
            rec.set("ok", Json::Bool(true));
            rec.set("callback", Json::Bool(cb));
            rec.set("msg_id", Json::Str(msg_id.clone()));
            rec.set("at", Json::Num(now));
            rec.set("at_iso", Json::Str(team::iso_local(now)));
            append_delivery_log(root, &rec);
            crate::audit::log(
                root,
                "team.channel.fanout",
                &[
                    ("decision", Json::Str(decision_id.to_string())),
                    ("provider", Json::Str("feishu".into())),
                    ("ok", Json::Bool(true)),
                    ("callback", Json::Bool(cb)),
                ],
            );
            let mut s_item = Json::obj();
            s_item.set("provider", Json::Str("feishu".into()));
            s_item.set("mode", Json::Str(mode));
            s_item.set("msg_id", Json::Str(msg_id));
            s_item.set("callback", Json::Bool(cb));
            out.set("connected", Json::Bool(true));
            out.set("count", Json::Num(1.0));
            out.set("sent", Json::Arr(vec![s_item]));
            out.set("note", Json::Str(s(&d, "note")));
            out.set("delivery", d);
            Ok(out)
        }
        Err(e) => {
            let mut d = Json::obj();
            d.set("connected", Json::Bool(true));
            d.set("ok", Json::Bool(false));
            d.set("state", Json::Str("failed".into()));
            d.set("provider", Json::Str("feishu".into()));
            d.set("mode", Json::Str(mode.clone()));
            d.set("callback", Json::Bool(false));
            d.set("error", Json::Str(e.message.clone()));
            d.set("at", Json::Num(now));
            d.set("at_iso", Json::Str(team::iso_local(now)));
            d.set("note", Json::Str(format!("飞书发送失败：{}", team::truncate_chars(&e.message, 160))));
            card.set("delivery", d.clone());
            write_card_file(root, decision_id, &card);
            let mut rec = Json::obj();
            rec.set("decision_id", Json::Str(decision_id.to_string()));
            rec.set("provider", Json::Str("feishu".into()));
            rec.set("mode", Json::Str(mode));
            rec.set("ok", Json::Bool(false));
            rec.set("error", Json::Str(team::truncate_chars(&e.message, 200)));
            rec.set("at", Json::Num(now));
            rec.set("at_iso", Json::Str(team::iso_local(now)));
            append_delivery_log(root, &rec);
            crate::audit::log(
                root,
                "team.channel.fanout",
                &[
                    ("decision", Json::Str(decision_id.to_string())),
                    ("provider", Json::Str("feishu".into())),
                    ("ok", Json::Bool(false)),
                    ("error", Json::Str(e.code.to_string())),
                ],
            );
            out.set("connected", Json::Bool(true));
            out.set("count", Json::Num(0.0));
            out.set("sent", Json::Arr(vec![]));
            out.set("error", Json::Str(e.message));
            out.set("note", Json::Str(s(&d, "note")));
            out.set("delivery", d);
            Ok(out)
        }
    }
}

/// 外部回调：token → 通道 → 验签 → 时间窗 → 幂等 → 裁决。
pub fn callback(
    root: &Path,
    token: &str,
    headers: &HashMap<String, String>,
    body: &str,
) -> Result<Json, ToolError> {
    let token = token.trim();
    if token.is_empty() {
        return Err(err("channel_invalid", "回调地址缺少 token"));
    }
    let secrets = read_secrets();
    let refs = secrets
        .get("refs")
        .and_then(|x| x.as_obj())
        .map(|kv| kv.to_vec())
        .unwrap_or_default();
    let hit = refs
        .into_iter()
        .find(|(_, e)| s(e, "token") == token)
        .ok_or_else(|| err("channel_unknown", "token 不认识"))?;
    let secret_ref = hit.0;
    let secret = s(&hit.1, "secret");
    if secret.is_empty() {
        return Err(err("channel_no_secret", "这个通道还没配 secret，回调不可用"));
    }

    // 读端双读兼容旧头 1 个版本；写端/文档只写 x-yuheng-*
    let ts_raw = headers
        .get("x-yuheng-timestamp")
        .or_else(|| headers.get(crate::legacy::LEGACY_HEADER_TIMESTAMP))
        .cloned()
        .unwrap_or_default();
    let sig = headers
        .get("x-yuheng-signature")
        .or_else(|| headers.get(crate::legacy::LEGACY_HEADER_SIGNATURE))
        .cloned()
        .unwrap_or_default();
    let ts: i64 = ts_raw
        .trim()
        .parse()
        .map_err(|_| err("bad_signature", "缺少或非法的 x-yuheng-timestamp"))?;
    if (team::now_ts() - ts as f64).abs() > REPLAY_WINDOW_S {
        return Err(err("expired", "时间戳超出 ±5 分钟窗口"));
    }
    let expect = sign(&secret, ts, body);
    let got = sig.trim().trim_start_matches("sha256=").to_ascii_lowercase();
    if !constant_eq(&expect, &got) {
        return Err(err("bad_signature", "签名不匹配"));
    }

    let payload = json::parse(body).map_err(|e| err("bad_json", format!("回调 body 不是 JSON: {}", e)))?;
    let reply_id = s(&payload, "reply_id");
    if reply_id.trim().is_empty() {
        return Err(err("usage", "回调缺少 reply_id（幂等键）"));
    }
    let decision_id = s(&payload, "decision_id");
    let option = s(&payload, "option");
    let note = s(&payload, "note");

    let seen_dir = team::team_dir(root).join("outbox").join("seen");
    fs::create_dir_all(&seen_dir).map_err(|e| err("io", format!("建回调标记目录失败: {}", e)))?;
    let seen = seen_dir.join(format!("{}.json", team::safe_seg(&reply_id)));
    if seen.exists() {
        let mut out = Json::obj();
        out.set("ok", Json::Bool(true));
        out.set("duplicate", Json::Bool(true));
        out.set("reply_id", Json::Str(reply_id));
        out.set("channel_secret_ref", Json::Str(secret_ref));
        return Ok(out);
    }

    let mut applied = Json::obj();
    if !decision_id.is_empty() {
        let mut a: HashMap<String, String> = HashMap::new();
        a.insert("decision".to_string(), decision_id.clone());
        a.insert("option".to_string(), option.clone());
        a.insert("note".to_string(), note.clone());
        a.insert("via".to_string(), format!("channel:{}", secret_ref));
        applied = decision::decide(root, &a)?;
        if let Ok(c) = repo::open() {
            for row in repo::outbox_pending_for_decision(&c, &decision_id).unwrap_or_default() {
                let id = row.get("id").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
                let _ = repo::outbox_set_state(&c, id, "acked", "");
            }
        }
    }

    // PC-39：飞书交互卡片按钮 → 同一审批/决定入口（来源=签名通道；时间窗/幂等/限流/审计复用）
    let card_kind = s(&payload, "kind");
    let card_id = {
        let x = s(&payload, "card_id");
        if x.trim().is_empty() { s(&payload, "id") } else { x }
    };
    if decision_id.is_empty() && !card_kind.trim().is_empty() && !card_id.trim().is_empty() {
        let mut p = Json::obj();
        p.set("kind", Json::Str(card_kind.to_string()));
        p.set("id", Json::Str(card_id.to_string()));
        for k in ["action", "option", "free_text"] {
            if let Some(v) = payload.get(k).and_then(|x| x.as_str()) {
                p.set(k, Json::Str(v.to_string()));
            }
        }
        if let Some(sel) = payload.get("selected") {
            p.set("selected", sel.clone());
        } else if !option.is_empty() {
            p.set("selected", Json::Arr(vec![Json::Str(option.to_string())]));
        }
        // 交互卡片按钮是用户在飞书里的显式点击；来源已通过签名 + ±5 分钟时间窗 + reply_id 幂等校验
        p.set("confirm", Json::Bool(true));
        let src = format!("feishu:{}", secret_ref);
        applied = crate::mobile::decide_card(
            root,
            &src,
            &format!("channel:{}", secret_ref),
            "飞书交互卡片",
            &p,
        )?;
    }

    let mut marker = Json::obj();
    marker.set("reply_id", Json::Str(reply_id.clone()));
    marker.set("decision_id", Json::Str(decision_id.clone()));
    marker.set("option", Json::Str(option.clone()));
    marker.set("at", Json::Str(team::iso_local(team::now_ts())));
    marker.set("secret_ref", Json::Str(secret_ref.clone()));
    let _ = fs::write(&seen, marker.to_pretty());
    crate::audit::log(
        root,
        "team.channel.callback",
        &[
            ("reply", Json::Str(reply_id.clone())),
            ("decision", Json::Str(decision_id.clone())),
            ("option", Json::Str(option.clone())),
        ],
    );

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("duplicate", Json::Bool(false));
    out.set("reply_id", Json::Str(reply_id));
    out.set("decision_id", Json::Str(decision_id));
    out.set("option", Json::Str(option));
    out.set("applied", applied);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_config_override_controls_channels_path() {
        let _env_lock = crate::legacy::config_env_lock();
        let old_config = std::env::var_os("YUHENG_CONFIG_DIR");
        let old_user = std::env::var_os("YUHENG_USER_DIR");
        let old_test = test_channels_path();
        set_test_channels_path(None);
        let dir = std::env::temp_dir().join(format!(
            "yuheng-channel-config-path-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::env::set_var("YUHENG_USER_DIR", &dir);
        std::env::remove_var("YUHENG_CONFIG_DIR");
        assert_eq!(channels_path(), dir.join("channels.json"));
        match old_config {
            Some(v) => std::env::set_var("YUHENG_CONFIG_DIR", v),
            None => std::env::remove_var("YUHENG_CONFIG_DIR"),
        }
        match old_user {
            Some(v) => std::env::set_var("YUHENG_USER_DIR", v),
            None => std::env::remove_var("YUHENG_USER_DIR"),
        }
        set_test_channels_path(old_test);
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn hmac_known_vector() {
        assert_eq!(
            hex(&hmac_sha256(b"key", b"The quick brown fox jumps over the lazy dog")),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }

    #[test]
    fn sign_changes_with_ts_and_body() {
        let a = sign("s3cret", 100, "{\"a\":1}");
        assert_ne!(a, sign("s3cret", 101, "{\"a\":1}"));
        assert_ne!(a, sign("s3cret", 100, "{\"a\":2}"));
        assert_ne!(a, sign("other", 100, "{\"a\":1}"));
        assert!(constant_eq(&a, &a));
        assert!(!constant_eq(&a, "deadbeef"));
    }

    #[test]
    fn caps_defaults_and_douyin_lock() {
        let c = parse_caps("", "feishu");
        assert_eq!(c.get("can_reply").and_then(|x| x.as_bool()), Some(true));
        let d = parse_caps("reply,exec", "douyin");
        assert_eq!(d.get("can_reply").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(d.get("can_exec").and_then(|x| x.as_bool()), Some(true));
    }

    #[test]
    fn mask_keeps_tail_only() {
        assert_eq!(mask("abcdefgh"), "****efgh");
        assert_eq!(mask(""), "");
    }

    #[test]
    fn not_connected_fanout_writes_no_fake_outbox() {
        let root = std::env::temp_dir().join(format!(
            "yuheng-chan-nc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let dec_dir = root.join(".yuheng").join("team").join("decisions");
        fs::create_dir_all(&dec_dir).unwrap();
        let mut card = Json::obj();
        card.set("id", Json::Str("dec_x".into()));
        card.set("question", Json::Str("测试裁决".into()));
        card.set("headline", Json::Str("测试裁决：选 A".into()));
        card.set("recommendation", Json::Str("推荐 A".into()));
        card.set(
            "options",
            Json::Arr(vec![
                obj_opt("A", "同意"),
                obj_opt("B", "拒绝"),
            ]),
        );
        card.set("default", Json::Str("A".into()));
        fs::write(dec_dir.join("dec_x.json"), card.to_pretty()).unwrap();

        let st = real_status(&root);
        assert_eq!(st.get("connected").and_then(|x| x.as_bool()), Some(false));
        assert!(s(&st, "note").contains("未连接"));
        assert!(s(&st, "note").contains("假 outbox"));

        let f = fanout_decision(&root, "dec_x").unwrap();
        assert_eq!(f.get("connected").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(f.get("count").and_then(|x| x.as_f64()), Some(0.0));
        // 不产生任何 outbox 目录/文件
        assert!(!root.join(".yuheng").join("team").join("outbox").exists());
        // 卡上如实记录未连接
        let saved = fs::read_to_string(dec_dir.join("dec_x.json")).unwrap();
        let v = json::parse(&saved).unwrap();
        assert_eq!(s(v.get("delivery").unwrap(), "state"), "not_connected");
        let _ = fs::remove_dir_all(&root);
    }

    fn obj_opt(id: &str, label: &str) -> Json {
        let mut o = Json::obj();
        o.set("id", Json::Str(id.into()));
        o.set("label", Json::Str(label.into()));
        o.set("cost", Json::Str("".into()));
        o
    }

    #[test]
    fn decision_card_app_has_option_callbacks_and_webhook_card_does_not() {
        let mut card = Json::obj();
        card.set("headline", Json::Str("测试裁决：选 A".into()));
        card.set("question", Json::Str("测试裁决".into()));
        card.set("recommendation", Json::Str("推荐 A".into()));
        card.set(
            "options",
            Json::Arr(vec![obj_opt("A", "同意"), obj_opt("B", "拒绝")]),
        );
        card.set("default", Json::Str("A".into()));
        let app = feishu_decision_card(&card, "dec_123");
        let txt = app.to_compact();
        assert!(txt.contains("\"act\":\"decide\""));
        assert!(txt.contains("dec_123"));
        assert!(txt.contains("\"option\":\"A\""));
        assert!(txt.contains("\"option\":\"B\""));
        assert!(txt.contains("callback"));
        let wh = feishu_webhook_decision_card("待裁决：测试", "正文", "http://127.0.0.1:7420/#team");
        let wtxt = wh.to_compact();
        assert!(!wtxt.contains("callback"), "webhook 卡片不能带按钮回调: {}", wtxt);
        assert!(wtxt.contains("打开玉衡决定池"));
    }
}
