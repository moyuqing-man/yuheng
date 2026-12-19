//! 技能（skill）：把「已注册工具」编排成一条可复用的工程流程。
//!
//! 技能本身不实现任何能力，只声明顺序、参数映射与验收口径。
//! 所以换掉领域插件时，技能文件不用改代码，只会报 `missing_tools` 诊断。
//!
//! 规范：`yuheng/skill@1`（兼容旧协议 1 个版本）
//!
//! 两种类型：
//! - `workflow`（默认）：用 `steps[]` 编排已注册工具；
//! - `policy`：行为约定（`rules[]` + `apply_to[]` + `violations[]`），不绑定工具步骤。
//!
//! 合法性由 `audit` 八条判定（协议 / 引用 / 安全 / 可验收 / 来源 / 权重 / 合并重复 / 命名冲突），
//! 非法技能进 broken、禁止运行；内置技能位于 `skills/` 顶层并受 `skills.lock.json` 哈希保护。

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};

pub const SCHEMA: &str = "yuheng/skill@1";
pub const LEGACY_SCHEMA: &str = crate::legacy::LEGACY_SKILL_SCHEMA;
pub const LOCK_FILE: &str = "skills.lock.json";
pub const LOCK_SCHEMA: &str = "yuheng/skills.lock@1";
pub const POLICY_FILE: &str = "config/skills.policy.json";
pub const ARCHIVE_DIR: &str = "skills/_archive";
/// policy 技能 `apply_to` 允许的取值。
pub const APPLY_TO_ALLOWED: [&str; 6] = ["assist", "assistant", "team", "dispatch", "chat", "agent"];

#[derive(Debug, Clone)]
pub struct SkillInput {
    pub name: String,
    pub ty: String,
    pub required: bool,
    pub default: String,
    pub desc: String,
}

#[derive(Debug, Clone)]
pub struct SkillStep {
    pub id: String,
    pub tool: String,
    pub args: Vec<(String, String)>,
    pub on_error: String,
    pub desc: String,
}

#[derive(Debug, Clone)]
pub struct Risk {
    pub writes: bool,
    pub executes: bool,
    pub needs_confirm: bool,
    /// 三个布尔字段是否齐全合法。
    pub fields_ok: bool,
}

#[derive(Debug, Clone)]
pub struct Skill {
    pub schema: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub domain: String,
    pub kind: String,
    /// 声明值：`-1` 表示缺失或非法。
    pub weight: i64,
    pub weight_declared: bool,
    pub source_kind: String,
    pub author: String,
    pub status: String,
    pub approved_by: String,
    pub approved_at: String,
    pub direction: String,
    pub domains: Vec<String>,
    pub summary: String,
    pub when: String,
    pub inputs: Vec<SkillInput>,
    pub steps: Vec<SkillStep>,
    pub rules: Vec<String>,
    pub violations: Vec<String>,
    pub apply_to: Vec<String>,
    pub expects: Vec<String>,
    pub gates: Vec<String>,
    pub risk: Option<Risk>,
    pub variant_of: String,
    pub merged_from: Vec<String>,
    pub aliases: Vec<String>,
    pub note: String,
    /// 按域覆盖的输入默认值：`profiles[domain][input] = default`。
    pub profiles: Vec<(String, HashMap<String, String>)>,
    pub hint: String,
    /// 文件相对路径（如 `skills/doc.plain.json`）；插件来源为 `plugin:<name>`。
    pub path: String,
    /// 文件内容 sha256（加载时计算）。
    pub hash: String,
    /// 顶层内嵌脚本字段（script/command/shell/code）里的内容，用于安全审计。
    pub embedded: Vec<String>,
}

impl Default for Skill {
    fn default() -> Self {
        Skill {
            schema: SCHEMA.to_string(),
            id: String::new(),
            name: String::new(),
            version: "0.1.0".to_string(),
            domain: "generic".to_string(),
            kind: "workflow".to_string(),
            weight: -1,
            weight_declared: false,
            source_kind: String::new(),
            author: String::new(),
            status: String::new(),
            approved_by: String::new(),
            approved_at: String::new(),
            direction: String::new(),
            domains: Vec::new(),
            summary: String::new(),
            when: String::new(),
            inputs: Vec::new(),
            steps: Vec::new(),
            rules: Vec::new(),
            violations: Vec::new(),
            apply_to: Vec::new(),
            expects: Vec::new(),
            gates: Vec::new(),
            risk: None,
            variant_of: String::new(),
            merged_from: Vec::new(),
            aliases: Vec::new(),
            note: String::new(),
            profiles: Vec::new(),
            hint: String::new(),
            path: String::new(),
            hash: String::new(),
            embedded: Vec::new(),
        }
    }
}

