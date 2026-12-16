//! 插件管理（PC-20）：列表 / 安装 zip / 启停 / 卸载 / 更新 / 健康 / 日志。
//!
//! 配套：
//! - manifest 校验与沙箱策略在 `plugin.rs`（`yuheng/plugin@1`，兼容旧 `yuheng/plugin@1`）；
//! - 安装目录 `<root>/.yuheng/plugins/<id>/`，停用标记为目录内 `.disabled`；
//! - 每次增删启停都 `registry::reload(root)`，`/tools` 立刻反映最新工具表；
//! - zip 解压零依赖：自写 ZIP 中央目录读取 + RFC1951 inflate（支持 stored / deflate）。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::plugin::{self, Manifest};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now_s() -> f64 {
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

/* ------------------------------ 零依赖 inflate（RFC 1951） ------------------------------ */

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_cnt: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }
    fn bit(&mut self) -> Result<u32, String> {
        if self.bit_cnt == 0 {
            if self.pos >= self.data.len() {
                return Err("deflate 数据提前结束".into());
            }
            self.bit_buf = self.data[self.pos] as u32;
            self.pos += 1;
            self.bit_cnt = 8;
        }
        let b = self.bit_buf & 1;
        self.bit_buf >>= 1;
        self.bit_cnt -= 1;
        Ok(b)
    }
    fn bits(&mut self, n: u32) -> Result<u32, String> {
        let mut v = 0u32;
        for i in 0..n {
            v |= self.bit()? << i;
        }
        Ok(v)
    }
    fn align(&mut self) {
        self.bit_cnt = 0;
        self.bit_buf = 0;
    }
    fn u16le(&mut self) -> Result<u16, String> {
        if self.pos + 2 > self.data.len() {
            return Err("deflate stored 块截断".into());
        }
        let v = self.data[self.pos] as u16 | ((self.data[self.pos + 1] as u16) << 8);
        self.pos += 2;
        Ok(v)
    }
}

struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    fn build(lengths: &[u16]) -> Result<Huffman, String> {
        let mut count = [0u16; 16];
        for &l in lengths {
            if l as usize > 15 {
                return Err("huffman 码长非法".into());
            }
            count[l as usize] += 1;
        }
        let mut left: i32 = 1;
        for len in 1..16 {
            left <<= 1;
            left -= count[len] as i32;
            if left < 0 {
                return Err("huffman 码表过订阅".into());
            }
        }
        let mut offs = [0u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + count[len];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                let idx = offs[l as usize] as usize;
                if idx >= symbol.len() {
                    return Err("huffman 符号表越界".into());
                }
                symbol[idx] = sym as u16;
                offs[l as usize] += 1;
            }
        }
        Ok(Huffman { count, symbol })
    }

    fn decode(&self, br: &mut BitReader) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..16 {
            code |= br.bit()? as i32;
            let count = self.count[len] as i32;
            if code - count < first {
                let at = (index + (code - first)) as usize;
                return self
                    .symbol
                    .get(at)
                    .copied()
                    .ok_or_else(|| "huffman 解码越界".to_string());
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err("huffman 码字非法".into())
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// 解压原始 deflate 流（不带头部与 Adler32）；输出超过 `max_out` 即报错（防 zip 炸弹）。
pub fn inflate_raw(data: &[u8], max_out: usize) -> Result<Vec<u8>, String> {
    let mut br = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = br.bits(1)?;
        let ty = br.bits(2)?;
        if ty == 0 {
            br.align();
            let len = br.u16le()?;
            let nlen = br.u16le()?;
            if len != !nlen {
                return Err("stored 块长度校验失败".into());
            }
            let n = len as usize;
            if br.pos + n > br.data.len() {
                return Err("stored 块数据截断".into());
            }
            if out.len() + n > max_out {
                return Err("解压输出超过上限".into());
            }
            out.extend_from_slice(&br.data[br.pos..br.pos + n]);
            br.pos += n;
        } else if ty == 1 || ty == 2 {
            let (lit, dist): (Huffman, Huffman) = if ty == 1 {
                let mut lens = vec![0u16; 288];
                for (i, l) in lens.iter_mut().enumerate() {
                    *l = match i {
                        0..=143 => 8,
                        144..=255 => 9,
                        256..=279 => 7,
                        _ => 8,
                    };
                }
                let lit = Huffman::build(&lens)?;
                let dist = Huffman::build(&[5u16; 30])?;
                (lit, dist)
            } else {
                let hlit = br.bits(5)? as usize + 257;
                let hdist = br.bits(5)? as usize + 1;
                let hclen = br.bits(4)? as usize + 4;
                let mut cl_lens = vec![0u16; 19];
                for i in 0..hclen {
                    cl_lens[CL_ORDER[i]] = br.bits(3)? as u16;
                }
                let cl_huff = Huffman::build(&cl_lens)?;
                let mut lens: Vec<u16> = Vec::with_capacity(hlit + hdist);
                while lens.len() < hlit + hdist {
                    let sym = cl_huff.decode(&mut br)?;
                    match sym {
                        0..=15 => lens.push(sym),
                        16 => {
                            let rep = br.bits(2)? as usize + 3;
                            let prev = *lens.last().ok_or("码长重复无前值")?;
                            for _ in 0..rep {
                                lens.push(prev);
                            }
                        }
                        17 => {
                            let rep = br.bits(3)? as usize + 3;
                            for _ in 0..rep {
                                lens.push(0);
                            }
                        }
                        18 => {
                            let rep = br.bits(7)? as usize + 11;
                            for _ in 0..rep {
                                lens.push(0);
                            }
                        }
                        _ => return Err("非法码长符号".into()),
                    }
                }
                if lens.len() != hlit + hdist {
                    return Err("动态码长展开长度不符".into());
                }
                let lit = Huffman::build(&lens[..hlit])?;
                let dist = Huffman::build(&lens[hlit..])?;
                (lit, dist)
            };
            loop {
                let sym = lit.decode(&mut br)?;
                if sym < 256 {
                    if out.len() + 1 > max_out {
                        return Err("解压输出超过上限".into());
                    }
                    out.push(sym as u8);
                } else if sym == 256 {
                    break;
                } else {
                    let li = (sym - 257) as usize;
                    if li >= LEN_BASE.len() {
                        return Err("非法长度码".into());
                    }
                    let len = LEN_BASE[li] as usize + br.bits(LEN_EXTRA[li] as u32)? as usize;
                    let di = dist.decode(&mut br)? as usize;
                    if di >= DIST_BASE.len() {
                        return Err("非法距离码".into());
                    }
                    let d = DIST_BASE[di] as usize + br.bits(DIST_EXTRA[di] as u32)? as usize;
                    if d == 0 || d > out.len() {
                        return Err("距离码越界".into());
                    }
                    if out.len() + len > max_out {
                        return Err("解压输出超过上限".into());
                    }
                    for _ in 0..len {
                        let b = out[out.len() - d];
                        out.push(b);
                    }
                }
            }
        } else {
            return Err("未知的 deflate 块类型".into());
        }
        if last == 1 {
            break;
        }
    }
    Ok(out)
}

/* ------------------------------ 零依赖 unzip ------------------------------ */

fn u16_le(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2)
        .map(|s| s[0] as u16 | ((s[1] as u16) << 8))
}
fn u32_le(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

const MAX_ZIP_TOTAL: usize = 64 * 1024 * 1024;
const MAX_ZIP_ENTRY: usize = 32 * 1024 * 1024;
const MAX_ZIP_FILES: usize = 200;

/// 解析 zip 并返回 `(规范化路径, 内容)`；目录项跳过。
pub fn unzip(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if data.len() < 22 {
        return Err("zip 文件太短".into());
    }
    // 从尾部找 EOCD（0x06054b50）
    let mut eocd = None;
    let start = data.len().saturating_sub(65557);
    let mut i = data.len() - 22;
    loop {
        if &data[i..i + 4] == b"PK\x05\x06" {
            eocd = Some(i);
            break;
        }
        if i == start {
            break;
        }
        i -= 1;
    }
    let eocd = eocd.ok_or("找不到 zip 中央目录结尾（EOCD）")?;
    let total = u16_le(data, eocd + 10).ok_or("EOCD 截断")? as usize;
    let cd_off = u32_le(data, eocd + 16).ok_or("EOCD 截断")? as usize;
    if total > MAX_ZIP_FILES {
        return Err(format!("zip 文件数超过上限 {}（{}）", MAX_ZIP_FILES, total));
    }
    let mut out = Vec::new();
    let mut total_out = 0usize;
    let mut p = cd_off;
    for _ in 0..total {
        if u32_le(data, p) != Some(0x0201_4b50) {
            return Err("中央目录条目签名不对".into());
        }
        let method = u16_le(data, p + 10).ok_or("中央目录截断")?;
        let comp_size = u32_le(data, p + 20).ok_or("中央目录截断")? as usize;
        let uncomp_size = u32_le(data, p + 24).ok_or("中央目录截断")? as usize;
        let name_len = u16_le(data, p + 28).ok_or("中央目录截断")? as usize;
        let extra_len = u16_le(data, p + 30).ok_or("中央目录截断")? as usize;
        let comment_len = u16_le(data, p + 32).ok_or("中央目录截断")? as usize;
        let local_off = u32_le(data, p + 42).ok_or("中央目录截断")? as usize;
        let name_raw = data
            .get(p + 46..p + 46 + name_len)
            .ok_or("中央目录文件名截断")?;
        let name = String::from_utf8_lossy(name_raw).replace('\\', "/");
        p += 46 + name_len + extra_len + comment_len;

        if name.ends_with('/') {
            continue;
        }
        // 安全路径：不许绝对路径、盘符、.. 段
        if name.starts_with('/') || name.contains(':') || name.split('/').any(|seg| seg == "..") {
            return Err(format!("zip 内路径非法：{}", name));
        }
        if uncomp_size > MAX_ZIP_ENTRY {
            return Err(format!("zip 单文件超过 {} MB：{}", MAX_ZIP_ENTRY / 1048576, name));
        }
        if u32_le(data, local_off) != Some(0x0403_4b50) {
            return Err(format!("本地文件头签名不对：{}", name));
        }
        let ln = u16_le(data, local_off + 26).ok_or("本地文件头截断")? as usize;
        let le = u16_le(data, local_off + 28).ok_or("本地文件头截断")? as usize;
        let data_start = local_off + 30 + ln + le;
        let comp = data
            .get(data_start..data_start + comp_size)
            .ok_or_else(|| format!("zip 数据截断：{}", name))?;
        let bytes = match method {
            0 => {
                if comp.len() > MAX_ZIP_ENTRY {
                    return Err(format!("zip 单文件过大：{}", name));
                }
                comp.to_vec()
            }
            8 => inflate_raw(comp, MAX_ZIP_ENTRY)?,
            other => return Err(format!("不支持的 zip 压缩方法 {}（{}）", other, name)),
        };
        total_out += bytes.len();
        if total_out > MAX_ZIP_TOTAL {
            return Err("zip 解压后总大小超过上限".into());
        }
        out.push((name, bytes));
    }
    Ok(out)
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let table: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let clean: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    let mut res = Vec::new();
    let mut i = 0;
    while i + 4 <= clean.len() {
        let mut vals = [0u8; 4];
        let mut pad = 0;
        for k in 0..4 {
            let ch = clean[i + k];
            if ch == '=' {
                pad += 1;
                vals[k] = 0;
            } else {
                vals[k] = table.iter().position(|&t| t == ch as u8)? as u8;
            }
        }
        let triple = ((vals[0] as u32) << 18)
            | ((vals[1] as u32) << 12)
            | ((vals[2] as u32) << 6)
            | (vals[3] as u32);
        res.push(((triple >> 16) & 0xFF) as u8);
        if pad < 2 {
            res.push(((triple >> 8) & 0xFF) as u8);
        }
        if pad < 1 {
            res.push((triple & 0xFF) as u8);
        }
        i += 4;
    }
    Some(res)
}

/* ------------------------------ 安装 / 启停 / 卸载 ------------------------------ */

fn plugin_dir(root: &Path, id: &str) -> Result<PathBuf, ToolError> {
    if id.is_empty()
        || id.len() > 40
        || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_' || c == '-')
    {
        return Err(err("usage", format!("非法插件 id：{}", id)));
    }
    Ok(plugin::managed_root(root).join(id))
}

fn write_zip_entries(dir: &Path, entries: &[(String, Vec<u8>)]) -> Result<(), ToolError> {
    fs::create_dir_all(dir).map_err(|e| err("io", format!("建插件目录失败: {}", e)))?;
    for (name, bytes) in entries {
        let rel = name.replace('\\', "/");
        if rel.starts_with('/') || rel.contains(':') || rel.split('/').any(|s| s == "..") {
            return Err(err("usage", format!("zip 内路径非法：{}", name)));
        }
        let mut path = dir.to_path_buf();
        for seg in rel.split('/').filter(|s| !s.is_empty()) {
            path.push(seg);
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| err("io", format!("建目录失败: {}", e)))?;
        }
        fs::write(&path, bytes).map_err(|e| err("io", format!("写插件文件失败 {}: {}", rel, e)))?;
    }
    Ok(())
}

