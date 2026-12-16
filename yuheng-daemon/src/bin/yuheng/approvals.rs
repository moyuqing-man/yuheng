//! 审批中心后端（PC-31）：聚合各会话挂起的写/执行审批，支持单条 / 批量批准与拒绝。
//!
//! 数据来源：`<项目根>/.yuheng/sessions/*.json` 里的 `pending`（工具审批）。
//! 提问卡（`kind == "question"`，ask.user）属于 PC-30 的作答流程，不混进审批中心。

use std::fs;
use std::path::Path;

use yuheng_daemon::json::{self, Json};

use crate::tools::ToolError;

/// 扫全部会话，回 pending 工具审批列表（最新在前）。
pub fn list_pending(root: &Path) -> Vec<Json> {
    let dir = crate::agent::session_dir(root);
    let mut out: Vec<Json> = Vec::new();
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(_) => return out,
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() || p.extension().map(|e| e != "json").unwrap_or(true) {
            continue;
        }
        let body = match fs::read_to_string(&p)
            .ok()
            .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        {
            Some(v) => v,
            None => continue,
        };
        let pending = match body.get("pending") {
            Some(v) if !v.is_null() => v,
            _ => continue,
        };
        if pending.get("kind").and_then(|x| x.as_str()) == Some("question") {
            continue;
        }
        let tool = pending
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if tool.is_empty() {
            continue;
        }
        let session = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let tcid = pending
            .get("tool_call_id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let mut o = Json::obj();
        o.set(
            "id",
            Json::Str(format!("session:{}:{}", session, tcid)),
        );
        o.set("source", Json::Str("session".into()));
        o.set("session", Json::Str(session));
        o.set("tool", Json::Str(tool));
        if let Some(a) = pending.get("args") {
            o.set("args", a.clone());
        }
        o.set(
            "safety",
            Json::Str(
                pending
                    .get("safety")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            ),
        );
        o.set(
            "reason",
            Json::Str(
                pending
                    .get("reason")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            ),
        );
        o.set("tool_call_id", Json::Str(tcid));
        o.set(
            "updated_at",
            Json::Num(body.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0)),
        );
        out.push(o);
    }
    out.sort_by(|a, b| {
        let at = a.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let bt = b.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        bt.partial_cmp(&at).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

pub fn parse_decision(s: &str) -> Result<bool, ToolError> {
    match s.trim().to_ascii_lowercase().as_str() {
        "approve" | "approved" | "yes" | "ok" => Ok(true),
        "deny" | "denied" | "no" | "reject" => Ok(false),
        other => Err(ToolError::new(
            "arg",
            format!("未知 decision: {}（应为 approve 或 deny）", other),
        )),
    }
}

/// 批准 / 拒绝一个会话的挂起项（直接执行工具，不依赖模型在线）。
pub fn decide(
    root: &Path,
    session: &str,
    decision: &str,
    source: &str,
) -> Result<Json, ToolError> {
    if session.trim().is_empty() {
        return Err(ToolError::new("arg", "缺少 session"));
    }
    let approve = parse_decision(decision)?;
    crate::agent::resolve_pending(root, session.trim(), approve, source)
}

/// 批量批准 / 拒绝计划：`items` 为 `(session, decision)` 列表，逐条执行、逐条回报。
pub fn batch(root: &Path, items: &[(String, String)], source: &str) -> Json {
    let mut results: Vec<Json> = Vec::new();
    let mut ok_count = 0usize;
    let mut fail_count = 0usize;
    for (session, decision) in items {
        let mut o = Json::obj();
        o.set("session", Json::Str(session.clone()));
        o.set("decision", Json::Str(decision.clone()));
        match decide(root, session, decision, source) {
            Ok(v) => {
                ok_count += 1;
                o.set("ok", Json::Bool(true));
                o.set("result", v);
            }
            Err(e) => {
                fail_count += 1;
                o.set("ok", Json::Bool(false));
                let mut err = Json::obj();
                err.set("code", Json::Str(e.code.into()));
                err.set("message", Json::Str(e.message));
                o.set("error", err);
            }
        }
        results.push(o);
    }
    let mut out = Json::obj();
    out.set("total", Json::Num(results.len() as f64));
    out.set("ok_count", Json::Num(ok_count as f64));
    out.set("fail_count", Json::Num(fail_count as f64));
    out.set("all_ok", Json::Bool(fail_count == 0));
    out.set("results", Json::Arr(results));
    out
}

/// 从请求 JSON 里解析批量项：支持
/// - `{items:[{session, decision}]}`
/// - `{sessions:["a","b"], decision:"approve"}`（sessions 可为数组或逗号分隔字符串）
pub fn parse_items(v: &Json, default_decision: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if let Some(items) = v.get("items").and_then(|x| x.as_arr()) {
        for it in items {
            let session = if let Some(s) = it.as_str() {
                s.to_string()
            } else {
                it.get("session")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            if session.trim().is_empty() {
                continue;
            }
            let decision = it
                .get("decision")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| default_decision.to_string());
            out.push((session, decision));
        }
        return out;
    }
    let decision = v
        .get("decision")
        .and_then(|x| x.as_str())
        .unwrap_or(default_decision)
        .to_string();
    match v.get("sessions") {
        Some(Json::Arr(arr)) => {
            for s in arr {
                if let Some(s) = s.as_str() {
                    if !s.trim().is_empty() {
                        out.push((s.trim().to_string(), decision.clone()));
                    }
                }
            }
        }
        Some(Json::Str(s)) => {
            for part in s.split(',') {
                let p = part.trim();
                if !p.is_empty() {
                    out.push((p.to_string(), decision.clone()));
                }
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_items_accepts_items_and_sessions() {
        let v = json::parse(r#"{"items":[{"session":"main","decision":"approve"},{"session":"s2"}]}"#).unwrap();
        let items = parse_items(&v, "deny");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], ("main".into(), "approve".into()));
        assert_eq!(items[1], ("s2".into(), "deny".into()));
        let v2 = json::parse(r#"{"sessions":["a","b"],"decision":"approve"}"#).unwrap();
        let items2 = parse_items(&v2, "deny");
        assert_eq!(items2.len(), 2);
        assert_eq!(items2[1], ("b".into(), "approve".into()));
        let v3 = json::parse(r#"{"sessions":"a, b ,","decision":"deny"}"#).unwrap();
        assert_eq!(parse_items(&v3, "approve").len(), 2);
    }

    #[test]
    fn parse_decision_variants() {
        assert_eq!(parse_decision("approve").unwrap(), true);
        assert_eq!(parse_decision("DENY").unwrap(), false);
        assert!(parse_decision("maybe").is_err());
    }
}
