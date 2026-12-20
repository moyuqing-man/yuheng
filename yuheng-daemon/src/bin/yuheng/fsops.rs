//! 内核文件手脚（M1）：精确编辑 / 检索 / 通配 / 移动 / 删除。
//!
//! 边界与既有 fs.* 一致：路径一律相对项目根，越界即拒；写类动作先备份再落地并记审计。
//! 零依赖：正则与 glob 都是本文件里的小实现（只覆盖检索够用的子集），不引第三方 crate。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::fsutil::{backup_before_write, mtime_secs, safe_new_path, safe_path};
use yuheng_daemon::json::Json;
use yuheng_daemon::security::sha256_hex;

use crate::audit;
use crate::tools::ToolError;

/// 检索/通配默认跳过的目录：构建产物、依赖、缓存与内核自己的运行痕迹。
const IGNORED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "__pycache__",
    ".git",
    ".yuheng",
    "runs",
    ".venv",
    "venv",
    ".next",
];

/// 单文件读取上限：再大就不做文本检索，避免一条 grep 把内存吃光。
const MAX_SCAN_BYTES: u64 = 2 * 1024 * 1024;
/// 遍历文件数上限。
const MAX_WALK_FILES: usize = 20000;
/// 递归删除时允许备份的文件数上限。
const MAX_RM_BACKUPS: usize = 500;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key).map(|s| s.as_str()).filter(|s| !s.trim().is_empty())
}

fn arg_or<'a>(args: &'a HashMap<String, String>, key: &str, default: &'a str) -> &'a str {
    arg(args, key).unwrap_or(default)
}

fn arg_bool(args: &HashMap<String, String>, key: &str, default: bool) -> bool {
    match arg(args, key) {
        Some(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        None => default,
    }
}

fn arg_usize(args: &HashMap<String, String>, key: &str, default: usize) -> usize {
    arg(args, key).and_then(|s| s.trim().parse().ok()).unwrap_or(default)
}

fn rel_str(root: &Path, p: &Path) -> String {
    let strip = |base: &Path| -> Option<String> {
        p.strip_prefix(base)
            .ok()
            .map(|r| r.to_string_lossy().replace('\\', "/"))
    };
    strip(root)
        .or_else(|| root.canonicalize().ok().and_then(|c| strip(&c)))
        .unwrap_or_else(|| p.to_string_lossy().replace('\\', "/"))
}

fn reader_of<'a>(args: &'a HashMap<String, String>) -> &'a str {
    args.get("reader")
        .or_else(|| args.get("agent"))
        .map(|s| s.as_str())
        .unwrap_or("")
}

fn line_of(text: &str, byte_idx: usize) -> usize {
    text[..byte_idx.min(text.len())].bytes().filter(|b| *b == b'\n').count() + 1
}

/* ------------------------------ 迷你正则 ------------------------------ */

#[derive(Debug, Clone)]
enum ClassItem {
    Ch(char),
    Range(char, char),
    Digit,
    Word,
    Space,
}

#[derive(Debug, Clone)]
enum Node {
    Char(char),
    Any,
    Class { neg: bool, items: Vec<ClassItem> },
    Start,
    End,
    Boundary(bool),
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Rep {
        node: Box<Node>,
        min: usize,
        max: Option<usize>,
    },
}

/// grep 用的零依赖正则：字面量 / . / \d \w \s（含大写取反）/ 字符类 / 分组 / 或 /
/// 量词 * + ? {m} {m,} {m,n} / 锚点 ^ $ / 词边界 \b \B。
pub struct Regex {
    root: Node,
}

struct Parser {
    c: Vec<char>,
    i: usize,
}

impl Parser {
    fn new(pattern: &str) -> Parser {
        Parser {
            c: pattern.chars().collect(),
            i: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek();
        if ch.is_some() {
            self.i += 1;
        }
        ch
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut alts = vec![self.parse_seq()?];
        while self.peek() == Some('|') {
            self.i += 1;
            alts.push(self.parse_seq()?);
        }
        Ok(if alts.len() == 1 {
            alts.pop().unwrap()
        } else {
            Node::Alt(alts)
        })
    }

    fn parse_seq(&mut self) -> Result<Node, String> {
        let mut seq: Vec<Node> = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == ')' || ch == '|' {
                break;
            }
            let atom = self.parse_atom()?;
            seq.push(self.parse_quant(atom)?);
        }
        Ok(Node::Seq(seq))
    }

    fn parse_quant(&mut self, atom: Node) -> Result<Node, String> {
        let mut node = atom;
        loop {
            match self.peek() {
                Some('*') => {
                    self.i += 1;
                    node = Node::Rep {
                        node: Box::new(node),
                        min: 0,
                        max: None,
                    };
                }
                Some('+') => {
                    self.i += 1;
                    node = Node::Rep {
                        node: Box::new(node),
                        min: 1,
                        max: None,
                    };
                }
                Some('?') => {
                    self.i += 1;
                    node = Node::Rep {
                        node: Box::new(node),
                        min: 0,
                        max: Some(1),
                    };
                }
                Some('{') => match self.try_brace() {
                    Some((min, max, used)) => {
                        self.i += used;
                        node = Node::Rep {
                            node: Box::new(node),
                            min,
                            max,
                        };
                    }
                    None => break,
                },
                _ => break,
            }
        }
        Ok(node)
    }

