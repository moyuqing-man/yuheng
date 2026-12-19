//! 文档输出与阅读（零第三方依赖）：
//! - `doc.render`：Markdown → md / html / txt / pdf（PDF 用标准中文 CID 字体 STSong-Light + Helvetica，
//!   不嵌入字体、体积小；常见阅读器会按标准字体名替换本机字体）；
//! - `doc.read`：读取 md/txt/html/json/csv 等文本，以及 docx/xlsx/pptx（内置 ZIP + DEFLATE 解包）
//!   与 PDF（尽力而为的文本抽取）。
//!
//! 输出规范见 `docs/输出规范.md`。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use yuheng_daemon::fsutil::{safe_new_path, safe_path};
use yuheng_daemon::json::Json;

use crate::tools::ToolError;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
}

/* ============================== Markdown 解析 ============================== */

#[derive(Debug, Clone, PartialEq)]
enum Block {
    H(usize, String),
    P(String),
    Bullet(String),
    Ordered(String),
    Code(String),
    Quote(String),
    Hr,
    Table(Vec<Vec<String>>),
}

fn is_table_sep(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.contains('-')
        && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn split_table_row(s: &str) -> Vec<String> {
    s.trim()
        .trim_matches('|')
        .split('|')
        .map(|c| c.trim().to_string())
        .collect()
}

fn flush_para(para: &mut Vec<String>, blocks: &mut Vec<Block>) {
    if !para.is_empty() {
        let text = para.join("\n").trim().to_string();
        if !text.is_empty() {
            blocks.push(Block::P(text));
        }
        para.clear();
    }
}

fn parse_markdown(md: &str) -> Vec<Block> {
    let normalized = md.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut blocks: Vec<Block> = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let t = lines[i].trim();
        if t.starts_with("```") {
            flush_para(&mut para, &mut blocks);
            let mut code: Vec<&str> = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                code.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            blocks.push(Block::Code(code.join("\n")));
            continue;
        }
        if t.is_empty() {
            flush_para(&mut para, &mut blocks);
            i += 1;
            continue;
        }
        let hash_n = t.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hash_n) && t[hash_n..].starts_with(' ') {
            flush_para(&mut para, &mut blocks);
            let rest = t[hash_n..].trim().trim_end_matches('#').trim();
            blocks.push(Block::H(hash_n.min(4), rest.to_string()));
            i += 1;
            continue;
        }
        if t == "---" || t == "***" || t == "___" {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Hr);
            i += 1;
            continue;
        }
        if t.contains('|') && i + 1 < lines.len() && is_table_sep(lines[i + 1]) {
            flush_para(&mut para, &mut blocks);
            let mut rows: Vec<Vec<String>> = Vec::new();
            rows.push(split_table_row(t));
            i += 2;
            while i < lines.len() {
                let row = lines[i].trim();
                if row.is_empty() || !row.contains('|') {
                    break;
                }
                rows.push(split_table_row(row));
                i += 1;
            }
            blocks.push(Block::Table(rows));
            continue;
        }
        if let Some(rest) = t
            .strip_prefix("- ")
            .or_else(|| t.strip_prefix("* "))
            .or_else(|| t.strip_prefix("+ "))
        {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Bullet(rest.trim().to_string()));
            i += 1;
            continue;
        }
        let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && t[digits..].starts_with(". ") {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Ordered(t[digits + 2..].trim().to_string()));
            i += 1;
            continue;
        }
        if let Some(rest) = t.strip_prefix('>') {
            flush_para(&mut para, &mut blocks);
            blocks.push(Block::Quote(rest.trim().to_string()));
            i += 1;
            continue;
        }
        para.push(t.to_string());
        i += 1;
    }
    flush_para(&mut para, &mut blocks);
    blocks
}

/* ============================== 行内格式 ============================== */

fn esc_html(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            _ => o.push(c),
        }
    }
    o
}

fn safe_url(u: &str) -> bool {
    let t = u.trim();
    let lower = t.to_ascii_lowercase();
    (t.starts_with("http://")
        || t.starts_with("https://")
        || t.starts_with("mailto:")
        || t.starts_with('#')
        || t.starts_with('/'))
        && !t.contains('"')
        && !t.contains('<')
        && !t.contains('>')
        && !lower.starts_with("javascript:")
}

fn boldify(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find("**") {
        if let Some(b) = rest[a + 2..].find("**") {
            out.push_str(&rest[..a]);
            out.push_str("<strong>");
            out.push_str(&rest[a + 2..a + 2 + b]);
            out.push_str("</strong>");
            rest = &rest[a + 2 + b + 2..];
        } else {
            break;
        }
    }
    out.push_str(rest);
    out
}

fn links_and_bold(escaped: &str) -> String {
    let mut out = String::new();
    let mut rest = escaped;
    while let Some(open) = rest.find('[') {
        if let Some(close_rel) = rest[open..].find("](") {
            let close = open + close_rel;
            if let Some(end_rel) = rest[close + 2..].find(')') {
                let end = close + 2 + end_rel;
                let text = &rest[open + 1..close];
                let url = &rest[close + 2..end];
                out.push_str(&rest[..open]);
                if safe_url(url) {
                    out.push_str(&format!(
                        "<a href=\"{}\" target=\"_blank\" rel=\"noreferrer\">{}</a>",
                        url, text
                    ));
                } else {
                    out.push_str(text);
                }
                rest = &rest[end + 1..];
                continue;
            }
        }
        out.push_str(&rest[..open + 1]);
        rest = &rest[open + 1..];
    }
    out.push_str(rest);
    boldify(&out)
}

fn inline_html(s: &str) -> String {
    let parts: Vec<&str> = s.split('`').collect();
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i % 2 == 1 {
            out.push_str("<code>");
            out.push_str(&esc_html(part));
            out.push_str("</code>");
        } else {
            out.push_str(&links_and_bold(&esc_html(part)));
        }
    }
    out
}

fn strip_links(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        if let Some(close_rel) = rest[open..].find("](") {
            let close = open + close_rel;
            if let Some(end_rel) = rest[close + 2..].find(')') {
                let end = close + 2 + end_rel;
                out.push_str(&rest[..open]);
                out.push_str(&rest[open + 1..close]);
                rest = &rest[end + 1..];
                continue;
            }
        }
        out.push_str(&rest[..open + 1]);
        rest = &rest[open + 1..];
    }
    out.push_str(rest);
    out
}

fn inline_plain(s: &str) -> String {
    let no_code = s.replace('`', "");
    strip_links(&no_code).replace("**", "")
}

/* ============================== HTML / TXT 渲染 ============================== */

