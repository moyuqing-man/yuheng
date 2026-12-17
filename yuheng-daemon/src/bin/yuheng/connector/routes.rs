//! `/connectors/*` 与 `/pricing/*` 的 HTTP 路由实现（由 server.rs 薄挂载）。
//!
//! 返回 `Some((status, json))` 表示本模块接管；`None` 交回 server 的其他路由。

use std::collections::HashMap;
use std::path::Path;

use crate::json::{self, Json};

use super::{pricing, registry, state};

fn err_body(code: &str, message: &str) -> Json {
    let mut o = Json::obj();
    o.set("ok", Json::Bool(false));
    let mut e = Json::obj();
    e.set("code", Json::Str(code.to_string()));
    e.set("message", Json::Str(message.to_string()));
    o.set("error", e);
    o
}

fn status_for(code: &str) -> u16 {
    match code {
        "not_found" | "unknown_connector" | "unknown_provider" => 404,
        "rate_limited" | "backoff" => 429,
        "revoked" | "not_configured" | "not_connected" | "conflict" => 409,
        "unsupported" | "mode_unsupported" | "no_inbound" | "no_provider" | "not_authorized" => 400,
        "internal" | "dpapi" | "io" => 500,
        _ => 400,
    }
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        // 主 HTTP 入口已对完整 query 做严格 UTF-8/转义校验；这里不再切片或 lossy 替换。
        out.insert(pct(k), pct(v));
    }
    out
}

fn pct(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hi = match b[i + 1] {
                c if c.is_ascii_digit() => c - b'0',
                c if (b'a'..=b'f').contains(&c) => c - b'a' + 10,
                c if (b'A'..=b'F').contains(&c) => c - b'A' + 10,
                _ => 255,
            };
            let lo = match b[i + 2] {
                c if c.is_ascii_digit() => c - b'0',
                c if (b'a'..=b'f').contains(&c) => c - b'a' + 10,
                c if (b'A'..=b'F').contains(&c) => c - b'A' + 10,
                _ => 255,
            };
            if hi != 255 && lo != 255 {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        if b[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(b[i]);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_default()
}

fn body_json(raw: &str) -> Result<Json, (u16, Json)> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(Json::obj());
    }
    json::parse(t)
        .map_err(|_| (400, err_body("invalid_json", "请求 body 必须是完整合法 JSON；未执行该操作")))
}

fn is_raw_body_action(kind: &str, action: &str) -> bool {
    kind == "post" && matches!(action, "callback" | "webhook")
}

fn ok(mut v: Json) -> (u16, Json) {
    v.set("ok", Json::Bool(true));
    (200, v)
}

fn err(e: crate::error::ToolError) -> (u16, Json) {
    (status_for(e.code), err_body(e.code, &e.message))
}

fn handle_pricing(root: &Path, method: &str, action: &str, q: &str, body: &Json) -> (u16, Json) {
    let query = parse_query(q);
    match (method, action) {
        ("GET", "boms") => ok(pricing::boms(root)),
        ("GET", "bom") => {
            let path = query.get("path").cloned().unwrap_or_default();
            match pricing::bom_view(root, &path) {
                Ok(v) => ok(v),
                Err(e) => err(e),
            }
        }
        ("GET", "audit") => {
            let limit = query.get("limit").and_then(|x| x.parse().ok()).unwrap_or(30);
            ok(pricing::audit_log(root, limit))
        }
        ("GET", "history") => {
            let limit = query.get("limit").and_then(|x| x.parse().ok()).unwrap_or(30);
            ok(pricing::bom::read_history(root, limit))
        }
        ("POST", "refresh") => match pricing::refresh(root, body) {
            Ok(v) => (200, v),
            Err(e) => err(e),
        },
        ("POST", "import/preview") => match pricing::import_preview(root, body) {
            Ok(v) => (200, v),
            Err(e) => err(e),
        },
        ("POST", "import/apply") => match pricing::import_apply(root, body) {
            Ok(v) => (200, v),
            Err(e) => err(e),
        },
        ("POST", "rfq/export") => match pricing::rfq_export(root, body) {
            Ok(v) => (200, v),
            Err(e) => err(e),
        },
        ("POST", "rfq/backfill") => match pricing::rfq_backfill(root, body) {
            Ok(v) => (200, v),
            Err(e) => err(e),
        },
        _ => (404, err_body("not_found", &format!("未知采购路由：{} {}", method, action))),
    }
}

