//! 手机端：IM 交互卡片 + 轻量 PWA `/m`（PC-39）。不做原生 App、不走云中继。
//!
//! 组成：
//! 1. 配对：PC 端生成「局域网地址 + 一次性 6 位配对码（5 分钟）」，手机 `/m` 提交配对码换设备 token；
//!    设备 token 只存 sha256 摘要；可列出/撤销；未配对/已撤销设备一律拒绝。
//! 2. 卡片聚合：建议/观点卡（voice）、待答选项卡、待审批决定卡、挂起工具审批——同一套数据结构。
//! 3. 审批：必须二次确认（confirm=true）、按来源+设备限流（12 次/分钟）、全部写审计。
//! 4. IM 降级：交互卡片 → 文本 + 深链（`/m` 或一次性签名链接）；飞书卡片回调验签后走同一 `decide_card`。
//! 5. LAN 监听：独立端口只暴露 `/m` 页面与 `/m/api/*`，不暴露任何内网工具接口。

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::tools::ToolError;

pub static MOBILE_PORT: AtomicU16 = AtomicU16::new(7421);
const PAIR_TTL_S: f64 = 300.0;
const RATE_MAX_PER_MIN: usize = 12;
const PAIR_MAX_ATTEMPTS_PER_MIN: usize = 8;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> &'a str {
    args.get(key).map(|s| s.as_str()).unwrap_or("")
}

fn flag(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        arg(args, key).trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn s<'a>(v: &'a Json, key: &str) -> &'a str {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("")
}

fn yh_dir(root: &Path) -> PathBuf {
    root.join(".yuheng")
}

fn read_json(path: &Path) -> Option<Json> {
    let txt = fs::read_to_string(path).ok()?;
    json::parse(txt.trim_start_matches('\u{feff}')).ok()
}

fn write_json(path: &Path, v: &Json) -> Result<(), ToolError> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| err("io", format!("建目录失败: {}", e)))?;
    }
    fs::write(path, v.to_pretty()).map_err(|e| err("io", format!("写文件失败 {}: {}", path.display(), e)))
}

fn rand_hex(n: usize) -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    let mut round = 0u64;
    while out.len() < n {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut h = RandomState::new().build_hasher();
        h.write_u128(nanos);
        h.write_u64(round);
        h.write_u32(std::process::id());
        out.push_str(&format!("{:016x}", h.finish()));
        round += 1;
    }
    out.truncate(n);
    out
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

fn token_hash(token: &str) -> String {
    hex(&crate::team::channel::sha256(token.as_bytes()))
}

fn const_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/* ------------------------------ 零依赖二维码（byte 模式，EC 等级 L，版本 1–5） ------------------------------ */

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if b & 1 != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    p
}

fn rs_encode(data: &[u8], ec_len: usize) -> Vec<u8> {
    // 生成多项式 ∏(x - α^i)，系数高次在前（去掉首项 1）
    let mut g = vec![1u8];
    let mut root = 1u8;
    for _ in 0..ec_len {
        let mut ng = vec![0u8; g.len() + 1];
        for (i, &c) in g.iter().enumerate() {
            ng[i] ^= c;
            ng[i + 1] ^= gf_mul(c, root);
        }
        g = ng;
        root = gf_mul(root, 2);
    }
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        for i in 0..ec_len - 1 {
            rem[i] = rem[i + 1];
        }
        rem[ec_len - 1] = 0;
        for i in 0..ec_len {
            rem[i] ^= gf_mul(g[i + 1], factor);
        }
    }
    rem
}

fn qr_mask_bit(mask: usize, r: usize, c: usize) -> bool {
    match mask {
        0 => (r + c) % 2 == 0,
        1 => r % 2 == 0,
        2 => c % 3 == 0,
        3 => (r + c) % 3 == 0,
        4 => (r / 2 + c / 3) % 2 == 0,
        5 => (r * c) % 2 + (r * c) % 3 == 0,
        6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
        _ => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
    }
}

fn qr_format_bits(mask: usize) -> u32 {
    let data: u32 = (1 << 3) | (mask as u32); // EC 等级 L = 01
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    ((data << 10) | (rem & 0x3FF)) ^ 0x5412
}

fn qr_draw_format(m: &mut [Vec<u8>], f: &mut [Vec<bool>], size: usize, mask: usize) {
    let bits = qr_format_bits(mask);
    let bit = |i: usize| ((bits >> i) & 1) as u8;
    let mut set = |r: usize, c: usize, v: u8| {
        m[r][c] = v;
        f[r][c] = true;
    };
    // 第一份（左上）
    for i in 0..6 {
        set(8, i, bit(i));
    }
    set(8, 7, bit(6));
    set(8, 8, bit(7));
    set(7, 8, bit(8));
    for i in 9..15 {
        set(14 - i, 8, bit(i));
    }
    // 第二份（右上 / 左下）
    for i in 0..8 {
        set(size - 1 - i, 8, bit(i));
    }
    for i in 8..15 {
        set(8, size - 15 + i, bit(i));
    }
    // 固定暗模块
    set(size - 8, 8, 1);
}

fn qr_penalty(m: &[Vec<u8>], size: usize) -> i32 {
    let mut score = 0i32;
    // 规则 1：同行/同列连续 ≥5 个同色
    for r in 0..size {
        let (mut run, mut prev) = (0i32, 2u8);
        for c in 0..size {
            let v = m[r][c];
            if v == prev {
                run += 1;
            } else {
                prev = v;
                run = 1;
            }
            if run >= 5 {
                score += 3;
            }
        }
    }
    for c in 0..size {
        let (mut run, mut prev) = (0i32, 2u8);
        for r in 0..size {
            let v = m[r][c];
            if v == prev {
                run += 1;
            } else {
                prev = v;
                run = 1;
            }
            if run >= 5 {
                score += 3;
            }
        }
    }
    // 规则 2：2x2 同色块
    for r in 0..size - 1 {
        for c in 0..size - 1 {
            let v = m[r][c];
            if v == m[r][c + 1] && v == m[r + 1][c] && v == m[r + 1][c + 1] {
                score += 3;
            }
        }
    }
    // 规则 4：暗色占比偏离 50%
    let dark: i32 = m.iter().map(|row| row.iter().map(|&x| x as i32).sum::<i32>()).sum();
    let total = (size * size) as i32;
    let k = ((dark * 20 - total * 10).abs() / total) as i32;
    score += k * 10;
    score
}