fn s(o: &Json, key: &str) -> String {
    o.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

fn s_or(o: &Json, key: &str, default: &str) -> String {
    let v = s(o, key);
    if v.trim().is_empty() {
        default.to_string()
    } else {
        v
    }
}

fn str_list(o: &Json, key: &str) -> Vec<String> {
    match o.get(key).and_then(|v| v.as_arr()) {
        Some(items) => items
            .iter()
            .filter_map(|v| v.as_str())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect(),
        None => Vec::new(),
    }
}

fn val_text(v: &Json) -> String {
    match v {
        Json::Str(x) => x.clone(),
        Json::Num(n) => format!("{}", n),
        Json::Bool(b) => (if *b { "1" } else { "0" }).to_string(),
        Json::Null => String::new(),
        other => other.to_compact(),
    }
}

impl Skill {
    /// 从技能 JSON 解析；字段缺失只做最低限度兜底，语义校验交给 `validate` / `audit`。
    pub fn parse(v: &Json) -> Result<Skill, String> {
        if !matches!(v, Json::Obj(_)) {
            return Err("技能文件顶层必须是对象".into());
        }
        let id = s(v, "id");
        if id.is_empty() {
            return Err("缺少 id".into());
        }
        let kind = s_or(v, "kind", "workflow");
        let mut sk = Skill::default();
        sk.schema = s(v, "schema");
        sk.id = id.clone();
        sk.name = s_or(v, "name", &id);
        sk.version = s_or(v, "version", "0.1.0");
        sk.domain = s_or(v, "domain", "generic");
        sk.kind = kind.clone();
        if v.get("weight").is_some() && !v.get("weight").map(|x| x.is_null()).unwrap_or(true) {
            sk.weight_declared = true;
            if let Some(n) = v.get("weight").and_then(|x| x.as_f64()) {
                if n.is_finite() && n.fract() == 0.0 && (0.0..=100.0).contains(&n) {
                    sk.weight = n as i64;
                } else {
                    sk.weight = -1;
                }
            } else {
                sk.weight = -1;
            }
        }
        sk.source_kind = s(v, "source");
        sk.author = s(v, "author");
        sk.status = s(v, "status");
        sk.approved_by = s(v, "approved_by");
        sk.approved_at = s(v, "approved_at");
        sk.direction = s(v, "direction");
        if sk.direction.trim().is_empty() {
            sk.direction = id.clone();
        }
        sk.domains = str_list(v, "domains");
        if sk.domains.is_empty() {
            sk.domains = vec![sk.domain.clone()];
        }
        sk.summary = s(v, "summary");
        sk.when = s(v, "when");
        sk.rules = str_list(v, "rules");
        sk.violations = str_list(v, "violations");
        sk.apply_to = str_list(v, "apply_to");
        sk.expects = str_list(v, "expects");
        sk.gates = str_list(v, "gates");
        sk.variant_of = s(v, "variant_of");
        sk.merged_from = str_list(v, "merged_from");
        sk.aliases = str_list(v, "aliases");
        sk.note = s(v, "note");
        sk.hint = s(v, "hint");
        for key in ["script", "command", "shell", "code"] {
            let t = s(v, key);
            if !t.trim().is_empty() {
                sk.embedded.push(t);
            }
        }
        if let Some(Json::Obj(items)) = v.get("risk") {
            let mut fields_ok = true;
            let mut pick = |key: &str| -> bool {
                match v.get("risk").and_then(|r| r.get(key)).and_then(|x| x.as_bool()) {
                    Some(b) => b,
                    None => {
                        fields_ok = false;
                        false
                    }
                }
            };
            let writes = pick("writes");
            let executes = pick("executes");
            let needs_confirm = pick("needs_confirm");
            let _ = items;
            sk.risk = Some(Risk {
                writes,
                executes,
                needs_confirm,
                fields_ok,
            });
        } else if v.get("risk").is_some() && !v.get("risk").map(|x| x.is_null()).unwrap_or(true) {
            sk.risk = Some(Risk {
                writes: false,
                executes: false,
                needs_confirm: false,
                fields_ok: false,
            });
        }
        if let Some(Json::Obj(items)) = v.get("profiles") {
            for (dom, ov) in items {
                let mut m: HashMap<String, String> = HashMap::new();
                if let Some(Json::Obj(kv)) = Some(ov) {
                    for (k, val) in kv {
                        m.insert(k.clone(), val_text(val));
                    }
                }
                sk.profiles.push((dom.clone(), m));
            }
        }
        if let Some(arr) = v.get("inputs").and_then(|x| x.as_arr()) {
            for item in arr {
                let name = s(item, "name");
                if name.is_empty() {
                    return Err(format!("{}: 有输入项缺少 name", id));
                }
                sk.inputs.push(SkillInput {
                    ty: s_or(item, "type", "string"),
                    required: item
                        .get("required")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false),
                    default: s(item, "default"),
                    desc: s(item, "desc"),
                    name,
                });
            }
        }
        if let Some(arr) = v.get("steps").and_then(|x| x.as_arr()) {
            for (i, item) in arr.iter().enumerate() {
                let tool = s(item, "tool");
                if tool.is_empty() {
                    return Err(format!("{}: 第 {} 步缺少 tool", id, i + 1));
                }
                let mut args = Vec::new();
                if let Some(Json::Obj(kv)) = item.get("args") {
                    for (k, val) in kv {
                        args.push((k.clone(), val_text(val)));
                    }
                }
                let step_id = s_or(item, "id", &format!("step{}", i + 1));
                sk.steps.push(SkillStep {
                    on_error: s_or(item, "on_error", "stop"),
                    desc: s(item, "desc"),
                    id: step_id,
                    tool,
                    args,
                });
            }
        }
        if kind != "policy" && sk.steps.is_empty() {
            return Err(format!("{}: steps 不能为空（policy 技能才可省略）", id));
        }
        Ok(sk)
    }

    pub fn is_policy(&self) -> bool {
        self.kind == "policy"
    }

    /// 是否内置技能：位于 `skills/` 顶层、文件名不以 `_` 开头（不信任 JSON 自报）。
    pub fn is_builtin(&self) -> bool {
        is_builtin_path(&self.path)
    }

    /// 生效权重：缺失/非法按 100 处理（排序用），合法性由 audit 判。
    pub fn eff_weight(&self) -> u32 {
        if self.weight_declared && self.weight >= 0 && self.weight <= 100 {
            self.weight as u32
        } else {
            100
        }
    }

    pub fn level(&self) -> &'static str {
        match self.eff_weight() {
            0 => "builtin",
            1..=20 => "official",
            21..=60 => "community",
            _ => "draft",
        }
    }

    /// 某域下的输入默认值：基础默认值 + `profiles[domain]` 覆盖。
    pub fn defaults_for(&self, domain: &str) -> HashMap<String, String> {
        let mut m: HashMap<String, String> = HashMap::new();
        for inp in &self.inputs {
            m.insert(inp.name.clone(), inp.default.clone());
        }
        if !domain.is_empty() {
            for (d, ov) in &self.profiles {
                if d == domain {
                    for (k, v) in ov {
                        m.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        m
    }

    /// 语义校验：工具是否存在、占位符是否都有声明、参数是否合法（不含八条审计里的来源/权重/锁定）。
    pub fn validate(&self, known: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        let declared: Vec<&str> = self.inputs.iter().map(|i| i.name.as_str()).collect();
        for (i, inp) in self.inputs.iter().enumerate() {
            if !matches!(inp.ty.as_str(), "string" | "int" | "bool" | "number") {
                out.push(format!("inputs[{}].type 不支持 {}", i, inp.ty));
            }
            if declared.iter().filter(|n| **n == inp.name).count() > 1 {
                out.push(format!("输入名重复: {}", inp.name));
            }
        }
        for step in &self.steps {
            if step.tool == "skill.run" {
                out.push(format!("{}: 技能不能调用 skill.run（防套娃）", step.id));
            }
            if !known.iter().any(|k| k == &step.tool) {
                out.push(format!("{}: 工具 {} 不在注册表（缺插件？）", step.id, step.tool));
            }
            if !matches!(step.on_error.as_str(), "stop" | "continue") {
                out.push(format!("{}: on_error 只能是 stop / continue", step.id));
            }
            for (k, v) in &step.args {
                for ph in placeholders(v) {
                    if !declared.iter().any(|d| *d == ph) {
                        out.push(format!("{}: 参数 {} 引用了未声明的 ${{{}}}", step.id, k, ph));
                    }
                }
            }
        }
        for e in &self.expects {
            if e.contains("..") {
                out.push(format!("expects 不允许 ..: {}", e));
            }
        }
        out
    }

    pub fn json(&self, known: &[String]) -> Json {
        let mut o = Json::obj();
        o.set("schema", Json::Str(SCHEMA.into()));
        o.set("id", Json::Str(self.id.clone()));
        o.set("name", Json::Str(self.name.clone()));
        o.set("version", Json::Str(self.version.clone()));
        o.set("domain", Json::Str(self.domain.clone()));
        o.set("kind", Json::Str(self.kind.clone()));
        o.set("weight", Json::Num(self.eff_weight() as f64));
        o.set("weight_declared", Json::Bool(self.weight_declared));
        o.set("level", Json::Str(self.level().into()));
        o.set("source", Json::Str(self.source_kind.clone()));
        o.set("author", Json::Str(self.author.clone()));
        o.set("status", Json::Str(self.status.clone()));
        o.set("builtin", Json::Bool(self.is_builtin()));
        o.set("path", Json::Str(self.path.clone()));
        o.set("hash", Json::Str(self.hash.clone()));
        o.set("direction", Json::Str(self.direction.clone()));
        o.set(
            "domains",
            Json::Arr(self.domains.iter().cloned().map(Json::Str).collect()),
        );
        o.set("summary", Json::Str(self.summary.clone()));
        o.set("when", Json::Str(self.when.clone()));
        o.set("hint", Json::Str(self.hint.clone()));
        o.set("note", Json::Str(self.note.clone()));
        o.set("variant_of", Json::Str(self.variant_of.clone()));
        o.set(
            "aliases",
            Json::Arr(self.aliases.iter().cloned().map(Json::Str).collect()),
        );
        o.set(
            "merged_from",
            Json::Arr(self.merged_from.iter().cloned().map(Json::Str).collect()),
        );
        o.set(
            "rules",
            Json::Arr(self.rules.iter().cloned().map(Json::Str).collect()),
        );
        o.set(
            "violations",
            Json::Arr(self.violations.iter().cloned().map(Json::Str).collect()),
        );
        o.set(
            "apply_to",
            Json::Arr(self.apply_to.iter().cloned().map(Json::Str).collect()),
        );
        if let Some(r) = &self.risk {
            let mut x = Json::obj();
            x.set("writes", Json::Bool(r.writes));
            x.set("executes", Json::Bool(r.executes));
            x.set("needs_confirm", Json::Bool(r.needs_confirm));
            o.set("risk", x);
        }
        if !self.profiles.is_empty() {
            let mut p = Json::obj();
            for (d, kv) in &self.profiles {
                let mut x = Json::obj();
                for (k, v) in kv {
                    x.set(k, Json::Str(v.clone()));
                }
                p.set(d, x);
            }
            o.set("profiles", p);
        }
        o.set("steps_total", Json::Num(self.steps.len() as f64));

        let inputs: Vec<Json> = self
            .inputs
            .iter()
            .map(|i| {
                let mut x = Json::obj();
                x.set("name", Json::Str(i.name.clone()));
                x.set("type", Json::Str(i.ty.clone()));
                x.set("required", Json::Bool(i.required));
                if !i.default.is_empty() {
                    x.set("default", Json::Str(i.default.clone()));
                }
                x.set("desc", Json::Str(i.desc.clone()));
                x
            })
            .collect();
        o.set("inputs", Json::Arr(inputs));

        let steps: Vec<Json> = self
            .steps
            .iter()
            .map(|st| {
                let mut x = Json::obj();
                x.set("id", Json::Str(st.id.clone()));
                x.set("tool", Json::Str(st.tool.clone()));
                x.set("on_error", Json::Str(st.on_error.clone()));
                x.set("desc", Json::Str(st.desc.clone()));
                x.set("available", Json::Bool(known.iter().any(|k| k == &st.tool)));
                let mut a = Json::obj();
                for (k, v) in &st.args {
                    a.set(k, Json::Str(v.clone()));
                }
                x.set("args", a);
                x
            })
            .collect();
        o.set("steps", Json::Arr(steps));
        o.set("gates", Json::Arr(self.gates.iter().cloned().map(Json::Str).collect()));
        o.set(
            "expects",
            Json::Arr(self.expects.iter().cloned().map(Json::Str).collect()),
        );
        let problems: Vec<Json> = self
            .validate(known)
            .into_iter()
            .map(Json::Str)
            .collect();
        o.set("ok", Json::Bool(problems.is_empty()));
        o.set("problems", Json::Arr(problems));
        o
    }

    /// 写回技能文件用的规范 JSON（合并落盘 / 迁移用），与 `parse` 可往返。
    pub fn to_file_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("schema", Json::Str(SCHEMA.into()));
        o.set("id", Json::Str(self.id.clone()));
        o.set("name", Json::Str(self.name.clone()));
        o.set("version", Json::Str(self.version.clone()));
        o.set("domain", Json::Str(self.domain.clone()));
        o.set("kind", Json::Str(self.kind.clone()));
        o.set("weight", Json::Num(self.eff_weight() as f64));
        o.set("source", Json::Str(self.source_kind.clone()));
        o.set("author", Json::Str(self.author.clone()));
        if !self.status.trim().is_empty() {
            o.set("status", Json::Str(self.status.clone()));
        }
        if !self.approved_by.trim().is_empty() {
            o.set("approved_by", Json::Str(self.approved_by.clone()));
        }
        if !self.approved_at.trim().is_empty() {
            o.set("approved_at", Json::Str(self.approved_at.clone()));
        }
        o.set("direction", Json::Str(self.direction.clone()));
        o.set(
            "domains",
            Json::Arr(self.domains.iter().cloned().map(Json::Str).collect()),
        );
        if !self.aliases.is_empty() {
            o.set(
                "aliases",
                Json::Arr(self.aliases.iter().cloned().map(Json::Str).collect()),
            );
        }
        if !self.variant_of.trim().is_empty() {
            o.set("variant_of", Json::Str(self.variant_of.clone()));
        }
        if !self.merged_from.is_empty() {
            o.set(
                "merged_from",
                Json::Arr(self.merged_from.iter().cloned().map(Json::Str).collect()),
            );
        }
        o.set("summary", Json::Str(self.summary.clone()));
        o.set("when", Json::Str(self.when.clone()));
        if !self.inputs.is_empty() {
            let inputs: Vec<Json> = self
                .inputs
                .iter()
                .map(|i| {
                    let mut x = Json::obj();
                    x.set("name", Json::Str(i.name.clone()));
                    x.set("type", Json::Str(i.ty.clone()));
                    x.set("required", Json::Bool(i.required));
                    if !i.default.is_empty() {
                        x.set("default", Json::Str(i.default.clone()));
                    }
                    x.set("desc", Json::Str(i.desc.clone()));
                    x
                })
                .collect();
            o.set("inputs", Json::Arr(inputs));
        }
        if !self.steps.is_empty() {
            let steps: Vec<Json> = self
                .steps
                .iter()
                .map(|st| {
                    let mut x = Json::obj();
                    x.set("id", Json::Str(st.id.clone()));
                    x.set("tool", Json::Str(st.tool.clone()));
                    let mut a = Json::obj();
                    for (k, v) in &st.args {
                        a.set(k, Json::Str(v.clone()));
                    }
                    x.set("args", a);
                    x.set("on_error", Json::Str(st.on_error.clone()));
                    x.set("desc", Json::Str(st.desc.clone()));
                    x
                })
                .collect();
            o.set("steps", Json::Arr(steps));
        }
        if !self.rules.is_empty() {
            o.set(
                "rules",
                Json::Arr(self.rules.iter().cloned().map(Json::Str).collect()),
            );
        }
        if !self.violations.is_empty() {
            o.set(
                "violations",
                Json::Arr(self.violations.iter().cloned().map(Json::Str).collect()),
            );
        }
        if !self.apply_to.is_empty() {
            o.set(
                "apply_to",
                Json::Arr(self.apply_to.iter().cloned().map(Json::Str).collect()),
            );
        }
        o.set(
            "expects",
            Json::Arr(self.expects.iter().cloned().map(Json::Str).collect()),
        );
        o.set(
            "gates",
            Json::Arr(self.gates.iter().cloned().map(Json::Str).collect()),
        );
        if let Some(r) = &self.risk {
            let mut x = Json::obj();
            x.set("writes", Json::Bool(r.writes));
            x.set("executes", Json::Bool(r.executes));
            x.set("needs_confirm", Json::Bool(r.needs_confirm));
            o.set("risk", x);
        }
        if !self.profiles.is_empty() {
            let mut p = Json::obj();
            for (d, kv) in &self.profiles {
                let mut x = Json::obj();
                for (k, v) in kv {
                    x.set(k, Json::Str(v.clone()));
                }
                p.set(d, x);
            }
            o.set("profiles", p);
        }
        if !self.note.trim().is_empty() {
            o.set("note", Json::Str(self.note.clone()));
        }
        o.set("hint", Json::Str(self.hint.clone()));
        o
    }

    /// 把输入变量灌进每一步的参数表。
    pub fn render_args(
        &self,
        vars: &HashMap<String, String>,
    ) -> Vec<(String, HashMap<String, String>)> {
        let mut out = Vec::new();
        for st in &self.steps {
            let mut a = HashMap::new();
            for (k, v) in &st.args {
                a.insert(k.clone(), render(v, vars));
            }
            out.push((st.id.clone(), a));
        }
        out
    }
}

/* ------------------------------ 占位符与渲染 ------------------------------ */

/// 取 `${name}` 里的变量名。
pub fn placeholders(tpl: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = tpl.chars().collect();
    let mut i = 0;
    while i + 1 < chars.len() {
        if chars[i] == '$' && chars[i + 1] == '{' {
            let mut j = i + 2;
            let mut name = String::new();
            while j < chars.len() && chars[j] != '}' {
                name.push(chars[j]);
                j += 1;
            }
            if j < chars.len() && !name.is_empty() {
                out.push(name);
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// 替换 `${name}`；变量缺失时保留原样，让下游工具报出真实错误。
pub fn render(tpl: &str, vars: &HashMap<String, String>) -> String {
    if !tpl.contains("${") {
        return tpl.to_string();
    }
    let mut out = String::new();
    let chars: Vec<char> = tpl.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && i + 1 < chars.len() && chars[i + 1] == '{' {
            let mut j = i + 2;
            let mut name = String::new();
            while j < chars.len() && chars[j] != '}' {
                name.push(chars[j]);
                j += 1;
            }
            if j < chars.len() {
                match vars.get(&name) {
                    Some(v) => out.push_str(v),
                    None => {
                        out.push_str("${");
                        out.push_str(&name);
                        out.push('}');
                    }
                }
                i = j + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/* ------------------------------ 工具与来源信息 ------------------------------ */

#[derive(Debug, Clone)]
pub struct ToolInfo {
    pub name: String,
    /// 写类工具（WritesFs）
    pub writes: bool,
    /// 执行类工具（Executes / AlwaysConfirm）
    pub executes: bool,
}

impl ToolInfo {
    pub fn ro(name: &str) -> Self {
        ToolInfo {
            name: name.to_string(),
            writes: false,
            executes: false,
        }
    }
    pub fn new(name: &str, writes: bool, executes: bool) -> Self {
        ToolInfo {
            name: name.to_string(),
            writes,
            executes,
        }
    }
}

/// 相对路径是否为内置目录文件：`skills/<name>.json`，不带子目录，且文件名不以 `_` 开头。
pub fn is_builtin_path(rel: &str) -> bool {
    let r = rel.replace('\\', "/");
    if let Some(rest) = r.strip_prefix("skills/") {
        !rest.is_empty()
            && !rest.contains('/')
            && rest.to_ascii_lowercase().ends_with(".json")
            && !rest.starts_with('_')
    } else {
        false
    }
}

/* ------------------------------ 哈希与信号量 ------------------------------ */

/// 零依赖 SHA-256（FIPS 180-4）。
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for word in h.iter() {
        out.push_str(&format!("{:08x}", word));
    }
    out
}

/// 严格 semver（`major.minor.patch`）。
pub fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let parts: Vec<&str> = v.trim().split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let mut nums = [0u64; 3];
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        nums[i] = p.parse().ok()?;
    }
    Some((nums[0], nums[1], nums[2]))
}

pub fn semver_cmp(a: &str, b: &str) -> Ordering {
    match (parse_semver(a), parse_semver(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => a.cmp(b),
    }
}

pub fn bump_minor(v: &str) -> String {
    match parse_semver(v) {
        Some((maj, min, _)) => format!("{}.{}.0", maj, min + 1),
        None => "0.1.0".to_string(),
    }
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 东八区日期键 `YYYYMMDD`（与 team::day_key 同口径）。
pub fn today_key() -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = (ts + 8 * 3600).div_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!("{:04}{:02}{:02}", y, m, d)
}

/* ------------------------------ 八条合法性审计 ------------------------------ */

#[derive(Debug, Clone)]
pub struct Audit {
    pub legal: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub builtin: bool,
    pub weight: u32,
    pub level: &'static str,
    pub hash: String,
}

impl Audit {
    pub fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("legal", Json::Bool(self.legal));
        o.set(
            "errors",
            Json::Arr(self.errors.iter().cloned().map(Json::Str).collect()),
        );
        o.set(
            "warnings",
            Json::Arr(self.warnings.iter().cloned().map(Json::Str).collect()),
        );
        o.set("builtin", Json::Bool(self.builtin));
        o.set("weight", Json::Num(self.weight as f64));
        o.set("level", Json::Str(self.level.into()));
        o.set("hash", Json::Str(self.hash.clone()));
        o
    }
}

pub struct AuditEnv<'a> {
    pub known: &'a [ToolInfo],
    pub all: &'a [Skill],
    pub lock: Option<&'a Json>,
    pub archive_ids: &'a [String],
}

fn is_valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    if parts.len() < 2 {
        return false;
    }
    parts.iter().all(|p| {
        !p.is_empty()
            && p.chars()
                .next()
                .map(|c| c.is_ascii_lowercase())
                .unwrap_or(false)
            && p.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    })
}

fn looks_like_inline_script(text: &str) -> Option<&'static str> {
    let t = text.to_ascii_lowercase();
    let patterns = [
        "#!/",
        "<script",
        "javascript:",
        "$(",
        "`",
        "&&",
        "||",
        "os.system",
        "subprocess.",
        "eval(",
        "exec(",
        "powershell",
        "cmd.exe",
        "cmd /c",
        "bash -c",
        "sh -c",
        "rm -rf",
        "del /s",
        "wget ",
        "curl ",
    ];
    for p in patterns {
        if t.contains(p) {
            return Some(p);
        }
    }
    if text.contains('\n') || text.contains('\r') {
        return Some("多行脚本");
    }
    if text.chars().count() > 500 {
        return Some("超长内嵌脚本");
    }
    None
}

fn known_tool<'a>(known: &'a [ToolInfo], name: &str) -> Option<&'a ToolInfo> {
    known.iter().find(|t| t.name == name)
}

/// 把一个技能可能匹配的 id（自身 id + 别名）列出来。
fn ids_of(sk: &Skill) -> Vec<String> {
    let mut v = vec![sk.id.clone()];
    for a in &sk.aliases {
        if !v.contains(a) {
            v.push(a.clone());
        }
    }
    v
}

fn in_name_list(list: &[String], sk: &Skill) -> bool {
    let ids = ids_of(sk);
    ids.iter().any(|x| list.iter().any(|y| y == x))
}

/// 技能相似度（PC-49）：同 direction + 归一化步骤签名。
#[derive(Debug, Clone)]
pub struct Compare {
    pub same_direction: bool,
    /// 工具序列相似度（LCS 比例 `2*lcs/(la+lb)`）
    pub seq_sim: f64,
    /// 占位符集合 Jaccard
    pub ph_sim: f64,
    /// 是否只差域/默认值/描述（结构同构）
    pub isomorphic: bool,
    /// 必须合并（同方向 + 同构 + 相似度 ≥0.8）
    pub need_merge: bool,
    /// 同方向但结构不同：提示 variant_of，不合并
    pub variant_hint: bool,
}

fn step_tools(sk: &Skill) -> Vec<String> {
    sk.steps.iter().map(|st| st.tool.clone()).collect()
}

fn ph_set(sk: &Skill) -> HashSet<String> {
    let mut set = HashSet::new();
    for st in &sk.steps {
        for (_, v) in &st.args {
            for ph in placeholders(v) {
                set.insert(ph);
            }
        }
    }
    set
}

fn lcs_len(a: &[String], b: &[String]) -> usize {
    let mut dp = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            dp[i][j] = if a[i - 1] == b[j - 1] {
                dp[i - 1][j - 1] + 1
            } else {
                dp[i - 1][j].max(dp[i][j - 1])
            };
        }
    }
    dp[a.len()][b.len()]
}