    /// `{m}` / `{m,}` / `{m,n}`：不像量词就返回 None，由调用方当字面量处理。
    fn try_brace(&self) -> Option<(usize, Option<usize>, usize)> {
        let mut j = self.i;
        if self.c.get(j) != Some(&'{') {
            return None;
        }
        j += 1;
        let start = j;
        while self.c.get(j).map_or(false, |c| c.is_ascii_digit()) {
            j += 1;
        }
        if j == start {
            return None;
        }
        let min: usize = self.c[start..j].iter().collect::<String>().parse().ok()?;
        let mut max = Some(min);
        if self.c.get(j) == Some(&',') {
            j += 1;
            let s2 = j;
            while self.c.get(j).map_or(false, |c| c.is_ascii_digit()) {
                j += 1;
            }
            max = if j == s2 {
                None
            } else {
                Some(self.c[s2..j].iter().collect::<String>().parse().ok()?)
            };
        }
        if self.c.get(j) != Some(&'}') {
            return None;
        }
        Some((min, max, j + 1 - self.i))
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let ch = self.next().ok_or_else(|| "正则结尾不完整".to_string())?;
        match ch {
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Start),
            '$' => Ok(Node::End),
            '[' => self.parse_class(),
            '(' => {
                if self.peek() == Some('?') {
                    self.i += 1;
                    if self.peek() == Some(':') {
                        self.i += 1;
                    } else {
                        return Err("只支持 (?:...) 这种分组写法".into());
                    }
                }
                let inner = self.parse_alt()?;
                if self.next() != Some(')') {
                    return Err("括号没有闭合".into());
                }
                Ok(inner)
            }
            '\\' => self.parse_escape(),
            '*' | '+' | '?' => Err(format!("量词 {} 前面没有内容", ch)),
            ')' => Err("多余的 )".into()),
            ']' | '}' => Ok(Node::Char(ch)),
            '{' => Ok(Node::Char('{')),
            c => Ok(Node::Char(c)),
        }
    }

    fn parse_escape(&mut self) -> Result<Node, String> {
        let ch = self
            .next()
            .ok_or_else(|| "转义符后面缺字符".to_string())?;
        let class = |neg: bool, item: ClassItem| Node::Class {
            neg,
            items: vec![item],
        };
        Ok(match ch {
            'd' => class(false, ClassItem::Digit),
            'D' => class(true, ClassItem::Digit),
            'w' => class(false, ClassItem::Word),
            'W' => class(true, ClassItem::Word),
            's' => class(false, ClassItem::Space),
            'S' => class(true, ClassItem::Space),
            'b' => Node::Boundary(true),
            'B' => Node::Boundary(false),
            'n' => Node::Char('\n'),
            't' => Node::Char('\t'),
            'r' => Node::Char('\r'),
            other => Node::Char(other),
        })
    }

    fn parse_class(&mut self) -> Result<Node, String> {
        let mut neg = false;
        if self.peek() == Some('^') {
            self.i += 1;
            neg = true;
        }
        let mut items: Vec<ClassItem> = Vec::new();
        let mut closed = false;
        while let Some(ch) = self.peek() {
            if ch == ']' {
                self.i += 1;
                closed = true;
                break;
            }
            if ch == '\\' {
                self.i += 1;
                let e = self.next().ok_or_else(|| "字符类里的转义不完整".to_string())?;
                items.push(match e {
                    'd' => ClassItem::Digit,
                    'w' => ClassItem::Word,
                    's' => ClassItem::Space,
                    other => ClassItem::Ch(other),
                });
                continue;
            }
            self.i += 1;
            if self.peek() == Some('-') && self.c.get(self.i + 1).map_or(false, |x| *x != ']') {
                self.i += 1;
                let hi = self
                    .next()
                    .ok_or_else(|| "字符类区间不完整".to_string())?;
                items.push(ClassItem::Range(ch, hi));
            } else {
                items.push(ClassItem::Ch(ch));
            }
        }
        if !closed {
            return Err("字符类没有闭合".into());
        }
        if items.is_empty() {
            return Err("字符类为空".into());
        }
        Ok(Node::Class { neg, items })
    }
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Regex, String> {
        let mut p = Parser::new(pattern);
        let root = p.parse_alt()?;
        if p.i < p.c.len() {
            return Err("多余的 )".into());
        }
        Ok(Regex { root })
    }

    /// 返回首个匹配的起始字符下标；没有命中返回 None。
    pub fn find(&self, line: &str, icase: bool) -> Option<usize> {
        let chars: Vec<char> = line.chars().collect();
        for start in 0..=chars.len() {
            let mut m = Matcher {
                s: &chars,
                icase,
                steps: 0,
                budget: 400_000,
            };
            let mut ends: Vec<usize> = Vec::new();
            m.run(&self.root, start, &mut ends);
            if !ends.is_empty() {
                return Some(start);
            }
            if m.steps >= m.budget {
                return None;
            }
        }
        None
    }

    #[cfg(test)]
    pub fn is_match(&self, line: &str, icase: bool) -> bool {
        self.find(line, icase).is_some()
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

struct Matcher<'a> {
    s: &'a [char],
    icase: bool,
    steps: usize,
    budget: usize,
}

impl<'a> Matcher<'a> {
    fn eq(&self, a: char, b: char) -> bool {
        if self.icase {
            a.to_ascii_lowercase() == b.to_ascii_lowercase()
        } else {
            a == b
        }
    }