fn qr_encode_matrix(text: &str) -> Result<(usize, Vec<Vec<u8>>), String> {
    let data = text.as_bytes();
    // (版本, 数据码字, 纠错码字)：EC 等级 L，版本 1–5 都是单 RS 块
    const SPEC: &[(usize, usize, usize)] = &[
        (1, 19, 7),
        (2, 34, 10),
        (3, 55, 15),
        (4, 80, 20),
        (5, 108, 26),
    ];
    let mut chosen: Option<(usize, usize, usize)> = None;
    for &(ver, dc, ec) in SPEC {
        if 4 + 8 + data.len() * 8 <= dc * 8 {
            chosen = Some((ver, dc, ec));
            break;
        }
    }
    let (ver, dc, ec) = chosen.ok_or_else(|| format!("二维码内容过长（{} 字节，最多 106）", data.len()))?;
    // 数据位流
    let mut bits: Vec<u8> = Vec::new();
    let mut push = |val: u32, len: usize, bits: &mut Vec<u8>| {
        for i in (0..len).rev() {
            bits.push(((val >> i) & 1) as u8);
        }
    };
    push(0b0100, 4, &mut bits);
    push(data.len() as u32, 8, &mut bits);
    for &b in data {
        push(b as u32, 8, &mut bits);
    }
    let cap = dc * 8;
    let term = (cap - bits.len()).min(4);
    push(0, term, &mut bits);
    while bits.len() % 8 != 0 {
        bits.push(0);
    }
    let mut data_cw: Vec<u8> = Vec::with_capacity(dc);
    for chunk in bits.chunks(8) {
        let mut v = 0u8;
        for &b in chunk {
            v = (v << 1) | b;
        }
        data_cw.push(v);
    }
    let mut toggle = false;
    while data_cw.len() < dc {
        data_cw.push(if toggle { 0x11 } else { 0xEC });
        toggle = !toggle;
    }
    let ecc = rs_encode(&data_cw, ec);
    let mut codewords = data_cw;
    codewords.extend_from_slice(&ecc);

    let size = 17 + 4 * ver;
    let mut m = vec![vec![0u8; size]; size];
    let mut func = vec![vec![false; size]; size];

    // 定位图形 + 分隔符
    for &(r0, c0) in &[(0isize, 0isize), (0, size as isize - 7), (size as isize - 7, 0)] {
        for dr in -1isize..=7 {
            for dc in -1isize..=7 {
                let r = r0 + dr;
                let c = c0 + dc;
                if r < 0 || c < 0 || r >= size as isize || c >= size as isize {
                    continue;
                }
                let inner = (0..=6).contains(&dr) && (0..=6).contains(&dc);
                let dark = inner
                    && (dr == 0 || dr == 6 || dc == 0 || dc == 6 || ((2..=4).contains(&dr) && (2..=4).contains(&dc)));
                m[r as usize][c as usize] = if dark { 1 } else { 0 };
                func[r as usize][c as usize] = true;
            }
        }
    }
    // 计时图形
    for i in 0..size {
        if !func[6][i] {
            m[6][i] = if i % 2 == 0 { 1 } else { 0 };
            func[6][i] = true;
        }
        if !func[i][6] {
            m[i][6] = if i % 2 == 0 { 1 } else { 0 };
            func[i][6] = true;
        }
    }
    // 校正图形（版本 2–5 各一个，中心在 size-7）
    if ver >= 2 {
        let center = size - 7;
        for dr in -2isize..=2 {
            for dc in -2isize..=2 {
                let r = (center as isize + dr) as usize;
                let c = (center as isize + dc) as usize;
                let dark = dr.abs().max(dc.abs()) != 1;
                m[r][c] = if dark { 1 } else { 0 };
                func[r][c] = true;
            }
        }
    }
    // 先占位格式信息区（选好 mask 后回填）
    qr_draw_format(&mut m, &mut func, size, 0);

    // 数据 zigzag 填充
    let total_bits = codewords.len() * 8;
    let mut bit_idx = 0usize;
    let mut right = size as isize - 1;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for vert in 0..size {
            for j in 0..2 {
                let c = (right - j as isize) as usize;
                let upward = ((right + 1) & 2) == 0;
                let r = if upward { size - 1 - vert } else { vert };
                if !func[r][c] {
                    let mut dark = 0u8;
                    if bit_idx < total_bits {
                        let cw = codewords[bit_idx >> 3];
                        dark = (cw >> (7 - (bit_idx & 7))) & 1;
                        bit_idx += 1;
                    }
                    m[r][c] = dark;
                }
            }
        }
        right -= 2;
    }

    // 试 8 种 mask，取罚分最小的
    let mut best_mask = 0usize;
    let mut best_score = i32::MAX;
    let mut best = m.clone();
    for mask in 0..8 {
        let mut cand = m.clone();
        for r in 0..size {
            for c in 0..size {
                if !func[r][c] && qr_mask_bit(mask, r, c) {
                    cand[r][c] ^= 1;
                }
            }
        }
        qr_draw_format(&mut cand, &mut func.clone(), size, mask);
        let sc = qr_penalty(&cand, size);
        if sc < best_score {
            best_score = sc;
            best_mask = mask;
            best = cand;
        }
    }
    let mut func2 = func.clone();
    qr_draw_format(&mut best, &mut func2, size, best_mask);
    Ok((ver, best))
}

/// 生成二维码 JSON：`{version,size,modules:["0101..",...],text}`（前端 canvas 逐格填充）。
pub fn qr_json(text: &str) -> Result<Json, String> {
    let (ver, m) = qr_encode_matrix(text)?;
    let rows: Vec<Json> = m
        .iter()
        .map(|row| Json::Str(row.iter().map(|&b| if b == 1 { '1' } else { '0' }).collect::<String>()))
        .collect();
    let mut o = Json::obj();
    o.set("version", Json::Num(ver as f64));
    o.set("size", Json::Num(m.len() as f64));
    o.set("modules", Json::Arr(rows));
    o.set("text", Json::Str(text.to_string()));
    Ok(o)
}

/* ------------------------------ 配对与设备 ------------------------------ */

fn devices_path(root: &Path) -> PathBuf {
    yh_dir(root).join("devices.json")
}

fn pairs_path(root: &Path) -> PathBuf {
    yh_dir(root).join("pairs.json")
}

fn links_path(root: &Path) -> PathBuf {
    yh_dir(root).join("links.json")
}

fn rate_path(root: &Path) -> PathBuf {
    yh_dir(root).join("mobile_rate.json")
}

