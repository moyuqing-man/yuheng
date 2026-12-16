//! 飞书连接器：路径 A 群自定义机器人 Webhook（仅出站 + URL 按钮）；路径 B 企业自建应用
//! （App 凭证换 tenant_access_token 发带按钮交互卡片；事件/按钮回调经 sidecar 转发到本机 webhook）。
//!
//! 这里不实现飞书长连接本身（内核零依赖）：长连接由可选 sidecar `yuheng-feishu.exe` 承担，
//! sidecar 通过插件协议把事件 POST 到 `/connectors/feishu/webhook`，本模块负责验签/白名单/幂等/业务映射。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use crate::error::ToolError;
use crate::json::{self, Json};

use super::secrets;
use super::{http, state};

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn truncate(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        chars[..n].iter().collect()
    }
}

fn mask_id(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 4 {
        return "****".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("****{}", tail)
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
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/* ------------------------------ 错误码人话 ------------------------------ */

pub fn humanize_error(code: i64, msg: &str) -> String {
    let hint = match code {
        99991663 | 99991661 | 99991668 => "tenant_access_token 无效或已过期，请检查 App ID / App Secret 并重新连接",
        99991672 | 99991679 | 99991676 => "应用未开通所需权限（如 im:message / card.action.trigger），请到飞书开放平台申请权限并重新发布应用",
        99992361 | 99992354 => "应用未发布，或机器人不在目标群/未开通机器人能力",
        19021 => "签名校验失败（或时间戳超出 1 小时），请检查 Webhook 签名密钥与本机时间",
        19024 => "本机 IP 不在群机器人安全设置的 IP 白名单内",
        9499 | 99991400 => "触发飞书频率限制，请稍后再试",
        230001 | 230002 | 230025 => "卡片内容不合法（检查卡片 JSON 字段）",
        _ => {
            if code == 0 {
                return String::new();
            }
            return format!(
                "飞书返回错误（code {}）：{}",
                code,
                if msg.trim().is_empty() { "未知错误" } else { msg }
            );
        }
    };
    format!("{}（code {}：{}）", hint, code, truncate(msg.trim(), 120))
}

/* ------------------------------ 签名与载荷 ------------------------------ */

/// 飞书群自定义机器人签名：`Base64(HMAC-SHA256(key = "<timestamp>\n<secret>", msg = ""))`。
pub fn bot_sign(secret: &str, timestamp: i64) -> String {
    let key = format!("{}\n{}", timestamp, secret);
    let mac = crate::team::channel::hmac_sha256(key.as_bytes(), b"");
    secrets::b64_encode(&mac)
}

pub fn text_payload(text: &str) -> Json {
    let mut content = Json::obj();
    content.set("text", Json::Str(text.to_string()));
    let mut o = Json::obj();
    o.set("msg_type", Json::Str("text".into()));
    o.set("content", content);
    o
}

pub fn interactive_payload(card: &Json) -> Json {
    let mut o = Json::obj();
    o.set("msg_type", Json::Str("interactive".into()));
    o.set("card", card.clone());
    o
}

/// 飞书富文本 post：`{"zh_cn":{"title":…,"content":[[{"tag":"text","text":…}]]}}`。
pub fn post_payload(title: &str, lines: &[&str]) -> Json {
    let mut zh = Json::obj();
    zh.set("title", Json::Str(title.to_string()));
    let mut nodes = Vec::new();
    for l in lines {
        let mut n = Json::obj();
        n.set("tag", Json::Str("text".into()));
        n.set("text", Json::Str((*l).to_string()));
        nodes.push(n);
    }
    zh.set("content", Json::Arr(vec![Json::Arr(nodes)]));
    let mut content = Json::obj();
    content.set("zh_cn", zh);
    let mut o = Json::obj();
    o.set("msg_type", Json::Str("post".into()));
    o.set("content", content);
    o
}

/// 路径 A 测试卡片：URL 按钮（群自定义机器人无按钮回调，只能打开链接）。
pub fn test_card_webhook(title: &str, body: &str, app_url: &str) -> Json {
    let mut header = Json::obj();
    let mut ht = Json::obj();
    ht.set("tag", Json::Str("plain_text".into()));
    ht.set("content", Json::Str(truncate(title, 60)));
    header.set("title", ht);
    header.set("template", Json::Str("blue".into()));

    let mut div = Json::obj();
    div.set("tag", Json::Str("div".into()));
    let mut dt = Json::obj();
    dt.set("tag", Json::Str("lark_md".into()));
    dt.set("content", Json::Str(format!("{}\n\n_本卡片由玉衡连接器测试发出；群自定义机器人仅出站，按钮为打开链接。_", body)));
    div.set("text", dt);

    let mut btn = Json::obj();
    btn.set("tag", Json::Str("button".into()));
    btn.set("type", Json::Str("primary".into()));
    let mut bt = Json::obj();
    bt.set("tag", Json::Str("plain_text".into()));
    bt.set("content", Json::Str("打开玉衡".into()));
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
    card.set("config", {
        let mut c = Json::obj();
        c.set("wide_screen_mode", Json::Bool(true));
        c
    });
    card.set("header", header);
    card.set("elements", Json::Arr(vec![div, action]));
    card
}

/// 路径 B 交互卡片：带回调按钮（批准 / 拒绝 / 打开玉衡）。
pub fn test_card_app(title: &str, body: &str, decision_id: &str, session: &str) -> Json {
    let mut header = Json::obj();
    let mut ht = Json::obj();
    ht.set("tag", Json::Str("plain_text".into()));
    ht.set("content", Json::Str(truncate(title, 60)));
    header.set("title", ht);
    header.set("template", Json::Str("blue".into()));

    let mut md = Json::obj();
    md.set("tag", Json::Str("markdown".into()));
    md.set("content", Json::Str(format!("{}\n\n_按钮回调经长连接 sidecar 回到本机，驱动决定卡/审批。_", body)));

    let mk_btn = |label: &str, kind: &str, act: &str| -> Json {
        let mut b = Json::obj();
        b.set("tag", Json::Str("button".into()));
        b.set("text", {
            let mut t = Json::obj();
            t.set("tag", Json::Str("plain_text".into()));
            t.set("content", Json::Str(label.to_string()));
            t
        });
        b.set("type", Json::Str(kind.into()));
        let mut val = Json::obj();
        val.set("act", Json::Str(act.into()));
        if !decision_id.is_empty() {
            val.set("decision_id", Json::Str(decision_id.to_string()));
            val.set("option", Json::Str(if act == "approve" { "yes" } else { "no" }.into()));
        }
        if !session.is_empty() {
            val.set("session", Json::Str(session.to_string()));
        }
        let mut bh = Json::obj();
        bh.set("type", Json::Str("callback".into()));
        bh.set("value", val);
        b.set("behaviors", Json::Arr(vec![bh]));
        b
    };

    let mut open = Json::obj();
    open.set("tag", Json::Str("button".into()));
    open.set("type", Json::Str("default".into()));
    open.set("text", {
        let mut t = Json::obj();
        t.set("tag", Json::Str("plain_text".into()));
        t.set("content", Json::Str("打开玉衡".into()));
        t
    });
    let mut u = Json::obj();
    u.set("url", Json::Str("http://127.0.0.1:7420/m".into()));
    open.set("multi_url", u);

    let mut cols = Json::obj();
    cols.set("tag", Json::Str("column_set".into()));
    cols.set("flex_mode", Json::Str("none".into()));
    let mut col = Json::obj();
    col.set("tag", Json::Str("column".into()));
    col.set("width", Json::Str("auto".into()));
    col.set(
        "elements",
        Json::Arr(vec![
            mk_btn("批准", "primary", "approve"),
            mk_btn("拒绝", "danger", "reject"),
            open,
        ]),
    );
    cols.set("columns", Json::Arr(vec![col]));

    let mut body_obj = Json::obj();
    body_obj.set("elements", Json::Arr(vec![md, cols]));

    let mut card = Json::obj();
    card.set("schema", Json::Str("2.0".into()));
    let mut cfg = Json::obj();
    cfg.set("update_multi", Json::Bool(true));
    card.set("config", cfg);
    card.set("header", header);
    card.set("body", body_obj);
    card
}

/* ------------------------------ 出站 ------------------------------ */

fn parse_feishu_resp(resp: &http::HttpResp, stage: &str) -> Result<Json, ToolError> {
    let v = json::parse(resp.body.trim()).map_err(|e| {
        err(
            "feishu_bad_response",
            format!(
                "{}：飞书返回不是 JSON（HTTP {}，{}）：{}",
                stage,
                resp.status,
                e,
                truncate(resp.body.trim(), 120)
            ),
        )
    })?;
    let code = v
        .get("code")
        .and_then(|x| x.as_f64())
        .or_else(|| v.get("StatusCode").and_then(|x| x.as_f64()))
        .unwrap_or(if resp.status >= 200 && resp.status < 300 { 0.0 } else { -1.0 }) as i64;
    let msg = v
        .get("msg")
        .and_then(|x| x.as_str())
        .or_else(|| v.get("StatusMessage").and_then(|x| x.as_str()))
        .unwrap_or("")
        .to_string();
    if code != 0 {
        let human = humanize_error(code, &msg);
        let ec = if matches!(code, 99991663 | 99991661 | 99991668) {
            "feishu_token_expired"
        } else {
            "feishu_error"
        };
        return Err(err(ec, format!("{}：{}", stage, human)));
    }
    if resp.status == 401 || resp.status == 403 {
        return Err(err(
            "feishu_unauthorized",
            format!("{}：飞书鉴权失败（HTTP {}），请检查凭证/权限", stage, resp.status),
        ));
    }
    Ok(v)
}

/// 路径 A：发群自定义机器人 Webhook。payload 是已组好的 `{msg_type, content|card}`。
pub fn send_bot(url: &str, secret: &str, payload: &Json, timeout_secs: u64) -> Result<Json, ToolError> {
    if url.trim().is_empty() {
        return Err(err("feishu_config", "缺少 Webhook 地址"));
    }
    let mut body = payload.clone();
    if !secret.trim().is_empty() {
        let ts = crate::team::now_ts() as i64;
        body.set("timestamp", Json::Str(ts.to_string()));
        body.set("sign", Json::Str(bot_sign(secret.trim(), ts)));
    }
    let headers = vec![("Content-Type".to_string(), "application/json; charset=utf-8".to_string())];
    let resp = http::request("POST", url.trim(), &headers, Some(&body.to_compact()), timeout_secs)?;
    parse_feishu_resp(&resp, "发送群消息")
}

/// 用 App ID / App Secret 换 `tenant_access_token`。
pub fn fetch_tenant_token(api_base: &str, app_id: &str, app_secret: &str) -> Result<(String, f64), ToolError> {
    if app_id.trim().is_empty() || app_secret.trim().is_empty() {
        return Err(err("feishu_config", "缺少 App ID 或 App Secret"));
    }
    let base = api_base.trim().trim_end_matches('/');
    let url = format!("{}/open-apis/auth/v3/tenant_access_token/internal", base);
    let mut body = Json::obj();
    body.set("app_id", Json::Str(app_id.trim().to_string()));
    body.set("app_secret", Json::Str(app_secret.trim().to_string()));
    let headers = vec![("Content-Type".to_string(), "application/json; charset=utf-8".to_string())];
    let resp = http::request("POST", &url, &headers, Some(&body.to_compact()), 15)?;
    let v = parse_feishu_resp(&resp, "获取 tenant_access_token")?;
    let token = v
        .get("tenant_access_token")
        .and_then(|x| x.as_str())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("feishu_auth", "飞书没有返回 tenant_access_token，请检查 App ID / App Secret"))?
        .to_string();
    let expire = v.get("expire").and_then(|x| x.as_f64()).unwrap_or(7200.0);
    Ok((token, expire))
}

/// 路径 B：以应用机器人身份发交互卡片到群/用户。
pub fn send_app_card(
    api_base: &str,
    token: &str,
    receive_id: &str,
    id_type: &str,
    card: &Json,
) -> Result<Json, ToolError> {
    if receive_id.trim().is_empty() {
        return Err(err(
            "feishu_target",
            "缺少接收群 chat_id：请在第 5 步白名单里填监听群，或在凭证里填测试接收群 chat_id",
        ));
    }
    let base = api_base.trim().trim_end_matches('/');
    let url = format!("{}/open-apis/im/v1/messages?receive_id_type={}", base, id_type);
    let mut body = Json::obj();
    body.set("receive_id", Json::Str(receive_id.trim().to_string()));
    body.set("msg_type", Json::Str("interactive".into()));
    body.set("content", Json::Str(card.to_compact()));
    let headers = vec![
        ("Content-Type".to_string(), "application/json; charset=utf-8".to_string()),
        ("Authorization".to_string(), format!("Bearer {}", token)),
    ];
    let resp = http::request("POST", &url, &headers, Some(&body.to_compact()), 15)?;
    parse_feishu_resp(&resp, "发送交互卡片")
}

/* ------------------------------ 入站事件 ------------------------------ */

fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> &'a str {
    headers.get(&name.to_ascii_lowercase()).map(|s| s.as_str()).unwrap_or("")
}

