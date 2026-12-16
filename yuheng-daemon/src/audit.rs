//! 审计日志：所有写文件、执行类工具、审批、自动审批、恢复、取消、上下文压缩都落一行 JSON。
//!
//! 设计取舍：
//! 1. 追加写在 `runs/agent/audit.jsonl`，一行一条，坏了也只坏一行；
//! 2. 超过 4MB 时轮转到 `audit.1.jsonl`（只保留一代，避免无限长）；
//! 3. 只记事实（谁、做了什么、参数摘要、成功与否），不记 API key 与文件全文；
//! 4. 只追加不可改：查询 / 导出都只读文件，不提供修改接口（PC-36）。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::json::{self, Json};

static AUDIT_SEQ: AtomicU64 = AtomicU64::new(1);

fn now_ts() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn path(root: &Path) -> PathBuf {
    root.join("runs").join("agent").join("audit.jsonl")
}

/// 追一条审计记录。字段顺序固定：ts → action → id → 其余业务字段。
pub fn log(root: &Path, action: &str, fields: &[(&str, Json)]) {
    let p = path(root);
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    // 简单轮转：超过 4MB 就把当前文件挪成 audit.1.jsonl
    if let Ok(meta) = fs::metadata(&p) {
        if meta.len() > 4 * 1024 * 1024 {
            let _ = fs::rename(&p, p.with_file_name("audit.1.jsonl"));
        }
    }
    let now = now_ts();
    let seq = AUDIT_SEQ.fetch_add(1, Ordering::SeqCst);
    let mut o = Json::obj();
    o.set("ts", Json::Num((now * 1000.0).round() / 1000.0));
    o.set("action", Json::Str(action.to_string()));
    o.set(
        "id",
        Json::Str(format!("a{:x}-{:x}", (now * 1000.0) as u64, seq)),
    );
    for (k, v) in fields {
        o.set(k, v.clone());
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}", o.to_compact());
    }
}

#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    pub limit: usize,
    pub action: Option<String>,
    pub q: Option<String>,
    pub since: Option<f64>,
    pub until: Option<f64>,
}

fn parse_all(root: &Path) -> Vec<Json> {
    let p = path(root);
    let mut rows = Vec::new();
    if let Ok(text) = fs::read_to_string(&p) {
        for (idx, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(mut v) = json::parse(line) {
                v.set("_line", Json::Num(idx as f64));
                rows.push(v);
            }
        }
    }
    rows
}

fn matches(v: &Json, q: &AuditQuery) -> bool {
    if let Some(a) = q.action.as_ref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if v.get("action").and_then(|x| x.as_str()) != Some(a) {
            return false;
        }
    }
    let ts = v.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0);
    if let Some(s) = q.since {
        if s > 0.0 && ts < s {
            return false;
        }
    }
    if let Some(u) = q.until {
        if u > 0.0 && ts > u {
            return false;
        }
    }
    if let Some(kw) = q.q.as_ref().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
        let hay = v.to_compact().to_ascii_lowercase();
        if !hay.contains(&kw) {
            return false;
        }
    }
    true
}

/// 查询：筛选（action / 关键词 / 时间段）后倒序返回（最新在前）。
pub fn query(root: &Path, q: &AuditQuery) -> Json {
    let rows: Vec<Json> = parse_all(root).into_iter().filter(|v| matches(v, q)).collect();
    let total = rows.len();
    let limit = if q.limit == 0 { 50 } else { q.limit };
    let start = total.saturating_sub(limit);
    let mut list: Vec<Json> = rows[start..].to_vec();
    list.reverse();
    let mut out = Json::obj();
    out.set("path", Json::Str(path(root).display().to_string()));
    out.set("total", Json::Num(total as f64));
    out.set("count", Json::Num(list.len() as f64));
    out.set("entries", Json::Arr(list));
    out
}

/// 读最近 N 条，可按 action 过滤；倒序返回（最新在前）。
pub fn read(root: &Path, limit: usize, action: Option<&str>) -> Json {
    query(
        root,
        &AuditQuery {
            limit,
            action: action.map(|s| s.to_string()),
            ..Default::default()
        },
    )
}