fn plugin_view(root: &Path, id: &str) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.to_string()));
    let dir = plugin::managed_root(root).join(id);
    if !dir.is_dir() {
        o.set("installed", Json::Bool(false));
        return o;
    }
    o.set("installed", Json::Bool(true));
    o.set("dir", Json::Str(dir.display().to_string()));
    o.set("disabled", Json::Bool(plugin::is_disabled_marker(&dir)));
    match plugin::read_manifest(&dir) {
        Ok(m) => {
            o.set("version", Json::Str(m.version.clone()));
            o.set("protocol", Json::Str(m.protocol.clone()));
            o.set("description", Json::Str(m.description.clone()));
            o.set("entry", Json::Str(m.entry.clone()));
            o.set("entry_exists", Json::Bool(dir.join(m.entry.replace('/', std::path::MAIN_SEPARATOR_STR)).is_file()));
            o.set("permissions", m.permissions.to_json());
            o.set("timeout_s", Json::Num(m.timeout_s as f64));
            o.set("enabled", Json::Bool(m.enabled && !plugin::is_disabled_marker(&dir)));
        }
        Err(e) => {
            o.set("manifest_error", Json::Str(e));
        }
    }
    // 注册表里实际加载的工具（逐工具名，而不是插件名）
    let mut tools: Vec<Json> = Vec::new();
    for t in crate::registry::all() {
        if let Some(idx) = crate::registry::owner_of(t.name) {
            if let Some(p) = crate::registry::plugin_at(idx) {
                if p.plugin_id == id {
                    tools.push(Json::Str(t.name.to_string()));
                }
            }
        }
    }
    o.set("loaded", Json::Bool(!tools.is_empty()));
    o.set("tools", Json::Arr(tools));
    o
}

