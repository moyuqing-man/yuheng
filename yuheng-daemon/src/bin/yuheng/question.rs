//! 对话框交互选项卡（PC-30）：`question.card@1` 的生成、持久化、超时、取消与恢复。
//!
//! 设计取舍：
//! 1. 一张卡一个文件：`<root>/.yuheng/questions/<id>.json`，内核重启/页面刷新都能恢复待答卡；
//! 2. 状态机：pending → answered | timeout_default | cancelled | expired，任何路径都留痕；
//! 3. 超时兜底：`timeout_s > 0` 到点后由 `sweep` 收口——有 `default_option` 走默认
//!    （timeout_default），没有默认则 expired，绝不无限挂着；
//! 4. 核销前先对这张卡 sweep：已收口的卡再提交一律 conflict（超时提交幂等返回 timeout_default）。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::tools::ToolError;

pub const SCHEMA: &str = "question.card@1";
static SEQ: AtomicU64 = AtomicU64::new(1);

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

/* ------------------------------ 存储路径 ------------------------------ */

pub fn questions_dir(root: &Path) -> PathBuf {
    root.join(".yuheng").join("questions")
}

fn safe_id(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect()
}

fn card_path(root: &Path, id: &str) -> PathBuf {
    questions_dir(root).join(format!("{}.json", safe_id(id)))
}

fn gen_id() -> String {
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // 用标准库 RandomState 混一点随机，避免同毫秒多进程撞号
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u128(nanos);
    h.write_u64(seq);
    h.write_u32(std::process::id());
    let r = h.finish() & 0xffff;
    format!("q{}_{}_{:04x}", nanos % 1_000_000_000, seq, r)
}

fn save(root: &Path, card: &Json) -> Result<(), ToolError> {
    let id = s(card, "id");
    if id.is_empty() {
        return Err(err("usage", "卡片缺少 id"));
    }
    let dir = questions_dir(root);
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建选项卡目录失败: {}", e)))?;
    let path = card_path(root, id);
    fs::write(&path, card.to_pretty())
        .map_err(|e| err("io", format!("写选项卡失败 {}: {}", path.display(), e)))?;
    Ok(())
}

/// 读一张卡（不触发超时收口）。
pub fn load(root: &Path, id: &str) -> Option<Json> {
    let id = safe_id(id);
    if id.is_empty() {
        return None;
    }
    let text = fs::read_to_string(card_path(root, &id)).ok()?;
    let v = json::parse(text.trim_start_matches('\u{feff}')).ok()?;
    if s(&v, "schema") != SCHEMA {
        return None;
    }
    Some(v)
}

/* ------------------------------ 卡片构造 ------------------------------ */

/// 解析 `options` 参数：接受 JSON 数组（元素为字符串或 `{id,label,desc,recommended}`）。
pub fn parse_options(raw: &str) -> Result<Vec<Json>, ToolError> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let v = json::parse(text)
        .map_err(|e| err("usage", format!("options 不是合法 JSON: {}", e)))?;
    let arr = match &v {
        Json::Arr(a) => a,
        _ => return Err(err("usage", "options 必须是数组：[{id,label,desc,recommended}]")),
    };
    if arr.len() > 8 {
        return Err(err("usage", "options 最多 8 项"));
    }
    let mut out: Vec<Json> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let (id, label, desc, rec) = match item {
            Json::Str(text) => (format!("o{}", i + 1), text.trim().to_string(), String::new(), false),
            Json::Obj(_) => (
                item.get("id").and_then(|x| x.as_str()).unwrap_or("").trim().to_string(),
                item.get("label").and_then(|x| x.as_str()).unwrap_or("").trim().to_string(),
                item.get("desc").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                item.get("recommended").and_then(|x| x.as_bool()).unwrap_or(false),
            ),
            _ => return Err(err("usage", format!("options[{}] 只能是字符串或对象", i))),
        };
        if id.is_empty() {
            return Err(err("usage", format!("options[{}] 缺少 id", i)));
        }
        if label.is_empty() {
            return Err(err("usage", format!("options[{}] ({}) 缺少 label", i, id)));
        }
        if seen.iter().any(|x| x == &id) {
            return Err(err("usage", format!("options 里 id 重复: {}", id)));
        }
        seen.push(id.clone());
        let mut o = Json::obj();
        o.set("id", Json::Str(id));
        o.set("label", Json::Str(label));
        o.set("desc", Json::Str(desc));
        o.set("recommended", Json::Bool(rec));
        out.push(o);
    }
    Ok(out)
}