fn str_list(v: &Json, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_arr())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default()
}

/// 白名单校验：配置了哪个维度就校验哪个维度；空白的维度不限制。
fn whitelist_allow(whitelist: &Json, tenant: &str, chat: &str, user: &str) -> Result<(), ToolError> {
    let tenants = str_list(whitelist, "tenants");
    if !tenants.is_empty() && !tenant.is_empty() && !tenants.iter().any(|x| x == tenant) {
        return Err(err("whitelist_denied", format!("租户 {} 不在监听白名单内", mask_id(tenant))));
    }
    let chats = str_list(whitelist, "chats");
    if !chats.is_empty() && !chat.is_empty() && !chats.iter().any(|x| x == chat) {
        return Err(err("whitelist_denied", format!("群 {} 不在监听白名单内", mask_id(chat))));
    }
    let users = str_list(whitelist, "users");
    if !users.is_empty() && !user.is_empty() && !users.iter().any(|x| x == user) {
        return Err(err("whitelist_denied", format!("用户 {} 不在监听白名单内", mask_id(user))));
    }
    Ok(())
}

/// 事件验签：优先 Encrypt Key 的 x-lark-signature，否则校验 Verification Token。
pub fn verify_event(
    headers: &HashMap<String, String>,
    raw: &str,
    verification_token: &str,
    encrypt_key: &str,
) -> Result<(), ToolError> {
    if !encrypt_key.trim().is_empty() {
        let ts = header(headers, "x-lark-timestamp");
        let nonce = header(headers, "x-lark-nonce");
        let sig = header(headers, "x-lark-signature");
        if ts.is_empty() || nonce.is_empty() || sig.is_empty() {
            return Err(err(
                "bad_signature",
                "缺少 x-lark-timestamp / x-lark-nonce / x-lark-signature，已拒绝",
            ));
        }
        let expect = secrets::hex_encode(&crate::team::channel::sha256(
            format!("{}{}{}{}", ts, nonce, encrypt_key.trim(), raw).as_bytes(),
        ));
        if !constant_eq(&expect, sig.trim()) {
            return Err(err("bad_signature", "事件签名不匹配"));
        }
        return Ok(());
    }
    if !verification_token.trim().is_empty() {
        let v = json::parse(raw).map_err(|e| err("bad_json", format!("事件 body 不是 JSON: {}", e)))?;
        let got = v
            .get("header")
            .and_then(|h| h.get("token"))
            .and_then(|x| x.as_str())
            .or_else(|| v.get("token").and_then(|x| x.as_str()))
            .unwrap_or("");
        if got.is_empty() || !constant_eq(verification_token.trim(), got) {
            return Err(err("bad_signature", "Verification Token 不匹配"));
        }
        return Ok(());
    }
    Err(err(
        "bad_signature",
        "未配置 Verification Token / Encrypt Key，无法验签，已拒绝入站事件",
    ))
}

