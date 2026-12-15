//! 通道与授权板（PLAN_v1 §11）。
//!
//! 边界：内核只做「出站卡片入队 + 入站回调验签」，不实现各家 IM 的网络协议。
//! 出站卡片写成文件（`.tuzhu/team/outbox/<channel_id>/<outbox_id>.json`），
//! 由外部桥接程序取走投递；入站回调走 `POST /channel/callback/<token>`，
//! 校验 HMAC-SHA256 签名 + ±5 分钟时间窗 + `reply_id` 幂等。
//!
//! 凭据不进项目目录：落在 `%LOCALAPPDATA%\tuzhu\channels.json`，读接口只回掩码。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use tuzhu_daemon::json::{self, Json};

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

fn secrets_path() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("TEMP").ok())
        .unwrap_or_else(|| ".".to_string());
    Path::new(&base).join("tuzhu").join("channels.json")
}

fn read_secrets() -> Json {
    let p = secrets_path();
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
    let p = secrets_path();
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
        Json::Str(secrets_path().to_string_lossy().to_string()),
    );
    let limit: usize = arg(args, "limit").parse().unwrap_or(20);
    out.set("outbox", Json::Arr(repo::outbox_recent(&c, limit)?));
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
        Json::Str("POST /channel/callback/<token>，body {reply_id,decision_id,option}，头 x-tuzhu-timestamp / x-tuzhu-signature".into()),
    );
    o
}

fn write_card(root: &Path, channel_id: i64, outbox_id: i64, card: &Json) -> Result<PathBuf, ToolError> {
    let dir = team::team_dir(root).join("outbox").join(format!("{}", channel_id));
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建 outbox 失败: {}", e)))?;
    let p = dir.join(format!("{}.json", outbox_id));
    fs::write(&p, card.to_pretty()).map_err(|e| err("io", format!("写卡片失败: {}", e)))?;
    Ok(p)
}

pub fn test(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id: i64 = arg(args, "id").parse().unwrap_or(0);
    if id <= 0 {
        return Err(err("usage", "缺少 id"));
    }
    let c = repo::open()?;
    let project = repo::project_slug();
    let rows = repo::channels(&c, &project)?;
    let row = rows
        .into_iter()
        .find(|r| r.get("id").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64 == id)
        .ok_or_else(|| err("not_found", format!("没有这个通道：{}", id)))?;
    let kind = s(&row, "kind");
    let caps = row.get("caps").cloned().unwrap_or_else(Json::obj);
    let view = channel_view(&row, &read_secrets());
    let secret = ref_entry(&read_secrets(), &s(&row, "secret_ref"))
        .map(|e| s(&e, "secret"))
        .unwrap_or_default();

    let card = card_payload(
        &kind,
        "通道测试",
        "这是一条来自图铸内核的测试卡；正文留在本地，通道只发摘要。",
        "",
        &caps,
    );
    let can_send = kind == "local" || !secret.is_empty() || kind == "webhook";
    let state = if kind == "local" { "delivered" } else { "queued" };
    let outbox_id = repo::outbox_insert(&c, "test", id, state, team::now_ts())?;
    let path = write_card(root, id, outbox_id, &card)?;
    if kind == "local" {
        repo::touch_channel(&c, id, true)?;
    }
    let ts = team::now_ts() as i64;
    let mut out = Json::obj();
    out.set("channel_id", Json::Num(id as f64));
    out.set("kind", Json::Str(kind.clone()));
    out.set("outbox_id", Json::Num(outbox_id as f64));
    out.set("state", Json::Str(state.to_string()));
    out.set("card", card);
    out.set("path", Json::Str(team::rel(root, &path)));
    out.set("callback", Json::Str(s(&view, "callback")));
    out.set("ready", Json::Bool(can_send));
    out.set(
        "sign_hint",
        Json::Str(format!(
            "signature = hex(hmac_sha256(secret, \"{}\".\"<body>\"))",
            ts
        )),
    );
    crate::audit::log(
        root,
        "team.channel.test",
        &[("id", Json::Num(id as f64)), ("state", Json::Str(state.to_string()))],
    );
    Ok(out)
}

/// 决定卡出站：把摘要写进每个启用通道的 outbox（不阻塞裁决）。
pub fn fanout_decision(root: &Path, decision_id: &str) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let rows = repo::channels(&c, &project)?;
    let card = {
        let p = team::team_dir(root)
            .join("decisions")
            .join(format!("{}.json", team::safe_seg(decision_id)));
        fs::read_to_string(&p)
            .ok()
            .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
    };
    let (title, body) = match &card {
        Some(v) => {
            let q = s(v, "question");
            let opts = v
                .get("options")
                .and_then(|x| x.as_arr())
                .map(|a| {
                    a.iter()
                        .map(|o| format!("{}.{}", s(o, "id"), s(o, "label")))
                        .collect::<Vec<_>>()
                        .join(" / ")
                })
                .unwrap_or_default();
            (
                format!("待裁决：{}", q),
                format!("{}\n默认：{}\n本地决定池可看全文", opts, s(v, "default")),
            )
        }
        None => (format!("待裁决：{}", decision_id), String::new()),
    };

    let mut sent = Vec::new();
    for row in rows {
        let enabled = row.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false);
        if !enabled {
            continue;
        }
        let id = row.get("id").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
        let caps = row.get("caps").cloned().unwrap_or_else(Json::obj);
        let card_json = card_payload(&s(&row, "kind"), &title, &body, decision_id, &caps);
        let outbox_id = repo::outbox_insert(&c, decision_id, id, "queued", team::now_ts())?;
        if let Ok(p) = write_card(root, id, outbox_id, &card_json) {
            let mut o = Json::obj();
            o.set("channel_id", Json::Num(id as f64));
            o.set("outbox_id", Json::Num(outbox_id as f64));
            o.set("path", Json::Str(team::rel(root, &p)));
            sent.push(o);
        }
    }
    let mut out = Json::obj();
    out.set("decision_id", Json::Str(decision_id.to_string()));
    out.set("count", Json::Num(sent.len() as f64));
    out.set("sent", Json::Arr(sent));
    Ok(out)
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

    let ts_raw = headers
        .get("x-tuzhu-timestamp")
        .cloned()
        .unwrap_or_default();
    let sig = headers
        .get("x-tuzhu-signature")
        .cloned()
        .unwrap_or_default();
    let ts: i64 = ts_raw
        .trim()
        .parse()
        .map_err(|_| err("bad_signature", "缺少或非法的 x-tuzhu-timestamp"))?;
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
}
