//! 代码索引（零依赖）：`code.index` 建索引、`code.search` 查符号、`code.outline` 看文件大纲。
//!
//! 不依赖 LSP 或编译器：按语言用轻量词法扫描函数/类/结构体/接口等符号，写入
//! `<项目>/.yuheng/index/code-index.json`。配合 `fs.grep`（查内容）与 `code.diagnostics`
//! （编译/LSP 诊断）就是本地版「代码导航」三件套。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use yuheng_daemon::fsutil::{safe_new_path, safe_path};
use yuheng_daemon::json::{self, Json};

use crate::tools::ToolError;

pub const INDEX_SCHEMA: &str = "yuheng/code-index@1";
pub const INDEX_REL: &str = ".yuheng/index/code-index.json";
const MAX_FILES: usize = 4000;
const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_SYMBOLS_PER_FILE: usize = 80;
const SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    "dist",
    "build",
    "vendor",
    "__pycache__",
    ".yuheng",
    ".idea",
    ".vscode",
    "out",
    "coverage",
    ".venv",
    "venv",
];

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn lang_of(path: &str) -> Option<&'static str> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => "rust",
        "py" => "python",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "go" => "go",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "java" => "java",
        "cs" => "csharp",
        "rb" => "ruby",
        "php" => "php",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        _ => return None,
    })
}

#[derive(Debug, Clone)]
struct Sym {
    name: String,
    kind: &'static str,
    line: usize,
}

fn is_ident(s: &str) -> bool {
    let mut ch = s.chars();
    match ch.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 按 ASCII 标识符切词，返回 (词, 起始字节位置)。
fn words(line: &str) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    let b = line.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i] as char;
        if c.is_ascii_alphanumeric() || c == '_' {
            let start = i;
            while i < b.len() && ((b[i] as char).is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let w = &line[start..i];
            if w.chars().next().map(|x| x.is_ascii_alphabetic() || x == '_').unwrap_or(false) {
                out.push((w.to_string(), start));
            }
        } else {
            i += 1;
        }
    }
    out
}

fn find_sym_in_windows(w: &[String], kw: &str) -> Option<String> {
    for i in 0..w.len().saturating_sub(1) {
        if w[i] == kw && is_ident(&w[i + 1]) {
            return Some(w[i + 1].clone());
        }
    }
    None
}