fn value_to_obj(v: &Json) -> Json {
    match v {
        Json::Str(s) => json::parse(s.trim()).unwrap_or_else(|_| {
            let mut o = Json::obj();
            o.set("act", Json::Str(s.clone()));
            o
        }),
        other => other.clone(),
    }
}

fn updated_card(action: &str, note: &str, ok: bool) -> Json {
    let mut header = Json::obj();
    let mut ht = Json::obj();
    ht.set("tag", Json::Str("plain_text".into()));
    let title = match action {
        "approve" | "yes" => "已批准",
        "reject" | "no" => "已拒绝",
        "decide" | "option" => "已选择",
        "open" => "已打开玉衡",
        _ => "已处理",
    };
    ht.set("content", Json::Str(format!("玉衡 · {}", title)));
    header.set("title", ht);
    header.set("template", Json::Str(if ok { "green".into() } else { "red".into() }));

    let mut md = Json::obj();
    md.set("tag", Json::Str("markdown".into()));
    md.set(
        "content",
        Json::Str(format!(
            "**{}**\n\n{}\n\n_由飞书交互卡片回调处理，卡片已原地更新。_",
            title,
            if note.is_empty() { "操作已记录" } else { note }
        )),
    );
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

fn apply_card_action(root: &Path, value: &Json, operator: &str) -> Result<(Json, String, bool), ToolError> {
    let act = {
        let a = s(value, "act");
        if a.is_empty() { s(value, "action") } else { a }
    };
    let decision_id = s(value, "decision_id");
    let option = s(value, "option");
    let session = s(value, "session");
    let mut applied = Json::obj();
    applied.set("action", Json::Str(act.clone()));
    let mut note = String::new();
    let mut ok = true;

    if !decision_id.is_empty() && (act == "decide" || act == "option" || act == "approve" || act == "reject" || !option.is_empty()) {
        let mut args: HashMap<String, String> = HashMap::new();
        args.insert("decision".to_string(), decision_id.clone());
        let opt = if option.is_empty() {
            if act == "approve" { "yes".to_string() } else if act == "reject" { "no".to_string() } else { String::new() }
        } else {
            option.clone()
        };
        if !opt.is_empty() {
            args.insert("option".to_string(), opt.clone());
        }
        args.insert("via".to_string(), "feishu".to_string());
        args.insert("note".to_string(), format!("飞书卡片按钮由 {} 点击", mask_id(operator)));
        match crate::team::decision::decide(root, &args) {
            Ok(r) => {
                applied.set("decision", r);
                note = format!("决定卡 {} 已选择 {}", mask_id(&decision_id), opt);
            }
            Err(e) => {
                ok = false;
                note = format!("决定卡处理失败：{}", e.message);
                applied.set("error", Json::Str(e.message));
            }
        }
    } else if !session.is_empty() && (act == "approve" || act == "reject") {
        let mut args: HashMap<String, String> = HashMap::new();
        args.insert("session".to_string(), session.clone());
        if act == "approve" {
            args.insert("approve".to_string(), "1".to_string());
        } else {
            args.insert("deny".to_string(), "1".to_string());
        }
        match crate::agent::agent_run(root, &args) {
            Ok(r) => {
                applied.set("approval", r);
                note = if act == "approve" { "审批已批准（会话挂起项已放行）".into() } else { "审批已拒绝".into() };
            }
            Err(e) => {
                ok = false;
                note = format!("审批处理失败：{}", e.message);
                applied.set("error", Json::Str(e.message));
            }
        }
    } else if act == "open" {
        applied.set("url", Json::Str("/m".into()));
        note = "已打开玉衡手机页 /m".into();
    } else if !s(value, "question_id").is_empty() {
        // 选项卡答案：落本地 answers 目录，供 ask.user 恢复（PC-30 接入后直接消费）
        let qid = s(value, "question_id");
        let dir = state::connectors_dir(root).join("answers");
        fs::create_dir_all(&dir).map_err(|e| err("io", format!("建答案目录失败: {}", e)))?;
        let mut ans = Json::obj();
        ans.set("question_id", Json::Str(qid.clone()));
        ans.set("option", Json::Str(option.clone()));
        ans.set("text", Json::Str(s(value, "text")));
        ans.set("by", Json::Str(mask_id(operator)));
        ans.set("at", Json::Str(crate::team::iso_local(crate::team::now_ts())));
        let p = dir.join(format!("{}.json", crate::team::safe_seg(&qid)));
        fs::write(&p, ans.to_pretty()).map_err(|e| err("io", format!("写答案失败: {}", e)))?;
        applied.set("answer", Json::Str(crate::team::rel(root, &p)));
        note = format!("选项卡 {} 已选择 {}", mask_id(&qid), option);
    } else {
        ok = false;
        note = "未识别的按钮动作（仅支持决定卡/审批/选项/打开玉衡）".into();
        applied.set("error", Json::Str(note.clone()));
    }
    Ok((applied, note, ok))
}

/// 处理 sidecar 转发来的飞书事件（`im.message.receive_v1` / `card.action.trigger`）。
pub fn handle_inbound(
    root: &Path,
    headers: &HashMap<String, String>,
    raw: &str,
    fields: &BTreeMap<String, String>,
    _config: &Json,
    whitelist: &Json,
) -> Result<Json, ToolError> {
    let verification_token = fields.get("verification_token").cloned().unwrap_or_default();
    let encrypt_key = fields.get("encrypt_key").cloned().unwrap_or_default();

    // URL 校验（开放平台配置事件订阅时的 challenge）
    if let Ok(v) = json::parse(raw) {
        if let Some(ch) = v.get("challenge").and_then(|x| x.as_str()) {
            let tok = v.get("token").and_then(|x| x.as_str()).unwrap_or("");
            if !verification_token.is_empty() && !constant_eq(tok, &verification_token) {
                return Err(err("bad_signature", "challenge 校验 token 不匹配"));
            }
            let mut out = Json::obj();
            out.set("ok", Json::Bool(true));
            out.set("challenge", Json::Str(ch.to_string()));
            return Ok(out);
        }
    }

    verify_event(headers, raw, &verification_token, &encrypt_key)?;

    let v = json::parse(raw).map_err(|e| err("bad_json", format!("事件 body 不是 JSON: {}", e)))?;
    let (event_id, event_type, tenant) = if let Some(h) = v.get("header") {
        (
            s(h, "event_id"),
            s(h, "event_type"),
            s(h, "tenant_id"),
        )
    } else {
        (
            {
                let id = s(&v, "uuid");
                if id.is_empty() { s(&v, "event_id") } else { id }
            },
            v.get("event").and_then(|e| e.get("type")).and_then(|x| x.as_str()).unwrap_or("").to_string(),
            s(&v, "tenant_key"),
        )
    };
    if event_id.is_empty() {
        return Err(err("usage", "事件缺少 event_id（幂等键）"));
    }
    if event_type.is_empty() {
        return Err(err("usage", "事件缺少 event_type"));
    }

    // 白名单（在去重之前校验：被拒的事件不算已处理）
    match event_type.as_str() {
        "im.message.receive_v1" => {
            let ev = v.get("event").cloned().unwrap_or_else(Json::obj);
            let chat_id = ev.get("message").and_then(|m| m.get("chat_id")).and_then(|x| x.as_str()).unwrap_or("");
            let user = ev
                .get("sender")
                .and_then(|s2| s2.get("sender_id"))
                .and_then(|id| id.get("open_id"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            whitelist_allow(whitelist, &tenant, chat_id, user)?;
        }
        "card.action.trigger" => {
            let ev = v.get("event").cloned().unwrap_or_else(Json::obj);
            let chat_id = ev
                .get("context")
                .and_then(|c| c.get("open_chat_id"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let user = ev.get("operator").and_then(|o| o.get("open_id")).and_then(|x| x.as_str()).unwrap_or("");
            whitelist_allow(whitelist, &tenant, chat_id, user)?;
        }
        _ => {}
    }

    // 幂等：同 event_id 只处理一次
    if !state::seen_once(root, "feishu", &format!("feishu:{}", event_id))? {
        let mut out = Json::obj();
        out.set("ok", Json::Bool(true));
        out.set("duplicate", Json::Bool(true));
        out.set("event_id", Json::Str(event_id));
        out.set("event_type", Json::Str(event_type));
        return Ok(out);
    }

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("duplicate", Json::Bool(false));
    out.set("event_id", Json::Str(event_id.clone()));
    out.set("event_type", Json::Str(event_type.clone()));

    match event_type.as_str() {
        "im.message.receive_v1" => {
            let ev = v.get("event").cloned().unwrap_or_else(Json::obj);
            let msg = ev.get("message").cloned().unwrap_or_else(Json::obj);
            let chat_id = s(&msg, "chat_id");
            let chat_type = s(&msg, "chat_type");
            let msg_type = s(&msg, "message_type");
            let sender = ev
                .get("sender")
                .and_then(|s2| s2.get("sender_id"))
                .and_then(|id| id.get("open_id"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let content_raw = s(&msg, "content");
            let text = if msg_type == "text" {
                json::parse(&content_raw)
                    .ok()
                    .and_then(|c| c.get("text").and_then(|x| x.as_str()).map(|x| x.to_string()))
                    .unwrap_or_else(|| content_raw.clone())
            } else {
                format!("[{}] {}", if msg_type.is_empty() { "消息" } else { &msg_type }, truncate(&content_raw, 120))
            };
            if chat_type == "p2p" {
                // 私聊不进入召回/事件管线（只留脱敏日志）
                let _ = state::push_event(root, "feishu", "inbound", &format!("im.message.receive_v1 · 私聊 {} · 已忽略（私聊不召回）", mask_id(&chat_id)));
                out.set("ignored", Json::Str("private_chat".into()));
                out.set("reason", Json::Str("私聊不进入事件召回管线".into()));
                return Ok(out);
            }
            let title = format!("飞书群消息：{}", mask_id(&sender));
            let mut env = Json::obj();
            env.set("v", Json::Num(1.0));
            env.set("kind", Json::Str("im_message".into()));
            env.set("title", Json::Str(truncate(&title, 40)));
            env.set("body", Json::Str(truncate(&text, 2000)));
            env.set(
                "priority",
                Json::Str(if text.contains("@_user_1") || text.contains("@玉衡") || text.contains("@机器人") { "p1" } else { "p2" }.into()),
            );
            let mut src = Json::obj();
            src.set("type", Json::Str("feishu".into()));
            src.set("ref", Json::Str(chat_id.clone()));
            src.set("actor", Json::Str(mask_id(&sender)));
            src.set("trust", Json::Str("external".into()));
            env.set("source", src);
            env.set(
                "dedupe_key",
                Json::Str(crate::team::stable_hash(&format!("feishu|{}|{}", chat_id, event_id))),
            );
            let mut args: HashMap<String, String> = HashMap::new();
            args.insert("envelope".to_string(), env.to_compact());
            let pushed = crate::team::envelope::event_push(root, &args)?;
            let eid = pushed.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let _ = state::push_event(
                root,
                "feishu",
                "inbound",
                &format!("im.message.receive_v1 · 群 {} · 已接入事件管线 {}", mask_id(&chat_id), truncate(&eid, 24)),
            );
            out.set("applied", Json::Str("event.push".into()));
            out.set("event", pushed);
            Ok(out)
        }
        "card.action.trigger" => {
            let ev = v.get("event").cloned().unwrap_or_else(Json::obj);
            let value = ev
                .get("action")
                .and_then(|a| a.get("value"))
                .map(value_to_obj)
                .unwrap_or_else(Json::obj);
            let operator = ev.get("operator").and_then(|o| o.get("open_id")).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let (applied, note, ok) = apply_card_action(root, &value, &operator)?;
            let mut toast = Json::obj();
            toast.set("type", Json::Str(if ok { "success".into() } else { "error".into() }));
            toast.set("content", Json::Str(truncate(&note, 60)));
            let card = updated_card(&s(&value, "act"), &note, ok);
            let _ = state::push_event(root, "feishu", "card_action", &format!("card.action.trigger · {} · {}", mask_id(&operator), truncate(&note, 60)));
            out.set("applied", applied);
            out.set("toast", toast);
            out.set("card", card);
            Ok(out)
        }
        other => {
            let _ = state::push_event(root, "feishu", "inbound", &format!("{} · 未订阅的事件类型，已忽略", truncate(other, 40)));
            out.set("ignored", Json::Str("unsupported_event".into()));
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_sign_changes_with_ts() {
        let a = bot_sign("secret", 100);
        let b = bot_sign("secret", 101);
        assert!(!a.is_empty());
        assert_ne!(a, b);
    }

    #[test]
    fn error_codes_humanized() {
        assert!(humanize_error(99991663, "bad token").contains("tenant_access_token"));
        assert!(humanize_error(99991672, "no permission").contains("权限"));
        assert!(humanize_error(19021, "sign").contains("签名"));
        assert!(humanize_error(123, "x").contains("123"));
    }

    #[test]
    fn verify_token_and_encrypt_signature() {
        let mut headers = HashMap::new();
        let body = r#"{"header":{"token":"vtoken","event_id":"e1","event_type":"x"}}"#;
        assert!(verify_event(&headers, body, "vtoken", "").is_ok());
        assert!(verify_event(&headers, body, "other", "").is_err());
        // Encrypt Key 签名
        let ts = "1700000000";
        let nonce = "n1";
        let key = "ekey";
        let sig = secrets::hex_encode(&crate::team::channel::sha256(
            format!("{}{}{}{}", ts, nonce, key, body).as_bytes(),
        ));
        headers.insert("x-lark-timestamp".into(), ts.into());
        headers.insert("x-lark-nonce".into(), nonce.into());
        headers.insert("x-lark-signature".into(), sig);
        assert!(verify_event(&headers, body, "", key).is_ok());
        headers.insert("x-lark-signature".into(), "deadbeef".into());
        assert!(verify_event(&headers, body, "", key).is_err());
    }

    #[test]
    fn card_has_callback_buttons() {
        let card = test_card_app("测试", "正文", "d1", "main");
        let s = card.to_compact();
        assert!(s.contains("callback"));
        assert!(s.contains("批准"));
        assert!(s.contains("打开玉衡"));
    }
}