fn is_isomorphic(a: &Skill, b: &Skill) -> bool {
    if a.kind != b.kind || a.steps.len() != b.steps.len() {
        return false;
    }
    // 输入名/类型/必填一致（默认值可不同）
    if a.inputs.len() != b.inputs.len() {
        return false;
    }
    for ia in &a.inputs {
        match b.inputs.iter().find(|ib| ib.name == ia.name) {
            Some(ib) => {
                if ia.ty != ib.ty || ia.required != ib.required {
                    return false;
                }
            }
            None => return false,
        }
    }
    // 步骤：工具、on_error、参数键、占位符名逐项一致
    for (sa, sb) in a.steps.iter().zip(b.steps.iter()) {
        if sa.tool != sb.tool || sa.on_error != sb.on_error {
            return false;
        }
        let ka: Vec<&String> = {
            let mut v: Vec<&String> = sa.args.iter().map(|(k, _)| k).collect();
            v.sort();
            v
        };
        let kb: Vec<&String> = {
            let mut v: Vec<&String> = sb.args.iter().map(|(k, _)| k).collect();
            v.sort();
            v
        };
        if ka != kb {
            return false;
        }
        for k in ka {
            let va = sa.args.iter().find(|(x, _)| x == k).map(|(_, v)| v).unwrap();
            let vb = sb.args.iter().find(|(x, _)| x == k).map(|(_, v)| v).unwrap();
            let mut pa = placeholders(va);
            let mut pb = placeholders(vb);
            pa.sort();
            pb.sort();
            if pa != pb {
                return false;
            }
        }
    }
    a.expects == b.expects && a.gates == b.gates
}

pub fn compare(a: &Skill, b: &Skill) -> Compare {
    let same_direction = !a.direction.trim().is_empty()
        && a.direction == b.direction
        && a.id != b.id;
    let ta = step_tools(a);
    let tb = step_tools(b);
    let seq_sim = if ta.is_empty() || tb.is_empty() {
        0.0
    } else {
        (2.0 * lcs_len(&ta, &tb) as f64) / ((ta.len() + tb.len()) as f64)
    };
    let pa = ph_set(a);
    let pb = ph_set(b);
    let union = pa.union(&pb).count();
    let ph_sim = if union == 0 {
        1.0
    } else {
        pa.intersection(&pb).count() as f64 / union as f64
    };
    let isomorphic = a.kind == "workflow" && is_isomorphic(a, b);
    let need_merge = same_direction
        && a.kind == "workflow"
        && b.kind == "workflow"
        && isomorphic
        && seq_sim >= 0.8
        && ph_sim >= 0.8;
    Compare {
        same_direction,
        seq_sim,
        ph_sim,
        isomorphic,
        need_merge,
        variant_hint: same_direction && !need_merge,
    }
}

