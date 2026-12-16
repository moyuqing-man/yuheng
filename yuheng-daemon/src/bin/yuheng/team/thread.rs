//! 群消息前文关联（PLAN_v2 §1–§15）。
//!
//! 只做确定性规则：实体抽取 → 六路召回 → 打分 → 归档/附注/升级。
//! 召回白名单硬编码在 `recall` 里：只碰群消息、共享池、决定、目标、事件索引；
//! **绝不**检索 `dm/` 与信箱，避免私聊内容经关联包泄露给全群（v1 §7.2）。

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::{self, Json};

use crate::team::{self, decision, envelope, repo, roster};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

const MAX_PACKAGE_CHARS: usize = 1200;
const MAX_QUOTE_CHARS: usize = 60;
const MAX_HISTORY_LINES: usize = 4000;
const DEFAULT_KEYWORDS: [&str; 6] = ["报价", "评审", "链接", "打样", "厚度", "公差"];

/* ------------------------------ 配置 ------------------------------ */

#[derive(Clone, Debug)]
pub struct Cfg {
    pub window_msgs: usize,
    pub window_days: f64,
    pub burst_ms: f64,
    pub segment_gap_s: f64,
    pub segment_max_msgs: usize,
    pub chain_max_hops: usize,
    pub max_candidates: usize,
    pub max_refs: usize,
    pub tau_hours: f64,
    pub upgrade: f64,
    pub annotate: f64,
    pub min_entity_hit: usize,
    pub skus: Vec<String>,
    pub parts: Vec<String>,
    pub keywords: Vec<String>,
    /// 没有任何 `config/team.json` 词表时为 true，输出里标 `degraded`
    pub from_file: bool,
}

impl Default for Cfg {
    fn default() -> Self {
        Cfg {
            window_msgs: 200,
            window_days: 7.0,
            burst_ms: 10000.0,
            segment_gap_s: 300.0,
            segment_max_msgs: 40,
            chain_max_hops: 8,
            max_candidates: 60,
            max_refs: 6,
            tau_hours: 72.0,
            upgrade: 0.45,
            annotate: 0.25,
            min_entity_hit: 1,
            skus: Vec::new(),
            parts: Vec::new(),
            keywords: DEFAULT_KEYWORDS.iter().map(|x| x.to_string()).collect(),
            from_file: false,
        }
    }
}

fn words(v: Option<&Json>) -> Vec<String> {
    v.and_then(|x| x.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|it| it.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

impl Cfg {
    pub fn load(root: &Path) -> Cfg {
        let mut cfg = Cfg::default();
        let text = match fs::read_to_string(root.join("config").join("team.json")) {
            Ok(t) => t,
            Err(_) => return cfg,
        };
        let v = match json::parse(text.trim_start_matches('\u{feff}')) {
            Ok(v) => v,
            Err(_) => return cfg,
        };
        let t = v.get("thread");
        let num = |key: &str, default: f64| -> f64 {
            t.and_then(|x| x.get(key))
                .and_then(|x| x.as_f64())
                .filter(|n| *n >= 0.0)
                .unwrap_or(default)
        };
        cfg.window_msgs = num("window_msgs", cfg.window_msgs as f64).max(1.0) as usize;
        cfg.window_days = num("window_days", cfg.window_days).max(0.0);
        cfg.burst_ms = num("burst_ms", cfg.burst_ms);
        cfg.segment_gap_s = num("segment_gap_s", cfg.segment_gap_s);
        cfg.segment_max_msgs = num("segment_max_msgs", cfg.segment_max_msgs as f64).max(1.0) as usize;
        cfg.chain_max_hops = num("chain_max_hops", cfg.chain_max_hops as f64).max(1.0) as usize;
        cfg.max_candidates = num("max_candidates", cfg.max_candidates as f64).max(1.0) as usize;
        cfg.max_refs = num("max_refs", cfg.max_refs as f64).max(1.0) as usize;
        cfg.tau_hours = num("tau_hours", cfg.tau_hours).max(1.0);
        cfg.upgrade = num("upgrade_threshold", cfg.upgrade).clamp(0.0, 1.0);
        cfg.annotate = num("annotate_threshold", cfg.annotate).clamp(0.0, 1.0);
        cfg.min_entity_hit = num("min_entity_hit", cfg.min_entity_hit as f64).max(1.0) as usize;

        let e = v.get("entities");
        let skus = words(e.and_then(|x| x.get("skus")));
        let parts = words(e.and_then(|x| x.get("parts")));
        let kw = {
            let a = words(e.and_then(|x| x.get("keywords")));
            if a.is_empty() {
                words(v.get("keywords"))
            } else {
                a
            }
        };
        if !skus.is_empty() {
            cfg.skus = skus;
        }
        if !parts.is_empty() {
            cfg.parts = parts;
        }
        if !kw.is_empty() {
            cfg.keywords = kw;
        }
        cfg.from_file = e.is_some() || v.get("keywords").is_some();
        cfg
    }

    pub fn keywords_hit(&self, text: &str) -> bool {
        let lower = text.to_lowercase();
        self.keywords.iter().any(|k| lower.contains(&k.to_lowercase()))
    }
}

/* ------------------------------ 文本与实体 ------------------------------ */

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4e00..=0x9fff | 0x3400..=0x4dbf)
}

