//! 旧名兼容与首启迁移（PC-25）。
//!
//! 规则：读端兼容旧值 1 个版本；写端只写新值；旧数据复制迁移、不删旧文件。
//! 所有旧品牌字面量只允许出现在本文件与 `tools/check_brand.py`（品牌扫描白名单「迁移 shim」）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub const LEGACY_ENV_PREFIX: &str = "TUZHU_";
pub const NEW_ENV_PREFIX: &str = "YUHENG_";
/// 旧技能协议（读端兼容）。
pub const LEGACY_SKILL_SCHEMA: &str = "tuzhu/skill@1";
/// 旧插件协议（读端兼容）。
pub const LEGACY_PLUGIN_SCHEMA: &str = "tuzhu/plugin@1";
/// 旧插件可执行文件前缀（读端兼容）。
pub const LEGACY_PLUGIN_PREFIX: &str = "tuzhu-";
/// 旧通道回调头（双读兼容）。
pub const LEGACY_HEADER_TIMESTAMP: &str = "x-tuzhu-timestamp";
pub const LEGACY_HEADER_SIGNATURE: &str = "x-tuzhu-signature";
/// 旧 meshes.js 全局变量名（旧资产仍可打开）。
pub const LEGACY_MESHES_GLOBAL: &str = "TUZHU_MESHES";
pub const LEGACY_STATE_DIR: &str = ".tuzhu";
pub const LEGACY_MARKER: &str = ".tuzhu-project.json";
pub const LEGACY_APP_DIR: &str = "tuzhu";
pub const LEGACY_DB_NAME: &str = "tuzhu.db";

static ENV_WARNED: AtomicBool = AtomicBool::new(false);

#[doc(hidden)]
#[allow(dead_code)]
pub static CONFIG_DIR_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[doc(hidden)]
#[allow(dead_code)]
pub fn config_env_lock() -> std::sync::MutexGuard<'static, ()> {
    CONFIG_DIR_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// 读环境变量：先读新名 `YUHENG_<suffix>`，缺失时回退旧名 `TUZHU_<suffix>` 并只警告一次。
pub fn env_var(suffix: &str) -> Option<String> {
    if let Ok(v) = std::env::var(format!("{}{}", NEW_ENV_PREFIX, suffix)) {
        if !v.trim().is_empty() {
            return Some(v);
        }
    }
    match std::env::var(format!("{}{}", LEGACY_ENV_PREFIX, suffix)) {
        Ok(v) if !v.trim().is_empty() => {
            if !ENV_WARNED.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "[yuheng] 检测到旧环境变量 {}{}，已按新名 {}{} 读取；请改用新名（旧名仅兼容 1 个版本）",
                    LEGACY_ENV_PREFIX, suffix, NEW_ENV_PREFIX, suffix
                );
            }
            Some(v)
        }
        _ => None,
    }
}

fn base_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(base) = std::env::var("LOCALAPPDATA") {
        if !base.trim().is_empty() {
            v.push(PathBuf::from(base));
        }
    }
    if let Ok(base) = std::env::var("TEMP") {
        if !base.trim().is_empty() {
            v.push(PathBuf::from(base));
        }
    }
    v
}

/// 显式用户配置目录。`YUHENG_CONFIG_DIR` 优先于等价的 `YUHENG_USER_DIR`。
/// 空值视为未设置；`YUHENG_DB` 不影响这里。
pub fn config_dir_override() -> Option<PathBuf> {
    std::env::var_os("YUHENG_CONFIG_DIR")
        .or_else(|| std::env::var_os("YUHENG_USER_DIR"))
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
}

/// 新用户目录候选：显式覆盖目录优先；否则为 `%LOCALAPPDATA%\yuheng`、`%TEMP%\yuheng`。
/// 覆盖模式只返回该目录，避免回退读取真实用户配置。
pub fn user_dirs() -> Vec<PathBuf> {
    if let Some(dir) = config_dir_override() {
        return vec![dir];
    }
    base_dirs().into_iter().map(|b| b.join("yuheng")).collect()
}