/// 主入口：返回 None 表示不属于 connector/pricing 路由。
pub fn handle(
    root: &Path,
    method: &str,
    path: &str,
    query: &str,
    headers: &HashMap<String, String>,
    raw_body: &str,
) -> Option<(u16, Json)> {
    let (kind, id, sub) = match super::parse_route(method, path) {
        Some(r) => r,
        None => return None,
    };
    let out = match kind.as_str() {
        "list" => (200, super::list(root)),
        "get" => match super::get(root, &id) {
            Ok(v) => (200, v),
            Err(e) => err(e),
        },
        "pricing_providers" => {
            let all = super::list(root);
            let providers: Vec<Json> = all
                .get("connectors")
                .and_then(|x| x.as_arr())
                .map(|a| {
                    a.iter()
                        .filter(|c| c.get("group").and_then(|x| x.as_str()) == Some("pricing"))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("providers", Json::Arr(providers));
            o.set("count", Json::Num(0.0));
            let n = o.get("providers").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0);
            o.set("count", Json::Num(n as f64));
            o.set("contract", Json::Str("pricing.provider@1：只读 {search,price,moq,lead_time}；不写爬虫、不做自动下单/支付".into()));
            o.set("audit", pricing::audit_log(root, 20));
            (200, o)
        }
        "pricing" => {
            let body = match body_json(raw_body) {
                Ok(v) => v,
                Err(resp) if method == "POST" => return Some(resp),
                // GET 不读取 body，保持原有空对象行为。
                Err(_) => Json::obj(),
            };
            handle_pricing(root, method, &id, query, &body)
        }
        "post" => {
            let action = sub.unwrap_or_default();
            let body = if is_raw_body_action(kind.as_str(), &action)
                || !matches!(action.as_str(), "connect" | "test" | "revoke")
            {
                // callback/webhook 保留原始协议；未知动作仍由下方匹配返回 404。
                Json::obj()
            } else {
                match body_json(raw_body) {
                    Ok(v) => v,
                    Err(resp) => return Some(resp),
                }
            };
            let res = match action.as_str() {
                "connect" => super::connect(root, &id, &body),
                "callback" => {
                    let q = parse_query(query);
                    let trimmed = raw_body.trim();
                    let callback_body = match json::parse(trimmed) {
                        Ok(v) => v,
                        Err(_) if trimmed.starts_with('{') || trimmed.starts_with('[') => {
                            return Some((400, err_body("invalid_json", "callback JSON 非法或超过节点上限；未执行回调")));
                        }
                        Err(_) => Json::obj(),
                    };
                    super::callback(root, &id, &q, &callback_body)
                }
                "test" => super::test(root, &id, &body),
                "revoke" => super::revoke(root, &id, &body),
                "webhook" => super::webhook(root, &id, headers, raw_body),
                other => Err(crate::error::ToolError::new(
                    "not_found",
                    format!("未知连接器操作：{}（支持 connect / callback / test / revoke / webhook）", other),
                )),
            };
            match res {
                Ok(v) => (200, v),
                Err(e) => err(e),
            }
        }
        _ => (404, err_body("not_found", "未知路由")),
    };
    Some(out)
}

/// 给 CLI / 测试用：不经过 HTTP 的简易命令分发（`yuheng connector list|connect|test|revoke` 等）。
#[allow(dead_code)]
pub fn cli(root: &Path, args: &[String]) -> Result<Json, crate::error::ToolError> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" => Ok(super::list(root)),
        "get" => {
            let id = args.get(1).map(|s| s.as_str()).unwrap_or("");
            super::get(root, id)
        }
        "connect" | "test" | "revoke" | "callback" => {
            let id = args.get(1).map(|s| s.as_str()).unwrap_or("");
            if id.is_empty() {
                return Err(crate::error::ToolError::new("usage", "用法: connector <connect|test|revoke> <id> [JSON]"));
            }
            let payload = args
                .get(2)
                .and_then(|s| json::parse(s).ok())
                .unwrap_or_else(Json::obj);
            match sub {
                "connect" => super::connect(root, id, &payload),
                "test" => super::test(root, id, &payload),
                "revoke" => super::revoke(root, id, &payload),
                _ => super::callback(root, id, &HashMap::new(), &payload),
            }
        }
        "providers" => {
            let all = super::list(root);
            let providers: Vec<Json> = all
                .get("connectors")
                .and_then(|x| x.as_arr())
                .map(|a| a.iter().filter(|c| c.get("group").and_then(|x| x.as_str()) == Some("pricing")).cloned().collect())
                .unwrap_or_default();
            let mut o = Json::obj();
            o.set("providers", Json::Arr(providers));
            Ok(o)
        }
        other => Err(crate::error::ToolError::new(
            "usage",
            format!("未知子命令 {}（支持 list/get/connect/test/revoke/callback/providers）", other),
        )),
    }
}

// 供测试与调用方复用：状态标签（避免未使用告警）
#[allow(dead_code)]
pub fn state_summary(root: &Path) -> Json {
    let mut arr = Vec::new();
    for d in registry::all() {
        let e = state::get(root, d.id);
        let mut o = Json::obj();
        o.set("id", Json::Str(d.id.into()));
        o.set("state", Json::Str(state::state_of(&e)));
        arr.push(o);
    }
    Json::Arr(arr)
}
