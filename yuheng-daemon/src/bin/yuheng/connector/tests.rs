// connector 模块测试（被 mod.rs `include!` 引入）。
// 运行：cargo test --locked connector:: -- --test-threads=1（或全量 cargo test 也能跑，模块内用 TEST_LOCK 串行环境变量）

use super::*;
use super::pricing::bom;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

struct TestEnv {
    root: std::path::PathBuf,
    secrets_path: std::path::PathBuf,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        // 只清当前线程的测试覆盖，不动进程级环境变量（其他测试并行跑）
        secrets::set_test_path(None);
        crate::db::set_test_db(None);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn setup(tag: &str) -> TestEnv {
    let root = std::env::temp_dir().join(format!(
        "yuheng-conn-{}-{}-{}",
        tag,
        std::process::id(),
        secrets::random_hex(3)
    ));
    let _ = fs::create_dir_all(&root);
    let secrets_path = root.join("secrets.dat");
    let db_path = root.join("test.db");
    secrets::set_test_path(Some(secrets_path.clone()));
    crate::db::set_test_db(Some(db_path));
    TestEnv { root, secrets_path }
}

fn obj(pairs: &[(&str, Json)]) -> Json {
    let mut o = Json::obj();
    for (k, v) in pairs {
        o.set(k, v.clone());
    }
    o
}

struct Mock {
    url: String,
    stop: Arc<AtomicBool>,
    reqs: Arc<Mutex<Vec<String>>>,
}

impl Mock {
    fn reqs(&self) -> Vec<String> {
        self.reqs.lock().unwrap().clone()
    }
    fn count(&self) -> usize {
        self.reqs.lock().unwrap().len()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn spawn_mock<F>(handler: F) -> Mock
where
    F: Fn(&str) -> (u16, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let reqs = Arc::new(Mutex::new(Vec::new()));
    let stop2 = stop.clone();
    let reqs2 = reqs.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut s, _)) => {
                    // Windows 上 accept 出来的 socket 可能继承 listener 的非阻塞状态，先切回阻塞读
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf: Vec<u8> = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut content_len = 0usize;
                    let mut head_end: Option<usize> = None;
                    loop {
                        match s.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                if head_end.is_none() {
                                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                        head_end = Some(p + 4);
                                        let head = String::from_utf8_lossy(&buf[..p + 4]).to_lowercase();
                                        for l in head.lines() {
                                            if let Some(v) = l.strip_prefix("content-length:") {
                                                content_len = v.trim().parse().unwrap_or(0);
                                            }
                                        }
                                    }
                                }
                                if let Some(he) = head_end {
                                    if buf.len() >= he + content_len {
                                        break;
                                    }
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let raw = String::from_utf8_lossy(&buf).to_string();
                    reqs2.lock().unwrap().push(raw.clone());
                    let (status, body) = handler(&raw);
                    let resp = format!(
                        "HTTP/1.1 {} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        status,
                        body.as_bytes().len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    Mock {
        url: format!("http://{}", addr),
        stop,
        reqs,
    }
}

fn extract_json_body(raw: &str) -> String {
    match raw.split_once("\r\n\r\n") {
        Some((_, b)) => b.trim().to_string(),
        None => String::new(),
    }
}

fn find_q(raw: &str) -> String {
    let body = extract_json_body(raw);
    if let Some(pos) = body.find("\"q\":\"") {
        let rest = &body[pos + 5..];
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
    }
    String::new()
}

fn write_bom(root: &Path, rel: &str, headers: &[&str], rows: &[Vec<&str>]) {
    let p = root.join(rel);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).unwrap();
    }
    let h: Vec<String> = headers.iter().map(|x| x.to_string()).collect();
    let r: Vec<Vec<String>> = rows.iter().map(|row| row.iter().map(|x| x.to_string()).collect()).collect();
    fs::write(p, csv::write_table(&h, &r)).unwrap();
}

fn canonical_bom_headers() -> Vec<&'static str> {
    bom::COLS.to_vec()
}

/* ------------------------------ 1. 基础状态机 + DPAPI 不泄露 ------------------------------ */

#[test]
fn connect_test_revoke_webhook_state_machine_and_no_secret_leak() {
    let _g = lock();
    let env = setup("sm");
    let root = &env.root;
    let mock = spawn_mock(|_raw| (200, "{\"ok\":true}".to_string()));
    let url = format!("{}/hook", mock.url);

    // connect：webhook 凭证进 DPAPI，状态 unconfigured → configuring → authorizing
    let payload = obj(&[
        ("url", Json::Str(url.clone())),
        ("secret", Json::Str("s3cret-top-secret".into())),
    ]);
    let c = connect(root, "webhook", &payload).unwrap();
    assert_eq!(c.get("state").and_then(|x| x.as_str()), Some("authorizing"));
    assert_eq!(c.get("next").and_then(|x| x.as_str()), Some("test"));
    let v = view_by_id(root, "webhook").unwrap();
    assert_eq!(v.get("has_secret").and_then(|x| x.as_bool()), Some(true));
    let sfields: Vec<String> = v
        .get("secret_fields")
        .and_then(|x| x.as_arr())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    assert!(sfields.contains(&"url".to_string()));
    assert!(sfields.contains(&"secret".to_string()));

    // 落盘非明文 + API 不回密钥
    let raw = fs::read(&env.secrets_path).unwrap();
    assert!(raw.starts_with(b"YHDPAPI1"), "密钥文件应是 DPAPI 密文格式");
    let raw_txt = String::from_utf8_lossy(&raw);
    assert!(!raw_txt.contains("s3cret-top-secret"));
    assert!(!raw_txt.contains(&url));
    let api_txt = list(root).to_compact();
    assert!(!api_txt.contains("s3cret-top-secret"), "GET /connectors 不得含密钥明文");
    assert!(!api_txt.contains(&url), "GET /connectors 不得含被保管的 URL 明文");
    assert!(api_txt.contains("\"has_secret\":true"));

    // test：发测试消息 → connected
    let t = test(root, "webhook", &Json::obj()).unwrap();
    assert_eq!(t.get("state").and_then(|x| x.as_str()), Some("connected"));
    assert_eq!(mock.count(), 1);
    let sent = &mock.reqs()[0];
    assert!(sent.to_lowercase().contains("x-yuheng-signature"), "应带 HMAC 签名头");

    // revoke：删密钥 + 断开；断开后不再发送
    let r = revoke(root, "webhook", &Json::obj()).unwrap();
    assert_eq!(r.get("state").and_then(|x| x.as_str()), Some("revoked"));
    let v2 = view_by_id(root, "webhook").unwrap();
    assert_eq!(v2.get("has_secret").and_then(|x| x.as_bool()), Some(false));
    let e = test(root, "webhook", &Json::obj()).unwrap_err();
    assert_eq!(e.code, "revoked");
    assert_eq!(mock.count(), 1, "断开后不应再发送请求");
}

/* ------------------------------ 2. OAuth state + PKCE + 过期 ------------------------------ */

#[test]
fn oauth_pkce_state_reject_and_expiry() {
    let _g = lock();
    let env = setup("oauth");
    let root = &env.root;
    let mock = spawn_mock(|raw| {
        if raw.contains("/token") {
            (200, r#"{"access_token":"tok-secret-abc","refresh_token":"ref-1","expires_in":3600}"#.to_string())
        } else {
            (404, "{}".to_string())
        }
    });
    let payload = obj(&[
        ("auth_url", Json::Str("http://auth.example.test/authorize".into())),
        ("token_url", Json::Str(format!("{}/token", mock.url))),
        ("client_id", Json::Str("cid-1".into())),
        ("scope", Json::Str("read".into())),
    ]);
    let c = connect(root, "oauth", &payload).unwrap();
    let st = c.get("state").and_then(|x| x.as_str()).unwrap().to_string();
    assert_eq!(st, "authorizing");
    let auth_url = c.get("authorize_url").and_then(|x| x.as_str()).unwrap().to_string();
    assert!(auth_url.contains("code_challenge_method=S256"));
    assert!(auth_url.contains("state="));
    let state_val = {
        let start = auth_url.find("state=").unwrap() + 6;
        let rest = &auth_url[start..];
        rest.split('&').next().unwrap().to_string()
    };
    // 错误 state 被拒，且仍停留在 authorizing（不消费 pending）
    let mut bad = HashMap::new();
    bad.insert("state".to_string(), "wrong-state".to_string());
    bad.insert("code".to_string(), "the-code".to_string());
    let e = callback(root, "oauth", &bad, &Json::obj()).unwrap_err();
    assert_eq!(e.code, "state_invalid");
    assert_eq!(state::state_of(&state::get(root, "oauth")), "authorizing");

    // 正确 state + code → 调 token 端点 → connected；token 不泄露
    let mut good = HashMap::new();
    good.insert("state".to_string(), state_val.clone());
    good.insert("code".to_string(), "the-code".to_string());
    let ok = callback(root, "oauth", &good, &Json::obj()).unwrap();
    assert_eq!(ok.get("state").and_then(|x| x.as_str()), Some("connected"));
    assert_eq!(mock.count(), 1);
    let raw = fs::read(&env.secrets_path).unwrap();
    let raw_txt = String::from_utf8_lossy(&raw);
    assert!(!raw_txt.contains("tok-secret-abc"), "token 不得明文落盘");
    let api_txt = list(root).to_compact();
    assert!(!api_txt.contains("tok-secret-abc"), "API 不得回 token");

    // 过期 state 被拒
    let c2 = connect(root, "oauth", &payload).unwrap();
    let url2 = c2.get("authorize_url").and_then(|x| x.as_str()).unwrap().to_string();
    let state2 = {
        let start = url2.find("state=").unwrap() + 6;
        url2[start..].split('&').next().unwrap().to_string()
    };
    let mut entry = state::get(root, "oauth");
    if let Some(pending) = entry.get("pending").cloned() {
        let mut p = pending;
        p.set("expires_at", Json::Num(now() - 5.0));
        entry.set("pending", p);
        state::put(root, "oauth", &entry).unwrap();
    }
    let mut exp = HashMap::new();
    exp.insert("state".to_string(), state2);
    exp.insert("code".to_string(), "c2".to_string());
    let e2 = callback(root, "oauth", &exp, &Json::obj()).unwrap_err();
    assert_eq!(e2.code, "state_expired");
    let entry_after = state::get(root, "oauth");
    assert_eq!(state::state_of(&entry_after), "expired");
}

/* ------------------------------ 3. 飞书 Webhook 路径 A ------------------------------ */

#[test]
fn feishu_webhook_send_card_and_failure_humanized() {
    let _g = lock();
    let env = setup("feishu-a");
    let root = &env.root;
    let mock = spawn_mock(|raw| {
        let body = extract_json_body(raw);
        assert!(body.contains("interactive") || body.contains("text"));
        assert!(body.contains("\"sign\""), "带 secret 时应附签名: {}", body);
        (200, r#"{"code":0,"msg":"success"}"#.to_string())
    });
    let payload = obj(&[
        ("mode", Json::Str("webhook".into())),
        ("webhook_url", Json::Str(format!("{}/bot/v2/hook/abc", mock.url))),
        ("secret", Json::Str("hook-secret".into())),
    ]);
    let c = connect(root, "feishu", &payload).unwrap();
    assert_eq!(c.get("state").and_then(|x| x.as_str()), Some("authorizing"));
    let t = test(root, "feishu", &Json::obj()).unwrap();
    let res = t.get("result").cloned().unwrap();
    assert_eq!(res.get("sent").and_then(|x| x.as_str()), Some("feishu_webhook"));
    assert_eq!(res.get("msg_type").and_then(|x| x.as_str()), Some("interactive"));
    assert!(res.get("note").and_then(|x| x.as_str()).unwrap_or("").contains("仅出站"));
    let view = view_by_id(root, "feishu").unwrap();
    assert_eq!(view.get("state").and_then(|x| x.as_str()), Some("connected"));
    let caps = view.get("capabilities").cloned().unwrap();
    assert_eq!(caps.get("inbound").and_then(|x| x.as_bool()), Some(false));
    assert_eq!(caps.get("url_buttons").and_then(|x| x.as_bool()), Some(true));

    // 入站被明确拒绝（路径 A 无入站/无按钮回调）
    let e = webhook(root, "feishu", &HashMap::new(), "{}").unwrap_err();
    assert_eq!(e.code, "no_inbound");

    // 失败路径：19021 → 人话 + error 状态 + 失败退避
    let env2 = setup("feishu-b");
    let root2 = &env2.root;
    let mock2 = spawn_mock(|_| (200, r#"{"code":19021,"msg":"sign match fail"}"#.to_string()));
    let p2 = obj(&[
        ("mode", Json::Str("webhook".into())),
        ("webhook_url", Json::Str(format!("{}/hook", mock2.url))),
        ("secret", Json::Str("bad-secret".into())),
    ]);
    connect(root2, "feishu", &p2).unwrap();
    let e2 = test(root2, "feishu", &Json::obj()).unwrap_err();
    assert!(e2.message.contains("签名校验失败"), "错误应人话化: {}", e2.message);
    let v2 = view_by_id(root2, "feishu").unwrap();
    assert_eq!(v2.get("state").and_then(|x| x.as_str()), Some("error"));
    assert!(v2.get("last_error").and_then(|x| x.as_str()).unwrap_or("").contains("签名"));
    // 立即重试进入失败退避
    let e3 = test(root2, "feishu", &Json::obj()).unwrap_err();
    assert_eq!(e3.code, "backoff");
}

/* ------------------------------ 4. 飞书自建应用：事件/白名单/幂等/卡片动作 ------------------------------ */

#[test]
fn feishu_app_inbound_whitelist_dedupe_and_card_action_drives_decision() {
    let _g = lock();
    let env = setup("feishu-app");
    let root = &env.root;
    let mock = spawn_mock(|raw| {
        if raw.contains("tenant_access_token") {
            (200, r#"{"code":0,"tenant_access_token":"t-app-token","expire":7200}"#.to_string())
        } else if raw.contains("/im/v1/messages") {
            assert!(extract_json_body(raw).contains("interactive"));
            (200, r#"{"code":0,"data":{"message_id":"om_1"}}"#.to_string())
        } else {
            (404, "{}".to_string())
        }
    });
    let payload = obj(&[
        ("mode", Json::Str("app_credentials".into())),
        ("app_id", Json::Str("cli_test".into())),
        ("app_secret", Json::Str("app-secret-xyz".into())),
        ("verification_token", Json::Str("vtok".into())),
        ("api_base", Json::Str(mock.url.clone())),
        ("target", Json::Str("oc_group1".into())),
        (
            "whitelist",
            obj(&[
                ("chats", Json::Arr(vec![Json::Str("oc_group1".into())])),
                ("users", Json::Arr(vec![Json::Str("ou_user1".into())])),
            ]),
        ),
    ]);
    connect(root, "feishu", &payload).unwrap();
    let t = test(root, "feishu", &Json::obj()).unwrap();
    let res = t.get("result").cloned().unwrap();
    assert_eq!(res.get("sent").and_then(|x| x.as_str()), Some("feishu_app_card"));
    assert_eq!(view_by_id(root, "feishu").unwrap().get("state").and_then(|x| x.as_str()), Some("connected"));
    // 应调用两次：换 token + 发卡片
    assert_eq!(mock.count(), 2);

    let msg_event = r#"{"schema":"2.0","header":{"event_id":"evt_msg_1","event_type":"im.message.receive_v1","token":"vtok","tenant_id":"t1"},"event":{"sender":{"sender_id":{"open_id":"ou_user1"}},"message":{"message_id":"m1","chat_id":"oc_group1","chat_type":"group","message_type":"text","content":"{\"text\":\"你好 @_user_1\"}"}}}"#;
    let pushed = webhook(root, "feishu", &HashMap::new(), msg_event).unwrap();
    assert_eq!(pushed.get("applied").and_then(|x| x.as_str()), Some("event.push"));
    let ev_id = pushed
        .get("event")
        .and_then(|e| e.get("event_id"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    assert!(!ev_id.is_empty());
    // 重复事件幂等：不重复建信封
    let dup = webhook(root, "feishu", &HashMap::new(), msg_event).unwrap();
    assert_eq!(dup.get("duplicate").and_then(|x| x.as_bool()), Some(true));

    // 白名单拒绝
    let blocked = msg_event.replace("oc_group1", "oc_other");
    let e = webhook(root, "feishu", &HashMap::new(), &blocked).unwrap_err();
    assert_eq!(e.code, "whitelist_denied");

    // 私聊不召回（chat_type=p2p）
    let private = r#"{"schema":"2.0","header":{"event_id":"evt_msg_p2p","event_type":"im.message.receive_v1","token":"vtok","tenant_id":"t1"},"event":{"sender":{"sender_id":{"open_id":"ou_user1"}},"message":{"message_id":"m2","chat_id":"oc_group1","chat_type":"p2p","message_type":"text","content":"{\"text\":\"私聊消息\"}"}}}"#;
    let p2p = webhook(root, "feishu", &HashMap::new(), private).unwrap();
    assert_eq!(p2p.get("ignored").and_then(|x| x.as_str()), Some("private_chat"));

    // 验签失败
    let bad_sig = msg_event.replace("\"vtok\"", "\"wrong-token\"").replace("evt_msg_1", "evt_msg_x");
    let e_bad = webhook(root, "feishu", &HashMap::new(), &bad_sig).unwrap_err();
    assert_eq!(e_bad.code, "bad_signature");

    // 决定卡：创建 → 卡片按钮 approve 回调驱动裁决
    let mut d_args: HashMap<String, String> = HashMap::new();
    d_args.insert("question".into(), "是否批准测试方案".into());
    d_args.insert(
        "options".into(),
        r#"[{"id":"yes","label":"同意"},{"id":"no","label":"拒绝"}]"#.to_string(),
    );
    d_args.insert("planner_opinion".into(), "建议同意".into());
    d_args.insert(
        "opinions".into(),
        r#"[{"agent_id":"planner","role":"主策划","stance":"support","text":"建议同意"}]"#.to_string(),
    );
    d_args.insert("disagreement".into(), "无人反对".into());
    d_args.insert("recommendation".into(), "yes".into());
    let created = crate::team::decision::create(root, &d_args).unwrap();
    let did = created.get("decision_id").and_then(|x| x.as_str()).unwrap().to_string();

    let card_event = format!(
        r#"{{"schema":"2.0","header":{{"event_id":"evt_card_1","event_type":"card.action.trigger","token":"vtok","tenant_id":"t1"}},"event":{{"operator":{{"open_id":"ou_user1"}},"context":{{"open_chat_id":"oc_group1"}},"action":{{"value":{{"act":"approve","decision_id":"{}","option":"yes"}}}}}}}}"#,
        did
    );
    let acted = webhook(root, "feishu", &HashMap::new(), &card_event).unwrap();
    let applied = acted.get("applied").cloned().unwrap();
    assert_eq!(applied.get("action").and_then(|x| x.as_str()), Some("approve"));
    assert!(applied.get("decision").is_some(), "应返回裁决结果: {}", applied.to_compact());
    assert!(acted.get("card").is_some(), "回调应返回原地更新的卡片");
    let card_path = root.join(".yuheng").join("team").join("decisions").join(format!("{}.json", did));
    let card = json::parse(&fs::read_to_string(card_path).unwrap()).unwrap();
    assert_eq!(card.get("state").and_then(|x| x.as_str()), Some("decided"));
    assert_eq!(card.get("decided_opt").and_then(|x| x.as_str()), Some("yes"));
    // 重复按钮事件幂等
    let dup2 = webhook(root, "feishu", &HashMap::new(), &card_event).unwrap();
    assert_eq!(dup2.get("duplicate").and_then(|x| x.as_bool()), Some(true));
}

/* ------------------------------ 5. 通用 Webhook 出站 + 入站验签 + 幂等 ------------------------------ */

#[test]
fn webhook_generic_sign_inbound_and_revoke() {
    let _g = lock();
    let env = setup("generic");
    let root = &env.root;
    let mock = spawn_mock(|_| (200, "ok".to_string()));
    let payload = obj(&[
        ("url", Json::Str(format!("{}/recv", mock.url))),
        ("secret", Json::Str("shared-secret".into())),
    ]);
    connect(root, "webhook", &payload).unwrap();
    test(root, "webhook", &Json::obj()).unwrap();
    assert_eq!(view_by_id(root, "webhook").unwrap().get("state").and_then(|x| x.as_str()), Some("connected"));

    // 入站：带签名
    let raw = r#"{"event_id":"wh-1","title":"外部告警","body":"温度过高"}"#;
    let ts = format!("{}", now() as i64);
    let sig = platforms::webhook_signature("shared-secret", &ts, raw);
    let mut headers = HashMap::new();
    headers.insert("x-yuheng-timestamp".to_string(), ts.clone());
    headers.insert("x-yuheng-signature".to_string(), sig.clone());
    let r = webhook(root, "webhook", &headers, raw).unwrap();
    assert_eq!(r.get("applied").and_then(|x| x.as_str()), Some("event.push"));
    let dup = webhook(root, "webhook", &headers, raw).unwrap();
    assert_eq!(dup.get("duplicate").and_then(|x| x.as_bool()), Some(true));
    // 验签失败
    headers.insert("x-yuheng-signature".to_string(), "sha256=deadbeef".into());
    let e = webhook(root, "webhook", &headers, raw).unwrap_err();
    assert_eq!(e.code, "bad_signature");
    // 断开后拒绝入站
    revoke(root, "webhook", &Json::obj()).unwrap();
    let e2 = webhook(root, "webhook", &headers, raw).unwrap_err();
    assert_eq!(e2.code, "revoked");
}

/* ------------------------------ 6. 采购价格源：刷新/缓存/审计/未授权指引 ------------------------------ */

fn bom_rows_fixture() -> (Vec<&'static str>, Vec<Vec<&'static str>>) {
    let headers = canonical_bom_headers();
    let rows = vec![
        vec!["P1", "MCU", "ARM", "1", "件", "", "STM32F405RGT6", "", "", "CNY", "", "", "", "", "unquoted", "", ""],
        vec!["P2", "电阻", "0603", "10", "件", "", "RC0603", "", "", "CNY", "", "", "", "", "unquoted", "", ""],
        vec!["P3", "神秘件", "X", "1", "件", "", "NOPE-123", "", "", "CNY", "", "", "", "", "unquoted", "", ""],
    ];
    (headers, rows)
}

#[test]
fn pricing_refresh_listed_cache_audit_and_unauthorized_guide() {
    let _g = lock();
    let env = setup("pricing-http");
    let root = &env.root;
    let mock = spawn_mock(|raw| {
        let q = find_q(raw);
        let body = match q.as_str() {
            "STM32F405RGT6" => r#"{"items":[{"mpn":"STM32F405RGT6","name":"MCU","price":42.5,"currency":"CNY","moq":5,"lead_time_days":7,"supplier":"立创","url":"https://example.com/p/1","sku":"C100"}]}"#,
            "RC0603" => r#"{"items":[{"mpn":"RC0603","name":"电阻","price":0.03,"moq":100,"lead_time_days":3,"supplier":"立创"}]}"#,
            _ => r#"{"items":[]}"#,
        };
        (200, body.to_string())
    });
    let (headers, rows) = bom_rows_fixture();
    write_bom(root, "deliverables/demo/BOM.csv", &headers, &rows);

    // 未授权平台显示申请指引而非报错
    let providers = routes::handle(root, "GET", "/pricing/providers", "", &HashMap::new(), "");
    assert!(providers.is_some());
    let (code, pv) = providers.unwrap();
    assert_eq!(code, 200);
    let lcsc = pv
        .get("providers")
        .and_then(|x| x.as_arr())
        .unwrap()
        .iter()
        .find(|p| p.get("id").and_then(|x| x.as_str()) == Some("pricing.lcsc"))
        .cloned()
        .unwrap();
    assert_eq!(lcsc.get("state").and_then(|x| x.as_str()), Some("unconfigured"));
    assert!(lcsc.get("guide").and_then(|x| x.as_str()).unwrap_or("").contains("申请"));
    let e0 = pricing::refresh(
        root,
        &obj(&[
            ("bom", Json::Str("deliverables/demo/BOM.csv".into())),
            ("providers", Json::Arr(vec![Json::Str("pricing.lcsc".into())])),
            ("confirm", Json::Bool(true)),
        ]),
    )
    .unwrap_err();
    assert_eq!(e0.code, "not_authorized");
    assert!(e0.message.contains("尚未授权"));

    // 连接 pricing.http（通用 HTTP 价目源）
    let payload = obj(&[
        ("endpoint", Json::Str(format!("{}/price", mock.url))),
        ("api_key", Json::Str("sk-test-xyz".into())),
    ]);
    connect(root, "pricing.http", &payload).unwrap();
    let v0 = view_by_id(root, "pricing.http").unwrap();
    assert_eq!(v0.get("state").and_then(|x| x.as_str()), Some("authorizing"));
    assert_eq!(v0.get("has_secret").and_then(|x| x.as_bool()), Some(true));
    let t = test(root, "pricing.http", &obj(&[("q", Json::Str("STM32F405RGT6".into()))])).unwrap();
    assert_eq!(t.get("state").and_then(|x| x.as_str()), Some("connected"));
    let tres = t.get("result").cloned().unwrap();
    assert_eq!(tres.get("count").and_then(|x| x.as_f64()), Some(1.0));
    let first_req = mock.reqs()[0].to_lowercase();
    assert!(first_req.contains("authorization: bearer sk-test-xyz"));
    // API 不回 key
    assert!(!list(root).to_compact().contains("sk-test-xyz"));
    let raw = fs::read(&env.secrets_path).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("sk-test-xyz"));

    // 批量刷新未确认：只预览、不发请求
    let before = mock.count();
    let preview = pricing::refresh(
        root,
        &obj(&[
            ("bom", Json::Str("deliverables/demo/BOM.csv".into())),
            ("confirm", Json::Bool(false)),
        ]),
    )
    .unwrap();
    assert_eq!(preview.get("need_confirm").and_then(|x| x.as_bool()), Some(true));
    assert_eq!(mock.count(), before, "未确认不得发送查询");

    // 确认刷新：2 更新 1 无报价
    let refreshed = pricing::refresh(
        root,
        &obj(&[
            ("bom", Json::Str("deliverables/demo/BOM.csv".into())),
            ("confirm", Json::Bool(true)),
        ]),
    )
    .unwrap();
    assert_eq!(refreshed.get("updated").and_then(|x| x.as_f64()), Some(2.0));
    assert_eq!(refreshed.get("failed").and_then(|x| x.as_f64()), Some(1.0));
    assert_eq!(mock.count(), before + 3);

    // 写回 listed + source + time
    let (rows_after, legacy) = bom::load(root, "deliverables/demo/BOM.csv").unwrap();
    assert!(!legacy);
    let p1 = rows_after.iter().find(|r| r.part_id == "P1").unwrap();
    assert_eq!(p1.unit_price, "42.5");
    assert_eq!(p1.quote_status, "listed");
    assert_eq!(p1.price_source, "platform_api");
    assert!(!p1.price_updated_at.is_empty());
    assert_eq!(p1.supplier, "立创");
    assert_eq!(p1.moq, "5");
    assert_eq!(p1.lead_time_days, "7");
    let p3 = rows_after.iter().find(|r| r.part_id == "P3").unwrap();
    assert_eq!(p3.quote_status, "unquoted");

    // 差异报告可追溯旧值/新值/来源/时间
    let diff = refreshed.get("diff").and_then(|x| x.as_arr()).unwrap();
    let d0 = diff.iter().find(|d| d.get("part_id").and_then(|x| x.as_str()) == Some("P1")).unwrap();
    assert_eq!(d0.get("ok").and_then(|x| x.as_bool()), Some(true));
    assert_eq!(d0.get("old").and_then(|o| o.get("unit_price")).and_then(|x| x.as_str()), Some(""));
    assert_eq!(d0.get("new").and_then(|o| o.get("unit_price")).and_then(|x| x.as_str()), Some("42.5"));
    let report_rel = refreshed.get("report_path").and_then(|x| x.as_str()).unwrap();
    assert!(root.join(report_rel).is_file());
    // 历史记录
    let hist_txt = fs::read_to_string(bom::history_path(root)).unwrap();
    assert!(hist_txt.contains("price_refresh"));
    assert!(hist_txt.contains("\"old\":\"\""));
    assert!(hist_txt.contains("\"new\":\"42.5\""));

    // 审计可见查询词与时间
    let audit = crate::audit::read(root, 100, Some("pricing.query"));
    let entries = audit.get("entries").and_then(|x| x.as_arr()).unwrap();
    assert!(!entries.is_empty());
    assert!(entries.iter().any(|e| e.get("q").and_then(|x| x.as_str()) == Some("STM32F405RGT6")));
    assert!(entries.iter().any(|e| e.get("ts").is_some()));
    assert!(entries.iter().any(|e| e.get("provider").and_then(|x| x.as_str()) == Some("pricing.http")));

    // 第二次刷新命中 24h 缓存：不再发网络请求
    let count2 = mock.count();
    let again = pricing::refresh(
        root,
        &obj(&[
            ("bom", Json::Str("deliverables/demo/BOM.csv".into())),
            ("confirm", Json::Bool(true)),
        ]),
    )
    .unwrap();
    assert_eq!(mock.count(), count2, "缓存命中不应再发请求");
    let ok_items: Vec<Json> = again
        .get("diff")
        .and_then(|x| x.as_arr())
        .unwrap()
        .iter()
        .filter(|d| d.get("ok").and_then(|x| x.as_bool()) == Some(true))
        .cloned()
        .collect();
    assert!(ok_items.iter().all(|d| d.get("cached").and_then(|x| x.as_bool()) == Some(true)));
    let audit2 = crate::audit::read(root, 200, Some("pricing.query"));
    assert!(audit2
        .get("entries")
        .and_then(|x| x.as_arr())
        .unwrap()
        .iter()
        .any(|e| e.get("cache_hit").and_then(|x| x.as_bool()) == Some(true)));

    // 未授权/未通过资质的平台：人话错误 + expired 状态
    let mock_deny = spawn_mock(|_| (401, r#"{"error":"unauthorized"}"#.to_string()));
    let p_jd = obj(&[
        ("endpoint", Json::Str(format!("{}/jd", mock_deny.url))),
        ("app_key", Json::Str("ak".into())),
        ("app_secret", Json::Str("as-secret".into())),
    ]);
    connect(root, "pricing.jd", &p_jd).unwrap();
    let e_jd = test(root, "pricing.jd", &obj(&[("q", Json::Str("x".into()))])).unwrap_err();
    assert_eq!(e_jd.code, "pricing_unauthorized");
    assert!(e_jd.message.contains("资质") || e_jd.message.contains("凭证"));
    assert_eq!(view_by_id(root, "pricing.jd").unwrap().get("state").and_then(|x| x.as_str()), Some("expired"));
}

/* ------------------------------ 7. 报价 CSV 导入 + RFQ 导出/回填 + 采购 CSV 源 ------------------------------ */

#[test]
fn pricing_csv_import_quote_and_rfq_roundtrip() {
    let _g = lock();
    let env = setup("pricing-import");
    let root = &env.root;

    // 旧中文 BOM（参考价未询价）
    write_bom(
        root,
        "deliverables/demo/BOM.csv",
        &["件号", "名称", "规格", "数量", "料号", "参考单价(CNY)", "来源/工艺", "价格说明"],
        &[
            vec!["U1", "MCU", "ARM", "1", "STM32F405RGT6", "45.00", "设计", "参考价（未询价）"],
            vec!["U2", "电阻", "0603", "10", "RC0603", "0.03", "设计", "参考价（未询价）"],
        ],
    );
    // 本地 CSV 价目表
    write_bom(
        root,
        ".yuheng/pricing/pricebook.csv",
        &["mpn", "name", "price", "currency", "moq", "lead_time_days", "url", "supplier", "sku"],
        &[
            vec!["STM32F405RGT6", "MCU", "44.8", "CNY", "5", "7", "https://example.com/1", "立创", "C100"],
            vec!["RC0603", "电阻", "0.025", "CNY", "100", "3", "https://example.com/2", "立创", "C200"],
        ],
    );
    let pc = connect(
        root,
        "pricing.csv",
        &obj(&[("csv_path", Json::Str(".yuheng/pricing/pricebook.csv".into()))]),
    )
    .unwrap();
    assert_eq!(pc.get("state").and_then(|x| x.as_str()), Some("connected"));
    let t = test(root, "pricing.csv", &obj(&[("q", Json::Str("RC0603".into()))])).unwrap();
    assert_eq!(t.get("result").and_then(|r| r.get("count")).and_then(|x| x.as_f64()), Some(1.0));

    let refreshed = pricing::refresh(
        root,
        &obj(&[
            ("bom", Json::Str("deliverables/demo/BOM.csv".into())),
            ("providers", Json::Arr(vec![Json::Str("pricing.csv".into())])),
            ("confirm", Json::Bool(true)),
        ]),
    )
    .unwrap();
    assert_eq!(refreshed.get("updated").and_then(|x| x.as_f64()), Some(2.0));
    let (after_refresh, legacy) = bom::load(root, "deliverables/demo/BOM.csv").unwrap();
    assert!(!legacy, "回写后应转为标准列");
    let u1 = after_refresh.iter().find(|r| r.part_id == "U1").unwrap();
    assert_eq!(u1.sku, "STM32F405RGT6");
    assert_eq!(u1.quote_status, "listed");
    assert_eq!(u1.price_source, "platform_api");

    // 导入供应商报价 CSV（列映射自动识别中文表头）：preview → apply
    let quote_csv = "料号,单价,起订量,交期,供应商,报价日期,备注\r\nSTM32F405RGT6,40.50,5,7,华强电子,2026-12-01,含税\r\nRC0603,0.02,100,3,华强电子,2026-12-02,\r\nUNKNOWN,1.0,1,1,某厂,2026-12-02,无对应\r\n";
    let qpayload = obj(&[
        ("bom", Json::Str("deliverables/demo/BOM.csv".into())),
        ("csv_text", Json::Str(quote_csv.into())),
    ]);
    let preview = pricing::import_preview(root, &qpayload).unwrap();
    assert_eq!(preview.get("matched").and_then(|x| x.as_f64()), Some(2.0));
    assert_eq!(preview.get("unmatched").and_then(|x| x.as_arr()).map(|a| a.len()), Some(1));
    let map = preview.get("mapping").cloned().unwrap();
    assert_eq!(map.get("price").and_then(|x| x.as_str()), Some("单价"));
    // BOM 尚未改动
    assert_eq!(bom::load(root, "deliverables/demo/BOM.csv").unwrap().0.iter().find(|r| r.part_id == "U1").unwrap().quote_status, "listed");

    let applied = pricing::import_apply(root, &qpayload).unwrap();
    assert_eq!(applied.get("updated").and_then(|x| x.as_f64()), Some(2.0));
    let (after_quote, _) = bom::load(root, "deliverables/demo/BOM.csv").unwrap();
    let u1 = after_quote.iter().find(|r| r.part_id == "U1").unwrap();
    assert_eq!(u1.unit_price, "40.5");
    assert_eq!(u1.quote_status, "quoted");
    assert_eq!(u1.price_source, "quote_csv");
    assert_eq!(u1.price_updated_at, "2026-12-01T00:00:00+08:00");
    assert_eq!(u1.supplier, "华强电子");
    assert_eq!(u1.moq, "5");
    assert_eq!(u1.lead_time_days, "7");
    let audit = crate::audit::read(root, 50, Some("pricing.import"));
    assert!(audit.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0) >= 1.0);

    // RFQ 导出（全部行 + 目标价）
    let rfq = pricing::rfq_export(
        root,
        &obj(&[
            ("bom", Json::Str("deliverables/demo/BOM.csv".into())),
            ("out_path", Json::Str(".yuheng/pricing/rfq/test_rfq.csv".into())),
            ("target_price", Json::Str("35".into())),
            ("need_date", Json::Str("2026-12-30".into())),
            ("all", Json::Bool(true)),
        ]),
    )
    .unwrap();
    assert_eq!(rfq.get("count").and_then(|x| x.as_f64()), Some(2.0));
    let rfq_path = root.join(rfq.get("path").and_then(|x| x.as_str()).unwrap());
    assert!(rfq_path.is_file());
    let rfq_text = fs::read_to_string(&rfq_path).unwrap();
    assert!(rfq_text.contains("target_price_cny"));
    assert!(rfq_text.contains("U1"));
    assert!(rfq_text.contains("35"));

    // RFQ 回填（ref / 报价列）→ quoted + price_source=rfq
    let resp_csv = "ref,unit_price,moq,lead_time_days,supplier,quote_date\r\nU1,38.80,10,5,立创商城,2026-12-16\r\nU2,0.018,500,2,立创商城,2026-12-16\r\n";
    let back = pricing::rfq_backfill(
        root,
        &obj(&[
            ("bom", Json::Str("deliverables/demo/BOM.csv".into())),
            ("csv_text", Json::Str(resp_csv.into())),
        ]),
    )
    .unwrap();
    assert_eq!(back.get("updated").and_then(|x| x.as_f64()), Some(2.0));
    let (after_rfq, _) = bom::load(root, "deliverables/demo/BOM.csv").unwrap();
    let u1 = after_rfq.iter().find(|r| r.part_id == "U1").unwrap();
    assert_eq!(u1.unit_price, "38.8");
    assert_eq!(u1.quote_status, "quoted");
    assert_eq!(u1.price_source, "rfq");
    assert_eq!(u1.supplier, "立创商城");
    let u2 = after_rfq.iter().find(|r| r.part_id == "U2").unwrap();
    assert_eq!(u2.unit_price, "0.018");
    // 历史记录可追溯
    let hist = bom::read_history(root, 50);
    let entries = hist.get("entries").and_then(|x| x.as_arr()).unwrap();
    assert!(entries.iter().any(|e| e.get("kind").and_then(|x| x.as_str()) == Some("quote_import")));
    assert!(entries.iter().any(|e| e.get("kind").and_then(|x| x.as_str()) == Some("rfq_backfill")));
    assert!(entries.iter().any(|e| e.get("kind").and_then(|x| x.as_str()) == Some("price_refresh")));
}

/* ------------------------------ 8. 平台边界：抖音不支持 / 企微桥接 / 能力矩阵 / 本地 ------------------------------ */

#[test]
fn platform_boundaries_matrix_and_local() {
    let _g = lock();
    let env = setup("bounds");
    let root = &env.root;

    // 抖音：明确不支持 + 替代方案，不是假开关
    let e = connect(root, "douyin", &Json::obj()).unwrap_err();
    assert_eq!(e.code, "unsupported");
    assert!(e.message.contains("不支持直接授权"));
    assert!(e.message.contains("Webhook"));
    let douyin = view_by_id(root, "douyin").unwrap();
    assert_eq!(douyin.get("supported").and_then(|x| x.as_bool()), Some(false));
    assert!(!douyin.get("alternatives").and_then(|x| x.as_arr()).unwrap().is_empty());

    // 企微自建应用：标注需可信域名/桥接，不提供假开关
    let e_wc = connect(
        root,
        "wecom",
        &obj(&[
            ("mode", Json::Str("app_credentials".into())),
            ("corp_id", Json::Str("ww1".into())),
            ("agent_id", Json::Str("1".into())),
            ("app_secret", Json::Str("s".into())),
        ]),
    )
    .unwrap_err();
    assert_eq!(e_wc.code, "mode_unsupported");
    assert!(e_wc.message.contains("可信域名"));

    // 企微群机器人 Webhook：出站测试 → connected
    let mock_wc = spawn_mock(|raw| {
        let body = extract_json_body(raw);
        assert!(body.contains("msgtype"));
        (200, r#"{"errcode":0,"errmsg":"ok"}"#.to_string())
    });
    let wc = connect(
        root,
        "wecom",
        &obj(&[("webhook_url", Json::Str(format!("{}/cgi-bin/webhook/send?key=k", mock_wc.url)))]),
    )
    .unwrap();
    assert_eq!(wc.get("state").and_then(|x| x.as_str()), Some("authorizing"));
    let wt = test(root, "wecom", &Json::obj()).unwrap();
    assert_eq!(wt.get("state").and_then(|x| x.as_str()), Some("connected"));
    assert_eq!(mock_wc.count(), 1);

    // 邮件：凭证进 DPAPI（授权码不回显），可断开
    let em = connect(
        root,
        "email",
        &obj(&[
            ("smtp_host", Json::Str("127.0.0.1".into())),
            ("smtp_port", Json::Str("2525".into())),
            ("security", Json::Str("plain".into())),
            ("username", Json::Str("u@example.com".into())),
            ("password", Json::Str("auth-code-secret-xyz".into())),
            ("from_addr", Json::Str("u@example.com".into())),
            ("to_addr", Json::Str("buyer@example.com".into())),
        ]),
    )
    .unwrap();
    assert_eq!(em.get("state").and_then(|x| x.as_str()), Some("authorizing"));
    let em_view = view_by_id(root, "email").unwrap();
    assert_eq!(em_view.get("has_secret").and_then(|x| x.as_bool()), Some(true));
    assert!(!list(root).to_compact().contains("auth-code-secret-xyz"));
    let em_rev = revoke(root, "email", &Json::obj()).unwrap();
    assert_eq!(em_rev.get("state").and_then(|x| x.as_str()), Some("revoked"));

    // 能力矩阵在列表里可见
    let all = list(root);
    let matrix = all.get("matrix").and_then(|x| x.as_arr()).unwrap();
    assert!(matrix.iter().any(|m| m.get("id").and_then(|x| x.as_str()) == Some("douyin")));
    assert!(matrix.iter().any(|m| m.get("id").and_then(|x| x.as_str()) == Some("feishu")));

    // 必填校验
    let e_missing = connect(root, "feishu", &obj(&[("mode", Json::Str("webhook".into()))])).unwrap_err();
    assert_eq!(e_missing.code, "missing_field");

    // 本机收件箱：connect→test→revoke
    let c = connect(root, "local", &Json::obj()).unwrap();
    assert_eq!(c.get("state").and_then(|x| x.as_str()), Some("connected"));
    let t = test(root, "local", &Json::obj()).unwrap();
    let path = t
        .get("result")
        .and_then(|r| r.get("result"))
        .and_then(|r| r.get("path"))
        .and_then(|x| x.as_str())
        .unwrap();
    assert!(root.join(path).is_file());
    revoke(root, "local", &Json::obj()).unwrap();
    assert_eq!(view_by_id(root, "local").unwrap().get("state").and_then(|x| x.as_str()), Some("revoked"));

    // 路由层：GET /connectors 返回 200 + 矩阵，且不含任何密钥
    let (code, body) = routes::handle(root, "GET", "/connectors", "", &HashMap::new(), "").unwrap();
    assert_eq!(code, 200);
    assert_eq!(body.get("ok").and_then(|x| x.as_bool()), Some(true));
    assert!(body.get("connectors").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0) >= 10);
}
