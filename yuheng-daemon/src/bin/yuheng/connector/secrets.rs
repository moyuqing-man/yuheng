//! 密钥保管：Windows DPAPI（`CryptProtectData` / `CryptUnprotectData`）零 crate FFI。
//!
//! 口径（channel.connector@1 / pricing.provider@1）：
//! - 文件落 `%LOCALAPPDATA%\yuheng\secrets.dat`（可用 `YUHENG_SECRETS_PATH` 覆盖，测试用）；
//! - 落盘内容永远是 DPAPI 密文（魔数 `YHDPAPI1` + 密文），不是明文；
//! - 对外 API 只回 `has_secret` / 字段名，绝不回明文或密文；
//! - 明文只在进程内、仅在真正需要发请求/验签的瞬间解密，日志一律脱敏。
//!
//! 测试注意：`YUHENG_SECRETS_PATH` 是进程级环境变量，测试里统一用 `crate::connector::tests::TEST_LOCK` 串行。

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
#[cfg(test)]
use std::path::Path;

use crate::json::{self, Json};
use crate::error::ToolError;

const MAGIC: &[u8; 8] = b"YHDPAPI1";
const ENTROPY: &[u8] = b"yuheng.secrets.v1";

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

/* ------------------------------ 路径与编解码 ------------------------------ */

// 测试隔离：按线程覆盖密钥文件路径（不改进程级环境变量，避免并行测试互相干扰）。
#[cfg(test)]
thread_local! {
    static TEST_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub fn set_test_path(p: Option<PathBuf>) {
    TEST_PATH.with(|c| *c.borrow_mut() = p);
}

#[cfg(test)]
pub fn test_path() -> Option<PathBuf> {
    TEST_PATH.with(|c| c.borrow().clone())
}

/// 密钥文件路径：测试覆盖 > `YUHENG_SECRETS_PATH` > 配置目录下 `secrets.dat`。
pub fn path() -> PathBuf {
    #[cfg(test)]
    {
        if let Some(p) = TEST_PATH.with(|c| c.borrow().clone()) {
            return p;
        }
    }
    if let Ok(p) = std::env::var("YUHENG_SECRETS_PATH") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    crate::legacy::user_dirs()
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("secrets.dat")
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn b64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// PKCE 用的 base64url（无填充）。
pub fn b64url_encode(data: &[u8]) -> String {
    b64_encode(data)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

/* ------------------------------ 随机源 ------------------------------ */

#[cfg(windows)]
fn os_random(buf: &mut [u8]) -> bool {
    #[repr(C)]
    #[allow(dead_code)]
struct Handler;
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(h_alg: *mut std::ffi::c_void, pb_buf: *mut u8, cb_buf: u32, flags: u32) -> i32;
    }
    // BCRYPT_USE_SYSTEM_PREFERRED_RNG = 0x00000002；返回 NTSTATUS，0 表示成功
    unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, 0x2) == 0 }
}

#[cfg(unix)]
fn os_random(buf: &mut [u8]) -> bool {
    use std::io::Read;
    match std::fs::File::open("/dev/urandom") {
        Ok(mut f) => f.read_exact(buf).is_ok(),
        Err(_) => false,
    }
}

#[cfg(not(any(windows, unix)))]
fn os_random(_buf: &mut [u8]) -> bool {
    false
}

/// 随机字节：优先系统 CSPRNG（BCryptGenRandom），失败时退回「时间纳秒 + 进程号 + 计数器」哈希，
/// 只在极端环境下兜底，不作为密码学保证。
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    if os_random(&mut buf) {
        return buf;
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    static CTR: AtomicU64 = AtomicU64::new(0);
    let mut seed = Vec::new();
    let mut made = 0usize;
    while made < n {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let c = CTR.fetch_add(1, Ordering::SeqCst);
        let h = crate::team::channel::sha256(
            format!("{}|{}|{}|{}", nanos, std::process::id(), c, made).as_bytes(),
        );
        let take = (n - made).min(32);
        seed.extend_from_slice(&h[..take]);
        made += take;
    }
    seed
}

pub fn random_hex(n_bytes: usize) -> String {
    hex_encode(&random_bytes(n_bytes))
}