/// 本机局域网地址（UDP connect 不发包，只让系统选出口网卡）；失败退回 127.0.0.1。
pub fn local_ip() -> String {
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip();
                if !ip.is_loopback() {
                    return ip.to_string();
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

fn mobile_base_url() -> String {
    format!("http://{}:{}/m", local_ip(), MOBILE_PORT.load(Ordering::SeqCst))
}

fn load_devices(root: &Path) -> Vec<Json> {
    read_json(&devices_path(root))
        .and_then(|v| v.get("devices").and_then(|x| x.as_arr()).cloned())
        .unwrap_or_default()
}

fn save_devices(root: &Path, devices: &[Json]) -> Result<(), ToolError> {
    let mut o = Json::obj();
    o.set("schema", Json::Str("yuheng.devices@1".into()));
    o.set("devices", Json::Arr(devices.to_vec()));
    write_json(&devices_path(root), &o)
}

fn device_public(d: &Json) -> Json {
    let mut o = Json::obj();
    for k in ["id", "name", "created_at", "last_seen_at", "revoked", "revoked_at"] {
        if let Some(x) = d.get(k) {
            o.set(k, x.clone());
        }
    }
    o
}

fn load_pairs(root: &Path) -> Json {
    read_json(&pairs_path(root)).unwrap_or_else(|| {
        let mut o = Json::obj();
        o.set("pairs", Json::Arr(Vec::new()));
        o.set("attempts", Json::Arr(Vec::new()));
        o
    })
}

fn save_pairs(root: &Path, v: &Json) -> Result<(), ToolError> {
    write_json(&pairs_path(root), v)
}

fn gen_pair_code(existing: &[Json]) -> String {
    for i in 0..20u32 {
        let h = rand_hex(8);
        let raw = u32::from_str_radix(&h[..8], 16).unwrap_or(0);
        let code = format!("{:06}", 100000 + (raw + i * 7919) % 900000);
        if !existing.iter().any(|p| s(p, "code") == code && !p.get("used").and_then(|x| x.as_bool()).unwrap_or(false)) {
            return code;
        }
    }
    format!("{:06}", 100000 + (now_ts() as u64 % 900000))
}

/// PC 端发起配对：生成一次性 6 位码（5 分钟）+ 局域网地址 + 二维码矩阵。
pub fn pair_start(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut pv = load_pairs(root);
    let now = now_ts();
    let old_pairs = pv.get("pairs").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    let mut pairs: Vec<Json> = old_pairs
        .into_iter()
        .filter(|p| !p.get("used").and_then(|x| x.as_bool()).unwrap_or(false) && p.get("expires_at").and_then(|x| x.as_f64()).unwrap_or(0.0) > now)
        .collect();
    let code = gen_pair_code(&pairs);
    let mut p = Json::obj();
    p.set("code", Json::Str(code.clone()));
    p.set("created_at", Json::Num(now));
    p.set("expires_at", Json::Num(now + PAIR_TTL_S));
    p.set("used", Json::Bool(false));
    pairs.push(p);
    pv.set("pairs", Json::Arr(pairs));
    save_pairs(root, &pv)?;
    let ip = local_ip();
    let port = MOBILE_PORT.load(Ordering::SeqCst);
    let url = format!("http://{}:{}/m", ip, port);
    // 二维码内容：手机扫码直接进 /m 并带上配对码
    let qr_text = format!("{}?code={}", url, code);
    let qr = qr_json(&qr_text).unwrap_or(Json::Null);
    crate::audit::log(
        root,
        "device.pair.start",
        &[("code_issued", Json::Bool(true)), ("expires_in", Json::Num(PAIR_TTL_S))],
    );
    let mut o = Json::obj();
    o.set("code", Json::Str(code));
    o.set("expires_at", Json::Num(now + PAIR_TTL_S));
    o.set("ttl_s", Json::Num(PAIR_TTL_S));
    o.set("host", Json::Str(ip));
    o.set("port", Json::Num(port as f64));
    o.set("url", Json::Str(url));
    o.set("qr_text", Json::Str(qr_text));
    o.set("qr", qr);
    o.set("note", Json::Str("用手机扫码或在 /m 页面输入 6 位配对码；配对码 5 分钟内有效且只能用一次；仅局域网直连，无云中继".into()));
    Ok(o)
}

fn pair_attempt_check(pv: &mut Json) -> Result<(), ToolError> {
    let now = now_ts();
    let attempts: Vec<Json> = pv
        .get("attempts")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.as_f64().unwrap_or(0.0) > now - 60.0)
        .collect();
    if attempts.len() >= PAIR_MAX_ATTEMPTS_PER_MIN {
        pv.set("attempts", Json::Arr(attempts));
        return Err(err("rate_limited", "配对尝试过于频繁（每分钟最多 8 次），请稍后再试"));
    }
    let mut next = attempts;
    next.push(Json::Num(now));
    pv.set("attempts", Json::Arr(next));
    Ok(())
}

/// 手机 /m 提交配对码换设备 token（一次性码；限流；写设备表）。
pub fn pair_claim(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let code = arg(args, "code").trim().to_string();
    if code.is_empty() {
        return Err(err("usage", "请输入 6 位配对码"));
    }
    let mut pv = load_pairs(root);
    if let Err(e) = pair_attempt_check(&mut pv) {
        let _ = save_pairs(root, &pv);
        return Err(e);
    }
    let now = now_ts();
    let mut pairs = pv.get("pairs").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    let mut hit: Option<usize> = None;
    for (i, p) in pairs.iter().enumerate() {
        let ok = const_eq(s(p, "code"), &code)
            && !p.get("used").and_then(|x| x.as_bool()).unwrap_or(false)
            && p.get("expires_at").and_then(|x| x.as_f64()).unwrap_or(0.0) > now;
        if ok {
            hit = Some(i);
            break;
        }
    }
    let idx = match hit {
        Some(i) => i,
        None => {
            let _ = save_pairs(root, &pv);
            return Err(err("invalid_code", "配对码错误、已使用或已过期（5 分钟内有效，仅能用一次）"));
        }
    };
    pairs[idx].set("used", Json::Bool(true));
    pairs[idx].set("used_at", Json::Num(now));
    pv.set("pairs", Json::Arr(pairs));
    save_pairs(root, &pv)?;

    let token = rand_hex(48);
    let id = format!("dev_{}", rand_hex(8));
    let name_raw = arg(args, "device_name").trim();
    let name: String = if name_raw.is_empty() { "我的手机".to_string() } else { name_raw.chars().take(40).collect() };
    let mut d = Json::obj();
    d.set("id", Json::Str(id.clone()));
    d.set("name", Json::Str(name.clone()));
    d.set("token_hash", Json::Str(token_hash(&token)));
    d.set("created_at", Json::Num(now));
    d.set("last_seen_at", Json::Num(now));
    d.set("revoked", Json::Bool(false));
    d.set("from_ip", Json::Str(arg(args, "ip").to_string()));
    let mut devices = load_devices(root);
    devices.push(d);
    save_devices(root, &devices)?;
    crate::audit::log(
        root,
        "device.pair",
        &[
            ("device_id", Json::Str(id.clone())),
            ("name", Json::Str(name.clone())),
            ("from_ip", Json::Str(arg(args, "ip").to_string())),
        ],
    );
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("device_id", Json::Str(id));
    o.set("name", Json::Str(name));
    o.set("token", Json::Str(token));
    o.set("created_at", Json::Num(now));
    o.set("mobile_path", Json::Str("/m".into()));
    Ok(o)
}

/// 校验设备令牌：未配对 → unauthorized；已撤销 → revoked。
pub fn verify_token(root: &Path, token: &str) -> Result<Json, ToolError> {
    let token = token.trim();
    if token.is_empty() {
        return Err(err("unauthorized", "缺少设备令牌：请先在 PC 端扫码配对"));
    }
    let h = token_hash(token);
    let mut devices = load_devices(root);
    let mut found: Option<usize> = None;
    for (i, d) in devices.iter().enumerate() {
        if const_eq(s(d, "token_hash"), &h) {
            found = Some(i);
            break;
        }
    }
    let idx = found.ok_or_else(|| err("unauthorized", "未配对或令牌无效的设备：请先在 PC 端完成扫码配对"))?;
    if devices[idx].get("revoked").and_then(|x| x.as_bool()).unwrap_or(false) {
        return Err(err("revoked", "这台设备已被撤销：请在 PC 端重新配对"));
    }
    devices[idx].set("last_seen_at", Json::Num(now_ts()));
    let pubd = device_public(&devices[idx]);
    let _ = save_devices(root, &devices);
    Ok(pubd)
}

pub fn list_devices(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let devices: Vec<Json> = load_devices(root).iter().map(device_public).collect();
    let active = devices
        .iter()
        .filter(|d| d.get("revoked").and_then(|x| x.as_bool()) != Some(true))
        .count();
    let mut o = Json::obj();
    o.set("count", Json::Num(devices.len() as f64));
    o.set("active", Json::Num(active as f64));
    o.set("devices", Json::Arr(devices));
    o.set("mobile_url", Json::Str(mobile_base_url()));
    Ok(o)
}

pub fn revoke_device(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = arg(args, "id").trim().to_string();
    if id.is_empty() {
        return Err(err("usage", "缺少 id（设备 id，或 all 撤销全部）"));
    }
    let mut devices = load_devices(root);
    let now = now_ts();
    let mut n = 0usize;
    for d in devices.iter_mut() {
        let hit = id == "all" || s(d, "id") == id;
        if hit && d.get("revoked").and_then(|x| x.as_bool()) != Some(true) {
            d.set("revoked", Json::Bool(true));
            d.set("revoked_at", Json::Num(now));
            n += 1;
        }
    }
    if n == 0 {
        return Err(err("not_found", format!("没有可撤销的设备：{}", id)));
    }
    save_devices(root, &devices)?;
    crate::audit::log(
        root,
        "device.revoke",
        &[("target", Json::Str(id.clone())), ("count", Json::Num(n as f64))],
    );
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("revoked", Json::Num(n as f64));
    o.set("devices", Json::Arr(devices.iter().map(device_public).collect()));
    Ok(o)
}

/* ------------------------------ 卡片聚合与审批 ------------------------------ */

fn session_dir(root: &Path) -> PathBuf {
    yh_dir(root).join("sessions")
}

/// 聚合给手机端看的卡片：待答选项卡 / 观点卡待拍板 / 待决决定卡 / 挂起工具审批。
pub fn cards(root: &Path) -> Json {
    let mut out: Vec<Json> = Vec::new();

    // 1) 待答选项卡
    for card in crate::question::list(root, "", "pending", 20) {
        let mut c = Json::obj();
        c.set("kind", Json::Str("question".into()));
        c.set("id", card.get("id").cloned().unwrap_or(Json::Str(String::new())));
        c.set("title", Json::Str(s(&card, "question").to_string()));
        c.set("subtitle", Json::Str(format!("会话 {}", s(&card, "session"))));
        c.set("card", card);
        out.push(c);
    }

    // 2) 观点卡（语音纪要）待拍板
    if let Ok(list) = crate::voice::list(root, &HashMap::new()) {
        if let Some(items) = list.get("items").and_then(|x| x.as_arr()) {
            for it in items {
                let has_sum = it.get("has_summary").and_then(|x| x.as_bool()).unwrap_or(false);
                let has_choice = it.get("has_choice").and_then(|x| x.as_bool()).unwrap_or(false);
                if !has_sum || has_choice {
                    continue;
                }
                let id = s(it, "id").to_string();
                if let Ok(meta) = crate::voice::get(root, &{
                    let mut a = HashMap::new();
                    a.insert("id".to_string(), id.clone());
                    a
                }) {
                    if let Some(card) = meta.get("summary").cloned() {
                        if !card.is_null() {
                            let mut c = Json::obj();
                            c.set("kind", Json::Str("opinion".into()));
                            c.set("id", Json::Str(s(&card, "id").to_string()));
                            c.set("title", Json::Str(s(&card, "headline").to_string()));
                            c.set("subtitle", Json::Str("语音讨论观点卡".into()));
                            c.set("card", card);
                            out.push(c);
                        }
                    }
                }
            }
        }
    }

    // 3) 待决决定卡（团队/决定池；DB 不可用时跳过）
    let mut pa = HashMap::new();
    pa.insert("state".to_string(), "pending".to_string());
    pa.insert("limit".to_string(), "20".to_string());
    if let Ok(pool) = crate::team::decision::pool(root, &pa) {
        if let Some(cols) = pool.get("columns").and_then(|c| c.get("pending")).and_then(|x| x.as_arr()) {
            for card in cols {
                let id = card
                    .get("decision_id")
                    .or_else(|| card.get("id"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                let mut c = Json::obj();
                c.set("kind", Json::Str("decision".into()));
                c.set("id", Json::Str(id));
                c.set("title", Json::Str(s(card, "question").to_string()));
                c.set("subtitle", Json::Str("待决定".into()));
                c.set("card", card.clone());
                out.push(c);
            }
        }
    }

    // 4) 挂起工具审批（会话 state.pending.name 非空且不是 ask.user 选项卡）
    if let Ok(rd) = fs::read_dir(session_dir(root)) {
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        files.sort();
        for f in files {
            if f.extension().map(|e| !e.eq_ignore_ascii_case("json")).unwrap_or(true) {
                continue;
            }
            let v = match read_json(&f) {
                Some(v) => v,
                None => continue,
            };
            let pending = match v.get("pending") {
                Some(p) if !p.is_null() => p.clone(),
                _ => continue,
            };
            let name = s(&pending, "name").to_string();
            if name.is_empty() || name == "ask.user" || s(&pending, "kind") == "question" {
                continue;
            }
            let session = f.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
            let mut c = Json::obj();
            c.set("kind", Json::Str("tool".into()));
            c.set("id", Json::Str(session.clone()));
            c.set("title", Json::Str(format!("待批准工具：{}", name)));
            c.set("subtitle", Json::Str(format!("会话 {}", session)));
            let mut card = Json::obj();
            card.set("name", Json::Str(name));
            card.set("args", pending.get("args").cloned().unwrap_or(Json::obj()));
            card.set("reason", Json::Str(s(&pending, "reason").to_string()));
            card.set("safety", Json::Str(s(&pending, "safety").to_string()));
            card.set("session", Json::Str(session));
            c.set("card", card);
            out.push(c);
        }
    }

    let mut counts = Json::obj();
    let count_kind = |k: &str| out.iter().filter(|c| s(c, "kind") == k).count() as f64;
    counts.set("question", Json::Num(count_kind("question")));
    counts.set("opinion", Json::Num(count_kind("opinion")));
    counts.set("decision", Json::Num(count_kind("decision")));
    counts.set("tool", Json::Num(count_kind("tool")));
    counts.set("total", Json::Num(out.len() as f64));

    let mut o = Json::obj();
    o.set("generated_at", Json::Num(now_ts()));
    o.set("counts", counts);
    o.set("cards", Json::Arr(out));
    o
}

fn rate_check(root: &Path, key: &str) -> Result<(), ToolError> {
    let mut v = read_json(&rate_path(root)).unwrap_or_else(Json::obj);
    let now = now_ts();
    let mut hits: Vec<Json> = v
        .get(key)
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.as_f64().unwrap_or(0.0) > now - 60.0)
        .collect();
    if hits.len() >= RATE_MAX_PER_MIN {
        v.set(key, Json::Arr(hits));
        let _ = write_json(&rate_path(root), &v);
        return Err(err(
            "rate_limited",
            format!("操作过于频繁（每分钟最多 {} 次），已限流", RATE_MAX_PER_MIN),
        ));
    }
    hits.push(Json::Num(now));
    v.set(key, Json::Arr(hits));
    let _ = write_json(&rate_path(root), &v);
    Ok(())
}

fn payload_confirm(payload: &Json) -> bool {
    match payload.get("confirm") {
        Some(Json::Bool(b)) => *b,
        Some(Json::Num(n)) => *n != 0.0,
        Some(Json::Str(x)) => matches!(x.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        _ => false,
    }
}

/// 飞书交互卡片回调 / 手机 PWA / 一次性签名链接 共用的审批与决定入口。
/// 规则：二次确认必填；按来源+操作者限流；全部写审计；按 kind 路由到真实落盘实现。
pub fn decide_card(
    root: &Path,
    source: &str,
    actor_id: &str,
    actor_name: &str,
    payload: &Json,
) -> Result<Json, ToolError> {
    let kind = s(payload, "kind").trim().to_string();
    let id = s(payload, "id").trim().to_string();
    if kind.is_empty() || id.is_empty() {
        return Err(err("usage", "缺少 kind（question/opinion/decision/tool）或 id"));
    }
    if !payload_confirm(payload) {
        return Err(err(
            "confirm_required",
            "审批/决定需要二次确认：请求里必须带 confirm=true（手机端会先弹确认框）",
        ));
    }
    rate_check(root, &format!("{}:{}", source, actor_id))?;
    let who = format!("{}:{}", source, if actor_name.is_empty() { actor_id } else { actor_name });
    let option = s(payload, "option").trim().to_string();
    let free_text = s(payload, "free_text").trim().to_string();
    let result: Result<Json, ToolError> = match kind.as_str() {
        "question" => {
            let mut qp = Json::obj();
            let action = s(payload, "action").trim();
            qp.set("action", Json::Str(if action.is_empty() { "submit".into() } else { action.to_string() }));
            if let Some(sel) = payload.get("selected") {
                qp.set("selected", sel.clone());
            } else if let Some(sel) = payload.get("option") {
                qp.set("selected", sel.clone());
            }
            qp.set("free_text", Json::Str(free_text.clone()));
            qp.set("by", Json::Str(who.clone()));
            crate::question::resolve(root, &id, &qp)
        }
        "opinion" => {
            let vid = id.strip_prefix("voice-").unwrap_or(&id).to_string();
            let mut a = HashMap::new();
            a.insert("id".to_string(), vid);
            let opt = if !option.is_empty() {
                option.clone()
            } else {
                match payload.get("selected") {
                    Some(Json::Str(x)) => x.trim_matches(|c| c == '[' || c == ']' || c == '"').to_string(),
                    Some(Json::Arr(arr)) => arr.first().and_then(|x| x.as_str()).unwrap_or("").to_string(),
                    _ => String::new(),
                }
            };
            if opt.is_empty() {
                return Err(err("usage", "缺少 option（观点卡选项 id）"));
            }
            a.insert("option".to_string(), opt);
            a.insert("free_text".to_string(), free_text.clone());
            a.insert("by".to_string(), who.clone());
            crate::voice::choose(root, &a)
        }
        "decision" => {
            if option.is_empty() {
                return Err(err("usage", "缺少 option（决定卡选项 id）"));
            }
            let mut a = HashMap::new();
            a.insert("decision".to_string(), id.clone());
            a.insert("option".to_string(), option.clone());
            a.insert("note".to_string(), format!("{} {}", who, free_text).trim().to_string());
            crate::team::decision::decide(root, &a)
        }
        "tool" => {
            let session = id.clone();
            let sf = session_dir(root).join(format!("{}.json", session.replace(['/', '\\', '.'], "_")));
            let st = read_json(&sf).ok_or_else(|| err("not_found", format!("没有会话 {}", session)))?;
            let pending = st.get("pending").cloned().unwrap_or(Json::Null);
            if pending.is_null() || s(&pending, "name").is_empty() || s(&pending, "kind") == "question" {
                return Err(err("not_found", "这个会话没有待批准的工具调用（可能已处理）"));
            }
            let action = s(payload, "action").trim();
            let mut a = HashMap::new();
            a.insert("session".to_string(), session.clone());
            if action == "deny" || action == "reject" {
                a.insert("deny".to_string(), "1".to_string());
            } else {
                a.insert("approve".to_string(), "1".to_string());
            }
            crate::agent::agent_run(root, &a)
        }
        other => Err(err("usage", format!("未知卡片类型 {}", other))),
    };
    let ok = result.is_ok();
    crate::audit::log(
        root,
        "mobile.decide",
        &[
            ("source", Json::Str(source.to_string())),
            ("actor", Json::Str(actor_id.to_string())),
            ("kind", Json::Str(kind.clone())),
            ("card", Json::Str(id.clone())),
            ("option", Json::Str(option.clone())),
            ("ok", Json::Bool(ok)),
        ],
    );
    let data = result?;
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("kind", Json::Str(kind));
    o.set("id", Json::Str(id));
    o.set("via", Json::Str(who));
    o.set("result", data);
    Ok(o)
}

/* ------------------------------ 一次性签名链接 & 文本降级 ------------------------------ */

pub fn signed_link(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let kind = arg(args, "kind").trim().to_string();
    let id = arg(args, "id").trim().to_string();
    if kind.is_empty() || id.is_empty() {
        return Err(err("usage", "缺少 kind / id"));
    }
    let ttl = arg(args, "ttl_s").trim().parse::<f64>().unwrap_or(900.0).clamp(60.0, 3600.0);
    let mut lv = read_json(&links_path(root)).unwrap_or_else(|| {
        let mut o = Json::obj();
        o.set("links", Json::Arr(Vec::new()));
        o
    });
    let now = now_ts();
    let mut links: Vec<Json> = lv
        .get("links")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l.get("expires_at").and_then(|x| x.as_f64()).unwrap_or(0.0) > now && !l.get("used").and_then(|x| x.as_bool()).unwrap_or(false))
        .collect();
    let token = rand_hex(32);
    let mut l = Json::obj();
    l.set("token", Json::Str(token.clone()));
    l.set("kind", Json::Str(kind.clone()));
    l.set("id", Json::Str(id.clone()));
    l.set("created_at", Json::Num(now));
    l.set("expires_at", Json::Num(now + ttl));
    l.set("used", Json::Bool(false));
    links.push(l);
    lv.set("links", Json::Arr(links));
    write_json(&links_path(root), &lv)?;
    let url = format!("{}?link={}", mobile_base_url(), token);
    let mut o = Json::obj();
    o.set("token", Json::Str(token));
    o.set("kind", Json::Str(kind));
    o.set("id", Json::Str(id));
    o.set("url", Json::Str(url));
    o.set("expires_at", Json::Num(now + ttl));
    o.set("note", Json::Str("一次性签名链接：只能用于这一张卡的一次审批/决定，过期或使用后失效".into()));
    Ok(o)
}

fn find_link_index(links: &[Json], token: &str, now: f64) -> Result<usize, ToolError> {
    let mut stale = false;
    for (i, l) in links.iter().enumerate() {
        if const_eq(s(l, "token"), token) {
            if l.get("used").and_then(|x| x.as_bool()).unwrap_or(false) {
                return Err(err("link_used", "这条签名链接已使用过（一次性）"));
            }
            if l.get("expires_at").and_then(|x| x.as_f64()).unwrap_or(0.0) <= now {
                stale = true;
            } else {
                return Ok(i);
            }
        }
    }
    if stale {
        Err(err("link_expired", "这条签名链接已过期，请在 PC 端重新生成"))
    } else {
        Err(err("link_invalid", "签名链接无效"))
    }
}

pub fn redeem_link(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let token = arg(args, "token").trim().to_string();
    let lv = read_json(&links_path(root)).ok_or_else(|| err("link_invalid", "签名链接无效"))?;
    let links = lv.get("links").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    let idx = find_link_index(&links, &token, now_ts())?;
    let l = &links[idx];
    let kind = s(l, "kind").to_string();
    let id = s(l, "id").to_string();
    let card = card_payload(root, &kind, &id);
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("kind", Json::Str(kind));
    o.set("id", Json::Str(id));
    o.set("card", card);
    o.set("expires_at", l.get("expires_at").cloned().unwrap_or(Json::Null));
    Ok(o)
}

pub fn decide_by_link(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let token = arg(args, "link").trim().to_string();
    let mut lv = read_json(&links_path(root)).ok_or_else(|| err("link_invalid", "签名链接无效"))?;
    let mut links = lv.get("links").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    let idx = find_link_index(&links, &token, now_ts())?;
    let kind = s(&links[idx], "kind").to_string();
    let id = s(&links[idx], "id").to_string();
    let mut payload = Json::obj();
    payload.set("kind", Json::Str(kind));
    payload.set("id", Json::Str(id));
    for k in ["option", "selected", "free_text", "action", "confirm"] {
        if let Some(v) = args.get(k) {
            let val = match k {
                "confirm" => Json::Bool(matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes")),
                "selected" => match json::parse(v.trim()) {
                    Ok(arr @ Json::Arr(_)) => arr,
                    _ => Json::Str(v.clone()),
                },
                _ => Json::Str(v.clone()),
            };
            payload.set(k, val);
        }
    }
    let res = decide_card(root, "link", &format!("link:{}", &token[..8.min(token.len())]), "一次性链接", &payload)?;
    links[idx].set("used", Json::Bool(true));
    links[idx].set("used_at", Json::Num(now_ts()));
    lv.set("links", Json::Arr(links));
    let _ = write_json(&links_path(root), &lv);
    Ok(res)
}

/// 取一张卡的展示载荷（用于签名链接落地页 / 文本摘要）。
pub fn card_payload(root: &Path, kind: &str, id: &str) -> Json {
    match kind {
        "question" => crate::question::get_live(root, id).unwrap_or(Json::Null),
        "opinion" => {
            let vid = id.strip_prefix("voice-").unwrap_or(id);
            let mut a = HashMap::new();
            a.insert("id".to_string(), vid.to_string());
            crate::voice::get(root, &a)
                .ok()
                .and_then(|m| m.get("summary").cloned())
                .unwrap_or(Json::Null)
        }
        "decision" => {
            let mut a = HashMap::new();
            a.insert("limit".to_string(), "200".to_string());
            crate::team::decision::pool(root, &a)
                .ok()
                .and_then(|p| {
                    let cols = p.get("columns")?;
                    for k in ["pending", "decided", "auto", "revoked"] {
                        if let Some(arr) = cols.get(k).and_then(|x| x.as_arr()) {
                            for c in arr {
                                let cid = c.get("decision_id").or_else(|| c.get("id")).and_then(|x| x.as_str()).unwrap_or("");
                                if cid == id {
                                    return Some(c.clone());
                                }
                            }
                        }
                    }
                    None
                })
                .unwrap_or(Json::Null)
        }
        "tool" => read_json(&session_dir(root).join(format!("{}.json", id.replace(['/', '\\', '.'], "_"))))
            .and_then(|v| v.get("pending").cloned())
            .unwrap_or(Json::Null),
        _ => Json::Null,
    }
}

/// IM 降级协议：把一张卡编成「文本 + 深链」（一次性签名链接；生成失败退回普通 /m 地址）。
pub fn card_text(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let kind = arg(args, "kind").trim().to_string();
    let id = arg(args, "id").trim().to_string();
    let mut lines: Vec<String> = vec!["【玉衡】需要你拍板".into()];
    let mut link_url = mobile_base_url();
    if !kind.is_empty() && !id.is_empty() {
        if let Ok(l) = signed_link(
            root,
            &{
                let mut a = HashMap::new();
                a.insert("kind".to_string(), kind.clone());
                a.insert("id".to_string(), id.clone());
                if !arg(args, "ttl_s").is_empty() {
                    a.insert("ttl_s".to_string(), arg(args, "ttl_s").to_string());
                }
                a
            },
        ) {
            if let Some(u) = l.get("url").and_then(|x| x.as_str()) {
                link_url = u.to_string();
            }
        }
        let card = card_payload(root, &kind, &id);
        let title = if kind == "question" {
            s(&card, "question").to_string()
        } else if kind == "opinion" {
            s(&card, "headline").to_string()
        } else if kind == "decision" {
            s(&card, "question").to_string()
        } else if kind == "tool" {
            format!("待批准工具：{}", s(&card, "name"))
        } else {
            String::new()
        };
        if !title.is_empty() {
            lines.push(format!("{}：{}", match kind.as_str() {
                "question" => "问题",
                "opinion" => "观点",
                "decision" => "决定",
                _ => "审批",
            }, title));
        }
        if let Some(opts) = card.get("options").and_then(|x| x.as_arr()) {
            for (i, o) in opts.iter().enumerate().take(4) {
                let label = s(o, "label");
                let desc = if !s(o, "opinion").is_empty() { s(o, "opinion") } else { s(o, "desc") };
                lines.push(format!("{}. {}{}", i + 1, if label.is_empty() { s(o, "id") } else { label }, if desc.is_empty() { String::new() } else { format!("（{}）", desc) }));
            }
        }
        if kind == "tool" {
            lines.push(format!("工具：{}", s(&card, "name")));
            lines.push("可批准 / 拒绝（手机上需二次确认）".into());
        }
    } else {
        let body = arg(args, "body").trim();
        if !body.is_empty() {
            lines.push(body.to_string());
        }
        let title = arg(args, "title").trim();
        if !title.is_empty() {
            lines.insert(0, format!("【玉衡】{}", title));
        }
    }
    lines.push(format!("打开处理：{}", link_url));
    lines.push(format!("（或手机访问 {}）", mobile_base_url()));
    let text = lines.join("\n");
    let mut o = Json::obj();
    o.set("text", Json::Str(text));
    o.set("url", Json::Str(link_url));
    o.set("mobile_url", Json::Str(mobile_base_url()));
    Ok(o)
}

/* ------------------------------ LAN HTTP 监听（只暴露 /m 页面与 /m/api 下接口） ------------------------------ */

fn read_req(stream: &mut TcpStream) -> Option<(String, String, String, HashMap<String, String>)> {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end;
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            head_end = pos + 4;
            break;
        }
        if buf.len() > (1 << 20) {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let mut content_len = 0usize;
    let mut headers: HashMap<String, String> = HashMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            if key == "content-length" {
                content_len = v.trim().parse().unwrap_or(0);
            }
            headers.insert(key, v.trim().to_string());
        }
    }
    let mut body: Vec<u8> = buf[head_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    if body.len() > content_len {
        body.truncate(content_len);
    }
    // 手机上传音频走 /m/api/* 的 JSON base64，限制 32MB
    if body.len() > 32 * 1024 * 1024 {
        return None;
    }
    Some((method, target, String::from_utf8_lossy(&body).to_string(), headers))
}

fn mime_of(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()) {
        Some(ref e) if e == "html" => "text/html; charset=utf-8",
        Some(ref e) if e == "js" => "application/javascript; charset=utf-8",
        Some(ref e) if e == "css" => "text/css; charset=utf-8",
        Some(ref e) if e == "json" || e == "webmanifest" => "application/manifest+json; charset=utf-8",
        Some(ref e) if e == "svg" => "image/svg+xml",
        Some(ref e) if e == "png" => "image/png",
        _ => "application/octet-stream",
    }
}

fn respond_raw(stream: &mut TcpStream, code: u16, ctype: &str, body: &[u8]) {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        429 => "Too Many Requests",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        code,
        reason,
        ctype,
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn respond_m(stream: &mut TcpStream, code: u16, body: &Json) {
    respond_raw(stream, code, "application/json; charset=utf-8", body.to_compact().as_bytes());
}

fn api_err(code: &str, msg: &str) -> Json {
    let mut o = Json::obj();
    o.set("ok", Json::Bool(false));
    let mut e = Json::obj();
    e.set("code", Json::Str(code.to_string()));
    e.set("message", Json::Str(msg.to_string()));
    o.set("error", e);
    o
}

fn api_ok(data: Json) -> Json {
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("data", data);
    o
}

fn tool_code_status(code: &str) -> u16 {
    match code {
        "unauthorized" | "revoked" | "link_invalid" | "link_used" | "link_expired" => 401,
        "rate_limited" => 429,
        "not_found" => 404,
        _ => 400,
    }
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let dec = |s: &str| -> String {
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
                out.push(if b[i] == b'+' { b' ' } else { b[i] });
                i += 1;
            }
            String::from_utf8_lossy(&out).to_string()
        };
        map.insert(dec(k), dec(v));
    }
    map
}