/// 归一化：去控制字符/变体选择符、折叠空白、丢掉签名行。
pub fn norm(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('—') || t.starts_with("--") || t.starts_with("发自我的") {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(t);
    }
    let cleaned: String = out
        .chars()
        .filter(|c| !c.is_control() && *c != '\u{fe0f}' && *c != '\u{200d}' && *c != '\u{200b}')
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

const STOP_CHARS: [char; 20] = [
    '的', '了', '是', '我', '你', '在', '也', '和', '就', '不', '吗', '呢', '啊', '吧', '这', '那',
    '有', '会', '要', '把',
];

const STOP_WORDS: [&str; 16] = [
    "the", "and", "for", "you", "are", "was", "with", "this", "that", "have", "has", "not", "but",
    "can", "will", "from",
];

pub fn bigrams(text: &str) -> BTreeSet<String> {
    let lower = text.to_lowercase();
    let mut out: BTreeSet<String> = BTreeSet::new();
    let mut cjk_run: Vec<char> = Vec::new();
    let mut word = String::new();
    let flush_cjk = |run: &mut Vec<char>, out: &mut BTreeSet<String>| {
        for w in run.windows(2) {
            if STOP_CHARS.contains(&w[0]) || STOP_CHARS.contains(&w[1]) {
                continue;
            }
            out.insert(w.iter().collect());
        }
        run.clear();
    };
    let flush_word = |w: &mut String, out: &mut BTreeSet<String>| {
        if w.chars().count() >= 2 && !STOP_WORDS.contains(&w.as_str()) {
            out.insert(w.clone());
        }
        w.clear();
    };
    for c in lower.chars() {
        if is_cjk(c) {
            flush_word(&mut word, &mut out);
            cjk_run.push(c);
        } else if c.is_ascii_alphanumeric() {
            if !cjk_run.is_empty() {
                flush_cjk(&mut cjk_run, &mut out);
            }
            word.push(c);
        } else {
            if !cjk_run.is_empty() {
                flush_cjk(&mut cjk_run, &mut out);
            }
            flush_word(&mut word, &mut out);
        }
    }
    if !cjk_run.is_empty() {
        flush_cjk(&mut cjk_run, &mut out);
    }
    flush_word(&mut word, &mut out);
    out
}

pub fn bigram_overlap(a: &str, b: &str) -> f64 {
    let set_a = bigrams(a);
    if set_a.is_empty() {
        return 0.0;
    }
    let set_b = bigrams(b);
    let hit = set_a.intersection(&set_b).count();
    (hit as f64 / set_a.len() as f64 * 100.0).round() / 100.0
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ent {
    pub ty: String,
    pub value: String,
}

/// 目标关键项：实体 + 拉丁词（≥3）+ 数字带单位。相关度用它算覆盖率。
pub fn key_terms(text: &str, cfg: &Cfg) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for e in extract_entities(text, team::now_ts(), cfg) {
        out.insert(e.value);
    }
    let mut word = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            word.push(c);
        } else {
            if word.chars().count() >= 3 && !STOP_WORDS.contains(&word.to_lowercase().as_str()) {
                out.insert(word.clone());
            }
            word.clear();
        }
    }
    if word.chars().count() >= 3 {
        out.insert(word);
    }
    out.into_iter().collect()
}

/// 规则实体抽取，不依赖模型（PLAN_v2 §6）。
pub fn extract_entities(text: &str, base_ts: f64, cfg: &Cfg) -> Vec<Ent> {
    let mut out: BTreeSet<Ent> = BTreeSet::new();
    let lower = text.to_lowercase();
    let chars: Vec<char> = text.chars().collect();

    // 词表：sku / part
    for sku in &cfg.skus {
        if !sku.trim().is_empty() && lower.contains(&sku.to_lowercase()) {
            out.insert(Ent { ty: "sku".into(), value: sku.to_lowercase() });
        }
    }
    for part in &cfg.parts {
        if !part.trim().is_empty() && text.contains(part) {
            out.insert(Ent { ty: "part".into(), value: part.clone() });
        }
    }

    // sku：AB-123 形态
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_uppercase() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_uppercase() {
                i += 1;
            }
            if i - start >= 2 && i < chars.len() && chars[i] == '-' {
                let mut k = i + 1;
                let ds = k;
                while k < chars.len() && chars[k].is_ascii_digit() {
                    k += 1;
                }
                if k > ds {
                    let v: String = chars[start..k].iter().collect();
                    out.insert(Ent { ty: "sku".into(), value: v.to_lowercase() });
                    i = k;
                    continue;
                }
            }
        } else {
            i += 1;
        }
    }

    // gate：G0–G13 / gate.xxx / 门禁
    let mut i = 0usize;
    while i + 1 < chars.len() {
        let c = chars[i];
        let prev_alnum = i > 0 && chars[i - 1].is_ascii_alphanumeric();
        if (c == 'G' || c == 'g') && chars[i + 1].is_ascii_digit() && !prev_alnum {
            let mut k = i + 1;
            while k < chars.len() && chars[k].is_ascii_digit() {
                k += 1;
            }
            let digits: String = chars[i + 1..k].iter().collect();
            if let Ok(n) = digits.parse::<u32>() {
                if n <= 13 {
                    out.insert(Ent { ty: "gate".into(), value: format!("G{}", n) });
                }
            }
            i = k;
            continue;
        }
        i += 1;
    }
    if lower.contains("gate.") {
        let start = lower.find("gate.").unwrap_or(0) + 5;
        let name: String = lower[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if !name.is_empty() {
            out.insert(Ent { ty: "gate".into(), value: format!("gate.{}", name) });
        }
    }
    if text.contains("门禁") {
        out.insert(Ent { ty: "gate".into(), value: "门禁".into() });
    }

    // 路径：含分隔符且以已知扩展名结尾
    let exts = [".step", ".stl", ".kicad_pcb", ".json", ".md", ".png"];
    for tok in text.split_whitespace() {
        let t = tok.trim_matches(|c: char| {
            matches!(c, '，' | '。' | '；' | '）' | '、' | ',' | '.' | ';' | ')' | '（' | '(' | '：' | ':')
        });
        if t.contains('/') || t.contains('\\') {
            let low = t.to_lowercase();
            if exts.iter().any(|e| low.ends_with(e)) {
                out.insert(Ent { ty: "path".into(), value: t.to_string() });
            }
        }
    }

    // 数字 + 单位
    for unit in ["MPa", "mm", "cm", "kg", "℃", "V", "A", "W", "%", "元", "小时", "分钟", "克"] {
        let uc: Vec<char> = unit.chars().collect();
        let mut i = 0usize;
        while i + uc.len() <= chars.len() {
            if chars[i..i + uc.len()] == uc[..] {
                let mut j = i;
                while j > 0 && (chars[j - 1].is_ascii_digit() || chars[j - 1] == '.') {
                    j -= 1;
                }
                if j < i {
                    let v: String = chars[j..i + uc.len()].iter().collect();
                    out.insert(Ent { ty: "number".into(), value: v });
                }
                i += uc.len();
            } else {
                i += 1;
            }
        }
    }

    // 日期
    let mut i = 0usize;
    while i + 10 <= chars.len() {
        let seg: String = chars[i..i + 10].iter().collect();
        let b = seg.as_bytes();
        if b[4] == b'-'
            && b[7] == b'-'
            && seg[..4].chars().all(|c| c.is_ascii_digit())
            && seg[5..7].chars().all(|c| c.is_ascii_digit())
            && seg[8..10].chars().all(|c| c.is_ascii_digit())
        {
            out.insert(Ent { ty: "date".into(), value: seg });
            i += 10;
        } else {
            i += 1;
        }
    }
    for (word, offset_days) in [("今天", 0i64), ("明天", 1), ("后天", 2)] {
        if text.contains(word) {
            let v = team::day_key(base_ts + offset_days as f64 * 86400.0);
            let v = format!("{}-{}-{}", &v[..4], &v[4..6], &v[6..]);
            out.insert(Ent { ty: "date".into(), value: v });
        }
    }

    // 链接：只取域名
    for tok in text.split_whitespace() {
        let t = tok.trim_matches(|c: char| matches!(c, '，' | '。' | '；' | ')' | '）' | ']' | '】'));
        let low = t.to_lowercase();
        if low.starts_with("http://") || low.starts_with("https://") {
            let rest = low.splitn(2, "//").nth(1).unwrap_or("");
            let host: String = rest.chars().take_while(|c| *c != '/' && *c != '?' && *c != '#').collect();
            if !host.is_empty() {
                out.insert(Ent { ty: "url".into(), value: host });
            }
        } else if low.starts_with("www.") {
            let host: String = low.chars().take_while(|c| *c != '/' && *c != '?' && *c != '#').collect();
            out.insert(Ent { ty: "url".into(), value: host });
        }
    }

    // @人
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '@' {
            let mut k = i + 1;
            while k < chars.len()
                && !chars[k].is_whitespace()
                && !matches!(chars[k], '，' | '。' | '；' | ',' | ';' | ':' | '：')
            {
                k += 1;
            }
            if k > i + 1 {
                let v: String = chars[i + 1..k].iter().collect();
                out.insert(Ent { ty: "person".into(), value: v });
            }
            i = k;
        } else {
            i += 1;
        }
    }

    out.into_iter().collect()
}

