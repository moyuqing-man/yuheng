//! 技能工具：`skill.list` / `skill.get` / `skill.run` / `skill.dryrun` / `skill.import` /
//! `skill.export` / `skill.review` / `skill.delete_draft` / `skill.audit` / `skill.lock` / `skill.merge`。
//!
//! 分工：
//! - 技能 = 声明式流程（steps 编排已注册工具，不实现能力）；policy 技能只声明行为规则；
//! - 插件 = 可执行能力（工具的真正实现，走进程协议）。
//!
//! 治理（PC-48/49/50/51/53）：
//! - 合法性由 `yuheng_daemon::skill::audit` 八条判定：非法技能进 broken、禁止运行；
//! - 内置技能位于 `skills/` 顶层，权重锁 0、受 `skills.lock.json` 哈希保护；
//! - `config/skills.policy.json` 的 pin/deny/allow_only 生效；
//! - 导入/外部技能落草稿区 `skills/_draft/`（weight 61–100、待用户审查），不直接改内置文件。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use yuheng_daemon::json::{self, Json};
use yuheng_daemon::skill::{self, Audit, Skill, ToolInfo};

use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn known_tools(root: &Path) -> Vec<ToolInfo> {
    let mut out: Vec<ToolInfo> = crate::registry::all()
        .iter()
        .map(|t| match t.safety {
            crate::registry::Safety::ReadOnly => ToolInfo::ro(t.name),
            crate::registry::Safety::WritesFs => ToolInfo::new(t.name, true, false),
            crate::registry::Safety::Executes => ToolInfo::new(t.name, true, true),
        })
        .collect();
    // 会话级自制工具（local.<name>）也算已知工具：自造技能可以直接编排它们
    for n in crate::localtools::names(root) {
        out.push(ToolInfo::new(&format!("local.{}", n), false, true));
    }
    out
}

fn known_names(infos: &[ToolInfo]) -> Vec<String> {
    infos.iter().map(|t| t.name.clone()).collect()
}

fn flag(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        args.get(key).map(|x| x.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

fn cut(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        chars[..n].iter().collect::<String>() + "…"
    }
}

fn s(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// 技能分组：内置（`skills/` 顶层）/ 草稿（`skills/_draft/`）/ 外部（`.yuheng/skills/`）。
fn group_of(sk: &Skill) -> &'static str {
    let p = sk.path.replace('\\', "/");
    if skill::is_builtin_path(&p) {
        "builtin"
    } else if p.starts_with("skills/_draft/") {
        "draft"
    } else if p.starts_with(".yuheng/skills/") {
        "external"
    } else {
        "other"
    }
}

fn review_status_of(sk: &Skill) -> String {
    if !sk.status.trim().is_empty() {
        sk.status.clone()
    } else if group_of(sk) == "draft" {
        "pending_review".to_string()
    } else {
        "approved".to_string()
    }
}

/// 技能 JSON + 审计字段（合法/权重/内置/错误/警告/等级/分组/审查状态）。
fn skill_json(sk: &Skill, known: &[String], audit: Option<&Audit>) -> Json {
    let mut o = sk.json(known);
    o.set("group", Json::Str(group_of(sk).into()));
    o.set("review_status", Json::Str(review_status_of(sk)));
    if let Some(a) = audit {
        o.set("legal", Json::Bool(a.legal));
        o.set("builtin", Json::Bool(a.builtin));
        o.set("weight", Json::Num(a.weight as f64));
        o.set("level", Json::Str(a.level.into()));
        o.set("hash", Json::Str(a.hash.clone()));
        o.set(
            "errors",
            Json::Arr(a.errors.iter().cloned().map(Json::Str).collect()),
        );
        o.set(
            "warnings",
            Json::Arr(a.warnings.iter().cloned().map(Json::Str).collect()),
        );
    }
    o
}

fn lock_status(root: &Path) -> Json {
    let on_disk = skill::read_lock(root);
    let rebuilt = skill::build_lock(root);
    let present = on_disk.is_some();
    let consistent = match (&on_disk, &rebuilt) {
        (Some(a), Ok(b)) => {
            a.get("skills").map(|x| x.to_compact()) == b.get("skills").map(|x| x.to_compact())
        }
        _ => false,
    };
    let mut o = Json::obj();
    o.set("present", Json::Bool(present));
    o.set("consistent", Json::Bool(consistent));
    o.set(
        "count",
        Json::Num(
            on_disk
                .as_ref()
                .and_then(|l| l.get("skills"))
                .and_then(|x| x.as_arr())
                .map(|a| a.len())
                .unwrap_or(0) as f64,
        ),
    );
    if !consistent && present {
        if let Ok(b) = &rebuilt {
            let on = on_disk
                .as_ref()
                .and_then(|l| l.get("skills"))
                .and_then(|x| x.as_arr())
                .cloned()
                .unwrap_or_default();
            let nb = b
                .get("skills")
                .and_then(|x| x.as_arr())
                .cloned()
                .unwrap_or_default();
            let mut stale: Vec<String> = Vec::new();
            for e in &nb {
                let id = s(e, "id");
                let old = on.iter().find(|x| s(x, "id") == id);
                match old {
                    None => stale.push(format!("{}（lock 未登记）", id)),
                    Some(o2) => {
                        if e.get("sha256") != o2.get("sha256") {
                            stale.push(format!("{}（哈希/版本已变化）", id));
                        }
                    }
                }
            }
            o.set("stale", Json::Arr(stale.into_iter().map(Json::Str).collect()));
        }
    }
    o
}

fn policy_json(p: &skill::Policy) -> Json {
    let mut o = Json::obj();
    o.set("pin", Json::Arr(p.pin.iter().cloned().map(Json::Str).collect()));
    o.set("deny", Json::Arr(p.deny.iter().cloned().map(Json::Str).collect()));
    o.set(
        "allow_only",
        Json::Arr(p.allow_only.iter().cloned().map(Json::Str).collect()),
    );
    o
}

fn broken_json(b: &skill::Broken) -> Json {
    let mut o = Json::obj();
    o.set("path", Json::Str(b.path.clone()));
    o.set("id", Json::Str(b.id.clone()));
    o.set(
        "errors",
        Json::Arr(b.errors.iter().cloned().map(Json::Str).collect()),
    );
    o
}

/// 把 id 解析成合法技能；找不到时给出 broken/disabled 的明确原因。
fn resolve_or_err(
    loaded: &skill::Loaded,
    id: &str,
) -> Result<Skill, ToolError> {
    match loaded.resolve(id) {
        Some(sk) => Ok(sk.clone()),
        None => {
            if let Some(b) = loaded.broken.iter().find(|b| b.id == id) {
                return Err(err(
                    "illegal",
                    format!("技能 {} 非法，禁止运行：{}", id, b.errors.join("；")),
                ));
            }
            if let Some(b) = loaded.disabled.iter().find(|b| b.id == id) {
                return Err(err(
                    "denied",
                    format!("技能 {} 已被策略禁用：{}", id, b.errors.join("；")),
                ));
            }
            Err(err("not_found", format!("没有技能 {}", id)))
        }
    }
}

/// 列出技能：按 domain 分组（兼容旧结构）+ by_group（内置/外部/草稿）+ 待审查队列 +
/// 合法性徽标（legal/weight/builtin/level）+ 合并候选 need_merge + 策略 + lock 状态。
pub fn skill_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    if flag(args, "template") {
        let mut o = Json::obj();
        o.set("schema", Json::Str(skill::SCHEMA.into()));
        o.set(
            "standard",
            Json::Arr(SKILL_STANDARD.iter().map(|s| Json::Str((*s).into())).collect()),
        );
        o.set("template", skill_template_json());
        o.set("doc", Json::Str(SKILL_DOC.into()));
        o.set(
            "note",
            Json::Str("照着 template 填 skill.create；缺必填项、步骤没写 desc、未声明占位符都会被拒绝；tools 数组可把工具和技能一起入库。".into()),
        );
        return Ok(o);
    }
    let domain = args.get("domain").map(|s| s.trim()).unwrap_or("");
    let infos = known_tools(root);
    let known = known_names(&infos);
    let mut loaded = skill::load_all(root, &infos);
    if !domain.is_empty() {
        skill::sort_skills(&mut loaded.skills, domain, &loaded.policy);
    }
    let views: Vec<Json> = loaded
        .skills
        .iter()
        .filter(|sk| {
            domain.is_empty() || sk.domain == domain || sk.domains.iter().any(|d| d == domain)
        })
        .map(|sk| skill_json(sk, &known, loaded.audit_for(&sk.id)))
        .collect();

    // 旧结构：按 domain 分组（组内保持已排序的优先级：weight → domain → version → id）
    let mut domains: Vec<String> = Vec::new();
    for sk in loaded.skills.iter().filter(|sk| {
        domain.is_empty() || sk.domain == domain || sk.domains.iter().any(|d| d == domain)
    }) {
        if !domains.contains(&sk.domain) {
            domains.push(sk.domain.clone());
        }
    }
    domains.sort();
    let groups: Vec<Json> = domains
        .iter()
        .map(|d| {
            let mut g = Json::obj();
            g.set("domain", Json::Str(d.clone()));
            let items: Vec<Json> = views
                .iter()
                .filter(|v| s(v, "domain") == *d)
                .cloned()
                .collect();
            g.set("skills", Json::Arr(items));
            g
        })
        .collect();

    // 新结构：by_group + counts + review_queue（PC-21 技能管理用）
    let mut by_group = Json::obj();
    let mut counts = Json::obj();
    for name in ["builtin", "external", "draft"] {
        let items: Vec<Json> = views
            .iter()
            .filter(|v| s(v, "group") == name)
            .cloned()
            .collect();
        counts.set(name, Json::Num(items.len() as f64));
        by_group.set(name, Json::Arr(items));
    }
    let review_queue: Vec<Json> = views
        .iter()
        .filter(|v| {
            let rs = s(v, "review_status");
            rs == "pending_review" || rs == "pending"
        })
        .cloned()
        .collect();

    let mut aliases = Json::obj();
    let mut al: Vec<(String, String)> = loaded
        .aliases
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    al.sort();
    for (k, v) in al {
        aliases.set(&k, Json::Str(v));
    }
    let lock = lock_status(root);
    let mut o = Json::obj();
    o.set("total", Json::Num(views.len() as f64));
    o.set("groups", Json::Arr(groups));
    o.set("by_group", by_group);
    o.set("counts", counts);
    o.set("review_queue", Json::Arr(review_queue));
    o.set(
        "broken",
        Json::Arr(loaded.broken.iter().map(|b| Json::Str(b.line())).collect()),
    );
    o.set(
        "broken_items",
        Json::Arr(loaded.broken.iter().map(broken_json).collect()),
    );
    o.set(
        "disabled",
        Json::Arr(loaded.disabled.iter().map(|b| Json::Str(b.line())).collect()),
    );
    o.set(
        "need_merge",
        Json::Arr(loaded.need_merge.iter().map(|n| n.to_json()).collect()),
    );
    o.set("aliases", aliases);
    o.set("policy", policy_json(&loaded.policy));
    o.set("lock", lock);
    Ok(o)
}