fn token_of(headers: &HashMap<String, String>, params: &HashMap<String, String>) -> String {
    headers
        .get("x-device-token")
        .cloned()
        .or_else(|| params.get("token").cloned())
        .unwrap_or_default()
}

fn handle_lan(mut stream: TcpStream, root: &Path, server_root: &Path) {
    let (method, target, body, headers) = match read_req(&mut stream) {
        Some(x) => x,
        None => return,
    };
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target.as_str(), ""),
    };
    let params = parse_query(query);

    // 静态页面（只允许 ui/app/m 下的白名单文件）
    if method == "GET" || method == "HEAD" {
        let rel = match path {
            "/" | "/m" | "/m/" | "/m/index.html" => Some("index.html"),
            "/m/manifest.webmanifest" => Some("manifest.webmanifest"),
            "/m/sw.js" => Some("sw.js"),
            "/m/icon.svg" => Some("icon.svg"),
            _ => None,
        };
        if let Some(name) = rel {
            let file = server_root.join("ui").join("app").join("m").join(name);
            match fs::read(&file) {
                Ok(bytes) => {
                    respond_raw(&mut stream, 200, mime_of(&file), &bytes);
                }
                Err(_) => {
                    let mut o = Json::obj();
                    o.set("ok", Json::Bool(false));
                    o.set("message", Json::Str("手机端页面尚未安装（ui/app/m/index.html）".into()));
                    respond_m(&mut stream, 404, &o);
                }
            }
            return;
        }
    }

    if path == "/m/api/ping" {
        let mut o = api_ok({
            let mut d = Json::obj();
            d.set("service", Json::Str("yuheng-mobile".into()));
            d.set("standalone", Json::Bool(true));
            d
        });
        o.set("ok", Json::Bool(true));
        respond_m(&mut stream, 200, &o);
        return;
    }

    if method == "POST" && path == "/m/api/pair" {
        let v = json::parse(body.trim()).unwrap_or(Json::obj());
        let mut a = HashMap::new();
        a.insert("code".to_string(), s(&v, "code").trim().to_string());
        a.insert("device_name".to_string(), s(&v, "device_name").trim().to_string());
        a.insert("ip".to_string(), s(&v, "ip").to_string());
        match pair_claim(root, &a) {
            Ok(d) => {
                let mut o = Json::obj();
                o.set("ok", Json::Bool(true));
                o.set("data", d);
                respond_m(&mut stream, 200, &o)
            }
            Err(e) => {
                let code = tool_code_status(e.code);
                respond_m(&mut stream, code, &api_err(e.code, &e.message))
            }
        }
        return;
    }

    if method == "POST" && path == "/m/api/link/redeem" {
        let v = json::parse(body.trim()).unwrap_or(Json::obj());
        let mut a = HashMap::new();
        a.insert("token".to_string(), s(&v, "token").trim().to_string());
        match redeem_link(root, &a) {
            Ok(d) => {
                let mut o = Json::obj();
                o.set("ok", Json::Bool(true));
                o.set("data", d);
                respond_m(&mut stream, 200, &o)
            }
            Err(e) => respond_m(&mut stream, tool_code_status(e.code), &api_err(e.code, &e.message)),
        }
        return;
    }

    if method == "POST" && path == "/m/api/link/decide" {
        let v = json::parse(body.trim()).unwrap_or(Json::obj());
        let mut a = HashMap::new();
        a.insert("link".to_string(), s(&v, "link").trim().to_string());
        for k in ["option", "free_text", "action"] {
            if let Some(x) = v.get(k).and_then(|x| x.as_str()) {
                a.insert(k.to_string(), x.to_string());
            }
        }
        if let Some(sel) = v.get("selected") {
            a.insert("selected".to_string(), sel.to_compact());
        }
        if v.get("confirm").and_then(|x| x.as_bool()).unwrap_or(false) {
            a.insert("confirm".to_string(), "true".into());
        }
        match decide_by_link(root, &a) {
            Ok(d) => {
                let mut o = Json::obj();
                o.set("ok", Json::Bool(true));
                o.set("data", d);
                respond_m(&mut stream, 200, &o)
            }
            Err(e) => respond_m(&mut stream, tool_code_status(e.code), &api_err(e.code, &e.message)),
        }
        return;
    }

    // —— 以下接口一律要求设备令牌
    let token = token_of(&headers, &params);
    if method == "GET" && path == "/m/api/cards" {
        match verify_token(root, &token) {
            Ok(_dev) => {
                let mut o = Json::obj();
                o.set("ok", Json::Bool(true));
                o.set("data", cards(root));
                respond_m(&mut stream, 200, &o)
            }
            Err(e) => respond_m(&mut stream, tool_code_status(e.code), &api_err(e.code, &e.message)),
        }
        return;
    }
    if method == "POST" && path == "/m/api/decide" {
        let dev = match verify_token(root, &token) {
            Ok(d) => d,
            Err(e) => {
                respond_m(&mut stream, tool_code_status(e.code), &api_err(e.code, &e.message));
                return;
            }
        };
        let v = json::parse(body.trim()).unwrap_or(Json::obj());
        let did = s(&dev, "id").to_string();
        let dname = s(&dev, "name").to_string();
        match decide_card(root, "pwa", &did, &dname, &v) {
            Ok(d) => {
                let mut o = Json::obj();
                o.set("ok", Json::Bool(true));
                o.set("data", d);
                respond_m(&mut stream, 200, &o)
            }
            Err(e) => respond_m(&mut stream, tool_code_status(e.code), &api_err(e.code, &e.message)),
        }
        return;
    }
    respond_m(&mut stream, 404, &api_err("not_found", "手机端只开放 /m 页面与 /m/api/*"));
}

