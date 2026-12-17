//! 团队编排：事件信封、信箱、身份与岗位。
//!
//! 真源边界（PLAN_v1 §2.1）：信封与信箱落文件，身份/岗位/统计落 SQLite。
//! 本模块只做校验与搬运，不调用模型、不跑链路、不绕过工具的确认闸门。

pub mod channel;
pub mod decision;
pub mod envelope;
pub mod identity;
pub mod mailbox;
pub mod msg;
pub mod opinion;
pub mod planner;
pub mod repo;
pub mod roster;
pub mod schedule;
pub mod stats;
pub mod thread;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 与前端一致，固定按东八区格式化，不跟随系统时区设置。
const TZ_OFFSET_S: i64 = 8 * 3600;

pub fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Howard Hinnant 的 civil_from_days：把「1970 起的第几天」换成公历年月日。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn parts(ts: f64) -> (i64, u32, u32, u32, u32, u32) {
    let local = ts as i64 + TZ_OFFSET_S;
    let days = local.div_euclid(86400);
    let sod = local.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    (
        y,
        m,
        d,
        (sod / 3600) as u32,
        ((sod % 3600) / 60) as u32,
        (sod % 60) as u32,
    )
}

/// `2026-12-15T09:30:12+08:00`
pub fn iso_local(ts: f64) -> String {
    let (y, m, d, hh, mm, ss) = parts(ts);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+08:00",
        y, m, d, hh, mm, ss
    )
}

/// 事件目录用的日期键 `20261215`。
pub fn day_key(ts: f64) -> String {
    let (y, m, d, _, _, _) = parts(ts);
    format!("{:04}{:02}{:02}", y, m, d)
}

/// 本地时间六元组 `(年,月,日,时,分,秒)`。定时表达式要按东八区算。
pub fn local_parts(ts: f64) -> (i64, u32, u32, u32, u32, u32) {
    parts(ts)
}

/// 周几，周一记 0、周日记 6（1970-01-01 是周四）。
pub fn weekday(ts: f64) -> u32 {
    let local = ts as i64 + TZ_OFFSET_S;
    let days = local.div_euclid(86400);
    ((days + 3).rem_euclid(7)) as u32
}

/// 本地时间 → 时间戳；月份日期只接受 1–12 / 1–31。
pub fn ts_from_local(y: i64, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> f64 {
    let days = days_from_civil(y, m, d);
    (days * 86400 + hh as i64 * 3600 + mm as i64 * 60 + ss as i64 - TZ_OFFSET_S) as f64
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// 唯一 id：`<前缀>_<日期>T<时分秒>_<4 位十六进制>`。
/// 纳秒低位只用来避免同秒碰撞，不做安全用途。
pub fn gen_id(prefix: &str) -> String {
    let ts = now_ts();
    let (y, m, d, hh, mm, ss) = parts(ts);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|x| x.subsec_nanos())
        .unwrap_or(0);
    format!(
        "{}_{:04}{:02}{:02}T{:02}{:02}{:02}_{:04x}",
        prefix,
        y,
        m,
        d,
        hh,
        mm,
        ss,
        nanos & 0xffff
    )
}

pub fn truncate_chars(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        chars[..n].iter().collect()
    }
}

pub fn team_dir(root: &Path) -> PathBuf {
    root.join(".yuheng").join("team")
}

pub fn events_dir(root: &Path) -> PathBuf {
    root.join(".yuheng").join("events")
}

/// 零依赖替代 sha256：去重只需要稳定与低碰撞。
pub fn stable_hash(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    format!("fnv1a64:{:016x}", h)
}

pub fn seed_of(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

/// 展示用相对路径（统一正斜杠）。
pub fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .map(|x| x.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| p.display().to_string())
}

/// 读 `config/team.json` 里的数值项；读不到或非法时用默认值（PLAN_v1 §19）。
pub fn config_num(root: &Path, key: &str, default: f64) -> f64 {
    std::fs::read_to_string(root.join("config").join("team.json"))
        .ok()
        .and_then(|t| yuheng_daemon::json::parse(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.get(key).and_then(|x| x.as_f64()))
        .filter(|n| *n >= 0.0)
        .unwrap_or(default)
}

/// 只保留安全字符，避免拼接路径时被 `..` 或分隔符带出去。
pub fn safe_seg(s: &str) -> String {
    let out: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if out.is_empty() {
        "unknown".to_string()
    } else {
        out
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::channel;
    use std::path::{Path, PathBuf};

    /// 团队测试统一用户路径隔离。DB 守卫同时持有全局测试锁，
    /// agent/channels/secrets 使用线程局部覆盖，不修改进程级环境变量。
    pub(crate) struct TeamTestEnv {
        pub(crate) root: PathBuf,
        #[allow(dead_code)]
        pub(crate) db: crate::db::TestDbGuard,
        config: Option<PathBuf>,
        channels: Option<PathBuf>,
        secrets: Option<PathBuf>,
    }

    impl TeamTestEnv {
        pub(crate) fn new(tag: &str) -> Self {
            let db = crate::db::TestDbGuard::new(tag);
            let root = db.dir().join("workspace");
            std::fs::create_dir_all(&root).unwrap();
            let config = crate::agent::test_config_dir();
            let channels = channel::test_channels_path();
            let secrets = crate::connector::secrets::test_path();
            crate::agent::set_test_config_dir(Some(db.dir().join("config")));
            channel::set_test_channels_path(Some(db.dir().join("channels.json")));
            crate::connector::secrets::set_test_path(Some(db.dir().join("secrets.dat")));
            Self { root, db, config, channels, secrets }
        }

        pub(crate) fn root(&self) -> &Path {
            &self.root
        }

        pub(crate) fn db_path(&self) -> PathBuf {
            crate::db::default_path()
        }
    }

    impl Drop for TeamTestEnv {
        fn drop(&mut self) {
            crate::agent::set_test_config_dir(self.config.take());
            channel::set_test_channels_path(self.channels.take());
            crate::connector::secrets::set_test_path(self.secrets.take());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_local_is_fixed_offset() {
        // 2026-12-15T01:30:00Z → 本地 09:30
        assert_eq!(iso_local(1_797_298_200.0), "2026-12-15T09:30:00+08:00");
        assert_eq!(day_key(1_797_298_200.0), "20261215");
    }

    #[test]
    fn ids_are_unique_enough() {
        let a = gen_id("evt");
        let b = gen_id("evt");
        assert!(a.starts_with("evt_"));
        assert_ne!(a, b);
    }

    #[test]
    fn hash_is_stable() {
        assert_eq!(stable_hash("a"), stable_hash("a"));
        assert_ne!(stable_hash("a"), stable_hash("b"));
    }

    #[test]
    fn safe_seg_strips_traversal() {
        assert_eq!(safe_seg("../../etc/passwd"), "etcpasswd");
    }
}
