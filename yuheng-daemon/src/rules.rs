//! 自动审批规则（PC-31）：默认关闭、规则化、可审计、到期/次数耗尽失效。
//!
//! 规则模型：`{id, tool, scope, max_size, expires_at, max_uses, enabled}`
//! （另存 `used` / `created_at` / `note` 供审计与展示）。
//!
//! 安全红线（建立/匹配双拒）：
//! - 只读工具始终自动，不接受建规则；
//! - exec / shell（executes 类）禁止自动；
//! - 任意路径写（通配全盘 scope）禁止自动；
//! - 密钥配置、网络外发、通道发送禁止自动。
//!
//! 存储位置：`<项目根>/.yuheng/approval_rules.json`（只在本机、跟随项目）。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::security::now_secs;

static RULES_LOCK: Mutex<()> = Mutex::new(());
static RULE_SEQ: AtomicU64 = AtomicU64::new(1);

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

pub fn rules_path(root: &Path) -> PathBuf {
    root.join(".yuheng").join("approval_rules.json")
}

/* ------------------------------ 规则模型 ------------------------------ */

#[derive(Debug, Clone)]
pub struct Rule {
    pub id: String,
    pub tool: String,
    pub scope: String,
    pub max_size: i64,
    pub expires_at: f64,
    pub max_uses: i64,
    pub used: i64,
    pub enabled: bool,
    pub created_at: f64,
    pub note: String,
}

impl Rule {
    pub fn status(&self, now: f64) -> &'static str {
        if self.expires_at > 0.0 && now > self.expires_at {
            "expired"
        } else if self.max_uses > 0 && self.used >= self.max_uses {
            "exhausted"
        } else if !self.enabled {
            "disabled"
        } else {
            "active"
        }
    }

    pub fn active(&self, now: f64) -> bool {
        self.status(now) == "active"
    }

    pub fn to_json(&self) -> Json {
        let now = now_secs();
        let mut o = Json::obj();
        o.set("id", Json::Str(self.id.clone()));
        o.set("tool", Json::Str(self.tool.clone()));
        o.set("scope", Json::Str(self.scope.clone()));
        o.set("max_size", Json::Num(self.max_size as f64));
        o.set("expires_at", Json::Num(self.expires_at));
        o.set("max_uses", Json::Num(self.max_uses as f64));
        o.set("used", Json::Num(self.used as f64));
        o.set("enabled", Json::Bool(self.enabled));
        o.set("created_at", Json::Num(self.created_at));
        o.set("note", Json::Str(self.note.clone()));
        o.set("status", Json::Str(self.status(now).into()));
        o.set("active", Json::Bool(self.active(now)));
        o
    }

    fn from_json(v: &Json) -> Option<Rule> {
        Some(Rule {
            id: v.get("id").and_then(|x| x.as_str())?.to_string(),
            tool: v.get("tool").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            scope: v.get("scope").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            max_size: v.get("max_size").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64,
            expires_at: v.get("expires_at").and_then(|x| x.as_f64()).unwrap_or(0.0),
            max_uses: v.get("max_uses").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64,
            used: v.get("used").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64,
            enabled: v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true),
            created_at: v.get("created_at").and_then(|x| x.as_f64()).unwrap_or(0.0),
            note: v.get("note").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        })
    }
}

/* ------------------------------ 存储 ------------------------------ */

pub fn load_rules(root: &Path) -> Vec<Rule> {
    let txt = match fs::read_to_string(rules_path(root)) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let v = match json::parse(txt.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    if let Some(arr) = v.as_arr() {
        arr.iter().filter_map(Rule::from_json).collect()
    } else if let Some(arr) = v.get("rules").and_then(|x| x.as_arr()) {
        arr.iter().filter_map(Rule::from_json).collect()
    } else {
        Vec::new()
    }
}

fn save_rules(root: &Path, rules: &[Rule]) -> Result<(), ToolError> {
    let p = rules_path(root);
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| terr("io", format!("创建规则目录失败: {}", e)))?;
    }
    let arr = Json::Arr(rules.iter().map(|r| r.to_json()).collect());
    fs::write(&p, arr.to_pretty()).map_err(|e| terr("io", format!("保存审批规则失败: {}", e)))
}

/* ------------------------------ 安全策略 ------------------------------ */