/// 旧用户目录候选（只读兼容 1 个版本）：`%LOCALAPPDATA%\tuzhu`、`%TEMP%\tuzhu`。
/// 显式隔离配置时禁止访问旧真实目录。
pub fn legacy_user_dirs() -> Vec<PathBuf> {
    if config_dir_override().is_some() {
        return Vec::new();
    }
    base_dirs().into_iter().map(|b| b.join(LEGACY_APP_DIR)).collect()
}

/// 是否启用了显式配置隔离。启用后也不回退项目内 agent.json。
pub fn config_isolated() -> bool {
    config_dir_override().is_some()
}

/// 复制单个文件：目标已存在则跳过；返回是否真的复制了。
pub fn copy_file_missing(src: &Path, dst: &Path) -> bool {
    if !src.is_file() || dst.exists() {
        return false;
    }
    if let Some(d) = dst.parent() {
        let _ = fs::create_dir_all(d);
    }
    fs::copy(src, dst).is_ok()
}

/// 递归复制目录：只补目标缺失的文件，不覆盖、不删除旧文件；返回复制的文件数。
pub fn copy_tree_missing(src: &Path, dst: &Path) -> usize {
    let mut n = 0;
    let rd = match fs::read_dir(src) {
        Ok(r) => r,
        Err(_) => return 0,
    };
    for ent in rd.flatten() {
        let p = ent.path();
        let to = dst.join(ent.file_name());
        if p.is_dir() {
            n += copy_tree_missing(&p, &to);
        } else if copy_file_missing(&p, &to) {
            n += 1;
        }
    }
    n
}

/// 首启迁移：旧 `.tuzhu/`、旧项目标记、旧库、旧用户目录（agent.json / channels.json / 旧库）
/// 复制到新位置。旧数据一律保留，不删除。
pub fn migrate(root: &Path) {
    // 1) 项目状态目录 .tuzhu/ -> .yuheng/
    let old_state = root.join(LEGACY_STATE_DIR);
    if old_state.is_dir() {
        copy_tree_missing(&old_state, &root.join(".yuheng"));
    }
    // 2) 项目标记 .tuzhu-project.json -> .yuheng-project.json
    copy_file_missing(&root.join(LEGACY_MARKER), &root.join(".yuheng-project.json"));
    // 3) 项目内 runs/tuzhu.db -> runs/yuheng.db（start.cmd / 启动器把库放在项目 runs 下）
    copy_file_missing(
        &root.join("runs").join(LEGACY_DB_NAME),
        &root.join("runs").join("yuheng.db"),
    );
    // 4) 用户目录：agent.json / channels.json 原样复制，旧库复制并改名。
    // 显式 YUHENG_CONFIG_DIR/YUHENG_USER_DIR 是隔离边界，绝不从真实旧用户目录迁入。
    if config_dir_override().is_some() {
        return;
    }
    for (old, new) in legacy_user_dirs().into_iter().zip(user_dirs()) {
        if !old.is_dir() {
            continue;
        }
        copy_tree_missing(&old, &new);
        copy_file_missing(&old.join(LEGACY_DB_NAME), &new.join("yuheng.db"));
    }
}