/// 对一个技能执行八条合法性审计。
pub fn audit(sk: &Skill, env: &AuditEnv) -> Audit {
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let builtin = sk.is_builtin();

    /* 1 · 协议 */
    if sk.schema != SCHEMA && sk.schema != LEGACY_SCHEMA {
        errors.push(format!(
            "协议: schema 必须是 {}（兼容 {}），当前「{}」",
            SCHEMA, LEGACY_SCHEMA, sk.schema
        ));
    }
    if !is_valid_id(&sk.id) {
        errors.push(format!("协议: id 需形如 domain.verb（小写字母/数字/下划线），当前「{}」", sk.id));
    }
    if parse_semver(&sk.version).is_none() {
        errors.push(format!("协议: version 需为 semver（如 0.1.0），当前「{}」", sk.version));
    }
    if sk.name.trim().is_empty() {
        errors.push("协议: 缺少 name".into());
    }
    if sk.domain.trim().is_empty() {
        errors.push("协议: 缺少 domain".into());
    }
    if sk.summary.trim().is_empty() {
        errors.push("协议: 缺少 summary".into());
    }
    if sk.when.trim().is_empty() {
        errors.push("协议: 缺少 when（何时触发）".into());
    }
    if sk.kind != "workflow" && sk.kind != "policy" {
        errors.push(format!("协议: kind 只能是 workflow / policy，当前「{}」", sk.kind));
    }
    if sk.kind == "policy" {
        if sk.rules.is_empty() {
            errors.push("协议: policy 技能 rules 不能为空".into());
        }
        if sk.apply_to.is_empty() {
            errors.push("协议: policy 技能 apply_to 不能为空".into());
        }
        for a in &sk.apply_to {
            if !APPLY_TO_ALLOWED.contains(&a.as_str()) {
                errors.push(format!(
                    "协议: apply_to 含非法取值「{}」（允许：{}）",
                    a,
                    APPLY_TO_ALLOWED.join(" / ")
                ));
            }
        }
    } else if sk.steps.is_empty() {
        errors.push("协议: workflow 技能 steps 不能为空".into());
    }

    /* 2 · 引用 */
    {
        let declared: Vec<&str> = sk.inputs.iter().map(|i| i.name.as_str()).collect();
        for (i, inp) in sk.inputs.iter().enumerate() {
            if !matches!(inp.ty.as_str(), "string" | "int" | "bool" | "number") {
                errors.push(format!("引用: inputs[{}].type 不支持 {}", i, inp.ty));
            }
            if declared.iter().filter(|n| **n == inp.name).count() > 1 {
                errors.push(format!("引用: 输入名重复 {}", inp.name));
            }
        }
        for step in &sk.steps {
            if step.tool == "skill.run" {
                errors.push(format!("引用: {} 不能调用 skill.run（防套娃/自调用）", step.id));
            }
            if known_tool(env.known, &step.tool).is_none() {
                errors.push(format!("引用: {} 的工具 {} 不在注册表（缺插件？）", step.id, step.tool));
            }
            if !matches!(step.on_error.as_str(), "stop" | "continue") {
                errors.push(format!("引用: {} 的 on_error 只能是 stop / continue", step.id));
            }
            for (k, v) in &step.args {
                for ph in placeholders(v) {
                    if !declared.iter().any(|d| *d == ph) {
                        errors.push(format!("引用: {} 的参数 {} 引用了未声明的 ${{{}}}", step.id, k, ph));
                    }
                }
            }
        }
    }

    /* 3 · 安全 */
    {
        let mut writes_tool = false;
        let mut exec_tool = false;
        for step in &sk.steps {
            if let Some(t) = known_tool(env.known, &step.tool) {
                if t.writes {
                    writes_tool = true;
                }
                if t.executes {
                    exec_tool = true;
                }
            }
            for (k, v) in &step.args {
                if let Some(hit) = looks_like_inline_script(v) {
                    errors.push(format!(
                        "安全: {} 参数 {} 疑似内嵌命令/脚本（{}）；脚本请做成插件/sidecar",
                        step.id, k, hit
                    ));
                }
            }
        }
        for (i, raw) in sk.embedded.iter().enumerate() {
            errors.push(format!(
                "安全: 技能 JSON 不得内嵌命令/脚本字符串（发现内嵌字段 #{}）",
                i + 1
            ));
            let _ = raw;
        }
        if writes_tool || exec_tool {
            match &sk.risk {
                None => {
                    errors.push(format!(
                        "安全: 含写/执行类工具（writes={} executes={}）必须声明 risk{{writes,executes,needs_confirm}}",
                        writes_tool, exec_tool
                    ));
                }
                Some(r) => {
                    if !r.fields_ok {
                        errors.push("安全: risk 必须同时给出布尔字段 writes / executes / needs_confirm".into());
                    }
                    if writes_tool && !r.writes {
                        errors.push("安全: risk.writes 必须为 true（步骤含写类工具）".into());
                    }
                    if exec_tool && !r.executes {
                        errors.push("安全: risk.executes 必须为 true（步骤含执行类工具）".into());
                    }
                    if !r.needs_confirm {
                        errors.push("安全: 含写/执行类工具的技能必须 risk.needs_confirm=true".into());
                    }
                }
            }
        } else if let Some(r) = &sk.risk {
            if !r.fields_ok {
                errors.push("安全: risk 必须同时给出布尔字段 writes / executes / needs_confirm".into());
            }
        }
        for e in &sk.expects {
            let t = e.trim();
            if t.contains("..")
                || t.starts_with('/')
                || t.starts_with('\\')
                || (t.len() >= 2 && t.as_bytes()[1] == b':')
            {
                errors.push(format!("安全: expects 路径不得含 .. / 绝对路径：{}", e));
            }
        }
    }

    /* 4 · 可验收 */
    {
        if sk.kind == "policy" {
            if sk.violations.is_empty() {
                errors.push("可验收: policy 技能必须给出 violations[] 违规示例".into());
            }
        } else if sk.expects.is_empty() && sk.gates.is_empty() {
            errors.push("可验收: 至少给出 expects 或 gates 判据之一".into());
        }
    }

    /* 5 · 来源 */
    {
        if sk.source_kind.trim().is_empty() {
            errors.push("来源: source 不能为空（builtin/plugin/import/community）".into());
        } else if !matches!(
            sk.source_kind.as_str(),
            "builtin" | "plugin" | "import" | "community"
        ) {
            errors.push(format!(
                "来源: source 只能是 builtin/plugin/import/community，当前「{}」",
                sk.source_kind
            ));
        }
        if sk.author.trim().is_empty() {
            errors.push("来源: author 不能为空".into());
        }
        if builtin {
            if sk.source_kind != "builtin" {
                errors.push("来源: 内置目录技能 source 必须为 builtin".into());
            }
            match env.lock {
                None => errors.push("来源: 缺少 skills.lock.json（内置技能必须登记 sha256）".into()),
                Some(lock) => {
                    let entries = lock
                        .get("skills")
                        .and_then(|x| x.as_arr())
                        .cloned()
                        .unwrap_or_default();
                    let hit = entries.iter().find(|e| {
                        e.get("id").and_then(|x| x.as_str()) == Some(sk.id.as_str())
                            && e.get("path").and_then(|x| x.as_str()) == Some(sk.path.as_str())
                    });
                    match hit {
                        None => errors.push(format!(
                            "来源: 内置技能 {} 未在 skills.lock.json 登记（需重算 lock）",
                            sk.id
                        )),
                        Some(e) => {
                            let h = e.get("sha256").and_then(|x| x.as_str()).unwrap_or("");
                            if sk.hash.is_empty() || h != sk.hash {
                                errors.push(format!(
                                    "来源: {} 的文件哈希与 skills.lock.json 不一致（改动后需重算 lock）",
                                    sk.id
                                ));
                            }
                            let lv = e.get("version").and_then(|x| x.as_str()).unwrap_or("");
                            if !lv.is_empty() && lv != sk.version {
                                errors.push(format!(
                                    "来源: {} 的 version（{}）与 skills.lock.json（{}）不一致",
                                    sk.id, sk.version, lv
                                ));
                            }
                        }
                    }
                }
            }
        } else {
            if sk.source_kind == "builtin" {
                errors.push("来源: 非内置目录技能不得自报 source=builtin（伪造内置）".into());
            }
            if sk.source_kind == "import" || sk.source_kind == "community" {
                if sk.status == "approved" {
                    if sk.approved_by.trim().is_empty() || sk.approved_at.trim().is_empty() {
                        errors.push("来源: 外部技能已批准但缺批准人/时间（approved_by / approved_at）".into());
                    }
                } else if sk.status != "rejected" {
                    warnings.push("来源: 外部技能待用户审查（status=pending_review）".into());
                }
            }
        }
    }

    /* 6 · 权重 */
    {
        if !sk.weight_declared {
            warnings.push("权重: 缺少 weight，按 100 处理".into());
        } else if sk.weight < 0 || sk.weight > 100 {
            errors.push(format!(
                "权重: weight 必须是 0–100 的整数，当前「{}」",
                if sk.weight < 0 { "非法值".to_string() } else { sk.weight.to_string() }
            ));
        }
        if builtin {
            if sk.weight_declared && sk.weight != 0 {
                errors.push(format!("权重: 内置技能 weight 必须为 0，当前 {}", sk.weight));
            }
        } else if sk.weight_declared && sk.weight == 0 {
            errors.push("权重: weight=0 仅允许内置目录且在 skills.lock.json 登记的技能（伪造 weight 0）".into());
        }
    }

    /* 7 · 合并/重复 + 引用指向 */
    {
        let mut known_ids: Vec<String> = Vec::new();
        let mut dirs: HashMap<String, String> = HashMap::new();
        for other in env.all {
            known_ids.push(other.id.clone());
            dirs.insert(other.id.clone(), other.direction.clone());
            for a in &other.aliases {
                if !known_ids.contains(a) {
                    known_ids.push(a.clone());
                }
            }
        }
        for a in env.archive_ids {
            if !known_ids.contains(a) {
                known_ids.push(a.clone());
            }
        }
        if let Some(lock) = env.lock {
            if let Some(Json::Obj(items)) = lock.get("aliases") {
                for (k, _) in items {
                    if !known_ids.contains(k) {
                        known_ids.push(k.clone());
                    }
                }
            }
        }
        if !sk.variant_of.trim().is_empty() {
            if sk.variant_of == sk.id {
                errors.push("合并/重复: variant_of 不能指向自己".into());
            } else if !known_ids.iter().any(|x| x == &sk.variant_of) {
                errors.push(format!(
                    "合并/重复: variant_of 指向不存在的技能 {}",
                    sk.variant_of
                ));
            } else if let Some(d) = dirs.get(&sk.variant_of) {
                if !d.is_empty() && d != &sk.direction {
                    errors.push(format!(
                        "合并/重复: variant_of 必须指向同 direction 的技能（{} vs {}）",
                        sk.direction, d
                    ));
                }
            }
        }
        for m in &sk.merged_from {
            if !known_ids.iter().any(|x| x == m) {
                errors.push(format!("合并/重复: merged_from 指向不存在的技能 {}", m));
            }
        }
        for other in env.all {
            if other.path == sk.path || other.id == sk.id {
                continue;
            }
            let c = compare(sk, other);
            if c.need_merge {
                errors.push(format!(
                    "合并/重复: 与 {} 同方向（{}）且仅域/默认值不同（工具序列 {:.2}、占位符 {:.2}）→ need_merge，必须合并",
                    other.id, sk.direction, c.seq_sim, c.ph_sim
                ));
            } else if c.variant_hint {
                if sk.variant_of.trim().is_empty() {
                    warnings.push(format!(
                        "合并/重复: 与 {} 同 direction（{}）但结构不同，不合并；如确为变体请写 variant_of 并说明 note",
                        other.id, sk.direction
                    ));
                }
            }
        }
    }

    /* 8 · 命名冲突 */
    {
        // 同 id 多版本/多文件：按 weight → version（新）→ path 取一，落选者报冲突
        let mut same: Vec<&Skill> = env.all.iter().filter(|o| o.id == sk.id).collect();
        if same.len() > 1 {
            same.sort_by(|a, b| {
                a.eff_weight()
                    .cmp(&b.eff_weight())
                    .then_with(|| semver_cmp(&b.version, &a.version))
                    .then_with(|| a.path.cmp(&b.path))
            });
            if let Some(winner) = same.first() {
                if winner.path != sk.path {
                    errors.push(format!(
                        "命名冲突: 同 id {} 已被 {}（weight {} / v{}）占用，本文件被覆盖",
                        sk.id, winner.path, winner.eff_weight(), winner.version
                    ));
                }
            }
        }
        for other in env.all {
            if other.path == sk.path || other.id == sk.id {
                continue;
            }
            if other.id == sk.id {
                continue;
            }
            for a in &sk.aliases {
                if &other.id == a {
                    errors.push(format!("命名冲突: 别名 {} 与其他技能 id 冲突（{}）", a, other.id));
                }
            }
            for b in &other.aliases {
                if sk.id == *b {
                    errors.push(format!("命名冲突: id {} 与 {} 的别名冲突", sk.id, other.id));
                }
                for a in &sk.aliases {
                    if a == b {
                        errors.push(format!("命名冲突: 别名 {} 与 {} 的别名重复", a, other.id));
                    }
                }
            }
        }
    }

    Audit {
        legal: errors.is_empty(),
        errors,
        warnings,
        builtin,
        weight: sk.eff_weight(),
        level: sk.level(),
        hash: sk.hash.clone(),
    }
}