/// 抽取一行里的符号声明（返回 name/kind）。
fn line_symbols(lang: &str, line: &str) -> Vec<(String, &'static str)> {
    let t = line.trim();
    let mut out: Vec<(String, &'static str)> = Vec::new();
    if t.is_empty() || t.starts_with("//") || t.starts_with('#') && lang != "python"
        || t.starts_with("/*") || t.starts_with('*') || t.starts_with("--")
    {
        return out;
    }
    match lang {
        "rust" => {
            let w: Vec<String> = words(t).into_iter().map(|(s, _)| s).collect();
            for (kw, kind) in [
                ("fn", "fn"),
                ("struct", "struct"),
                ("enum", "enum"),
                ("trait", "trait"),
                ("mod", "mod"),
                ("impl", "impl"),
                ("type", "type"),
                ("const", "const"),
                ("static", "static"),
            ] {
                // impl 允许 impl<T> Foo 或 impl Foo for Bar
                if kw == "impl" || kw == "mod" || kw == "struct" || kw == "enum" || kw == "trait" {
                    if let Some(p) = w.iter().position(|x| x == kw) {
                        if let Some(n) = w.get(p + 1) {
                            if is_ident(n) {
                                out.push((n.clone(), kind));
                                break;
                            }
                        }
                    }
                }
                if let Some(n) = find_sym_in_windows(&w, kw) {
                    out.push((n, kind));
                    break;
                }
            }
        }
        "python" => {
            let t2 = t.strip_prefix("async ").unwrap_or(t);
            if let Some(rest) = t2.strip_prefix("def ") {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if is_ident(&name) {
                    out.push((name, "fn"));
                }
            } else if let Some(rest) = t2.strip_prefix("class ") {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if is_ident(&name) {
                    out.push((name, "class"));
                }
            }
        }
        "javascript" | "typescript" => {
            let w: Vec<String> = words(t).into_iter().map(|(s, _)| s).collect();
            if let Some(n) = find_sym_in_windows(&w, "function") {
                out.push((n, "fn"));
            }
            for kw in ["class", "interface", "enum"] {
                if let Some(n) = find_sym_in_windows(&w, kw) {
                    out.push((n, if kw == "class" { "class" } else if kw == "interface" { "interface" } else { "enum" }));
                }
            }
            // const foo = (...) => / function
            if let Some(p) = w.iter().position(|x| x == "const" || x == "let" || x == "var") {
                if let Some(n) = w.get(p + 1) {
                    if is_ident(n) && (t.contains("=>") || t.contains("function")) && !t.contains("require(") {
                        out.push((n.clone(), "fn"));
                    }
                }
            }
            if t.starts_with("type ") {
                if let Some(n) = w.get(1) {
                    if is_ident(n) && t.contains('=') {
                        out.push((n.clone(), "type"));
                    }
                }
            }
        }
        "go" => {
            let w: Vec<String> = words(t).into_iter().map(|(s, _)| s).collect();
            if w.first().map(|s| s == "func").unwrap_or(false) {
                if w.get(1).map(|s| s == "(").unwrap_or(false) {
                    // func (r *T) Name(...)
                    if let Some(p) = w.iter().position(|x| x == "Name" || x == "close") {
                        let _ = p;
                    }
                }
            }
            // 更通用：行内 `func` 后的最后一个标识符（跳过接收者类型）
            if t.starts_with("func ") {
                let before_paren: String = t
                    .split('(')
                    .next()
                    .unwrap_or("")
                    .trim_start_matches("func ")
                    .trim()
                    .to_string();
                let name = if let Some(pos) = t.find(") ") {
                    let after = &t[pos + 2..];
                    let before_rest: String = after
                        .split('(')
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    before_rest
                } else {
                    before_paren
                };
                if is_ident(&name) {
                    out.push((name, "fn"));
                }
            }
            if let Some(n) = find_sym_in_windows(&w, "type") {
                let kind = if t.contains("struct") {
                    "struct"
                } else if t.contains("interface") {
                    "interface"
                } else {
                    "type"
                };
                out.push((n, kind));
            }
        }
        _ => {
            // c / cpp / java / csharp / kotlin / swift / ruby / php …
            let w: Vec<String> = words(t).into_iter().map(|(s, _)| s).collect();
            for (kw, kind) in [
                ("class", "class"),
                ("struct", "struct"),
                ("enum", "enum"),
                ("interface", "interface"),
                ("namespace", "namespace"),
                ("trait", "trait"),
                ("protocol", "protocol"),
            ] {
                if let Some(n) = find_sym_in_windows(&w, kw) {
                    out.push((n, kind));
                    break;
                }
            }
            if lang == "ruby" && t.starts_with("def ") {
                if let Some(n) = w.get(1) {
                    if is_ident(n) {
                        out.push((n.clone(), "fn"));
                    }
                }
            }
            // 函数定义启发式：`返回类型 名称(args) {`
            if out.is_empty() && t.contains('(') && !t.starts_with('#') {
                let first = w.first().map(|s| s.as_str()).unwrap_or("");
                let skip = ["if", "for", "while", "switch", "return", "catch", "else", "do", "try", "elseif", "elif", "case", "sizeof"];
                if !skip.contains(&first) && !t.starts_with('@') {
                    if let Some(pos) = t.find('(') {
                        let head = t[..pos].trim_end();
                        let name: String = head
                            .chars()
                            .rev()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .collect::<String>()
                            .chars()
                            .rev()
                            .collect();
                        if is_ident(&name) && !skip.contains(&name.as_str()) {
                            out.push((name, "fn"));
                        }
                    }
                }
            }
        }
    }
    out
}

fn extract_symbols(lang: &str, content: &str) -> Vec<Sym> {
    let mut out: Vec<Sym> = Vec::new();
    for (i, line) in content.lines().enumerate() {
        if out.len() >= MAX_SYMBOLS_PER_FILE {
            break;
        }
        for (name, kind) in line_symbols(lang, line) {
            if name.len() <= 64 && out.len() < MAX_SYMBOLS_PER_FILE {
                out.push(Sym {
                    name,
                    kind,
                    line: i + 1,
                });
            }
        }
    }
    out
}

fn skip_name(name: &str) -> bool {
    SKIP_DIRS.iter().any(|d| *d == name) || name.starts_with('.')
}

fn collect_files(root: &Path, target: &Path, out: &mut Vec<PathBuf>, budget: usize, depth: usize) {
    if out.len() >= budget || depth > 16 {
        return;
    }
    let Ok(rd) = fs::read_dir(target) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if out.len() >= budget {
            return;
        }
        let p = e.path();
        let name = p
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if !skip_name(&name) {
                collect_files(root, &p, out, budget, depth + 1);
            }
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let rel = p
            .strip_prefix(root)
            .map(|x| x.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| name.clone());
        if lang_of(&rel).is_some() {
            if let Ok(m) = e.metadata() {
                if m.len() > 0 && m.len() <= MAX_FILE_BYTES {
                    out.push(p);
                }
            }
        }
    }
}