/// 按行号取一条（`_line` 字段），供审计中心详情 / Diff / 恢复使用。
pub fn get_line(root: &Path, line: usize) -> Option<Json> {
    parse_all(root).into_iter().find(|v| {
        v.get("_line").and_then(|x| x.as_f64()) == Some(line as f64)
    })
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// 导出筛选结果为 jsonl / json / csv 文本（按时间顺序，保留全部业务字段）。
pub fn export(root: &Path, format: &str, q: &AuditQuery) -> String {
    let rows: Vec<Json> = parse_all(root).into_iter().filter(|v| matches(v, q)).collect();
    match format {
        "csv" => {
            let mut out = String::from("ts,action,id,tool,path,ok,session,rule_id,approval_source,backup_id,detail\n");
            for v in rows {
                let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
                let ts = v.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0);
                let ok = v
                    .get("ok")
                    .and_then(|x| x.as_bool())
                    .map(|b| b.to_string())
                    .unwrap_or_default();
                let mut extra = Json::obj();
                if let Json::Obj(kv) = &v {
                    for (k, val) in kv {
                        if !matches!(
                            k.as_str(),
                            "ts" | "action" | "id" | "tool" | "path" | "ok" | "session"
                                | "rule_id" | "approval_source" | "backup_id" | "_line"
                        ) {
                            extra.set(k, val.clone());
                        }
                    }
                }
                out.push_str(&format!(
                    "{},{},{},{},{},{},{},{},{},{},{}\n",
                    ts,
                    csv_escape(&s("action")),
                    csv_escape(&s("id")),
                    csv_escape(&s("tool")),
                    csv_escape(&s("path")),
                    ok,
                    csv_escape(&s("session")),
                    csv_escape(&s("rule_id")),
                    csv_escape(&s("approval_source")),
                    csv_escape(&s("backup_id")),
                    csv_escape(&extra.to_compact()),
                ));
            }
            out
        }
        "json" => Json::Arr(rows).to_pretty(),
        _ => {
            let mut out = String::new();
            for v in rows {
                out.push_str(&v.to_compact());
                out.push('\n');
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-audit-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn write_and_read_roundtrip() {
        let dir = tmp_root("round");
        let p = path(&dir);
        let _ = fs::remove_file(&p);
        log(&dir, "tool.call", &[("tool", Json::Str("fs.read".into()))]);
        log(&dir, "fs.write", &[("path", Json::Str("a.txt".into()))]);
        let v = read(&dir, 10, None);
        assert_eq!(v.get("count").and_then(|x| x.as_f64()), Some(2.0));
        let first = v.get("entries").and_then(|x| x.as_arr()).and_then(|a| a.first()).unwrap();
        assert_eq!(first.get("action").and_then(|x| x.as_str()), Some("fs.write"));
        assert!(first.get("id").and_then(|x| x.as_str()).is_some());
        let only = read(&dir, 10, Some("fs.write"));
        assert_eq!(only.get("count").and_then(|x| x.as_f64()), Some(1.0));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn query_filters_by_keyword_and_time() {
        let dir = tmp_root("query");
        log(&dir, "fs.write", &[("path", Json::Str("deliverables/a.txt".into()))]);
        log(&dir, "fs.write", &[("path", Json::Str("sandbox/b.txt".into()))]);
        log(&dir, "backup.restore", &[("backup_id", Json::Str("b1".into()))]);
        let q = AuditQuery {
            limit: 10,
            q: Some("deliverables".into()),
            ..Default::default()
        };
        let r = query(&dir, &q);
        assert_eq!(r.get("total").and_then(|x| x.as_f64()), Some(1.0));
        let e = r.get("entries").and_then(|x| x.as_arr()).unwrap()[0].clone();
        assert_eq!(e.get("path").and_then(|x| x.as_str()), Some("deliverables/a.txt"));
        assert_eq!(e.get("_line").and_then(|x| x.as_f64()), Some(0.0));
        assert!(get_line(&dir, 0).is_some());
        assert!(get_line(&dir, 99).is_none());
        // 导出包含全部三条，CSV 有表头
        let csv = export(&dir, "csv", &AuditQuery::default());
        assert!(csv.starts_with("ts,action,id,tool,path"));
        assert!(csv.contains("backup.restore"));
        let jsonl = export(&dir, "jsonl", &AuditQuery::default());
        assert_eq!(jsonl.lines().count(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn time_window_filter() {
        let dir = tmp_root("time");
        log(&dir, "a", &[]);
        let now = now_ts();
        let r = query(
            &dir,
            &AuditQuery {
                limit: 10,
                since: Some(now + 5.0),
                ..Default::default()
            },
        );
        assert_eq!(r.get("total").and_then(|x| x.as_f64()), Some(0.0));
        let r2 = query(
            &dir,
            &AuditQuery {
                limit: 10,
                since: Some(now - 5.0),
                ..Default::default()
            },
        );
        assert_eq!(r2.get("total").and_then(|x| x.as_f64()), Some(1.0));
        let _ = fs::remove_dir_all(&dir);
    }
}