/// 启动局域网手机端监听（独立端口；只暴露 /m 与 /m/api/*；默认无云中继）。
pub fn serve_lan(root: PathBuf, server_root: PathBuf, port: u16) -> Result<(), String> {
    MOBILE_PORT.store(port, Ordering::SeqCst);
    let listener = TcpListener::bind(("0.0.0.0", port))
        .map_err(|e| format!("手机端端口 {} 绑定失败: {}", port, e))?;
    println!("手机端 /m（局域网直连，无云中继）: http://{}:{}/m", local_ip(), port);
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let r = root.clone();
                let sr = server_root.clone();
                std::thread::spawn(move || {
                    handle_lan(s, &r, &sr);
                });
            }
            Err(e) => eprintln!("[mobile] 连接失败: {}", e),
        }
    }
    Ok(())
}

/* ------------------------------ 工具入口 ------------------------------ */

pub fn tool_pair_start(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    pair_start(root, args)
}

pub fn tool_devices(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    list_devices(root, args)
}

pub fn tool_revoke(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    revoke_device(root, args)
}

pub fn tool_cards(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    Ok(cards(root))
}

pub fn tool_signed_link(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    signed_link(root, args)
}

pub fn tool_card_text(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    card_text(root, args)
}

pub fn tool_decide(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut payload = Json::obj();
    for k in ["kind", "id", "option", "free_text", "action", "selected"] {
        if let Some(v) = args.get(k) {
            payload.set(k, Json::Str(v.clone()));
        }
    }
    payload.set("confirm", Json::Bool(flag(args, "confirm")));
    let source = if arg(args, "source").is_empty() { "cli" } else { arg(args, "source") };
    decide_card(root, source, "owner", "owner", &payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yuheng-mobile-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn qr_matrix_structure() {
        let text = "http://192.168.1.5:7421/m?code=123456";
        let (ver, m) = qr_encode_matrix(text).unwrap();
        let size = 17 + 4 * ver;
        assert_eq!(m.len(), size);
        assert!(m.iter().all(|r| r.len() == size));
        // 三个定位图形中心点为暗（(3,3) 等）
        for &(r, c) in &[(3usize, 3usize), (3, size - 4), (size - 4, 3)] {
            assert_eq!(m[r][c], 1, "finder center ({},{})", r, c);
        }
        // 定位图形外圈必须是暗：角点 (0,0)
        assert_eq!(m[0][0], 1);
        // 固定暗模块 (size-8, 8)
        assert_eq!(m[size - 8][8], 1);
        // 太长的内容报错
        assert!(qr_encode_matrix(&"x".repeat(120)).is_err());
        let j = qr_json(text).unwrap();
        assert_eq!(j.get("size").and_then(|x| x.as_f64()), Some(size as f64));
        assert_eq!(j.get("modules").and_then(|x| x.as_arr()).map(|a| a.len()), Some(size));
    }

    #[test]
    fn pair_claim_one_time_and_revoke() {
        let root = tmp("pair");
        let st = pair_start(&root, &HashMap::new()).unwrap();
        let code = st.get("code").and_then(|x| x.as_str()).unwrap().to_string();
        assert_eq!(code.len(), 6);
        assert!(st.get("qr").map(|q| !q.is_null()).unwrap_or(false));
        // 错码被拒
        let bad = pair_claim(&root, &{
            let mut a = HashMap::new();
            a.insert("code".to_string(), "000000".to_string());
            a
        })
        .unwrap_err();
        assert_eq!(bad.code, "invalid_code");
        // 正确的码 → 发设备 token
        let mut a = HashMap::new();
        a.insert("code".to_string(), code.clone());
        a.insert("device_name".to_string(), "测试手机".to_string());
        let claimed = pair_claim(&root, &a).unwrap();
        let token = claimed.get("token").and_then(|x| x.as_str()).unwrap().to_string();
        assert_eq!(token.len(), 48);
        // 一次性码不能再用
        assert_eq!(pair_claim(&root, &a).unwrap_err().code, "invalid_code");
        // 令牌校验
        let dev = verify_token(&root, &token).unwrap();
        let did = dev.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        // 未配对 token 被拒
        assert_eq!(verify_token(&root, "nope").unwrap_err().code, "unauthorized");
        // 撤销后立即失效
        let mut ra = HashMap::new();
        ra.insert("id".to_string(), did);
        let rv = revoke_device(&root, &ra).unwrap();
        assert_eq!(rv.get("revoked").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(verify_token(&root, &token).unwrap_err().code, "revoked");
        let _ = fs::remove_dir_all(&root);
    }

    fn make_question(root: &Path) -> String {
        let mut a = HashMap::new();
        a.insert("question".to_string(), "要执行吗？".to_string());
        a.insert("options".to_string(), r#"[{"id":"yes","label":"执行","recommended":true},{"id":"no","label":"不做"}]"#.to_string());
        a.insert("timeout_s".to_string(), "0".to_string());
        let card = crate::question::create(root, "main", "call_1", &a).unwrap();
        card.get("id").and_then(|x| x.as_str()).unwrap().to_string()
    }

    #[test]
    fn cards_and_decide_with_confirm_and_rate_limit() {
        let root = tmp("decide");
        let qid = make_question(&root);
        let c = cards(&root);
        assert_eq!(c.get("counts").and_then(|x| x.get("question")).and_then(|x| x.as_f64()), Some(1.0));
        // 没带 confirm → 拒绝（二次确认）
        let payload = json::parse(&format!(r#"{{"kind":"question","id":"{}","selected":["yes"]}}"#, qid)).unwrap();
        let e = decide_card(&root, "pwa", "dev1", "手机", &payload).unwrap_err();
        assert_eq!(e.code, "confirm_required");
        // 带 confirm → 核销
        let payload_ok = json::parse(&format!(r#"{{"kind":"question","id":"{}","selected":["yes"],"confirm":true}}"#, qid)).unwrap();
        let r = decide_card(&root, "pwa", "dev1", "手机", &payload_ok).unwrap();
        assert_eq!(r.get("ok").and_then(|x| x.as_bool()), Some(true));
        let after = crate::question::load(&root, &qid).unwrap();
        assert_eq!(after.get("status").and_then(|x| x.as_str()), Some("answered"));
        // 审计里有 mobile.decide
        let aud = crate::audit::read(&root, 20, Some("mobile.decide"));
        assert!(aud.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0) >= 1.0);
        // 限流：同一来源+设备一分钟内超过 12 次被拒
        let mut limited = false;
        for _ in 0..20 {
            let e = decide_card(&root, "pwa", "dev_rate", "手机", &payload_ok);
            if let Err(err) = e {
                if err.code == "rate_limited" {
                    limited = true;
                    break;
                }
            }
        }
        assert!(limited, "应触发每分钟限流");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn signed_link_once_and_text_fallback() {
        let root = tmp("link");
        let qid = make_question(&root);
        let mut la = HashMap::new();
        la.insert("kind".to_string(), "question".to_string());
        la.insert("id".to_string(), qid.clone());
        let l = signed_link(&root, &la).unwrap();
        let token = l.get("token").and_then(|x| x.as_str()).unwrap().to_string();
        // 兑换查看
        let mut ra = HashMap::new();
        ra.insert("token".to_string(), token.clone());
        let red = redeem_link(&root, &ra).unwrap();
        assert_eq!(red.get("kind").and_then(|x| x.as_str()), Some("question"));
        assert_eq!(red.get("card").and_then(|c| c.get("id")).and_then(|x| x.as_str()), Some(qid.as_str()));
        // 未确认不能决定
        let mut da = HashMap::new();
        da.insert("link".to_string(), token.clone());
        da.insert("selected".to_string(), r#"["yes"]"#.to_string());
        assert_eq!(decide_by_link(&root, &da).unwrap_err().code, "confirm_required");
        // 确认后决定成功，链接作废
        da.insert("confirm".to_string(), "true".to_string());
        let done = decide_by_link(&root, &da).unwrap();
        assert_eq!(done.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(decide_by_link(&root, &da).unwrap_err().code, "link_used");
        // 文本降级：包含选项与深链
        let mut ta = HashMap::new();
        ta.insert("kind".to_string(), "question".to_string());
        ta.insert("id".to_string(), qid);
        let txt = card_text(&root, &ta).unwrap();
        let t = txt.get("text").and_then(|x| x.as_str()).unwrap();
        assert!(t.contains("【玉衡】"));
        assert!(t.contains("执行"));
        assert!(t.contains("/m"));
        let _ = fs::remove_dir_all(&root);
    }
}