    fn run(&mut self, n: &Node, pos: usize, out: &mut Vec<usize>) {
        self.steps += 1;
        if self.steps > self.budget {
            return;
        }
        match n {
            Node::Char(c) => {
                if pos < self.s.len() && self.eq(*c, self.s[pos]) {
                    out.push(pos + 1);
                }
            }
            Node::Any => {
                if pos < self.s.len() && self.s[pos] != '\n' {
                    out.push(pos + 1);
                }
            }
            Node::Class { neg, items } => {
                if pos < self.s.len() {
                    let c = self.s[pos];
                    let hit = items.iter().any(|it| match it {
                        ClassItem::Ch(x) => self.eq(*x, c),
                        ClassItem::Range(a, b) => {
                            if self.icase {
                                let lc = c.to_ascii_lowercase();
                                a.to_ascii_lowercase() <= lc && lc <= b.to_ascii_lowercase()
                            } else {
                                *a <= c && c <= *b
                            }
                        }
                        ClassItem::Digit => c.is_ascii_digit(),
                        ClassItem::Word => is_word(c),
                        ClassItem::Space => c.is_whitespace(),
                    });
                    if hit != *neg {
                        out.push(pos + 1);
                    }
                }
            }
            Node::Start => {
                if pos == 0 {
                    out.push(pos);
                }
            }
            Node::End => {
                if pos == self.s.len() {
                    out.push(pos);
                }
            }
            Node::Boundary(want) => {
                let before = pos > 0 && is_word(self.s[pos - 1]);
                let after = pos < self.s.len() && is_word(self.s[pos]);
                if (before != after) == *want {
                    out.push(pos);
                }
            }
            Node::Seq(items) => {
                let mut cur = vec![pos];
                for item in items {
                    let mut next: Vec<usize> = Vec::new();
                    for p in &cur {
                        self.run(item, *p, &mut next);
                    }
                    next.sort_unstable();
                    next.dedup();
                    if next.is_empty() {
                        return;
                    }
                    cur = next;
                }
                for p in cur {
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
            Node::Alt(alts) => {
                for a in alts {
                    self.run(a, pos, out);
                }
            }
            Node::Rep { node, min, max } => {
                if *min == 0 && !out.contains(&pos) {
                    out.push(pos);
                }
                let mut frontier = vec![pos];
                let mut count = 0usize;
                loop {
                    if let Some(m) = max {
                        if count >= *m {
                            break;
                        }
                    }
                    let mut next: Vec<usize> = Vec::new();
                    for p in &frontier {
                        let mut ends: Vec<usize> = Vec::new();
                        self.run(node, *p, &mut ends);
                        for e in ends {
                            // 空匹配不推进位置，避免死循环
                            if e > *p && !next.contains(&e) {
                                next.push(e);
                            }
                        }
                    }
                    if next.is_empty() {
                        break;
                    }
                    count += 1;
                    if count >= *min {
                        for e in &next {
                            if !out.contains(e) {
                                out.push(*e);
                            }
                        }
                    }
                    frontier = next;
                    if count > 4096 {
                        break;
                    }
                }
            }
        }
    }
}

/* ------------------------------ glob ------------------------------ */

/// 路径通配：`*` 不跨目录、`?` 单字符、`**` 跨任意层目录。
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let p_norm = pattern.replace('\\', "/");
    let t_norm = path.replace('\\', "/");
    let pat: Vec<&str> = p_norm.split('/').filter(|s| !s.is_empty()).collect();
    let target: Vec<&str> = t_norm.split('/').filter(|s| !s.is_empty()).collect();
    fn go(pat: &[&str], target: &[&str]) -> bool {
        if pat.is_empty() {
            return target.is_empty();
        }
        if pat[0] == "**" {
            if go(&pat[1..], target) {
                return true;
            }
            return !target.is_empty() && go(pat, &target[1..]);
        }
        if target.is_empty() || !seg_match(pat[0], target[0]) {
            return false;
        }
        go(&pat[1..], &target[1..])
    }
    fn seg_match(pat: &str, seg: &str) -> bool {
        let p: Vec<char> = pat.chars().collect();
        let s: Vec<char> = seg.chars().collect();
        fn rec(p: &[char], s: &[char]) -> bool {
            match p.first() {
                None => s.is_empty(),
                Some('*') => {
                    if rec(&p[1..], s) {
                        return true;
                    }
                    !s.is_empty() && rec(p, &s[1..])
                }
                Some('?') => !s.is_empty() && rec(&p[1..], &s[1..]),
                Some(c) => {
                    !s.is_empty()
                        && s[0].to_ascii_lowercase() == c.to_ascii_lowercase()
                        && rec(&p[1..], &s[1..])
                }
            }
        }
        rec(&p, &s)
    }
    go(&pat, &target)
}

/* ------------------------------ 遍历 ------------------------------ */

fn walk_files(base: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if out.len() >= MAX_WALK_FILES || depth > 24 {
        return;
    }
    let rd = match fs::read_dir(base) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if out.len() >= MAX_WALK_FILES {
            return;
        }
        let meta = match fs::metadata(&p) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if IGNORED_DIRS.contains(&name.as_str()) {
                continue;
            }
            // 不跟随软链接，避免走出项目根
            if meta.file_type().is_symlink() {
                continue;
            }
            walk_files(&p, out, depth + 1);
        } else if meta.is_file() {
            out.push(p);
        }
    }
}