fn ent_values(ents: &[Ent]) -> Vec<String> {
    ents.iter().map(|e| e.value.to_lowercase()).collect()
}

fn overlap_of(ents: &[String], text: &str) -> (usize, f64) {
    if ents.is_empty() {
        return (0, 0.0);
    }
    let lower = text.to_lowercase();
    let hits = ents.iter().filter(|v| !v.is_empty() && lower.contains(v.as_str())).count();
    let ratio = (hits as f64 / ents.len() as f64 * 100.0).round() / 100.0;
    (hits, ratio)
}

fn quote_of(text: &str) -> String {
    team::truncate_chars(text.trim(), MAX_QUOTE_CHARS)
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/* ------------------------------ 消息与话题段 ------------------------------ */

/// 群消息默认都落在 `room/`；外部聊天若另有 `chats/<slug>/` 也一起读。
fn history_dirs(root: &Path, chat_id: &str) -> Vec<PathBuf> {
    let mut dirs = vec![team::team_dir(root).join("room")];
    if !chat_id.is_empty() && chat_id != "team" {
        let extra = team::team_dir(root).join("chats").join(team::safe_seg(chat_id));
        if extra.is_dir() {
            dirs.push(extra);
        }
    }
    dirs
}

fn msg_chat(v: &Json) -> String {
    v.get("chat_id")
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "team".to_string())
}

fn threads_dir(root: &Path, chat_id: &str) -> PathBuf {
    team::team_dir(root)
        .join("threads")
        .join(team::safe_seg(chat_id))
}

fn read_jsonl(p: &Path) -> Vec<Json> {
    let text = match fs::read_to_string(p) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    text.lines()
        .map(|l| l.trim_start_matches('\u{feff}').trim())
        .filter(|l| !l.is_empty())
        .filter_map(|l| json::parse(l).ok())
        .collect()
}

fn day_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() && p.extension().map(|e| e == "jsonl").unwrap_or(false) {
                files.push(p);
            }
        }
    }
    files.sort();
    files.reverse();
    files
}