/// 明确禁止自动批准的工具类别。返回 `Some(原因)` 表示拒绝。
pub fn auto_forbidden_reason(tool: &str, safety: &str) -> Option<&'static str> {
    if safety == "executes" {
        return Some("exec / shell 类工具禁止自动批准");
    }
    if tool.starts_with("mcp__") {
        return Some("外部 MCP 工具（网络外发）禁止自动批准");
    }
    match tool {
        "agent.config" | "model.route.set" | "channel.save" => {
            Some("涉及密钥 / 凭据配置，禁止自动批准")
        }
        "mcp.call" | "mcp.refresh" => Some("网络外发类工具禁止自动批准"),
        "msg.send" | "channel.test" => Some("通道发送类工具禁止自动批准"),
        _ => None,
    }
}

/// 路径写入类工具：规则必须限定路径范围（scope 为 glob），不能是任意路径。
pub fn tool_needs_path_scope(tool: &str) -> bool {
    matches!(tool, "fs.write" | "sandbox.write" | "sandbox.rm")
}

/// scope 是否等于「任意路径」（`*` / `**` / `**/*` 等）。
pub fn universal_scope(scope: &str) -> bool {
    let s: String = scope
        .trim()
        .chars()
        .filter(|c| !matches!(c, '*' | '?' | '/' | '\\' | '.' | ' '))
        .collect();
    s.is_empty()
}

/// 简单的路径 glob：`*` 匹配单层任意字符，`**` 跨目录，`?` 单字符；Windows 口径忽略大小写。
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let p: Vec<char> = pattern
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_lowercase()
        .chars()
        .collect();
    let s: Vec<char> = path
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_lowercase()
        .chars()
        .collect();
    let mut memo: HashMap<(usize, usize), bool> = HashMap::new();
    fn m(p: &[char], i: usize, s: &[char], j: usize, memo: &mut HashMap<(usize, usize), bool>) -> bool {
        if let Some(v) = memo.get(&(i, j)) {
            return *v;
        }
        let res = if i == p.len() {
            j == s.len()
        } else if p[i] == '*' {
            if i + 1 < p.len() && p[i + 1] == '*' {
                // **：可匹配任意多字符（含 /）
                m(p, i + 2, s, j, memo) || (j < s.len() && m(p, i, s, j + 1, memo))
            } else {
                // *：可匹配单层内任意多字符（不含 /）
                m(p, i + 1, s, j, memo)
                    || (j < s.len() && s[j] != '/' && m(p, i, s, j + 1, memo))
            }
        } else if p[i] == '?' {
            j < s.len() && s[j] != '/' && m(p, i + 1, s, j + 1, memo)
        } else {
            j < s.len() && p[i] == s[j] && m(p, i + 1, s, j + 1, memo)
        };
        memo.insert((i, j), res);
        res
    }
    m(&p, 0, &s, 0, &mut memo)
}

/* ------------------------------ 建 / 改 / 删 ------------------------------ */

#[derive(Debug, Clone)]
pub struct NewRule {
    pub tool: String,
    pub scope: String,
    pub max_size: i64,
    pub max_uses: i64,
    pub expires_at: f64,
    pub enabled: bool,
    pub note: String,
}

fn validate_new(
    existing: &[Rule],
    nr: &NewRule,
    safety: &str,
    now: f64,
    ignore_id: Option<&str>,
    scope: &str,
) -> Result<(), ToolError> {
    if nr.tool.trim().is_empty() {
        return Err(terr("arg", "缺少 tool"));
    }
    if safety == "read_only" {
        return Err(terr("read_only", "只读工具始终自动放行，无需建立自动审批规则"));
    }
    if safety.is_empty() {
        return Err(terr("unknown_tool", format!("工具不存在: {}", nr.tool)));
    }
    if let Some(reason) = auto_forbidden_reason(&nr.tool, safety) {
        return Err(terr("forbidden", reason));
    }
    if scope.is_empty() {
        return Err(terr("scope", "scope 不能为空（路径 glob 或 project）"));
    }
    if tool_needs_path_scope(&nr.tool) {
        if universal_scope(scope) {
            return Err(terr(
                "forbidden",
                "禁止建立「任意路径写入」的自动批准规则（scope 需限定到具体目录，如 deliverables/**）",
            ));
        }
    }
    if nr.max_size < 0 {
        return Err(terr("arg", "max_size 不能为负数（0 表示不限制）"));
    }
    if nr.max_uses < 0 {
        return Err(terr("arg", "max_uses 不能为负数（0 表示不限制）"));
    }
    if nr.expires_at < 0.0 {
        return Err(terr("arg", "expires_at 不能为负数"));
    }
    if nr.expires_at > 0.0 && nr.expires_at <= now {
        return Err(terr("expired", "expires_at 已过期，不能建立或更新为过期规则"));
    }
    let dup = existing.iter().any(|r| {
        Some(r.id.as_str()) != ignore_id
            && r.enabled
            && r.tool == nr.tool
            && r.scope.eq_ignore_ascii_case(scope)
    });
    if dup && nr.enabled {
        return Err(terr("duplicate", "已存在相同工具与范围的启用规则，不能重复建立"));
    }
    Ok(())
}