fn collect_files(base: &Path) -> Vec<PathBuf> {
    let meta = match fs::metadata(base) {
        Ok(m) => m,
        Err(_) => return Vec::new(),
    };
    if meta.is_file() {
        return vec![base.to_path_buf()];
    }
    let mut out = Vec::new();
    walk_files(base, &mut out, 0);
    out
}

/* ------------------------------ fs.edit ------------------------------ */

/// 落点建议（软纪律）：不禁止，但新东西落在"不受保护目录"或"凭空造顶层目录"时，
/// 返回一句必须在汇报里交代的理由。不是墙，是提醒你别悄悄把东西塞进不该塞的地方。
const SCOPE_HOME_PREFIX: &[&str] = &[
    "labs/", "scratch/", "tmp/", "work/", "runs/", "dist/", "deliverables/", "experiments/",
];
const SCOPE_OWNER_PREFIX: &[&str] = &["docs/", "tools/", "sandbox/"];

pub fn scope_note(root: &Path, rel: &str, existed: bool, acknowledged: bool) -> Option<String> {
    if existed || acknowledged {
        return None;
    }
    let norm = rel.replace('\\', "/");
    let norm = norm.trim_start_matches("./").trim_start_matches('/');
    let segments: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Some("路径为空".into());
    }
    let top = segments[0];
    if segments.len() > 1 {
        if SCOPE_HOME_PREFIX.iter().any(|p| norm.starts_with(p)) {
            return None;
        }
        if SCOPE_OWNER_PREFIX.iter().any(|p| norm.starts_with(p)) {
            return Some(format!(
                "{} 是项目公共目录（docs/tools/sandbox），新建属于「占别人的位置」。可以建，但请在汇报里说明为什么放这里、能不能改放 labs/<主题>/。",
                rel
            ));
        }
        if root.join(top).is_dir() {
            return None;
        }
        return Some(format!(
            "这次会在仓库根新开目录 {}。可以建，但请说明为什么不能在 labs/<主题>/ 下完成；事后要么归位，要么在汇报里留一句。",
            top
        ));
    }
    Some(format!(
        "这次会在仓库根直接新建文件 {}。可以建，但请说明用途与归属；不确定就先问一句。",
        rel
    ))
}

pub fn fs_edit(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| terr("bad_args", "缺少 path"))?;
    let old = arg(args, "old_string").ok_or_else(|| terr("bad_args", "缺少 old_string"))?;
    // 允许把内容替换成空串：只有 old_string 必填
    let new = args.get("new_string").map(String::as_str).unwrap_or("");
    let replace_all = arg_bool(args, "replace_all", false);
    crate::team::msg::guard_fs(reader_of(args), rel)?;
    let p = safe_path(root, rel)?;
    if !p.is_file() {
        return Err(terr("not_found", format!("不是文件：{}", rel)));
    }
    let text = fs::read_to_string(&p)
        .map_err(|e| terr("io", format!("读取失败 {}: {}", rel, e)))?;
    let mut needle = old.to_string();
    let mut crlf = false;
    if !text.contains(&needle) && text.contains("\r\n") {
        // CRLF 兼容：模型给的 old_string 通常是 \n，可直接对上 Windows 换行
        let alt = needle.replace("\r\n", "\n").replace('\n', "\r\n");
        if text.contains(&alt) {
            needle = alt;
            crlf = true;
        }
    }
    // 换了行尾口径时，替换文本也要跟着换，避免写出混合换行
    let new = if crlf {
        new.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        new.to_string()
    };
    let mut hits: Vec<usize> = Vec::new();
    let mut from = 0usize;
    while let Some(i) = text[from..].find(&needle) {
        let abs = from + i;
        hits.push(abs);
        from = abs + needle.len();
        if from > text.len() {
            break;
        }
    }
    if hits.is_empty() {
        return Err(terr(
            "not_found",
            format!(
                "{} 里没有这段原文（缩进、行尾、大小写必须与文件一致）；先用 fs.read 看当前内容再改",
                rel
            ),
        ));
    }
    if hits.len() > 1 && !replace_all {
        let lines: Vec<String> = hits.iter().take(8).map(|i| line_of(&text, *i).to_string()).collect();
        return Err(terr(
            "not_found",
            format!(
                "old_string 在 {} 命中 {} 处（第 {} 行），不唯一：加长上下文，或传 replace_all=1",
                rel,
                hits.len(),
                lines.join("、")
            ),
        ));
    }
    let before_lines = text.lines().count();
    let mutated = if replace_all {
        text.replace(&needle, &new)
    } else {
        let i = hits[0];
        let mut s = String::with_capacity(text.len() + new.len());
        s.push_str(&text[..i]);
        s.push_str(&new);
        s.push_str(&text[i + needle.len()..]);
        s
    };
    let source = match args.get("_approval_source").map(String::as_str) {
        Some("ui") => format!(
            "ui:{}",
            args.get("_approval_id").cloned().unwrap_or_default()
        ),
        Some("rule") => format!(
            "rule:{}",
            args.get("_rule_id").cloned().unwrap_or_default()
        ),
        Some(other) => other.to_string(),
        None => "cli".to_string(),
    };
    let backup = backup_before_write(root, &p, "fs.edit", &source, "overwrite");
    fs::write(&p, mutated.as_bytes())
        .map_err(|e| terr("io", format!("写入失败 {}: {}", rel, e)))?;
    let new_sha = sha256_hex(mutated.as_bytes());
    let mut preview: Vec<Json> = Vec::new();
    let first_line = line_of(&text, hits[0]);
    for (n, line) in mutated.lines().enumerate() {
        if n + 1 >= first_line && preview.len() < 3 {
            preview.push(Json::Str(format!("{}: {}", n + 1, line)));
        }
    }
    audit::log(
        root,
        "fs.edit",
        &[
            ("tool", Json::Str("fs.edit".into())),
            ("path", Json::Str(rel.to_string())),
            ("replacements", Json::Num(hits.len() as f64)),
            (
                "backup_id",
                Json::Str(backup.as_ref().map(|b| b.id.clone()).unwrap_or_default()),
            ),
            ("new_sha256", Json::Str(new_sha.clone())),
            ("approval_source", Json::Str(source)),
            ("ok", Json::Bool(true)),
        ],
    );
    let mut o = Json::obj();
    o.set("path", Json::Str(rel.to_string()));
    o.set("replacements", Json::Num(if replace_all { hits.len() as f64 } else { 1.0 }));
    o.set("changed", Json::Bool(true));
    o.set("before_lines", Json::Num(before_lines as f64));
    o.set("after_lines", Json::Num(mutated.lines().count() as f64));
    o.set("sha256", Json::Str(new_sha));
    o.set("preview", Json::Arr(preview));
    if let Some(b) = &backup {
        o.set("backup_rel", Json::Str(b.backup.clone()));
        o.set("backup_id", Json::Str(b.id.clone()));
    }
    Ok(o)
}

