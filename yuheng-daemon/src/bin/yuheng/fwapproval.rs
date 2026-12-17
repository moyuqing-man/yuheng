//! fwlab 真实 flash 的内核一次性票据。
//!
//! HTTP 审批、Agent 挂起批准和 SSE 批准共用本模块。票据不是第二张审批单：
//! 调用方必须先完成各自的一次性 approval 核销或用户确认；Python 还会独立
//! 校验 HMAC、绑定参数、过期时间与原子消费，防止直接伪造 CLI 调用。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::Json;
use yuheng_daemon::security;

const PARAM_KEYS: &[&str] = &[
    "target",
    "mode",
    "work",
    "firmware",
    "netlist",
    "port",
    "probe",
    "erase_all",
    "physical_confirm",
    "_fwlab_image_set",
];

fn safe_rel(root: &Path, value: &str) -> Option<PathBuf> {
    let rel = Path::new(value);
    if value.is_empty()
        || rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    let candidate = root.join(rel);
    let root_real = root.canonicalize().ok()?;
    let mut cursor = candidate.clone();
    let ancestor = loop {
        if let Ok(canonical) = cursor.canonicalize() {
            break Some(canonical);
        }
        if !cursor.pop() {
            break None;
        }
    }?;
    if !ancestor.starts_with(&root_real) {
        return None;
    }
    Some(candidate)
}

/// 解析票据写入目录；自定义 work/firmware 必须位于项目根内。
pub fn ticket_root(root: &Path, args: &HashMap<String, String>) -> Result<PathBuf, String> {
    if let Some(work) = args.get("work").filter(|v| !v.is_empty()) {
        let safe = safe_rel(root, work)
            .ok_or_else(|| "work 必须是项目根内的安全相对路径".to_string())?;
        return Ok(safe.join("firmware").join("fwlab"));
    }
    if let Some(firmware) = args.get("firmware").filter(|v| !v.is_empty()) {
        let safe = safe_rel(root, firmware)
            .ok_or_else(|| "firmware 必须是项目根内的安全相对路径".to_string())?;
        return Ok(safe.join("fwlab"));
    }
    let work_base = root.join("work");
    let mut candidates = Vec::new();
    if let Ok(entries) = fs::read_dir(&work_base) {
        for entry in entries.flatten() {
            if entry.path().is_dir() && entry.path().join("firmware").is_dir() {
                candidates.push(entry.path().join("firmware").join("fwlab"));
            }
        }
    }
    if candidates.len() != 1 {
        return Err("省略 work 时必须存在唯一 work/*/firmware，否则请显式指定 work".into());
    }
    Ok(candidates.remove(0))
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> String {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let hashed = security::sha256(key);
        block[..32].copy_from_slice(&hashed);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= block[i];
        opad[i] ^= block[i];
    }
    let mut inner = ipad.to_vec();
    inner.extend_from_slice(message);
    let inner_hash = security::sha256(&inner);
    let mut outer = opad.to_vec();
    outer.extend_from_slice(&inner_hash);
    security::sha256_hex(&outer)
}

fn approval_key(root: &Path) -> Result<Vec<u8>, String> {
    let dir = root.join(".yuheng");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("fwlab-approval.key");
    if let Ok(existing) = fs::read(&path) {
        if existing.len() >= 32 {
            return Ok(existing);
        }
    }
    let key = security::random_token_hex().into_bytes();
    fs::write(&path, &key).map_err(|e| e.to_string())?;
    Ok(key)
}

fn scalar(value: Option<&String>) -> String {
    match value.map(String::as_str) {
        None | Some("") => "null".to_string(),
        Some(v) => v.to_string(),
    }
}

fn bool_text(value: Option<&String>) -> String {
    match value.map(String::as_str) {
        Some("true") | Some("1") | Some("yes") => "true".into(),
        Some(v) if !v.is_empty() && v != "false" && v != "0" && v != "no" => "true".into(),
        _ => "false".into(),
    }
}

/// 与 Python `_canonical_flash_ticket_bytes` 完全一致的长度前缀编码。
pub fn canonical_signing_bytes(
    ticket_id: &str,
    target_id: &str,
    mode: &str,
    approval_id: &str,
    digest: &str,
    expires_at: f64,
    args: &HashMap<String, String>,
) -> Vec<u8> {
    let mut rows = Vec::new();
    let mut keys = PARAM_KEYS.to_vec();
    keys.sort_unstable();
    for key in keys {
        let value = match key {
            "erase_all" | "physical_confirm" => bool_text(args.get(key)),
            _ => scalar(args.get(key)),
        };
        rows.push(format!("{key}={value}"));
    }
    let params = format!("{}\n", rows.join("\n"));
    // now+300 始终是整秒；统一 Python str(int) 表示，避免 1797000000.0 差异。
    let expires = format!("{}", expires_at as i64);
    let fields: [(&str, &str); 7] = [
        ("ticket_id", ticket_id),
        ("target_id", target_id),
        ("mode", mode),
        ("approval_id", approval_id),
        ("digest", digest),
        ("expires_at", &expires),
        ("params", &params),
    ];
    let mut out = Vec::new();
    for (key, value) in fields {
        out.extend_from_slice(key.as_bytes());
        out.push(b':');
        out.extend_from_slice(value.len().to_string().as_bytes());
        out.push(b'\n');
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }
    out
}