/// 建立规则；`safety` 由调用方从工具注册表取（executes / writes_fs / read_only）。
pub fn create_rule(root: &Path, nr: NewRule, safety: &str) -> Result<Json, ToolError> {
    let _g = RULES_LOCK.lock().map_err(|_| terr("lock", "规则存储锁失败"))?;
    let now = now_secs();
    let mut scope = nr.scope.trim().to_string();
    if scope.is_empty() && !tool_needs_path_scope(&nr.tool) {
        scope = "project".to_string();
    }
    let existing = load_rules(root);
    validate_new(&existing, &nr, safety, now, None, &scope)?;
    let seq = RULE_SEQ.fetch_add(1, Ordering::SeqCst);
    let rule = Rule {
        id: format!("r{:x}-{:x}", (now * 1000.0) as u64, seq),
        tool: nr.tool.trim().to_string(),
        scope,
        max_size: nr.max_size,
        expires_at: nr.expires_at,
        max_uses: nr.max_uses,
        used: 0,
        enabled: nr.enabled,
        created_at: now,
        note: nr.note.trim().chars().take(200).collect(),
    };
    let mut all = existing;
    all.push(rule.clone());
    save_rules(root, &all)?;
    Ok(rule.to_json())
}

/// 更新规则字段（用于 CRUD 的 U）；校验同建规则，重复校验忽略自身。
pub fn update_rule(root: &Path, id: &str, nr: NewRule, safety: &str) -> Result<Json, ToolError> {
    let _g = RULES_LOCK.lock().map_err(|_| terr("lock", "规则存储锁失败"))?;
    let now = now_secs();
    let mut rules = load_rules(root);
    let pos = rules
        .iter()
        .position(|r| r.id == id)
        .ok_or_else(|| terr("not_found", format!("规则不存在: {}", id)))?;
    let scope = if nr.scope.trim().is_empty() && !tool_needs_path_scope(&nr.tool) {
        "project".to_string()
    } else {
        nr.scope.trim().to_string()
    };
    validate_new(&rules, &nr, safety, now, Some(id), &scope)?;
    let r = &mut rules[pos];
    r.tool = nr.tool.trim().to_string();
    r.scope = scope;
    r.max_size = nr.max_size;
    r.max_uses = nr.max_uses;
    r.expires_at = nr.expires_at;
    r.enabled = nr.enabled;
    r.note = nr.note.trim().chars().take(200).collect();
    let out = r.clone();
    save_rules(root, &rules)?;
    Ok(out.to_json())
}

/// 启停规则：落盘即生效（匹配时每次重新读文件）。
pub fn set_enabled(root: &Path, id: &str, enabled: bool) -> Result<Json, ToolError> {
    let _g = RULES_LOCK.lock().map_err(|_| terr("lock", "规则存储锁失败"))?;
    let mut rules = load_rules(root);
    let r = rules
        .iter_mut()
        .find(|r| r.id == id)
        .ok_or_else(|| terr("not_found", format!("规则不存在: {}", id)))?;
    r.enabled = enabled;
    let out = r.clone();
    save_rules(root, &rules)?;
    Ok(out.to_json())
}

pub fn delete_rule(root: &Path, id: &str) -> Result<Json, ToolError> {
    let _g = RULES_LOCK.lock().map_err(|_| terr("lock", "规则存储锁失败"))?;
    let mut rules = load_rules(root);
    let before = rules.len();
    rules.retain(|r| r.id != id);
    if rules.len() == before {
        return Err(terr("not_found", format!("规则不存在: {}", id)));
    }
    save_rules(root, &rules)?;
    let mut o = Json::obj();
    o.set("deleted", Json::Bool(true));
    o.set("id", Json::Str(id.to_string()));
    Ok(o)
}

