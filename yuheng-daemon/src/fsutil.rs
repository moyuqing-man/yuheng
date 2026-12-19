//! 文件系统工具函数：路径越界拦截、写前备份、读 JSON、mtime。
//! 内核工具与领域插件都走这里，保证两边的安全边界一致。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::security::{now_secs, sha256_hex};

fn perr(message: impl Into<String>) -> ToolError {
    ToolError::new("path", message)
}

/// 已存在目标的路径检查：canonicalize 后必须仍在项目根内。
pub fn safe_path(root: &Path, rel: &str) -> Result<PathBuf, ToolError> {
    let raw = Path::new(rel);
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        root.join(raw)
    };
    let canon = joined
        .canonicalize()
        .map_err(|e| perr(format!("路径不存在或不可访问: {} ({})", joined.display(), e)))?;
    let root_canon = root
        .canonicalize()
        .map_err(|e| perr(format!("项目根不可访问: {} ({})", root.display(), e)))?;
    if !canon.starts_with(&root_canon) {
        return Err(perr("拒绝访问项目根之外的路径"));
    }
    Ok(canon)
}

/// 写文件/建目录用的路径检查：目标及其上级都可以不存在（fs.write 会自动建父目录），
/// 但最近的已存在祖先必须在项目根内，防止借符号链接跳出根目录。
pub fn safe_new_path(root: &Path, rel: &str) -> Result<PathBuf, ToolError> {
    let raw = Path::new(rel);
    if raw.is_absolute() {
        return Err(perr("path 必须是相对项目根的路径"));
    }
    let mut depth: i32 = 0;
    for c in raw.components() {
        match c {
            std::path::Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return Err(perr("拒绝写入项目根之外的路径"));
                }
            }
            std::path::Component::CurDir => {}
            _ => depth += 1,
        }
    }
    let joined = root.join(raw);
    let rc = root
        .canonicalize()
        .map_err(|e| perr(format!("项目根不可访问: {}", e)))?;
    // 从目标向上找第一个已存在的祖先（跳过空路径），canonicalize 后核对是否仍在根内
    let mut probe: Option<&Path> = joined.parent();
    let mut found: Option<PathBuf> = None;
    while let Some(p) = probe {
        if p.as_os_str().is_empty() {
            break;
        }
        if p.exists() {
            let pc = p
                .canonicalize()
                .map_err(|e| perr(format!("上级目录不可访问: {} ({})", p.display(), e)))?;
            found = Some(pc);
            break;
        }
        probe = p.parent();
    }
    match found {
        Some(pc) if pc.starts_with(&rc) => Ok(joined),
        Some(_) => Err(perr("拒绝写入项目根之外的路径")),
        None => Err(perr("项目根不可访问")),
    }
}

/// 写前备份：把已存在的目标复制到 `runs/agent/backup/<毫秒>_<tag>_<路径>`。
/// 目标不存在时返回 None（新建文件没有可备份的内容）。
pub fn backup_file(root: &Path, target: &Path, tag: &str) -> Option<PathBuf> {
    if !target.is_file() {
        return None;
    }
    let rel = target
        .strip_prefix(root)
        .unwrap_or(target)
        .to_string_lossy()
        .replace('\\', "/");
    let safe: String = rel
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = root.join("runs").join("agent").join("backup");
    if fs::create_dir_all(&dir).is_err() {
        return None;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut dest = dir.join(format!("{}_{}_{}", stamp, tag, safe));
    let mut n = 1;
    while dest.exists() {
        dest = dir.join(format!("{}_{}_{}_{}", stamp, tag, n, safe));
        n += 1;
    }
    if let Some(d) = dest.parent() {
        let _ = fs::create_dir_all(d);
    }
    fs::copy(target, &dest).ok().map(|_| dest)
}

/* ------------------------------ 备份 manifest / 恢复（PC-36） ------------------------------ */

static BACKUP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn manifest_path(root: &Path) -> PathBuf {
    root.join("runs")
        .join("agent")
        .join("backup")
        .join("manifest.jsonl")
}

#[derive(Debug, Clone)]
pub struct BackupEntry {
    pub id: String,
    pub ts: f64,
    pub tool: String,
    /// 审批来源：ui / rule:<id> / manual / approval_center / cli
    pub approval: String,
    /// 相对项目根的路径（正斜杠）
    pub path: String,
    /// 备份文件相对项目根的路径
    pub backup: String,
    pub sha256: String,
    pub size: u64,
    /// overwrite / delete / restore
    pub op: String,
}

impl BackupEntry {
    pub fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("id", Json::Str(self.id.clone()));
        o.set("ts", Json::Num(self.ts));
        o.set("tool", Json::Str(self.tool.clone()));
        o.set("approval", Json::Str(self.approval.clone()));
        o.set("path", Json::Str(self.path.clone()));
        o.set("backup", Json::Str(self.backup.clone()));
        o.set("sha256", Json::Str(self.sha256.clone()));
        o.set("size", Json::Num(self.size as f64));
        o.set("op", Json::Str(self.op.clone()));
        o
    }

    fn from_json(v: &Json) -> Option<BackupEntry> {
        Some(BackupEntry {
            id: v.get("id").and_then(|x| x.as_str())?.to_string(),
            ts: v.get("ts").and_then(|x| x.as_f64()).unwrap_or(0.0),
            tool: v.get("tool").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            approval: v.get("approval").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            path: v.get("path").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            backup: v.get("backup").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            sha256: v.get("sha256").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            size: v.get("size").and_then(|x| x.as_f64()).unwrap_or(0.0) as u64,
            op: v.get("op").and_then(|x| x.as_str()).unwrap_or("overwrite").to_string(),
        })
    }
}

