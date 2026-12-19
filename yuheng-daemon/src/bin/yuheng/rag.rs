//! 项目内检索（RAG）：零依赖 BM25 倒排索引 + 可选本地向量重排。
//!
//! 设计取舍：
//! 1. 不引第三方 crate、不下载 embedding 模型：默认纯词法检索，结果确定、可离线复现；
//! 2. 中文按「二元切分 + 单字兜底」，英文按小写词，数字保留原样；
//! 3. 索引只落 `runs/rag/chunks.json`（块 + 文件签名），倒排表在加载时从块文本重建，
//!    避免把几十 MB 的 postings 写进磁盘；
//! 4. 配了本地模型时，可对 BM25 前 N 条做向量重排（失败自动退回 BM25 顺序）。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::tools::ToolError;

const SCHEMA: &str = "yuheng/rag@1";
const INDEX_REL: &str = "runs/rag/chunks.json";
const MAX_FILE_BYTES: u64 = 1_500_000;
const MAX_CHUNKS: usize = 6000;
const CHUNK_CHARS: usize = 760;
const K1: f64 = 1.2;
const B: f64 = 0.75;

struct Source {
    dir: &'static str,
    recursive: bool,
    exts: &'static [&'static str],
}

const SOURCES: &[Source] = &[
    Source { dir: "docs", recursive: true, exts: &["md", "json", "txt"] },
    Source { dir: "chain", recursive: false, exts: &["json"] },
    Source { dir: "", recursive: false, exts: &["md"] },
];

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn mtime_secs(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn trunc_chars(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    chars[..n].iter().collect::<String>() + "…"
}

/* ------------------------------ 语料遍历 ------------------------------ */

fn excluded(path: &str) -> bool {
    let p = path.replace('\\', "/").to_lowercase();
    p.contains("/target/")
        || p.contains("node_modules")
        || p.contains(".trae-html-share-packages")
        || p.contains("work/_prev")
        || p.contains("/.git/")
}

fn walk(dir: &Path, depth: usize, exts: &[&str], out: &mut Vec<PathBuf>) {
    if depth == 0 || out.len() > 1200 {
        return;
    }
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut ents: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    ents.sort();
    for p in ents {
        let s = p.to_string_lossy().to_string();
        if excluded(&s) {
            continue;
        }
        if p.is_dir() {
            walk(&p, depth - 1, exts, out);
            continue;
        }
        let ok = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
            .unwrap_or(false);
        if !ok {
            continue;
        }
        let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(u64::MAX);
        if size == 0 || size > MAX_FILE_BYTES {
            continue;
        }
        out.push(p);
    }
}

fn child_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                let name = ent.file_name().to_string_lossy().to_string();
                if !name.starts_with('.') && name != "target" && name != "node_modules" {
                    out.push(p);
                }
            }
        }
    }
    out.sort();
    out
}

fn collect_files(root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    // 固定基础来源：当前工作区 docs / chain / 根目录 md
    for s in SOURCES {
        let dir = if s.dir.is_empty() { root.to_path_buf() } else { root.join(s.dir) };
        if !dir.is_dir() {
            continue;
        }
        // 非递归来源 depth=1，walk 只收该目录第一层的文件
        walk(&dir, if s.recursive { 3 } else { 1 }, s.exts, &mut out);
    }
    // 动态发现：spec/*、deliverables/*（含 gates / docs / 顶层报告）、output/*/docs
    // 不再索引固定无人机目录，也不回退已清理的 fixtures/demo。
    for d in child_dirs(&root.join("spec")) {
        walk(&d, 2, &["json", "md"], &mut out);
    }
    for d in child_dirs(&root.join("deliverables")) {
        walk(&d, 2, &["md", "json", "txt"], &mut out);
    }
    for d in child_dirs(&root.join("output")) {
        let docs = d.join("docs");
        if docs.is_dir() {
            walk(&docs, 3, &["md", "json"], &mut out);
        }
    }
    out.sort();
    out.dedup();
    out
}

/* ------------------------------- 切块 ------------------------------- */

fn push_chunk(chunks: &mut Vec<Json>, path: &str, start: usize, end: usize, text: &str) {
    if chunks.len() >= MAX_CHUNKS {
        return;
    }
    let t = text.trim();
    if t.chars().count() < 24 {
        return;
    }
    let mut o = Json::obj();
    o.set("path", Json::Str(path.to_string()));
    o.set("start", Json::Num(start as f64));
    o.set("end", Json::Num(end as f64));
    o.set("text", Json::Str(t.to_string()));
    chunks.push(o);
}