/* ------------------------------ fs.grep ------------------------------ */

pub fn fs_grep(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let pattern = arg(args, "pattern")
        .or_else(|| arg(args, "query"))
        .ok_or_else(|| terr("bad_args", "缺少 pattern（正则）"))?;
    let re = Regex::new(pattern).map_err(|e| terr("bad_args", format!("正则写错了：{}", e)))?;
    let icase = !arg_bool(args, "case_sensitive", true);
    let glob_filter = arg(args, "glob").unwrap_or("").trim().to_string();
    let base_rel = arg_or(args, "path", ".");
    crate::team::msg::guard_fs(reader_of(args), base_rel)?;
    let base = safe_path(root, base_rel)?;
    let context = arg_usize(args, "context", 0).min(5);
    let limit = arg_usize(args, "limit", 100).clamp(1, 500);
    let files = collect_files(&base);
    let mut matches: Vec<Json> = Vec::new();
    let mut truncated = false;
    let mut scanned = 0usize;
    'outer: for f in &files {
        let rel = rel_str(root, f);
        if !glob_filter.is_empty()
            && !glob_match(&glob_filter, &rel)
            && !glob_match(&glob_filter, f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default().as_str())
        {
            continue;
        }
        let meta = match fs::metadata(f) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.len() > MAX_SCAN_BYTES {
            continue;
        }
        let bytes = match fs::read(f) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let text = String::from_utf8_lossy(&bytes).to_string();
        scanned += 1;
        let lines: Vec<&str> = text.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            if let Some(col) = re.find(line, icase) {
                let mut row = Json::obj();
                row.set("path", Json::Str(rel.clone()));
                row.set("line", Json::Num((idx + 1) as f64));
                row.set("col", Json::Num((col + 1) as f64));
                row.set("text", Json::Str(line.chars().take(400).collect()));
                if context > 0 {
                    let lo = idx.saturating_sub(context);
                    let hi = (idx + context + 1).min(lines.len());
                    let before: Vec<Json> = lines[lo..idx]
                        .iter()
                        .map(|s| Json::Str(s.chars().take(400).collect()))
                        .collect();
                    let after: Vec<Json> = lines[idx + 1..hi]
                        .iter()
                        .map(|s| Json::Str(s.chars().take(400).collect()))
                        .collect();
                    row.set("before", Json::Arr(before));
                    row.set("after", Json::Arr(after));
                }
                matches.push(row);
                if matches.len() >= limit {
                    truncated = idx + 1 < lines.len() || files.len() > scanned;
                    break 'outer;
                }
            }
        }
    }
    let mut per_file: HashMap<String, usize> = HashMap::new();
    for m in &matches {
        if let Some(p) = m.get("path").and_then(|x| x.as_str()) {
            *per_file.entry(p.to_string()).or_insert(0) += 1;
        }
    }
    let mut o = Json::obj();
    o.set("pattern", Json::Str(pattern.to_string()));
    o.set("engine", Json::Str("regex".into()));
    o.set("case_sensitive", Json::Bool(!icase));
    o.set("scanned_files", Json::Num(scanned as f64));
    o.set("hit_files", Json::Num(per_file.len() as f64));
    o.set("total", Json::Num(matches.len() as f64));
    o.set("truncated", Json::Bool(truncated));
    o.set("matches", Json::Arr(matches));
    if glob_filter.is_empty() {
        o.set(
            "ignored_dirs",
            Json::Arr(IGNORED_DIRS.iter().map(|d| Json::Str((*d).into())).collect()),
        );
    }
    Ok(o)
}

/* ------------------------------ fs.glob ------------------------------ */