fn option_ids(card: &Json) -> Vec<String> {
    card.get("options")
        .and_then(|x| x.as_arr())
        .map(|arr| {
            arr.iter()
                .map(|o| s(o, "id").to_string())
                .filter(|x| !x.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn label_of(card: &Json, id: &str) -> String {
    card.get("options")
        .and_then(|x| x.as_arr())
        .and_then(|arr| {
            arr.iter()
                .find(|o| s(o, "id") == id)
                .map(|o| s(o, "label").to_string())
        })
        .unwrap_or_else(|| id.to_string())
}

/// 从 ask.user 工具入参构造一张 pending 卡（还没写盘）。
pub fn card_from_args(args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let question = arg(args, "question").trim().to_string();
    if question.is_empty() {
        return Err(err("usage", "缺少 question（要问用户的话）"));
    }
    let options = parse_options(arg(args, "options"))?;
    let allow_free_text = flag(args, "allow_free_text");
    if options.is_empty() && !allow_free_text {
        return Err(err(
            "usage",
            "至少给一个 option，或 allow_free_text=1 允许用户自由输入",
        ));
    }
    let default_option = arg(args, "default_option").trim().to_string();
    if !default_option.is_empty()
        && !options
            .iter()
            .any(|o| s(o, "id") == default_option.as_str())
    {
        return Err(err(
            "usage",
            format!("default_option「{}」不在 options 里", default_option),
        ));
    }
    let timeout_s: i64 = arg(args, "timeout_s")
        .trim()
        .parse::<i64>()
        .ok()
        .unwrap_or(120)
        .clamp(0, 3600);
    let now = now_ts();
    let mut card = Json::obj();
    card.set("schema", Json::Str(SCHEMA.into()));
    card.set("id", Json::Str(gen_id()));
    card.set("session", Json::Str(String::new()));
    card.set("tool_call_id", Json::Str(String::new()));
    card.set("title", Json::Str(arg(args, "title").trim().to_string()));
    card.set("question", Json::Str(question));
    card.set("context_doc", Json::Str(arg(args, "context_doc").trim().to_string()));
    card.set("options", Json::Arr(options));
    card.set("multi", Json::Bool(flag(args, "multi")));
    card.set("allow_free_text", Json::Bool(allow_free_text));
    card.set(
        "default_option",
        if default_option.is_empty() {
            Json::Null
        } else {
            Json::Str(default_option)
        },
    );
    card.set("timeout_s", Json::Num(timeout_s as f64));
    card.set("status", Json::Str("pending".into()));
    card.set("created_at", Json::Num(now));
    card.set(
        "expires_at",
        Json::Num(if timeout_s > 0 { now + timeout_s as f64 } else { 0.0 }),
    );
    card.set("answer", Json::Null);
    Ok(card)
}

/// 生成并落盘一张待答卡（agent 工具循环里调用）。
pub fn create(
    root: &Path,
    session: &str,
    tool_call_id: &str,
    args: &HashMap<String, String>,
) -> Result<Json, ToolError> {
    let mut card = card_from_args(args)?;
    card.set("session", Json::Str(session.to_string()));
    card.set("tool_call_id", Json::Str(tool_call_id.to_string()));
    save(root, &card)?;
    crate::audit::log(
        root,
        "question.ask",
        &[
            ("question_id", Json::Str(s(&card, "id").to_string())),
            ("session", Json::Str(session.to_string())),
            (
                "timeout_s",
                Json::Num(card.get("timeout_s").and_then(|x| x.as_f64()).unwrap_or(0.0)),
            ),
            ("multi", Json::Bool(card.get("multi").and_then(|x| x.as_bool()).unwrap_or(false))),
        ],
    );
    Ok(card)
}

/* ------------------------------ 状态机 ------------------------------ */

fn apply_answer(card: &mut Json, selected: &[String], free_text: &str, action: &str, status: &str, by: &str) {
    let labels: Vec<Json> = selected
        .iter()
        .map(|id| Json::Str(label_of(card, id)))
        .collect();
    let at = now_ts();
    let mut ans = Json::obj();
    ans.set(
        "selected",
        Json::Arr(selected.iter().map(|x| Json::Str(x.clone())).collect()),
    );
    ans.set("labels", Json::Arr(labels));
    ans.set("free_text", Json::Str(free_text.to_string()));
    ans.set("action", Json::Str(action.to_string()));
    ans.set("by", Json::Str(by.to_string()));
    ans.set("at", Json::Num(at));
    card.set("status", Json::Str(status.to_string()));
    card.set("answer", ans);
    card.set("resolved_at", Json::Num(at));
}

/// 到点就收口；返回是否发生了变化。
pub fn expire_if_due(card: &mut Json) -> bool {
    if s(card, "status") != "pending" {
        return false;
    }
    let timeout_s = card.get("timeout_s").and_then(|x| x.as_f64()).unwrap_or(0.0);
    if timeout_s <= 0.0 {
        return false;
    }
    let created = card.get("created_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let expires = card
        .get("expires_at")
        .and_then(|x| x.as_f64())
        .filter(|x| *x > 0.0)
        .unwrap_or(created + timeout_s);
    if now_ts() < expires {
        return false;
    }
    let def = s(card, "default_option").to_string();
    if !def.is_empty() {
        apply_answer(card, &[def], "", "timeout", "timeout_default", "timeout_default");
    } else {
        apply_answer(card, &[], "", "timeout", "expired", "timeout_default");
    }
    true
}

/// 对全部卡做一次超时收口；返回本次收口的卡。
pub fn sweep_all(root: &Path) -> Vec<Json> {
    let mut changed = Vec::new();
    let dir = questions_dir(root);
    let rd = match fs::read_dir(&dir) {
        Ok(r) => r,
        Err(_) => return changed,
    };
    let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    files.sort();
    for f in files {
        if f.extension().map(|e| !e.eq_ignore_ascii_case("json")).unwrap_or(true) {
            continue;
        }
        let txt = match fs::read_to_string(&f) {
            Ok(t) => t,
            Err(_) => continue,
        };
        let mut card = match json::parse(txt.trim_start_matches('\u{feff}')) {
            Ok(v) if s(&v, "schema") == SCHEMA => v,
            _ => continue,
        };
        if expire_if_due(&mut card) {
            let _ = save(root, &card);
            crate::audit::log(
                root,
                "question.timeout",
                &[
                    ("question_id", Json::Str(s(&card, "id").to_string())),
                    ("status", Json::Str(s(&card, "status").to_string())),
                ],
            );
            changed.push(card);
        }
    }
    changed
}

/// 读一张卡并顺手做超时收口（页面刷新/恢复时用）。
pub fn get_live(root: &Path, id: &str) -> Option<Json> {
    let mut card = load(root, id)?;
    if expire_if_due(&mut card) {
        let _ = save(root, &card);
        crate::audit::log(
            root,
            "question.timeout",
            &[
                ("question_id", Json::Str(s(&card, "id").to_string())),
                ("status", Json::Str(s(&card, "status").to_string())),
            ],
        );
    }
    Some(card)
}

fn parse_selected(payload: &Json) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |x: &str| {
        let t = x.trim();
        if !t.is_empty() && !out.iter().any(|y| y == t) {
            out.push(t.to_string());
        }
    };
    match payload.get("selected") {
        Some(Json::Arr(a)) => {
            for v in a {
                if let Some(t) = v.as_str() {
                    push(t);
                }
            }
        }
        Some(Json::Str(t)) => {
            let tt = t.trim();
            if tt.starts_with('[') {
                if let Ok(Json::Arr(a)) = json::parse(tt) {
                    for v in &a {
                        if let Some(x) = v.as_str() {
                            push(x);
                        }
                    }
                    return out;
                }
            }
            for part in tt.split(|c| c == ',' || c == '，' || c == ';') {
                push(part);
            }
        }
        _ => {}
    }
    if let Some(t) = payload.get("option").and_then(|x| x.as_str()) {
        push(t);
    }
    out
}

/// 核销一张卡：submit / timeout / cancel。返回收口后的卡。
pub fn resolve(root: &Path, id: &str, payload: &Json) -> Result<Json, ToolError> {
    let id = safe_id(id);
    let mut card = load(root, &id)
        .ok_or_else(|| err("not_found", format!("没有这张选项卡：{}", id)))?;
    let action = payload
        .get("action")
        .and_then(|x| x.as_str())
        .map(|x| x.trim().to_ascii_lowercase())
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| "submit".to_string());
    if !matches!(action.as_str(), "submit" | "timeout" | "cancel") {
        return Err(err("usage", "action 只能是 submit / timeout / cancel"));
    }
    let by = payload
        .get("by")
        .and_then(|x| x.as_str())
        .filter(|x| !x.trim().is_empty())
        .unwrap_or("user")
        .to_string();

    // 先做超时收口：超时后的“提交”不再接受，但超时动作本身可幂等重放
    let changed = expire_if_due(&mut card);
    if changed {
        let _ = save(root, &card);
        crate::audit::log(
            root,
            "question.timeout",
            &[
                ("question_id", Json::Str(s(&card, "id").to_string())),
                ("status", Json::Str(s(&card, "status").to_string())),
            ],
        );
    }
    let status_now = s(&card, "status").to_string();
    if status_now != "pending" {
        if action == "timeout" && status_now == "timeout_default" {
            return Ok(card);
        }
        return Err(err(
            "conflict",
            format!("这张选项卡已收口（{}），不能再作答", status_now),
        ));
    }

    let free_text = payload
        .get("free_text")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    if action == "cancel" {
        apply_answer(&mut card, &[], &free_text, "cancel", "cancelled", &by);
    } else if action == "timeout" {
        let def = s(&card, "default_option").to_string();
        if def.is_empty() {
            apply_answer(&mut card, &[], "", "timeout", "expired", "timeout_default");
        } else {
            apply_answer(&mut card, &[def], "", "timeout", "timeout_default", "timeout_default");
        }
    } else {
        let ids = option_ids(&card);
        let selected = parse_selected(payload);
        for sel in &selected {
            if !ids.iter().any(|x| x == sel) {
                return Err(err(
                    "usage",
                    format!("选项「{}」不在本次问题里（可选：{}）", sel, ids.join(" / ")),
                ));
            }
        }
        let multi = card.get("multi").and_then(|x| x.as_bool()).unwrap_or(false);
        if !multi && selected.len() > 1 {
            return Err(err("usage", "这是单选题，只能选一个选项"));
        }
        let allow_free = card
            .get("allow_free_text")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        if !allow_free && !free_text.is_empty() {
            return Err(err("usage", "本问题不允许自由输入"));
        }
        if selected.is_empty() && free_text.is_empty() {
            return Err(err("usage", "请至少选择一个选项，或填写自由输入"));
        }
        apply_answer(&mut card, &selected, &free_text, "submit", "answered", &by);
    }
    save(root, &card)?;
    let ans = card.get("answer").cloned().unwrap_or(Json::Null);
    crate::audit::log(
        root,
        "question.answer",
        &[
            ("question_id", Json::Str(s(&card, "id").to_string())),
            ("status", Json::Str(s(&card, "status").to_string())),
            ("action", Json::Str(action)),
            ("by", Json::Str(ans.get("by").and_then(|x| x.as_str()).unwrap_or("").to_string())),
            (
                "selected",
                Json::Str(
                    ans.get("selected")
                        .map(|x| x.to_compact())
                        .unwrap_or_else(|| "[]".into()),
                ),
            ),
        ],
    );
    Ok(card)
}

/// 给模型看的工具结果：只回真实答案，不加戏。
pub fn tool_result(card: &Json) -> String {
    let ans = card.get("answer").cloned().unwrap_or(Json::Null);
    let mut o = Json::obj();
    o.set("question_id", Json::Str(s(card, "id").to_string()));
    o.set("status", Json::Str(s(card, "status").to_string()));
    o.set(
        "selected",
        ans.get("selected").cloned().unwrap_or(Json::Arr(Vec::new())),
    );
    o.set(
        "selected_labels",
        ans.get("labels").cloned().unwrap_or(Json::Arr(Vec::new())),
    );
    o.set(
        "free_text",
        Json::Str(
            ans.get("free_text")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        ),
    );
    o.set(
        "action",
        Json::Str(ans.get("action").and_then(|x| x.as_str()).unwrap_or("").to_string()),
    );
    if s(card, "status") == "cancelled" {
        o.set("note", Json::Str("用户取消了作答，没有选择任何选项".into()));
    } else if s(card, "status") == "timeout_default" {
        o.set("note", Json::Str("用户未在时限内选择，系统采用默认选项".into()));
    } else if s(card, "status") == "expired" {
        o.set("note", Json::Str("用户未在时限内选择，且没有默认选项".into()));
    }
    o.to_compact()
}

/* ------------------------------ 查询/列表 ------------------------------ */

fn sort_by_created_desc(list: &mut [Json]) {
    list.sort_by(|a, b| {
        let ta = a.get("created_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let tb = b.get("created_at").and_then(|x| x.as_f64()).unwrap_or(0.0);
        tb.partial_cmp(&ta).unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// 列出所有卡（先做超时收口），最新在前。
pub fn list(root: &Path, session: &str, status: &str, limit: usize) -> Vec<Json> {
    let _ = sweep_all(root);
    let mut out: Vec<Json> = Vec::new();
    if let Ok(rd) = fs::read_dir(questions_dir(root)) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().map(|e| !e.eq_ignore_ascii_case("json")).unwrap_or(true) {
                continue;
            }
            let txt = match fs::read_to_string(&p) {
                Ok(t) => t,
                Err(_) => continue,
            };
            let card = match json::parse(txt.trim_start_matches('\u{feff}')) {
                Ok(v) if s(&v, "schema") == SCHEMA => v,
                _ => continue,
            };
            if !session.is_empty() && s(&card, "session") != session {
                continue;
            }
            if !status.is_empty() && s(&card, "status") != status {
                continue;
            }
            out.push(card);
        }
    }
    sort_by_created_desc(&mut out);
    out.truncate(limit.max(1));
    out
}

/// 某个会话当前待答的卡（刷新恢复用）：先做超时收口，没有则 None。
pub fn pending_for(root: &Path, session: &str) -> Option<Json> {
    let _ = sweep_all(root);
    let mut hits = list(root, session, "pending", 1);
    hits.pop()
}

/* ------------------------------ 工具入口 ------------------------------ */

fn json_str_field<'a>(args: &'a HashMap<String, String>, key: &str) -> String {
    arg(args, key).trim().to_string()
}

/// `question.list`：列出选项卡（可按 session/status 过滤）。
pub fn tool_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let session = json_str_field(args, "session");
    let status = json_str_field(args, "status");
    let limit = arg(args, "limit").parse::<usize>().unwrap_or(20).clamp(1, 200);
    let cards = list(root, &session, &status, limit);
    let mut out = Json::obj();
    out.set("count", Json::Num(cards.len() as f64));
    out.set("cards", Json::Arr(cards));
    Ok(out)
}

/// `question.get`：读一张卡（含超时收口）。
pub fn tool_get(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = arg(args, "id");
    if id.trim().is_empty() {
        return Err(err("usage", "缺少 id"));
    }
    get_live(root, id).ok_or_else(|| err("not_found", format!("没有这张选项卡：{}", id)))
}

/// `question.pending`：某会话当前待答卡（刷新恢复）。
pub fn tool_pending(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let session = arg(args, "session");
    let card = pending_for(root, session);
    let mut out = Json::obj();
    out.set("session", Json::Str(session.to_string()));
    out.set("pending", card.unwrap_or(Json::Null));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yuheng-q-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn args(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn create_and_submit_roundtrip() {
        let root = tmp("submit");
        let a = args(&[
            ("question", "用哪套方案？"),
            (
                "options",
                r#"[{"id":"a","label":"方案 A","desc":"稳","recommended":true},{"id":"b","label":"方案 B","desc":"快"}]"#,
            ),
            ("default_option", "a"),
            ("timeout_s", "60"),
            ("allow_free_text", "true"),
        ]);
        let card = create(&root, "main", "call_1", &a).unwrap();
        let id = s(&card, "id").to_string();
        assert!(id.starts_with('q'));
        // 文件落盘：重启/刷新能读回
        let back = get_live(&root, &id).unwrap();
        assert_eq!(s(&back, "status"), "pending");

        let mut payload = Json::obj();
        payload.set("selected", Json::Arr(vec![Json::Str("a".into())]));
        payload.set("free_text", Json::Str("就按推荐".into()));
        let done = resolve(&root, &id, &payload).unwrap();
        assert_eq!(s(&done, "status"), "answered");
        let ans = done.get("answer").unwrap();
        assert_eq!(ans.get("selected").unwrap().as_arr().unwrap().len(), 1);
        assert_eq!(ans.get("labels").unwrap().as_arr().unwrap()[0].as_str(), Some("方案 A"));
        // 同一张卡不能再答
        let again = resolve(&root, &id, &payload);
        assert!(again.is_err());
        assert_eq!(again.unwrap_err().code, "conflict");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn single_choice_rejects_multiple_and_unknown() {
        let root = tmp("single");
        let card = card_from_args(&args(&[
            ("question", "选一个"),
            ("options", r#"["是","否"]"#),
        ]))
        .unwrap();
        save(&root, &card).unwrap();
        let id = s(&card, "id").to_string();
        let mut p = Json::obj();
        p.set("selected", Json::Arr(vec![Json::Str("o1".into()), Json::Str("o2".into())]));
        assert_eq!(resolve(&root, &id, &p).unwrap_err().code, "usage");
        let mut p2 = Json::obj();
        p2.set("selected", Json::Arr(vec![Json::Str("nope".into())]));
        assert_eq!(resolve(&root, &id, &p2).unwrap_err().code, "usage");
        // 不允许自由输入时填写 free_text 也被拒
        let mut p3 = Json::obj();
        p3.set("free_text", Json::Str("随便".into()));
        assert_eq!(resolve(&root, &id, &p3).unwrap_err().code, "usage");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn timeout_uses_default_and_is_idempotent() {
        let root = tmp("timeout");
        let mut card = card_from_args(&args(&[
            ("question", "默认走推荐？"),
            ("options", r#"[{"id":"do","label":"做","recommended":true},{"id":"skip","label":"不做"}]"#),
            ("default_option", "do"),
            ("timeout_s", "1"),
        ]))
        .unwrap();
        // 把创建时间往前拨，模拟已到点
        card.set("created_at", Json::Num(now_ts() - 10.0));
        card.set("expires_at", Json::Num(now_ts() - 9.0));
        save(&root, &card).unwrap();
        let id = s(&card, "id").to_string();

        let live = get_live(&root, &id).unwrap();
        assert_eq!(s(&live, "status"), "timeout_default");
        assert_eq!(
            live.get("answer").unwrap().get("selected").unwrap().as_arr().unwrap()[0].as_str(),
            Some("do")
        );
        // 前端超时自动提交（action=timeout）幂等成功
        let mut p = Json::obj();
        p.set("action", Json::Str("timeout".into()));
        let again = resolve(&root, &id, &p).unwrap();
        assert_eq!(s(&again, "status"), "timeout_default");
        // 超时后再手动提交被拒
        let mut p2 = Json::obj();
        p2.set("selected", Json::Arr(vec![Json::Str("skip".into())]));
        assert_eq!(resolve(&root, &id, &p2).unwrap_err().code, "conflict");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn timeout_without_default_expires() {
        let root = tmp("expire");
        let mut card = card_from_args(&args(&[
            ("question", "没默认"),
            ("options", r#"["甲","乙"]"#),
            ("timeout_s", "1"),
        ]))
        .unwrap();
        card.set("created_at", Json::Num(now_ts() - 10.0));
        card.set("expires_at", Json::Num(now_ts() - 9.0));
        save(&root, &card).unwrap();
        let live = get_live(&root, s(&card, "id")).unwrap();
        assert_eq!(s(&live, "status"), "expired");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_keeps_state_and_recovers_pending() {
        let root = tmp("cancel");
        let a = args(&[("question", "继续吗？"), ("options", r#"["继续","停"]"#)]);
        let c1 = create(&root, "s1", "call_a", &a).unwrap();
        let c2 = create(&root, "s1", "call_b", &a).unwrap();
        // 刷新恢复：能查到当前会话待答卡
        let p = pending_for(&root, "s1").unwrap();
        assert_eq!(s(&p, "status"), "pending");

        let mut cancel = Json::obj();
        cancel.set("action", Json::Str("cancel".into()));
        let done = resolve(&root, s(&c1, "id"), &cancel).unwrap();
        assert_eq!(s(&done, "status"), "cancelled");
        assert_eq!(done.get("answer").unwrap().get("action").unwrap().as_str(), Some("cancel"));
        let tr = tool_result(&done);
        assert!(tr.contains("cancelled"));
        assert!(tr.contains("取消"));

        // c2 仍然 pending，不被 c1 影响
        let live2 = get_live(&root, s(&c2, "id")).unwrap();
        assert_eq!(s(&live2, "status"), "pending");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn multi_and_free_text_allowed() {
        let root = tmp("multi");
        let card = card_from_args(&args(&[
            ("question", "要做哪些？"),
            ("options", r#"[{"id":"a","label":"做 A"},{"id":"b","label":"做 B"}]"#),
            ("multi", "true"),
            ("allow_free_text", "true"),
        ]))
        .unwrap();
        save(&root, &card).unwrap();
        let mut p = Json::obj();
        p.set("selected", Json::Arr(vec![Json::Str("a".into()), Json::Str("b".into())]));
        p.set("free_text", Json::Str("再加一个 C".into()));
        let done = resolve(&root, s(&card, "id"), &p).unwrap();
        assert_eq!(s(&done, "status"), "answered");
        assert_eq!(done.get("answer").unwrap().get("free_text").unwrap().as_str(), Some("再加一个 C"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_definition_is_rejected() {
        // 既没有选项也不允许自由输入
        let e = card_from_args(&args(&[("question", "空问题")])).unwrap_err();
        assert_eq!(e.code, "usage");
        // 默认项不在选项里
        let e2 = card_from_args(&args(&[
            ("question", "q"),
            ("options", r#"["甲"]"#),
            ("default_option", "乙"),
        ]))
        .unwrap_err();
        assert_eq!(e2.code, "usage");
    }
}