struct ScannedFile {
    rel: String,
    lang: &'static str,
    lines: usize,
    symbols: Vec<Sym>,
}

fn scan_one(root: &Path, p: &Path) -> Option<ScannedFile> {
    let rel = p
        .strip_prefix(root)
        .ok()
        .map(|x| x.to_string_lossy().replace('\\', "/"))?;
    let lang = lang_of(&rel)?;
    let bytes = fs::read(p).ok()?;
    if bytes.len() as u64 > MAX_FILE_BYTES || bytes.contains(&0u8) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines = text.lines().count();
    let symbols = extract_symbols(lang, &text);
    Some(ScannedFile {
        rel,
        lang,
        lines,
        symbols,
    })
}

fn scan_tree(root: &Path, target: &Path, budget: usize) -> (Vec<ScannedFile>, bool) {
    // safe_path 返回 canonicalize 后的路径（Windows 带 \\?\ 前缀），统一成同一形态才能 strip_prefix。
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let target = target.canonicalize().unwrap_or_else(|_| target.to_path_buf());
    let root = root.as_path();
    let target = target.as_path();
    let mut files: Vec<PathBuf> = Vec::new();
    collect_files(root, target, &mut files, budget, 0);
    let truncated = files.len() >= budget;
    let mut out: Vec<ScannedFile> = Vec::new();
    for p in files {
        if let Some(f) = scan_one(root, &p) {
            out.push(f);
        }
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    (out, truncated)
}

fn file_to_json(f: &ScannedFile) -> Json {
    let mut o = Json::obj();
    o.set("path", Json::Str(f.rel.clone()));
    o.set("lang", Json::Str(f.lang.into()));
    o.set("lines", Json::Num(f.lines as f64));
    o.set(
        "symbols",
        Json::Arr(
            f.symbols
                .iter()
                .map(|s| {
                    let mut x = Json::obj();
                    x.set("name", Json::Str(s.name.clone()));
                    x.set("kind", Json::Str(s.kind.into()));
                    x.set("line", Json::Num(s.line as f64));
                    x
                })
                .collect(),
        ),
    );
    o
}

fn build_index_json(root: &Path, files: &[ScannedFile], truncated: bool) -> Json {
    let mut langs: BTreeMap<String, usize> = BTreeMap::new();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut sym_total = 0usize;
    for f in files {
        *langs.entry(f.lang.to_string()).or_insert(0) += 1;
        sym_total += f.symbols.len();
        for s in &f.symbols {
            *kinds.entry(s.kind.to_string()).or_insert(0) += 1;
        }
    }
    let mut lj = Json::obj();
    for (k, v) in &langs {
        lj.set(k, Json::Num(*v as f64));
    }
    let mut kj = Json::obj();
    for (k, v) in &kinds {
        kj.set(k, Json::Num(*v as f64));
    }
    let mut o = Json::obj();
    o.set("schema", Json::Str(INDEX_SCHEMA.into()));
    o.set("root", Json::Str(root.display().to_string()));
    o.set("generated_at", Json::Num(now_ts()));
    o.set("file_count", Json::Num(files.len() as f64));
    o.set("symbol_count", Json::Num(sym_total as f64));
    o.set("truncated", Json::Bool(truncated));
    o.set("languages", lj);
    o.set("symbols_by_kind", kj);
    o.set(
        "files",
        Json::Arr(files.iter().map(file_to_json).collect()),
    );
    o
}

/* ------------------------------ code.index ------------------------------ */

/// `code.index`：扫描项目源码并写符号索引（写类，会弹审批）。
pub fn code_index(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let started = Instant::now();
    let rel = arg(args, "path").unwrap_or(".");
    let target = safe_path(root, rel)?;
    let budget = args
        .get("max_files")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(MAX_FILES)
        .clamp(1, 20_000);
    let (files, truncated) = scan_tree(root, &target, budget);
    if files.is_empty() {
        return Err(terr(
            "not_found",
            format!("{} 下没有找到可索引的源码文件（支持 rust/python/js/ts/go/c/cpp/java/csharp/ruby/php/kotlin/swift）", rel),
        ));
    }
    let idx = build_index_json(root, &files, truncated);
    if let Some(parent) = Path::new(INDEX_REL).parent() {
        fs::create_dir_all(root.join(parent))
            .map_err(|e| terr("io", format!("建索引目录失败：{}", e)))?;
    }
    let path = safe_new_path(root, INDEX_REL)?;
    let mut txt = idx.to_compact();
    txt.push('\n');
    fs::write(&path, txt.as_bytes()).map_err(|e| terr("io", format!("写索引失败：{}", e)))?;

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("schema", Json::Str(INDEX_SCHEMA.into()));
    out.set("index", Json::Str(INDEX_REL.into()));
    out.set("files", Json::Num(files.len() as f64));
    out.set(
        "symbols",
        Json::Num(idx.get("symbol_count").and_then(|x| x.as_f64()).unwrap_or(0.0)),
    );
    out.set(
        "languages",
        idx.get("languages").cloned().unwrap_or_else(Json::obj),
    );
    out.set(
        "symbols_by_kind",
        idx.get("symbols_by_kind").cloned().unwrap_or_else(Json::obj),
    );
    out.set("truncated", Json::Bool(truncated));
    out.set("ms", Json::Num(started.elapsed().as_millis() as f64));
    out.set(
        "note",
        Json::Str("索引已写入；用 code.search 查符号位置、code.outline 看单文件大纲、fs.grep 查内容。".into()),
    );
    Ok(out)
}

/* ------------------------------ code.search ------------------------------ */

fn load_index(root: &Path) -> Option<Json> {
    let p = root.join(INDEX_REL);
    let text = fs::read_to_string(p).ok()?;
    let v = json::parse(text.trim_start_matches('\u{feff}')).ok()?;
    if v.get("schema").and_then(|x| x.as_str()) != Some(INDEX_SCHEMA) {
        return None;
    }
    Some(v)
}

pub fn code_search(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let query = arg(args, "query")
        .ok_or_else(|| terr("bad_args", "缺少 query（符号名/文件路径关键字）"))?
        .trim()
        .to_string();
    let q = query.to_ascii_lowercase();
    let kind_f = arg(args, "kind").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
    let lang_f = arg(args, "lang").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
    let limit = args
        .get("limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let (idx, index_used) = match load_index(root) {
        Some(v) => (v, true),
        None => {
            let (files, truncated) = scan_tree(root, root, MAX_FILES);
            (build_index_json(root, &files, truncated), false)
        }
    };
    struct Hit {
        score: u8,
        path: String,
        line: usize,
        kind: String,
        name: String,
        lang: String,
    }
    let mut hits: Vec<Hit> = Vec::new();
    if let Some(files) = idx.get("files").and_then(|x| x.as_arr()) {
        for f in files {
            let path = f.get("path").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let lang = f.get("lang").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if !lang_f.is_empty() && lang != lang_f {
                continue;
            }
            // 文件路径命中：记一条 kind=file
            let p_low = path.to_ascii_lowercase();
            if p_low.contains(&q) && (kind_f.is_empty() || kind_f == "file") {
                let base = Path::new(&path)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.clone());
                hits.push(Hit {
                    score: if p_low == q { 1 } else { 4 },
                    path: path.clone(),
                    line: 1,
                    kind: "file".into(),
                    name: base,
                    lang: lang.clone(),
                });
            }
            if let Some(syms) = f.get("symbols").and_then(|x| x.as_arr()) {
                for s in syms {
                    let name = s.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    let kind = s.get("kind").and_then(|x| x.as_str()).unwrap_or("");
                    if !kind_f.is_empty() && kind != kind_f {
                        continue;
                    }
                    let n_low = name.to_ascii_lowercase();
                    let score = if n_low == q {
                        0
                    } else if n_low.starts_with(&q) {
                        1
                    } else if n_low.contains(&q) {
                        2
                    } else {
                        continue;
                    };
                    hits.push(Hit {
                        score,
                        path: path.clone(),
                        line: s.get("line").and_then(|x| x.as_f64()).unwrap_or(1.0) as usize,
                        kind: kind.to_string(),
                        name: name.to_string(),
                        lang: lang.clone(),
                    });
                }
            }
        }
    }
    hits.sort_by(|a, b| {
        a.score
            .cmp(&b.score)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
    });
    let total = hits.len();
    let arr: Vec<Json> = hits
        .into_iter()
        .take(limit)
        .map(|h| {
            let mut o = Json::obj();
            o.set("path", Json::Str(h.path));
            o.set("line", Json::Num(h.line as f64));
            o.set("kind", Json::Str(h.kind));
            o.set("name", Json::Str(h.name));
            o.set("lang", Json::Str(h.lang));
            o
        })
        .collect();
    let mut out = Json::obj();
    out.set("query", Json::Str(query));
    out.set("kind", Json::Str(kind_f));
    out.set("lang", Json::Str(lang_f));
    out.set("index_used", Json::Bool(index_used));
    out.set("total", Json::Num(total as f64));
    out.set("count", Json::Num(arr.len() as f64));
    out.set("matches", Json::Arr(arr));
    out.set(
        "hint",
        Json::Str("符号位置来自轻量索引；要看具体代码用 fs.read(path, offset 附近行) 或 fs.grep。".into()),
    );
    Ok(out)
}