pub fn list_rules_json(root: &Path) -> Json {
    Json::Arr(load_rules(root).iter().map(|r| r.to_json()).collect())
}

/* ------------------------------ 匹配（闸门用） ------------------------------ */

fn find_hit(rules: &[Rule], tool: &str, args: &HashMap<String, String>, now: f64) -> Option<usize> {
    for (i, r) in rules.iter().enumerate() {
        if !r.enabled || r.tool != tool {
            continue;
        }
        if r.expires_at > 0.0 && now > r.expires_at {
            continue;
        }
        if r.max_uses > 0 && r.used >= r.max_uses {
            continue;
        }
        if tool_needs_path_scope(tool) {
            let p = args.get("path").map(|s| s.trim()).unwrap_or("");
            if p.is_empty() || !glob_match(&r.scope, p) {
                continue;
            }
        }
        if r.max_size > 0 {
            if let Some(c) = args.get("content") {
                if c.as_bytes().len() as i64 > r.max_size {
                    continue;
                }
            }
        }
        return Some(i);
    }
    None
}

/// 预检：规则是否会命中（不消耗次数、不落盘）。给前端「按规则自动批准」提示用。
pub fn preview_match(
    root: &Path,
    tool: &str,
    safety: &str,
    args: &HashMap<String, String>,
) -> Option<Rule> {
    if auto_forbidden_reason(tool, safety).is_some() {
        return None;
    }
    let _g = RULES_LOCK.lock().ok()?;
    let rules = load_rules(root);
    let i = find_hit(&rules, tool, args, now_secs())?;
    Some(rules[i].clone())
}