/// 从最近一次成功 prepare 读取 image_set；Python 执行前还会独立重算实际
/// manifest/镜像，因此这里只用于把审批摘要和票据绑定到同一镜像集合。
pub fn bind_image_set(root: &Path, args: &mut HashMap<String, String>) -> Result<String, String> {
    if args.get("mode").map(String::as_str) != Some("flash") {
        return Ok(String::new());
    }
    // 调用方传入的同名值一律不可信；只能由内核从固定 prepare 路径注入。
    args.remove("_fwlab_image_set");
    let fwlab_root = ticket_root(root, args)?;
    let path = fwlab_root.join("prepare.json");
    let text = fs::read_to_string(&path).map_err(|_| {
        "flash 审批需要已成功 prepare 的镜像清单；prepare.json 不存在或不可读".to_string()
    })?;
    let value = crate::json::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "prepare.json 不是合法 JSON".to_string())?;
    let hash = value
        .get("image_set_sha256")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("prepare.json 缺少有效的 image_set_sha256；拒绝 flash 审批".to_string());
    }
    args.insert("_fwlab_image_set".into(), hash.to_ascii_lowercase());
    Ok(hash.to_ascii_lowercase())
}

/// 为已批准的 fwlab.run mode=flash 签发 Python 可验证 ticket。
/// 返回 ticket id；普通 visual/simulate 返回 None 且不写文件。
pub fn issue_after_approval(
    root: &Path,
    tool: &str,
    args: &HashMap<String, String>,
) -> Result<Option<String>, String> {
    if tool != "fwlab.run" || args.get("mode").map(String::as_str) != Some("flash") {
        return Ok(None);
    }
    let approved_image_set = args.get("_fwlab_image_set").cloned().unwrap_or_default();
    if approved_image_set.is_empty() {
        return Err("flash 票据缺少审批绑定的 image_set；请重新发起审批".to_string());
    }
    let mut bound_args = args.clone();
    let current_image_set = bind_image_set(root, &mut bound_args)?;
    if approved_image_set != current_image_set {
        return Err("审批后镜像集合已变化，请重新审批".to_string());
    }
    let args = &bound_args;
    let fwlab_root = ticket_root(root, args)?;
    let approvals = fwlab_root.join("approvals");
    fs::create_dir_all(&approvals).map_err(|e| e.to_string())?;
    let approval_id = args
        .get("_approval_id")
        .cloned()
        .or_else(|| args.get("_approval_source").cloned())
        .unwrap_or_else(|| "agent-approval".into());
    let created = security::now_secs();
    let expires = created + 300.0;
    let digest = security::args_digest(tool, args);
    let target_id = args.get("target").cloned().unwrap_or_default();
    let ticket_id = format!("fwflash-{:x}-{:x}", created as u64, std::process::id());
    let signing = canonical_signing_bytes(
        &ticket_id,
        &target_id,
        "flash",
        &approval_id,
        &digest,
        expires,
        args,
    );
    let signature = hmac_sha256(&approval_key(root)?, &signing);

    let mut params = Json::obj();
    for key in PARAM_KEYS {
        if let Some(value) = args.get(*key) {
            let val = match *key {
                "erase_all" | "physical_confirm" => Json::Bool(
                    value != "false" && value != "0" && value != "no",
                ),
                _ => Json::Str(value.clone()),
            };
            params.set(key, val);
        }
    }
    let mut ticket = Json::obj();
    ticket.set("schema", Json::Str("yuheng/fwlab-flash-approval@1".into()));
    ticket.set("ticket_id", Json::Str(ticket_id.clone()));
    ticket.set("approval_id", Json::Str(approval_id));
    ticket.set("digest", Json::Str(digest));
    ticket.set("created_at", Json::Num(created));
    ticket.set("expires_at", Json::Num(expires));
    ticket.set("signature", Json::Str(signature));
    ticket.set("tool", Json::Str(tool.into()));
    ticket.set("target_id", Json::Str(target_id));
    ticket.set("mode", Json::Str("flash".into()));
    ticket.set("params", params);
    ticket.set("consumed_at", Json::Null);
    let path = approvals.join(format!("{ticket_id}.json"));
    // 独占创建，极端同秒同 PID 冲突时不覆盖已有票据。
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options.open(&path).map_err(|e| e.to_string())?;
    use std::io::Write;
    file.write_all(ticket.to_pretty().as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(Some(ticket_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_bytes_match_python_reference() {
        let a = args();
        let bytes = canonical_signing_bytes(
            "fwflash-test", "atl-fc405", "flash", "ap-test", &"d".repeat(64),
            1797000000.0, &a,
        );
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("ticket_id:12\nfwflash-test\n"));
        assert!(text.contains("\nexpires_at:10\n1797000000\nparams:"));
        let params = text.split("params:").nth(1).unwrap();
        let declared_len: usize = params.split('\n').next().unwrap().parse().unwrap();
        let encoded = params.split_once('\n').unwrap().1;
        let body = &encoded[..declared_len];
        assert_eq!(
            body,
            "_fwlab_image_set=null\nerase_all=false\nfirmware=null\nmode=flash\nnetlist=null\nphysical_confirm=true\nport=COM9\nprobe=stlink\ntarget=atl-fc405\nwork=work/atlas4\n"
        );
    }

    fn args() -> HashMap<String, String> {
        HashMap::from([
            ("target".into(), "atl-fc405".into()),
            ("mode".into(), "flash".into()),
            ("work".into(), "work/atlas4".into()),
            ("port".into(), "COM9".into()),
            ("probe".into(), "stlink".into()),
            ("physical_confirm".into(), "true".into()),
            ("erase_all".into(), "false".into()),
        ])
    }

    #[test]
    fn canonical_bytes_cover_every_binding_field() {
        let a = args();
        let base = canonical_signing_bytes("id1", "atl-fc405", "flash", "ap", "d", 10.0, &a);
        let cases: Vec<(String, String)> = vec![
            ("port".into(), "COM1".into()),
            ("probe".into(), "other".into()),
            ("erase_all".into(), "true".into()),
            ("work".into(), "work/other".into()),
            ("firmware".into(), "fw".into()),
            ("netlist".into(), "x.json".into()),
            ("physical_confirm".into(), "false".into()),
            ("_fwlab_image_set".into(), "a".repeat(64)),
        ];
        for (key, value) in cases {
            let mut changed = a.clone();
            changed.insert(key, value);
            let bytes = canonical_signing_bytes("id1", "atl-fc405", "flash", "ap", "d", 10.0, &changed);
            assert_ne!(base, bytes, "参数变化必须改变签名内容");
        }
        assert_ne!(base, canonical_signing_bytes("id2", "atl-fc405", "flash", "ap", "d", 10.0, &a));
        assert_ne!(base, canonical_signing_bytes("id1", "other", "flash", "ap", "d", 10.0, &a));
        assert_ne!(base, canonical_signing_bytes("id1", "atl-fc405", "flash", "ap2", "d", 10.0, &a));
        assert_ne!(base, canonical_signing_bytes("id1", "atl-fc405", "flash", "ap", "d2", 10.0, &a));
        assert_ne!(base, canonical_signing_bytes("id1", "atl-fc405", "flash", "ap", "d", 11.0, &a));
    }

    #[test]
    fn flash_issue_requires_prepare_image_binding() {
        let mut a = args();
        a.insert("_fwlab_image_set".into(), "f".repeat(64));
        let root = std::env::temp_dir().join(format!(
            "fwapproval-image-{}-{}",
            std::process::id(),
            security::random_token_hex()
        ));
        fs::create_dir_all(&root).unwrap();
        let err = issue_after_approval(&root, "fwlab.run", &a).unwrap_err();
        assert!(err.contains("prepare.json"), "{err}");

        let fwlab = root.join("work/atlas4/firmware/fwlab");
        fs::create_dir_all(&fwlab).unwrap();
        fs::write(
            fwlab.join("prepare.json"),
            format!(r#"{{"image_set_sha256":"{}"}}"#, "a".repeat(64)),
        )
        .unwrap();
        let mut approved = a;
        approved.insert("_fwlab_image_set".into(), "a".repeat(64));
        let ticket = issue_after_approval(&root, "fwlab.run", &approved)
            .unwrap()
            .expect("ticket");
        let text = fs::read_to_string(fwlab.join("approvals").join(format!("{ticket}.json")))
            .unwrap();
        let doc = crate::json::parse(&text).unwrap();
        assert_eq!(
            doc.get("params").and_then(|p| p.get("_fwlab_image_set")).and_then(|x| x.as_str()),
            Some("a".repeat(64).as_str())
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ordinary_modes_do_not_issue_ticket() {
        let mut a = args();
        a.insert("mode".into(), "visual".into());
        let root = std::env::temp_dir().join(format!(
            "fwapproval-noissue-{}-{}",
            std::process::id(),
            security::random_token_hex()
        ));
        fs::create_dir_all(&root).unwrap();
        assert_eq!(issue_after_approval(&root, "fwlab.run", &a).unwrap(), None);
        assert!(!root.join("work/atlas4/firmware/fwlab/approvals").exists());
        let _ = fs::remove_dir_all(root);
    }
}