fn flush_md(
    path: &str,
    buf: &mut String,
    start: usize,
    end: usize,
    heading: &str,
    chunks: &mut Vec<Json>,
) {
    if buf.trim().is_empty() {
        return;
    }
    let mut body = String::new();
    if !heading.is_empty() && !buf.contains(heading) {
        body.push_str(heading);
        body.push('\n');
    }
    body.push_str(buf.trim());
    push_chunk(chunks, path, start, end, &body);
    buf.clear();
}

fn chunk_markdown(path: &str, text: &str, chunks: &mut Vec<Json>) {
    let mut buf = String::new();
    let mut start = 1usize;
    let mut line_no = 0usize;
    let mut heading = String::new();
    for line in text.lines() {
        line_no += 1;
        if line.trim_start().starts_with('#') {
            if !buf.trim().is_empty() {
                flush_md(path, &mut buf, start, line_no.saturating_sub(1), &heading, chunks);
            }
            heading = line.trim().to_string();
        }
        if buf.trim().is_empty() {
            start = line_no;
        }
        buf.push_str(line.trim_end());
        buf.push('\n');
        if buf.chars().count() >= CHUNK_CHARS {
            flush_md(path, &mut buf, start, line_no, &heading, chunks);
        }
    }
    flush_md(path, &mut buf, start, line_no, &heading, chunks);
}

fn flatten_json(v: &Json, prefix: &str, out: &mut Vec<String>) {
    match v {
        Json::Obj(items) => {
            for (k, val) in items {
                let p = if prefix.is_empty() { k.clone() } else { format!("{}.{}", prefix, k) };
                flatten_json(val, &p, out);
            }
        }
        Json::Arr(items) => {
            if items.len() > 16 {
                out.push(format!("{}: 数组 {} 项", prefix, items.len()));
                for (i, it) in items.iter().take(16).enumerate() {
                    flatten_json(it, &format!("{}[{}]", prefix, i), out);
                }
            } else {
                for (i, it) in items.iter().enumerate() {
                    flatten_json(it, &format!("{}[{}]", prefix, i), out);
                }
            }
        }
        Json::Str(s) => out.push(format!("{} = {}", prefix, trunc_chars(s, 320))),
        Json::Num(n) => out.push(format!("{} = {}", prefix, n)),
        Json::Bool(b) => out.push(format!("{} = {}", prefix, b)),
        Json::Null => {}
    }
}

fn chunk_json(path: &str, text: &str, chunks: &mut Vec<Json>) {
    let v = match json::parse(text.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(_) => {
            // 不是合法 JSON 就按文本切，别把文件丢掉
            chunk_markdown(path, text, chunks);
            return;
        }
    };
    let mut lines: Vec<String> = Vec::new();
    flatten_json(&v, "", &mut lines);
    let mut buf: Vec<String> = Vec::new();
    let mut size = 0usize;
    let mut start = 1usize;
    for (i, l) in lines.iter().enumerate() {
        size += l.chars().count() + 1;
        buf.push(l.clone());
        if size >= CHUNK_CHARS || buf.len() >= 14 {
            push_chunk(chunks, path, start, i + 1, &buf.join("\n"));
            buf.clear();
            size = 0;
            start = i + 2;
        }
    }
    if !buf.is_empty() {
        push_chunk(chunks, path, start, lines.len(), &buf.join("\n"));
    }
}

fn chunk_file(root: &Path, p: &Path, chunks: &mut Vec<Json>) {
    let rel = p
        .strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/");
    let text = match fs::read_to_string(p) {
        Ok(t) => t,
        Err(_) => return,
    };
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if ext == "json" {
        chunk_json(&rel, &text, chunks);
    } else {
        chunk_markdown(&rel, &text, chunks);
    }
}

/* ------------------------------ 倒排索引 ------------------------------ */

fn is_cjk(c: char) -> bool {
    let u = c as u32;
    (0x3400..=0x4DBF).contains(&u)
        || (0x4E00..=0x9FFF).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0x20000..=0x2FA1F).contains(&u)
}