/* ------------------------------ code.outline ------------------------------ */

pub fn code_outline(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| terr("bad_args", "缺少 path（项目内源码文件）"))?;
    let p = safe_path(root, rel)?;
    if p.is_dir() {
        return Err(terr("bad_args", "code.outline 需要单个文件路径；整目录请用 code.index + code.search"));
    }
    let lang = lang_of(rel)
        .ok_or_else(|| terr("bad_args", format!("不支持的文件类型：{}（只支持源码文件）", rel)))?;
    let bytes = fs::read(&p).map_err(|e| terr("io", format!("读取失败：{}", e)))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(terr("bad_args", format!("文件超过 {}KB，跳过", MAX_FILE_BYTES / 1024)));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines = text.lines().count();
    let syms = extract_symbols(lang, &text);
    let arr: Vec<Json> = syms
        .iter()
        .map(|s| {
            let mut o = Json::obj();
            o.set("name", Json::Str(s.name.clone()));
            o.set("kind", Json::Str(s.kind.into()));
            o.set("line", Json::Num(s.line as f64));
            o
        })
        .collect();
    let mut out = Json::obj();
    out.set("path", Json::Str(rel.to_string()));
    out.set("lang", Json::Str(lang.into()));
    out.set("lines", Json::Num(lines as f64));
    out.set("count", Json::Num(arr.len() as f64));
    out.set("symbols", Json::Arr(arr));
    Ok(out)
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "yuheng-codeidx-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(d.join("src")).unwrap();
        fs::create_dir_all(d.join("scripts")).unwrap();
        fs::create_dir_all(d.join("web")).unwrap();
        fs::create_dir_all(d.join("node_modules").join("pkg")).unwrap();
        fs::write(
            d.join("src/lib.rs"),
            "pub struct Engine {\n    n: usize,\n}\n\nimpl Engine {\n    pub fn start(&self) {}\n}\n\npub enum Mode { A }\npub fn helper(x: i32) -> i32 { x + 1 }\n",
        )
        .unwrap();
        fs::write(
            d.join("scripts/run.py"),
            "import os\n\nclass Runner:\n    def go(self):\n        pass\n\ndef main():\n    pass\n",
        )
        .unwrap();
        fs::write(
            d.join("web/app.js"),
            "export function boot() {}\nclass View {}\nconst handler = (e) => e;\nconst plain = 42;\n",
        )
        .unwrap();
        fs::write(d.join("node_modules/pkg/index.js"), "function ignored() {}\n").unwrap();
        d
    }

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn index_builds_symbols_and_skips_ignored_dirs() {
        let root = tmp_root("idx");
        let out = code_index(&root, &amap(&[])).unwrap();
        assert_eq!(out.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("files").and_then(|x| x.as_f64()), Some(3.0));
        assert!(root.join(INDEX_REL).is_file());
        let langs = out.get("languages").unwrap();
        assert_eq!(langs.get("rust").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(langs.get("python").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(langs.get("javascript").and_then(|x| x.as_f64()), Some(1.0));
        let idx = json::parse(&fs::read_to_string(root.join(INDEX_REL)).unwrap()).unwrap();
        let files = idx.get("files").and_then(|x| x.as_arr()).unwrap();
        assert!(!files.iter().any(|f| f.get("path").and_then(|x| x.as_str()).unwrap_or("").contains("node_modules")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn search_finds_symbols_by_name_kind_and_lang() {
        let root = tmp_root("search");
        code_index(&root, &amap(&[])).unwrap();
        let r = code_search(&root, &amap(&[("query", "helper")])).unwrap();
        assert_eq!(r.get("index_used").and_then(|x| x.as_bool()), Some(true));
        let m = &r.get("matches").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(m.get("path").and_then(|x| x.as_str()), Some("src/lib.rs"));
        assert_eq!(m.get("kind").and_then(|x| x.as_str()), Some("fn"));
        assert_eq!(m.get("line").and_then(|x| x.as_f64()), Some(10.0));

        // kind 过滤：query "e" 命中 Runner / View 两个 class，但不应混入 kind=file 的路径命中
        let klass = code_search(&root, &amap(&[("query", "e"), ("kind", "class")])).unwrap();
        assert!(klass.get("total").and_then(|x| x.as_f64()).unwrap() >= 2.0);
        let kinds: Vec<String> = klass
            .get("matches")
            .and_then(|x| x.as_arr())
            .unwrap()
            .iter()
            .filter_map(|x| x.get("kind").and_then(|y| y.as_str()).map(|s| s.to_string()))
            .collect();
        assert!(kinds.iter().all(|k| k == "class"), "kind 过滤失效：{:?}", kinds);

        let py = code_search(&root, &amap(&[("query", "run"), ("lang", "python")])).unwrap();
        let names: Vec<String> = py
            .get("matches")
            .and_then(|x| x.as_arr())
            .unwrap()
            .iter()
            .filter_map(|x| x.get("name").and_then(|y| y.as_str()).map(|s| s.to_string()))
            .collect();
        assert!(names.contains(&"Runner".to_string()) || names.contains(&"run.py".to_string()), "names={:?}", names);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn search_works_without_index_and_outline_lists_symbols() {
        let root = tmp_root("noindex");
        let r = code_search(&root, &amap(&[("query", "Engine")])).unwrap();
        assert_eq!(r.get("index_used").and_then(|x| x.as_bool()), Some(false));
        assert!(r.get("total").and_then(|x| x.as_f64()).unwrap() >= 1.0);

        let o = code_outline(&root, &amap(&[("path", "src/lib.rs")])).unwrap();
        assert_eq!(o.get("lang").and_then(|x| x.as_str()), Some("rust"));
        let syms = o.get("symbols").and_then(|x| x.as_arr()).unwrap();
        let names: Vec<&str> = syms.iter().filter_map(|s| s.get("name").and_then(|x| x.as_str())).collect();
        assert!(names.contains(&"Engine"), "names={:?}", names);
        assert!(names.contains(&"start"), "names={:?}", names);
        assert!(names.contains(&"helper"), "names={:?}", names);
        assert!(names.contains(&"Mode"), "names={:?}", names);

        let py = code_outline(&root, &amap(&[("path", "scripts/run.py")])).unwrap();
        let py_syms = py.get("symbols").and_then(|x| x.as_arr()).unwrap();
        let py_names: Vec<&str> = py_syms.iter().filter_map(|s| s.get("name").and_then(|x| x.as_str())).collect();
        assert!(py_names.contains(&"Runner"), "names={:?}", py_names);
        assert!(py_names.contains(&"go"), "names={:?}", py_names);
        assert!(py_names.contains(&"main"), "names={:?}", py_names);

        let js = code_outline(&root, &amap(&[("path", "web/app.js")])).unwrap();
        let js_syms = js.get("symbols").and_then(|x| x.as_arr()).unwrap();
        let js_names: Vec<&str> = js_syms.iter().filter_map(|s| s.get("name").and_then(|x| x.as_str())).collect();
        assert!(js_names.contains(&"boot"), "names={:?}", js_names);
        assert!(js_names.contains(&"View"), "names={:?}", js_names);
        assert!(js_names.contains(&"handler"), "names={:?}", js_names);
        assert!(!js_names.contains(&"plain"), "普通常量不应进符号：{:?}", js_names);

        // 目录不能当 outline；无源码的目录 code.index 报 not_found
        assert!(code_outline(&root, &amap(&[("path", "src")])).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