/* ------------------------------ DPAPI FFI ------------------------------ */

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;
    use std::ptr;

    use crate::error::ToolError;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            p_in: *const DataBlob,
            sz_desc: *const u16,
            p_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt: *mut c_void,
            flags: u32,
            p_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            p_in: *const DataBlob,
            ppsz_desc: *mut *mut u16,
            p_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt: *mut c_void,
            flags: u32,
            p_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h: *mut c_void) -> *mut c_void;
    }

    fn wide(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    fn blob_of(data: &[u8]) -> DataBlob {
        DataBlob {
            cb_data: data.len() as u32,
            pb_data: data.as_ptr() as *mut u8,
        }
    }

    fn finish(out: DataBlob) -> Vec<u8> {
        let v = if out.pb_data.is_null() || out.cb_data == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec() }
        };
        if !out.pb_data.is_null() {
            unsafe {
                LocalFree(out.pb_data as *mut c_void);
            }
        }
        v
    }

    /// CRYPTPROTECT_UI_FORBIDDEN = 0x1：后台服务不弹 UI。
    pub fn protect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>, ToolError> {
        let desc = wide("yuheng connector secret");
        let input = blob_of(data);
        let ent = blob_of(entropy);
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &input,
                desc.as_ptr(),
                &ent,
                ptr::null_mut(),
                ptr::null_mut(),
                0x1,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(ToolError::new(
                "dpapi",
                format!("DPAPI 加密失败（{}）", std::io::Error::last_os_error()),
            ));
        }
        Ok(finish(out))
    }

    pub fn unprotect(data: &[u8], entropy: &[u8]) -> Result<Vec<u8>, ToolError> {
        let input = blob_of(data);
        let ent = blob_of(entropy);
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                &ent,
                ptr::null_mut(),
                ptr::null_mut(),
                0x1,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(ToolError::new(
                "dpapi",
                format!(
                    "DPAPI 解密失败（{}）：密钥文件可能被其他 Windows 用户/机器加密，请重新连接授权",
                    std::io::Error::last_os_error()
                ),
            ));
        }
        Ok(finish(out))
    }
}

#[cfg(not(windows))]
mod dpapi {
    use crate::error::ToolError;

    pub fn protect(_data: &[u8], _entropy: &[u8]) -> Result<Vec<u8>, ToolError> {
        Err(ToolError::new("dpapi", "当前系统不支持 Windows DPAPI，密钥保管不可用"))
    }

    pub fn unprotect(_data: &[u8], _entropy: &[u8]) -> Result<Vec<u8>, ToolError> {
        Err(ToolError::new("dpapi", "当前系统不支持 Windows DPAPI，密钥保管不可用"))
    }
}

/// 把明文字节封成 `YHDPAPI1` + DPAPI 密文。测试可独立验证「落盘非明文」。
pub fn seal_bytes(plain: &[u8]) -> Result<Vec<u8>, ToolError> {
    let enc = dpapi::protect(plain, ENTROPY)?;
    let mut out = Vec::with_capacity(MAGIC.len() + enc.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&enc);
    Ok(out)
}

pub fn open_bytes(raw: &[u8]) -> Result<Vec<u8>, ToolError> {
    if raw.len() < MAGIC.len() || &raw[..MAGIC.len()] != MAGIC {
        return Err(err("secrets_corrupt", "secrets.dat 不是有效的 DPAPI 密封格式"));
    }
    dpapi::unprotect(&raw[MAGIC.len()..], ENTROPY)
}

/* ------------------------------ 密钥表读写 ------------------------------ */

type SecretMap = BTreeMap<String, BTreeMap<String, String>>;

fn parse_map(plain: &[u8]) -> Result<SecretMap, ToolError> {
    let mut out: SecretMap = BTreeMap::new();
    if plain.is_empty() {
        return Ok(out);
    }
    let text = String::from_utf8_lossy(plain);
    let v = json::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| err("secrets_corrupt", format!("secrets.dat 内容损坏: {}", e)))?;
    if let Json::Obj(conns) = v {
        for (cid, fields) in conns {
            let mut m = BTreeMap::new();
            if let Json::Obj(kv) = fields {
                for (k, val) in kv {
                    if let Some(s) = val.as_str() {
                        m.insert(k, s.to_string());
                    }
                }
            }
            if !m.is_empty() {
                out.insert(cid, m);
            }
        }
    }
    Ok(out)
}

fn map_to_json(map: &SecretMap) -> Json {
    let mut root = Json::obj();
    for (cid, fields) in map {
        let mut o = Json::obj();
        for (k, v) in fields {
            o.set(k, Json::Str(v.clone()));
        }
        root.set(cid, o);
    }
    root
}

fn load_map() -> Result<SecretMap, ToolError> {
    let p = path();
    if !p.exists() {
        return Ok(BTreeMap::new());
    }
    let raw = fs::read(&p).map_err(|e| err("io", format!("读密钥文件失败: {}", e)))?;
    if raw.is_empty() {
        return Ok(BTreeMap::new());
    }
    let plain = open_bytes(&raw)?;
    parse_map(&plain)
}

fn save_map(map: &SecretMap) -> Result<(), ToolError> {
    let p = path();
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| err("io", format!("建密钥目录失败: {}", e)))?;
    }
    let plain = map_to_json(map).to_compact();
    let sealed = seal_bytes(plain.as_bytes())?;
    // 写临时文件再替换，避免半截文件
    let tmp = p.with_extension("dat.tmp");
    fs::write(&tmp, &sealed).map_err(|e| err("io", format!("写密钥临时文件失败: {}", e)))?;
    fs::rename(&tmp, &p).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        err("io", format!("替换密钥文件失败: {}", e))
    })?;
    Ok(())
}