/// 看一个技能的完整定义 + 审计结果（前端在运行前用它渲染表单）。支持别名（如 opinion.card → core.advise）。
pub fn skill_get(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args
        .get("id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 id"))?;
    let infos = known_tools(root);
    let known = known_names(&infos);
    let loaded = skill::load_all(root, &infos);
    let sk = resolve_or_err(&loaded, id)?;
    let mut o = skill_json(&sk, &known, loaded.audit_for(&sk.id));
    let writes = sk.steps.iter().any(|st| {
        crate::registry::find(&st.tool)
            .map(|spec| spec.safety != crate::registry::Safety::ReadOnly)
            .unwrap_or(false)
    });
    o.set("writes", Json::Bool(writes));
    if sk.id != id {
        o.set("alias_of", Json::Str(sk.id.clone()));
    }
    o.set("file", Json::Str(sk.path.clone()));
    o.set(
        "raw",
        Json::Str(fs::read_to_string(root.join(&sk.path)).unwrap_or_default()),
    );
    o.set(
        "broken",
        Json::Arr(loaded.broken.iter().map(|b| Json::Str(b.line())).collect()),
    );
    Ok(o)
}

/// 跑一个技能：逐步调用工具，记录每步耗时与结果，最后核对产物是否生成。
///
/// 只有合法且未被策略禁用的技能能运行；别名（如 `opinion.card`）自动解析到主技能；
/// policy 技能没有工具步骤，运行即「加载并生效」，返回规则数。
pub fn skill_run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args
        .get("id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 id"))?;
    let infos = known_tools(root);
    let known = known_names(&infos);
    let loaded = skill::load_all(root, &infos);
    let sk = resolve_or_err(&loaded, id)?;

    // 二次防御：即使绕过 list，这里也再查一次合法性
    let lock = skill::read_lock(root);
    let archive = skill::archive_ids(root);
    let env = skill::AuditEnv {
        known: &infos,
        all: &loaded.skills,
        lock: lock.as_ref(),
        archive_ids: &archive,
    };
    let a = skill::audit(&sk, &env);
    if !a.legal {
        return Err(err(
            "illegal",
            format!("技能 {} 非法，禁止运行：{}", id, a.errors.join("；")),
        ));
    }

    let problems = sk.validate(&known);
    if !problems.is_empty() {
        return Err(err("usage", problems.join("；")));
    }

    let run_domain = args.get("domain").map(|s| s.trim()).unwrap_or("");
    let defaults = sk.defaults_for(run_domain);

    // 变量：先用（域画像覆盖后的）默认值，再用调用方传进来的覆盖
    let mut vars: HashMap<String, String> = HashMap::new();
    let mut missing: Vec<String> = Vec::new();
    for inp in &sk.inputs {
        let given = args
            .get(&inp.name)
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty());
        match given {
            Some(v) => {
                vars.insert(inp.name.clone(), v.to_string());
            }
            None => {
                let def = defaults
                    .get(&inp.name)
                    .cloned()
                    .unwrap_or_else(|| inp.default.clone());
                if inp.required && def.is_empty() {
                    missing.push(inp.name.clone());
                } else {
                    vars.insert(inp.name.clone(), def);
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err(err("usage", format!("缺少必填输入: {}", missing.join(", "))));
    }

    let rendered = sk.render_args(&vars);
    let mut steps_out = Vec::new();
    let mut failed: Option<(String, String)> = None;
    let started = Instant::now();

    for (idx, step) in sk.steps.iter().enumerate() {
        let a = &rendered[idx].1;
        let t0 = Instant::now();
        let res = crate::tools::call(root, &step.tool, a);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let mut row = Json::obj();
        row.set("id", Json::Str(step.id.clone()));
        row.set("tool", Json::Str(step.tool.clone()));
        row.set("ms", Json::Num((ms * 10.0).round() / 10.0));
        match res {
            Ok(data) => {
                row.set("ok", Json::Bool(true));
                row.set("data", Json::Str(cut(&data.to_compact(), 1200)));
                steps_out.push(row);
            }
            Err(e) => {
                row.set("ok", Json::Bool(false));
                row.set("code", Json::Str(e.code.to_string()));
                row.set("error", Json::Str(cut(&e.message, 600)));
                steps_out.push(row);
                let stop = step.on_error != "continue";
                if stop {
                    failed = Some((step.id.clone(), e.message.clone()));
                    break;
                }
            }
        }
    }

    // 产物核对：只核对存在性，不猜内容
    let mut artifacts = Vec::new();
    for rel in &sk.expects {
        let mut o = Json::obj();
        let p = root.join(rel);
        let exists = p.exists();
        o.set("path", Json::Str(rel.clone()));
        o.set("exists", Json::Bool(exists));
        if exists {
            if let Ok(meta) = fs::metadata(&p) {
                o.set("bytes", Json::Num(meta.len() as f64));
            }
        }
        artifacts.push(o);
    }

    let elapsed = started.elapsed().as_secs_f64();
    let ok = failed.is_none();
    let mut out = Json::obj();
    out.set("skill", Json::Str(sk.id.clone()));
    out.set("name", Json::Str(sk.name.clone()));
    out.set("domain", Json::Str(sk.domain.clone()));
    out.set("kind", Json::Str(sk.kind.clone()));
    out.set("weight", Json::Num(sk.eff_weight() as f64));
    out.set("level", Json::Str(sk.level().into()));
    out.set("version", Json::Str(sk.version.clone()));
    out.set("group", Json::Str(group_of(&sk).into()));
    if sk.id != id {
        out.set("alias_of", Json::Str(sk.id.clone()));
    }
    out.set("ok", Json::Bool(ok));
    out.set("seconds", Json::Num((elapsed * 100.0).round() / 100.0));
    out.set("vars", {
        let mut v = Json::obj();
        let mut keys: Vec<&String> = vars.keys().collect();
        keys.sort();
        for k in keys {
            v.set(k, Json::Str(vars.get(k).cloned().unwrap_or_default()));
        }
        v
    });
    out.set("steps", Json::Arr(steps_out));
    out.set("artifacts", Json::Arr(artifacts));
    out.set(
        "gates",
        Json::Arr(sk.gates.iter().cloned().map(Json::Str).collect()),
    );
    out.set("hint", Json::Str(sk.hint.clone()));
    if ok {
        out.set("conclusion", Json::Str(conclusion(&sk)));
    }
    if let Some((step, msg)) = failed {
        out.set("failed_step", Json::Str(step));
        out.set("error", Json::Str(cut(&msg, 600)));
    }

    crate::audit::log(
        root,
        "skill.run",
        &[
            ("skill", Json::Str(sk.id.clone())),
            ("ok", Json::Bool(ok)),
            ("seconds", Json::Num(elapsed)),
        ],
    );

    Ok(out)
}

fn conclusion(sk: &Skill) -> String {
    if sk.is_policy() {
        format!(
            "policy 技能已加载并生效：{} 条行为规则（weight {} · {}）",
            sk.rules.len(),
            sk.eff_weight(),
            sk.level()
        )
    } else {
        format!("{} 步全部执行", sk.steps.len())
    }
}

/* ------------------------------ 逐步试运行（PC-21） ------------------------------ */

/// `skill.dryrun`：逐步试运行。只读步骤真调工具；写/执行类步骤跳过并写明（不落盘、不弹审批）。
/// `stop_after=N` 只试到第 N 步（1 起）。非法技能禁止试运行。
pub fn skill_dryrun(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args
        .get("id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 id"))?;
    let infos = known_tools(root);
    let known = known_names(&infos);
    let loaded = skill::load_all(root, &infos);
    let sk = resolve_or_err(&loaded, id)?;

    if sk.is_policy() {
        let mut o = Json::obj();
        o.set("skill", Json::Str(sk.id.clone()));
        o.set("name", Json::Str(sk.name.clone()));
        o.set("kind", Json::Str("policy".into()));
        o.set("group", Json::Str(group_of(&sk).into()));
        o.set("dry_run", Json::Bool(true));
        o.set("ok", Json::Bool(true));
        o.set("executed", Json::Num(0.0));
        o.set("skipped", Json::Num(0.0));
        o.set("steps_total", Json::Num(0.0));
        o.set("steps", Json::Arr(Vec::new()));
        o.set("rules_total", Json::Num(sk.rules.len() as f64));
        return Ok(o);
    }

    let problems = sk.validate(&known);
    if !problems.is_empty() {
        let mut o = Json::obj();
        o.set("skill", Json::Str(sk.id.clone()));
        o.set("ok", Json::Bool(false));
        o.set("code", Json::Str("invalid".into()));
        o.set(
            "problems",
            Json::Arr(problems.into_iter().map(Json::Str).collect()),
        );
        return Ok(o);
    }
    let run_domain = args.get("domain").map(|s| s.trim()).unwrap_or("");
    let defaults = sk.defaults_for(run_domain);
    let mut vars: HashMap<String, String> = HashMap::new();
    for inp in &sk.inputs {
        let given = args
            .get(&inp.name)
            .map(|s| s.trim())
            .unwrap_or("");
        if !given.is_empty() {
            vars.insert(inp.name.clone(), given.to_string());
        } else {
            let def = defaults
                .get(&inp.name)
                .cloned()
                .unwrap_or_else(|| inp.default.clone());
            if def.is_empty() && inp.required {
                return Err(err("usage", format!("缺少必填输入: {}", inp.name)));
            }
            vars.insert(inp.name.clone(), def);
        }
    }
    let stop_after = args
        .get("stop_after")
        .and_then(|x| x.trim().parse::<usize>().ok())
        .filter(|n| *n > 0);
    let rendered = sk.render_args(&vars);
    let started = Instant::now();
    let mut rows: Vec<Json> = Vec::new();
    let mut failed_at: Option<String> = None;
    let mut executed = 0usize;
    let mut skipped = 0usize;

    for (idx, step) in sk.steps.iter().enumerate() {
        if let Some(n) = stop_after {
            if idx >= n {
                break;
            }
        }
        let a = &rendered[idx].1;
        let t0 = Instant::now();
        let mut row = Json::obj();
        row.set("id", Json::Str(step.id.clone()));
        row.set("tool", Json::Str(step.tool.clone()));
        row.set("args", {
            let mut m = Json::obj();
            let mut keys: Vec<&String> = a.keys().collect();
            keys.sort();
            for k in keys {
                m.set(k, Json::Str(a.get(k).cloned().unwrap_or_default()));
            }
            m
        });
        let spec = match crate::registry::find(&step.tool) {
            Some(sp) => sp,
            None => {
                row.set("ok", Json::Bool(false));
                row.set("code", Json::Str("missing_tool".into()));
                row.set(
                    "error",
                    Json::Str(format!("工具 {} 不在注册表（缺插件？）", step.tool)),
                );
                rows.push(row);
                failed_at = Some(step.id.clone());
                break;
            }
        };
        if spec.safety != crate::registry::Safety::ReadOnly {
            row.set("ok", Json::Bool(true));
            row.set("skipped", Json::Bool(true));
            row.set(
                "note",
                Json::Str(format!(
                    "写/执行类步骤（{}），试运行不执行；正式运行需确认闸门",
                    spec.safety.code()
                )),
            );
            row.set("ms", Json::Num(0.0));
            skipped += 1;
            rows.push(row);
            continue;
        }
        let res = crate::tools::call(root, &step.tool, a);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        row.set("ms", Json::Num((ms * 10.0).round() / 10.0));
        executed += 1;
        match res {
            Ok(data) => {
                row.set("ok", Json::Bool(true));
                row.set("data", Json::Str(cut(&data.to_compact(), 900)));
                rows.push(row);
            }
            Err(e) => {
                row.set("ok", Json::Bool(false));
                row.set("code", Json::Str(e.code.to_string()));
                row.set("error", Json::Str(cut(&e.message, 600)));
                rows.push(row);
                failed_at = Some(step.id.clone());
                if step.on_error != "continue" {
                    break;
                }
            }
        }
    }

    let elapsed = started.elapsed().as_secs_f64();
    let ok = failed_at.is_none();
    let mut out = Json::obj();
    out.set("skill", Json::Str(sk.id.clone()));
    out.set("name", Json::Str(sk.name.clone()));
    out.set("group", Json::Str(group_of(&sk).into()));
    out.set("dry_run", Json::Bool(true));
    out.set("ok", Json::Bool(ok));
    out.set("executed", Json::Num(executed as f64));
    out.set("skipped", Json::Num(skipped as f64));
    out.set("steps_total", Json::Num(sk.steps.len() as f64));
    out.set("seconds", Json::Num((elapsed * 100.0).round() / 100.0));
    out.set("steps", Json::Arr(rows));
    if let Some(f) = &failed_at {
        out.set("failed_step", Json::Str(f.clone()));
    }
    if let Some(n) = stop_after {
        out.set("stopped_after", Json::Num(n as f64));
    }
    crate::audit::log(
        root,
        "skill.dryrun",
        &[
            ("skill", Json::Str(sk.id.clone())),
            ("ok", Json::Bool(ok)),
            ("executed", Json::Num(executed as f64)),
            ("skipped", Json::Num(skipped as f64)),
        ],
    );
    Ok(out)
}