/* ------------------------------ 策略文件（pin / deny / allow_only） ------------------------------ */

#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub pin: Vec<String>,
    pub deny: Vec<String>,
    pub allow_only: Vec<String>,
}

impl Policy {
    pub fn denied(&self, sk: &Skill) -> bool {
        let ids = ids_of(sk);
        if ids.iter().any(|x| self.deny.iter().any(|y| y == x)) {
            return true;
        }
        if !self.allow_only.is_empty() && !ids.iter().any(|x| self.allow_only.iter().any(|y| y == x)) {
            return true;
        }
        false
    }
    pub fn pinned(&self, sk: &Skill) -> bool {
        in_name_list(&self.pin, sk)
    }
}

pub fn read_policy(root: &Path) -> Policy {
    let mut p = Policy::default();
    let path = root.join(POLICY_FILE);
    let txt = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return p,
    };
    let v = match json::parse(txt.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(_) => return p,
    };
    p.pin = str_list(&v, "pin");
    p.deny = str_list(&v, "deny");
    p.allow_only = str_list(&v, "allow_only");
    p
}

/* ------------------------------ 排序 ------------------------------ */

/// 选择优先级：`pin 优先 → weight 升序 → domain 精确匹配 → version 较新 → id 字典序`。
pub fn sort_skills(skills: &mut [Skill], query_domain: &str, policy: &Policy) {
    skills.sort_by(|a, b| {
        let pa = policy.pinned(a);
        let pb = policy.pinned(b);
        pb.cmp(&pa)
            .then_with(|| a.eff_weight().cmp(&b.eff_weight()))
            .then_with(|| {
                if query_domain.is_empty() {
                    Ordering::Equal
                } else {
                    domain_rank(b, query_domain).cmp(&domain_rank(a, query_domain))
                }
            })
            .then_with(|| semver_cmp(&b.version, &a.version))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn domain_rank(sk: &Skill, query_domain: &str) -> u8 {
    if sk.domain == query_domain {
        2
    } else if sk.domains.iter().any(|d| d == query_domain) {
        1
    } else {
        0
    }
}

/* ------------------------------ 加载 + 审计合并 ------------------------------ */

#[derive(Debug, Clone)]
pub struct Broken {
    pub path: String,
    pub id: String,
    pub errors: Vec<String>,
}

impl Broken {
    pub fn line(&self) -> String {
        format!(
            "{}: {}",
            if self.path.is_empty() { &self.id } else { &self.path },
            self.errors.join("；")
        )
    }
}

#[derive(Debug, Clone)]
pub struct NeedMerge {
    pub a: String,
    pub b: String,
    pub seq_sim: f64,
    pub ph_sim: f64,
}

impl NeedMerge {
    pub fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("a", Json::Str(self.a.clone()));
        o.set("b", Json::Str(self.b.clone()));
        o.set("seq_sim", Json::Num((self.seq_sim * 100.0).round() / 100.0));
        o.set("ph_sim", Json::Num((self.ph_sim * 100.0).round() / 100.0));
        o.set("reason", Json::Str("同 direction 且仅域/默认值不同，必须合并（need_merge）".into()));
        o
    }
}

pub struct Loaded {
    /// 合法且未被策略禁用的技能，已按选择优先级排序。
    pub skills: Vec<Skill>,
    /// 解析失败或审计非法的技能（禁止运行）。
    pub broken: Vec<Broken>,
    /// 合法但被 pin/deny/allow_only 策略禁用的技能。
    pub disabled: Vec<Broken>,
    /// 全部解析成功的候选（含非法/待合并的），供合并/诊断使用。
    pub candidates: Vec<Skill>,
    pub need_merge: Vec<NeedMerge>,
    pub aliases: HashMap<String, String>,
    pub policy: Policy,
    pub audit_map: HashMap<String, Audit>,
}

/// 技能 id 归一：大小写与 `-`/`_` 差异不算不同名（文件名常用连字符、内部 id 常用下划线）。
pub fn norm_skill_id(id: &str) -> String {
    id.trim().to_ascii_lowercase().replace('-', "_")
}

impl Loaded {
    /// 按 id 找技能；支持别名（如 `opinion.card` → `core.advise`），
    /// 并兼容文件名与内部 id 的连接符差异（`design.whole-first` 与 `design.whole_first` 视为同一个）。
    pub fn resolve(&self, id: &str) -> Option<&Skill> {
        let id = id.trim();
        if let Some(s) = self.skills.iter().find(|s| s.id == id) {
            return Some(s);
        }
        if let Some(target) = self.aliases.get(id) {
            if let Some(s) = self.skills.iter().find(|s| &s.id == target) {
                return Some(s);
            }
        }
        // 兜底：别名直接写在技能自身 aliases 里
        if let Some(s) = self.skills.iter().find(|s| s.aliases.iter().any(|a| a == id)) {
            return Some(s);
        }
        // 连接符/大小写归一后再比一次（M0 遗留问题 1）
        let want = norm_skill_id(id);
        self.skills
            .iter()
            .find(|s| norm_skill_id(&s.id) == want)
            .or_else(|| {
                self.skills.iter().find(|s| {
                    s.aliases.iter().any(|a| norm_skill_id(a) == want)
                })
            })
            .or_else(|| {
                self.aliases.iter().find_map(|(k, v)| {
                    if norm_skill_id(k) == want {
                        self.skills.iter().find(|s| &s.id == v)
                    } else {
                        None
                    }
                })
            })
    }

    pub fn audit_for(&self, id: &str) -> Option<&Audit> {
        self.audit_map.get(id)
    }

    pub fn broken_lines(&self) -> Vec<String> {
        self.broken.iter().map(|b| b.line()).collect()
    }
}

/// 读取技能目录（内置 `skills/` 顶层、草稿 `skills/_draft/`、外部 `.yuheng/skills/`）并解析；附带相对路径与 sha256。
pub fn parse_dir(root: &Path) -> (Vec<Skill>, Vec<String>) {
    let mut skills = Vec::new();
    let mut bad = Vec::new();
    scan_skill_dir(root, &["skills"], "skills/", true, &mut skills, &mut bad);
    scan_skill_dir(
        root,
        &["skills", "_draft"],
        "skills/_draft/",
        false,
        &mut skills,
        &mut bad,
    );
    scan_skill_dir(
        root,
        &[".yuheng", "skills"],
        ".yuheng/skills/",
        false,
        &mut skills,
        &mut bad,
    );
    (skills, bad)
}

fn scan_skill_dir(
    root: &Path,
    sub: &[&str],
    rel_prefix: &str,
    skip_underscore: bool,
    skills: &mut Vec<Skill>,
    bad: &mut Vec<String>,
) {
    let mut dir = root.to_path_buf();
    for part in sub {
        dir.push(part);
    }
    let rd = match fs::read_dir(&dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .map(|e| e.eq_ignore_ascii_case("json"))
                    .unwrap_or(false)
                && (!skip_underscore
                    || !p
                        .file_name()
                        .map(|n| n.to_string_lossy().starts_with('_'))
                        .unwrap_or(false))
        })
        .collect();
    files.sort();
    for f in files {
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let rel = format!("{}{}", rel_prefix, name);
        let txt = match fs::read_to_string(&f) {
            Ok(t) => t,
            Err(e) => {
                bad.push(format!("{}: 读取失败 {}", rel, e));
                continue;
            }
        };
        let v = match json::parse(txt.trim_start_matches('\u{feff}')) {
            Ok(v) => v,
            Err(e) => {
                bad.push(format!("{}: JSON 解析失败 {}", rel, e));
                continue;
            }
        };
        match Skill::parse(&v) {
            Ok(mut sk) => {
                sk.path = rel;
                sk.hash = sha256_hex(txt.as_bytes());
                skills.push(sk);
            }
            Err(e) => bad.push(format!("{}: {}", rel, e)),
        }
    }
}

/// 兼容旧调用：扫描 `skills/*.json`。
pub fn load_dir(root: &Path) -> (Vec<Skill>, Vec<String>) {
    parse_dir(root)
}

pub fn read_lock(root: &Path) -> Option<Json> {
    let txt = fs::read_to_string(root.join(LOCK_FILE)).ok()?;
    json::parse(txt.trim_start_matches('\u{feff}')).ok()
}

/// 递归收集 `skills/_archive/**/*.json` 里的技能 id（用于 merged_from 指向校验）。
pub fn archive_ids(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    collect_archive(&root.join(ARCHIVE_DIR), &mut out);
    out.sort();
    out.dedup();
    out
}

fn collect_archive(dir: &Path, out: &mut Vec<String>) {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_archive(&p, out);
        } else if p
            .extension()
            .map(|x| x.eq_ignore_ascii_case("json"))
            .unwrap_or(false)
        {
            if let Ok(txt) = fs::read_to_string(&p) {
                if let Ok(v) = json::parse(txt.trim_start_matches('\u{feff}')) {
                    if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                        if !id.trim().is_empty() {
                            out.push(id.to_string());
                        }
                    }
                }
            }
        }
    }
}