/// `plugin.list`：已安装插件（管理式）+ 传统发现路径的插件。
pub fn list(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut rows: Vec<Json> = Vec::new();
    let mut seen_ids: Vec<String> = Vec::new();
    for (dir, m, _exe) in plugin::discover_managed(root) {
        let v = plugin_view(root, &m.id);
        rows.push(v);
        seen_ids.push(m.id);
    }
    if let Ok(rd) = fs::read_dir(plugin::managed_root(root)) {
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_dir() {
                continue;
            }
            let id = ent.file_name().to_string_lossy().to_string();
            if seen_ids.iter().any(|x| x == &id) {
                continue;
            }
            rows.push(plugin_view(root, &id));
        }
    }
    // 传统插件（无 manifest）
    let mut legacy: Vec<Json> = Vec::new();
    for p in crate::registry::plugins() {
        if p.managed {
            continue;
        }
        let mut o = Json::obj();
        o.set("name", Json::Str(p.name.clone()));
        o.set("version", Json::Str(p.version.clone()));
        o.set("description", Json::Str(p.description.clone()));
        o.set("exe", Json::Str(p.exe.display().to_string()));
        o.set("tools", Json::Num(p.tool_count as f64));
        legacy.push(o);
    }
    let mut out = Json::obj();
    out.set("root", Json::Str(plugin::managed_root(root).display().to_string()));
    out.set("count", Json::Num(rows.len() as f64));
    out.set("plugins", Json::Arr(rows));
    out.set("legacy", Json::Arr(legacy));
    Ok(out)
}

