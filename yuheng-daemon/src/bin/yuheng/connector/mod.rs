//! 统一连接器 / 授权底座（`channel.connector@1` + `pricing.provider@1`）。
//!
//! 一套状态机、一套 DPAPI 密钥库、一套统一 API，飞书/企微/Webhook/邮件与本机收件箱复用，
//! 采购平台价格源（立创/1688/京东/通用 HTTP/CSV）复用同一底座。
//!
//! API（server.rs 直接挂载，见 `route`）：
//! - `GET  /connectors`、`GET /connectors/:id`
//! - `POST /connectors/:id/connect`  存凭证（DPAPI）+ 进入 configuring/authorizing（OAuth 返回 state+PKCE 链接）
//! - `POST /connectors/:id/callback` OAuth 回调：校验 state / 过期 / PKCE，换 token
//! - `POST /connectors/:id/test`     发测试消息/卡片或查一个件 → connected（失败 error/expired + 退避）
//! - `POST /connectors/:id/revoke`   清除密钥并断开 → revoked（断开后不再发送/接收）
//! - `POST /connectors/:id/webhook`  入站事件/按钮回调（验签 + 白名单 + 幂等 + 限流）
//! - 采购：`/pricing/providers`、`/pricing/refresh`、`/pricing/import/{preview,apply}`、
//!   `/pricing/rfq/{export,backfill}`、`/pricing/audit`、`/pricing/boms`、`/pricing/bom`
//!
//! 边界：API 只回 `has_secret` / `secret_fields`（字段名），永不回明文或密文；日志脱敏。

pub mod csv;
pub mod feishu;
pub mod http;
pub mod platforms;
pub mod pricing;
pub mod registry;
pub mod routes;
pub mod secrets;
pub mod state;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::error::ToolError;
use crate::json::{self, Json};