/// 中文：二元切分（单字兜底）；英文/数字：小写词。
pub fn tokenize(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut ascii = String::new();
    let mut cjk: Vec<char> = Vec::new();
    let flush_ascii = |ascii: &mut String, out: &mut Vec<String>| {
        if ascii.len() >= 2 || ascii.chars().all(|c| c.is_ascii_digit()) && !ascii.is_empty() {
            out.push(ascii.clone());
        }
        ascii.clear();
    };
    let flush_cjk = |cjk: &mut Vec<char>, out: &mut Vec<String>| {
        if cjk.len() == 1 {
            out.push(cjk[0].to_string());
        } else {
            for w in cjk.windows(2) {
                out.push(w.iter().collect::<String>());
            }
        }
        cjk.clear();
    };
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk, &mut out);
            ascii.push(ch.to_ascii_lowercase());
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii, &mut out);
            cjk.push(ch);
        } else {
            flush_ascii(&mut ascii, &mut out);
            flush_cjk(&mut cjk, &mut out);
        }
    }
    flush_ascii(&mut ascii, &mut out);
    flush_cjk(&mut cjk, &mut out);
    out
}

struct Chunk {
    path: String,
    start: usize,
    end: usize,
    text: String,
}

struct Index {
    chunks: Vec<Chunk>,
    df: HashMap<String, u32>,
    postings: HashMap<String, Vec<(u32, u32)>>,
    lengths: Vec<u32>,
    avgdl: f64,
    #[allow(dead_code)]
    built_at: f64,
}

impl Index {
    fn from_chunks(chunks: Vec<Chunk>, built_at: f64) -> Index {
        let mut df: HashMap<String, u32> = HashMap::new();
        let mut postings: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
        let mut lengths: Vec<u32> = Vec::with_capacity(chunks.len());
        for (i, c) in chunks.iter().enumerate() {
            let toks = tokenize(&format!("{} {}", c.path, c.text));
            lengths.push(toks.len() as u32);
            let mut tf: HashMap<String, u32> = HashMap::new();
            for t in toks {
                *tf.entry(t).or_insert(0) += 1;
            }
            for (t, n) in tf {
                *df.entry(t.clone()).or_insert(0) += 1;
                postings.entry(t).or_default().push((i as u32, n));
            }
        }
        let avgdl = if lengths.is_empty() {
            0.0
        } else {
            lengths.iter().map(|x| *x as f64).sum::<f64>() / lengths.len() as f64
        };
        Index { chunks, df, postings, lengths, avgdl, built_at }
    }

    fn search(&self, query: &str, k: usize, filter: &str) -> Vec<(usize, f64)> {
        let terms: Vec<String> = {
            let mut seen = HashSet::new();
            tokenize(query)
                .into_iter()
                .filter(|t| seen.insert(t.clone()))
                .collect()
        };
        if terms.is_empty() || self.chunks.is_empty() {
            return Vec::new();
        }
        let n = self.chunks.len() as f64;
        let mut scores: HashMap<u32, f64> = HashMap::new();
        for t in &terms {
            let list = match self.postings.get(t) {
                Some(l) => l,
                None => continue,
            };
            let df = *self.df.get(t).unwrap_or(&1) as f64;
            let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
            for (id, tf) in list {
                let dl = *self.lengths.get(*id as usize).unwrap_or(&1) as f64;
                let tf = *tf as f64;
                let denom = tf + K1 * (1.0 - B + B * dl / self.avgdl.max(1.0));
                *scores.entry(*id).or_insert(0.0) += idf * tf * (K1 + 1.0) / denom;
            }
        }
        let q_lower = query.to_lowercase();
        let mut rows: Vec<(usize, f64)> = scores
            .into_iter()
            .filter(|(id, _)| {
                filter.is_empty() || self.chunks[*id as usize].path.starts_with(filter)
            })
            .map(|(id, mut s)| {
                // 路径命中给一点加成：问「门禁」时 gates/*.json 更该排在前面
                if !q_lower.is_empty() && self.chunks[id as usize].path.to_lowercase().contains(&q_lower) {
                    s += 0.6;
                }
                (id as usize, s)
            })
            .collect();
        rows.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        rows.truncate(k.max(1));
        rows
    }
}

struct Cached {
    key: (PathBuf, u64),
    index: Arc<Index>,
}

fn cache() -> &'static Mutex<Option<Cached>> {
    static C: OnceLock<Mutex<Option<Cached>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