/* ------------------------------ 合法性审计 ------------------------------ */

/// 合法性审计：不带 id 审计全部；带 id 返回单条（含非法原因）。
pub fn skill_audit(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args.get("id").map(|s| s.trim()).unwrap_or("");
    let infos = known_tools(root);
    let known = known_names(&infos);
    let loaded = skill::load_all(root, &infos);

    if !id.is_empty() {
        if let Some(sk) = loaded.skills.iter().find(|s| s.id == id) {
            let mut row = skill_json(sk, &known, loaded.audit_for(&sk.id));
            row.set("legal", Json::Bool(true));
            return Ok(row);
        }
        if let Some(sk) = loaded
            .skills
            .iter()
            .find(|s| s.aliases.iter().any(|a| a == id))
        {
            let mut row = skill_json(sk, &known, loaded.audit_for(&sk.id));
            row.set("alias_of", Json::Str(sk.id.clone()));
            return Ok(row);
        }
        if let Some(b) = loaded.broken.iter().find(|b| b.id == id) {
            let mut row = Json::obj();
            row.set("id", Json::Str(b.id.clone()));
            row.set("path", Json::Str(b.path.clone()));
            row.set("legal", Json::Bool(false));
            row.set("builtin", Json::Bool(skill::is_builtin_path(&b.path)));
            row.set(
                "errors",
                Json::Arr(b.errors.iter().cloned().map(Json::Str).collect()),
            );
            row.set("warnings", Json::Arr(Vec::new()));
            return Ok(row);
        }
        if let Some(b) = loaded.disabled.iter().find(|b| b.id == id) {
            let mut row = Json::obj();
            row.set("id", Json::Str(b.id.clone()));
            row.set("path", Json::Str(b.path.clone()));
            row.set("legal", Json::Bool(true));
            row.set("disabled", Json::Bool(true));
            row.set("builtin", Json::Bool(skill::is_builtin_path(&b.path)));
            row.set("errors", Json::Arr(Vec::new()));
            row.set(
                "warnings",
                Json::Arr(b.errors.iter().cloned().map(Json::Str).collect()),
            );
            return Ok(row);
        }
        return Err(err("not_found", format!("没有技能 {}", id)));
    }

    let mut rows: Vec<Json> = Vec::new();
    for sk in &loaded.skills {
        rows.push(skill_json(sk, &known, loaded.audit_for(&sk.id)));
    }
    let mut broken: Vec<Json> = loaded.broken.iter().map(broken_json).collect();
    for d in &loaded.disabled {
        let mut x = broken_json(d);
        x.set("disabled", Json::Bool(true));
        broken.push(x);
    }
    let illegal = loaded.broken.len();
    let mut o = Json::obj();
    o.set("legal", Json::Bool(illegal == 0));
    o.set(
        "total",
        Json::Num((loaded.skills.len() + loaded.disabled.len() + loaded.broken.len()) as f64),
    );
    o.set("legal_count", Json::Num(loaded.skills.len() as f64));
    o.set("illegal_count", Json::Num(illegal as f64));
    o.set("disabled_count", Json::Num(loaded.disabled.len() as f64));
    o.set("skills", Json::Arr(rows));
    o.set("broken", Json::Arr(broken));
    o.set(
        "need_merge",
        Json::Arr(loaded.need_merge.iter().map(|n| n.to_json()).collect()),
    );
    o.set("lock", lock_status(root));
    o.set("policy", policy_json(&loaded.policy));
    Ok(o)
}

/// 重算并写入 `skills.lock.json`（内置技能 sha256 锁定）。dry_run=1 只算不写。
pub fn skill_lock(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    if flag(args, "dry_run") {
        let lock = skill::build_lock(root).map_err(|e| err("invalid", e))?;
        let mut out = lock;
        out.set("dry_run", Json::Bool(true));
        return Ok(out);
    }
    let lock = skill::write_lock(root).map_err(|e| err("invalid", e))?;
    crate::audit::log(
        root,
        "skill.lock",
        &[
            (
                "count",
                Json::Num(lock.get("count").and_then(|x| x.as_f64()).unwrap_or(0.0)),
            ),
            ("path", Json::Str(skill::LOCK_FILE.into())),
        ],
    );
    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("path", Json::Str(skill::LOCK_FILE.into()));
    out.set("count", lock.get("count").cloned().unwrap_or(Json::Num(0.0)));
    out.set("lock", lock);
    Ok(out)
}

/* ------------------------------ 合并（PC-49） ------------------------------ */

/// 合并两条（或多条）同方向且只差域/默认值的技能。
///
/// 流程：校验可合并 → 生成合并草案（domains 并集 / profiles / merged_from / 版本 +1 / 权重取 min）
/// → 逐域回归一致 → 写入主技能 → 其余归档 `skills/_archive/<日期>/` → 更新 lock 与别名。
pub fn skill_merge(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let raw = args.get("ids").map(|s| s.trim()).unwrap_or("");
    if raw.is_empty() {
        return Err(err("usage", "缺少 ids（逗号分隔，第一条为主技能）"));
    }
    let wanted: Vec<String> = raw
        .split([',', '，', ';', '；'])
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect();
    if wanted.len() < 2 {
        return Err(err("usage", "ids 至少需要 2 个技能 id"));
    }

    let infos = known_tools(root);
    let known = known_names(&infos);
    let loaded = skill::load_all(root, &infos);
    let mut parents: Vec<Skill> = Vec::new();
    for id in &wanted {
        // need_merge 候选按审计规则是「非法待合并」的，所以从全部候选里找（支持别名）
        let found = loaded
            .candidates
            .iter()
            .find(|s| &s.id == id)
            .or_else(|| {
                loaded
                    .aliases
                    .get(id)
                    .and_then(|t| loaded.candidates.iter().find(|s| &s.id == t))
            })
            .or_else(|| loaded.candidates.iter().find(|s| s.aliases.iter().any(|a| a == id)))
            .cloned()
            .ok_or_else(|| err("not_found", format!("没有可合并的技能 {}", id)))?;
        if parents.iter().any(|p| p.id == found.id) {
            continue;
        }
        parents.push(found);
    }
    if parents.len() < 2 {
        return Err(err("usage", "去重后不足 2 条不同技能"));
    }

    let mut merged = skill::merge_skills(&parents).map_err(|e| err("conflict", e))?;
    let diffs = skill::regression_check(&merged, &parents);
    if !diffs.is_empty() {
        return Err(err(
            "conflict",
            format!("逐域回归不一致，已中止合并：{}", diffs.join("；")),
        ));
    }
    let problems = merged.validate(&known);
    if !problems.is_empty() {
        return Err(err("invalid", problems.join("；")));
    }

    let primary = parents[0].clone();
    merged.path = primary.path.clone();
    if flag(args, "dry_run") {
        let mut out = Json::obj();
        out.set("ok", Json::Bool(true));
        out.set("dry_run", Json::Bool(true));
        out.set("merged_id", Json::Str(merged.id.clone()));
        out.set("version", Json::Str(merged.version.clone()));
        out.set(
            "domains",
            Json::Arr(merged.domains.iter().cloned().map(Json::Str).collect()),
        );
        out.set("merged", merged.to_file_json());
        out.set(
            "parents",
            Json::Arr(parents.iter().map(|p| Json::Str(p.id.clone())).collect()),
        );
        return Ok(out);
    }

    let day = skill::today_key();
    let archive_dir = root.join("skills").join("_archive").join(&day);
    let mut archived: Vec<String> = Vec::new();
    // 1) 归档其余父技能文件
    for p in parents.iter().skip(1) {
        let src = root.join(&p.path);
        if !src.is_file() {
            continue;
        }
        fs::create_dir_all(&archive_dir).map_err(|e| err("io", format!("建归档目录失败: {}", e)))?;
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{}.json", p.id));
        let dst = archive_dir.join(&name);
        if dst.exists() {
            let _ = fs::remove_file(&dst);
        }
        fs::rename(&src, &dst)
            .map_err(|e| err("io", format!("归档 {} 失败: {}", p.path, e)))?;
        archived.push(format!("skills/_archive/{}/{}", day, name));
    }

    // 2) 写入主技能（合并结果）
    let mut txt = merged.to_file_json().to_pretty();
    txt.push('\n');
    let dst = root.join(&primary.path);
    if let Some(dir) = dst.parent() {
        fs::create_dir_all(dir).map_err(|e| err("io", format!("建目录失败: {}", e)))?;
    }
    fs::write(&dst, &txt).map_err(|e| err("io", format!("写 {} 失败: {}", primary.path, e)))?;
    merged.hash = skill::sha256_hex(txt.as_bytes());

    // 3) 内置技能合并后重算 lock（别名写进 lock.aliases）
    let mut lock_updated = false;
    if merged.is_builtin() {
        skill::write_lock(root).map_err(|e| err("io", format!("重算 lock 失败: {}", e)))?;
        lock_updated = true;
    }

    crate::audit::log(
        root,
        "skill.merge",
        &[
            ("merged", Json::Str(merged.id.clone())),
            ("from", Json::Str(wanted.join(","))),
            ("version", Json::Str(merged.version.clone())),
        ],
    );

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("merged_id", Json::Str(merged.id.clone()));
    out.set("path", Json::Str(primary.path.clone()));
    out.set("version", Json::Str(merged.version.clone()));
    out.set(
        "domains",
        Json::Arr(merged.domains.iter().cloned().map(Json::Str).collect()),
    );
    out.set(
        "aliases",
        Json::Arr(merged.aliases.iter().cloned().map(Json::Str).collect()),
    );
    out.set(
        "merged_from",
        Json::Arr(merged.merged_from.iter().cloned().map(Json::Str).collect()),
    );
    out.set(
        "archived",
        Json::Arr(archived.into_iter().map(Json::Str).collect()),
    );
    out.set("lock_updated", Json::Bool(lock_updated));
    let mut reg: Vec<Json> = Vec::new();
    for p in &parents {
        let mut r = Json::obj();
        r.set("domain", Json::Str(p.domain.clone()));
        r.set("id", Json::Str(p.id.clone()));
        r.set("ok", Json::Bool(true));
        reg.push(r);
    }
    out.set("regression", Json::Arr(reg));
    Ok(out)
}

/* ------------------------------ 导入 / 导出 / 审查 / 删草稿（PC-21） ------------------------------ */

fn draft_dir(root: &Path) -> PathBuf {
    root.join("skills").join("_draft")
}