fn ms_of(v: &Json, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn ts_of(v: &Json) -> f64 {
    if let Some(n) = v.get("ts").and_then(|x| x.as_f64()) {
        return n;
    }
    let raw = ms_of(v, "at");
    decision::parse_iso_local(&raw).unwrap_or(0.0)
}

fn body_of(v: &Json) -> String {
    ms_of(v, "body")
}

fn sender_name(v: &Json) -> String {
    v.get("sender")
        .and_then(|x| x.get("name"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// 读最近的历史消息（升序）；聊天源整体缺失时 `partial=true`。
fn load_history(root: &Path, chat_id: &str, cfg: &Cfg) -> (Vec<Json>, bool) {
    let dirs = history_dirs(root, chat_id);
    let mut partial = dirs.iter().all(|d| !d.is_dir());
    let mut picked: Vec<Json> = Vec::new();
    let mut total = 0usize;
    for dir in &dirs {
        for f in day_files(dir) {
            let mut day: Vec<Json> = read_jsonl(&f)
                .into_iter()
                .filter(|m| msg_chat(m) == chat_id)
                .collect();
            total += day.len();
            if total > MAX_HISTORY_LINES {
                partial = true;
            }
            day.sort_by(|a, b| ts_of(a).partial_cmp(&ts_of(b)).unwrap_or(std::cmp::Ordering::Equal));
            picked.splice(0..0, day);
            if picked.len() >= cfg.window_msgs {
                break;
            }
        }
    }
    let keep = cfg.window_msgs.max(1);
    picked.sort_by(|a, b| ts_of(a).partial_cmp(&ts_of(b)).unwrap_or(std::cmp::Ordering::Equal));
    if picked.len() > keep {
        let cut = picked.len() - keep;
        picked.drain(0..cut);
    }
    (picked, partial)
}

/// 已落盘的上下文：msg_id → 上下文包（只读自己写的 `threads/`）。
fn ctx_index(root: &Path, chat_id: &str, cfg: &Cfg) -> HashMap<String, Json> {
    let mut map = HashMap::new();
    let dir = threads_dir(root, chat_id);
    let limit_s = cfg.window_days * 86400.0;
    let now = team::now_ts();
    for f in day_files(&dir) {
        if let Ok(meta) = fs::metadata(&f) {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            if now - mtime > limit_s + 86400.0 {
                continue;
            }
        }
        for line in read_jsonl(&f) {
            let id = ms_of(&line, "msg_id");
            if !id.is_empty() {
                map.insert(id, line);
            }
        }
    }
    map
}

fn short_id(msg_id: &str) -> String {
    let tail: String = msg_id
        .chars()
        .rev()
        .take_while(|c| *c != '_')
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    if tail.is_empty() {
        msg_id.chars().take(6).collect()
    } else {
        tail
    }
}

fn seg_id(ts: f64, msg_id: &str) -> String {
    format!("th_{}_{}", team::day_key(ts), short_id(msg_id))
}

fn thread_of(ctx: &HashMap<String, Json>, msg_id: &str) -> String {
    ctx.get(msg_id)
        .map(|v| ms_of(v, "thread_id"))
        .unwrap_or_default()
}

fn resolve_thread(
    history: &[Json],
    current: &Json,
    ctx: &HashMap<String, Json>,
    gap_s: f64,
    max_msgs: usize,
) -> String {
    let my_id = ms_of(current, "msg_id");
    let reply = ms_of(current, "reply_to");
    if !reply.is_empty() {
        if let Some(t) = ctx.get(&reply).map(|v| ms_of(v, "thread_id")).filter(|t| !t.is_empty()) {
            return t;
        }
    }
    let mut prev: Option<&Json> = None;
    for m in history.iter().rev() {
        let id = ms_of(m, "msg_id");
        if id == my_id {
            continue;
        }
        // 回放时历史里会有「后面的消息」，只认当前消息之前的。
        if ts_of(m) > ts_of(current) + 0.001 {
            continue;
        }
        prev = Some(m);
        break;
    }
    if let Some(p) = prev {
        let gap = ts_of(current) - ts_of(p);
        let pid = ms_of(p, "msg_id");
        let pt = thread_of(ctx, &pid);
        if gap >= 0.0 && gap <= gap_s && !pt.is_empty() {
            let size = history
                .iter()
                .filter(|m| thread_of(ctx, &ms_of(m, "msg_id")) == pt)
                .count();
            if size < max_msgs {
                return pt;
            }
        }
    }
    seg_id(ts_of(current), &my_id)
}

/* ------------------------------ 召回与打分 ------------------------------ */

#[derive(Clone, Debug)]
struct Cand {
    ty: &'static str,
    id: String,
    #[allow(dead_code)]
    text: String,
    quote: String,
    overlap: f64,
    chain: f64,
    decay: f64,
    sim: f64,
    pool: f64,
    open: f64,
    score: f64,
    why: &'static str,
}

fn candidate(
    ty: &'static str,
    id: String,
    text: String,
    quote: String,
    ents: &[String],
    chain: f64,
    decay: f64,
    seg_sim: f64,
    pool: f64,
    open: f64,
    why: &'static str,
) -> Cand {
    let (_, overlap) = overlap_of(ents, &text);
    Cand {
        ty,
        id,
        text,
        quote,
        overlap,
        chain,
        decay,
        sim: seg_sim,
        pool,
        open,
        score: 0.0,
        why,
    }
}

fn chain_map(history: &[Json], start: &str, max_hops: usize) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    let mut cur = start.to_string();
    let mut d = 1usize;
    while !cur.is_empty() && d <= max_hops {
        if map.contains_key(&cur) {
            break;
        }
        map.insert(cur.clone(), d);
        let next = history
            .iter()
            .find(|m| ms_of(m, "msg_id") == cur)
            .map(|m| ms_of(m, "reply_to"))
            .unwrap_or_default();
        cur = next;
        d += 1;
    }
    map
}

fn pool_cands(
    root: &Path,
    ents: &[String],
    new_set: &BTreeSet<String>,
    cfg: &Cfg,
    now: f64,
) -> Vec<Cand> {
    let p = crate::team::planner::pool_path(root);
    let text = fs::read_to_string(p).unwrap_or_default();
    let mut out = Vec::new();
    let mut lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(60);
    lines = lines[start..].to_vec();
    for line in lines {
        // 池里一行形如 `- 2026-12-15T16:44:12+08:00 …`：比消息晚的不算，
        // 否则回放会因为「后来才写的复盘」跑出不同结论。
        if let Some(rest) = line.trim().strip_prefix('-') {
            let ts: String = rest.trim().chars().take(19).collect();
            if let Some(at) = decision::parse_iso_local(&ts) {
                if at > now + 0.001 {
                    continue;
                }
            }
        }
        let (hits, _) = overlap_of(ents, line);
        if hits < cfg.min_entity_hit {
            continue;
        }
        let pool = if hits >= 2 { 1.0 } else { 0.5 };
        let id = format!(
            "pool_{}",
            team::stable_hash(line).rsplit(':').next().unwrap_or("0")
        );
        let sim = jaccard(&bigrams(line), new_set);
        out.push(candidate(
            "pool", id, line.to_string(), quote_of(line), ents, 0.0, 1.0, sim, pool, 0.0,
            "共享池",
        ));
    }
    out
}

fn read_obj(p: &Path) -> Option<Json> {
    fs::read_to_string(p)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
}

/// 决定卡的创建时间取 `trace[0].at`，用来过滤「消息之后才出的卡」。
fn card_created(root: &Path, decision_id: &str) -> Option<f64> {
    let p = team::team_dir(root)
        .join("decisions")
        .join(format!("{}.json", team::safe_seg(decision_id)));
    let v = read_obj(&p)?;
    let at = v
        .get("trace")
        .and_then(|x| x.as_arr())
        .and_then(|a| a.first())
        .and_then(|t| t.get("at"))
        .and_then(|x| x.as_str())?;
    decision::parse_iso_local(at)
}

fn decision_cands(
    root: &Path,
    ents: &[String],
    new_set: &BTreeSet<String>,
    text: &str,
    now: f64,
) -> Vec<Cand> {
    let mut out = Vec::new();
    let c = match repo::open() {
        Ok(c) => c,
        Err(_) => return out,
    };
    let project = repo::project_slug();
    let rows = match repo::decisions(&c, &project, "pending", 10) {
        Ok(r) => r,
        Err(_) => return out,
    };
    for row in rows {
        let id = ms_of(&row, "decision_id");
        if let Some(at) = card_created(root, &id) {
            if at > now + 0.001 {
                continue;
            }
        }
        let q = ms_of(&row, "question");
        let (hits, _) = overlap_of(ents, &q);
        let opt_hit = row
            .get("options")
            .and_then(|x| x.as_arr())
            .map(|a| {
                a.iter().any(|o| {
                    let oid = ms_of(o, "id");
                    !oid.is_empty()
                        && (text.contains(&format!("选{}", oid))
                            || text.contains(&format!("选项{}", oid))
                            || text.contains(&format!("{}方案", oid)))
                })
            })
            .unwrap_or(false);
        let sim = jaccard(&bigrams(&q), new_set);
        if hits < 1 && !opt_hit && sim < 0.2 {
            continue;
        }
        out.push(candidate(
            "decision", id, q.clone(), quote_of(&q), ents, 0.0, 1.0, sim, 0.0, 1.0,
            "未决决定",
        ));
    }
    out
}

fn goal_cands(root: &Path, ents: &[String], new_set: &BTreeSet<String>, now: f64) -> Vec<Cand> {
    let mut out = Vec::new();
    let c = match repo::open() {
        Ok(c) => c,
        Err(_) => return out,
    };
    let project = repo::project_slug();
    let list = match repo::events(&c, &project, "goal", "active", 5) {
        Ok(v) => v,
        Err(_) => return out,
    };
    let arr = list.get("events").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    for e in arr {
        let id = ms_of(&e, "event_id");
        let path = ms_of(&e, "path");
        if path.is_empty() {
            continue;
        }
        let v = match read_obj(&root.join(&path)) {
            Some(v) => v,
            None => continue,
        };
        if let Some(at) = v
            .get("received_at")
            .and_then(|x| x.as_str())
            .and_then(decision::parse_iso_local)
        {
            if at > now + 0.001 {
                continue;
            }
        }
        let mut text = ms_of(&v, "title");
        let body = ms_of(&v, "body");
        if !body.trim().is_empty() {
            text.push(' ');
            text.push_str(&body);
        }
        let (hits, _) = overlap_of(ents, &text);
        if hits < 1 {
            continue;
        }
        let sim = jaccard(&bigrams(&text), new_set);
        out.push(candidate(
            "goal",
            id,
            text.clone(),
            quote_of(&text),
            ents,
            0.0,
            1.0,
            sim,
            0.0,
            0.0,
            "活跃目标",
        ));
    }
    out
}

fn event_cands(root: &Path, ents: &[String], new_set: &BTreeSet<String>, now: f64) -> Vec<Cand> {
    let mut out = Vec::new();
    let _ = root;
    let c = match repo::open() {
        Ok(c) => c,
        Err(_) => return out,
    };
    let project = repo::project_slug();
    let list = match repo::events(&c, &project, "", "", 80) {
        Ok(v) => v,
        Err(_) => return out,
    };
    let arr = list.get("events").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    let since = now - 30.0 * 86400.0;
    for e in arr {
        if ms_of(&e, "kind") == "goal" {
            continue;
        }
        let at = e.get("received_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        if at < since || at > now + 0.001 {
            continue;
        }
        let id = ms_of(&e, "event_id");
        let text = format!("{} {}", ms_of(&e, "source_ref"), ms_of(&e, "kind"));
        let (hits, _) = overlap_of(ents, &text);
        if hits < 1 {
            continue;
        }
        let sim = jaccard(&bigrams(&text), new_set);
        out.push(candidate(
            "event",
            id,
            text,
            quote_of(&ms_of(&e, "source_ref")),
            ents,
            0.0,
            1.0,
            sim,
            0.0,
            0.0,
            "历史信封",
        ));
    }
    out
}

struct Analyzed {
    ctx: Json,
    decision: String,
    priority: String,
    thread_id: String,
    top: f64,
    refs: Vec<Json>,
    await_decision: String,
    entities: usize,
    refs_text: String,
}

/// 主流水线：归一化 → 话题段 → 实体 → 六路召回 → 打分 → 判定 → 落盘。
fn analyze(
    root: &Path,
    chat_id: &str,
    chat_name: &str,
    current: &Json,
    cfg: &Cfg,
    persist: bool,
) -> Result<Analyzed, ToolError> {
    let raw_body = body_of(current);
    let text = norm(&raw_body);
    let at = ts_of(current);
    let now = if at > 0.0 { at } else { team::now_ts() };
    let ents = extract_entities(&text, now, cfg);
    let ent_vals = ent_values(&ents);
    let new_set = bigrams(&text);

    let (history, partial) = load_history(root, chat_id, cfg);
    let ctx = ctx_index(root, chat_id, cfg);
    let thread_id = resolve_thread(&history, current, &ctx, cfg.segment_gap_s, cfg.segment_max_msgs);
    let my_id = ms_of(current, "msg_id");
    let reply = ms_of(current, "reply_to");
    let chains = chain_map(&history, &reply, cfg.chain_max_hops);

    let mut cands: Vec<Cand> = Vec::new();
    let mut same_seg = 0usize;
    for m in &history {
        let id = ms_of(m, "msg_id");
        if id == my_id {
            continue;
        }
        // 只看这条消息之前的：回放时不能拿「后来才发生的事」当依据。
        if ts_of(m) > now + 0.001 {
            continue;
        }
        let m_text = norm(&body_of(m));
        let (hits, _) = overlap_of(&ent_vals, &m_text);
        let d = chains.get(&id).copied();
        let seg_hit = thread_of(&ctx, &id) == thread_id;
        if d.is_none() && !(seg_hit && hits >= cfg.min_entity_hit) {
            continue;
        }
        if d.is_none() {
            if same_seg >= 20 {
                continue;
            }
            same_seg += 1;
        }
        let dt_h = ((now - ts_of(m)).abs() / 3600.0).max(0.0);
        let decay = if seg_hit { 1.0 } else { (-dt_h / cfg.tau_hours).exp() };
        let chain = d.map(|x| 1.0 / (1.0 + x as f64)).unwrap_or(0.0);
        let sim = jaccard(&bigrams(&m_text), &new_set);
        let why = if d.is_some() {
            "引用链"
        } else {
            "同话题段"
        };
        cands.push(candidate(
            "msg",
            id,
            m_text.clone(),
            quote_of(&m_text),
            &ent_vals,
            chain,
            decay,
            sim,
            0.0,
            0.0,
            why,
        ));
    }

    cands.extend(pool_cands(root, &ent_vals, &new_set, cfg, now));
    cands.extend(decision_cands(root, &ent_vals, &new_set, &text, now));
    cands.extend(goal_cands(root, &ent_vals, &new_set, now));
    cands.extend(event_cands(root, &ent_vals, &new_set, now));

    let no_signal = ent_vals.is_empty() && chains.is_empty();
    for c in cands.iter_mut() {
        c.score = if no_signal {
            0.0
        } else {
            round2(
                0.30 * c.overlap
                    + 0.20 * c.chain
                    + 0.15 * c.decay
                    + 0.15 * c.sim
                    + 0.10 * c.pool
                    + 0.10 * c.open,
            )
        };
    }
    cands.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.ty.cmp(b.ty))
            .then_with(|| a.id.cmp(&b.id))
    });
    if cands.len() > cfg.max_candidates {
        cands.truncate(cfg.max_candidates);
    }

    let top = cands.first().map(|c| c.score).unwrap_or(0.0);
    let best_decision = cands
        .iter()
        .find(|c| c.ty == "decision")
        .map(|c| c.id.clone())
        .unwrap_or_default();
    let goal_hit = cands.iter().any(|c| c.ty == "goal" && c.overlap > 0.0);
    let h3 = ents
        .iter()
        .any(|e| matches!(e.ty.as_str(), "gate" | "path" | "sku"));

    let (decision_kind, await_decision, priority) = if !best_decision.is_empty() {
        ("escalate", best_decision.clone(), "p1")
    } else if goal_hit || h3 {
        ("escalate", String::new(), "p1")
    } else if top >= cfg.upgrade {
        ("escalate", String::new(), "p1")
    } else if top >= cfg.annotate {
        ("annotate", String::new(), "p2")
    } else {
        ("archive", String::new(), "p2")
    };

    let mut refs: Vec<Json> = Vec::new();
    let mut chars = 0usize;
    for c in cands.iter().filter(|c| c.score >= cfg.annotate) {
        if refs.len() >= cfg.max_refs {
            break;
        }
        let cost = c.id.chars().count() + c.quote.chars().count();
        if chars + cost > MAX_PACKAGE_CHARS {
            break;
        }
        chars += cost;
        let mut o = Json::obj();
        o.set("type", Json::Str(c.ty.to_string()));
        o.set("id", Json::Str(c.id.clone()));
        o.set("why", Json::Str(c.why.to_string()));
        o.set("score", Json::Num(c.score));
        o.set("quote", Json::Str(c.quote.clone()));
        refs.push(o);
    }

    let rel_line = if refs.is_empty() {
        "无".to_string()
    } else {
        let items: Vec<String> = refs
            .iter()
            .take(4)
            .map(|r| {
                format!(
                    "{} {}（{:.2}）",
                    ms_of(r, "type"),
                    ms_of(r, "id"),
                    r.get("score").and_then(|x| x.as_f64()).unwrap_or(0.0)
                )
            })
            .collect();
        format!("{}；前文 {} 条，详见 context.json", items.join("、"), refs.len())
    };

    let mut out = Json::obj();
    out.set("v", Json::Num(1.0));
    out.set("msg_id", Json::Str(my_id.clone()));
    out.set("chat_id", Json::Str(chat_id.to_string()));
    out.set("chat_name", Json::Str(chat_name.to_string()));
    out.set("thread_id", Json::Str(thread_id.clone()));
    out.set(
        "entities",
        Json::Arr(
            ents.iter()
                .map(|e| {
                    let mut o = Json::obj();
                    o.set("type", Json::Str(e.ty.clone()));
                    o.set("value", Json::Str(e.value.clone()));
                    o
                })
                .collect(),
        ),
    );
    out.set("refs", Json::Arr(refs.clone()));
    out.set("top_score", Json::Num(round2(top)));
    out.set("decision", Json::Str(decision_kind.to_string()));
    if !await_decision.is_empty() {
        out.set("await_decision", Json::Str(await_decision.clone()));
    }
    out.set("priority", Json::Str(priority.to_string()));
    out.set("degraded", Json::Bool(!cfg.from_file));
    out.set("partial", Json::Bool(partial));
    out.set("computed_at", Json::Str(team::iso_local(team::now_ts())));

    if persist {
        let dir = threads_dir(root, chat_id);
        fs::create_dir_all(&dir).map_err(|e| err("io", format!("建关联目录失败: {}", e)))?;
        let path = dir.join(format!("{}.jsonl", team::day_key(now)));
        let mut line = out.to_compact();
        line.push('\n');
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| err("io", format!("写关联日志失败: {}", e)))?;
        f.write_all(line.as_bytes())
            .map_err(|e| err("io", format!("写关联日志失败: {}", e)))?;

        if let Ok(c) = repo::open() {
            let project = repo::project_slug();
            for r in &refs {
                let _ = repo::insert_thread_link(
                    &c,
                    &project,
                    chat_id,
                    &my_id,
                    &ms_of(r, "type"),
                    &ms_of(r, "id"),
                    &ms_of(r, "why"),
                    r.get("score").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    decision_kind,
                    now,
                );
            }
        }
    }

    Ok(Analyzed {
        ctx: out,
        decision: decision_kind.to_string(),
        priority: priority.to_string(),
        thread_id,
        top: round2(top),
        refs,
        await_decision,
        entities: ent_vals.len(),
        refs_text: rel_line,
    })
}