fn index_mtime(p: &Path) -> u64 {
    fs::metadata(p)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/* ------------------------------ 建库 / 加载 ------------------------------ */

/// 建库：遍历语料 → 切块 → 写 chunks.json。返回统计。
pub fn build(root: &Path, force: bool) -> Result<Json, ToolError> {
    let files = collect_files(root);
    let mut newest = 0.0f64;
    let mut sig_rows: Vec<Json> = Vec::new();
    for p in &files {
        let meta = match fs::metadata(p) {
            Ok(m) => m,
            Err(_) => continue,
        };
        newest = newest.max(mtime_secs(&meta));
        let mut o = Json::obj();
        o.set(
            "path",
            Json::Str(p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")),
        );
        o.set("size", Json::Num(meta.len() as f64));
        o.set("mtime", Json::Num(mtime_secs(&meta)));
        sig_rows.push(o);
    }

    let path = root.join(INDEX_REL);
    if !force {
        if let Some(old) = read_stat(&path) {
            if old >= newest && old > 0.0 {
                return stats(root, Some("cached"));
            }
        }
    }

    let mut chunks: Vec<Json> = Vec::new();
    for p in &files {
        chunk_file(root, p, &mut chunks);
        if chunks.len() >= MAX_CHUNKS {
            break;
        }
    }

    let mut doc = Json::obj();
    doc.set("schema", Json::Str(SCHEMA.into()));
    doc.set("built_at", Json::Num(now_ts()));
    doc.set("chunk_chars", Json::Num(CHUNK_CHARS as f64));
    doc.set("files", Json::Arr(sig_rows));
    doc.set("chunks", Json::Arr(chunks));
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(|e| err("io", format!("建目录失败: {}", e)))?;
    }
    fs::write(&path, doc.to_pretty()).map_err(|e| err("io", format!("写索引失败: {}", e)))?;
    if let Ok(mut c) = cache().lock() {
        *c = None;
    }
    stats(root, Some("built"))
}

fn read_stat(path: &Path) -> Option<f64> {
    let text = fs::read_to_string(path).ok()?;
    let v = json::parse(text.trim_start_matches('\u{feff}')).ok()?;
    v.get("built_at").and_then(|x| x.as_f64())
}

/// 需要时建库，然后加载进内存缓存。
fn ensure(root: &Path, force: bool) -> Result<Arc<Index>, ToolError> {
    if force {
        build(root, true)?;
    } else if read_stat(&root.join(INDEX_REL)).is_none() {
        // 不在只读调用里偷偷写盘：让用户显式跑 rag build
        return Err(err(
            "no_index",
            "检索索引还没建：先跑 `yuheng rag build --yes`（或在工作台设置里点「重建索引」）",
        ));
    }
    let p = root.join(INDEX_REL);
    let mt = index_mtime(&p);
    if let Ok(c) = cache().lock() {
        if let Some(hit) = c.as_ref() {
            if hit.key.0 == p && hit.key.1 == mt {
                return Ok(hit.index.clone());
            }
        }
    }
    let text = fs::read_to_string(&p).map_err(|e| {
        err(
            "io",
            format!("索引读不到（{}）：先跑 `yuheng rag build --yes`", e),
        )
    })?;
    let v = json::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| err("json", format!("索引损坏：{}", e)))?;
    if v.get("schema").and_then(|x| x.as_str()) != Some(SCHEMA) {
        return Err(err("schema", "索引版本不匹配：重新跑 `yuheng rag build --yes`"));
    }
    let built_at = v.get("built_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let mut chunks: Vec<Chunk> = Vec::new();
    if let Some(arr) = v.get("chunks").and_then(|x| x.as_arr()) {
        for c in arr {
            chunks.push(Chunk {
                path: c.get("path").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                start: c.get("start").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize,
                end: c.get("end").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize,
                text: c.get("text").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            });
        }
    }
    let index = Arc::new(Index::from_chunks(chunks, built_at));
    if let Ok(mut c) = cache().lock() {
        *c = Some(Cached { key: (p, mt), index: index.clone() });
    }
    Ok(index)
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 检索核心：返回命中的块（供 agent 注入上下文与 rag.search 共用）。
pub fn hits(
    root: &Path,
    query: &str,
    k: usize,
    filter: &str,
    rerank: bool,
) -> Result<(Vec<Json>, String), ToolError> {
    // 索引只是派生缓存：schema 变了（升级后）就自动重建一次，别让用户卡在「索引版本不匹配」
    let index = match ensure(root, false) {
        Ok(ix) => ix,
        Err(e) if e.code == "schema" => {
            build(root, true)?;
            ensure(root, false)?
        }
        Err(e) => return Err(e),
    };
    let rows = index.search(query, k.max(1).min(20), filter);
    let mut out: Vec<Json> = Vec::new();
    for (rank, (id, score)) in rows.iter().enumerate() {
        let c = &index.chunks[*id];
        let mut o = Json::obj();
        o.set("rank", Json::Num((rank + 1) as f64));
        o.set("path", Json::Str(c.path.clone()));
        o.set("start", Json::Num(c.start as f64));
        o.set("end", Json::Num(c.end as f64));
        o.set("score", Json::Num((score * 1000.0).round() / 1000.0));
        o.set("snippet", Json::Str(trunc_chars(&one_line(&c.text), 360)));
        out.push(o);
    }
    if !rerank || out.is_empty() {
        return Ok((out, "bm25".into()));
    }
    // 可选：本地 embedding 重排（失败不影响主流程）
    let mut texts: Vec<String> = vec![query.to_string()];
    for h in &out {
        texts.push(format!(
            "{} {}",
            h.get("path").and_then(|x| x.as_str()).unwrap_or(""),
            h.get("snippet").and_then(|x| x.as_str()).unwrap_or("")
        ));
    }
    match crate::agent::embed_texts(root, &texts) {
        Ok(vecs) if vecs.len() == texts.len() => {
            let q = &vecs[0];
            let mut scored: Vec<(usize, f64)> = Vec::new();
            for (i, v) in vecs.iter().enumerate().skip(1) {
                scored.push((i - 1, cosine(q, v)));
            }
            scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            let mut reranked: Vec<Json> = Vec::new();
            for (new_rank, (old, sim)) in scored.iter().enumerate() {
                let mut h = out[*old].clone();
                h.set("rank", Json::Num((new_rank + 1) as f64));
                h.set("vector", Json::Num((sim * 10000.0).round() / 10000.0));
                reranked.push(h);
            }
            Ok((reranked, "bm25+embedding".into()))
        }
        Ok(_) => Ok((out, "bm25（向量维度不齐，已退回）".into())),
        Err(e) => Ok((out, format!("bm25（向量重排不可用：{}）", trunc_chars(&e, 80)))),
    }
}

fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for i in 0..a.len().min(b.len()) {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na <= 0.0 || nb <= 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/* ------------------------------ 对外工具 ------------------------------ */

pub fn rag_search(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let query = args
        .get("query")
        .or_else(|| args.get("q"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("arg", "缺少 query"))?;
    let k = args
        .get("k")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(6)
        .clamp(1, 20);
    let filter = args.get("path").map(|s| s.as_str()).unwrap_or("");
    let rerank = match args.get("rerank").map(|s| s.as_str()) {
        Some("1") | Some("true") | Some("on") => true,
        Some("0") | Some("false") | Some("off") => false,
        _ => crate::agent::config_flag(root, "rag_rerank", false),
    };
    let (hits, mode) = hits(root, &query, k, filter, rerank)?;
    let mut out = Json::obj();
    out.set("query", Json::Str(query));
    out.set("count", Json::Num(hits.len() as f64));
    out.set("mode", Json::Str(mode));
    out.set("hits", Json::Arr(hits));
    Ok(out)
}

pub fn rag_build(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let force = matches!(
        args.get("force").map(|s| s.as_str()),
        Some("1") | Some("true") | Some("yes")
    );
    build(root, force)
}

pub fn rag_stats(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    stats(root, None)
}

fn stats(root: &Path, state: Option<&str>) -> Result<Json, ToolError> {
    let p = root.join(INDEX_REL);
    let mut out = Json::obj();
    out.set("path", Json::Str(p.display().to_string()));
    let v = match fs::read_to_string(&p)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
    {
        Some(v) if v.get("schema").and_then(|x| x.as_str()) == Some(SCHEMA) => v,
        _ => {
            out.set("exists", Json::Bool(false));
            out.set("chunks", Json::Num(0.0));
            out.set("files", Json::Num(0.0));
            if let Some(s) = state {
                out.set("state", Json::Str(s.into()));
            }
            out.set("note", Json::Str("还没建库：跑 rag.build（yuheng rag build --yes）".into()));
            return Ok(out);
        }
    };
    let chunks = v.get("chunks").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0);
    let files = v.get("files").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0);
    let built_at = v.get("built_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let mut newest = 0.0f64;
    if let Some(fs_rows) = v.get("files").and_then(|x| x.as_arr()) {
        for f in fs_rows {
            newest = newest.max(f.get("mtime").and_then(|x| x.as_f64()).unwrap_or(0.0));
        }
    }
    let mut newest_now = 0.0f64;
    for p in collect_files(root) {
        if let Ok(m) = fs::metadata(&p) {
            newest_now = newest_now.max(mtime_secs(&m));
        }
    }
    out.set("exists", Json::Bool(true));
    out.set("chunks", Json::Num(chunks as f64));
    out.set("files", Json::Num(files as f64));
    out.set("built_at", Json::Num(built_at));
    out.set("stale", Json::Bool(newest_now > built_at + 1.0));
    if let Some(s) = state {
        out.set("state", Json::Str(s.into()));
    }
    Ok(out)
}

/// 给 agent 注入用的紧凑上下文：标题式引用，限制总字符数。
pub fn context_for(root: &Path, query: &str, k: usize) -> Option<(String, Json)> {
    let rerank = crate::agent::config_flag(root, "rag_rerank", false);
    let (hits, mode) = hits(root, query, k, "", rerank).ok()?;
    if hits.is_empty() {
        return None;
    }
    let mut text = String::from("以下是本机检索到的项目文档片段（引用自真实文件，回答时标注 [n] 路径）：\n");
    for h in &hits {
        let rank = h.get("rank").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
        let path = h.get("path").and_then(|x| x.as_str()).unwrap_or("");
        let start = h.get("start").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
        let end = h.get("end").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
        let snip = h.get("snippet").and_then(|x| x.as_str()).unwrap_or("");
        text.push_str(&format!("[{}] {} (L{}–L{}) {}\n", rank, path, start, end, trunc_chars(snip, 320)));
    }
    text.push_str("片段只作线索；数字与结论仍要用工具核对。\n");
    let mut meta = Json::obj();
    meta.set("mode", Json::Str(mode));
    meta.set("count", Json::Num(hits.len() as f64));
    meta.set("hits", Json::Arr(hits));
    Some((text, meta))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_mixes_cjk_and_ascii() {
        let t = tokenize("G10 门禁 ERC pass");
        assert!(t.contains(&"g10".to_string()));
        assert!(t.contains(&"门禁".to_string()));
        assert!(t.contains(&"erc".to_string()));
        assert!(t.contains(&"pass".to_string()));
    }

    #[test]
    fn tokenize_single_cjk_char_fallback() {
        assert_eq!(tokenize("焊"), vec!["焊".to_string()]);
    }

    #[test]
    fn bm25_ranks_relevant_chunk_first() {
        let chunks = vec![
            Chunk { path: "docs/gates.md".into(), start: 1, end: 2, text: "门禁 G10 检查 PCB 的 ERC 与 DRC".into() },
            Chunk { path: "docs/sim.md".into(), start: 1, end: 2, text: "有限元算板挠度 1.084 mm".into() },
            Chunk { path: "docs/print.md".into(), start: 1, end: 2, text: "外壳抽壳 1.8 mm 壁厚，PETG 打印".into() },
        ];
        let idx = Index::from_chunks(chunks, 1.0);
        let rows = idx.search("门禁 ERC", 3, "");
        assert_eq!(idx.chunks[rows[0].0].path, "docs/gates.md");
    }

    #[test]
    fn stale_index_schema_rebuilds_on_first_search() {
        // M0 遗留问题 2：升级后索引版本对不上，检索直接报 schema 错
        let root = std::env::temp_dir().join(format!("yuheng-rag-schema-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs").join("gates.md"), "门禁 G10 检查 PCB 的 ERC 与 DRC\n").unwrap();
        build(&root, true).unwrap();
        let idx = root.join(INDEX_REL);
        let text = fs::read_to_string(&idx).unwrap();
        let broken = text.replacen(
            &format!("\"schema\": \"{}\"", SCHEMA),
            "\"schema\": \"yuheng/rag@0\"",
            1,
        );
        assert_ne!(broken, text, "索引里应有 schema 字段");
        fs::write(&idx, broken).unwrap();
        let (rows, _mode) =
            hits(&root, "门禁 ERC", 3, "", false).expect("schema 旧了应自动重建，而不是报错");
        assert!(!rows.is_empty(), "重建后应能检索到原文");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn filter_limits_paths() {
        let chunks = vec![
            Chunk { path: "docs/a.md".into(), start: 1, end: 1, text: "门禁说明".into() },
            Chunk { path: "output/b.md".into(), start: 1, end: 1, text: "门禁说明".into() },
        ];
        let idx = Index::from_chunks(chunks, 1.0);
        let rows = idx.search("门禁", 5, "output/");
        assert_eq!(rows.len(), 1);
        assert_eq!(idx.chunks[rows[0].0].path, "output/b.md");
    }
}
