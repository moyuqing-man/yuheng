//! 审计日志：所有写文件、执行类工具、审批、取消、上下文压缩都落一行 JSON。
//!
//! 设计取舍：
//! 1. 追加写在 `runs/agent/audit.jsonl`，一行一条，坏了也只坏一行；
//! 2. 超过 4MB 时轮转到 `audit.1.jsonl`（只保留一代，避免无限长）；
//! 3. 只记事实（谁、做了什么、参数摘要、成功与否），不记 API key 与文件全文。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::json::{self, Json};

fn now_ts() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn path(root: &Path) -> PathBuf {
    root.join("runs").join("agent").join("audit.jsonl")
}

/// 追一条审计记录。字段顺序固定：ts → action → 其余业务字段。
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
    let mut o = Json::obj();
    o.set("ts", Json::Num((now_ts() * 1000.0).round() / 1000.0));
    o.set("action", Json::Str(action.to_string()));
    for (k, v) in fields {
        o.set(k, v.clone());
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}", o.to_compact());
    }
}

/// 读最近 N 条，可按 action 过滤；倒序返回（最新在前）。
pub fn read(root: &Path, limit: usize, action: Option<&str>) -> Json {
    let p = path(root);
    let mut rows: Vec<Json> = Vec::new();
    if let Ok(text) = fs::read_to_string(&p) {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            if let Ok(v) = json::parse(line) {
                if let Some(a) = action {
                    if !a.is_empty() && v.get("action").and_then(|x| x.as_str()) != Some(a) {
                        continue;
                    }
                }
                rows.push(v);
            }
        }
    }
    let total = rows.len();
    let start = total.saturating_sub(limit);
    let mut list: Vec<Json> = rows[start..].to_vec();
    list.reverse();
    let mut out = Json::obj();
    out.set("path", Json::Str(p.display().to_string()));
    out.set("total", Json::Num(total as f64));
    out.set("count", Json::Num(list.len() as f64));
    out.set("entries", Json::Arr(list));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_and_read_roundtrip() {
        let dir = std::env::temp_dir().join(format!("tuzhu-audit-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = path(&dir);
        let _ = fs::remove_file(&p);
        log(&dir, "tool.call", &[("tool", Json::Str("fs.read".into()))]);
        log(&dir, "fs.write", &[("path", Json::Str("a.txt".into()))]);
        let v = read(&dir, 10, None);
        assert_eq!(v.get("count").and_then(|x| x.as_f64()), Some(2.0));
        let first = v.get("entries").and_then(|x| x.as_arr()).and_then(|a| a.first()).unwrap();
        assert_eq!(first.get("action").and_then(|x| x.as_str()), Some("fs.write"));
        let only = read(&dir, 10, Some("fs.write"));
        assert_eq!(only.get("count").and_then(|x| x.as_f64()), Some(1.0));
        let _ = fs::remove_dir_all(&dir);
    }
}