/* ------------------------------ 群消息入口 ------------------------------ */

fn priority_rank(p: &str) -> i32 {
    match p {
        "p0" => 0,
        "p1" => 1,
        _ => 2,
    }
}

fn mention_hit(text: &str) -> bool {
    if text.contains("@你") || text.contains("@所有人") {
        return true;
    }
    let c = match repo::open() {
        Ok(c) => c,
        Err(_) => return false,
    };
    let project = repo::project_slug();
    if let Ok(list) = repo::agents(&c, &project) {
        for a in list {
            let name = ms_of(&a, "name");
            if !name.is_empty() && text.contains(&format!("@{}", name)) {
                return true;
            }
        }
    }
    false
}

/// 找一封还没被认领、落在防抖窗口内的同 chat 信封（v2 §4.1 的合并对象）。
fn find_burst(root: &Path, planner: &str, chat_id: &str, window_ms: f64) -> Option<(PathBuf, Json)> {
    let dir = team::team_dir(root)
        .join("mail")
        .join(team::safe_seg(planner))
        .join("inbox");
    let now = team::now_ts();
    let mut best: Option<(f64, PathBuf, Json)> = None;
    let rd = fs::read_dir(&dir).ok()?;
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() || p.extension().map(|e| e != "json").unwrap_or(true) {
            continue;
        }
        let age_ms = ent
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| (now - d.as_secs_f64()) * 1000.0)
            .unwrap_or(f64::MAX);
        if age_ms > window_ms {
            continue;
        }
        let v = match fs::read_to_string(&p)
            .ok()
            .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        {
            Some(v) => v,
            None => continue,
        };
        if ms_of(&v, "kind") != "im_message" || ms_of(&v, "status") != "new" {
            continue;
        }
        let src_ref = v
            .get("source")
            .and_then(|x| x.get("ref"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        if !src_ref.starts_with(&format!("{}:", chat_id)) {
            continue;
        }
        if best.as_ref().map(|(a, _, _)| age_ms < *a).unwrap_or(true) {
            best = Some((age_ms, p, v));
        }
    }
    best.map(|(_, p, v)| (p, v))
}