/// 合并写入某连接器的密钥字段。空值忽略；不删除已有字段。
pub fn set_fields(conn_id: &str, fields: &[(&str, &str)]) -> Result<(), ToolError> {
    let mut map = load_map()?;
    let entry = map.entry(conn_id.to_string()).or_default();
    for (k, v) in fields {
        if !v.is_empty() {
            entry.insert((*k).to_string(), (*v).to_string());
        }
    }
    if entry.is_empty() {
        map.remove(conn_id);
    }
    save_map(&map)
}

/// 读取某连接器的全部密钥字段（仅进程内使用；绝不可直接回给 API）。
pub fn get_fields(conn_id: &str) -> BTreeMap<String, String> {
    load_map()
        .ok()
        .and_then(|m| m.get(conn_id).cloned())
        .unwrap_or_default()
}

pub fn get_one(conn_id: &str, field: &str) -> Option<String> {
    get_fields(conn_id).get(field).cloned().filter(|s| !s.is_empty())
}

/// 是否已配置密钥（只看有没有，不返回内容）。
#[allow(dead_code)]
pub fn has_any(conn_id: &str) -> bool {
    !get_fields(conn_id).is_empty()
}

/// 已配置的字段名（用于界面显示「哪些字段已填」）。
#[allow(dead_code)]
pub fn field_names(conn_id: &str) -> Vec<String> {
    get_fields(conn_id).keys().cloned().collect()
}

/// 删除某连接器的指定字段（例如一次性的 pkce_verifier），其余字段保留。
pub fn remove_fields(conn_id: &str, names: &[&str]) -> Result<(), ToolError> {
    let mut map = load_map()?;
    if let Some(entry) = map.get_mut(conn_id) {
        for n in names {
            entry.remove(*n);
        }
        if entry.is_empty() {
            map.remove(conn_id);
        }
        save_map(&map)?;
    }
    Ok(())
}

/// 断开授权：删掉该连接器全部密钥字段。
pub fn delete(conn_id: &str) -> Result<bool, ToolError> {
    let mut map = load_map()?;
    let existed = map.remove(conn_id).is_some();
    if existed {
        save_map(&map)?;
    }
    Ok(existed)
}

/// 测试辅助：把明文封进指定路径（不触碰默认密钥文件）。
#[cfg(test)]
pub fn seal_to_path_for_test(p: &Path, plain: &str) -> Result<Vec<u8>, ToolError> {
    let sealed = seal_bytes(plain.as_bytes())?;
    fs::write(p, &sealed).map_err(|e| err("io", e.to_string()))?;
    Ok(sealed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_config_override_controls_secrets_path() {
        let _env_lock = crate::legacy::config_env_lock();
        let old_config = std::env::var_os("YUHENG_CONFIG_DIR");
        let old_user = std::env::var_os("YUHENG_USER_DIR");
        let old_secrets = std::env::var_os("YUHENG_SECRETS_PATH");
        let old_test = test_path();
        set_test_path(None);
        std::env::remove_var("YUHENG_SECRETS_PATH");
        let dir = std::env::temp_dir().join(format!(
            "yuheng-secrets-config-path-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::env::set_var("YUHENG_CONFIG_DIR", &dir);
        std::env::remove_var("YUHENG_USER_DIR");
        assert_eq!(path(), dir.join("secrets.dat"));
        match old_config {
            Some(v) => std::env::set_var("YUHENG_CONFIG_DIR", v),
            None => std::env::remove_var("YUHENG_CONFIG_DIR"),
        }
        match old_user {
            Some(v) => std::env::set_var("YUHENG_USER_DIR", v),
            None => std::env::remove_var("YUHENG_USER_DIR"),
        }
        match old_secrets {
            Some(v) => std::env::set_var("YUHENG_SECRETS_PATH", v),
            None => std::env::remove_var("YUHENG_SECRETS_PATH"),
        }
        set_test_path(old_test);
    }

    #[test]
    fn base64_vectors() {
        assert_eq!(b64_encode(b"Man"), "TWFu");
        assert_eq!(b64_encode(b"Ma"), "TWE=");
        assert_eq!(b64_encode(b"M"), "TQ==");
        assert_eq!(b64_encode(b""), "");
        assert_eq!(b64url_encode(b"\xfb\xff"), "-_8");
    }

    #[test]
    fn dpapi_roundtrip_without_plaintext_on_disk() {
        let dir = std::env::temp_dir().join(format!("yuheng-secrets-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("secrets.dat");
        let plain = "{\"feishu\":{\"app_secret\":\"s3cret-top-secret-value\"}}";
        let sealed = seal_to_path_for_test(&p, plain).unwrap();
        assert!(sealed.starts_with(MAGIC));
        assert!(!sealed.windows(plain.len()).any(|w| w == plain.as_bytes()));
        let opened = open_bytes(&fs::read(&p).unwrap()).unwrap();
        assert_eq!(String::from_utf8(opened).unwrap(), plain);
        let _ = fs::remove_dir_all(&dir);
    }
}
