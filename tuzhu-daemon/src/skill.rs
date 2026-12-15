//! 技能（skill）：把「已注册工具」编排成一条可复用的工程流程。
//!
//! 技能本身不实现任何能力，只声明顺序、参数映射与验收口径。
//! 所以换掉领域插件时，技能文件不用改代码，只会报 `missing_tools` 诊断。
//!
//! 规范：`tuzhu/skill@1`
//!
//! ```json
//! {
//!   "schema": "tuzhu/skill@1",
//!   "id": "generic.make-product",
//!   "name": "造一个产品",
//!   "version": "0.1.0",
//!   "domain": "generic",
//!   "summary": "从一句话需求走到可交付工程包",
//!   "when": "用户说「做一个…」「出一版交付包」时",
//!   "inputs": [{"name":"sku","type":"string","required":true,"desc":"产品代号"}],
//!   "steps": [
//!     {"id":"plan","tool":"spec.plan","args":{"sku":"${sku}"},"on_error":"stop"}
//!   ],
//!   "expects": ["docs/README.md"],
//!   "gates": ["G13"],
//!   "hint": "交付包在哪、过了几道门、哪些还是 pending"
//! }
//! ```

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::json::{self, Json};

pub const SCHEMA: &str = "tuzhu/skill@1";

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
pub struct Skill {
    pub id: String,
    pub name: String,
    pub version: String,
    pub domain: String,
    pub summary: String,
    pub when: String,
    pub inputs: Vec<SkillInput>,
    pub steps: Vec<SkillStep>,
    pub expects: Vec<String>,
    pub gates: Vec<String>,
    pub hint: String,
    /// 技能来自哪：文件路径，或 `plugin:<name>`
    pub source: String,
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
            .map(|v| v.to_string())
            .collect(),
        None => Vec::new(),
    }
}

impl Skill {
    /// 从 `tuzhu/skill@1` JSON 解析；字段缺失只做最低限度兜底，语义校验交给 `validate`。
    pub fn parse(v: &Json) -> Result<Skill, String> {
        if !matches!(v, Json::Obj(_)) {
            return Err("技能文件顶层必须是对象".into());
        }
        let id = s(v, "id");
        if id.is_empty() {
            return Err("缺少 id".into());
        }
        let mut inputs = Vec::new();
        if let Some(arr) = v.get("inputs").and_then(|x| x.as_arr()) {
            for item in arr {
                let name = s(item, "name");
                if name.is_empty() {
                    return Err(format!("{}: 有输入项缺少 name", id));
                }
                inputs.push(SkillInput {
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
        let mut steps = Vec::new();
        if let Some(arr) = v.get("steps").and_then(|x| x.as_arr()) {
            for (i, item) in arr.iter().enumerate() {
                let tool = s(item, "tool");
                if tool.is_empty() {
                    return Err(format!("{}: 第 {} 步缺少 tool", id, i + 1));
                }
                let mut args = Vec::new();
                if let Some(Json::Obj(kv)) = item.get("args") {
                    for (k, val) in kv {
                        let txt = match val {
                            Json::Str(x) => x.clone(),
                            Json::Num(n) => format!("{}", n),
                            Json::Bool(b) => (if *b { "1" } else { "0" }).to_string(),
                            Json::Null => String::new(),
                            other => other.to_compact(),
                        };
                        args.push((k.clone(), txt));
                    }
                }
                let step_id = s_or(item, "id", &format!("step{}", i + 1));
                steps.push(SkillStep {
                    on_error: s_or(item, "on_error", "stop"),
                    desc: s(item, "desc"),
                    id: step_id,
                    tool,
                    args,
                });
            }
        }
        if steps.is_empty() {
            return Err(format!("{}: steps 不能为空", id));
        }
        Ok(Skill {
            domain: s_or(v, "domain", "generic"),
            name: s_or(v, "name", &id),
            version: s_or(v, "version", "0.1.0"),
            summary: s(v, "summary"),
            when: s(v, "when"),
            expects: str_list(v, "expects"),
            gates: str_list(v, "gates"),
            hint: s(v, "hint"),
            source: String::new(),
            inputs,
            steps,
            id,
        })
    }

    /// 语义校验：工具是否存在、占位符是否都有声明、参数是否合法。
    ///
    /// `known` 传当前注册表里的工具名；返回问题列表，空表示可用。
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
        o.set("summary", Json::Str(self.summary.clone()));
        o.set("when", Json::Str(self.when.clone()));
        o.set("hint", Json::Str(self.hint.clone()));
        o.set("source", Json::Str(self.source.clone()));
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

/// 取 `${name}` 里的变量名。
fn placeholders(tpl: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes: Vec<char> = tpl.chars().collect();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == '$' && bytes[i + 1] == '{' {
            let mut j = i + 2;
            let mut name = String::new();
            while j < bytes.len() && bytes[j] != '}' {
                name.push(bytes[j]);
                j += 1;
            }
            if j < bytes.len() && !name.is_empty() {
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

/// 扫描 `<root>/skills/*.json`。解析失败的文件不抛弃，收进 `bad` 让前端能提示。
pub fn load_dir(root: &Path) -> (Vec<Skill>, Vec<String>) {
    let dir = root.join("skills");
    let mut skills = Vec::new();
    let mut bad = Vec::new();
    let rd = match fs::read_dir(&dir) {
        Ok(r) => r,
        Err(_) => return (skills, bad),
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .map(|e| e.eq_ignore_ascii_case("json"))
                    .unwrap_or(false)
        })
        .collect();
    files.sort();
    for f in files {
        let txt = match fs::read_to_string(&f) {
            Ok(t) => t,
            Err(e) => {
                bad.push(format!("{}: 读取失败 {}", f.display(), e));
                continue;
            }
        };
        let v = match json::parse(&txt) {
            Ok(v) => v,
            Err(e) => {
                bad.push(format!("{}: JSON 解析失败 {}", f.display(), e));
                continue;
            }
        };
        match Skill::parse(&v) {
            Ok(mut sk) => {
                sk.source = f.display().to_string();
                skills.push(sk);
            }
            Err(e) => bad.push(format!("{}: {}", f.display(), e)),
        }
    }
    (skills, bad)
}

/// 把一组技能按 domain 分组，前端直接渲染。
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
            let items: Vec<Json> = skills
                .iter()
                .filter(|s| &s.domain == d)
                .map(|s| s.json(known))
                .collect();
            g.set("skills", Json::Arr(items));
            g
        })
        .collect();
    Json::Arr(groups)
}