/// 加载 + 审计全部技能；非法进 broken（禁运行），策略 pin/deny/allow_only 生效。
pub fn load_all(root: &Path, known: &[ToolInfo]) -> Loaded {
    let (cands, parse_errs) = parse_dir(root);
    let lock = read_lock(root);
    let archive = archive_ids(root);
    let policy = read_policy(root);

    let mut broken: Vec<Broken> = parse_errs
        .into_iter()
        .map(|line| {
            let (path, msg) = match line.split_once(": ") {
                Some((p, m)) => (p.to_string(), m.to_string()),
                None => (String::new(), line.clone()),
            };
            Broken {
                path,
                id: String::new(),
                errors: vec![msg],
            }
        })
        .collect();

    let env = AuditEnv {
        known,
        all: &cands,
        lock: lock.as_ref(),
        archive_ids: &archive,
    };
    let audits: Vec<Audit> = cands.iter().map(|sk| audit(sk, &env)).collect();

    let mut legal_all: Vec<Skill> = Vec::new();
    let mut audit_map: HashMap<String, Audit> = HashMap::new();
    for (sk, a) in cands.iter().zip(audits.iter()) {
        if a.legal {
            legal_all.push(sk.clone());
            audit_map.insert(sk.id.clone(), a.clone());
        } else {
            broken.push(Broken {
                path: sk.path.clone(),
                id: sk.id.clone(),
                errors: a.errors.clone(),
            });
        }
    }

    // 别名表：合法技能自身的 aliases + lock 里指向现存技能的旧别名
    let mut aliases: HashMap<String, String> = HashMap::new();
    for sk in &legal_all {
        for a in &sk.aliases {
            aliases.insert(a.clone(), sk.id.clone());
        }
    }
    if let Some(l) = &lock {
        if let Some(Json::Obj(items)) = l.get("aliases") {
            for (old, target) in items {
                if let Some(t) = target.as_str() {
                    if legal_all.iter().any(|s| s.id == t) {
                        aliases.entry(old.clone()).or_insert_with(|| t.to_string());
                    }
                }
            }
        }
    }

    let mut skills: Vec<Skill> = Vec::new();
    let mut disabled: Vec<Broken> = Vec::new();
    for sk in legal_all {
        if policy.denied(&sk) {
            let reason = if in_name_list(&policy.deny, &sk) {
                "被 config/skills.policy.json 的 deny 禁用"
            } else {
                "不在 config/skills.policy.json 的 allow_only 白名单内"
            };
            disabled.push(Broken {
                path: sk.path.clone(),
                id: sk.id.clone(),
                errors: vec![reason.to_string()],
            });
        } else {
            skills.push(sk);
        }
    }
    sort_skills(&mut skills, "", &policy);

    let mut need_merge: Vec<NeedMerge> = Vec::new();
    for i in 0..cands.len() {
        for j in (i + 1)..cands.len() {
            let c = compare(&cands[i], &cands[j]);
            if c.need_merge {
                need_merge.push(NeedMerge {
                    a: cands[i].id.clone(),
                    b: cands[j].id.clone(),
                    seq_sim: c.seq_sim,
                    ph_sim: c.ph_sim,
                });
            }
        }
    }

    Loaded {
        skills,
        broken,
        disabled,
        candidates: cands,
        need_merge,
        aliases,
        policy,
        audit_map,
    }
}

/* ------------------------------ 锁定文件 ------------------------------ */

/// 扫描内置目录重算 lock（不写盘）；任何内置技能解析失败都会报错。
pub fn build_lock(root: &Path) -> Result<Json, String> {
    let dir = root.join("skills");
    let rd = fs::read_dir(&dir).map_err(|e| format!("读 skills/ 失败: {}", e))?;
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .map(|e| e.eq_ignore_ascii_case("json"))
                    .unwrap_or(false)
                && !p
                    .file_name()
                    .map(|n| n.to_string_lossy().starts_with('_'))
                    .unwrap_or(false)
        })
        .collect();
    files.sort();
    let mut entries: Vec<(String, Json)> = Vec::new();
    let mut derived_aliases: Vec<(String, String)> = Vec::new();
    for f in files {
        let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let rel = format!("skills/{}", name);
        let txt = fs::read_to_string(&f).map_err(|e| format!("读 {} 失败: {}", rel, e))?;
        let v = json::parse(txt.trim_start_matches('\u{feff}')).map_err(|e| format!("{}: JSON 解析失败 {}", rel, e))?;
        let sk = Skill::parse(&v).map_err(|e| format!("{}: {}", rel, e))?;
        if sk.id.trim().is_empty() {
            return Err(format!("{}: 缺少 id", rel));
        }
        let mut e = Json::obj();
        e.set("id", Json::Str(sk.id.clone()));
        e.set("version", Json::Str(sk.version.clone()));
        e.set("path", Json::Str(rel.clone()));
        e.set("sha256", Json::Str(sha256_hex(txt.as_bytes())));
        e.set("weight", Json::Num(sk.eff_weight() as f64));
        e.set(
            "source",
            Json::Str(if sk.source_kind.trim().is_empty() { "builtin".into() } else { sk.source_kind.clone() }),
        );
        e.set("builtin", Json::Bool(true));
        e.set(
            "aliases",
            Json::Arr(sk.aliases.iter().cloned().map(Json::Str).collect()),
        );
        for a in &sk.aliases {
            derived_aliases.push((a.clone(), sk.id.clone()));
        }
        entries.push((sk.id.clone(), e));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    // 保留既有 lock 里指向现存内置技能的旧别名（别名至少保留 1 版）
    let existing_ids: HashSet<String> = entries.iter().map(|(id, _)| id.clone()).collect();
    if let Some(old) = read_lock(root) {
        if let Some(Json::Obj(items)) = old.get("aliases") {
            for (k, v) in items {
                if let Some(t) = v.as_str() {
                    if existing_ids.contains(t) && !derived_aliases.iter().any(|(x, _)| x == k) {
                        derived_aliases.push((k.clone(), t.to_string()));
                    }
                }
            }
        }
    }
    let mut al = Json::obj();
    derived_aliases.sort();
    derived_aliases.dedup();
    for (k, v) in derived_aliases {
        al.set(&k, Json::Str(v));
    }

    let mut lock = Json::obj();
    lock.set("schema", Json::Str(LOCK_SCHEMA.into()));
    lock.set("generated_at", Json::Str(today_key()));
    lock.set("aliases", al);
    lock.set(
        "skills",
        Json::Arr(entries.into_iter().map(|(_, e)| e).collect()),
    );
    Ok(lock)
}

/// 重算并写入 `skills.lock.json`；返回 lock JSON（附带 `path` / `count`）。
pub fn write_lock(root: &Path) -> Result<Json, String> {
    let lock = build_lock(root)?;
    let path = root.join(LOCK_FILE);
    let mut txt = lock.to_pretty();
    txt.push('\n');
    fs::write(&path, txt).map_err(|e| format!("写 {} 失败: {}", LOCK_FILE, e))?;
    let mut out = lock;
    let count = out.get("skills").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0);
    out.set("path", Json::Str(LOCK_FILE.into()));
    out.set("count", Json::Num(count as f64));
    Ok(out)
}

/* ------------------------------ 合并（PC-49） ------------------------------ */

/// 纯函数：把一组同方向且只差域/默认值的技能合成一条（不落盘；落盘与回归由调用方做）。
pub fn merge_skills(parents: &[Skill]) -> Result<Skill, String> {
    if parents.len() < 2 {
        return Err("至少需要 2 条技能才能合并".into());
    }
    let primary = &parents[0];
    for other in &parents[1..] {
        let c = compare(primary, other);
        if !c.same_direction {
            return Err(format!(
                "{} 与 {} direction 不同（{} vs {}），不能合并",
                primary.id, other.id, primary.direction, other.direction
            ));
        }
        if !c.need_merge {
            return Err(format!(
                "{} 与 {} 结构不同（工具序列 {:.2}、占位符 {:.2}），不合并；如确为变体请改为 variant_of",
                primary.id, other.id, c.seq_sim, c.ph_sim
            ));
        }
    }
    let mut m = primary.clone();
    m.id = primary.id.clone();
    let best_ver = parents
        .iter()
        .map(|p| p.version.clone())
        .max_by(|a, b| semver_cmp(a, b))
        .unwrap_or_else(|| primary.version.clone());
    m.version = bump_minor(&best_ver);

    // domains 并集（含各自 domain 字段）
    let mut domains: Vec<String> = Vec::new();
    for p in parents {
        for d in std::iter::once(&p.domain).chain(p.domains.iter()) {
            let d = d.trim();
            if !d.is_empty() && !domains.iter().any(|x| x == d) {
                domains.push(d.to_string());
            }
        }
    }
    m.domains = domains.clone();

    // 权重取父技能最小值；任一为内置则合并为内置 0
    let any_builtin = parents
        .iter()
        .any(|p| p.is_builtin() || p.source_kind == "builtin");
    let min_w = parents.iter().map(|p| p.eff_weight()).min().unwrap_or(100);
    m.weight = if any_builtin { 0 } else { min_w as i64 };
    m.weight_declared = true;
    if any_builtin {
        m.source_kind = "builtin".to_string();
        if m.author.trim().is_empty() {
            m.author = "workspace".to_string();
        }
    }

    // aliases / merged_from
    let mut aliases: Vec<String> = Vec::new();
    for p in parents {
        if p.id != m.id && !aliases.contains(&p.id) {
            aliases.push(p.id.clone());
        }
    }
    for p in parents {
        for a in &p.aliases {
            if a != &m.id && !aliases.contains(a) {
                aliases.push(a.clone());
            }
        }
    }
    let mut merged_from: Vec<String> = Vec::new();
    for p in parents {
        if p.id != m.id && !merged_from.contains(&p.id) {
            merged_from.push(p.id.clone());
        }
        for x in &p.merged_from {
            if x != &m.id && !merged_from.contains(x) {
                merged_from.push(x.clone());
            }
        }
    }
    m.aliases = aliases;
    m.merged_from = merged_from;

    // profiles：按域保存输入默认值覆盖（与主技能不同的那些）
    let base = primary.defaults_for("");
    let mut profiles: Vec<(String, HashMap<String, String>)> = Vec::new();
    for d in &domains {
        let owner = parents
            .iter()
            .find(|p| &p.domain == d)
            .or_else(|| parents.iter().find(|p| p.domains.iter().any(|x| x == d)));
        if let Some(p) = owner {
            let pdef = p.defaults_for(d);
            let mut ov: HashMap<String, String> = HashMap::new();
            for (k, v) in &pdef {
                let b = base.get(k).cloned().unwrap_or_default();
                if b != *v {
                    ov.insert(k.clone(), v.clone());
                }
            }
            if !ov.is_empty() {
                profiles.push((d.clone(), ov));
            }
        }
    }
    m.profiles = profiles;
    Ok(m)
}

/// 逐域回归：合并后按各旧域取默认值渲染出的参数，必须与合并前每条父技能逐项一致。
pub fn regression_check(merged: &Skill, parents: &[Skill]) -> Vec<String> {
    let mut diffs: Vec<String> = Vec::new();
    for p in parents {
        let d = p.domain.as_str();
        let m_def = merged.defaults_for(d);
        let p_def = p.defaults_for(d);
        for inp in &p.inputs {
            let a = m_def.get(&inp.name).cloned().unwrap_or_default();
            let b = p_def.get(&inp.name).cloned().unwrap_or_default();
            if a != b {
                diffs.push(format!(
                    "领域 {} 输入 {} 默认值不一致：合并后={} 原={}",
                    d, inp.name, a, b
                ));
            }
        }
        let ra = merged.render_args(&m_def);
        let rb = p.render_args(&p_def);
        if ra.len() != rb.len() {
            diffs.push(format!("领域 {} 步骤数不一致", d));
            continue;
        }
        for (i, (a, b)) in ra.iter().zip(rb.iter()).enumerate() {
            if a != b {
                diffs.push(format!("领域 {} 第 {} 步渲染参数不一致", d, i + 1));
            }
        }
    }
    diffs
}