fn rel_of(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

fn sanitize_rel(rel: &str) -> String {
    rel.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn append_manifest(root: &Path, e: &BackupEntry) -> bool {
    let p = manifest_path(root);
    if let Some(d) = p.parent() {
        if fs::create_dir_all(d).is_err() {
            return false;
        }
    }
    match OpenOptions::new().create(true).append(true).open(&p) {
        Ok(mut f) => writeln!(f, "{}", e.to_json().to_compact()).is_ok(),
        Err(_) => false,
    }
}

/// 写前统一备份：复制当前文件到 `runs/agent/backup/`，并追加一行 manifest
/// （路径 / 时间 / 工具 / 审批来源 / 哈希）。目标不存在或复制失败返回 None。
pub fn backup_before_write(
    root: &Path,
    target: &Path,
    tool: &str,
    approval: &str,
    op: &str,
) -> Option<BackupEntry> {
    if !target.is_file() {
        return None;
    }
    let bytes = fs::read(target).ok()?;
    let rel = rel_of(root, target);
    let dir = root.join("runs").join("agent").join("backup");
    if fs::create_dir_all(&dir).is_err() {
        return None;
    }
    let seq = BACKUP_SEQ.fetch_add(1, Ordering::SeqCst);
    let now = now_secs();
    let id = format!("b{:x}-{:x}", (now * 1000.0) as u64, seq);
    let tag = sanitize_rel(tool);
    let dest = dir.join(format!("{}_{}_{}", id, tag, sanitize_rel(&rel)));
    if fs::write(&dest, &bytes).is_err() {
        return None;
    }
    let entry = BackupEntry {
        id,
        ts: now,
        tool: tool.to_string(),
        approval: approval.to_string(),
        path: rel,
        backup: rel_of(root, &dest),
        sha256: sha256_hex(&bytes),
        size: bytes.len() as u64,
        op: op.to_string(),
    };
    let _ = append_manifest(root, &entry);
    Some(entry)
}

pub fn read_manifest(root: &Path) -> Vec<BackupEntry> {
    let mut out = Vec::new();
    if let Ok(text) = fs::read_to_string(manifest_path(root)) {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            if let Ok(v) = json::parse(line) {
                if let Some(e) = BackupEntry::from_json(&v) {
                    out.push(e);
                }
            }
        }
    }
    out
}

pub fn get_backup(root: &Path, id: &str) -> Option<BackupEntry> {
    read_manifest(root).into_iter().rev().find(|e| e.id == id)
}

pub fn list_backups(root: &Path, limit: usize) -> Json {
    let all = read_manifest(root);
    let total = all.len();
    let entries: Vec<Json> = all
        .iter()
        .rev()
        .take(limit.max(1))
        .map(|e| e.to_json())
        .collect();
    let mut o = Json::obj();
    o.set("dir", Json::Str("runs/agent/backup".to_string()));
    o.set("manifest", Json::Str("runs/agent/backup/manifest.jsonl".to_string()));
    o.set("total", Json::Num(total as f64));
    o.set("count", Json::Num(entries.len() as f64));
    o.set("entries", Json::Arr(entries));
    o
}

/// 读文件头部文本（用于审计 Diff 展示，大文件截断并标注）。
pub fn read_text_head(path: &Path, max_bytes: usize) -> Option<(String, bool)> {
    if !path.is_file() {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let truncated = bytes.len() > max_bytes;
    let slice = if truncated { &bytes[..max_bytes] } else { &bytes[..] };
    Some((String::from_utf8_lossy(slice).to_string(), truncated))
}

/// 一键恢复：按 manifest 的 backup 内容写回原路径。
/// 恢复前也会给「当前版本」做一次备份（可再反悔），恢复动作记入审计。
pub fn restore_backup(root: &Path, id: &str, approval_source: &str) -> Result<Json, ToolError> {
    let entry = get_backup(root, id)
        .ok_or_else(|| ToolError::new("not_found", format!("备份不存在: {}", id)))?;
    if entry.backup.contains("..") || entry.path.contains("..") {
        return Err(ToolError::new("path", "备份清单路径不合法"));
    }
    let backup_path = root.join(entry.backup.replace('/', std::path::MAIN_SEPARATOR_STR));
    let bytes = fs::read(&backup_path)
        .map_err(|e| ToolError::new("io", format!("读取备份失败 {}: {}", entry.backup, e)))?;
    let got_hash = sha256_hex(&bytes);
    if !entry.sha256.is_empty() && got_hash != entry.sha256 {
        return Err(ToolError::new("corrupt", "备份文件哈希与清单不一致，拒绝恢复"));
    }
    let target = safe_new_path(root, &entry.path)?;
    // 恢复会覆盖当前内容：先把当前内容也备份，保证恢复本身也能反悔
    let before = backup_before_write(root, &target, "backup.restore", approval_source, "restore");
    fs::write(&target, &bytes)
        .map_err(|e| ToolError::new("io", format!("恢复写入失败 {}: {}", entry.path, e)))?;
    let new_sha = got_hash.clone();
    let mut fields: Vec<(&str, Json)> = vec![
        ("tool", Json::Str("backup.restore".into())),
        ("backup_id", Json::Str(entry.id.clone())),
        ("path", Json::Str(entry.path.clone())),
        ("bytes", Json::Num(bytes.len() as f64)),
        ("sha256", Json::Str(new_sha.clone())),
        ("approval_source", Json::Str(approval_source.to_string())),
        ("ok", Json::Bool(true)),
    ];
    if let Some(b) = &before {
        fields.push(("current_backup_id", Json::Str(b.id.clone())));
    }
    crate::audit::log(root, "backup.restore", &fields);
    let mut o = Json::obj();
    o.set("id", Json::Str(entry.id.clone()));
    o.set("path", Json::Str(entry.path.clone()));
    o.set("bytes", Json::Num(bytes.len() as f64));
    o.set("sha256", Json::Str(new_sha));
    o.set("restored", Json::Bool(true));
    o.set(
        "current_backup_id",
        Json::Str(before.map(|b| b.id).unwrap_or_default()),
    );
    Ok(o)
}

pub fn read_json(path: &Path) -> Result<Json, ToolError> {
    let text = fs::read_to_string(path)
        .map_err(|e| ToolError::new("io", format!("读取失败 {}: {}", path.display(), e)))?;
    let text = text.trim_start_matches('\u{feff}');
    json::parse(text).map_err(|e| ToolError::new("json", format!("{}: {}", path.display(), e)))
}

pub fn mtime_secs(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-fsutil-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("deliverables")).unwrap();
        dir
    }

    #[test]
    fn backup_manifest_and_restore_roundtrip() {
        let root = tmp_root("roundtrip");
        let target = root.join("deliverables").join("a.txt");
        fs::write(&target, "v1").unwrap();
        let e = backup_before_write(&root, &target, "fs.write", "ui:ap-1", "overwrite").unwrap();
        assert_eq!(e.path, "deliverables/a.txt");
        assert_eq!(e.sha256, sha256_hex(b"v1"));
        assert_eq!(e.approval, "ui:ap-1");
        let listed = list_backups(&root, 10);
        assert_eq!(listed.get("total").and_then(|x| x.as_f64()), Some(1.0));
        // 覆盖成 v2 后一键恢复回 v1
        fs::write(&target, "v2").unwrap();
        let r = restore_backup(&root, &e.id, "ui:ap-2").unwrap();
        assert_eq!(r.get("restored").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(fs::read_to_string(&target).unwrap(), "v1");
        // 恢复前的 v2 也被备份，可再次反悔
        let manifest = read_manifest(&root);
        assert_eq!(manifest.len(), 2);
        assert_eq!(manifest[1].op, "restore");
        assert_eq!(manifest[1].sha256, sha256_hex(b"v2"));
        // 恢复动作入审计
        let audit = crate::audit::read(&root, 10, Some("backup.restore"));
        assert_eq!(audit.get("count").and_then(|x| x.as_f64()), Some(1.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn backup_new_file_returns_none_and_unknown_id_errors() {
        let root = tmp_root("edge");
        let missing = root.join("deliverables").join("new.txt");
        assert!(backup_before_write(&root, &missing, "fs.write", "", "overwrite").is_none());
        let e = restore_backup(&root, "b-does-not-exist", "ui").unwrap_err();
        assert_eq!(e.code, "not_found");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_rejects_tampered_backup() {
        let root = tmp_root("tamper");
        let target = root.join("deliverables").join("b.txt");
        fs::write(&target, "original").unwrap();
        let e = backup_before_write(&root, &target, "fs.write", "ui:1", "overwrite").unwrap();
        fs::write(&target, "changed").unwrap();
        fs::write(root.join(&e.backup), b"tampered").unwrap();
        let err = restore_backup(&root, &e.id, "ui:2").unwrap_err();
        assert_eq!(err.code, "corrupt");
        assert_eq!(fs::read_to_string(&target).unwrap(), "changed");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn new_path_allows_missing_parents_but_blocks_escape() {
        let root = tmp_root("newpath");
        // 多级尚不存在的目录：目标路径可用（fs.write 随后自动建父目录）
        let p = safe_new_path(&root, "docs/notes/a.md").unwrap();
        assert_eq!(p, root.join("docs").join("notes").join("a.md"));
        // 越界一律拒绝
        assert!(safe_new_path(&root, "../escape.txt").is_err());
        assert!(safe_new_path(&root, "docs/../../escape.txt").is_err());
        assert!(safe_new_path(&root, "C:/Windows/x.txt").is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