/// `plugin.install`：从 zip（base64 字段 `zip`/`data`，或相对项目根的 `path`）安装/更新。
pub fn install(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let bytes: Vec<u8> = if let Some(p) = args.get("path").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if p.contains("..") || p.starts_with('/') || p.contains(':') {
            return Err(err("usage", "path 必须是项目根内的相对路径"));
        }
        fs::read(root.join(p)).map_err(|e| err("io", format!("读 zip 失败 {}: {}", p, e)))?
    } else {
        let b64 = args
            .get("zip")
            .or_else(|| args.get("data"))
            .map(|s| s.as_str())
            .unwrap_or("");
        if b64.trim().is_empty() {
            return Err(err("usage", "缺少 zip（base64）或 path（项目内 zip 相对路径）"));
        }
        b64_decode(b64).ok_or_else(|| err("usage", "zip base64 解码失败"))?
    };
    if bytes.is_empty() {
        return Err(err("usage", "zip 内容为空"));
    }
    if bytes.len() > 32 * 1024 * 1024 {
        return Err(err("usage", "zip 超过 32MB 上限"));
    }
    let entries = unzip(&bytes).map_err(|e| err("zip", format!("解压失败：{}", e)))?;
    if entries.is_empty() {
        return Err(err("zip", "zip 里没有文件"));
    }
    // 允许 zip 带一层顶层目录：找到唯一的 manifest.json 并剥掉前缀
    let manifest_key = entries
        .iter()
        .map(|(n, _)| n.clone())
        .find(|n| n == "manifest.json")
        .or_else(|| {
            let hits: Vec<String> = entries
                .iter()
                .map(|(n, _)| n.clone())
                .filter(|n| n.ends_with("/manifest.json") && n.matches('/').count() == 1)
                .collect();
            if hits.len() == 1 {
                Some(hits[0].clone())
            } else {
                None
            }
        })
        .ok_or_else(|| err("manifest", "zip 根目录缺少 manifest.json"))?;
    let prefix = manifest_key.trim_end_matches("manifest.json").to_string();
    let stripped: Vec<(String, Vec<u8>)> = entries
        .into_iter()
        .filter_map(|(n, b)| {
            if prefix.is_empty() {
                Some((n, b))
            } else {
                n.strip_prefix(&prefix).map(|rest| (rest.to_string(), b))
            }
        })
        .filter(|(n, _)| !n.is_empty())
        .collect();
    let m_text = stripped
        .iter()
        .find(|(n, _)| n == "manifest.json")
        .map(|(_, b)| String::from_utf8_lossy(b).to_string())
        .unwrap_or_default();
    let m_json = json::parse(m_text.trim_start_matches('\u{feff}'))
        .map_err(|e| err("manifest", format!("manifest.json 不是合法 JSON: {}", e)))?;
    let manifest = plugin::parse_manifest(&m_json).map_err(|e| err("manifest", e))?;
    let entry_ok = stripped.iter().any(|(n, _)| n.eq_ignore_ascii_case(&manifest.entry));
    if !entry_ok {
        return Err(err(
            "manifest",
            format!("manifest.entry「{}」不在 zip 中", manifest.entry),
        ));
    }
    let dir = plugin_dir(root, &manifest.id)?;
    let update = flag(args, "update");
    if dir.exists() && !update {
        return Err(err(
            "conflict",
            format!("插件 {} 已安装；升级请带 update=1（或先用 plugin.uninstall）", manifest.id),
        ));
    }
    // 先写 staging 再替换，避免半成品目录
    let staging = plugin::managed_root(root).join(format!(".staging-{}-{}", manifest.id, (now_s() * 1000.0) as u64));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    write_zip_entries(&staging, &stripped)?;
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
    fs::rename(&staging, &dir).map_err(|e| {
        let _ = fs::remove_dir_all(&staging);
        err("io", format!("安装到 {} 失败: {}", dir.display(), e))
    })?;
    crate::registry::reload(root);
    crate::audit::log(
        root,
        if update { "plugin.update" } else { "plugin.install" },
        &[
            ("plugin", Json::Str(manifest.id.clone())),
            ("version", Json::Str(manifest.version.clone())),
            ("zip_bytes", Json::Num(bytes.len() as f64)),
            ("entry", Json::Str(manifest.entry.clone())),
        ],
    );
    let mut out = plugin_view(root, &manifest.id);
    out.set("installed_now", Json::Bool(true));
    Ok(out)
}

/// `plugin.uninstall`：卸载并删目录。
pub fn uninstall(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = arg(args, "id").trim().to_string();
    let dir = plugin_dir(root, &id)?;
    if !dir.is_dir() {
        return Err(err("not_found", format!("没有已安装的插件 {}", id)));
    }
    fs::remove_dir_all(&dir).map_err(|e| err("io", format!("删除插件目录失败: {}", e)))?;
    crate::registry::reload(root);
    crate::audit::log(root, "plugin.uninstall", &[("plugin", Json::Str(id.clone()))]);
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("id", Json::Str(id));
    out.set("removed", Json::Bool(true));
    Ok(out)
}

/// 启停共用：写/删 `.disabled` 标记后重载注册表。
pub fn set_enabled(root: &Path, args: &HashMap<String, String>, enabled: bool) -> Result<Json, ToolError> {
    let id = arg(args, "id").trim().to_string();
    let dir = plugin_dir(root, &id)?;
    if !dir.is_dir() {
        return Err(err("not_found", format!("没有已安装的插件 {}", id)));
    }
    let marker = dir.join(".disabled");
    if enabled {
        let _ = fs::remove_file(&marker);
    } else {
        fs::write(&marker, b"disabled by owner\n").map_err(|e| err("io", format!("写停用标记失败: {}", e)))?;
    }
    crate::registry::reload(root);
    crate::audit::log(
        root,
        if enabled { "plugin.enable" } else { "plugin.disable" },
        &[("plugin", Json::Str(id.clone()))],
    );
    Ok(plugin_view(root, &id))
}

/// `plugin.update` = install + update=1。
pub fn update(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mut a = args.clone();
    a.insert("update".into(), "1".into());
    install(root, &a)
}