/// 把一组技能按 domain 分组（兼容旧接口）。
pub fn group_json(skills: &[Skill], known: &[String]) -> Json {
    let mut domains: Vec<String> = Vec::new();
    for s in skills {
        if !domains.contains(&s.domain) {
            domains.push(s.domain.clone());
        }
    }
    domains.sort();
    let groups: Vec<Json> = domains
        .iter()
        .map(|d| {
            let mut g = Json::obj();
            g.set("domain", Json::Str(d.clone()));
            let mut items: Vec<&Skill> = skills.iter().filter(|s| &s.domain == d).collect();
            items.sort_by(|a, b| {
                a.eff_weight()
                    .cmp(&b.eff_weight())
                    .then_with(|| semver_cmp(&b.version, &a.version))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let arr: Vec<Json> = items.iter().map(|s| s.json(known)).collect();
            g.set("skills", Json::Arr(arr));
            g
        })
        .collect();
    Json::Arr(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yuheng-skill-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("skills")).unwrap();
        d
    }

    fn known_full() -> Vec<ToolInfo> {
        vec![
            ToolInfo::ro("fs.list"),
            ToolInfo::ro("fs.read"),
            ToolInfo::ro("env.doctor"),
            ToolInfo::ro("chain.state"),
            ToolInfo::ro("gates.list"),
            ToolInfo::ro("gate.brief"),
            ToolInfo::ro("audit.list"),
            ToolInfo::ro("rag.search"),
            ToolInfo::ro("asset.get"),
            ToolInfo::ro("lab.estimate"),
            ToolInfo::new("rag.build", true, false),
            ToolInfo::new("lab.experiment", true, false),
            ToolInfo::new("fs.write", true, false),
            ToolInfo::new("chain.run", true, true),
            ToolInfo::new("sandbox.run", true, true),
            // 固件验证技能依赖 drone 插件提供的 fwlab 工具；测试的模拟注册表要与真实插件口径一致。
            ToolInfo::new("fwlab.prepare", true, false),
            ToolInfo::new("fwlab.run", true, true),
            ToolInfo::ro("fwlab.report"),
            // M5：PCB 设计技能依赖 pcb-design 插件提供的 5 个工具（lib/dfm 只读，sch/route/pack 写盘）。
            ToolInfo::ro("pcb.lib"),
            ToolInfo::new("pcb.sch", true, false),
            ToolInfo::new("pcb.route", true, false),
            ToolInfo::ro("pcb.dfm"),
            ToolInfo::new("pcb.pack", true, false),
        ]
    }

    fn known_names(infos: &[ToolInfo]) -> Vec<String> {
        infos.iter().map(|t| t.name.clone()).collect()
    }

    fn base_skill(id: &str) -> Skill {
        let mut sk = Skill::default();
        sk.schema = SCHEMA.into();
        sk.id = id.into();
        sk.name = "测试技能".into();
        sk.version = "0.1.0".into();
        sk.domain = "test".into();
        sk.kind = "workflow".into();
        sk.weight = 61;
        sk.weight_declared = true;
        sk.source_kind = "import".into();
        sk.author = "tester".into();
        sk.status = "approved".into();
        sk.approved_by = "user".into();
        sk.approved_at = "2026-12-16".into();
        sk.direction = format!("{}.dir", id);
        sk.domains = vec!["test".into()];
        sk.summary = "测试用".into();
        sk.when = "测试时".into();
        sk.path = format!("skills/_draft/{}.json", id);
        sk.hash = sha256_hex(id.as_bytes());
        sk.inputs.push(SkillInput {
            name: "asset".into(),
            ty: "string".into(),
            required: true,
            default: String::new(),
            desc: "目标".into(),
        });
        sk.steps.push(SkillStep {
            id: "list".into(),
            tool: "fs.list".into(),
            args: vec![("path".into(), "${asset}".into())],
            on_error: "stop".into(),
            desc: "列目录".into(),
        });
        sk.expects = vec!["runs/out".into()];
        sk
    }

    fn audit_one(sk: &Skill, known: &[ToolInfo], all: &[Skill]) -> Audit {
        audit(
            sk,
            &AuditEnv {
                known,
                all,
                lock: None,
                archive_ids: &[],
            },
        )
    }

    #[test]
    fn resolve_accepts_hyphen_alias_of_underscore_id() {
        // M0 遗留问题 1：文件名 design.whole-first.json 与内部 id design.whole_first 不一致
        let mut sk = base_skill("design.whole_first");
        sk.aliases = vec!["whole-first".into()];
        let loaded = Loaded {
            skills: vec![sk],
            broken: Vec::new(),
            disabled: Vec::new(),
            candidates: Vec::new(),
            need_merge: Vec::new(),
            aliases: HashMap::new(),
            policy: Policy::default(),
            audit_map: HashMap::new(),
        };
        assert!(loaded.resolve("design.whole_first").is_some());
        assert!(loaded.resolve("design.whole-first").is_some());
        assert!(loaded.resolve("DESIGN.WHOLE-FIRST").is_some());
        assert!(loaded.resolve("nope").is_none());
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn semver_helpers() {
        assert_eq!(parse_semver("1.2.3"), Some((1, 2, 3)));
        assert!(parse_semver("1.2").is_none());
        assert!(semver_cmp("1.2.0", "1.10.0") == Ordering::Less);
        assert_eq!(bump_minor("0.1.4"), "0.2.0");
    }

    #[test]
    fn parse_and_validate_workflow() {
        let sk = base_skill("test.ok");
        let known = known_names(&known_full());
        assert!(sk.validate(&known).is_empty(), "{:?}", sk.validate(&known));
        let a = audit_one(&sk, &known_full(), &[sk.clone()]);
        assert!(a.legal, "{:?}", a.errors);
    }

    #[test]
    fn legacy_schema_still_accepted() {
        let mut sk = base_skill("test.legacy");
        sk.schema = LEGACY_SCHEMA.into();
        let a = audit_one(&sk, &known_full(), &[sk.clone()]);
        assert!(a.legal, "{:?}", a.errors);
    }

    #[test]
    fn rule1_protocol_errors() {
        let mut sk = base_skill("test.bad");
        sk.schema = "other/skill@9".into();
        let a = audit_one(&sk, &known_full(), &[sk.clone()]);
        assert!(a.errors.iter().any(|e| e.starts_with("协议:")), "{:?}", a.errors);

        let mut bad_id = base_skill("BadID");
        bad_id.id = "BadID".into();
        let a = audit_one(&bad_id, &known_full(), &[bad_id.clone()]);
        assert!(a.errors.iter().any(|e| e.contains("domain.verb")), "{:?}", a.errors);

        let mut bad_ver = base_skill("test.ver");
        bad_ver.version = "1.x".into();
        let a = audit_one(&bad_ver, &known_full(), &[bad_ver.clone()]);
        assert!(a.errors.iter().any(|e| e.contains("semver")), "{:?}", a.errors);

        // policy 必须 rules 非空 + apply_to 合法
        let mut pol = base_skill("test.policy");
        pol.kind = "policy".into();
        pol.steps.clear();
        pol.expects.clear();
        pol.rules.clear();
        pol.apply_to = vec!["nope".into()];
        let a = audit_one(&pol, &known_full(), &[pol.clone()]);
        assert!(a.errors.iter().any(|e| e.contains("rules 不能为空")), "{:?}", a.errors);
        assert!(a.errors.iter().any(|e| e.contains("apply_to")), "{:?}", a.errors);
    }

    #[test]
    fn rule2_reference_errors() {
        let known = known_names(&known_full());
        // 未知工具
        let mut sk = base_skill("test.unknown_tool");
        sk.steps[0].tool = "no.such.tool".into();
        let a = audit_one(&sk, &known_full(), &[sk.clone()]);
        assert!(a.errors.iter().any(|e| e.contains("不在注册表")), "{:?}", a.errors);
        assert!(!a.legal);
        // 未声明占位符
        let mut sk2 = base_skill("test.ph");
        sk2.steps[0].args = vec![("path".into(), "${ghost}".into())];
        let a2 = audit_one(&sk2, &known_full(), &[sk2.clone()]);
        assert!(a2.errors.iter().any(|e| e.contains("未声明的 ${ghost}")), "{:?}", a2.errors);
        // 自调用
        let mut sk3 = base_skill("test.self");
        sk3.steps[0].tool = "skill.run".into();
        let a3 = audit_one(&sk3, &known_full(), &[sk3.clone()]);
        assert!(a3.errors.iter().any(|e| e.contains("skill.run")), "{:?}", a3.errors);
        let _ = known;
    }

    #[test]
    fn rule3_safety_errors() {
        // 写技能缺 risk
        let mut sk = base_skill("test.write");
        sk.steps.push(SkillStep {
            id: "build".into(),
            tool: "rag.build".into(),
            args: vec![],
            on_error: "stop".into(),
            desc: String::new(),
        });
        let a = audit_one(&sk, &known_full(), &[sk.clone()]);
        assert!(a.errors.iter().any(|e| e.contains("必须声明 risk")), "{:?}", a.errors);
        // 声明了但 needs_confirm=false
        sk.risk = Some(Risk {
            writes: true,
            executes: false,
            needs_confirm: false,
            fields_ok: true,
        });
        let a2 = audit_one(&sk, &known_full(), &[sk.clone()]);
        assert!(a2.errors.iter().any(|e| e.contains("needs_confirm=true")), "{:?}", a2.errors);
        // 内嵌脚本
        let mut sc = base_skill("test.script");
        sc.steps[0].args = vec![("path".into(), "$(rm -rf /)".into())];
        let a3 = audit_one(&sc, &known_full(), &[sc.clone()]);
        assert!(a3.errors.iter().any(|e| e.contains("内嵌命令/脚本")), "{:?}", a3.errors);
        // expects 越界
        let mut ex = base_skill("test.expects");
        ex.expects = vec!["../secret".into()];
        let a4 = audit_one(&ex, &known_full(), &[ex.clone()]);
        assert!(a4.errors.iter().any(|e| e.contains("expects")), "{:?}", a4.errors);
    }

    #[test]
    fn rule4_verifiable() {
        let mut sk = base_skill("test.noexpects");
        sk.expects.clear();
        sk.gates.clear();
        let a = audit_one(&sk, &known_full(), &[sk.clone()]);
        assert!(a.errors.iter().any(|e| e.contains("可验收")), "{:?}", a.errors);

        let mut pol = base_skill("test.pol");
        pol.kind = "policy".into();
        pol.steps.clear();
        pol.expects.clear();
        pol.gates.clear();
        pol.rules = vec!["任何建议必须带一句话结论".into()];
        pol.apply_to = vec!["assist".into()];
        pol.violations.clear();
        let a2 = audit_one(&pol, &known_full(), &[pol.clone()]);
        assert!(a2.errors.iter().any(|e| e.contains("violations")), "{:?}", a2.errors);
        pol.violations = vec!["没有一句话结论".into()];
        let a3 = audit_one(&pol, &known_full(), &[pol.clone()]);
        assert!(a3.legal, "{:?}", a3.errors);
    }

    #[test]
    fn rule5_source_and_lock() {
        // 非内置自报 builtin
        let mut fake = base_skill("test.fakebuiltin");
        fake.source_kind = "builtin".into();
        let a = audit_one(&fake, &known_full(), &[fake.clone()]);
        assert!(a.errors.iter().any(|e| e.contains("伪造内置") || e.contains("source")), "{:?}", a.errors);

        // 内置技能：无 lock 非法；有 lock 合法；改文件后哈希不一致非法
        let dir = tmp_dir("lock");
        let sk = base_skill("core.demo");
        let mut builtin = sk.clone();
        builtin.path = "skills/core.demo.json".into();
        builtin.source_kind = "builtin".into();
        builtin.author = "workspace".into();
        builtin.weight = 0;
        let txt = builtin.to_file_json().to_pretty();
        fs::write(dir.join("skills/core.demo.json"), &txt).unwrap();
        let mut b2 = builtin.clone();
        b2.hash = sha256_hex(txt.as_bytes());

        let env_no_lock = AuditEnv {
            known: &known_full(),
            all: &[b2.clone()],
            lock: None,
            archive_ids: &[],
        };
        let a = audit(&b2, &env_no_lock);
        assert!(a.errors.iter().any(|e| e.contains("skills.lock.json")), "{:?}", a.errors);

        let lock = build_lock(&dir).unwrap();
        assert_eq!(
            lock.get("skills").and_then(|x| x.as_arr()).unwrap()[0]
                .get("sha256")
                .and_then(|x| x.as_str()),
            Some(b2.hash.as_str())
        );
        let env = AuditEnv {
            known: &known_full(),
            all: &[b2.clone()],
            lock: Some(&lock),
            archive_ids: &[],
        };
        let a2 = audit(&b2, &env);
        assert!(a2.legal, "{:?}", a2.errors);
        // 篡改文件哈希
        let mut tampered = b2.clone();
        tampered.hash = sha256_hex(b"tampered");
        let a3 = audit(&tampered, &env);
        assert!(a3.errors.iter().any(|e| e.contains("哈希")), "{:?}", a3.errors);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rule6_weight_compliance() {
        // 非内置伪造 weight 0
        let mut fake = base_skill("test.weight0");
        fake.weight = 0;
        let a = audit_one(&fake, &known_full(), &[fake.clone()]);
        assert!(a.errors.iter().any(|e| e.contains("伪造 weight 0")), "{:?}", a.errors);
        // 越界权重
        let mut bad = base_skill("test.weight101");
        bad.weight = 101;
        let a2 = audit_one(&bad, &known_full(), &[bad.clone()]);
        assert!(a2.errors.iter().any(|e| e.contains("0–100")), "{:?}", a2.errors);
        // 缺失 weight → 100 + warning
        let mut miss = base_skill("test.noweight");
        miss.weight_declared = false;
        miss.weight = -1;
        let a3 = audit_one(&miss, &known_full(), &[miss.clone()]);
        assert!(a3.legal, "{:?}", a3.errors);
        assert_eq!(a3.weight, 100);
        assert!(a3.warnings.iter().any(|w| w.contains("缺少 weight")), "{:?}", a3.warnings);
        // 内置技能 weight 非 0 非法
        let dir = tmp_dir("builtin_w");
        let mut bi = base_skill("core.badw");
        bi.path = "skills/core.badw.json".into();
        bi.source_kind = "builtin".into();
        bi.author = "workspace".into();
        bi.weight = 5;
        fs::write(dir.join("skills/core.badw.json"), bi.to_file_json().to_pretty()).unwrap();
        let (cands, _) = parse_dir(&dir);
        let lock = build_lock(&dir).unwrap();
        let env = AuditEnv {
            known: &known_full(),
            all: &cands,
            lock: Some(&lock),
            archive_ids: &[],
        };
        let a4 = audit(&cands[0], &env);
        assert!(a4.errors.iter().any(|e| e.contains("内置技能 weight 必须为 0")), "{:?}", a4.errors);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rule7_merge_and_variant() {
        // 仅域/默认值不同 → need_merge，两者都非法
        let mut a = base_skill("test.a");
        a.domain = "drone".into();
        a.domains = vec!["drone".into()];
        a.direction = "test.shared".into();
        a.inputs[0].default = "x".into();
        let mut b = base_skill("test.b");
        b.path = "skills/_draft/test.b.json".into();
        b.domain = "handheld".into();
        b.domains = vec!["handheld".into()];
        b.direction = "test.shared".into();
        let all = vec![a.clone(), b.clone()];
        let aa = audit_one(&a, &known_full(), &all);
        let ab = audit_one(&b, &known_full(), &all);
        assert!(aa.errors.iter().any(|e| e.contains("need_merge")), "{:?}", aa.errors);
        assert!(ab.errors.iter().any(|e| e.contains("need_merge")), "{:?}", ab.errors);
        let cmp = compare(&a, &b);
        assert!(cmp.need_merge && cmp.isomorphic);

        // 合并：domains 并集、别名、版本 +1、profiles、逐域回归一致
        let merged = merge_skills(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(merged.id, "test.a");
        assert_eq!(merged.version, "0.2.0");
        assert!(merged.domains.contains(&"drone".to_string()));
        assert!(merged.domains.contains(&"handheld".to_string()));
        assert!(merged.aliases.contains(&"test.b".to_string()));
        assert!(merged.merged_from.contains(&"test.b".to_string()));
        assert_eq!(merged.defaults_for("handheld").get("asset").map(|x| x.as_str()), Some(""));
        assert!(regression_check(&merged, &[a.clone(), b.clone()]).is_empty());

        // 结构不同同方向：不合并，给 variant_of 提示
        let mut c = base_skill("test.c");
        c.direction = "test.shared".into();
        c.steps.push(SkillStep {
            id: "read".into(),
            tool: "fs.read".into(),
            args: vec![("path".into(), "${asset}".into())],
            on_error: "stop".into(),
            desc: String::new(),
        });
        let cmp2 = compare(&a, &c);
        assert!(!cmp2.need_merge && cmp2.variant_hint);
        let ac = audit_one(&c, &known_full(), &[a.clone(), c.clone()]);
        assert!(ac.legal, "{:?}", ac.errors);
        assert!(ac.warnings.iter().any(|w| w.contains("variant_of")), "{:?}", ac.warnings);
        assert!(merge_skills(&[a.clone(), c.clone()]).is_err());

        // merged_from 指向不存在 → 非法
        let mut bad_mf = base_skill("test.mf");
        bad_mf.merged_from = vec!["ghost.id".into()];
        let a4 = audit_one(&bad_mf, &known_full(), &[bad_mf.clone()]);
        assert!(a4.errors.iter().any(|e| e.contains("merged_from")), "{:?}", a4.errors);
    }

    #[test]
    fn rule8_naming_conflict() {
        let a = base_skill("test.dup");
        let mut b = base_skill("test.dup");
        b.path = "skills/_draft/zz.test.dup.json".into();
        b.hash = sha256_hex(b"other");
        let all = vec![a.clone(), b.clone()];
        let aa = audit_one(&a, &known_full(), &all);
        let ab = audit_one(&b, &known_full(), &all);
        assert!(aa.legal, "{:?}", aa.errors);
        assert!(ab.errors.iter().any(|e| e.contains("命名冲突")), "{:?}", ab.errors);

        // 别名与其他技能 id 冲突
        let mut c = base_skill("test.alias");
        c.aliases = vec!["test.dup".into()];
        c.direction = "test.other".into();
        let ac = audit_one(&c, &known_full(), &[a.clone(), c.clone()]);
        assert!(ac.errors.iter().any(|e| e.contains("别名")), "{:?}", ac.errors);
    }

    #[test]
    fn sorting_weight_pin_deny() {
        let mut a = base_skill("test.w80");
        a.weight = 80;
        let mut b = base_skill("test.w20");
        b.weight = 20;
        b.direction = "test.b".into();
        let mut c = base_skill("test.w0");
        c.weight = 0; // 仅用于排序测试（合法性由 audit 管）
        c.direction = "test.c".into();
        let mut d = base_skill("test.w20b");
        d.weight = 20;
        d.direction = "test.d".into();
        let mut list = vec![a.clone(), b.clone(), c.clone(), d.clone()];
        sort_skills(&mut list, "", &Policy::default());
        let ids: Vec<&str> = list.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, vec!["test.w0", "test.w20", "test.w20b", "test.w80"]);

        // pin 强制置顶（高于内置 0）
        let pol = Policy {
            pin: vec!["test.w80".into()],
            ..Policy::default()
        };
        let mut list2 = vec![a.clone(), b.clone(), c.clone()];
        sort_skills(&mut list2, "", &pol);
        assert_eq!(list2[0].id, "test.w80");

        // domain 精确匹配优先
        let mut x = base_skill("test.dom_a");
        x.domain = "generic".into();
        x.domains = vec!["generic".into()];
        x.weight = 20;
        x.direction = "test.x".into();
        let mut y = base_skill("test.dom_b");
        y.domain = "physics".into();
        y.domains = vec!["generic".into(), "physics".into()];
        y.weight = 20;
        y.direction = "test.y".into();
        let mut list3 = vec![x.clone(), y.clone()];
        sort_skills(&mut list3, "generic", &Policy::default());
        assert_eq!(list3[0].id, "test.dom_a");

        // deny / allow_only
        let pol2 = Policy {
            deny: vec!["test.w20".into()],
            ..Policy::default()
        };
        assert!(pol2.denied(&b) && !pol2.denied(&a));
        let pol3 = Policy {
            allow_only: vec!["test.w80".into()],
            ..Policy::default()
        };
        assert!(pol3.denied(&b) && !pol3.denied(&a));
    }

    #[test]
    fn existing_builtin_skills_all_legal_and_locked() {
        let root = std::env::var("YH_SKILL_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf());
        if !root.join("skills").is_dir() {
            return;
        }
        let loaded = load_all(&root, &known_full());
        assert!(loaded.broken.is_empty(), "broken: {:?}", loaded.broken_lines());
        assert!(loaded.disabled.is_empty(), "disabled: {:?}", loaded.disabled);
        assert!(
            loaded.skills.len() >= 10,
            "内置技能数：{:?}",
            loaded.skills.iter().map(|s| &s.id).collect::<Vec<_>>()
        );
        for sk in &loaded.skills {
            let a = loaded.audit_for(&sk.id).unwrap();
            assert!(a.legal, "{} 非法: {:?}", sk.id, a.errors);
            assert!(a.builtin, "{} 应为 builtin", sk.id);
            assert_eq!(a.weight, 0, "{} 权重应为 0", sk.id);
        }
        for want in ["doc.plain", "generic.build", "generic.intake", "generic.verify", "guard.plan", "physics.verify"] {
            assert!(loaded.skills.iter().any(|s| s.id == want), "缺少内置技能 {}", want);
        }
        assert!(loaded.need_merge.is_empty(), "内置技能不应有 need_merge: {:?}", loaded.need_merge);
        assert_eq!(loaded.aliases.get("opinion.card").map(|x| x.as_str()), Some("core.advise"));
        assert!(loaded.resolve("opinion.card").is_some());

        // lock 可重算且与磁盘一致
        let lock = build_lock(&root).unwrap();
        let on_disk = read_lock(&root).expect("缺少 skills.lock.json");
        assert_eq!(
            lock.get("skills").unwrap().to_compact(),
            on_disk.get("skills").unwrap().to_compact(),
            "skills.lock.json 与文件不一致，需要重算"
        );

        // 模板默认 61、非内置、合法（待审查 warning）
        let tpl_txt = fs::read_to_string(root.join("skills/_template.json")).unwrap();
        let tpl_v = json::parse(&tpl_txt).unwrap();
        let mut tpl = Skill::parse(&tpl_v).unwrap();
        assert_eq!(tpl.eff_weight(), 61);
        assert_eq!(tpl.source_kind, "import");
        tpl.path = "skills/_template.json".into();
        tpl.hash = sha256_hex(tpl_txt.as_bytes());
        let a = audit_one(&tpl, &known_full(), &[tpl.clone()]);
        assert!(a.legal, "模板应合法: {:?}", a.errors);
        assert!(!a.builtin);
    }
}