/// 尝试按规则自动批准：命中则 `used + 1` 并落盘（次数耗尽自动停用），返回规则副本。
/// 任何写盘失败都按「未命中」处理，宁可多弹一次审批也不绕过。
pub fn match_rule(
    root: &Path,
    tool: &str,
    safety: &str,
    args: &HashMap<String, String>,
) -> Option<Rule> {
    if auto_forbidden_reason(tool, safety).is_some() {
        return None;
    }
    let _g = RULES_LOCK.lock().ok()?;
    let mut rules = load_rules(root);
    let now = now_secs();
    let i = find_hit(&rules, tool, args, now)?;
    rules[i].used += 1;
    let out = rules[i].clone();
    if rules[i].max_uses > 0 && rules[i].used >= rules[i].max_uses {
        rules[i].enabled = false;
    }
    if save_rules(root, &rules).is_err() {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-rules-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn nr(tool: &str, scope: &str) -> NewRule {
        NewRule {
            tool: tool.into(),
            scope: scope.into(),
            max_size: 0,
            max_uses: 0,
            expires_at: 0.0,
            enabled: true,
            note: String::new(),
        }
    }

    fn args(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn glob_matches_expected() {
        assert!(glob_match("deliverables/**", "deliverables/a.txt"));
        assert!(glob_match("deliverables/**", "deliverables/x/y/z.json"));
        assert!(glob_match("deliverables/*", "deliverables/a.txt"));
        assert!(!glob_match("deliverables/*", "deliverables/x/y.txt"));
        assert!(!glob_match("deliverables/**", "runs/agent/audit.jsonl"));
        assert!(glob_match("docs/*.md", "docs/PLAN.md"));
        assert!(!glob_match("docs/*.md", "docs/sub/PLAN.md"));
        assert!(glob_match("deliverables/*.txt", "Deliverables/A.TXT"));
        assert!(glob_match("**/x.json", "a/b/x.json"));
    }

    #[test]
    fn universal_scope_detection() {
        assert!(universal_scope("*"));
        assert!(universal_scope("**"));
        assert!(universal_scope("**/*"));
        assert!(universal_scope("./**"));
        assert!(!universal_scope("deliverables/**"));
        assert!(!universal_scope("deliverables"));
    }

    #[test]
    fn creates_scoped_fs_write_rule_and_matches_only_in_scope() {
        let root = tmp_root("match");
        let r = create_rule(&root, nr("fs.write", "deliverables/**"), "writes_fs").unwrap();
        let id = r.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        let in_scope = args(&[("path", "deliverables/a.txt"), ("content", "hi")]);
        let hit = match_rule(&root, "fs.write", "writes_fs", &in_scope).expect("应命中");
        assert_eq!(hit.id, id);
        assert_eq!(hit.used, 1);
        // 范围外不命中
        let out_scope = args(&[("path", "sandbox/a.txt"), ("content", "hi")]);
        assert!(match_rule(&root, "fs.write", "writes_fs", &out_scope).is_none());
        // 其它工具不命中
        assert!(match_rule(&root, "rag.build", "writes_fs", &args(&[])).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn forbids_exec_secret_network_channel_and_universal_path() {
        let root = tmp_root("forbid");
        for (tool, safety, scope, code) in [
            ("sandbox.run", "executes", "project", "forbidden"),
            ("agent.config", "writes_fs", "project", "forbidden"),
            ("model.route.set", "writes_fs", "project", "forbidden"),
            ("channel.save", "writes_fs", "project", "forbidden"),
            ("msg.send", "writes_fs", "project", "forbidden"),
            ("channel.test", "writes_fs", "project", "forbidden"),
            ("mcp.call", "executes", "project", "forbidden"),
            ("fs.write", "writes_fs", "**", "forbidden"),
            ("fs.write", "writes_fs", "*", "forbidden"),
            ("fs.write", "writes_fs", "", "scope"),
            ("fs.read", "read_only", "project", "read_only"),
        ] {
            let e = create_rule(&root, nr(tool, scope), safety).unwrap_err();
            assert_eq!(e.code, code, "tool={} scope={}", tool, scope);
        }
        assert!(load_rules(&root).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_duplicate_expired_and_respects_disable_immediately() {
        let root = tmp_root("dup");
        let r = create_rule(&root, nr("fs.write", "deliverables/**"), "writes_fs").unwrap();
        let id = r.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        let dup = create_rule(&root, nr("fs.write", "deliverables/**"), "writes_fs").unwrap_err();
        assert_eq!(dup.code, "duplicate");
        // 过期时间已过 → 拒绝
        let mut expired = nr("fs.write", "docs/**");
        expired.expires_at = now_secs() - 10.0;
        assert_eq!(
            create_rule(&root, expired, "writes_fs").unwrap_err().code,
            "expired"
        );
        let in_scope = args(&[("path", "deliverables/a.txt"), ("content", "x")]);
        assert!(match_rule(&root, "fs.write", "writes_fs", &in_scope).is_some());
        // 停用立即生效
        set_enabled(&root, &id, false).unwrap();
        assert!(match_rule(&root, "fs.write", "writes_fs", &in_scope).is_none());
        // 重新启用又能命中
        set_enabled(&root, &id, true).unwrap();
        assert!(match_rule(&root, "fs.write", "writes_fs", &in_scope).is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn max_uses_and_max_size_and_expiry_exhaust() {
        let root = tmp_root("exhaust");
        let mut a = nr("fs.write", "deliverables/**");
        a.max_uses = 1;
        a.max_size = 5;
        a.expires_at = now_secs() + 3600.0;
        create_rule(&root, a, "writes_fs").unwrap();
        // 超大小不命中
        let big = args(&[("path", "deliverables/a.txt"), ("content", "toolong")]);
        assert!(match_rule(&root, "fs.write", "writes_fs", &big).is_none());
        // 命中一次后次数耗尽
        let small = args(&[("path", "deliverables/a.txt"), ("content", "ok")]);
        assert!(match_rule(&root, "fs.write", "writes_fs", &small).is_some());
        assert!(match_rule(&root, "fs.write", "writes_fs", &small).is_none());
        let rules = load_rules(&root);
        assert_eq!(rules[0].status(now_secs()), "exhausted");
        assert!(!rules[0].enabled);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn update_and_delete_rule() {
        let root = tmp_root("crud");
        let r = create_rule(&root, nr("fs.write", "deliverables/**"), "writes_fs").unwrap();
        let id = r.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        let mut upd = nr("fs.write", "docs/**");
        upd.max_uses = 3;
        let u = update_rule(&root, &id, upd, "writes_fs").unwrap();
        assert_eq!(u.get("scope").and_then(|x| x.as_str()), Some("docs/**"));
        assert_eq!(u.get("max_uses").and_then(|x| x.as_f64()), Some(3.0));
        delete_rule(&root, &id).unwrap();
        assert!(load_rules(&root).is_empty());
        assert_eq!(delete_rule(&root, &id).unwrap_err().code, "not_found");
        let _ = fs::remove_dir_all(&root);
    }
}