fn push_trace(env: &mut Json, act: &str) {
    let mut trace = env.get("trace").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
    let mut t = Json::obj();
    t.set("at", Json::Str(team::iso_local(team::now_ts())));
    t.set("by", Json::Str("kernel".into()));
    t.set("act", Json::Str(act.to_string()));
    trace.push(t);
    env.set("trace", Json::Arr(trace));
}

/// 群消息落到内核后的统一处理：先算关联，再决定要不要惊动主策划。
pub fn on_group_message(
    root: &Path,
    message: &Json,
    chat_id: &str,
    chat_name: &str,
    source: &str,
) -> Result<Json, ToolError> {
    let cfg = Cfg::load(root);
    let res = analyze(root, chat_id, chat_name, message, &cfg, true)?;
    let body = body_of(message);
    let sender_kind = message
        .get("sender")
        .and_then(|x| x.get("kind"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let who = sender_name(message);
    let external = matches!(source, "im" | "external" | "feishu" | "wecom" | "douyin");
    let is_owner = sender_kind == "owner";

    let (priority, decision_kind) = if mention_hit(&body) {
        ("p0".to_string(), "escalate".to_string())
    } else if cfg.keywords_hit(&body) {
        (
            "p1".to_string(),
            if res.decision == "archive" {
                "annotate".to_string()
            } else {
                res.decision.clone()
            },
        )
    } else {
        (res.priority.clone(), res.decision.clone())
    };

    let mut out = Json::obj();
    out.set("thread_id", Json::Str(res.thread_id.clone()));
    out.set("decision", Json::Str(decision_kind.clone()));
    out.set("priority", Json::Str(priority.clone()));
    out.set("top_score", Json::Num(res.top));
    out.set("entities", Json::Num(res.entities as f64));
    out.set("refs", Json::Num(res.refs.len() as f64));
    out.set("relation", Json::Str(res.refs_text.clone()));
    out.set("degraded", Json::Bool(!cfg.from_file));
    if !res.await_decision.is_empty() {
        out.set("await_decision", Json::Str(res.await_decision.clone()));
    }

    // agent 之间的群聊只记录、不升格成信封，避免主策划被自己的话反复唤醒。
    if !(is_owner || external) {
        out.set("envelope", Json::Str("".into()));
        out.set("note", Json::Str("内部群聊：已记录关联，不投信封".into()));
        return Ok(out);
    }
    if priority == "p2" {
        out.set("envelope", Json::Str("".into()));
        out.set("note", Json::Str("归档：没有关联到未决问题或目标".into()));
        return Ok(out);
    }

    let planner = roster::ensure_planner(root)?;
    let my_id = ms_of(message, "msg_id");
    let hhmm = {
        let iso = team::iso_local(ts_of(message));
        iso.get(11..16).unwrap_or("").to_string()
    };
    let line = format!("[{}] {}：{}", hhmm, who, team::truncate_chars(&body, 400));

    // 防抖合并：10 秒内的同 chat 消息并进同一封信；@你 的信不参与合并。
    if priority_rank(&priority) > 0 {
        if let Some((path, mut env)) = find_burst(root, &planner, chat_id, cfg.burst_ms) {
            let old_body = ms_of(&env, "body");
            let mut merged = old_body;
            if !merged.is_empty() {
                merged.push('\n');
            }
            merged.push_str(&line);
            env.set("body", Json::Str(team::truncate_chars(&merged, 2000)));
            let cur_p = ms_of(&env, "priority");
            if priority_rank(&priority) < priority_rank(&cur_p) {
                env.set("priority", Json::Str(priority.clone()));
            }
            let mut refs = env.get("refs").and_then(|x| x.as_arr()).cloned().unwrap_or_default();
            let mut seen: Vec<String> = refs
                .iter()
                .map(|r| format!("{}:{}", ms_of(r, "type"), ms_of(r, "id")))
                .collect();
            let add = |r: Json, seen: &mut Vec<String>, refs: &mut Vec<Json>| {
                let key = format!("{}:{}", ms_of(&r, "type"), ms_of(&r, "id"));
                if seen.contains(&key) || refs.len() >= 8 {
                    return;
                }
                seen.push(key);
                refs.push(r);
            };
            let mut self_ref = Json::obj();
            self_ref.set("type", Json::Str("msg".into()));
            self_ref.set("id", Json::Str(my_id.clone()));
            add(self_ref, &mut seen, &mut refs);
            for r in &res.refs {
                let mut o = Json::obj();
                o.set("type", Json::Str(ms_of(r, "type")));
                o.set("id", Json::Str(ms_of(r, "id")));
                add(o, &mut seen, &mut refs);
            }
            env.set("refs", Json::Arr(refs));
            push_trace(&mut env, "burst_merge");
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            fs::write(&path, env.to_pretty())
                .map_err(|e| err("io", format!("合并信封失败: {}", e)))?;
            if let Ok(c) = repo::open() {
                let project = repo::project_slug();
                let _ = repo::insert_event(&c, &project, &env, &team::rel(root, &path));
            }
            out.set("envelope", Json::Str(ms_of(&env, "id")));
            out.set("merged", Json::Bool(true));
            out.set("mailbox", Json::Str(team::rel(root, &path)));
            return Ok(out);
        }
    }

    let mut env = Json::obj();
    env.set("v", Json::Num(1.0));
    env.set("kind", Json::Str("im_message".into()));
    env.set(
        "title",
        Json::Str(team::truncate_chars(
            &format!(
                "群消息 · {}",
                if chat_name.trim().is_empty() {
                    who.clone()
                } else {
                    chat_name.to_string()
                }
            ),
            40,
        )),
    );
    env.set("body", Json::Str(team::truncate_chars(&format!("{}\n关联：{}", line, res.refs_text), 2000)));
    let mut src = Json::obj();
    src.set(
        "type",
        Json::Str(if external { "im".into() } else { "owner".into() }),
    );
    src.set("ref", Json::Str(format!("{}:{}", chat_id, my_id)));
    src.set("actor", Json::Str(if chat_name.trim().is_empty() {
        who.clone()
    } else {
        chat_name.to_string()
    }));
    src.set(
        "trust",
        Json::Str(if external { "external".into() } else { "internal".into() }),
    );
    env.set("source", src);
    let mut scope = Json::obj();
    scope.set("project", Json::Str(repo::project_slug()));
    scope.set("tags", Json::Arr(vec![Json::Str(chat_id.to_string())]));
    env.set("scope", scope);
    env.set("priority", Json::Str(priority.clone()));
    env.set("status", Json::Str("new".into()));
    let mut refs = Vec::new();
    let mut self_ref = Json::obj();
    self_ref.set("type", Json::Str("msg".into()));
    self_ref.set("id", Json::Str(my_id.clone()));
    refs.push(self_ref);
    for r in &res.refs {
        if refs.len() >= 8 {
            break;
        }
        let mut o = Json::obj();
        o.set("type", Json::Str(ms_of(r, "type")));
        o.set("id", Json::Str(ms_of(r, "id")));
        refs.push(o);
    }
    env.set("refs", Json::Arr(refs));

    envelope::normalize(&mut env)?;
    let delivered = envelope::deliver(root, env)?;
    out.set("envelope", Json::Str(ms_of(&delivered, "event_id")));
    out.set("mailbox", Json::Str(ms_of(&delivered, "mailbox")));
    out.set("merged", Json::Bool(false));
    out.set("duplicate", Json::Bool(
        delivered.get("duplicate").and_then(|x| x.as_bool()).unwrap_or(false),
    ));
    out.set("context", res.ctx);
    Ok(out)
}

/* ------------------------------ 查询与回放 ------------------------------ */

pub fn context(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let msg_id = args.get("msg_id").map(|s| s.trim()).unwrap_or("");
    if msg_id.is_empty() {
        return Err(err("usage", "缺少 msg_id"));
    }
    let chat_id = args
        .get("chat_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    // 不给 chat_id 时扫全部聊天目录，前端只拿 msg_id 也能查到。
    let dirs: Vec<PathBuf> = if chat_id.is_empty() {
        let base = team::team_dir(root).join("threads");
        let mut list = Vec::new();
        if let Ok(rd) = fs::read_dir(&base) {
            for ent in rd.flatten() {
                if ent.path().is_dir() {
                    list.push(ent.path());
                }
            }
        }
        list
    } else {
        vec![threads_dir(root, chat_id)]
    };
    for dir in &dirs {
        for f in day_files(dir) {
            for line in read_jsonl(&f) {
                if ms_of(&line, "msg_id") == msg_id {
                    let mut out = Json::obj();
                    out.set("found", Json::Bool(true));
                    out.set("path", Json::Str(team::rel(root, &f)));
                    if let Ok(c) = repo::open() {
                        let project = repo::project_slug();
                        if let Ok(links) = repo::thread_links(&c, &project, msg_id) {
                            out.set("links", links);
                        }
                    }
                    out.set("context", line);
                    return Ok(out);
                }
            }
        }
    }
    let mut out = Json::obj();
    out.set("found", Json::Bool(false));
    out.set("msg_id", Json::Str(msg_id.to_string()));
    out.set(
        "hint",
        Json::Str("只查已分析过的群消息；先让它经 msg.send 进入内核，或换 chat_id 再试".into()),
    );
    Ok(out)
}

pub fn threads(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let chat_id = args
        .get("chat_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("team")
        .to_string();
    let date = args
        .get("date")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('-', ""))
        .unwrap_or_else(|| team::day_key(team::now_ts()));
    let p = threads_dir(root, &chat_id).join(format!("{}.jsonl", team::safe_seg(&date)));
    let items = read_jsonl(&p);
    let mut out = Json::obj();
    out.set("chat_id", Json::Str(chat_id));
    out.set("date", Json::Str(date));
    out.set("path", Json::Str(team::rel(root, &p)));
    out.set("count", Json::Num(items.len() as f64));
    out.set("items", Json::Arr(items));
    Ok(out)
}

pub fn replay(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let chat_id = args
        .get("chat_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("team")
        .to_string();
    let date = args
        .get("date")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('-', ""))
        .unwrap_or_else(|| team::day_key(team::now_ts()));
    let p = threads_dir(root, &chat_id).join(format!("{}.jsonl", team::safe_seg(&date)));
    let stored = read_jsonl(&p);
    let (history, _) = load_history(root, &chat_id, &Cfg::load(root));
    let cfg = Cfg::load(root);
    let mut by_id: HashMap<String, Json> = HashMap::new();
    for m in &history {
        by_id.insert(ms_of(m, "msg_id"), m.clone());
    }

    let mut diffs: Vec<Json> = Vec::new();
    for old in &stored {
        let msg_id = ms_of(old, "msg_id");
        let m = match by_id.get(&msg_id) {
            Some(m) => m,
            None => {
                let mut d = Json::obj();
                d.set("msg_id", Json::Str(msg_id));
                d.set("field", Json::Str("message".into()));
                d.set("before", Json::Str("found".into()));
                d.set("after", Json::Str("missing".into()));
                diffs.push(d);
                continue;
            }
        };
        let again = match analyze(root, &chat_id, &ms_of(old, "chat_name"), m, &cfg, false) {
            Ok(v) => v,
            Err(e) => {
                let mut d = Json::obj();
                d.set("msg_id", Json::Str(msg_id));
                d.set("field", Json::Str("error".into()));
                d.set("before", Json::Str("ok".into()));
                d.set("after", Json::Str(e.message));
                diffs.push(d);
                continue;
            }
        };
        let old_ids: Vec<String> = old
            .get("refs")
            .and_then(|x| x.as_arr())
            .map(|a| a.iter().map(|r| ms_of(r, "id")).collect())
            .unwrap_or_default();
        let new_ids: Vec<String> = again
            .refs
            .iter()
            .map(|r| ms_of(r, "id"))
            .collect();
        let pairs: [(&str, String, String); 3] = [
            ("decision", ms_of(old, "decision"), again.decision.clone()),
            (
                "top_score",
                old.get("top_score")
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0)
                    .to_string(),
                again.top.to_string(),
            ),
            ("refs", old_ids.join(","), new_ids.join(",")),
        ];
        for (field, before, after) in pairs {
            if before != after {
                let mut d = Json::obj();
                d.set("msg_id", Json::Str(msg_id.clone()));
                d.set("field", Json::Str(field.into()));
                d.set("before", Json::Str(before));
                d.set("after", Json::Str(after));
                diffs.push(d);
            }
        }
    }

    let mut out = Json::obj();
    out.set("chat_id", Json::Str(chat_id));
    out.set("date", Json::Str(date.clone()));
    out.set("path", Json::Str(team::rel(root, &p)));
    out.set("checked", Json::Num(stored.len() as f64));
    out.set("diffs", Json::Arr(diffs.clone()));
    out.set("same", Json::Bool(diffs.is_empty()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Cfg {
        let mut c = Cfg::default();
        c.skus = vec!["atlas4".to_string()];
        c.parts = vec!["机臂".to_string(), "电池仓".to_string()];
        c.from_file = true;
        c
    }

    #[test]
    fn extracts_entities_by_rule() {
        let c = cfg();
        let text = "你们那个 @张三 的 atlas4 机臂用 3mm 还是 4mm 碳板？G7 要求 2026-12-20 前交 \
                    deliverables/atlas4/arm.step 报价见 https://example.com/a";
        let ents = extract_entities(text, team::ts_from_local(2026, 12, 15, 10, 0, 0), &c);
        let has = |ty: &str, v: &str| ents.iter().any(|e| e.ty == ty && e.value.contains(v));
        assert!(has("sku", "atlas4"));
        assert!(has("part", "机臂"));
        assert!(has("number", "3mm"));
        assert!(has("number", "4mm"));
        assert!(has("gate", "G7"));
        assert!(has("date", "2026-12-20"));
        assert!(has("path", "arm.step"));
        assert!(has("url", "example.com"));
        assert!(has("person", "张三"));
    }

    #[test]
    fn relative_dates_are_normalized() {
        let c = cfg();
        let base = team::ts_from_local(2026, 12, 15, 23, 0, 0);
        let ents = extract_entities("明天给我", base, &c);
        assert!(ents.iter().any(|e| e.ty == "date" && e.value == "2026-12-16"));
    }

    #[test]
    fn no_entity_means_zero_score() {
        let a = bigrams("今天天气不错");
        let b = bigrams("今天天气不错啊");
        assert!(jaccard(&a, &b) > 0.0);
        // 纯寒暄没有实体也没有引用链，按 v2 §7.2 强制 0 分
        let ents: Vec<String> = Vec::new();
        let (hits, ratio) = overlap_of(&ents, "今天天气不错");
        assert_eq!(hits, 0);
        assert_eq!(ratio, 0.0);
    }

    #[test]
    fn quote_is_capped() {
        let long: String = "机".repeat(200);
        assert_eq!(quote_of(&long).chars().count(), MAX_QUOTE_CHARS);
    }

    #[test]
    fn norm_drops_signature_and_controls() {
        assert_eq!(norm("你好\u{200b}  \n-- 来自手机\n世界"), "你好 世界");
    }

    #[test]
    fn segment_id_is_stable() {
        let ts = team::ts_from_local(2026, 12, 15, 10, 15, 0);
        assert_eq!(seg_id(ts, "msg_20261215T101500_ab12"), "th_20261215_ab12");
    }
}
