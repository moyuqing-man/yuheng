//! 文件系统工具函数：路径越界拦截、写前备份、读 JSON、mtime。
//! 内核工具与领域插件都走这里，保证两边的安全边界一致。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::ToolError;
use crate::json::{self, Json};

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

/// 写文件用的路径检查：目标可以不存在，但上级目录必须存在且在项目根内。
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
    if let Some(parent) = joined.parent() {
        let pc = parent
            .canonicalize()
            .map_err(|e| perr(format!("上级目录不存在: {} ({})", parent.display(), e)))?;
        let rc = root
            .canonicalize()
            .map_err(|e| perr(format!("项目根不可访问: {}", e)))?;
        if !pc.starts_with(&rc) {
            return Err(perr("拒绝写入项目根之外的路径"));
        }
    }
    Ok(joined)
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
