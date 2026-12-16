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
        out.insert(pct(k), pct(v));
    }
    out
}

fn pct(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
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
    String::from_utf8_lossy(&out).to_string()
}

fn body_json(raw: &str) -> Json {
    let t = raw.trim();
    if t.is_empty() {
        return Json::obj();
    }
    json::parse(t).unwrap_or_else(|_| Json::obj())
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
        "pricing" => handle_pricing(root, method, &id, query, &body_json(raw_body)),
        "post" => {
            let action = sub.unwrap_or_default();
            let body = body_json(raw_body);
            let res = match action.as_str() {
                "connect" => super::connect(root, &id, &body),
                "callback" => {
                    let q = parse_query(query);
                    super::callback(root, &id, &q, &body)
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
            let payload = args.get(2).map(|s| body_json(s)).unwrap_or_else(Json::obj);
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