fn read_log_rows(dir: &Path, limit: usize) -> Vec<Json> {
    let p = dir.join("logs").join("calls.jsonl");
    let mut rows: Vec<Json> = Vec::new();
    if let Ok(text) = fs::read_to_string(&p) {
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            if let Ok(v) = json::parse(line) {
                rows.push(v);
            }
        }
    }
    let start = rows.len().saturating_sub(limit);
    let mut tail: Vec<Json> = rows[start..].to_vec();
    tail.reverse();
    tail
}

/// `plugin.logs`：调用/越权/超时日志（最新在前）。
pub fn logs(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = arg(args, "id").trim().to_string();
    let dir = plugin_dir(root, &id)?;
    if !dir.is_dir() {
        return Err(err("not_found", format!("没有已安装的插件 {}", id)));
    }
    let limit = arg(args, "limit").parse::<usize>().unwrap_or(50).clamp(1, 500);
    let rows = read_log_rows(&dir, limit);
    let mut out = Json::obj();
    out.set("id", Json::Str(id));
    out.set("path", Json::Str(dir.join("logs").join("calls.jsonl").display().to_string()));
    out.set("count", Json::Num(rows.len() as f64));
    out.set("entries", Json::Arr(rows));
    Ok(out)
}

/// `plugin.health`：逐插件健康检查（入口存在 / manifest 合法 / 是否加载 / 调用统计）。
pub fn health(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let only = arg(args, "id").trim().to_string();
    let mut ids: Vec<String> = Vec::new();
    for (_, m, _) in plugin::discover_managed(root) {
        ids.push(m.id);
    }
    if let Ok(rd) = fs::read_dir(plugin::managed_root(root)) {
        for ent in rd.flatten() {
            if ent.path().is_dir() {
                let id = ent.file_name().to_string_lossy().to_string();
                if !id.starts_with(".staging-") && !ids.iter().any(|x| x == &id) {
                    ids.push(id);
                }
            }
        }
    }
    let mut rows: Vec<Json> = Vec::new();
    for id in ids {
        if !only.is_empty() && only != id {
            continue;
        }
        let dir = plugin::managed_root(root).join(&id);
        let view = plugin_view(root, &id);
        let rows_log = read_log_rows(&dir, 500);
        let calls = rows_log.iter().filter(|r| r.get("kind").and_then(|x| x.as_str()) == Some("call")).count();
        let ok_calls = rows_log
            .iter()
            .filter(|r| r.get("kind").and_then(|x| x.as_str()) == Some("call") && r.get("ok").and_then(|x| x.as_bool()) == Some(true))
            .count();
        let deny_calls = rows_log.iter().filter(|r| r.get("kind").and_then(|x| x.as_str()) == Some("deny")).count();
        let timeout_calls = rows_log.iter().filter(|r| r.get("kind").and_then(|x| x.as_str()) == Some("timeout")).count();
        let last = rows_log.first().cloned().unwrap_or(Json::Null);
        let manifest_ok = view.get("manifest_error").is_none();
        let entry_ok = view.get("entry_exists").and_then(|x| x.as_bool()).unwrap_or(false);
        let enabled = view.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false);
        let status = if !manifest_ok || !entry_ok {
            "broken"
        } else if !enabled {
            "disabled"
        } else if calls > 0 && ok_calls * 2 < calls {
            "degraded"
        } else {
            "ok"
        };
        let mut o = Json::obj();
        o.set("id", Json::Str(id));
        o.set("status", Json::Str(status.into()));
        o.set("manifest_ok", Json::Bool(manifest_ok));
        o.set("entry_exists", Json::Bool(entry_ok));
        o.set("enabled", Json::Bool(enabled));
        o.set("loaded", Json::Bool(view.get("loaded").and_then(|x| x.as_bool()).unwrap_or(false)));
        o.set("calls", Json::Num(calls as f64));
        o.set("ok_calls", Json::Num(ok_calls as f64));
        o.set("deny_calls", Json::Num(deny_calls as f64));
        o.set("timeout_calls", Json::Num(timeout_calls as f64));
        o.set("last", last);
        rows.push(o);
    }
    let mut out = Json::obj();
    out.set("count", Json::Num(rows.len() as f64));
    out.set("plugins", Json::Arr(rows));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inflate_fixed_and_stored() {
        // 固定 Huffman（zlib level 6 生成的动态/固定块都可解）
        let comp = hex_bytes("cb48cdc9c957a82ccd48cd4b5728c8294dcfcc53c8c0140300");
        let out = inflate_raw(&comp, 1024).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out),
            "hello yuheng plugin hello yuheng plugin"
        );
        // stored 块：BFINAL=1, BTYPE=00 → 0x01，然后对齐 LEN/NLEN + 原文
        let mut raw = vec![0x01u8, 0x05, 0x00, 0xFA, 0xFF];
        raw.extend_from_slice(b"hello");
        assert_eq!(inflate_raw(&raw, 100).unwrap(), b"hello");
        // 输出上限保护
        assert!(inflate_raw(&comp, 4).is_err());
    }

    fn hex_bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn manifest_validation_rules() {
        let ok = json::parse(
            r#"{"schema":"yuheng/plugin@1","id":"demo.echo","version":"0.1.0","protocol":"yuheng/plugin@1","entry":"plugin.exe","permissions":{"fs":{"allow":["deliverables/**"],"deny":["config/**"]},"exec":false,"net":false},"timeout_s":10}"#,
        )
        .unwrap();
        let m = plugin::parse_manifest(&ok).unwrap();
        assert_eq!(m.id, "demo.echo");
        assert_eq!(m.timeout_s, 10);
        assert!(!m.permissions.net);
        // 旧 schema 兼容
        let legacy = json::parse(
            r#"{"schema":"yuheng/plugin@1","id":"old.p","version":"1","protocol":"yuheng/plugin@1","entry":"p.exe","permissions":{"fs":false,"exec":false,"net":false}}"#,
        )
        .unwrap();
        assert!(plugin::parse_manifest(&legacy).is_ok());
        // entry 越界
        let bad_entry = json::parse(
            r#"{"schema":"yuheng/plugin@1","id":"bad","version":"1","protocol":"p","entry":"../evil.exe","permissions":{"fs":{},"exec":false,"net":false}}"#,
        )
        .unwrap();
        assert!(plugin::parse_manifest(&bad_entry).is_err());
        // 缺 permissions
        let no_perm = json::parse(
            r#"{"schema":"yuheng/plugin@1","id":"bad","version":"1","protocol":"p","entry":"a.exe"}"#,
        )
        .unwrap();
        assert!(plugin::parse_manifest(&no_perm).is_err());
    }

    #[test]
    fn sandbox_path_policy_allows_and_denies() {
        let perms = plugin::Permissions {
            fs_allow: vec!["deliverables/**".into(), "sandbox/**".into()],
            fs_deny: vec!["config/**".into()],
            exec: false,
            net: false,
        };
        assert!(plugin::path_denied_reason(&perms, "deliverables/drone3d/a.glb").is_none());
        assert!(plugin::path_denied_reason(&perms, "../secret.txt").is_some());
        assert!(plugin::path_denied_reason(&perms, "C:\\Windows\\win.ini").is_some());
        assert!(plugin::path_denied_reason(&perms, "config/agent.json").is_some());
        assert!(plugin::path_denied_reason(&perms, "output/x.json").is_some());
        // deny 优先于 allow
        let perms2 = plugin::Permissions {
            fs_allow: vec!["**".into()],
            fs_deny: vec!["config/**".into()],
            exec: false,
            net: false,
        };
        assert!(plugin::path_denied_reason(&perms2, "config/agent.json").is_some());
        assert!(plugin::path_denied_reason(&perms2, "docs/a.md").is_none());
        // 空 allow 默认拒绝
        let perms3 = plugin::Permissions {
            fs_allow: vec![],
            fs_deny: vec![],
            exec: false,
            net: false,
        };
        assert!(plugin::path_denied_reason(&perms3, "anything.txt").is_some());
        // glob 基本语义
        assert!(plugin::glob_match("deliverables/**/*.json", "deliverables/a/b/c.json"));
        assert!(plugin::glob_match("deliverables/**", "deliverables/x"));
        assert!(!plugin::glob_match("deliverables/*.json", "deliverables/a/b.json"));
    }

    #[test]
    fn unzip_rejects_traversal() {
        // 带 ../evil 文件名的 stored zip 必须被拒绝
        let z = build_stored_zip(&[("../evil.txt", b"x".to_vec())]);
        let e = unzip(&z).unwrap_err();
        assert!(e.contains("路径非法"), "err={}", e);
        // 正常 zip 可解
        let ok = build_stored_zip(&[("manifest.json", b"{}".to_vec())]);
        let got = unzip(&ok).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "manifest.json");
    }

    #[test]
    fn install_uninstall_and_toggle_roundtrip() {
        let root = std::env::temp_dir().join(format!("yuheng-plugins-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        // 用 stored zip 打包一个最小 manifest + entry
        let manifest = br#"{"schema":"yuheng/plugin@1","id":"test.fake","version":"0.1.0","protocol":"yuheng/plugin@1","description":"fake","entry":"entry.bin","permissions":{"fs":{"allow":["deliverables/**"],"deny":[]},"exec":false,"net":false}}"#.to_vec();
        let entry = b"not-a-real-exe".to_vec();
        let zip = build_stored_zip(&[("manifest.json", manifest), ("entry.bin", entry)]);
        let b64 = b64_encode(&zip);
        let mut a = HashMap::new();
        a.insert("zip".to_string(), b64.clone());
        let v = install(&root, &a).unwrap();
        assert_eq!(v.get("id").and_then(|x| x.as_str()), Some("test.fake"));
        assert_eq!(v.get("installed").and_then(|x| x.as_bool()), Some(true));
        assert!(plugin::managed_root(&root).join("test.fake").join("manifest.json").is_file());

        // 重复安装默认拒绝，update=1 允许
        assert_eq!(install(&root, &a).unwrap_err().code, "conflict");

        // 停用 → .disabled 标记；启用 → 移除
        let mut d = HashMap::new();
        d.insert("id".to_string(), "test.fake".to_string());
        let off = set_enabled(&root, &d, false).unwrap();
        assert_eq!(off.get("enabled").and_then(|x| x.as_bool()), Some(false));
        assert!(plugin::is_disabled_marker(&plugin::managed_root(&root).join("test.fake")));
        let on = set_enabled(&root, &d, true).unwrap();
        assert_eq!(on.get("enabled").and_then(|x| x.as_bool()), Some(true));

        let logs_v = logs(&root, &d).unwrap();
        assert_eq!(logs_v.get("count").and_then(|x| x.as_f64()), Some(0.0));
        let h = health(&root, &d).unwrap();
        assert_eq!(h.get("count").and_then(|x| x.as_f64()), Some(1.0));

        let u = uninstall(&root, &d).unwrap();
        assert_eq!(u.get("removed").and_then(|x| x.as_bool()), Some(true));
        assert!(!plugin::managed_root(&root).join("test.fake").exists());
        // 卸载后不存在 → not_found
        assert_eq!(uninstall(&root, &d).unwrap_err().code, "not_found");
        let _ = fs::remove_dir_all(&root);
    }

    fn b64_encode(bytes: &[u8]) -> String {
        let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
            out.push(table[((n >> 18) & 63) as usize] as char);
            out.push(table[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 { table[((n >> 6) & 63) as usize] as char } else { '=' });
            out.push(if chunk.len() > 2 { table[(n & 63) as usize] as char } else { '=' });
        }
        out
    }

    fn build_stored_zip(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut z: Vec<u8> = Vec::new();
        let mut central: Vec<u8> = Vec::new();
        for (name, content) in files {
            let off = z.len() as u32;
            let crc = crc32(content);
            z.extend_from_slice(b"PK\x03\x04");
            z.extend_from_slice(&20u16.to_le_bytes());
            z.extend_from_slice(&[0, 0]); // flags
            z.extend_from_slice(&0u16.to_le_bytes()); // method stored
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(&crc.to_le_bytes());
            z.extend_from_slice(&(content.len() as u32).to_le_bytes());
            z.extend_from_slice(&(content.len() as u32).to_le_bytes());
            z.extend_from_slice(&(name.len() as u16).to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(name.as_bytes());
            z.extend_from_slice(content);
            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&[0, 0]);
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(content.len() as u32).to_le_bytes());
            central.extend_from_slice(&(content.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&off.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_off = z.len() as u32;
        let cd_size = central.len() as u32;
        z.extend_from_slice(&central);
        z.extend_from_slice(b"PK\x05\x06");
        z.extend_from_slice(&[0, 0, 0, 0]);
        z.extend_from_slice(&(files.len() as u16).to_le_bytes());
        z.extend_from_slice(&(files.len() as u16).to_le_bytes());
        z.extend_from_slice(&cd_size.to_le_bytes());
        z.extend_from_slice(&cd_off.to_le_bytes());
        z.extend_from_slice(&[0, 0]);
        z
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut table = [0u32; 256];
        for i in 0..256u32 {
            let mut c = i;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB88320 ^ (c >> 1) } else { c >> 1 };
            }
            table[i as usize] = c;
        }
        let mut crc = 0xFFFF_FFFFu32;
        for b in data {
            crc = table[((crc ^ *b as u32) & 0xFF) as usize] ^ (crc >> 8);
        }
        crc ^ 0xFFFF_FFFF
    }
}