fn safe_skill_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

/// `skill.import`：导入技能 JSON（`yuheng/skill@1`，兼容旧协议 1 个版本）→ 补齐草稿元数据 → 八条审计 → 写草稿区待审查。
/// 缺工具 / 未声明占位符 / schema 不对 / id 冲突都给明确错误。
pub fn skill_import(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let json_arg = args.get("json").map(|x| x.trim()).unwrap_or("");
    let path_arg = args.get("path").map(|x| x.trim()).unwrap_or("");
    let (raw, from) = if !json_arg.is_empty() {
        (args.get("json").cloned().unwrap_or_default(), "inline".to_string())
    } else if !path_arg.is_empty() {
        if path_arg.contains("..") || path_arg.starts_with('/') || path_arg.contains(':') {
            return Err(err("usage", "path 必须是项目根内的相对路径"));
        }
        let txt = fs::read_to_string(root.join(path_arg))
            .map_err(|e| err("io", format!("读文件失败 {}: {}", path_arg, e)))?;
        (txt, path_arg.to_string())
    } else {
        return Err(err(
            "usage",
            "缺少 json（技能 JSON 文本）或 path（项目内文件路径）",
        ));
    };
    let mut v = json::parse(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| err("usage", format!("JSON 解析失败: {}", e)))?;
    if !matches!(v, Json::Obj(_)) {
        return Err(err("usage", "技能顶层必须是 JSON 对象"));
    }
    let schema = s(&v, "schema");
    if schema != skill::SCHEMA && schema != skill::LEGACY_SCHEMA {
        return Err(err(
            "usage",
            format!(
                "schema 必须是 {}（兼容旧 {}），实际是 {:?}",
                skill::SCHEMA,
                skill::LEGACY_SCHEMA,
                schema
            ),
        ));
    }
    let rename = args.get("rename").map(|x| x.trim()).unwrap_or("");
    let mut id = s(&v, "id").trim().to_string();
    if !rename.is_empty() {
        id = rename.to_string();
    }
    if !safe_skill_id(&id) {
        return Err(err(
            "usage",
            format!("id 非法：{:?}（只允许字母数字 . _ -，≤80）", id),
        ));
    }
    let kind = if s(&v, "kind") == "policy" {
        "policy"
    } else {
        "workflow"
    };

    // 写端只写新 schema；补齐草稿元数据：source=import、weight 61–100 草稿区、待审查
    v.set("schema", Json::Str(skill::SCHEMA.into()));
    v.set("id", Json::Str(id.clone()));
    if s(&v, "name").trim().is_empty() {
        v.set("name", Json::Str(id.clone()));
    }
    if s(&v, "version").trim().is_empty() {
        v.set("version", Json::Str("0.1.0".into()));
    }
    if s(&v, "domain").trim().is_empty() {
        v.set("domain", Json::Str("generic".into()));
    }
    let domain = s(&v, "domain");
    v.set("kind", Json::Str(kind.into()));
    if s(&v, "direction").trim().is_empty() {
        v.set("direction", Json::Str(id.clone()));
    }
    if v.get("domains").and_then(|x| x.as_arr()).is_none() {
        v.set("domains", Json::Arr(vec![Json::Str(domain)]));
    }
    if s(&v, "summary").trim().is_empty() {
        let n = s(&v, "name");
        v.set("summary", Json::Str(n));
    }
    if s(&v, "when").trim().is_empty() {
        v.set("when", Json::Str("用户主动调用时".into()));
    }
    if s(&v, "author").trim().is_empty() {
        v.set("author", Json::Str("imported".into()));
    }
    v.set("source", Json::Str("import".into()));
    let weight = v.get("weight").and_then(|x| x.as_f64()).unwrap_or(61.0);
    v.set(
        "weight",
        Json::Num(if !(61.0..=100.0).contains(&weight) {
            61.0
        } else {
            weight
        }),
    );
    v.set("status", Json::Str("pending_review".into()));
    v.set("review_status", Json::Str("pending_review".into()));
    v.set("imported_at", Json::Num(now_ts()));
    if !from.is_empty() && from != "inline" && s(&v, "imported_from").is_empty() {
        v.set("imported_from", Json::Str(from));
    }

    // 语义 + 八条合法性审计（按草稿区路径 skills/_draft/<id>.json 审）
    let infos = known_tools(root);
    let loaded = skill::load_all(root, &infos);
    let mut problems: Vec<String> = Vec::new();
    match Skill::parse(&v) {
        Ok(mut sk) => {
            sk.path = format!("skills/_draft/{}.json", id);
            sk.hash = skill::sha256_hex(v.to_pretty().as_bytes());
            let mut all = loaded.skills.clone();
            all.push(sk.clone());
            let lock = skill::read_lock(root);
            let archive = skill::archive_ids(root);
            let env = skill::AuditEnv {
                known: &infos,
                all: &all,
                lock: lock.as_ref(),
                archive_ids: &archive,
            };
            let a = skill::audit(&sk, &env);
            problems.extend(a.errors);
        }
        Err(e) => problems.push(e),
    }
    if !problems.is_empty() {
        let mut o = Json::obj();
        o.set("ok", Json::Bool(false));
        o.set("code", Json::Str("invalid".into()));
        o.set("id", Json::Str(id));
        o.set(
            "problems",
            Json::Arr(problems.into_iter().map(Json::Str).collect()),
        );
        return Ok(o);
    }

    // id 冲突：任何分组已存在同名 → 拒绝（要求改名）
    let exists = loaded.skills.iter().any(|sk| sk.id == id)
        || loaded.broken.iter().any(|b| b.id == id)
        || draft_dir(root).join(format!("{}.json", id)).is_file();
    if exists {
        return Err(err(
            "conflict",
            format!(
                "技能 id「{}」已存在：请改名后导入（rename=新id）或在技能页处理已有草稿",
                id
            ),
        ));
    }

    let dir = draft_dir(root);
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建草稿目录失败: {}", e)))?;
    let target = dir.join(format!("{}.json", id));
    let mut txt = v.to_pretty();
    txt.push('\n');
    fs::write(&target, txt).map_err(|e| err("io", format!("写草稿失败: {}", e)))?;
    crate::audit::log(
        root,
        "skill.import",
        &[
            ("skill", Json::Str(id.clone())),
            ("path", Json::Str(target.display().to_string())),
            ("kind", Json::Str(kind.into())),
        ],
    );
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("id", Json::Str(id.clone()));
    o.set("group", Json::Str("draft".into()));
    o.set("kind", Json::Str(kind.into()));
    o.set("path", Json::Str(target.display().to_string()));
    o.set("review_status", Json::Str("pending_review".into()));
    o.set("weight", v.get("weight").cloned().unwrap_or(Json::Num(61.0)));
    o.set("schema_written", Json::Str(skill::SCHEMA.into()));
    Ok(o)
}

/// `skill.export`：导出技能 JSON（原样返回文件内容 + 分组/路径）。
pub fn skill_export(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args.get("id").map(|x| x.trim()).unwrap_or("");
    if id.is_empty() {
        return Err(err("usage", "缺少 id"));
    }
    let infos = known_tools(root);
    let loaded = skill::load_all(root, &infos);
    let sk = resolve_or_err(&loaded, id)?;
    let raw = fs::read_to_string(root.join(&sk.path)).unwrap_or_default();
    let mut o = Json::obj();
    o.set("id", Json::Str(sk.id.clone()));
    o.set("group", Json::Str(group_of(&sk).into()));
    o.set("filename", Json::Str(format!("{}.json", sk.id)));
    o.set("path", Json::Str(sk.path.clone()));
    o.set("json", Json::Str(raw));
    Ok(o)
}