/// 旧 `meshes.js` 的全局变量探测：文件仍写旧全局名时回旧名，保证旧资产在验证台可打开。
pub fn detect_meshes_global(path: &Path) -> &'static str {
    match fs::read_to_string(path) {
        Ok(txt) => {
            if txt.contains("YUHENG_MESHES") {
                "YUHENG_MESHES"
            } else if txt.contains(LEGACY_MESHES_GLOBAL) {
                LEGACY_MESHES_GLOBAL
            } else {
                "YUHENG_MESHES"
            }
        }
        Err(_) => "YUHENG_MESHES",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yuheng-legacy-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copy_tree_keeps_existing_and_copies_missing() {
        let d = tmp("copy");
        let a = d.join("old");
        let b = d.join("new");
        fs::create_dir_all(a.join("sessions")).unwrap();
        fs::write(a.join("sessions/one.json"), "legacy").unwrap();
        fs::create_dir_all(b.join("sessions")).unwrap();
        fs::write(b.join("sessions/keep.txt"), "new").unwrap();
        assert_eq!(copy_tree_missing(&a, &b), 1);
        assert_eq!(fs::read_to_string(b.join("sessions/one.json")).unwrap(), "legacy");
        assert_eq!(fs::read_to_string(b.join("sessions/keep.txt")).unwrap(), "new");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn migrate_copies_state_dir_and_db() {
        let d = tmp("migrate");
        fs::create_dir_all(d.join(".tuzhu").join("sessions")).unwrap();
        fs::write(d.join(".tuzhu").join("sessions").join("s.json"), "{}").unwrap();
        fs::create_dir_all(d.join("runs")).unwrap();
        fs::write(d.join("runs").join(LEGACY_DB_NAME), "SQLite-ish").unwrap();
        fs::write(d.join(LEGACY_MARKER), "{}").unwrap();
        migrate(&d);
        assert!(d.join(".yuheng").join("sessions").join("s.json").is_file());
        assert!(d.join("runs").join("yuheng.db").is_file());
        assert!(d.join(".yuheng-project.json").is_file());
        // 旧数据不删
        assert!(d.join(".tuzhu").join("sessions").join("s.json").is_file());
        assert!(d.join("runs").join(LEGACY_DB_NAME).is_file());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn config_override_is_used_without_touching_real_legacy_dirs() {
        let _env_lock = config_env_lock();
        let d = tmp("config-override");
        let isolated = d.join("isolated-config");
        let old_local = d.join("old-local");
        std::fs::create_dir_all(old_local.join(LEGACY_APP_DIR)).unwrap();
        std::fs::write(
            old_local.join(LEGACY_APP_DIR).join("agent.json"),
            r#"{"base_url":"http://legacy.invalid"}"#,
        )
        .unwrap();

        let old_config = std::env::var_os("YUHENG_CONFIG_DIR");
        let old_user = std::env::var_os("YUHENG_USER_DIR");
        let old_appdata = std::env::var_os("LOCALAPPDATA");
        std::env::set_var("YUHENG_CONFIG_DIR", &isolated);
        std::env::remove_var("YUHENG_USER_DIR");
        std::env::set_var("LOCALAPPDATA", &old_local);

        assert_eq!(config_dir_override(), Some(isolated.clone()));
        assert_eq!(user_dirs(), vec![isolated.clone()]);
        assert!(legacy_user_dirs().is_empty());
        migrate(&d);
        assert!(
            !isolated.join("agent.json").exists(),
            "覆盖模式不得从真实旧用户目录复制配置"
        );

        match old_config {
            Some(v) => std::env::set_var("YUHENG_CONFIG_DIR", v),
            None => std::env::remove_var("YUHENG_CONFIG_DIR"),
        }
        match old_user {
            Some(v) => std::env::set_var("YUHENG_USER_DIR", v),
            None => std::env::remove_var("YUHENG_USER_DIR"),
        }
        match old_appdata {
            Some(v) => std::env::set_var("LOCALAPPDATA", v),
            None => std::env::remove_var("LOCALAPPDATA"),
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn detects_legacy_meshes_global() {
        let d = tmp("mesh");
        let p = d.join("meshes.js");
        fs::write(&p, "window.TUZHU_MESHES={meshes:{}}").unwrap();
        assert_eq!(detect_meshes_global(&p), LEGACY_MESHES_GLOBAL);
        fs::write(&p, "window.YUHENG_MESHES={meshes:{}}").unwrap();
        assert_eq!(detect_meshes_global(&p), "YUHENG_MESHES");
        let _ = fs::remove_dir_all(&d);
    }
}