pub fn fs_glob(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let pattern = arg(args, "pattern").ok_or_else(|| terr("bad_args", "缺少 pattern，如 **/*.rs"))?;
    let base_rel = arg_or(args, "path", ".");
    crate::team::msg::guard_fs(reader_of(args), base_rel)?;
    let base = safe_path(root, base_rel)?;
    let limit = arg_usize(args, "limit", 200).clamp(1, 2000);
    let files = collect_files(&base);
    let mut rows: Vec<(f64, String, u64)> = Vec::new();
    for f in &files {
        let rel = rel_str(root, f);
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if !glob_match(pattern, &rel) && !glob_match(pattern, &name) {
            continue;
        }
        let meta = match fs::metadata(f) {
            Ok(m) => m,
            Err(_) => continue,
        };
        rows.push((mtime_secs(&meta), rel, meta.len()));
    }
    rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let total = rows.len();
    let entries: Vec<Json> = rows
        .into_iter()
        .take(limit)
        .map(|(mtime, path, size)| {
            let mut o = Json::obj();
            o.set("path", Json::Str(path));
            o.set("size", Json::Num(size as f64));
            o.set("mtime", Json::Num(mtime));
            o
        })
        .collect();
    let mut o = Json::obj();
    o.set("pattern", Json::Str(pattern.to_string()));
    o.set("root", Json::Str(base_rel.to_string()));
    o.set("total", Json::Num(total as f64));
    o.set("truncated", Json::Bool(total > entries.len()));
    o.set("matches", Json::Arr(entries));
    Ok(o)
}

/* ------------------------------ fs.mv / fs.rm ------------------------------ */

pub fn fs_mv(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let from_rel = arg(args, "from")
        .or_else(|| arg(args, "path"))
        .ok_or_else(|| terr("bad_args", "缺少 from"))?;
    let to_rel = arg(args, "to").ok_or_else(|| terr("bad_args", "缺少 to"))?;
    crate::team::msg::guard_fs(reader_of(args), from_rel)?;
    let from = safe_path(root, from_rel)?;
    let to = safe_new_path(root, to_rel)?;
    if to.exists() {
        return Err(terr(
            "bad_args",
            format!("目标已存在：{}（先 fs.rm 或换一个名字）", to_rel),
        ));
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| terr("io", format!("建目录失败 {}: {}", to_rel, e)))?;
    }
    let is_dir = from.is_dir();
    fs::rename(&from, &to).map_err(|e| terr("io", format!("移动失败：{}", e)))?;
    audit::log(
        root,
        "fs.mv",
        &[
            ("tool", Json::Str("fs.mv".into())),
            ("from", Json::Str(from_rel.to_string())),
            ("to", Json::Str(to_rel.to_string())),
            ("dir", Json::Bool(is_dir)),
            ("ok", Json::Bool(true)),
        ],
    );
    let mut o = Json::obj();
    o.set("from", Json::Str(from_rel.to_string()));
    o.set("to", Json::Str(to_rel.to_string()));
    o.set("dir", Json::Bool(is_dir));
    o.set("moved", Json::Bool(true));
    Ok(o)
}

pub fn fs_rm(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| terr("bad_args", "缺少 path"))?;
    let recursive = arg_bool(args, "recursive", false);
    crate::team::msg::guard_fs(reader_of(args), rel)?;
    let p = safe_path(root, rel)?;
    if p == root.canonicalize().unwrap_or_else(|_| root.to_path_buf()) {
        return Err(terr("path", "拒绝删除项目根"));
    }
    let mut backups: Vec<String> = Vec::new();
    let mut bytes = 0u64;
    let kind;
    if p.is_dir() {
        let mut files: Vec<PathBuf> = Vec::new();
        walk_files(&p, &mut files, 0);
        if !files.is_empty() && !recursive {
            return Err(terr(
                "bad_args",
                format!("{} 不是空目录（{} 个文件）：要整目录删就传 recursive=1", rel, files.len()),
            ));
        }
        if files.len() > MAX_RM_BACKUPS {
            return Err(terr(
                "bad_args",
                format!("目录里 {} 个文件超过一次删除上限 {}：先缩小范围", files.len(), MAX_RM_BACKUPS),
            ));
        }
        for f in &files {
            if let Some(b) = backup_before_write(root, f, "fs.rm", "cli", "delete") {
                backups.push(b.id);
            }
            bytes += fs::metadata(f).map(|m| m.len()).unwrap_or(0);
        }
        if recursive {
            fs::remove_dir_all(&p)
                .map_err(|e| terr("io", format!("删除目录失败 {}: {}", rel, e)))?;
        } else {
            fs::remove_dir(&p)
                .map_err(|e| terr("io", format!("删除空目录失败 {}: {}", rel, e)))?;
        }
        kind = "dir";
    } else {
        if let Some(b) = backup_before_write(root, &p, "fs.rm", "cli", "delete") {
            backups.push(b.id);
        }
        bytes = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        fs::remove_file(&p).map_err(|e| terr("io", format!("删除失败 {}: {}", rel, e)))?;
        kind = "file";
    }
    audit::log(
        root,
        "fs.rm",
        &[
            ("tool", Json::Str("fs.rm".into())),
            ("path", Json::Str(rel.to_string())),
            ("kind", Json::Str(kind.into())),
            ("bytes", Json::Num(bytes as f64)),
            ("backups", Json::Num(backups.len() as f64)),
            ("ok", Json::Bool(true)),
        ],
    );
    let mut o = Json::obj();
    o.set("path", Json::Str(rel.to_string()));
    o.set("deleted", Json::Str(kind.into()));
    o.set("bytes", Json::Num(bytes as f64));
    o.set("backups", Json::Num(backups.len() as f64));
    o.set(
        "backup_ids",
        Json::Arr(backups.into_iter().map(Json::Str).collect()),
    );
    Ok(o)
}