/// 审查队列：不带 action 列出待审查草稿；`action=approve|reject|weight` 处理 `skills/_draft/` 的草稿。
/// 内置技能不在这里审（随版本走 lock 校验）。
pub fn skill_review(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let action = args
        .get("action")
        .map(|x| x.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let id = args.get("id").map(|x| x.trim().to_string()).unwrap_or_default();
    let infos = known_tools(root);
    let known = known_names(&infos);
    if action.is_empty() {
        let loaded = skill::load_all(root, &infos);
        let mut rows: Vec<Json> = Vec::new();
        for sk in &loaded.skills {
            if group_of(sk) != "draft" {
                continue;
            }
            let rs = review_status_of(sk);
            if rs == "pending_review" || rs == "pending" {
                rows.push(skill_json(sk, &known, loaded.audit_for(&sk.id)));
            }
        }
        let mut out = Json::obj();
        out.set("count", Json::Num(rows.len() as f64));
        out.set("items", Json::Arr(rows));
        return Ok(out);
    }
    if id.is_empty() {
        return Err(err("usage", "缺少 id"));
    }
    if !safe_skill_id(&id) {
        return Err(err("usage", "id 非法"));
    }
    let path = draft_dir(root).join(format!("{}.json", id));
    if !path.is_file() {
        return Err(err(
            "not_found",
            format!(
                "没有草稿技能 {}（只有草稿可审查；内置技能随版本走 lock 校验）",
                id
            ),
        ));
    }
    let raw = fs::read_to_string(&path).map_err(|e| err("io", format!("读草稿失败: {}", e)))?;
    let mut v = json::parse(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| err("io", format!("草稿 JSON 坏: {}", e)))?;
    let note;
    match action.as_str() {
        "approve" => {
            v.set("status", Json::Str("approved".into()));
            v.set("approved_by", Json::Str("owner".into()));
            v.set("approved_at", Json::Str(skill::today_key()));
            v.set("review_status", Json::Str("approved".into()));
            note = "已通过审查（仍留在草稿区，定权后可被显式调用）".to_string();
        }
        "reject" => {
            v.set("status", Json::Str("rejected".into()));
            v.set("review_status", Json::Str("rejected".into()));
            note = "已驳回（草稿保留留痕，不参与推荐）".to_string();
        }
        "weight" => {
            let w = args
                .get("weight")
                .map(|x| x.trim())
                .unwrap_or("")
                .parse::<f64>()
                .map_err(|_| err("usage", "weight 需要 0–100 的数字"))?;
            if !(0.0..=100.0).contains(&w) {
                return Err(err("usage", "weight 必须在 0–100"));
            }
            if w == 0.0 {
                return Err(err(
                    "usage",
                    "weight=0 只允许内置技能（受 skills.lock.json 保护），草稿不能设为 0",
                ));
            }
            v.set("weight", Json::Num(w));
            note = format!("权重已设为 {}", w);
        }
        other => {
            return Err(err(
                "usage",
                format!("action 只能是 approve / reject / weight，实际 {}", other),
            ))
        }
    }
    let mut txt = v.to_pretty();
    txt.push('\n');
    fs::write(&path, txt).map_err(|e| err("io", format!("写草稿失败: {}", e)))?;
    crate::audit::log(
        root,
        "skill.review",
        &[
            ("skill", Json::Str(id.clone())),
            ("action", Json::Str(action.clone())),
            ("weight", v.get("weight").cloned().unwrap_or(Json::Null)),
        ],
    );
    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("id", Json::Str(id));
    o.set("action", Json::Str(action));
    o.set(
        "review_status",
        v.get("review_status").cloned().unwrap_or(Json::Null),
    );
    o.set("weight", v.get("weight").cloned().unwrap_or(Json::Null));
    o.set("note", Json::Str(note));
    Ok(o)
}

/// `skill.delete_draft`：删除草稿/外部技能文件（内置技能不可删）。
pub fn skill_delete_draft(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args.get("id").map(|x| x.trim()).unwrap_or("");
    if !safe_skill_id(id) {
        return Err(err("usage", "id 非法"));
    }
    let candidates = [
        ("draft", draft_dir(root).join(format!("{}.json", id))),
        (
            "external",
            root.join(".yuheng").join("skills").join(format!("{}.json", id)),
        ),
    ];
    for (group, p) in candidates {
        if p.is_file() {
            fs::remove_file(&p).map_err(|e| err("io", format!("删文件失败: {}", e)))?;
            crate::audit::log(
                root,
                "skill.delete_draft",
                &[("skill", Json::Str(id.to_string())), ("group", Json::Str(group.into()))],
            );
            let mut o = Json::obj();
            o.set("ok", Json::Bool(true));
            o.set("id", Json::Str(id.to_string()));
            o.set("group", Json::Str(group.into()));
            o.set("removed", Json::Bool(true));
            return Ok(o);
        }
    }
    Err(err(
        "not_found",
        format!("没有可删除的草稿/外部技能 {}（内置技能受 lock 保护不可删）", id),
    ))
}

/// 技能摘要（常驻系统提示词）：一行一个技能，只给 id + 类型 + 一句话。
/// 完整输入契约与步骤留在 `skill.get`，避免把技能全文塞进提示词（§5.1「技能摘要常驻」）。
pub fn summary_prompt(root: &Path) -> String {
    let infos = known_tools(root);
    let loaded = skill::load_all(root, &infos);
    // workflow 在前（可执行），policy 在后（只约定行为）；同组按 id 稳定排序
    let mut items: Vec<&Skill> = loaded.skills.iter().collect();
    items.sort_by(|a, b| a.is_policy().cmp(&b.is_policy()).then_with(|| a.id.cmp(&b.id)));
    let mut lines: Vec<String> = Vec::new();
    for sk in items {
        let text = if sk.summary.trim().is_empty() {
            sk.when.trim().to_string()
        } else {
            sk.summary.trim().to_string()
        };
        let text = text.replace('\n', " ").replace('\r', " ");
        lines.push(format!(
            "- {}（{} · {}）：{}",
            sk.id,
            sk.kind,
            sk.name,
            cut(&text, 64)
        ));
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "可用技能 {} 个（先 skill.get 看输入与步骤，再用 skill.run 执行；policy 技能只约定行为、没有工具步骤）：\n{}",
        lines.len(),
        lines.join("\n")
    )
}

/// 把适用于对话/助手/团队的 policy 技能规则拼成提示段（供 agent system prompt 注入）。
/// 这样 `core.think_ahead` / `core.advise` / `core.dispatch` / `assistant.proactive` 的约定对模型生效。
pub fn policy_prompt(root: &Path) -> String {
    let infos = known_tools(root);
    let loaded = skill::load_all(root, &infos);
    let mut out = String::new();
    for sk in &loaded.skills {
        if !sk.is_policy() {
            continue;
        }
        let applies = sk.apply_to.iter().any(|a| {
            matches!(
                a.as_str(),
                "assist" | "assistant" | "team" | "chat" | "agent"
            )
        });
        if !applies {
            continue;
        }
        out.push_str(&format!(
            "\n【内置行为约定 {}（v{} · weight {} · {}）】\n",
            sk.id,
            sk.version,
            sk.eff_weight(),
            sk.level()
        ));
        for r in &sk.rules {
            out.push_str(r);
            out.push('\n');
        }
        if !sk.violations.is_empty() {
            out.push_str("违规示例（出现即判不合格）：\n");
            for v in &sk.violations {
                out.push_str("- ");
                out.push_str(v);
                out.push('\n');
            }
        }
    }
    out
}

/* ------------------------------ 自造技能（skill.create） ------------------------------ */

pub const SKILL_DOC: &str = "docs/技能入库规范.md";

/// 技能入库标准（`skill.list --template=1` 原样返回给模型）。
pub const SKILL_STANDARD: &[&str] = &[
    "1. id 形如 domain.verb（小写字母/数字/下划线，至少一个点，≤80），如 log.analyze；不能与内置/草稿技能重名。",
    "2. 必填：name、summary（一句话，≤120 字，进系统提示的技能摘要）、when（什么时候该用）、not_for（什么时候不该用/哪里不适用）。",
    "3. steps 至少 1 步：每步写明 tool（注册表工具或已登记的 local.<name>）和 desc（这一步做什么）；参数用 ${输入名} 引用输入；不能调 skill.run（防套娃）；不能内嵌脚本（脚本请用 tools 一起入库成 local 工具）。",
    "4. expects 至少 1 条期望产物路径（验收判据，相对项目根，不含 ..）。",
    "5. 输入：inputs 可显式给出 [{\"name\",\"type\",\"required\",\"default\",\"desc\"}]；留空则从 ${占位符} 自动推断（必填 string）。",
    "6. 技能可包含工具：可选 tools 数组（每项符合 tool.create 入库标准）先入库，steps 再引用；risk 按步骤工具自动声明，八条审计通过才落盘。",
    "7. 落盘 .yuheng/skills/<id>.json（外部技能，weight 60，pending_review，可立即 skill.get / skill.run，可在技能页审查/删除）；同名外部技能允许覆盖。",
];

fn skill_template_json() -> Json {
    let mut t = Json::obj();
    t.set("id", Json::Str("log.analyze".into()));
    t.set("name", Json::Str("日志分析".into()));
    t.set("summary", Json::Str("统计日志目录里文件与错误行".into()));
    t.set("when", Json::Str("用户要快速看日志概况时".into()));
    t.set("not_for", Json::Str("需要按业务字段做复杂聚合、或超大日志流式处理".into()));
    t.set("domain", Json::Str("generic".into()));
    let mut st = Json::obj();
    st.set("id", Json::Str("s1".into()));
    st.set("tool", Json::Str("local.count_lines".into()));
    let mut sa = Json::obj();
    sa.set("path", Json::Str("${file}".into()));
    st.set("args", sa);
    st.set("desc", Json::Str("统计目标文件行数".into()));
    t.set("steps", Json::Arr(vec![st]));
    t.set("expects", Json::Arr(vec![Json::Str("out/report.md".into())]));
    t.set("hint", Json::Str("先把 file 传成相对项目根的路径；跑完核对 expects 产物是否存在。".into()));
    t.set("tools", Json::Arr(vec![template_json_for_skill()]));
    t
}

fn template_json_for_skill() -> Json {
    let mut tpl = Json::obj();
    tpl.set("name", Json::Str("count_lines".into()));
    tpl.set("title", Json::Str("统计文件行数".into()));
    tpl.set("version", Json::Str("1.0.0".into()));
    tpl.set("category", Json::Str("text".into()));
    tpl.set("description", Json::Str("统计文本文件行数".into()));
    tpl.set("when", Json::Str("需要知道文本文件行数时".into()));
    tpl.set("not_for", Json::Str("二进制文件或需要按字段统计的任务".into()));
    tpl.set("interpreter", Json::Str("python".into()));
    let mut p = Json::obj();
    p.set("name", Json::Str("path".into()));
    p.set("type", Json::Str("string".into()));
    p.set("required", Json::Bool(true));
    p.set("desc", Json::Str("要统计的文件（相对项目根）".into()));
    tpl.set("params", Json::Arr(vec![p]));
    tpl.set("outputs", Json::Str("stdout 一行 lines=<行数>".into()));
    let mut ex = Json::obj();
    let mut ea = Json::obj();
    ea.set("path", Json::Str("README.md".into()));
    ex.set("args", ea);
    ex.set("expect", Json::Str("lines=".into()));
    tpl.set("examples", Json::Arr(vec![ex]));
    tpl.set("code", Json::Str("import os,json\na=json.loads(os.environ.get('YUHENG_ARGS','{}'))\nprint('lines=' + str(sum(1 for _ in open(a['path'], encoding='utf-8', errors='ignore'))))".into()));
    tpl
}

fn json_obj_to_args(v: &Json) -> HashMap<String, String> {
    let mut m: HashMap<String, String> = HashMap::new();
    if let Json::Obj(kv) = v {
        for (k, val) in kv {
            match val {
                Json::Str(s) => {
                    m.insert(k.clone(), s.clone());
                }
                Json::Null => {}
                other => {
                    m.insert(k.clone(), other.to_compact());
                }
            }
        }
    }
    m
}

fn scan_placeholders(tpl: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = tpl;
    while let Some(a) = rest.find("${") {
        let after = &rest[a + 2..];
        match after.find('}') {
            Some(b) => {
                let name = &after[..b];
                if !name.is_empty() && !out.iter().any(|x| x == name) {
                    out.push(name.to_string());
                }
                rest = &after[b + 1..];
            }
            None => break,
        }
    }
    out
}

fn split_list_arg(raw: &str) -> Vec<String> {
    let t = raw.trim();
    if t.is_empty() {
        return Vec::new();
    }
    if t.starts_with('[') {
        if let Ok(v) = json::parse(t) {
            if let Some(arr) = v.as_arr() {
                return arr
                    .iter()
                    .filter_map(|x| match x {
                        Json::Str(s) => Some(s.trim().to_string()),
                        _ => None,
                    })
                    .filter(|s| !s.is_empty())
                    .collect();
            }
        }
    }
    t.split(|c: char| c == ',' || c == '，' || c == '\n' || c == ';' || c == '；')
        .map(|x| x.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// `skill.create`：把重复流程沉淀成外部技能（`.yuheng/skills/<id>.json`），
/// 步骤可调用注册表工具或已登记的 `local.<name>`；自动推断输入、自动声明 risk、走八条审计。
pub fn skill_create(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args.get("id").map(|s| s.trim().to_string()).unwrap_or_default();
    if id.is_empty() {
        return Err(err("usage", "缺少 id（形如 domain.verb，如 log.analyze）"));
    }
    let need = |key: &str| -> Result<String, ToolError> {
        args.get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .ok_or_else(|| err("usage", format!("缺少 {}（skill.create 必填）", key)))
    };
    let name = need("name")?;
    let summary = need("summary")?;
    let when = need("when")?;
    let not_for = need("not_for")?;
    if summary.chars().count() > 120 {
        return Err(err("usage", "summary 过长（≤120 字，会进系统提示的技能摘要）"));
    }
    if when.chars().count() > 200 || not_for.chars().count() > 200 {
        return Err(err("usage", "when / not_for 各 ≤200 字"));
    }
    let steps_raw = need("steps")?;
    let expects = split_list_arg(&need("expects")?);
    if expects.is_empty() {
        return Err(err("usage", "expects 至少给一个期望产物路径（验收判据）"));
    }
    let domain = args
        .get("domain")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("generic")
        .to_string();
    let hint = args.get("hint").map(|s| s.trim().to_string()).unwrap_or_default();
    let inputs_raw = args.get("inputs").map(|s| s.trim()).unwrap_or("");

    // 技能可包含工具：tools 数组先按工具入库标准入库，steps 随后就能引用它们
    let mut bundled_tools: Vec<String> = Vec::new();
    let tools_raw = args.get("tools").map(|s| s.trim()).unwrap_or("");
    if !tools_raw.is_empty() {
        let tv = json::parse(tools_raw)
            .map_err(|e| err("usage", format!("tools JSON 解析失败：{}", e)))?;
        let tarr = tv
            .as_arr()
            .ok_or_else(|| err("usage", "tools 需为 JSON 数组（每项同 tool.create 入库标准）"))?;
        for (i, item) in tarr.iter().enumerate() {
            if !matches!(item, Json::Obj(_)) {
                return Err(err("usage", format!("tools[{}] 必须是 JSON 对象", i)));
            }
            let map = json_obj_to_args(item);
            match crate::localtools::tool_create(root, &map) {
                Ok(o) => {
                    if let Some(n) = o.get("name").and_then(|x| x.as_str()) {
                        bundled_tools.push(n.to_string());
                    }
                }
                Err(e) => {
                    return Err(err(
                        "usage",
                        format!("tools[{}] 入库失败（按 tool.create 标准）：{}", i, e.message),
                    ))
                }
            }
        }
    }

    let steps_v = json::parse(&steps_raw)
        .map_err(|e| err("usage", format!("steps JSON 解析失败：{}", e)))?;
    let steps_arr = steps_v
        .as_arr()
        .ok_or_else(|| err("usage", "steps 需为 JSON 数组"))?;
    if steps_arr.is_empty() {
        return Err(err("usage", "steps 不能为空"));
    }
    // 含 tools 时在工具入库之后再取已知工具表
    let infos = known_tools(root);
    let mut steps: Vec<Json> = Vec::new();
    let mut tools_used: Vec<String> = Vec::new();
    let mut writes_tool = false;
    let mut exec_tool = false;
    let mut placeholders_found: Vec<String> = Vec::new();
    for (i, item) in steps_arr.iter().enumerate() {
        let tool = s(item, "tool").trim().to_string();
        if tool.is_empty() {
            return Err(err("usage", format!("steps[{}] 缺少 tool", i)));
        }
        let step_desc = s(item, "desc").trim().to_string();
        if step_desc.is_empty() {
            return Err(err(
                "usage",
                format!("steps[{}]（{}）缺少 desc：技能入库标准要求每一步写清做什么", i, tool),
            ));
        }
        if tool == "skill.run" {
            return Err(err("usage", "步骤不能调用 skill.run（防套娃/自调用）"));
        }
        match infos.iter().find(|t| t.name == tool) {
            Some(t) => {
                if t.writes {
                    writes_tool = true;
                }
                if t.executes {
                    exec_tool = true;
                }
            }
            None => {
                return Err(err(
                    "usage",
                    format!(
                        "steps[{}] 的工具 {} 不在注册表（也不是已登记的 local.<name>）：先 tool.create 造工具或检查名字",
                        i, tool
                    ),
                ))
            }
        }
        tools_used.push(tool.clone());
        let mut st = Json::obj();
        let sid = s(item, "id");
        st.set(
            "id",
            Json::Str(if sid.trim().is_empty() {
                format!("s{}", i + 1)
            } else {
                sid.trim().to_string()
            }),
        );
        st.set("tool", Json::Str(tool));
        let mut st_args = Json::obj();
        if let Some(Json::Obj(kv)) = item.get("args") {
            for (k, val) in kv {
                let txt = match val {
                    Json::Str(x) => x.clone(),
                    Json::Null => String::new(),
                    other => other.to_compact(),
                };
                for ph in scan_placeholders(&txt) {
                    if !placeholders_found.contains(&ph) {
                        placeholders_found.push(ph);
                    }
                }
                st_args.set(k, Json::Str(txt));
            }
        }
        st.set("args", st_args);
        st.set("desc", Json::Str(step_desc));
        let oe = s(item, "on_error");
        if !oe.trim().is_empty() {
            st.set(
                "on_error",
                Json::Str(if oe.trim() == "continue" { "continue".into() } else { "stop".into() }),
            );
        }
        steps.push(st);
    }

    let mut inputs: Vec<Json> = Vec::new();
    if !inputs_raw.is_empty() {
        let iv = json::parse(inputs_raw)
            .map_err(|e| err("usage", format!("inputs JSON 解析失败：{}", e)))?;
        let arr = iv
            .as_arr()
            .ok_or_else(|| err("usage", "inputs 需为 JSON 数组"))?;
        for it in arr {
            let mut o = Json::obj();
            for k in ["name", "type", "required", "default", "desc"] {
                if let Some(v) = it.get(k) {
                    o.set(k, v.clone());
                }
            }
            inputs.push(o);
        }
    } else {
        for ph in &placeholders_found {
            let mut o = Json::obj();
            o.set("name", Json::Str(ph.clone()));
            o.set("type", Json::Str("string".into()));
            o.set("required", Json::Bool(true));
            o.set("default", Json::Str(String::new()));
            o.set("desc", Json::Str(format!("自动推断的输入 {}", ph)));
            inputs.push(o);
        }
    }

    let mut v = Json::obj();
    v.set("schema", Json::Str(skill::SCHEMA.into()));
    v.set("id", Json::Str(id.clone()));
    v.set("name", Json::Str(name));
    v.set("version", Json::Str("0.1.0".into()));
    v.set("domain", Json::Str(domain.clone()));
    v.set("kind", Json::Str("workflow".into()));
    // 非内置技能：不得 weight=0（伪造内置），按外部技能惯例用 60
    v.set("weight", Json::Num(60.0));
    v.set("source", Json::Str("import".into()));
    v.set("author", Json::Str("self".into()));
    v.set("status", Json::Str("pending_review".into()));
    v.set("review_status", Json::Str("pending_review".into()));
    v.set("direction", Json::Str(id.clone()));
    v.set("domains", Json::Arr(vec![Json::Str(domain)]));
    v.set("summary", Json::Str(summary));
    v.set("when", Json::Str(when));
    v.set("not_for", Json::Str(not_for.clone()));
    v.set("note", Json::Str(format!("不适用：{}", not_for)));
    if !bundled_tools.is_empty() {
        v.set(
            "tools",
            Json::Arr(bundled_tools.iter().map(|n| Json::Str(n.clone())).collect()),
        );
    }
    if !hint.is_empty() {
        v.set("hint", Json::Str(hint));
    }
    v.set("inputs", Json::Arr(inputs));
    v.set("steps", Json::Arr(steps));
    v.set(
        "expects",
        Json::Arr(expects.iter().map(|x| Json::Str(x.clone())).collect()),
    );
    if writes_tool || exec_tool {
        let mut r = Json::obj();
        r.set("writes", Json::Bool(writes_tool));
        r.set("executes", Json::Bool(exec_tool));
        r.set("needs_confirm", Json::Bool(true));
        v.set("risk", r);
    }

    let loaded = skill::load_all(root, &infos);
    let conflict = loaded
        .skills
        .iter()
        .any(|x| x.id == id && !x.path.starts_with(".yuheng/skills/"))
        || loaded.broken.iter().any(|b| b.id == id);
    if conflict {
        return Err(err(
            "conflict",
            format!("技能 id「{}」已被内置/草稿/损坏技能占用：换一个 id", id),
        ));
    }

    let mut problems: Vec<String> = Vec::new();
    match Skill::parse(&v) {
        Ok(mut sk) => {
            sk.path = format!(".yuheng/skills/{}.json", id);
            sk.hash = skill::sha256_hex(v.to_pretty().as_bytes());
            let mut all = loaded.skills.clone();
            // 同名外部技能重写时，审计里替换掉旧版本，避免误报重复
            all.retain(|x| !(x.id == id && x.path.starts_with(".yuheng/skills/")));
            all.push(sk.clone());
            let lock = skill::read_lock(root);
            let archive = skill::archive_ids(root);
            let env = skill::AuditEnv {
                known: &infos,
                all: &all,
                lock: lock.as_ref(),
                archive_ids: &archive,
            };
            let a = skill::audit(&sk, &env);
            problems.extend(a.errors);
        }
        Err(e) => problems.push(e),
    }
    if !problems.is_empty() {
        return Err(err(
            "usage",
            format!("技能未通过八条审计，未入库：{}", problems.join("；")),
        ));
    }

    let dir = root.join(".yuheng").join("skills");
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建目录失败: {}", e)))?;
    let rel = format!(".yuheng/skills/{}.json", id);
    let target = dir.join(format!("{}.json", id));
    let mut txt = v.to_pretty();
    txt.push('\n');
    fs::write(&target, txt).map_err(|e| err("io", format!("写技能文件失败: {}", e)))?;
    crate::audit::log(
        root,
        "skill.create",
        &[
            ("tool", Json::Str("skill.create".into())),
            ("id", Json::Str(id.clone())),
            ("path", Json::Str(rel.clone())),
            ("steps", Json::Num(tools_used.len() as f64)),
            ("ok", Json::Bool(true)),
        ],
    );

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("id", Json::Str(id));
    out.set("group", Json::Str("external".into()));
    out.set("path", Json::Str(rel));
    out.set("review_status", Json::Str("pending_review".into()));
    out.set("weight", Json::Num(60.0));
    out.set("steps", Json::Num(tools_used.len() as f64));
    if !bundled_tools.is_empty() {
        out.set(
            "tools_created",
            Json::Arr(bundled_tools.into_iter().map(Json::Str).collect()),
        );
    }
    out.set(
        "tools",
        Json::Arr(tools_used.into_iter().map(Json::Str).collect()),
    );
    out.set(
        "note",
        Json::Str(
            "已入库：「属于自己的技能」下一轮起进系统提示的技能摘要，可直接 skill.get 看用法、skill.run 执行；文件在 .yuheng/skills/<id>.json，可在技能页审查或删除。"
                .into(),
        ),
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("yuheng-skills-bin-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("skills")).unwrap();
        d
    }

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn write_skill(root: &Path, name: &str, body: &str) {
        fs::write(root.join("skills").join(name), body).unwrap();
    }

    #[test]
    fn policy_skill_runs_and_alias_resolves() {
        let dir = tmp_dir("policy");
        let advise = r#"{
  "schema": "yuheng/skill@1",
  "id": "core.advise",
  "name": "顾问意见",
  "version": "0.2.0",
  "domain": "core",
  "kind": "policy",
  "weight": 0,
  "source": "builtin",
  "author": "workspace",
  "direction": "core.advise",
  "domains": ["core"],
  "aliases": ["opinion.card"],
  "summary": "一句话结论 + 详细文档",
  "when": "给用户出卡片时",
  "rules": ["任何建议必须带 headline 与 doc_path"],
  "violations": ["缺 headline"],
  "apply_to": ["assist", "team"],
  "risk": {"writes": false, "executes": false, "needs_confirm": false},
  "hint": "policy"
}"#;
        write_skill(&dir, "core.advise.json", advise);
        let lock = skill::write_lock(&dir).unwrap();
        assert_eq!(lock.get("count").and_then(|x| x.as_f64()), Some(1.0));

        let out = skill_run(&dir, &amap(&[("id", "core.advise")])).unwrap();
        assert_eq!(out.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("kind").and_then(|x| x.as_str()), Some("policy"));
        assert_eq!(out.get("weight").and_then(|x| x.as_f64()), Some(0.0));
        assert_eq!(out.get("version").and_then(|x| x.as_str()), Some("0.2.0"));

        // 别名 opinion.card 可读、可运行
        let got = skill_get(&dir, &amap(&[("id", "opinion.card")])).unwrap();
        assert_eq!(got.get("id").and_then(|x| x.as_str()), Some("core.advise"));
        assert_eq!(got.get("alias_of").and_then(|x| x.as_str()), Some("core.advise"));
        let run_alias = skill_run(&dir, &amap(&[("id", "opinion.card")])).unwrap();
        assert_eq!(run_alias.get("skill").and_then(|x| x.as_str()), Some("core.advise"));
        assert_eq!(run_alias.get("alias_of").and_then(|x| x.as_str()), Some("core.advise"));

        // list 带 legal/builtin/weight/level/group
        let list = skill_list(&dir, &HashMap::new()).unwrap();
        let counts = list.get("counts").unwrap();
        assert_eq!(counts.get("builtin").and_then(|x| x.as_f64()), Some(1.0));
        let groups = list.get("groups").and_then(|x| x.as_arr()).unwrap();
        let sk = &groups[0].get("skills").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(sk.get("legal").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(sk.get("builtin").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(sk.get("weight").and_then(|x| x.as_f64()), Some(0.0));
        assert_eq!(sk.get("level").and_then(|x| x.as_str()), Some("builtin"));
        assert_eq!(sk.get("group").and_then(|x| x.as_str()), Some("builtin"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn summary_prompt_lists_skills_one_line_each() {
        let dir = tmp_dir("summary");
        // 空项目：不产出技能段，也不报错
        assert!(summary_prompt(&dir).trim().is_empty());

        let workflow = r#"{
  "schema": "yuheng/skill@1",
  "id": "demo.workflow",
  "name": "演示流程",
  "version": "0.1.0",
  "domain": "demo",
  "kind": "workflow",
  "weight": 0,
  "source": "builtin",
  "author": "workspace",
  "direction": "demo.workflow",
  "domains": ["demo"],
  "summary": "列目录并回报告",
  "when": "用户问项目里有什么",
  "steps": [{"id": "list", "tool": "fs.list", "args": {"path": "."}, "on_error": "stop"}],
  "expects": ["runs/demo"],
  "risk": {"writes": false, "executes": false, "needs_confirm": false}
}"#;
        let policy = r#"{
  "schema": "yuheng/skill@1",
  "id": "core.advise",
  "name": "顾问意见",
  "version": "0.2.0",
  "domain": "core",
  "kind": "policy",
  "weight": 0,
  "source": "builtin",
  "author": "workspace",
  "direction": "core.advise",
  "domains": ["core"],
  "summary": "任何建议必须带 headline 与 doc_path",
  "when": "给用户出卡片时",
  "rules": ["任何建议必须带 headline 与 doc_path"],
  "violations": ["缺 headline"],
  "apply_to": ["assist"],
  "risk": {"writes": false, "executes": false, "needs_confirm": false}
}"#;
        write_skill(&dir, "demo.workflow.json", workflow);
        write_skill(&dir, "core.advise.json", policy);
        skill::write_lock(&dir).unwrap();

        let text = summary_prompt(&dir);
        assert!(text.starts_with("可用技能 2 个"), "{}", text);
        assert!(text.contains("- demo.workflow（workflow · 演示流程）：列目录并回报告"), "{}", text);
        assert!(text.contains("- core.advise（policy · 顾问意见）：任何建议必须带 headline 与 doc_path"), "{}", text);
        // 可执行的 workflow 排在只约定行为的 policy 之前
        let wf = text.find("demo.workflow").unwrap();
        let po = text.find("core.advise").unwrap();
        assert!(wf < po, "workflow 应排在 policy 之前：{}", text);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn illegal_skill_is_blocked_from_running() {
        let dir = tmp_dir("blocked");
        // 写技能缺 risk（rag.build 在真实注册表里是 WritesFs）
        let bad = r#"{
  "schema": "yuheng/skill@1",
  "id": "test.badwrite",
  "name": "坏写技能",
  "version": "0.1.0",
  "domain": "test",
  "kind": "workflow",
  "weight": 0,
  "source": "builtin",
  "author": "workspace",
  "direction": "test.badwrite",
  "domains": ["test"],
  "summary": "s",
  "when": "w",
  "steps": [{"id":"b","tool":"rag.build","args":{}}],
  "expects": ["runs/x"],
  "gates": []
}"#;
        write_skill(&dir, "test.badwrite.json", bad);
        let _ = skill::write_lock(&dir);

        let e = skill_run(&dir, &amap(&[("id", "test.badwrite")])).expect_err("非法技能必须禁运行");
        assert_eq!(e.code, "illegal");
        assert!(e.message.contains("risk") || e.message.contains("安全"), "{}", e.message);
        let list = skill_list(&dir, &HashMap::new()).unwrap();
        assert_eq!(list.get("total").and_then(|x| x.as_f64()), Some(0.0));
        assert_eq!(list.get("broken_items").and_then(|x| x.as_arr()).unwrap().len(), 1);
        // 试运行也必须被拦
        let e2 = skill_dryrun(&dir, &amap(&[("id", "test.badwrite")])).expect_err("非法技能禁试运行");
        assert_eq!(e2.code, "illegal");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_two_domain_variants_end_to_end() {
        let dir = tmp_dir("merge");
        let mk = |id: &str, domain: &str, def: &str| {
            format!(
                r#"{{
  "schema": "yuheng/skill@1",
  "id": "{}",
  "name": "验证 {}",
  "version": "0.1.0",
  "domain": "{}",
  "kind": "workflow",
  "weight": 0,
  "source": "builtin",
  "author": "workspace",
  "direction": "test.verify",
  "domains": ["{}"],
  "summary": "同方向仅域不同",
  "when": "测试时",
  "inputs": [{{"name":"asset","type":"string","required":true,"desc":"资产"}},{{"name":"cells","type":"int","required":false,"default":"{}","desc":"网格"}}],
  "steps": [{{"id":"check","tool":"fs.list","args":{{"path":"${{asset}}","limit":"${{cells}}"}},"on_error":"stop","desc":"列目录"}}],
  "expects": ["runs/x"],
  "gates": [],
  "risk": {{"writes": false, "executes": false, "needs_confirm": false}},
  "hint": "h"
}}"#,
                id, domain, domain, domain, def
            )
        };
        write_skill(&dir, "test.verify.drone.json", &mk("test.verify.drone", "drone", "8"));
        write_skill(&dir, "test.verify.handheld.json", &mk("test.verify.handheld", "handheld", "6"));
        let _ = skill::write_lock(&dir);

        // 合并前：两份都非法（need_merge）
        let list = skill_list(&dir, &HashMap::new()).unwrap();
        assert_eq!(list.get("total").and_then(|x| x.as_f64()), Some(0.0));
        assert_eq!(list.get("need_merge").and_then(|x| x.as_arr()).unwrap().len(), 1);

        let merged = skill_merge(
            &dir,
            &amap(&[("ids", "test.verify.drone,test.verify.handheld")]),
        )
        .unwrap();
        assert_eq!(
            merged.get("merged_id").and_then(|x| x.as_str()),
            Some("test.verify.drone")
        );
        assert_eq!(merged.get("version").and_then(|x| x.as_str()), Some("0.2.0"));
        let doms: Vec<&str> = merged
            .get("domains")
            .and_then(|x| x.as_arr())
            .unwrap()
            .iter()
            .filter_map(|x| x.as_str())
            .collect();
        assert!(doms.contains(&"drone") && doms.contains(&"handheld"));
        assert!(merged.get("lock_updated").and_then(|x| x.as_bool()).unwrap());
        // 旧文件已归档
        let day = skill::today_key();
        assert!(dir
            .join("skills/_archive")
            .join(&day)
            .join("test.verify.handheld.json")
            .is_file());
        assert!(!dir.join("skills/test.verify.handheld.json").exists());

        // 合并后：一条技能合法，domains 含两域，旧 id 作为别名可用
        let list2 = skill_list(&dir, &HashMap::new()).unwrap();
        assert_eq!(list2.get("total").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(
            list2.get("broken_items").and_then(|x| x.as_arr()).unwrap().len(),
            0
        );
        let got = skill_get(&dir, &amap(&[("id", "test.verify.handheld")])).unwrap();
        assert_eq!(got.get("id").and_then(|x| x.as_str()), Some("test.verify.drone"));
        assert_eq!(
            got.get("alias_of").and_then(|x| x.as_str()),
            Some("test.verify.drone")
        );
        // 别名运行：handheld 域默认值 cells=6
        let run = skill_run(
            &dir,
            &amap(&[
                ("id", "test.verify.handheld"),
                ("domain", "handheld"),
                ("asset", "."),
            ]),
        )
        .unwrap();
        assert_eq!(run.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(
            run.get("vars")
                .and_then(|v| v.get("cells"))
                .and_then(|x| x.as_str()),
            Some("6")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_dryrun_review_export_delete() {
        let dir = tmp_dir("review");
        // 内置技能 + 外部技能 + 草稿，看分组
        let builtin_ok = r#"{
  "schema": "yuheng/skill@1", "id": "builtin.ls", "name": "列目录", "version": "0.1.0",
  "domain": "generic", "kind": "workflow", "weight": 0, "source": "builtin", "author": "workspace",
  "direction": "builtin.ls", "domains": ["generic"], "summary": "s", "when": "w",
  "steps": [{"id":"ls","tool":"fs.list","args":{"path":"."}}], "expects": ["runs/x"], "gates": [],
  "risk": {"writes": false, "executes": false, "needs_confirm": false}
}"#;
        write_skill(&dir, "builtin.ls.json", builtin_ok);
        let _ = skill::write_lock(&dir);
        fs::create_dir_all(dir.join(".yuheng/skills")).unwrap();
        fs::write(
            dir.join(".yuheng/skills/ext.one.json"),
            r#"{"schema":"yuheng/skill@1","id":"ext.one","name":"外部技能","version":"0.1.0","domain":"generic","kind":"workflow","weight":61,"source":"community","author":"ext","status":"pending_review","direction":"ext.one","domains":["generic"],"summary":"s","when":"w","steps":[{"id":"ls","tool":"fs.list","args":{"path":"."}}],"expects":["runs/x"],"gates":[],"risk":{"writes":false,"executes":false,"needs_confirm":false}}"#,
        )
        .unwrap();

        // 缺工具：明确报错
        let bad_tool = r#"{"schema":"yuheng/skill@1","id":"bad.tool","name":"x","version":"0.1.0","domain":"generic","steps":[{"id":"s1","tool":"no.such.tool","args":{}}],"expects":["runs/x"]}"#;
        let r = skill_import(&dir, &amap(&[("json", bad_tool)])).unwrap();
        assert_eq!(r.get("ok").and_then(|x| x.as_bool()), Some(false));
        let probs = r.get("problems").and_then(|x| x.as_arr()).unwrap();
        assert!(probs
            .iter()
            .any(|p| p.as_str().unwrap_or("").contains("no.such.tool")));
        // 未声明占位符：明确报错
        let bad_ph = format!(
            r#"{{"schema":"{}","id":"bad.ph","name":"x","version":"0.1.0","domain":"generic","inputs":[{{"name":"sku","required":true}}],"steps":[{{"id":"s1","tool":"fs.list","args":{{"path":"${{ghost}}"}}}}],"expects":["runs/x"]}}"#,
            skill::LEGACY_SCHEMA
        );
        let r2 = skill_import(&dir, &amap(&[("json", bad_ph.as_str())])).unwrap();
        let probs2 = r2.get("problems").and_then(|x| x.as_arr()).unwrap();
        assert!(probs2.iter().any(|p| {
            let t = p.as_str().unwrap_or("");
            t.contains("${ghost}") && t.contains("未声明")
        }));
        // 合法导入（旧 schema 自动写新 schema）→ 写草稿 → 试运行成功（只读真跑、写步骤跳过）
        let good = format!(
            r#"{{"schema":"{}","id":"imp.ls","name":"导入试跑","version":"0.1.0","domain":"generic","inputs":[{{"name":"dir","required":false,"default":"."}}],"steps":[{{"id":"ls","tool":"fs.list","args":{{"path":"${{dir}}"}}}},{{"id":"w","tool":"fs.write","args":{{"path":"tmp_x.txt","content":"x"}}}}],"expects":["runs/x"],"gates":[],"risk":{{"writes":true,"executes":false,"needs_confirm":true}}}}"#,
            skill::LEGACY_SCHEMA
        );
        let ok = skill_import(&dir, &amap(&[("json", good.as_str())])).unwrap();
        assert_eq!(ok.get("ok").and_then(|x| x.as_bool()), Some(true), "{:?}", ok);
        assert_eq!(ok.get("group").and_then(|x| x.as_str()), Some("draft"));
        assert!(dir.join("skills/_draft/imp.ls.json").is_file());
        let saved = fs::read_to_string(dir.join("skills/_draft/imp.ls.json")).unwrap();
        assert!(saved.contains("yuheng/skill@1"));
        assert!(saved.contains("pending_review"));
        assert_eq!(ok.get("weight").and_then(|x| x.as_f64()), Some(61.0));
        // 重复 id 被拒
        let dup = skill_import(&dir, &amap(&[("json", good.as_str())])).unwrap_err();
        assert_eq!(dup.code, "conflict");
        // 试运行：第 1 步只读真执行；第 2 步写操作跳过
        let dr = skill_dryrun(&dir, &amap(&[("id", "imp.ls")])).unwrap();
        assert_eq!(dr.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(dr.get("executed").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(dr.get("skipped").and_then(|x| x.as_f64()), Some(1.0));
        let steps = dr.get("steps").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(steps[0].get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(steps[1].get("skipped").and_then(|x| x.as_bool()), Some(true));
        assert!(!dir.join("tmp_x.txt").exists());
        let dr1 = skill_dryrun(&dir, &amap(&[("id", "imp.ls"), ("stop_after", "1")])).unwrap();
        assert_eq!(dr1.get("steps").and_then(|x| x.as_arr()).map(|a| a.len()), Some(1));

        // 分组计数 + 待审查队列
        let list = skill_list(&dir, &HashMap::new()).unwrap();
        let counts = list.get("counts").unwrap();
        assert_eq!(counts.get("builtin").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(counts.get("external").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(counts.get("draft").and_then(|x| x.as_f64()), Some(1.0));
        assert!(list.get("review_queue").and_then(|x| x.as_arr()).map(|a| a.len()).unwrap_or(0) >= 1);

        // 审查：weight=0 拒绝；weight=25 允许；approve / export
        let e = skill_review(
            &dir,
            &amap(&[("action", "weight"), ("id", "imp.ls"), ("weight", "0")]),
        )
        .unwrap_err();
        assert_eq!(e.code, "usage");
        let w = skill_review(
            &dir,
            &amap(&[("action", "weight"), ("id", "imp.ls"), ("weight", "25")]),
        )
        .unwrap();
        assert_eq!(w.get("weight").and_then(|x| x.as_f64()), Some(25.0));
        let a = skill_review(&dir, &amap(&[("action", "approve"), ("id", "imp.ls")])).unwrap();
        assert_eq!(
            a.get("review_status").and_then(|x| x.as_str()),
            Some("approved")
        );
        let ex = skill_export(&dir, &amap(&[("id", "imp.ls")])).unwrap();
        assert!(ex
            .get("json")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("imp.ls"));
        // 内置技能不可审查/删除；草稿可删
        let e2 = skill_review(&dir, &amap(&[("action", "approve"), ("id", "builtin.ls")])).unwrap_err();
        assert_eq!(e2.code, "not_found");
        let e3 = skill_delete_draft(&dir, &amap(&[("id", "builtin.ls")])).unwrap_err();
        assert_eq!(e3.code, "not_found");
        let del = skill_delete_draft(&dir, &amap(&[("id", "imp.ls")])).unwrap();
        assert_eq!(del.get("removed").and_then(|x| x.as_bool()), Some(true));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skill_create_builds_valid_external_skill() {
        let dir = tmp_dir("create");
        let out = skill_create(
            &dir,
            &amap(&[
                ("id", "log.analyze"),
                ("name", "日志分析"),
                ("summary", "统计日志文件数量与错误行"),
                ("when", "用户要快速看看日志目录概况时"),
                ("not_for", "需要按业务字段做复杂聚合或超大日志流式处理"),
                ("steps", r#"[{"id":"ls","tool":"fs.list","args":{"path":"${dir}"},"desc":"列出日志目录"},{"id":"read","tool":"fs.read","args":{"path":"${dir}/a.log"},"desc":"读日志"}]"#),
                ("expects", "out/report.md"),
            ]),
        )
        .unwrap();
        assert_eq!(out.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(out.get("id").and_then(|x| x.as_str()), Some("log.analyze"));
        assert_eq!(
            out.get("path").and_then(|x| x.as_str()),
            Some(".yuheng/skills/log.analyze.json")
        );
        assert!(dir.join(".yuheng/skills/log.analyze.json").is_file());
        // 自动推断输入 dir，只读步骤不声明 risk
        let raw = json::parse(&fs::read_to_string(dir.join(".yuheng/skills/log.analyze.json")).unwrap()).unwrap();
        let inputs = raw.get("inputs").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].get("name").and_then(|x| x.as_str()), Some("dir"));
        assert!(raw.get("risk").is_none());
        // load_all 里合法可加载
        let infos = known_tools(&dir);
        let loaded = skill::load_all(&dir, &infos);
        assert!(
            loaded.skills.iter().any(|s| s.id == "log.analyze"),
            "broken={:?}",
            loaded.broken.iter().map(|b| b.errors.join(";")).collect::<Vec<_>>()
        );
        // 同名外部技能允许覆盖
        let again = skill_create(
            &dir,
            &amap(&[
                ("id", "log.analyze"),
                ("name", "日志分析 v2"),
                ("summary", "统计日志文件数量与错误行"),
                ("when", "用户要快速看看日志目录概况时"),
                ("not_for", "需要按业务字段做复杂聚合或超大日志流式处理"),
                ("steps", r#"[{"id":"ls","tool":"fs.list","args":{"path":"${dir}"},"desc":"列出日志目录"}]"#),
                ("expects", "out/report.md"),
            ]),
        )
        .unwrap();
        assert_eq!(again.get("ok").and_then(|x| x.as_bool()), Some(true));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skill_create_rejects_bad_steps_and_missing_parts() {
        let dir = tmp_dir("create-bad");
        let e = skill_create(
            &dir,
            &amap(&[
                ("id", "log.bad"),
                ("name", "x"),
                ("summary", "s"),
                ("when", "w"),
                ("not_for", "n"),
                ("steps", r#"[{"tool":"no.such.tool","args":{},"desc":"调未知工具"}]"#),
                ("expects", "out/x"),
            ]),
        )
        .unwrap_err();
        assert!(e.message.contains("no.such.tool"), "err={}", e.message);
        assert!(skill_create(
            &dir,
            &amap(&[
                ("id", "log.bad"),
                ("name", "x"),
                ("summary", "s"),
                ("when", "w"),
                ("not_for", "n"),
                ("steps", r#"[{"tool":"fs.list","args":{"path":"."},"desc":"列目录"}]"#),
            ]),
        )
        .is_err());
        let e = skill_create(
            &dir,
            &amap(&[
                ("id", "nodot"),
                ("name", "x"),
                ("summary", "s"),
                ("when", "w"),
                ("not_for", "n"),
                ("steps", r#"[{"tool":"fs.list","args":{"path":"."},"desc":"列目录"}]"#),
                ("expects", "out/x"),
            ]),
        )
        .unwrap_err();
        assert!(e.message.contains("审计"), "err={}", e.message);
        let e = skill_create(
            &dir,
            &amap(&[
                ("id", "log.bad"),
                ("name", "x"),
                ("summary", "s"),
                ("when", "w"),
                ("not_for", "n"),
                ("steps", r#"[{"tool":"fs.list","args":{"path":"${dir}"},"desc":"列目录"}]"#),
                ("inputs", r#"[{"name":"other","type":"string","required":false,"default":"","desc":"x"}]"#),
                ("expects", "out/x"),
            ]),
        )
        .unwrap_err();
        assert!(e.message.contains("dir"), "err={}", e.message);
        // 入库标准：缺 not_for 或步骤缺 desc 都拒绝
        let e = skill_create(
            &dir,
            &amap(&[
                ("id", "log.bad"),
                ("name", "x"),
                ("summary", "s"),
                ("when", "w"),
                ("steps", r#"[{"tool":"fs.list","args":{"path":"."},"desc":"列目录"}]"#),
                ("expects", "out/x"),
            ]),
        )
        .unwrap_err();
        assert!(e.message.contains("not_for"), "err={}", e.message);
        let e = skill_create(
            &dir,
            &amap(&[
                ("id", "log.bad"),
                ("name", "x"),
                ("summary", "s"),
                ("when", "w"),
                ("not_for", "n"),
                ("steps", r#"[{"tool":"fs.list","args":{"path":"."}}]"#),
                ("expects", "out/x"),
            ]),
        )
        .unwrap_err();
        assert!(e.message.contains("desc"), "err={}", e.message);
        assert!(!dir.join(".yuheng/skills/log.bad.json").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skill_create_can_call_self_made_local_tool() {
        let dir = tmp_dir("create-local");
        crate::localtools::tool_create(
            &dir,
            &amap(&[
                ("name", "echo_args"),
                ("description", "回显参数"),
                ("when", "测试时"),
                ("not_for", "生产"),
                ("outputs", "stdout"),
                ("interpreter", "cmd"),
                ("params", r#"[{"name":"path","type":"string","required":true,"desc":"文件"}]"#),
                ("examples", r#"[{"args":{"path":"a"},"expect":"got:"}]"#),
                ("code", "@echo off\r\necho got:%YUHENG_ARGS%\r\nexit /b 0\r\n"),
            ]),
        )
        .unwrap();
        let out = skill_create(
            &dir,
            &amap(&[
                ("id", "log.echo"),
                ("name", "回显流程"),
                ("summary", "调用自制工具回显参数"),
                ("when", "测试自制工具编排时"),
                ("not_for", "正式业务数据"),
                ("steps", r#"[{"id":"s1","tool":"local.echo_args","args":{"path":"${path}"},"desc":"调用回显工具"}]"#),
                ("expects", "out/log.txt"),
            ]),
        )
        .unwrap();
        assert_eq!(out.get("ok").and_then(|x| x.as_bool()), Some(true));
        let raw = json::parse(&fs::read_to_string(dir.join(".yuheng/skills/log.echo.json")).unwrap()).unwrap();
        let risk = raw.get("risk").expect("含执行类工具必须声明 risk");
        assert_eq!(risk.get("executes").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(risk.get("needs_confirm").and_then(|x| x.as_bool()), Some(true));
        let infos = known_tools(&dir);
        let loaded = skill::load_all(&dir, &infos);
        assert!(
            loaded.skills.iter().any(|s| s.id == "log.echo"),
            "broken={:?}",
            loaded.broken.iter().map(|b| b.errors.join(";")).collect::<Vec<_>>()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skill_list_template_returns_standard_and_skeleton() {
        let dir = tmp_dir("tpl");
        let out = skill_list(&dir, &amap(&[("template", "1")])).unwrap();
        assert_eq!(out.get("schema").and_then(|x| x.as_str()), Some(skill::SCHEMA));
        assert!(out.get("standard").and_then(|x| x.as_arr()).map(|a| a.len() >= 7).unwrap_or(false));
        let tpl = out.get("template").unwrap();
        for k in ["id", "name", "summary", "when", "not_for", "steps", "expects", "tools"] {
            assert!(tpl.get(k).is_some(), "模板缺字段 {}", k);
        }
        assert_eq!(out.get("doc").and_then(|x| x.as_str()), Some(SKILL_DOC));
        let _ = fs::remove_dir_all(&dir);
    }
}