const HTML_CSS: &str = r#"*{box-sizing:border-box}
body{margin:0;background:#f5f6f8;color:#1f2328;font-family:-apple-system,"Segoe UI","Microsoft YaHei","PingFang SC","Noto Sans SC",sans-serif;font-size:15px;line-height:1.75}
.doc{max-width:860px;margin:32px auto;padding:40px 48px;background:#fff;border:1px solid #e5e7eb;border-radius:12px}
h1,h2,h3,h4{line-height:1.35;margin:1.4em 0 .6em;font-weight:700}
h1{font-size:26px;margin-top:0;padding-bottom:10px;border-bottom:2px solid #1f2328}
h2{font-size:20px;padding-bottom:6px;border-bottom:1px solid #e5e7eb}
h3{font-size:17px}h4{font-size:15px}
p{margin:.65em 0}
ul,ol{margin:.5em 0;padding-left:1.6em}
li{margin:.25em 0}
code{font-family:"Cascadia Code",Consolas,"Courier New",monospace;font-size:.92em;background:#f0f2f5;padding:1px 5px;border-radius:4px}
pre{background:#0f172a;color:#e2e8f0;padding:14px 16px;border-radius:8px;overflow:auto;line-height:1.55}
pre code{background:transparent;color:inherit;padding:0;font-size:13px}
blockquote{margin:.8em 0;padding:6px 14px;border-left:4px solid #94a3b8;background:#f8fafc;color:#475569}
table{border-collapse:collapse;width:100%;margin:.9em 0;font-size:14px}
th,td{border:1px solid #d0d7de;padding:6px 10px;text-align:left;vertical-align:top}
th{background:#f3f4f6}
hr{border:0;border-top:1px solid #d0d7de;margin:1.4em 0}
a{color:#0969da;text-decoration:none}a:hover{text-decoration:underline}
.doc-foot{margin-top:28px;padding-top:10px;border-top:1px solid #e5e7eb;color:#8c959f;font-size:12px}
@media print{body{background:#fff}.doc{margin:0;border:0;border-radius:0;max-width:none;padding:0}}"#;

fn render_html_blocks(title: &str, blocks: &[Block]) -> String {
    let mut body = String::new();
    let mut i = 0usize;
    while i < blocks.len() {
        match &blocks[i] {
            Block::H(level, text) => {
                let lv = (*level).clamp(1, 4);
                body.push_str(&format!("<h{}>{}</h{}>\n", lv, inline_html(text), lv));
                i += 1;
            }
            Block::P(text) => {
                let h = inline_html(text).replace('\n', "<br>");
                body.push_str(&format!("<p>{}</p>\n", h));
                i += 1;
            }
            Block::Bullet(_) => {
                body.push_str("<ul>\n");
                while i < blocks.len() {
                    if let Block::Bullet(t) = &blocks[i] {
                        body.push_str(&format!("<li>{}</li>\n", inline_html(t)));
                        i += 1;
                    } else {
                        break;
                    }
                }
                body.push_str("</ul>\n");
            }
            Block::Ordered(_) => {
                body.push_str("<ol>\n");
                while i < blocks.len() {
                    if let Block::Ordered(t) = &blocks[i] {
                        body.push_str(&format!("<li>{}</li>\n", inline_html(t)));
                        i += 1;
                    } else {
                        break;
                    }
                }
                body.push_str("</ol>\n");
            }
            Block::Code(code) => {
                body.push_str(&format!("<pre><code>{}</code></pre>\n", esc_html(code)));
                i += 1;
            }
            Block::Quote(text) => {
                body.push_str(&format!(
                    "<blockquote>{}</blockquote>\n",
                    inline_html(text).replace('\n', "<br>")
                ));
                i += 1;
            }
            Block::Hr => {
                body.push_str("<hr>\n");
                i += 1;
            }
            Block::Table(rows) => {
                body.push_str("<table>\n");
                for (ri, row) in rows.iter().enumerate() {
                    let tag = if ri == 0 { "th" } else { "td" };
                    body.push_str("<tr>");
                    for cell in row {
                        body.push_str(&format!("<{0}>{1}</{0}>", tag, inline_html(cell)));
                    }
                    body.push_str("</tr>\n");
                }
                body.push_str("</table>\n");
                i += 1;
            }
        }
    }
    format!(
        "<!doctype html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<style>\n{}\n</style>\n</head>\n<body>\n<article class=\"doc\">\n{}\n<footer class=\"doc-foot\">由 玉衡 YUHENG doc.render 生成</footer>\n</article>\n</body>\n</html>\n",
        esc_html(title),
        HTML_CSS,
        body
    )
}

fn render_txt_blocks(blocks: &[Block]) -> String {
    let mut out = String::new();
    let mut ord = 0u32;
    for b in blocks {
        match b {
            Block::H(_, t) => {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&inline_plain(t));
                out.push_str("\n\n");
                ord = 0;
            }
            Block::P(t) => {
                out.push_str(&inline_plain(t));
                out.push_str("\n\n");
                ord = 0;
            }
            Block::Bullet(t) => {
                out.push_str("  - ");
                out.push_str(&inline_plain(t));
                out.push('\n');
            }
            Block::Ordered(t) => {
                ord += 1;
                out.push_str(&format!("  {}. {}\n", ord, inline_plain(t)));
            }
            Block::Code(c) => {
                for l in c.lines() {
                    out.push_str("    ");
                    out.push_str(l);
                    out.push('\n');
                }
                out.push('\n');
            }
            Block::Quote(t) => {
                out.push_str("  > ");
                out.push_str(&inline_plain(t));
                out.push('\n');
            }
            Block::Hr => out.push_str("--------------------\n"),
            Block::Table(rows) => {
                for r in rows {
                    let cells: Vec<String> = r.iter().map(|c| inline_plain(c)).collect();
                    out.push_str(&cells.join(" | "));
                    out.push('\n');
                }
                out.push('\n');
            }
        }
    }
    out.trim_end().to_string() + "\n"
}

/* ============================== PDF 渲染 ============================== */

const PAGE_W: f64 = 595.28;
const PAGE_H: f64 = 841.89;
const MARGIN_L: f64 = 56.0;
const MARGIN_R: f64 = 56.0;
const MARGIN_T: f64 = 60.0;
const MARGIN_B: f64 = 58.0;

/// Helvetica 字宽（AFM 千分单位），非 ASCII 按 556。
fn helv_width(ch: char) -> f64 {
    match ch {
        ' ' => 278.0,
        '!' => 278.0,
        '"' => 355.0,
        '#' => 556.0,
        '$' => 556.0,
        '%' => 889.0,
        '&' => 667.0,
        '\'' => 191.0,
        '(' => 333.0,
        ')' => 333.0,
        '*' => 389.0,
        '+' => 584.0,
        ',' => 278.0,
        '-' => 333.0,
        '.' => 278.0,
        '/' => 278.0,
        '0'..='9' => 556.0,
        ':' => 278.0,
        ';' => 278.0,
        '<' => 584.0,
        '=' => 584.0,
        '>' => 584.0,
        '?' => 556.0,
        '@' => 1015.0,
        'A' => 667.0,
        'B' => 667.0,
        'C' => 722.0,
        'D' => 722.0,
        'E' => 667.0,
        'F' => 611.0,
        'G' => 778.0,
        'H' => 722.0,
        'I' => 278.0,
        'J' => 500.0,
        'K' => 667.0,
        'L' => 556.0,
        'M' => 833.0,
        'N' => 722.0,
        'O' => 778.0,
        'P' => 667.0,
        'Q' => 778.0,
        'R' => 722.0,
        'S' => 667.0,
        'T' => 611.0,
        'U' => 722.0,
        'V' => 667.0,
        'W' => 944.0,
        'X' => 667.0,
        'Y' => 667.0,
        'Z' => 611.0,
        '[' => 278.0,
        '\\' => 278.0,
        ']' => 278.0,
        '^' => 469.0,
        '_' => 556.0,
        '`' => 333.0,
        'a' => 556.0,
        'b' => 556.0,
        'c' => 500.0,
        'd' => 556.0,
        'e' => 556.0,
        'f' => 278.0,
        'g' => 556.0,
        'h' => 556.0,
        'i' => 222.0,
        'j' => 222.0,
        'k' => 500.0,
        'l' => 222.0,
        'm' => 833.0,
        'n' => 556.0,
        'o' => 556.0,
        'p' => 556.0,
        'q' => 556.0,
        'r' => 333.0,
        's' => 500.0,
        't' => 278.0,
        'u' => 556.0,
        'v' => 500.0,
        'w' => 722.0,
        'x' => 500.0,
        'y' => 500.0,
        'z' => 500.0,
        '{' => 334.0,
        '|' => 260.0,
        '}' => 334.0,
        '~' => 584.0,
        _ => 556.0,
    }
}

fn char_width(ch: char, size: f64) -> f64 {
    if ch.is_ascii() {
        helv_width(ch) / 1000.0 * size
    } else {
        size
    }
}

fn wrap_text(text: &str, size: f64, max_w: f64) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let max_w = max_w.max(60.0);
    for raw in text.split('\n') {
        let mut tokens: Vec<String> = Vec::new();
        let mut cur_word = String::new();
        for ch in raw.chars() {
            if ch.is_ascii() && ch != ' ' {
                cur_word.push(ch);
            } else {
                if !cur_word.is_empty() {
                    tokens.push(std::mem::take(&mut cur_word));
                }
                if ch == ' ' {
                    tokens.push(" ".to_string());
                } else {
                    tokens.push(ch.to_string());
                }
            }
        }
        if !cur_word.is_empty() {
            tokens.push(cur_word);
        }
        let mut line = String::new();
        let mut w = 0.0f64;
        for tk in tokens {
            let tw: f64 = tk.chars().map(|c| char_width(c, size)).sum();
            if tk == " " {
                if line.is_empty() {
                    continue;
                }
                if w + tw > max_w {
                    lines.push(line.trim_end().to_string());
                    line.clear();
                    w = 0.0;
                } else {
                    line.push(' ');
                    w += tw;
                }
                continue;
            }
            if w + tw > max_w && !line.is_empty() {
                lines.push(line.trim_end().to_string());
                line.clear();
                w = 0.0;
            }
            if tw > max_w {
                for c in tk.chars() {
                    let cw = char_width(c, size);
                    if w + cw > max_w && !line.is_empty() {
                        lines.push(line.trim_end().to_string());
                        line.clear();
                        w = 0.0;
                    }
                    line.push(c);
                    w += cw;
                }
            } else {
                line.push_str(&tk);
                w += tw;
            }
        }
        lines.push(line.trim_end().to_string());
    }
    lines
}

#[derive(Debug, Clone)]
enum DrawCmd {
    Text { x: f64, y: f64, size: f64, text: String },
    Line { y: f64 },
}

struct PdfBuilder {
    pages: Vec<Vec<DrawCmd>>,
    y: f64,
}

impl PdfBuilder {
    fn new() -> Self {
        PdfBuilder {
            pages: vec![Vec::new()],
            y: PAGE_H - MARGIN_T,
        }
    }
    fn page_index(&self) -> usize {
        self.pages.len() - 1
    }
    fn new_page(&mut self) {
        self.pages.push(Vec::new());
        self.y = PAGE_H - MARGIN_T;
    }
    fn ensure(&mut self, need: f64) {
        if self.y - need < MARGIN_B {
            self.new_page();
        }
    }
    fn gap(&mut self, g: f64) {
        self.y -= g;
        if self.y < MARGIN_B {
            self.new_page();
        }
    }
}

fn push_wrapped(
    pb: &mut PdfBuilder,
    text: &str,
    size: f64,
    x: f64,
    max_w: f64,
    line_h: f64,
    first_prefix: Option<&str>,
    cont_prefix: Option<&str>,
) {
    let p1 = first_prefix.unwrap_or("");
    let p2 = cont_prefix.unwrap_or(p1);
    let w1: f64 = p1.chars().map(|c| char_width(c, size)).sum();
    let w2: f64 = p2.chars().map(|c| char_width(c, size)).sum();
    let prefix_w = if p1.is_empty() && p2.is_empty() {
        0.0
    } else {
        w1.max(w2)
    };
    let lines = wrap_text(text, size, max_w - prefix_w);
    for (i, ln) in lines.iter().enumerate() {
        pb.ensure(line_h);
        let (pre, pre_w) = if i == 0 { (p1, w1) } else { (p2, w2) };
        let idx = pb.page_index();
        // 前缀与正文合并成一条 Text：PDF 里同一行只产生一个 BT…ET，回读不会把列表符号拆行
        let line_text = format!("{}{}", pre, ln);
        if !line_text.is_empty() {
            pb.pages[idx].push(DrawCmd::Text {
                x,
                y: pb.y,
                size,
                text: line_text,
            });
        }
        let _ = pre_w;
        pb.y -= line_h;
    }
}

fn layout_pdf(blocks: &[Block]) -> Vec<Vec<DrawCmd>> {
    let mut pb = PdfBuilder::new();
    let body_w = PAGE_W - MARGIN_L - MARGIN_R;
    let mut ord = 0u32;
    for b in blocks {
        match b {
            Block::H(level, text) => {
                let size = match level {
                    1 => 20.0,
                    2 => 16.0,
                    3 => 13.5,
                    _ => 12.0,
                };
                pb.gap(if *level <= 2 { 6.0 } else { 3.0 });
                push_wrapped(
                    &mut pb,
                    &inline_plain(text),
                    size,
                    MARGIN_L,
                    body_w,
                    size * 1.45,
                    None,
                    None,
                );
                pb.y -= if *level == 1 { 6.0 } else { 4.0 };
                ord = 0;
            }
            Block::P(text) => {
                push_wrapped(
                    &mut pb,
                    &inline_plain(text),
                    11.0,
                    MARGIN_L,
                    body_w,
                    11.0 * 1.6,
                    None,
                    None,
                );
                pb.gap(6.0);
                ord = 0;
            }
            Block::Bullet(text) => {
                push_wrapped(
                    &mut pb,
                    &inline_plain(text),
                    11.0,
                    MARGIN_L + 8.0,
                    body_w - 8.0,
                    11.0 * 1.55,
                    Some("- "),
                    Some("  "),
                );
            }
            Block::Ordered(text) => {
                ord += 1;
                let pre = format!("{}. ", ord);
                let cont = " ".repeat(pre.len());
                push_wrapped(
                    &mut pb,
                    &inline_plain(text),
                    11.0,
                    MARGIN_L + 8.0,
                    body_w - 8.0,
                    11.0 * 1.55,
                    Some(&pre),
                    Some(&cont),
                );
            }
            Block::Code(code) => {
                for l in code.split('\n') {
                    for ln in wrap_text(l, 9.5, body_w - 16.0) {
                        pb.ensure(9.5 * 1.45);
                        if !ln.is_empty() {
                            let idx = pb.page_index();
                            pb.pages[idx].push(DrawCmd::Text {
                                x: MARGIN_L + 12.0,
                                y: pb.y,
                                size: 9.5,
                                text: ln,
                            });
                        }
                        pb.y -= 9.5 * 1.45;
                    }
                }
                pb.gap(5.0);
            }
            Block::Quote(text) => {
                push_wrapped(
                    &mut pb,
                    &inline_plain(text),
                    11.0,
                    MARGIN_L + 14.0,
                    body_w - 14.0,
                    11.0 * 1.55,
                    Some("> "),
                    Some("  "),
                );
                pb.gap(5.0);
            }
            Block::Hr => {
                pb.ensure(14.0);
                pb.y -= 6.0;
                let idx = pb.page_index();
                pb.pages[idx].push(DrawCmd::Line { y: pb.y });
                pb.y -= 8.0;
            }
            Block::Table(rows) => {
                for row in rows {
                    let line = row
                        .iter()
                        .map(|c| inline_plain(c))
                        .collect::<Vec<_>>()
                        .join("  |  ");
                    push_wrapped(&mut pb, &line, 10.0, MARGIN_L, body_w, 10.0 * 1.5, None, None);
                }
                pb.gap(5.0);
            }
        }
    }
    pb.pages
}

fn pdf_utf16_hex(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        let code = ch as u32;
        if (0x20..=0xFFFF).contains(&code) && !(0xD800..=0xDFFF).contains(&code) {
            out.push_str(&format!("{:04X}", code));
        } else {
            out.push_str("003F");
        }
    }
    out
}

fn pdf_escape_literal(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '(' => o.push_str("\\("),
            ')' => o.push_str("\\)"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7E => o.push('?'),
            c => o.push(c),
        }
    }
    o
}

fn emit_run(ops: &mut String, run: &str, ascii: bool, size: f64, y: f64, cx: &mut f64) {
    if run.is_empty() {
        return;
    }
    let w: f64 = run.chars().map(|c| char_width(c, size)).sum();
    if ascii {
        ops.push_str(&format!(
            "/F1 {:.2} Tf 1 0 0 1 {:.2} {:.2} Tm ({}) Tj\n",
            size,
            *cx,
            y,
            pdf_escape_literal(run)
        ));
    } else {
        ops.push_str(&format!(
            "/F2 {:.2} Tf 1 0 0 1 {:.2} {:.2} Tm <{}> Tj\n",
            size,
            *cx,
            y,
            pdf_utf16_hex(run)
        ));
    }
    *cx += w;
}

fn draw_cmd_ops(cmd: &DrawCmd) -> String {
    match cmd {
        DrawCmd::Line { y } => format!(
            "0.75 0.75 0.75 RG 0.7 w {} {:.2} m {} {:.2} l S\n",
            MARGIN_L,
            y,
            PAGE_W - MARGIN_R,
            y
        ),
        DrawCmd::Text { x, y, size, text } => {
            let mut ops = String::from("BT\n");
            let mut cx = *x;
            let mut run = String::new();
            let mut run_ascii: Option<bool> = None;
            for ch in text.chars() {
                let ascii = ch.is_ascii() && (' '..='~').contains(&ch);
                if run_ascii.is_none() {
                    run_ascii = Some(ascii);
                }
                if run_ascii != Some(ascii) {
                    emit_run(&mut ops, &run, run_ascii.unwrap_or(true), *size, *y, &mut cx);
                    run.clear();
                    run_ascii = Some(ascii);
                }
                run.push(ch);
            }
            emit_run(&mut ops, &run, run_ascii.unwrap_or(true), *size, *y, &mut cx);
            ops.push_str("ET\n");
            ops
        }
    }
}

fn render_pdf_bytes(title: &str, blocks: &[Block]) -> Vec<u8> {
    let pages = layout_pdf(blocks);
    let total = pages.len();
    let mut contents: Vec<String> = Vec::new();
    for (i, cmds) in pages.iter().enumerate() {
        let mut s = String::new();
        for cmd in cmds {
            s.push_str(&draw_cmd_ops(cmd));
        }
        let footer = format!("玉衡 YUHENG doc.render · 第 {} / {} 页", i + 1, total);
        s.push_str(&format!(
            "BT\n/F2 8.50 Tf 1 0 0 1 {:.2} 30.00 Tm <{}> Tj\nET\n",
            MARGIN_L,
            pdf_utf16_hex(&footer)
        ));
        contents.push(s);
    }
    let mut objs: Vec<Vec<u8>> = Vec::new();
    objs.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    let mut kids = String::new();
    for i in 0..total {
        kids.push_str(&format!("{} 0 R ", 8 + i * 2));
    }
    objs.push(format!("<< /Type /Pages /Kids [ {}] /Count {} >>", kids, total).into_bytes());
    let hex_title = format!("FEFF{}", pdf_utf16_hex(title));
    objs.push(format!("<< /Title <{}> /Producer (Yuheng doc.render) >>", hex_title).into_bytes());
    objs.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec());
    objs.push(b"<< /Type /Font /Subtype /Type0 /BaseFont /STSong-Light /Encoding /UniGB-UCS2-H /DescendantFonts [6 0 R] >>".to_vec());
    objs.push(b"<< /Type /Font /Subtype /CIDFontType0 /BaseFont /STSong-Light /CIDSystemInfo << /Registry (Adobe) /Ordering (GB1) /Supplement 2 >> /FontDescriptor 7 0 R /DW 1000 >>".to_vec());
    objs.push(b"<< /Type /FontDescriptor /FontName /STSong-Light /Flags 6 /FontBBox [-25 -254 1000 880] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 80 >>".to_vec());
    for (i, c) in contents.iter().enumerate() {
        let pno = 8 + i * 2;
        let cno = pno + 1;
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {:.2} {:.2}] /Resources << /Font << /F1 4 0 R /F2 5 0 R >> >> /Contents {} 0 R >>",
            PAGE_W, PAGE_H, cno
        ).into_bytes());
        let mut stream: Vec<u8> = Vec::new();
        stream.extend_from_slice(format!("<< /Length {} >>\nstream\n", c.len() + 1).as_bytes());
        stream.extend_from_slice(c.as_bytes());
        stream.extend_from_slice(b"\nendstream");
        objs.push(stream);
    }
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_pos = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objs.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        out.extend_from_slice(format!("{:010} 00000 n \n", off).as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{}\n%%EOF\n",
            objs.len() + 1,
            xref_pos
        )
        .as_bytes(),
    );
    out
}

/* ============================== DEFLATE / ZIP ============================== */

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit: u32,
    nbits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            bit: 0,
            nbits: 0,
        }
    }
    fn need(&mut self, n: u32) -> Result<(), String> {
        while self.nbits < n {
            if self.pos >= self.data.len() {
                return Err("deflate 数据提前结束".into());
            }
            self.bit |= (self.data[self.pos] as u32) << self.nbits;
            self.pos += 1;
            self.nbits += 8;
        }
        Ok(())
    }
    fn bits(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let v = self.bit & ((1u32 << n) - 1);
        self.bit >>= n;
        self.nbits -= n;
        Ok(v)
    }
    fn align(&mut self) {
        let drop = self.nbits % 8;
        self.bit >>= drop;
        self.nbits -= drop;
    }
    fn read_u8(&mut self) -> Result<u8, String> {
        self.align();
        if self.nbits >= 8 {
            let v = (self.bit & 0xFF) as u8;
            self.bit >>= 8;
            self.nbits -= 8;
            Ok(v)
        } else if self.pos < self.data.len() {
            let v = self.data[self.pos];
            self.pos += 1;
            Ok(v)
        } else {
            Err("deflate 越界".into())
        }
    }
    fn read_u16_le(&mut self) -> Result<u16, String> {
        let a = self.read_u8()? as u16;
        let b = self.read_u8()? as u16;
        Ok(a | (b << 8))
    }
}

struct Huff {
    count: [u16; 16],
    symbol: Vec<u16>,
}

fn build_huff(lengths: &[u8]) -> Result<Huff, String> {
    let mut count = [0u16; 16];
    for &l in lengths {
        if l as usize >= 16 {
            return Err("非法 huffman 码长".into());
        }
        if l > 0 {
            count[l as usize] += 1;
        }
    }
    let mut offs = [0u16; 16];
    let mut total = 0u16;
    for len in 1..16 {
        offs[len] = total;
        total += count[len];
    }
    let mut symbol = vec![0u16; total as usize];
    for (sym, &l) in lengths.iter().enumerate() {
        if l > 0 {
            let idx = offs[l as usize] as usize;
            symbol[idx] = sym as u16;
            offs[l as usize] += 1;
        }
    }
    Ok(Huff { count, symbol })
}

fn decode_huff(h: &Huff, br: &mut BitReader) -> Result<u16, String> {
    let mut code: i32 = 0;
    let mut first: i32 = 0;
    let mut index: i32 = 0;
    for len in 1..16 {
        code |= br.bits(1)? as i32;
        let cnt = h.count[len] as i32;
        if code - cnt < first {
            let i = (index + (code - first)) as usize;
            return h
                .symbol
                .get(i)
                .copied()
                .ok_or_else(|| "huffman 符号越界".to_string());
        }
        index += cnt;
        first += cnt;
        first <<= 1;
        code <<= 1;
    }
    Err("huffman 解码失败".into())
}

fn inflate_raw(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    let mut br = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let bfinal = br.bits(1)?;
        let btype = br.bits(2)?;
        match btype {
            0 => {
                br.align();
                let len = br.read_u16_le()?;
                let nlen = br.read_u16_le()?;
                if len != !nlen {
                    return Err("stored 块长度校验失败".into());
                }
                for _ in 0..len {
                    let b = br.read_u8()?;
                    out.push(b);
                    if out.len() > limit {
                        return Err("解压超出上限".into());
                    }
                }
            }
            1 | 2 => {
                let (litlen, dist) = if btype == 1 {
                    let mut ll = vec![0u8; 288];
                    for i in 0..144 {
                        ll[i] = 8;
                    }
                    for i in 144..256 {
                        ll[i] = 9;
                    }
                    for i in 256..280 {
                        ll[i] = 7;
                    }
                    for i in 280..288 {
                        ll[i] = 8;
                    }
                    let dl = vec![5u8; 32];
                    (build_huff(&ll)?, build_huff(&dl)?)
                } else {
                    let hlit = br.bits(5)? as usize + 257;
                    let hdist = br.bits(5)? as usize + 1;
                    let hclen = br.bits(4)? as usize + 4;
                    const ORDER: [usize; 19] = [
                        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                    ];
                    let mut cl = vec![0u8; 19];
                    for k in 0..hclen {
                        cl[ORDER[k]] = br.bits(3)? as u8;
                    }
                    let cl_h = build_huff(&cl)?;
                    let mut lens: Vec<u8> = Vec::with_capacity(hlit + hdist);
                    while lens.len() < hlit + hdist {
                        let sym = decode_huff(&cl_h, &mut br)?;
                        match sym {
                            0..=15 => lens.push(sym as u8),
                            16 => {
                                let prev = *lens
                                    .last()
                                    .ok_or_else(|| "重复码无前值".to_string())?;
                                let rep = 3 + br.bits(2)? as usize;
                                for _ in 0..rep {
                                    lens.push(prev);
                                }
                            }
                            17 => {
                                let rep = 3 + br.bits(3)? as usize;
                                for _ in 0..rep {
                                    lens.push(0);
                                }
                            }
                            18 => {
                                let rep = 11 + br.bits(7)? as usize;
                                for _ in 0..rep {
                                    lens.push(0);
                                }
                            }
                            _ => return Err("非法码长符号".into()),
                        }
                    }
                    if lens.len() < hlit + hdist {
                        return Err("码长表不完整".into());
                    }
                    lens.truncate(hlit + hdist);
                    (
                        build_huff(&lens[..hlit])?,
                        build_huff(&lens[hlit..])?,
                    )
                };
                loop {
                    let sym = decode_huff(&litlen, &mut br)?;
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else if sym <= 285 {
                        let idx = (sym - 257) as usize;
                        let len = LEN_BASE[idx] as usize
                            + br.bits(LEN_EXTRA[idx] as u32)? as usize;
                        let dsym = decode_huff(&dist, &mut br)? as usize;
                        if dsym >= 30 {
                            return Err("非法距离码".into());
                        }
                        let d = DIST_BASE[dsym] as usize
                            + br.bits(DIST_EXTRA[dsym] as u32)? as usize;
                        if d == 0 || d > out.len() {
                            return Err("距离越界".into());
                        }
                        for _ in 0..len {
                            let b = out[out.len() - d];
                            out.push(b);
                            if out.len() > limit {
                                return Err("解压超出上限".into());
                            }
                        }
                    } else {
                        return Err("非法长度符号".into());
                    }
                    if out.len() > limit {
                        return Err("解压超出上限".into());
                    }
                }
            }
            _ => return Err("非法块类型".into()),
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

fn inflate_zlib(data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    if data.len() < 2 {
        return Err("zlib 数据太短".into());
    }
    let cmf = data[0];
    let flg = data[1];
    if cmf & 0x0F != 8 {
        return Err("不是 deflate 压缩".into());
    }
    if ((cmf as u16) * 256 + flg as u16) % 31 != 0 {
        return Err("zlib 头校验失败".into());
    }
    inflate_raw(&data[2..], limit)
}

struct ZipEntry {
    name: String,
    method: u16,
    comp_size: usize,
    local_off: usize,
}

fn read_zip(data: &[u8]) -> Result<Vec<ZipEntry>, String> {
    if data.len() < 22 {
        return Err("不是有效 ZIP：文件太短".into());
    }
    let mut eocd = None;
    let floor = data.len().saturating_sub(65557);
    let mut i = data.len() - 22;
    loop {
        if data[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] {
            eocd = Some(i);
            break;
        }
        if i == floor || i == 0 {
            break;
        }
        i -= 1;
    }
    let e = eocd.ok_or_else(|| "不是有效 ZIP：找不到目录结束标记".to_string())?;
    let total = u16::from_le_bytes([data[e + 10], data[e + 11]]) as usize;
    let cd_off = u32::from_le_bytes([data[e + 16], data[e + 17], data[e + 18], data[e + 19]]) as usize;
    if total == 0xFFFF || cd_off == 0xFFFF_FFFF {
        return Err("暂不支持 ZIP64".into());
    }
    let mut entries = Vec::new();
    let mut p = cd_off;
    for _ in 0..total {
        if p + 46 > data.len() || data[p..p + 4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        let method = u16::from_le_bytes([data[p + 10], data[p + 11]]);
        let comp = u32::from_le_bytes([data[p + 20], data[p + 21], data[p + 22], data[p + 23]]) as usize;
        let name_len = u16::from_le_bytes([data[p + 28], data[p + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[p + 30], data[p + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[p + 32], data[p + 33]]) as usize;
        let local = u32::from_le_bytes([data[p + 42], data[p + 43], data[p + 44], data[p + 45]]) as usize;
        let nstart = p + 46;
        if nstart + name_len > data.len() {
            break;
        }
        let name = String::from_utf8_lossy(&data[nstart..nstart + name_len]).replace('\\', "/");
        entries.push(ZipEntry {
            name,
            method,
            comp_size: comp,
            local_off: local,
        });
        p = nstart + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

fn zip_read_entry(data: &[u8], e: &ZipEntry, limit: usize) -> Result<Vec<u8>, String> {
    let p = e.local_off;
    if p + 30 > data.len() || data[p..p + 4] != [0x50, 0x4b, 0x03, 0x04] {
        return Err(format!("ZIP 条目头损坏：{}", e.name));
    }
    let name_len = u16::from_le_bytes([data[p + 26], data[p + 27]]) as usize;
    let extra_len = u16::from_le_bytes([data[p + 28], data[p + 29]]) as usize;
    let start = p + 30 + name_len + extra_len;
    let Some(end) = start.checked_add(e.comp_size) else {
        return Err("ZIP 大小溢出".into());
    };
    if end > data.len() {
        return Err(format!("ZIP 条目越界：{}", e.name));
    }
    let raw = &data[start..end];
    match e.method {
        0 => Ok(raw.to_vec()),
        8 => inflate_raw(raw, limit),
        other => Err(format!("不支持的 ZIP 压缩方式 {}（{}）", other, e.name)),
    }
}

/* ============================== 文本 / XML / PDF 抽取 ============================== */

fn decode_entities(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        if let Some(semi) = after.find(';') {
            let ent = &after[1..semi];
            let rep: Option<String> = match ent {
                "amp" => Some("&".into()),
                "lt" => Some("<".into()),
                "gt" => Some(">".into()),
                "quot" => Some("\"".into()),
                "apos" | "#39" => Some("'".into()),
                "nbsp" => Some(" ".into()),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32).map(|c| c.to_string())
                }
                _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32).map(|c| c.to_string()),
                _ => None,
            };
            if let Some(r) = rep {
                out.push_str(&r);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

fn strip_html(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut skip = false;
    let mut tag_buf = String::new();
    for ch in s.chars() {
        if !in_tag && ch == '<' {
            in_tag = true;
            tag_buf.clear();
            continue;
        }
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let t = tag_buf.trim().to_ascii_lowercase();
                if t.starts_with("script") || t.starts_with("style") || t.starts_with("title") {
                    skip = true;
                }
                if t.starts_with("/script") || t.starts_with("/style") || t.starts_with("/title") {
                    skip = false;
                }
                if t.starts_with("br")
                    || t.starts_with("/p")
                    || t.starts_with("/div")
                    || t.starts_with("/h")
                    || t.starts_with("/li")
                    || t.starts_with("/tr")
                    || t.starts_with("/section")
                    || t.starts_with("/article")
                {
                    out.push('\n');
                }
            } else {
                tag_buf.push(ch);
            }
            continue;
        }
        if !skip {
            out.push(ch);
        }
    }
    let decoded = decode_entities(&out);
    let lines: Vec<String> = decoded
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect();
    lines.join("\n")
}

fn cleanup_lines(s: &str) -> String {
    let norm = s.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<String> = Vec::new();
    let mut blank = 0usize;
    for raw in norm.lines() {
        let t = raw.trim_end();
        if t.trim().is_empty() {
            blank += 1;
            if blank <= 1 && !out.is_empty() {
                out.push(String::new());
            }
        } else {
            blank = 0;
            out.push(t.to_string());
        }
    }
    while out.last().map(|l| l.is_empty()).unwrap_or(false) {
        out.pop();
    }
    out.join("\n")
}

fn collect_t_texts(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(pos) = rest.find('<') {
        let after = &rest[pos..];
        let Some(gt) = after.find('>') else { break };
        let tag = after[1..gt].trim();
        let lower = tag.to_ascii_lowercase();
        let name = lower
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        rest = &after[gt + 1..];
        if !lower.starts_with('/') && (name == "t" || name.ends_with(":t")) {
            if let Some(lt) = rest.find('<') {
                out.push_str(&decode_entities(&rest[..lt]));
                rest = &rest[lt..];
            }
        }
    }
    out
}

fn extract_docx(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        let after = &rest[lt..];
        let Some(gt) = after.find('>') else { break };
        let tag = after[1..gt].trim();
        let lower = tag.to_ascii_lowercase();
        let closing = lower.starts_with('/');
        let name = lower
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        rest = &after[gt + 1..];
        if closing && name == "w:p" {
            out.push('\n');
        } else if name == "w:tab" || name == "w:ptab" {
            out.push('\t');
        } else if !closing && (name == "w:br" || name == "w:cr") {
            out.push('\n');
        } else if !closing && name == "w:t" {
            if let Some(lt2) = rest.find('<') {
                out.push_str(&decode_entities(&rest[..lt2]));
                rest = &rest[lt2..];
            }
        }
    }
    out
}

fn extract_xlsx_shared(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<si") {
        let after = &rest[pos..];
        let Some(gt) = after.find('>') else { break };
        let tag = &after[1..gt];
        // 排除 <silly> 之类：<si> 或 <si ...>
        if !(tag == "si" || tag.starts_with("si ") || tag.starts_with("si\t") || tag.starts_with("si\n") || tag.starts_with("si\r")) {
            rest = &after[gt + 1..];
            continue;
        }
        let Some(end) = after.find("</si>") else { break };
        let inner = &after[gt + 1..end];
        out.push(collect_t_texts(inner));
        rest = &after[end + 5..];
    }
    out
}

fn collect_v_text(xml: &str) -> String {
    if let Some(a) = xml.find("<v") {
        let after = &xml[a..];
        if let Some(gt) = after.find('>') {
            if let Some(end) = after.find("</v>") {
                if end > gt {
                    return decode_entities(after[gt + 1..end].trim());
                }
            }
        }
    }
    String::new()
}

fn extract_xlsx_sheet(xml: &str, shared: &[String]) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(rp) = rest.find("<row") {
        let after = &rest[rp..];
        let Some(gt) = after.find('>') else { break };
        let Some(end) = after.find("</row>") else { break };
        let row_xml = &after[gt + 1..end];
        let mut cells: Vec<String> = Vec::new();
        let mut crel = row_xml;
        while let Some(cp) = crel.find("<c") {
            let cafter = &crel[cp..];
            // 排除 <cols> 之类：<c>、<c ...>、<c/>
            let third = cafter.as_bytes().get(2).copied().unwrap_or(b' ');
            if !matches!(third, b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/') {
                crel = &cafter[2..];
                continue;
            }
            let Some(cgt) = cafter.find('>') else { break };
            let tag = &cafter[1..cgt];
            let mut typ = "";
            if let Some(ti) = tag.find("t=\"") {
                let t2 = &tag[ti + 3..];
                if let Some(te) = t2.find('"') {
                    typ = &t2[..te];
                }
            }
            let self_closing = tag.trim_end().ends_with('/');
            if self_closing {
                cells.push(String::new());
                crel = &cafter[cgt + 1..];
                continue;
            }
            let Some(cend) = cafter.find("</c>") else {
                crel = &cafter[cgt + 1..];
                continue;
            };
            let body = &cafter[cgt + 1..cend];
            let raw = if typ == "inlineStr" {
                collect_t_texts(body)
            } else {
                collect_v_text(body)
            };
            let val = if typ == "s" {
                raw.trim()
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| shared.get(i).cloned())
                    .unwrap_or_default()
            } else {
                raw
            };
            cells.push(val);
            crel = &cafter[cend + 4..];
        }
        while cells.last().map(|s| s.trim().is_empty()).unwrap_or(false) {
            cells.pop();
        }
        if !cells.is_empty() {
            out.push_str(&cells.join("\t"));
            out.push('\n');
        }
        rest = &after[end + 6..];
    }
    out
}

fn extract_pptx_slide(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        let after = &rest[lt..];
        let Some(gt) = after.find('>') else { break };
        let tag = after[1..gt].trim();
        let lower = tag.to_ascii_lowercase();
        let closing = lower.starts_with('/');
        let name = lower
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_string();
        rest = &after[gt + 1..];
        if closing && (name == "a:p" || name == "p") {
            out.push('\n');
        } else if !closing && name == "a:t" {
            if let Some(lt2) = rest.find('<') {
                out.push_str(&decode_entities(&rest[..lt2]));
                rest = &rest[lt2..];
            }
        }
    }
    out
}

fn read_zip_doc(bytes: &[u8], kind: &str) -> Result<String, String> {
    const ENTRY_LIMIT: usize = 24 * 1024 * 1024;
    let entries = read_zip(bytes)?;
    let find = |name: &str| entries.iter().find(|e| e.name == name);
    match kind {
        "docx" => {
            let e = find("word/document.xml").ok_or("DOCX 里找不到 word/document.xml")?;
            let xml = zip_read_entry(bytes, e, ENTRY_LIMIT)?;
            let text = extract_docx(&String::from_utf8_lossy(&xml));
            Ok(cleanup_lines(&text))
        }
        "xlsx" => {
            let shared = match find("xl/sharedStrings.xml") {
                Some(e) => {
                    let x = zip_read_entry(bytes, e, ENTRY_LIMIT)?;
                    extract_xlsx_shared(&String::from_utf8_lossy(&x))
                }
                None => Vec::new(),
            };
            let mut sheets: Vec<&ZipEntry> = entries
                .iter()
                .filter(|e| e.name.starts_with("xl/worksheets/sheet") && e.name.ends_with(".xml"))
                .collect();
            sheets.sort_by(|a, b| a.name.cmp(&b.name));
            if sheets.is_empty() {
                return Err("XLSX 里找不到工作表".into());
            }
            let mut out = String::new();
            for (i, e) in sheets.iter().take(4).enumerate() {
                let x = zip_read_entry(bytes, e, ENTRY_LIMIT)?;
                let body = extract_xlsx_sheet(&String::from_utf8_lossy(&x), &shared);
                if sheets.len() > 1 {
                    out.push_str(&format!("## Sheet {}\n", i + 1));
                }
                out.push_str(&body);
                out.push('\n');
            }
            Ok(cleanup_lines(&out))
        }
        "pptx" => {
            let mut slides: Vec<&ZipEntry> = entries
                .iter()
                .filter(|e| e.name.starts_with("ppt/slides/slide") && e.name.ends_with(".xml"))
                .collect();
            slides.sort_by(|a, b| a.name.cmp(&b.name));
            if slides.is_empty() {
                return Err("PPTX 里找不到幻灯片".into());
            }
            let mut out = String::new();
            for (i, e) in slides.iter().take(30).enumerate() {
                let x = zip_read_entry(bytes, e, ENTRY_LIMIT)?;
                out.push_str(&format!("## Slide {}\n", i + 1));
                out.push_str(&extract_pptx_slide(&String::from_utf8_lossy(&x)));
                out.push('\n');
            }
            Ok(cleanup_lines(&out))
        }
        _ => Err("未知文档类型".into()),
    }
}

fn find_bytes(h: &[u8], n: &[u8]) -> Option<usize> {
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w == n)
}

fn contains_bytes(h: &[u8], n: &[u8]) -> bool {
    find_bytes(h, n).is_some()
}

fn hexval(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_pdf_hex(hex: &[u8]) -> Option<String> {
    let mut clean: Vec<u8> = hex.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() {
        return None;
    }
    if clean.len() % 2 == 1 {
        clean.push(b'0');
    }
    let mut bytes: Vec<u8> = Vec::with_capacity(clean.len() / 2);
    for pair in clean.chunks(2) {
        let hi = hexval(pair[0])?;
        let lo = hexval(pair[1])?;
        bytes.push((hi << 4) | lo);
    }
    if bytes.len() >= 2 && bytes.len() % 2 == 0 {
        let mut units: Vec<u16> = Vec::with_capacity(bytes.len() / 2);
        let mut ok = true;
        let mut printable = 0usize;
        for c in bytes.chunks(2) {
            let u = u16::from_be_bytes([c[0], c[1]]);
            if u == 0 || (0xD800..=0xDFFF).contains(&u) {
                ok = false;
                break;
            }
            if u < 0x20 && u != 0x09 && u != 0x0A && u != 0x0D {
                ok = false;
                break;
            }
            let Some(ch) = char::from_u32(u as u32) else {
                ok = false;
                break;
            };
            if !ch.is_control() {
                printable += 1;
            }
            units.push(u);
        }
        if ok && printable * 10 >= units.len() * 8 {
            let s: String = units
                .iter()
                .filter_map(|&u| char::from_u32(u as u32))
                .collect();
            return Some(s);
        }
    }
    let latin: String = bytes
        .iter()
        .map(|&b| if (0x20..0x7F).contains(&b) { b as char } else { ' ' })
        .collect();
    Some(latin)
}

fn extract_content_stream_text(data: &[u8]) -> String {
    let mut out = String::new();
    let mut pending = String::new();
    let mut i = 0usize;
    while i < data.len() {
        let b = data[i];
        match b {
            b'<' => {
                if data.get(i + 1) == Some(&b'<') {
                    i += 2;
                    continue;
                }
                if let Some(rel) = data[i + 1..].iter().position(|&x| x == b'>') {
                    let hex = &data[i + 1..i + 1 + rel];
                    if let Some(s) = decode_pdf_hex(hex) {
                        pending.push_str(&s);
                    }
                    i = i + 1 + rel + 1;
                    continue;
                }
                i += 1;
            }
            b'(' => {
                let mut j = i + 1;
                let mut depth = 1usize;
                let mut buf: Vec<u8> = Vec::new();
                while j < data.len() && depth > 0 {
                    match data[j] {
                        b'\\' => {
                            j += 1;
                            if j < data.len() {
                                match data[j] {
                                    b'n' => buf.push(b'\n'),
                                    b'r' => buf.push(b'\r'),
                                    b't' => buf.push(b'\t'),
                                    b'(' | b')' | b'\\' => buf.push(data[j]),
                                    b'0'..=b'7' => {
                                        let mut v = 0u32;
                                        let mut k = 0;
                                        while k < 3
                                            && j < data.len()
                                            && (b'0'..=b'7').contains(&data[j])
                                        {
                                            v = v * 8 + (data[j] - b'0') as u32;
                                            j += 1;
                                            k += 1;
                                        }
                                        buf.push((v & 0xFF) as u8);
                                        j -= 1;
                                    }
                                    other => buf.push(other),
                                }
                            }
                        }
                        b'(' => {
                            depth += 1;
                            buf.push(b'(');
                        }
                        b')' => {
                            depth -= 1;
                            if depth > 0 {
                                buf.push(b')');
                            }
                        }
                        x => buf.push(x),
                    }
                    j += 1;
                }
                pending.push_str(&String::from_utf8_lossy(&buf));
                i = j;
            }
            b'/' => {
                i += 1;
                while i < data.len()
                    && !matches!(
                        data[i],
                        b' ' | b'\n' | b'\r' | b'\t' | b'/' | b'[' | b']' | b'<' | b'>' | b'(' | b')'
                    )
                {
                    i += 1;
                }
            }
            b if b.is_ascii_alphabetic() || b == b'\'' || b == b'"' => {
                let start = i;
                while i < data.len()
                    && (data[i].is_ascii_alphanumeric() || data[i] == b'*' || data[i] == b'\'' || data[i] == b'"')
                {
                    i += 1;
                }
                let op = &data[start..i];
                if op == b"Tj" || op == b"TJ" || op == b"'" || op == b"\"" {
                    out.push_str(&pending);
                    pending.clear();
                } else if op == b"Td" || op == b"TD" || op == b"T*" || op == b"ET" {
                    pending.clear();
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            b if b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+') => {
                i += 1;
                while i < data.len()
                    && (data[i].is_ascii_digit() || matches!(data[i], b'.' | b'-' | b'+'))
                {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

fn extract_pdf_text(bytes: &[u8]) -> String {
    let mut streams: Vec<Vec<u8>> = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = find_bytes(&bytes[pos..], b"stream") {
        let spos = pos + rel;
        if spos >= 3 && &bytes[spos - 3..spos] == b"end" {
            pos = spos + 6;
            continue;
        }
        let win_start = spos.saturating_sub(500);
        let dict = &bytes[win_start..spos];
        let flate = contains_bytes(dict, b"/FlateDecode");
        let mut dstart = spos + 6;
        if bytes.get(dstart) == Some(&b'\r') {
            dstart += 1;
        }
        if bytes.get(dstart) == Some(&b'\n') {
            dstart += 1;
        }
        let Some(erel) = find_bytes(&bytes[dstart..], b"endstream") else {
            break;
        };
        let dend = dstart + erel;
        let mut data = &bytes[dstart..dend];
        while matches!(data.last(), Some(b'\n') | Some(b'\r')) {
            data = &data[..data.len() - 1];
        }
        if flate {
            if let Ok(dec) = inflate_zlib(data, 24 * 1024 * 1024) {
                streams.push(dec);
            }
        } else if data.len() < 2 * 1024 * 1024 {
            streams.push(data.to_vec());
        }
        pos = dend + 9;
    }
    let mut text_out = String::new();
    for st in streams {
        if !contains_bytes(&st, b"Tj") && !contains_bytes(&st, b"TJ") {
            continue;
        }
        text_out.push_str(&extract_content_stream_text(&st));
        text_out.push('\n');
    }
    cleanup_lines(&text_out)
}

/* ============================== 工具入口 ============================== */

/// `doc.render`：把 Markdown 渲染为 md / html / txt / pdf（写类，会弹审批）。
pub fn doc_render(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let out_rel = arg(args, "path")
        .ok_or_else(|| terr("bad_args", "缺少 path（输出文件路径，相对项目根，如 docs/report.pdf）"))?;
    let out_rel_norm = out_rel.replace('\\', "/");
    let ext_fmt = match out_rel_norm
        .rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("md") | Some("markdown") => Some("md"),
        Some("html") | Some("htm") => Some("html"),
        Some("txt") | Some("text") => Some("txt"),
        Some("pdf") => Some("pdf"),
        _ => None,
    };
    let fmt = match arg(args, "format").map(|s| s.to_ascii_lowercase()) {
        Some(f) if !f.is_empty() => match f.as_str() {
            "md" | "markdown" => "md".to_string(),
            "html" | "htm" => "html".to_string(),
            "txt" | "text" => "txt".to_string(),
            "pdf" => "pdf".to_string(),
            other => {
                return Err(terr(
                    "bad_args",
                    format!("不支持的输出格式：{}（可选 md / html / txt / pdf）", other),
                ))
            }
        },
        _ => match ext_fmt {
            Some(f) => f.to_string(),
            None => {
                return Err(terr(
                    "bad_args",
                    format!(
                        "无法从扩展名判断输出格式：{}（用 format= md|html|txt|pdf 指定）",
                        out_rel_norm
                    ),
                ))
            }
        },
    };
    let (md, source_kind) = if let Some(c) = args
        .get("content")
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        (
            c.replace("\r\n", "\n").replace('\r', "\n"),
            "content".to_string(),
        )
    } else if let Some(src) = arg(args, "source") {
        let p = safe_path(root, src)?;
        let text = fs::read_to_string(&p).map_err(|e| terr("io", format!("读 source 失败：{}", e)))?;
        (
            text.replace("\r\n", "\n").replace('\r', "\n"),
            format!("source:{}", src.replace('\\', "/")),
        )
    } else {
        return Err(terr(
            "bad_args",
            "需要 content（Markdown 文本）或 source（Markdown 文件路径）",
        ));
    };
    if md.len() > 512 * 1024 {
        return Err(terr("bad_args", "输入文档过大（上限 512KB）"));
    }
    let blocks = parse_markdown(&md);
    let first_h = blocks.iter().find_map(|b| {
        if let Block::H(_, t) = b {
            Some(t.clone())
        } else {
            None
        }
    });
    let title = arg(args, "title")
        .map(|s| s.to_string())
        .or(first_h)
        .unwrap_or_else(|| {
            Path::new(&out_rel_norm)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "文档".to_string())
        });
    let mut notes: Vec<String> = Vec::new();
    let bytes: Vec<u8> = match fmt.as_str() {
        "md" => {
            let mut text = md.clone();
            if let Some(t) = arg(args, "title") {
                if !text.trim_start().starts_with("# ") {
                    text = format!("# {}\n\n{}", t.trim(), text);
                }
            }
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.into_bytes()
        }
        "html" => render_html_blocks(&title, &blocks).into_bytes(),
        "txt" => {
            let mut t = render_txt_blocks(&blocks);
            if !t.ends_with('\n') {
                t.push('\n');
            }
            t.into_bytes()
        }
        "pdf" => {
            if md.chars().any(|c| (c as u32) > 0xFFFF) {
                notes.push("PDF 不支持非 BMP 字符（如 emoji），已用 ? 代替".into());
            }
            render_pdf_bytes(&title, &blocks)
        }
        _ => unreachable!(),
    };
    let target = safe_new_path(root, &out_rel_norm)?;
    if let Some(d) = target.parent() {
        fs::create_dir_all(d).map_err(|e| terr("io", format!("建目录失败：{}", e)))?;
    }
    fs::write(&target, &bytes).map_err(|e| terr("io", format!("写文件失败：{}", e)))?;
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("path", Json::Str(out_rel_norm));
    out.set("format", Json::Str(fmt.clone()));
    out.set("bytes", Json::Num(bytes.len() as f64));
    out.set("title", Json::Str(title));
    out.set("source_kind", Json::Str(source_kind));
    out.set("blocks", Json::Num(blocks.len() as f64));
    if fmt == "pdf" {
        out.set(
            "pdf_note",
            Json::Str("PDF 使用标准中文 CID 字体 STSong-Light + Helvetica（不嵌入字体、体积小）；阅读器缺中文字体时可改出 html/md".into()),
        );
    }
    out.set("spec", Json::Str("docs/输出规范.md".into()));
    if !notes.is_empty() {
        out.set(
            "notes",
            Json::Arr(notes.into_iter().map(Json::Str).collect()),
        );
    }
    Ok(out)
}

/// `doc.read`：抽取文档文本（只读）：text/html/docx/xlsx/pptx/pdf。
pub fn doc_read(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let rel = arg(args, "path")
        .ok_or_else(|| terr("bad_args", "缺少 path（要读的文档路径，相对项目根）"))?;
    let rel_norm = rel.replace('\\', "/");
    let p = safe_path(root, rel)?;
    if !p.is_file() {
        return Err(terr("bad_args", format!("不是文件：{}", rel_norm)));
    }
    let max_chars = args
        .get("max_chars")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(12000)
        .clamp(500, 60000);
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let meta = fs::metadata(&p).map_err(|e| terr("io", format!("读取文件信息失败：{}", e)))?;
    if meta.len() > 64 * 1024 * 1024 {
        return Err(terr("bad_args", "文件超过 64MB，不对它做文档抽取"));
    }
    let bytes = fs::read(&p).map_err(|e| terr("io", format!("读取失败：{}", e)))?;
    let (format, full_text, note): (&str, String, Option<String>) = match ext.as_str() {
        "md" | "markdown" | "txt" | "text" | "log" | "ini" | "toml" | "yaml" | "yml" | "json"
        | "jsonl" | "csv" | "tsv" | "sql" | "xml" => (
            "text",
            String::from_utf8_lossy(&bytes).to_string(),
            None,
        ),
        "html" | "htm" => (
            "html",
            strip_html(&String::from_utf8_lossy(&bytes)),
            None,
        ),
        "docx" => ("docx", read_zip_doc(&bytes, "docx").map_err(|e| terr("bad_args", e))?, None),
        "xlsx" => ("xlsx", read_zip_doc(&bytes, "xlsx").map_err(|e| terr("bad_args", e))?, None),
        "pptx" => ("pptx", read_zip_doc(&bytes, "pptx").map_err(|e| terr("bad_args", e))?, None),
        "pdf" => {
            let t = extract_pdf_text(&bytes);
            let note = if t.trim().is_empty() {
                Some("未能从 PDF 抽取到可读文本（可能是扫描件或特殊字体编码）；可考虑让用户提供源文件或改用 OCR".to_string())
            } else {
                Some("PDF 文本抽取为尽力而为：扫描件/特殊字体可能缺字或乱序，关键结论请回看原 PDF".to_string())
            };
            ("pdf", t, note)
        }
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => {
            return Err(terr(
                "bad_args",
                "doc.read 不读图片：看元信息用 image.info；理解图片内容需要支持视觉的模型",
            ))
        }
        other => {
            return Err(terr(
                "bad_args",
                format!(
                    "不支持的文档类型 .{}（支持 md/txt/html/json/csv/xml/docx/xlsx/pptx/pdf）",
                    other
                ),
            ))
        }
    };
    let total_chars = full_text.chars().count();
    let (text, truncated) = if total_chars > max_chars {
        (
            full_text.chars().take(max_chars).collect::<String>(),
            true,
        )
    } else {
        (full_text, false)
    };
    let chars = text.chars().count();
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("path", Json::Str(rel_norm));
    out.set("format", Json::Str(format.into()));
    out.set("chars", Json::Num(chars as f64));
    out.set("total_chars", Json::Num(total_chars as f64));
    out.set("truncated", Json::Bool(truncated));
    out.set("text", Json::Str(text));
    if let Some(n) = note {
        out.set("note", Json::Str(n));
    }
    Ok(out)
}

/* ============================== 单测 ============================== */

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "yuheng-doc-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// 测试用：写一个 stored（不压缩）ZIP，验证 ZIP 解析与 docx/xlsx/pptx 抽取。
    fn make_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        let mut central: Vec<u8> = Vec::new();
        let mut records: Vec<(usize, usize, usize)> = Vec::new(); // local_off, name_len, crc-ish 0
        for (name, data) in entries {
            let off = out.len();
            let n = name.as_bytes();
            out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&[0, 0, 0, 0]); // crc
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(n.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(n);
            out.extend_from_slice(data);
            records.push((off, n.len(), data.len()));
        }
        let cd_off = out.len();
        for (i, (name, data)) in entries.iter().enumerate() {
            let (off, nlen, _) = records[i];
            let n = name.as_bytes();
            central.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(nlen as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&(off as u32).to_le_bytes());
            central.extend_from_slice(n);
        }
        out.extend_from_slice(&central);
        let cd_size = central.len();
        out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(cd_size as u32).to_le_bytes());
        out.extend_from_slice(&(cd_off as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn markdown_parses_and_renders_html_txt() {
        let md = "# 标题\n\n段落 **加粗** 与 `code` 以及 [链接](https://example.com) 和 [坏链](javascript:alert(1))。\n\n- 甲\n- 乙\n\n1. 一\n2. 二\n\n```python\nprint('hi')\nprint('<tag>')\n```\n\n> 引用一句\n\n| 列A | 列B |\n| --- | --- |\n| 1 | 2 |\n\n---\n";
        let blocks = parse_markdown(md);
        assert!(blocks.iter().any(|b| matches!(b, Block::H(1, _))));
        assert!(blocks.iter().any(|b| matches!(b, Block::Code(_))));
        assert!(blocks.iter().any(|b| matches!(b, Block::Table(_))));
        let html = render_html_blocks("标题", &blocks);
        assert!(html.contains("<h1>标题</h1>"));
        assert!(html.contains("<strong>加粗</strong>"));
        assert!(html.contains("<code>code</code>"));
        assert!(html.contains("<a href=\"https://example.com\""));
        assert!(!html.contains("javascript:alert"), "危险链接不应出现在 href：{}", html);
        assert!(html.contains("<pre><code>print(&#39;hi&#39;)") || html.contains("<pre><code>print('hi')"));
        assert!(html.contains("&lt;tag&gt;"), "代码块必须 HTML 转义");
        assert!(html.contains("<table>"));
        assert!(html.contains("<blockquote>引用一句</blockquote>"));
        assert!(html.contains("<hr>"));

        let txt = render_txt_blocks(&blocks);
        assert!(txt.contains("标题"));
        assert!(txt.contains("段落 加粗 与 code 以及 链接"));
        assert!(!txt.contains("**"));
        assert!(!txt.contains("`"));
        assert!(txt.contains("print('hi')"));
    }

    #[test]
    fn pdf_renders_with_cjk_and_text_roundtrip() {
        let md = "# 测试报告\n\n这是中文段落，包含 English words 与数字 123。\n\n- 第一项\n- 第二项\n\n```\nlet x = 1;\n```\n\n| 列A | 列B |\n| --- | --- |\n| 值1 | 值2 |\n";
        let blocks = parse_markdown(md);
        let pdf = render_pdf_bytes("测试报告", &blocks);
        assert!(pdf.starts_with(b"%PDF-1.4"));
        let tail = &pdf[pdf.len().saturating_sub(64)..];
        assert!(String::from_utf8_lossy(tail).contains("%%EOF"));
        let whole = String::from_utf8_lossy(&pdf);
        assert!(whole.contains("/STSong-Light"));
        assert!(whole.contains("/UniGB-UCS2-H"));
        assert!(whole.contains("xref"));
        // 用内置抽取器把文本读回来
        let text = extract_pdf_text(&pdf);
        assert!(text.contains("测试报告"), "抽取结果：{}", text);
        assert!(text.contains("这是中文段落"), "抽取结果：{}", text);
        assert!(text.contains("English"), "抽取结果：{}", text);
        assert!(text.contains("第一项"), "抽取结果：{}", text);
        assert!(text.contains("值2"), "抽取结果：{}", text);

        // 多页：超长内容应翻页
        let long = (0..120)
            .map(|i| format!("第 {} 行：玉衡文档分页测试内容。", i))
            .collect::<Vec<_>>()
            .join("\n\n");
        let pdf2 = render_pdf_bytes("多页", &parse_markdown(&long));
        let s2 = String::from_utf8_lossy(&pdf2);
        let count = s2
            .split("/Count ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0);
        assert!(count >= 2, "应产生多页，实际 /Count = {}", count);
    }

    #[test]
    fn doc_render_and_read_text_html_and_formats() {
        let root = tmp("fmt");
        // 无扩展名且未给 format → 报错
        let e = doc_render(
            &root,
            &amap(&[("path", "out/unknown"), ("content", "# x\n")]),
        )
        .unwrap_err();
        assert_eq!(e.code, "bad_args");

        let md = "# 输出规范\n\n正文 **重点** 内容。\n";
        let r = doc_render(
            &root,
            &amap(&[("path", "docs/report.html"), ("content", md)]),
        )
        .unwrap();
        assert_eq!(r.get("format").and_then(|x| x.as_str()), Some("html"));
        let html = fs::read_to_string(root.join("docs/report.html")).unwrap();
        assert!(html.contains("<h1>输出规范</h1>"));
        assert!(html.contains("<strong>重点</strong>"));

        let r2 = doc_render(
            &root,
            &amap(&[("path", "docs/report.pdf"), ("source", "docs/report.html")]),
        );
        // 注意：source 被当 Markdown 读入（html 标签会被当文本），换用 md 源
        assert!(r2.is_ok());

        fs::write(root.join("docs/src.md"), md).unwrap();
        let r3 = doc_render(
            &root,
            &amap(&[("path", "docs/report.pdf"), ("source", "docs/src.md")]),
        )
        .unwrap();
        assert_eq!(r3.get("format").and_then(|x| x.as_str()), Some("pdf"));
        let pdf_bytes = fs::read(root.join("docs/report.pdf")).unwrap();
        assert!(pdf_bytes.starts_with(b"%PDF-1.4"));
        let back = doc_read(&root, &amap(&[("path", "docs/report.pdf")])).unwrap();
        assert_eq!(back.get("format").and_then(|x| x.as_str()), Some("pdf"));
        let text = back.get("text").and_then(|x| x.as_str()).unwrap_or("");
        assert!(text.contains("输出规范"), "PDF 回读：{}", text);
        assert!(text.contains("正文"), "PDF 回读：{}", text);

        // doc.read 文本与 HTML
        fs::write(root.join("a.txt"), "第一行\n第二行\n").unwrap();
        let t = doc_read(&root, &amap(&[("path", "a.txt")])).unwrap();
        assert!(t.get("text").and_then(|x| x.as_str()).unwrap().contains("第二行"));
        fs::write(
            root.join("p.html"),
            "<html><head><style>p{color:red}</style></head><body><h1>标题</h1><p>Hello&nbsp;世界 &amp; 朋友</p><script>alert(1)</script></body></html>",
        )
        .unwrap();
        let h = doc_read(&root, &amap(&[("path", "p.html")])).unwrap();
        let ht = h.get("text").and_then(|x| x.as_str()).unwrap();
        assert!(ht.contains("标题") && ht.contains("Hello 世界 & 朋友"), "html={}", ht);
        assert!(!ht.contains("alert"), "script 内容应被剥离：{}", ht);
        assert!(!ht.contains("color:red"));

        // 截断
        fs::write(root.join("long.txt"), "字".repeat(2000)).unwrap();
        let tr = doc_read(
            &root,
            &amap(&[("path", "long.txt"), ("max_chars", "500")]),
        )
        .unwrap();
        assert_eq!(tr.get("truncated").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(tr.get("chars").and_then(|x| x.as_f64()), Some(500.0));
        assert!(tr.get("total_chars").and_then(|x| x.as_f64()).unwrap() >= 2000.0);

        // 越界与图片：明确报错
        assert!(doc_read(&root, &amap(&[("path", "../outside.txt")])).is_err());
        fs::write(root.join("pic.png"), [137u8, 80, 78, 71]).unwrap();
        let ie = doc_read(&root, &amap(&[("path", "pic.png")])).unwrap_err();
        assert!(ie.message.contains("image.info"), "{}", ie.message);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inflate_decodes_known_vectors() {
        // "hello inflate 你好 hello hello hello" 的 zlib 压缩
        let z: Vec<u8> = (0..34)
            .map(|i| {
                let hex = "78dacb48cdc9c957c8cc4bcb492c495578b277c1d3a57b1532c0824824004418105c";
                u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()
            })
            .collect();
        let out = inflate_zlib(&z, 1024).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "hello inflate 你好 hello hello hello"
        );

        // 动态 Huffman 块（raw deflate）：重复长句
        let raw_hex = "7bded7f962e14285c8500f573f778594fc64bda2d4bc94d4228592d4e2122b85e7a3d2a3d2d4920600";
        let raw: Vec<u8> = (0..raw_hex.len() / 2)
            .map(|i| u8::from_str_radix(&raw_hex[i * 2..i * 2 + 2], 16).unwrap())
            .collect();
        let out2 = inflate_raw(&raw, 4096).unwrap();
        assert_eq!(
            String::from_utf8(out2).unwrap(),
            "玉衡 YUHENG doc.render test: ".repeat(20)
        );
    }

    #[test]
    fn zip_docx_xlsx_pptx_extract_without_external_deps() {
        let root = tmp("zip");
        let docx = make_stored_zip(&[(
            "word/document.xml",
            "<w:document xmlns:w=\"x\"><w:body><w:p><w:r><w:t>你好 Docx</w:t></w:r></w:p><w:p><w:r><w:t>Second paragraph</w:t></w:r></w:p></w:body></w:document>".as_bytes(),
        )]);
        fs::write(root.join("a.docx"), &docx).unwrap();
        let d = doc_read(&root, &amap(&[("path", "a.docx")])).unwrap();
        assert_eq!(d.get("format").and_then(|x| x.as_str()), Some("docx"));
        let dt = d.get("text").and_then(|x| x.as_str()).unwrap();
        assert!(dt.contains("你好 Docx"), "docx={}", dt);
        assert!(dt.contains("Second paragraph"), "docx={}", dt);

        let xlsx = make_stored_zip(&[
            (
                "xl/sharedStrings.xml",
                "<sst><si><t>姓名</t></si><si><t>张三</t></si></sst>".as_bytes(),
            ),
            (
                "xl/worksheets/sheet1.xml",
                "<worksheet><sheetData><row r=\"1\"><c r=\"A1\" t=\"s\"><v>0</v></c><c r=\"B1\" t=\"s\"><v>1</v></c></row><row r=\"2\"><c r=\"A2\"><v>42</v></c><c r=\"B2\" t=\"inlineStr\"><is><t>行内</t></is></c></row></sheetData></worksheet>".as_bytes(),
            ),
        ]);
        fs::write(root.join("a.xlsx"), &xlsx).unwrap();
        let x = doc_read(&root, &amap(&[("path", "a.xlsx")])).unwrap();
        let xt = x.get("text").and_then(|x| x.as_str()).unwrap();
        assert!(xt.contains("姓名\t张三"), "xlsx={}", xt);
        assert!(xt.contains("42\t行内"), "xlsx={}", xt);

        let pptx = make_stored_zip(&[(
            "ppt/slides/slide1.xml",
            "<p:sld xmlns:p=\"p\" xmlns:a=\"a\"><p:cSld><a:p><a:r><a:t>第一页标题</a:t></a:r></a:p></p:cSld></p:sld>".as_bytes(),
        )]);
        fs::write(root.join("a.pptx"), &pptx).unwrap();
        let p = doc_read(&root, &amap(&[("path", "a.pptx")])).unwrap();
        let pt = p.get("text").and_then(|x| x.as_str()).unwrap();
        assert!(pt.contains("Slide 1"), "pptx={}", pt);
        assert!(pt.contains("第一页标题"), "pptx={}", pt);
        let _ = fs::remove_dir_all(&root);
    }
}