/// 新建目录（写类，会走审批）：支持多级（相当于 mkdir -p）；已存在同名目录返回 created=false，
/// 已存在同名文件则报错（不把文件当目录用）。
pub fn fs_mkdir(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path").ok_or_else(|| terr("bad_args", "缺少 path"))?;
    crate::team::msg::guard_fs(reader_of(args), rel)?;
    let p = safe_new_path(root, rel)?;
    if p.is_file() {
        return Err(terr(
            "bad_args",
            format!("已存在同名文件，不能建目录：{}", rel),
        ));
    }
    let existed = p.is_dir();
    let note = if existed {
        None
    } else {
        scope_note(root, rel, false, arg_bool(args, "allow_scope", false))
    };
    if !existed {
        fs::create_dir_all(&p)
            .map_err(|e| terr("io", format!("建目录失败 {}: {}", rel, e)))?;
    }
    audit::log(
        root,
        "fs.mkdir",
        &[
            ("tool", Json::Str("fs.mkdir".into())),
            ("path", Json::Str(rel.to_string())),
            ("created", Json::Bool(!existed)),
            ("ok", Json::Bool(true)),
        ],
    );
    let mut o = Json::obj();
    o.set("path", Json::Str(rel.to_string()));
    o.set("created", Json::Bool(!existed));
    if let Some(n) = note {
        o.set("scope_note", Json::Str(n));
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-fsops-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("src")).unwrap();
        dir
    }

    fn args(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn scope_note_asks_for_explanation_instead_of_blocking() {
        let root = tmp_root("scope");
        // 公共目录 / 新顶层目录 / 根下新文件：不禁止，但要给理由
        for soft in ["docs/新规范.md", "tools/新工具.py", "lessons/a.md", "笔记.md"] {
            assert!(scope_note(&root, soft, false, false).is_some(), "{} 应要求交代", soft);
        }
        // 自己的家（labs 等）、已有目录、改已有文件、已确认：不需要交代
        assert!(scope_note(&root, "labs/试水/a.py", false, false).is_none());
        assert!(scope_note(&root, "docs/输出规范.md", true, false).is_none());
        assert!(scope_note(&root, "docs/新规范.md", false, true).is_none());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn fs_mkdir_records_scope_note_but_still_creates() {
        let root = tmp_root("scope-mkdir");
        let out = fs_mkdir(&root, &args(&[("path", "docs/sub")])).unwrap();
        assert_eq!(out.get("created").and_then(|x| x.as_bool()), Some(true));
        assert!(out.get("scope_note").and_then(|x| x.as_str()).is_some());
        assert!(root.join("docs").join("sub").is_dir());
        let home = fs_mkdir(&root, &args(&[("path", "labs/sub")])).unwrap();
        assert!(home.get("scope_note").is_none());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn regex_subset_matches_and_anchors() {
        let re = Regex::new(r"^fn\s+[a-z_]+\(").unwrap();
        assert!(re.is_match("fn hello_world() {", false));
        assert!(!re.is_match("  fn hello_world() {", false));
        let num = Regex::new(r"\d{2,3}-\d+").unwrap();
        assert!(num.is_match("编号 123-4", false));
        assert!(!num.is_match("编号 1-4", false));
        let alt = Regex::new(r"(cat|dog)s?").unwrap();
        assert!(alt.is_match("two dogs", false));
        assert!(!alt.is_match("two cows", false));
        let class = Regex::new(r"^[A-C][^0-9]$").unwrap();
        assert!(class.is_match("Bx", false));
        assert!(!class.is_match("Dx", false));
        let word = Regex::new(r"\bToolError\b").unwrap();
        assert!(word.is_match("类型 ToolError 报错", false));
        assert!(!word.is_match("类型 ToolErrors 报错", false));
        // 大小写开关
        let re2 = Regex::new("abc").unwrap();
        assert!(!re2.is_match("ABC", false));
        assert!(re2.is_match("ABC", true));
    }

    #[test]
    fn regex_rejects_broken_patterns() {
        assert!(Regex::new("(abc").is_err());
        assert!(Regex::new("[a-").is_err());
        assert!(Regex::new("a)").is_err());
    }

    #[test]
    fn glob_handles_star_doublestar_and_question() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "src/main.rs"));
        assert!(glob_match("**/*.rs", "src/deep/main.rs"));
        assert!(glob_match("src/**/mod.rs", "src/a/b/mod.rs"));
        assert!(glob_match("src/*.rs", "src/lib.rs"));
        assert!(!glob_match("src/*.rs", "src/a/lib.rs"));
        assert!(glob_match("ma?n.rs", "main.rs"));
    }

    #[test]
    fn edit_replaces_unique_hit_and_keeps_backup() {
        let root = tmp_root("edit");
        let f = root.join("src").join("a.rs");
        fs::write(&f, "let a = 1;\nlet b = 2;\n").unwrap();
        let out = fs_edit(
            &root,
            &args(&[("path", "src/a.rs"), ("old_string", "let b = 2;"), ("new_string", "let b = 3;")]),
        )
        .unwrap();
        assert_eq!(out.get("replacements").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(fs::read_to_string(&f).unwrap(), "let a = 1;\nlet b = 3;\n");
        assert!(out.get("backup_id").and_then(|x| x.as_str()).is_some());
        let audit = crate::audit::read(&root, 10, Some("fs.edit"));
        assert_eq!(audit.get("count").and_then(|x| x.as_f64()), Some(1.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_refuses_ambiguous_and_missing_text() {
        let root = tmp_root("edit-ambiguous");
        let f = root.join("src").join("b.rs");
        fs::write(&f, "x\nx\n").unwrap();
        let e = fs_edit(
            &root,
            &args(&[("path", "src/b.rs"), ("old_string", "x"), ("new_string", "y")]),
        )
        .unwrap_err();
        assert_eq!(e.code, "not_found");
        assert!(e.message.contains("命中 2 处"));
        let out = fs_edit(
            &root,
            &args(&[
                ("path", "src/b.rs"),
                ("old_string", "x"),
                ("new_string", "y"),
                ("replace_all", "1"),
            ]),
        )
        .unwrap();
        assert_eq!(out.get("replacements").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(fs::read_to_string(&f).unwrap(), "y\ny\n");
        let miss = fs_edit(
            &root,
            &args(&[("path", "src/b.rs"), ("old_string", "zzz"), ("new_string", "q")]),
        )
        .unwrap_err();
        assert!(miss.message.contains("没有这段原文"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edit_tolerates_crlf_files() {
        let root = tmp_root("edit-crlf");
        let f = root.join("src").join("c.txt");
        fs::write(&f, "a\r\nb\r\n").unwrap();
        fs_edit(
            &root,
            &args(&[("path", "src/c.txt"), ("old_string", "a\nb"), ("new_string", "a\nB")]),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "a\r\nB\r\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn grep_finds_regex_and_skips_ignored_dirs() {
        let root = tmp_root("grep");
        fs::write(root.join("src").join("keep.rs"), "fn main() {}\n// TODO: x\n").unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::write(root.join("node_modules").join("skip.js"), "TODO: y\n").unwrap();
        let out = fs_grep(&root, &args(&[("pattern", "TODO"), ("path", ".")])).unwrap();
        assert_eq!(out.get("total").and_then(|x| x.as_f64()), Some(1.0));
        let m = out
            .get("matches")
            .and_then(|x| x.as_arr())
            .and_then(|a| a.get(0))
            .unwrap();
        assert_eq!(m.get("path").and_then(|x| x.as_str()), Some("src/keep.rs"));
        assert_eq!(m.get("line").and_then(|x| x.as_f64()), Some(2.0));
        // glob 过滤
        let only_js = fs_grep(
            &root,
            &args(&[("pattern", "TODO"), ("path", "."), ("glob", "*.js")]),
        )
        .unwrap();
        assert_eq!(only_js.get("total").and_then(|x| x.as_f64()), Some(0.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn glob_lists_by_pattern() {
        let root = tmp_root("glob");
        fs::write(root.join("src").join("a.rs"), "1").unwrap();
        fs::write(root.join("src").join("b.txt"), "2").unwrap();
        fs::create_dir_all(root.join("src").join("deep")).unwrap();
        fs::write(root.join("src").join("deep").join("c.rs"), "3").unwrap();
        let out = fs_glob(&root, &args(&[("pattern", "**/*.rs")])).unwrap();
        assert_eq!(out.get("total").and_then(|x| x.as_f64()), Some(2.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mv_and_rm_stay_inside_project() {
        let root = tmp_root("mvrm");
        fs::write(root.join("src").join("a.txt"), "hello").unwrap();
        fs_mv(&root, &args(&[("from", "src/a.txt"), ("to", "src/b.txt")])).unwrap();
        assert!(!root.join("src").join("a.txt").exists());
        assert!(root.join("src").join("b.txt").exists());
        // 越界写被拒
        let e = fs_mv(&root, &args(&[("from", "src/b.txt"), ("to", "../escape.txt")])).unwrap_err();
        assert_eq!(e.code, "path");
        // 删除先备份
        let out = fs_rm(&root, &args(&[("path", "src/b.txt")])).unwrap();
        assert_eq!(out.get("backups").and_then(|x| x.as_f64()), Some(1.0));
        assert!(!root.join("src").join("b.txt").exists());
        // 非空目录不给删
        fs::create_dir_all(root.join("src").join("box")).unwrap();
        fs::write(root.join("src").join("box").join("x"), "1").unwrap();
        let e2 = fs_rm(&root, &args(&[("path", "src/box")])).unwrap_err();
        assert!(e2.message.contains("recursive"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mkdir_creates_nested_dirs_and_rejects_bad_targets() {
        let root = tmp_root("mkdir");
        let out = fs_mkdir(&root, &args(&[("path", "docs/notes")])).unwrap();
        assert_eq!(out.get("created").and_then(|x| x.as_bool()), Some(true));
        assert!(root.join("docs").join("notes").is_dir());
        // 再建一次不报错，只是 created=false
        let again = fs_mkdir(&root, &args(&[("path", "docs/notes")])).unwrap();
        assert_eq!(again.get("created").and_then(|x| x.as_bool()), Some(false));
        // 越界被拒
        assert_eq!(
            fs_mkdir(&root, &args(&[("path", "../escape")])).unwrap_err().code,
            "path"
        );
        // 同名文件不能建目录
        fs::write(root.join("f.txt"), "x").unwrap();
        assert!(fs_mkdir(&root, &args(&[("path", "f.txt")])).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