use registry::ConnectorDef;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now() -> f64 {
    crate::team::now_ts()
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

fn s(v: &Json, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").trim().to_string()
}

fn truthy(v: &Json, key: &str) -> bool {
    match v.get(key) {
        Some(Json::Bool(b)) => *b,
        Some(Json::Num(n)) => *n != 0.0,
        Some(Json::Str(x)) => matches!(x.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        _ => false,
    }
}

/// 读 payload 字段：顶层优先，其次 payload.config（支持平铺与嵌套两种传法）。
fn payload_str(payload: &Json, key: &str) -> Option<String> {
    let conv = |v: &Json| -> Option<String> {
        match v {
            Json::Str(s) => Some(s.trim().to_string()),
            Json::Num(n) => Some(csv::num_str(*n)),
            Json::Bool(b) => Some(if *b { "true".into() } else { "false".into() }),
            _ => None,
        }
    };
    if let Some(v) = payload.get(key) {
        if let Some(x) = conv(v) {
            return Some(x);
        }
    }
    if let Some(cfg) = payload.get("config") {
        if let Some(v) = cfg.get(key) {
            if let Some(x) = conv(v) {
                return Some(x);
            }
        }
    }
    None
}

#[allow(dead_code)]
fn payload_str_on(obj: &Json, key: &str) -> String {
    obj.get(key)
        .and_then(|x| match x {
            Json::Str(s) => Some(s.trim().to_string()),
            Json::Num(n) => Some(csv::num_str(*n)),
            _ => None,
        })
        .unwrap_or_default()
}

fn rel_of(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .map(|x| x.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| p.to_string_lossy().replace('\\', "/"))
}

fn unsupported_err(def: &ConnectorDef) -> ToolError {
    let mut msg = format!(
        "{}不支持直接授权：{}",
        def.name,
        if def.unsupported_reason.is_empty() { "平台未提供可用的授权接口" } else { def.unsupported_reason }
    );
    if !def.alternatives.is_empty() {
        msg.push_str(" 替代方案：");
        msg.push_str(&def.alternatives.join("；"));
    }
    err("unsupported", msg)
}

fn normalize_whitelist(v: &Json) -> Json {
    let mut out = Json::obj();
    for key in ["tenants", "chats", "users"] {
        let mut items: Vec<String> = Vec::new();
        if let Some(x) = v.get(key) {
            match x {
                Json::Arr(a) => {
                    for e in a {
                        if let Some(st) = e.as_str() {
                            let t = st.trim();
                            if !t.is_empty() && !items.iter().any(|i| i == t) {
                                items.push(t.to_string());
                            }
                        }
                    }
                }
                Json::Str(st) => {
                    for part in st.split(|c| c == ',' || c == '，' || c == ';' || c == '\n' || c == ' ') {
                        let t = part.trim();
                        if !t.is_empty() && !items.iter().any(|i| i == t) {
                            items.push(t.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        out.set(key, Json::Arr(items.into_iter().map(Json::Str).collect()));
    }
    out
}

/* ------------------------------ 视图 ------------------------------ */

/// 长连接 sidecar 状态（`yuheng-feishu.exe`）：只检测存在与心跳，不负责起进程。
pub fn sidecar_status(root: &Path) -> Json {
    let mut available = false;
    let mut exe_rel = String::new();
    let names = ["yuheng-feishu.exe", "yuheng-feishu-sidecar.exe", "yuheng-feishu.cmd"];
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.to_path_buf());
        }
    }
    dirs.push(root.to_path_buf());
    dirs.push(root.join("plugins"));
    dirs.push(root.join("tools"));
    dirs.push(root.join("sidecar"));
    'outer: for d in &dirs {
        for n in &names {
            let p = d.join(n);
            if p.is_file() {
                available = true;
                exe_rel = rel_of(root, &p);
                break 'outer;
            }
        }
    }
    // 心跳：.yuheng/team/sidecar/feishu.json 的 at 字段（或文件 mtime）90 秒内算在线
    let hb = root.join(".yuheng").join("team").join("sidecar").join("feishu.json");
    let mut last_seen = 0.0f64;
    if let Ok(text) = fs::read_to_string(&hb) {
        if let Ok(v) = json::parse(text.trim_start_matches('\u{feff}')) {
            last_seen = v.get("at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        }
        if last_seen <= 0.0 {
            if let Ok(meta) = fs::metadata(&hb) {
                if let Ok(t) = meta.modified() {
                    last_seen = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
                }
            }
        }
    }
    let t = now();
    let running = last_seen > 0.0 && t - last_seen <= 90.0;
    let note = if !available {
        "未检测到事件接收 sidecar（yuheng-feishu.exe）：路径 A 群机器人 Webhook 不受影响；自建应用的入站消息与按钮回调需要 sidecar 把事件转发到本机 /connectors/feishu/webhook"
    } else if !running {
        "已安装 sidecar 但未检测到心跳：请启动 yuheng-feishu.exe（长连接），或继续使用路径 A Webhook"
    } else {
        "长连接 sidecar 在线"
    };
    let mut o = Json::obj();
    o.set("required_for", Json::Str("飞书自建应用的入站事件与按钮回调".into()));
    o.set("available", Json::Bool(available));
    o.set("running", Json::Bool(running));
    o.set("exe", Json::Str(exe_rel));
    o.set("last_seen", Json::Num(last_seen));
    o.set("last_seen_at", Json::Str(if last_seen > 0.0 { crate::team::iso_local(last_seen) } else { String::new() }));
    o.set("note", Json::Str(note.into()));
    o
}

fn cap_tags_for(def: &ConnectorDef, mode: &str) -> Vec<String> {
    let cm = registry::capabilities_map(def, mode);
    let mut tags: Vec<String> = Vec::new();
    for (k, v) in &cm {
        if *v {
            let label = match k.as_str() {
                "outbound" => "出站",
                "inbound" => "入站",
                "card_callback" => "卡片回调",
                "url_buttons" => "URL 按钮",
                "search" => "搜索",
                "price" => "价格",
                "moq" => "起订量",
                "lead_time" => "交期",
                _ => k.as_str(),
            };
            if !tags.iter().any(|t| t == label) {
                tags.push(label.to_string());
            }
        }
    }
    tags
}

/// 单个连接器的公开视图：**不含任何密钥明文/密文**，只暴露 `has_secret` 与字段名。
pub fn view(root: &Path, def: &ConnectorDef) -> Json {
    let entry = state::get(root, def.id);
    let fields = secrets::get_fields(def.id);
    let mode = {
        let m = entry.get("mode").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if m.is_empty() || !def.modes.contains(&m.as_str()) {
            def.default_mode.to_string()
        } else {
            m
        }
    };
    let mut o = registry::def_json(def);
    // 能力按当前 mode 覆盖（飞书两种路径能力不同）
    let cm = registry::capabilities_map(def, &mode);
    let mut caps = Json::obj();
    for (k, v) in &cm {
        caps.set(k, Json::Bool(*v));
    }
    o.set("capabilities", caps);
    o.set(
        "capability_tags",
        Json::Arr(cap_tags_for(def, &mode).into_iter().map(Json::Str).collect()),
    );
    o.set("mode", Json::Str(mode.clone()));
    o.set("mode_label", Json::Str(registry::mode_label(def, &mode)));
    o.set("auth_mode", Json::Str(registry::auth_mode_of(def, &mode).to_string()));

    let st = state::state_of(&entry);
    o.set("state", Json::Str(st.clone()));
    o.set("state_label", Json::Str(state::state_label(&st).to_string()));

    // 只统计当前 mode 相关的密钥字段；绝不返回字段值
    let mut rel: Vec<String> = Vec::new();
    for f in registry::fields_for_mode(def, &mode) {
        if f.secret && fields.get(f.name).map(|x| !x.is_empty()).unwrap_or(false) {
            rel.push(f.name.to_string());
        }
    }
    o.set("has_secret", Json::Bool(!rel.is_empty()));
    o.set(
        "secret_fields",
        Json::Arr(rel.into_iter().map(Json::Str).collect()),
    );

    o.set(
        "whitelist",
        entry.get("whitelist").cloned().unwrap_or_else(|| normalize_whitelist(&Json::obj())),
    );
    // 非敏感配置（防御性剔除同名字段若标记为 secret）
    let mut cfg = Json::obj();
    if let Some(kv) = entry.get("config").and_then(|x| x.as_obj()) {
        for (k, v) in kv {
            if let Some(f) = registry::field_for(def, &mode, k) {
                if f.secret {
                    continue;
                }
            }
            cfg.set(k, v.clone());
        }
    }
    o.set("config", cfg);

    let last_activity = entry.get("last_activity").and_then(|x| x.as_f64()).unwrap_or(0.0);
    o.set("last_activity", Json::Num(last_activity));
    o.set(
        "last_activity_at",
        Json::Str(if last_activity > 0.0 { crate::team::iso_local(last_activity) } else { String::new() }),
    );
    let connected_at = entry.get("connected_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
    o.set("connected_at", Json::Num(connected_at));
    o.set(
        "connected_at_text",
        Json::Str(if connected_at > 0.0 { crate::team::iso_local(connected_at) } else { String::new() }),
    );
    o.set("last_error", Json::Str(s(&entry, "last_error")));
    o.set("error_code", Json::Str(s(&entry, "error_code")));
    o.set("fail_count", Json::Num(entry.get("fail_count").and_then(|x| x.as_f64()).unwrap_or(0.0)));
    o.set("next_retry_at", Json::Num(entry.get("next_retry_at").and_then(|x| x.as_f64()).unwrap_or(0.0)));
    o.set("last_test", entry.get("last_test").cloned().unwrap_or(Json::Null));
    o.set("events", entry.get("events").cloned().unwrap_or_else(|| Json::Arr(vec![])));
    let has_pending = matches!(entry.get("pending"), Some(Json::Obj(_)));
    o.set("pending_auth", Json::Bool(has_pending));

    if def.group == "pricing" {
        o.set("cache", pricing::cache_stats(root, def.id));
        let ttl = entry
            .get("config")
            .and_then(|c| c.get("cache_ttl_hours"))
            .and_then(|x| x.as_str())
            .and_then(|x| x.parse::<f64>().ok())
            .unwrap_or(24.0);
        o.set("cache_ttl_hours", Json::Num(ttl));
        let mut rl = Json::obj();
        rl.set("per_min", Json::Num(20.0));
        rl.set("per_day", Json::Num(500.0));
        o.set("rate_limit", rl);
        o.set("read_only", Json::Bool(true));
        o.set("auto_order", Json::Bool(false));
    }
    if def.id == "feishu" {
        o.set("sidecar", sidecar_status(root));
    }
    let next = match st.as_str() {
        "unconfigured" => "connect",
        "configuring" | "authorizing" => {
            if registry::auth_mode_of(def, &mode) == "oauth2_pkce" && has_pending { "callback" } else { "test" }
        }
        "connected" => "connected",
        "expired" | "error" => "retry_test",
        "revoked" => "reconnect",
        _ => "connect",
    };
    o.set("next_step", Json::Str(next.into()));
    o
}

fn view_by_id(root: &Path, id: &str) -> Option<Json> {
    registry::find(id).map(|d| view(root, d))
}

pub fn list(root: &Path) -> Json {
    let connectors: Vec<Json> = registry::all().iter().map(|d| view(root, d)).collect();
    let mut store = Json::obj();
    store.set("backend", Json::Str("Windows DPAPI".into()));
    store.set(
        "file",
        Json::Str(secrets::path().display().to_string()),
    );
    store.set("write_only", Json::Bool(true));
    store.set("note", Json::Str("密钥只写不读；API 只返回 has_secret 与字段名".into()));
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("connectors", Json::Arr(connectors));
    out.set("matrix", registry::matrix_json());
    out.set("sidecar", sidecar_status(root));
    out.set("secrets_store", store);
    out
}

pub fn get(root: &Path, id: &str) -> Result<Json, ToolError> {
    let v = view_by_id(root, id).ok_or_else(|| err("not_found", format!("未知连接器：{}", id)))?;
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("connector", v);
    Ok(out)
}

/* ------------------------------ connect ------------------------------ */

fn connect_out(root: &Path, def: &ConnectorDef, extra: Vec<(&str, Json)>) -> Json {
    let entry = state::get(root, def.id);
    let st = state::state_of(&entry);
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("connector", Json::Str(def.id.into()));
    out.set("state", Json::Str(st.clone()));
    out.set("state_label", Json::Str(state::state_label(&st).into()));
    if st == "authorizing" {
        out.set("next", Json::Str(if registry::auth_mode_of(def, def.default_mode) == "oauth2_pkce" { "callback".into() } else { "test".into() }));
    } else if st == "connected" {
        out.set("next", Json::Str("test".into()));
    }
    for (k, v) in extra {
        out.set(k, v);
    }
    out.set("view", view(root, def));
    out
}

/// 连接/授权：保存凭证（DPAPI，不落日志），进入 configuring → authorizing（或 oauth 返回授权链接）。
pub fn connect(root: &Path, id: &str, payload: &Json) -> Result<Json, ToolError> {
    let def = registry::find(id).ok_or_else(|| err("not_found", format!("未知连接器：{}", id)))?;
    if !def.supported {
        return Err(unsupported_err(def));
    }
    let mut entry = state::get(root, id);
    let prev_state = state::state_of(&entry);
    let prev_mode = s(&entry, "mode");
    let requested = {
        let m = payload_str(payload, "mode").filter(|x| !x.is_empty());
        m.or_else(|| payload_str(payload, "auth_mode").filter(|x| !x.is_empty()))
            .unwrap_or_else(|| if prev_mode.is_empty() { def.default_mode.to_string() } else { prev_mode.clone() })
    };
    if !def.modes.contains(&requested.as_str()) {
        return Err(err(
            "mode_invalid",
            format!("{} 不支持模式 {}（可选：{}）", def.name, requested, def.modes.join(" / ")),
        ));
    }
    if id == "wecom" && requested == "app_credentials" {
        return Err(err(
            "mode_unsupported",
            "企业微信自建应用回调需要可信域名/公网桥接，首版不直接启用；请用群机器人 Webhook，或连接「通用 Webhook」+ 你自建的桥",
        ));
    }
    let mode = requested;
    let existing_fields = secrets::get_fields(id);
    let existing_config = entry.get("config").cloned().unwrap_or_else(Json::obj);

    let mut new_secret_pairs: Vec<(String, String)> = Vec::new();
    let mut has_new_secret = false;
    let mut has_config_change = false;
    let mut config_map: BTreeMap<String, String> = BTreeMap::new();
    if let Some(kv) = existing_config.as_obj() {
        for (k, v) in kv {
            if let Some(st) = v.as_str() {
                config_map.insert(k.clone(), st.to_string());
            }
        }
    }
    for f in registry::fields_for_mode(def, &mode) {
        let val = payload_str(payload, f.name).unwrap_or_default();
        let val = val.trim().to_string();
        if f.secret {
            if !val.is_empty() {
                new_secret_pairs.push((f.name.to_string(), val));
                has_new_secret = true;
            }
        } else if !val.is_empty() {
            let cur = config_map.get(f.name).cloned().unwrap_or_default();
            if cur != val {
                has_config_change = true;
            }
            config_map.insert(f.name.to_string(), val);
        }
    }
    // 补默认值
    for f in registry::fields_for_mode(def, &mode) {
        if !f.secret
            && !f.default.is_empty()
            && config_map.get(f.name).map(|x| x.trim().is_empty()).unwrap_or(true)
        {
            config_map.insert(f.name.to_string(), f.default.to_string());
        }
    }
    // 合并后的密钥表（用于必填校验）
    let mut merged_fields = existing_fields.clone();
    for (k, v) in &new_secret_pairs {
        merged_fields.insert(k.clone(), v.clone());
    }
    for f in registry::fields_for_mode(def, &mode) {
        let present = if f.secret {
            merged_fields.get(f.name).map(|x| !x.trim().is_empty()).unwrap_or(false)
        } else {
            config_map.get(f.name).map(|x| !x.trim().is_empty()).unwrap_or(false)
        };
        if f.required && !present {
            return Err(err(
                "missing_field",
                format!("缺少必填字段：{}（{}），请填写后再提交", f.label, f.name),
            ));
        }
    }
    // 采购平台：cache_ttl_hours 规范化到 0..168
    if def.group == "pricing" {
        if let Some(t) = config_map.get("cache_ttl_hours").cloned() {
            if let Ok(n) = t.trim().parse::<f64>() {
                config_map.insert("cache_ttl_hours".into(), csv::num_str(n.clamp(0.0, 168.0)));
            } else {
                config_map.insert("cache_ttl_hours".into(), "24".into());
            }
        }
    }
    let whitelist_provided = payload.get("whitelist").is_some();
    let whitelist = if let Some(w) = payload.get("whitelist") {
        normalize_whitelist(w)
    } else {
        entry.get("whitelist").cloned().unwrap_or_else(|| normalize_whitelist(&Json::obj()))
    };

    // 已连接时只改白名单/未改凭证：原地更新，不打断连接
    let only_whitelist = prev_state == "connected"
        && whitelist_provided
        && !has_new_secret
        && !has_config_change
        && mode == prev_mode;
    if only_whitelist {
        entry.set("whitelist", whitelist);
        entry.set("updated_at", Json::Num(now()));
        state::put(root, id, &entry)?;
        crate::audit::log(root, "connector.whitelist", &[("connector", Json::Str(id.into()))]);
        let _ = state::push_event(root, id, "whitelist", "白名单已更新");
        return Ok(connect_out(root, def, vec![]));
    }

    // 写密钥（DPAPI）与条目
    if !new_secret_pairs.is_empty() {
        let refs: Vec<(&str, &str)> = new_secret_pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        secrets::set_fields(id, &refs)?;
    }
    let mut config_json = Json::obj();
    for (k, v) in &config_map {
        config_json.set(k, Json::Str(v.clone()));
    }
    entry.set("mode", Json::Str(mode.clone()));
    entry.set("config", config_json);
    entry.set("whitelist", whitelist);
    entry.set("last_test", Json::Null);
    entry.set(
        "cache_ttl_hours",
        Json::Num(config_map.get("cache_ttl_hours").and_then(|x| x.parse::<f64>().ok()).unwrap_or(24.0)),
    );
    let auth_mode = registry::auth_mode_of(def, &mode);
    state::transition(&mut entry, "configuring", "", "")?;

    if auth_mode == "oauth2_pkce" {
        let st = secrets::random_hex(16);
        let verifier = secrets::random_hex(32);
        let challenge = secrets::b64url_encode(&crate::team::channel::sha256(verifier.as_bytes()));
        let t = now();
        let expires = t + 300.0;
        secrets::set_fields(id, &[("pkce_verifier", &verifier)])?;
        let mut pending = Json::obj();
        pending.set("state", Json::Str(st.clone()));
        pending.set("code_challenge", Json::Str(challenge.clone()));
        pending.set("issued_at", Json::Num(t));
        pending.set("expires_at", Json::Num(expires));
        entry.set("pending", pending);
        state::transition(&mut entry, "authorizing", "", "")?;
        state::put(root, id, &entry)?;

        let auth_url = config_map.get("auth_url").cloned().unwrap_or_default();
        let redirect = config_map.get("redirect_uri").cloned().unwrap_or_default();
        let client_id = config_map.get("client_id").cloned().unwrap_or_default();
        let scope = config_map.get("scope").cloned().unwrap_or_default();
        let sep = if auth_url.contains('?') { "&" } else { "?" };
        let mut pairs: Vec<(&str, &str)> = vec![
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", &redirect),
            ("state", &st),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ];
        if !scope.is_empty() {
            pairs.push(("scope", &scope));
        }
        let authorize_url = format!("{}{}{}", auth_url, sep, http::form_encode(&pairs));
        crate::audit::log(
            root,
            "connector.connect",
            &[
                ("connector", Json::Str(id.into())),
                ("mode", Json::Str(mode.clone())),
                ("state", Json::Str("authorizing".into())),
            ],
        );
        let _ = state::push_event(root, id, "connect", "已生成 OAuth2(PKCE) 授权链接（state 5 分钟内有效）");
        let mut out = connect_out(root, def, vec![]);
        out.set("authorize_url", Json::Str(authorize_url));
        out.set("expires_in", Json::Num(300.0));
        out.set("state", Json::Str("authorizing".into()));
        out.set("state_label", Json::Str(state::state_label("authorizing").into()));
        out.set("next", Json::Str("callback".into()));
        out.set("view", view(root, def));
        return Ok(out);
    }

    if auth_mode == "none" {
        state::transition(&mut entry, "connected", "", "")?;
        let mut lt = Json::obj();
        lt.set("at", Json::Str(crate::team::iso_local(now())));
        lt.set("ok", Json::Bool(true));
        lt.set("note", Json::Str("无需凭证，连接即就绪".into()));
        entry.set("last_test", lt);
        state::put(root, id, &entry)?;
        crate::audit::log(
            root,
            "connector.connect",
            &[
                ("connector", Json::Str(id.into())),
                ("mode", Json::Str(mode.clone())),
                ("state", Json::Str("connected".into())),
            ],
        );
        let _ = state::push_event(root, id, "connect", "已连接（无需授权）");
        return Ok(connect_out(root, def, vec![]));
    }

    state::transition(&mut entry, "authorizing", "", "")?;
    state::put(root, id, &entry)?;
    crate::audit::log(
        root,
        "connector.connect",
        &[
            ("connector", Json::Str(id.into())),
            ("mode", Json::Str(mode.clone())),
            ("state", Json::Str("authorizing".into())),
        ],
    );
    let _ = state::push_event(root, id, "connect", "凭证已保存（DPAPI），等待测试");
    // OAuth 缺失时 next 会按 pending 判断，这里显式给出 test
    let mut out = connect_out(root, def, vec![]);
    out.set("next", Json::Str("test".into()));
    out.set("state", Json::Str("authorizing".into()));
    out.set("state_label", Json::Str(state::state_label("authorizing").into()));
    Ok(out)
}

/* ------------------------------ callback（OAuth） ------------------------------ */

/// OAuth 回调：state 必须匹配且未过期（5 分钟），再用 code_verifier 过 PKCE，最后换 token（如配置了 token_url）。
pub fn callback(root: &Path, id: &str, query: &HashMap<String, String>, body: &Json) -> Result<Json, ToolError> {
    let def = registry::find(id).ok_or_else(|| err("not_found", format!("未知连接器：{}", id)))?;
    if !def.supported {
        return Err(unsupported_err(def));
    }
    let mut entry = state::get(root, id);
    let st = state::state_of(&entry);
    if st != "authorizing" {
        return Err(err(
            "state_invalid",
            format!("{} 当前状态为「{}」，没有进行中的授权回调", def.name, state::state_label(&st)),
        ));
    }
    let pending = entry
        .get("pending")
        .filter(|p| matches!(p, Json::Obj(_)))
        .cloned()
        .ok_or_else(|| err("state_invalid", "没有待处理的授权请求：请重新 connect"))?;
    let pick = |k: &str| -> String {
        if let Some(x) = body.get(k).and_then(|x| x.as_str()) {
            if !x.trim().is_empty() {
                return x.trim().to_string();
            }
        }
        query.get(k).map(|x| x.trim().to_string()).unwrap_or_default()
    };
    let denied = pick("error");
    if !denied.is_empty() {
        entry.set("pending", Json::Null);
        let msg = format!("授权被拒绝（{}）", denied);
        let _ = state::transition(&mut entry, "error", "oauth_denied", &msg);
        let _ = state::put(root, id, &entry);
        let _ = state::push_event(root, id, "callback", "OAuth 授权被拒绝");
        crate::audit::log(root, "connector.callback", &[("connector", Json::Str(id.into())), ("ok", Json::Bool(false)), ("error", Json::Str("oauth_denied".into()))]);
        return Err(err("oauth_denied", msg));
    }
    let given_state = pick("state");
    let expect_state = pending.get("state").and_then(|x| x.as_str()).unwrap_or("");
    if given_state.is_empty() || !constant_eq(&given_state, expect_state) {
        return Err(err("state_invalid", "回调 state 不匹配（可能伪造/串线），已拒绝"));
    }
    let expires_at = pending.get("expires_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let t = now();
    if expires_at <= 0.0 || t > expires_at {
        entry.set("pending", Json::Null);
        let _ = state::transition(&mut entry, "expired", "state_expired", "授权 state 已过期（超过 5 分钟）");
        let _ = state::put(root, id, &entry);
        let _ = state::push_event(root, id, "callback", "OAuth state 已过期，已拒绝");
        crate::audit::log(root, "connector.callback", &[("connector", Json::Str(id.into())), ("ok", Json::Bool(false)), ("error", Json::Str("state_expired".into()))]);
        return Err(err("state_expired", "授权 state 已过期（超过 5 分钟），请重新连接获取新的授权链接"));
    }
    let code = pick("code");
    if code.is_empty() {
        return Err(err("usage", "回调缺少 code"));
    }
    // PKCE：code_verifier 只存在 DPAPI 密钥库里，回调时重算 challenge 比对
    let verifier = secrets::get_one(id, "pkce_verifier").unwrap_or_default();
    let expect_challenge = pending.get("code_challenge").and_then(|x| x.as_str()).unwrap_or("");
    let got_challenge = secrets::b64url_encode(&crate::team::channel::sha256(verifier.as_bytes()));
    if verifier.is_empty() || !constant_eq(&got_challenge, expect_challenge) {
        return Err(err("pkce_failed", "PKCE 校验失败：code_verifier 与 code_challenge 不匹配"));
    }
    let config = entry.get("config").cloned().unwrap_or_else(Json::obj);
    let token_url = s(&config, "token_url");
    let mut note = String::from("state 与 PKCE 校验通过");
    if !token_url.is_empty() {
        let client_id = s(&config, "client_id");
        let redirect = s(&config, "redirect_uri");
        let client_secret = secrets::get_one(id, "client_secret").unwrap_or_default();
        let mut pairs: Vec<(&str, &str)> = vec![
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", client_id.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("code_verifier", verifier.as_str()),
        ];
        if !client_secret.is_empty() {
            pairs.push(("client_secret", client_secret.as_str()));
        }
        let form = http::form_encode(&pairs);
        let headers = vec![
            ("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()),
            ("Accept".to_string(), "application/json".to_string()),
        ];
        let ex = http::request("POST", &token_url, &headers, Some(&form), 12);
        let parsed = match ex {
            Ok(resp) => {
                let v = json::parse(resp.body.trim()).ok();
                if resp.status >= 200 && resp.status < 300 {
                    if let Some(v) = v {
                        if let Some(tok) = v.get("access_token").and_then(|x| x.as_str()).filter(|x| !x.trim().is_empty()) {
                            let mut sf: Vec<(&str, &str)> = vec![("access_token", tok)];
                            if let Some(rt) = v.get("refresh_token").and_then(|x| x.as_str()).filter(|x| !x.is_empty()) {
                                sf.push(("refresh_token", rt));
                            }
                            let _ = secrets::set_fields(id, &sf);
                            note = "已用 code + PKCE 换取 access_token 并保管（DPAPI）".into();
                            Ok(())
                        } else {
                            Err(err(
                                "oauth_token_failed",
                                format!("Token 接口没有返回 access_token：{}", truncate(resp.body.trim(), 160)),
                            ))
                        }
                    } else {
                        Err(err("oauth_token_failed", format!("Token 接口返回不是 JSON（HTTP {}）", resp.status)))
                    }
                } else {
                    Err(err(
                        "oauth_token_failed",
                        format!("Token 交换失败（HTTP {}）：{}", resp.status, truncate(resp.body.trim(), 160)),
                    ))
                }
            }
            Err(e) => Err(err("oauth_token_failed", e.message)),
        };
        if let Err(e) = parsed {
            let _ = state::transition(&mut entry, "error", e.code, &e.message);
            let _ = state::put(root, id, &entry);
            let _ = state::push_event(root, id, "callback", "OAuth 换取 token 失败");
            crate::audit::log(root, "connector.callback", &[("connector", Json::Str(id.into())), ("ok", Json::Bool(false)), ("error", Json::Str(e.code.into()))]);
            return Err(e);
        }
    } else {
        note.push_str("（未配置 token_url，未换取 token）");
    }
    let _ = secrets::remove_fields(id, &["pkce_verifier"]);
    entry.set("pending", Json::Null);
    state::transition(&mut entry, "connected", "", "")?;
    state::put(root, id, &entry)?;
    crate::audit::log(root, "connector.callback", &[("connector", Json::Str(id.into())), ("ok", Json::Bool(true))]);
    let _ = state::push_event(root, id, "callback", "OAuth 回调成功，连接已建立");
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("connector", Json::Str(id.into()));
    out.set("state", Json::Str("connected".into()));
    out.set("note", Json::Str(note));
    out.set("view", view(root, def));
    Ok(out)
}

/* ------------------------------ test ------------------------------ */

fn test_default_text(payload: &Json) -> (String, String) {
    let title = payload_str(payload, "title")
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| "玉衡 · 通道测试".into());
    let body = payload_str(payload, "body")
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| "连接成功！这是一条来自玉衡的测试通知。".into());
    (title, body)
}

fn dispatch_test(
    root: &Path,
    id: &str,
    def: &ConnectorDef,
    mode: &str,
    st: &str,
    config: &Json,
    fields: &BTreeMap<String, String>,
    whitelist: &Json,
    payload: &Json,
) -> Result<Json, ToolError> {
    let (title, body) = test_default_text(payload);
    match id {
        "feishu" if mode == "webhook" => {
            let url = fields.get("webhook_url").cloned().unwrap_or_default();
            if url.trim().is_empty() {
                return Err(err("feishu_config", "缺少 Webhook 地址：请重新连接填写"));
            }
            let secret = fields.get("secret").cloned().unwrap_or_default();
            let kind = payload_str(payload, "kind").unwrap_or_default();
            let send_payload = if kind == "text" || truthy(payload, "text") {
                let msg = payload_str(payload, "message")
                    .filter(|x| !x.is_empty())
                    .unwrap_or_else(|| "【玉衡】通道测试：连接成功，这是一条测试消息。".into());
                feishu::text_payload(&msg)
            } else if kind == "post" {
                feishu::post_payload(&title, &[body.as_str()])
            } else {
                let app_url = payload_str(payload, "url")
                    .filter(|x| !x.is_empty())
                    .unwrap_or_else(|| "http://127.0.0.1:7420/".into());
                let card = feishu::test_card_webhook(&title, &body, &app_url);
                feishu::interactive_payload(&card)
            };
            let resp = feishu::send_bot(&url, &secret, &send_payload, 12)?;
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("sent", Json::Str("feishu_webhook".into()));
            out.set("msg_type", Json::Str(s(&send_payload, "msg_type")));
            out.set("response", resp);
            out.set("note", Json::Str("群自定义机器人仅出站：无入站事件、无按钮回调，卡片按钮只能是打开链接".into()));
            Ok(out)
        }
        "feishu" => {
            let api_base = {
                let v = s(config, "api_base");
                if v.is_empty() { "https://open.feishu.cn".to_string() } else { v }
            };
            let app_id = s(config, "app_id");
            let app_secret = fields.get("app_secret").cloned().unwrap_or_default();
            let (token, expire) = feishu::fetch_tenant_token(&api_base, &app_id, &app_secret)?;
            let exp_str = csv::num_str(now() + expire);
            let _ = secrets::set_fields(
                id,
                &[("tenant_access_token", token.as_str()), ("token_expires_at", exp_str.as_str())],
            );
            let mut target = payload_str(payload, "target").unwrap_or_default();
            if target.is_empty() {
                target = s(config, "target");
            }
            if target.is_empty() {
                if let Some(a) = whitelist.get("chats").and_then(|x| x.as_arr()) {
                    target = a.first().and_then(|x| x.as_str()).unwrap_or("").to_string();
                }
            }
            let id_type = if target.starts_with("ou_") { "open_id" } else { "chat_id" };
            let decision_id = payload_str(payload, "decision_id").unwrap_or_default();
            let session = payload_str(payload, "session")
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| "main".into());
            let card = feishu::test_card_app(&title, &body, &decision_id, &session);
            let resp = feishu::send_app_card(&api_base, &token, &target, id_type, &card)?;
            let sc = sidecar_status(root);
            let running = sc.get("running").and_then(|x| x.as_bool()).unwrap_or(false);
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("sent", Json::Str("feishu_app_card".into()));
            out.set("msg_type", Json::Str("interactive".into()));
            out.set("receive_id_type", Json::Str(id_type.into()));
            out.set("response", resp);
            out.set("sidecar", sc);
            out.set(
                "note",
                Json::Str(if running {
                    "已发送带按钮的交互卡片，sidecar 在线".into()
                } else {
                    "卡片已发出；但未检测到长连接 sidecar 在运行，收不到群消息事件与按钮回调（路径 A Webhook 不受影响）".into()
                }),
            );
            Ok(out)
        }
        "wecom" => {
            let url = fields.get("webhook_url").cloned().unwrap_or_default();
            let content = payload_str(payload, "message")
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| platforms::summary_text(&title, &body));
            let markdown = truthy(payload, "markdown");
            let resp = platforms::wecom_send(&url, &content, markdown)?;
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("sent", Json::Str("wecom_webhook".into()));
            out.set("response", resp);
            out.set("note", Json::Str("企微群机器人 Webhook 仅出站".into()));
            Ok(out)
        }
        "webhook" => {
            let url = fields.get("url").cloned().unwrap_or_default();
            let secret = fields.get("secret").cloned().unwrap_or_default();
            let template = s(config, "template");
            let resp = platforms::webhook_send(&url, &secret, &template, &title, &body)?;
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("sent", Json::Str("webhook".into()));
            out.set("result", resp);
            out.set("note", Json::Str("已带 HMAC 签名发送；入站事件发到 /connectors/webhook/webhook 并用同一密钥验签".into()));
            Ok(out)
        }
        "email" => {
            let smtp = http::SmtpCfg {
                host: s(config, "smtp_host"),
                port: s(config, "smtp_port").parse().unwrap_or(0),
                security: {
                    let v = s(config, "security");
                    if v.is_empty() { "ssl".into() } else { v }
                },
                username: s(config, "username"),
                password: fields.get("password").cloned().unwrap_or_default(),
                from: s(config, "from_addr"),
                to: s(config, "to_addr"),
            };
            let subject = payload_str(payload, "subject")
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| "玉衡 · 通道测试".into());
            let message = payload_str(payload, "message")
                .filter(|x| !x.is_empty())
                .unwrap_or_else(|| format!("{}\n\n这是一封来自玉衡（YUHENG）的 SMTP 测试邮件：能收到说明服务器/账号/授权码配置正确。", body));
            let to_override = payload_str(payload, "to").filter(|x| !x.is_empty());
            http::send_smtp(&smtp, &subject, &message, to_override.as_deref())?;
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("sent", Json::Str("email".into()));
            out.set("subject", Json::Str(subject));
            out.set("to", Json::Str(to_override.unwrap_or_else(|| s(config, "to_addr"))));
            out.set("note", Json::Str("SMTP 出站测试邮件已发送".into()));
            Ok(out)
        }
        "local" => {
            let r = platforms::local_inbox(root, &title, &body, "test")?;
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("sent", Json::Str("local_inbox".into()));
            out.set("result", r);
            out.set("note", Json::Str("已写入本机应用内收件箱（离线可用）".into()));
            Ok(out)
        }
        "oauth" => {
            if st == "connected" {
                let mut out = Json::obj();
                out.set("ok", Json::Bool(true));
                out.set("note", Json::Str("OAuth 授权已完成且有效（通用适配位无固定业务接口）".into()));
                Ok(out)
            } else {
                Err(err(
                    "not_authorized",
                    "请先完成 OAuth 授权回调：打开 connect 返回的 authorize_url，把回调里的 state 与 code 提交到 /connectors/oauth/callback",
                ))
            }
        }
        _ if def.group == "pricing" => pricing::test_provider(root, id, payload),
        _ => Err(err("unknown_connector", format!("未知连接器：{}", id))),
    }
}

/// 测试连接：发送测试消息/卡片或查一个件；成功 → connected，失败 → error/expired + 退避。
pub fn test(root: &Path, id: &str, payload: &Json) -> Result<Json, ToolError> {
    let def = registry::find(id).ok_or_else(|| err("not_found", format!("未知连接器：{}", id)))?;
    if !def.supported {
        return Err(unsupported_err(def));
    }
    let mut entry = state::get(root, id);
    let st = state::state_of(&entry);
    if st == "revoked" {
        return Err(err("revoked", "连接已断开：请重新连接授权后再测试"));
    }
    if st == "unconfigured" {
        return Err(err("not_configured", "还没有配置凭证：请先完成连接"));
    }
    let t = now();
    let next_at = entry.get("next_retry_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
    if next_at > t {
        return Err(err(
            "backoff",
            format!("上次测试失败，请 {:.0} 秒后再试（失败退避中）", next_at - t),
        ));
    }
    let mode = {
        let m = s(&entry, "mode");
        if m.is_empty() { def.default_mode.to_string() } else { m }
    };
    let fields = secrets::get_fields(id);
    let config = entry.get("config").cloned().unwrap_or_else(Json::obj);
    let whitelist = entry.get("whitelist").cloned().unwrap_or_else(|| normalize_whitelist(&Json::obj()));
    let result = dispatch_test(root, id, def, &mode, &st, &config, &fields, &whitelist, payload);
    match result {
        Ok(v) => {
            state::transition(&mut entry, "connected", "", "")?;
            let mut lt = Json::obj();
            lt.set("at", Json::Str(crate::team::iso_local(t)));
            lt.set("ok", Json::Bool(true));
            lt.set("mode", Json::Str(mode.clone()));
            lt.set("note", v.get("note").cloned().unwrap_or(Json::Str(String::new())));
            entry.set("last_test", lt);
            state::put(root, id, &entry)?;
            crate::audit::log(
                root,
                "connector.test",
                &[
                    ("connector", Json::Str(id.into())),
                    ("mode", Json::Str(mode)),
                    ("ok", Json::Bool(true)),
                ],
            );
            let _ = state::push_event(root, id, "test", "测试通过，连接正常");
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("connector", Json::Str(id.into()));
            out.set("state", Json::Str("connected".into()));
            out.set("result", v);
            out.set("view", view(root, def));
            Ok(out)
        }
        Err(e) => {
            let fail_state = if e.code.contains("unauthorized") || e.code.contains("token_expired") || e.code == "expired" {
                "expired"
            } else {
                "error"
            };
            let fails = entry.get("fail_count").and_then(|x| x.as_f64()).unwrap_or(0.0) + 1.0;
            entry.set("fail_count", Json::Num(fails));
            let wait = (5.0 * 2f64.powf((fails - 1.0).min(5.0))).min(300.0);
            entry.set("next_retry_at", Json::Num(t + wait));
            let _ = state::transition(&mut entry, fail_state, e.code, &e.message);
            let _ = state::put(root, id, &entry);
            crate::audit::log(
                root,
                "connector.test",
                &[
                    ("connector", Json::Str(id.into())),
                    ("mode", Json::Str(mode)),
                    ("ok", Json::Bool(false)),
                    ("error", Json::Str(e.code.into())),
                ],
            );
            let _ = state::push_event(root, id, "test", &format!("测试失败：{}", truncate(&e.message, 120)));
            Err(e)
        }
    }
}

/* ------------------------------ revoke ------------------------------ */

/// 断开授权：删除 DPAPI 密钥、清 pending、状态置 revoked；断开后 test/webhook/刷新都不再发送。
pub fn revoke(root: &Path, id: &str, _payload: &Json) -> Result<Json, ToolError> {
    let def = registry::find(id).ok_or_else(|| err("not_found", format!("未知连接器：{}", id)))?;
    secrets::delete(id)?;
    let mut entry = state::get(root, id);
    let _ = state::transition(&mut entry, "revoked", "", "");
    let _ = state::put(root, id, &entry);
    let _ = state::push_event(root, id, "revoke", "已断开并清除密钥（历史日志保留）");
    crate::audit::log(
        root,
        "connector.revoke",
        &[("connector", Json::Str(id.into())), ("ok", Json::Bool(true))],
    );
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("connector", Json::Str(id.into()));
    out.set("state", Json::Str("revoked".into()));
    out.set("state_label", Json::Str(state::state_label("revoked").into()));
    out.set("view", view(root, def));
    Ok(out)
}

/* ------------------------------ webhook（入站） ------------------------------ */

/// 入站事件/按钮回调：限流 → 验签 → 白名单 → 去重幂等 → 业务映射（event.push / decision / approval）。
pub fn webhook(root: &Path, id: &str, headers: &HashMap<String, String>, raw: &str) -> Result<Json, ToolError> {
    let def = registry::find(id).ok_or_else(|| err("not_found", format!("未知连接器：{}", id)))?;
    if !def.supported {
        return Err(unsupported_err(def));
    }
    let mut entry = state::get(root, id);
    let st = state::state_of(&entry);
    if st == "revoked" {
        return Err(err("revoked", "连接已断开：不再接收事件"));
    }
    let t = now();
    if !state::rate_allow(&mut entry, "events", 30, 60.0, 0, t) {
        let _ = state::put(root, id, &entry);
        return Err(err("rate_limited", "事件触发限流（30 次/分钟），请稍后重试"));
    }
    let _ = state::put(root, id, &entry);
    let config = entry.get("config").cloned().unwrap_or_else(Json::obj);
    let whitelist = entry.get("whitelist").cloned().unwrap_or_else(|| normalize_whitelist(&Json::obj()));
    let fields = secrets::get_fields(id);
    let result = match id {
        "feishu" => {
            let mode = {
                let m = s(&entry, "mode");
                if m.is_empty() { def.default_mode.to_string() } else { m }
            };
            if mode != "app_credentials" {
                Err(err(
                    "no_inbound",
                    "飞书群自定义机器人（路径 A）只能出站：收不到群消息事件，也不支持按钮回调；如需入站/按钮回调请改用企业自建应用 + sidecar",
                ))
            } else if st != "connected" {
                Err(err("not_connected", "飞书自建应用尚未连接成功（请先完成测试），暂不接收事件"))
            } else {
                feishu::handle_inbound(root, headers, raw, &fields, &config, &whitelist)
            }
        }
        "webhook" => {
            if st != "connected" {
                Err(err("not_connected", "通用 Webhook 尚未连接成功，暂不接收入站事件"))
            } else {
                let secret = fields.get("secret").cloned().unwrap_or_default();
                platforms::webhook_verify(&secret, headers, raw)?;
                let v = json::parse(raw).map_err(|e| err("bad_json", format!("入站事件不是 JSON: {}", e)))?;
                let event_id = {
                    let a = s(&v, "event_id");
                    if a.is_empty() {
                        headers.get("x-yuheng-event-id").cloned().unwrap_or_default()
                    } else {
                        a
                    }
                };
                let dedupe = if event_id.is_empty() {
                    crate::team::stable_hash(&format!("webhook|{}", raw))
                } else {
                    format!("webhook:{}", event_id)
                };
                if !state::seen_once(root, "webhook", &dedupe)? {
                    let mut out = Json::obj();
                    out.set("ok", Json::Bool(true));
                    out.set("duplicate", Json::Bool(true));
                    out.set("event_id", Json::Str(event_id));
                    return Ok(out);
                }
                let title = {
                    let a = s(&v, "title");
                    if a.is_empty() { "Webhook 入站消息".into() } else { a }
                };
                let body = {
                    let a = s(&v, "body");
                    let b = s(&v, "text");
                    if !a.is_empty() { a } else if !b.is_empty() { b } else { truncate(raw, 2000) }
                };
                let mut env = Json::obj();
                env.set("v", Json::Num(1.0));
                env.set("kind", Json::Str("im_message".into()));
                env.set("title", Json::Str(truncate(&title, 40)));
                env.set("body", Json::Str(truncate(&body, 2000)));
                let mut src = Json::obj();
                src.set("type", Json::Str("webhook".into()));
                src.set("ref", Json::Str("generic".into()));
                src.set("actor", Json::Str("外部 Webhook".into()));
                src.set("trust", Json::Str("external".into()));
                env.set("source", src);
                env.set("dedupe_key", Json::Str(crate::team::stable_hash(&format!("webhook|{}", dedupe))));
                let mut args: HashMap<String, String> = HashMap::new();
                args.insert("envelope".to_string(), env.to_compact());
                let pushed = crate::team::envelope::event_push(root, &args)?;
                let eid = pushed.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let _ = state::push_event(root, "webhook", "inbound", &format!("通用 Webhook 入站 · 已接入事件管线 {}", truncate(&eid, 24)));
                let mut out = Json::obj();
                out.set("ok", Json::Bool(true));
                out.set("duplicate", Json::Bool(false));
                out.set("applied", Json::Str("event.push".into()));
                out.set("event", pushed);
                Ok(out)
            }
        }
        _ => Err(err("no_inbound", format!("{} 不支持入站事件/回调", def.name))),
    };
    match result {
        Ok(v) => {
            let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(true);
            crate::audit::log(
                root,
                "connector.webhook",
                &[
                    ("connector", Json::Str(id.into())),
                    ("ok", Json::Bool(ok)),
                    ("duplicate", Json::Bool(v.get("duplicate").and_then(|x| x.as_bool()).unwrap_or(false))),
                ],
            );
            Ok(v)
        }
        Err(e) => {
            crate::audit::log(
                root,
                "connector.webhook",
                &[
                    ("connector", Json::Str(id.into())),
                    ("ok", Json::Bool(false)),
                    ("error", Json::Str(e.code.into())),
                ],
            );
            Err(e)
        }
    }
}

/// 路由辅助：把 `/connectors/...` / `/pricing/...` 的 path 拆成 (id, action)。
/// 返回 None 表示不是本模块的路径。
pub fn parse_route(method: &str, path: &str) -> Option<(String, String, Option<String>)> {
    // 返回 (route_kind, id_or_action, sub)：
    // GET  /connectors            -> ("list", "", None)
    // GET  /connectors/<id>        -> ("get", id, None)
    // POST /connectors/<id>/<act>  -> ("post", id, Some(act))
    // GET/POST /pricing/...        -> ("pricing", action..., ...)
    if path == "/connectors" && method == "GET" {
        return Some(("list".into(), String::new(), None));
    }
    if let Some(rest) = path.strip_prefix("/connectors/") {
        let mut parts = rest.split('/');
        let id = parts.next().unwrap_or("");
        if id.is_empty() {
            return None;
        }
        let action = parts.next().unwrap_or("");
        if action.is_empty() && method == "GET" {
            return Some(("get".into(), id.to_string(), None));
        }
        if !action.is_empty() && method == "POST" {
            return Some(("post".into(), id.to_string(), Some(action.to_string())));
        }
        return None;
    }
    if path == "/pricing/providers" && method == "GET" {
        return Some(("pricing_providers".into(), String::new(), None));
    }
    if let Some(rest) = path.strip_prefix("/pricing/") {
        let action = rest.trim_matches('/').to_string();
        if !action.is_empty() {
            return Some(("pricing".into(), action, None));
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    // 测试在单独文件里维护，避免主模块过长
    include!("tests.rs");
}
