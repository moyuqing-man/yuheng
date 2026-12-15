//! 技能工具：`skill.list` / `skill.get` / `skill.run`。
//!
//! 技能只是「工具编排」：真正干活的是注册表里的工具，这里只负责
//! 顺序、变量替换、失败策略与产物核对。所以技能表可以随领域插件一起换。

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use tuzhu_daemon::json::Json;
use tuzhu_daemon::skill::{self, Skill};

use crate::tools::ToolError;

fn known() -> Vec<String> {
    crate::registry::all()
        .iter()
        .map(|t| t.name.to_string())
        .collect()
}

fn load(root: &Path) -> (Vec<Skill>, Vec<String>) {
    skill::load_dir(root)
}

fn cut(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        s.to_string()
    } else {
        chars[..n].iter().collect::<String>() + "…"
    }
}

/// 列出技能：按 domain 分组，附带每个技能的可用性问题（缺插件、占位符错等）。
pub fn skill_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let domain = args.get("domain").map(|s| s.as_str()).unwrap_or("");
    let (skills, broken) = load(root);
    let known = known();
    let picked: Vec<Skill> = if domain.is_empty() {
        skills
    } else {
        skills.into_iter().filter(|s| s.domain == domain).collect()
    };
    let mut o = Json::obj();
    o.set("total", Json::Num(picked.len() as f64));
    o.set("groups", skill::group_json(&picked, &known));
    o.set(
        "broken",
        Json::Arr(broken.into_iter().map(Json::Str).collect()),
    );
    Ok(o)
}

/// 看一个技能的完整定义 + 校验结果（前端在运行前用它渲染表单）。
pub fn skill_get(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args
        .get("id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::new("usage", "缺少 id"))?;
    let (skills, broken) = load(root);
    let known = known();
    match skills.into_iter().find(|s| s.id == id) {
        Some(s) => {
            let mut o = s.json(&known);
            // 只要有一写/执行类步骤，整条技能就需要确认
            let writes = s.steps.iter().any(|st| {
                crate::registry::find(&st.tool)
                    .map(|spec| spec.safety != crate::registry::Safety::ReadOnly)
                    .unwrap_or(false)
            });
            o.set("writes", Json::Bool(writes));
            o.set(
                "broken",
                Json::Arr(broken.into_iter().map(Json::Str).collect()),
            );
            Ok(o)
        }
        None => Err(ToolError::new("not_found", format!("没有技能 {}", id))),
    }
}

/// 跑一个技能：逐步调用工具，记录每步耗时与结果，最后核对产物是否生成。
///
/// 写/执行类动作在 HTTP 层已经被 `confirm=1` 拦过一次；这里不再二次确认，
/// 但会写审计日志，便于事后核对到底跑了什么。
pub fn skill_run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = args
        .get("id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::new("usage", "缺少 id"))?;
    let (skills, _) = load(root);
    let known = known();
    let sk = skills
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| ToolError::new("not_found", format!("没有技能 {}", id)))?;

    let problems = sk.validate(&known);
    if !problems.is_empty() {
        return Err(ToolError::new("usage", problems.join("；")));
    }

    // 变量：先用默认值，再用调用方传进来的覆盖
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
                if inp.required && inp.default.is_empty() {
                    missing.push(inp.name.clone());
                } else {
                    vars.insert(inp.name.clone(), inp.default.clone());
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err(ToolError::new(
            "usage",
            format!("缺少必填输入: {}", missing.join(", ")),
        ));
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
    let mut out = Json::obj();
    out.set("skill", Json::Str(sk.id.clone()));
    out.set("name", Json::Str(sk.name.clone()));
    out.set("domain", Json::Str(sk.domain.clone()));
    out.set("ok", Json::Bool(failed.is_none()));
    out.set("seconds", Json::Num((elapsed * 100.0).round() / 100.0));
    out.set("vars", {
        let mut v = Json::obj();
        for (k, val) in &vars {
            v.set(k, Json::Str(val.clone()));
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
    if let Some((step, msg)) = failed {
        out.set("failed_step", Json::Str(step));
        out.set("error", Json::Str(cut(&msg, 600)));
    }

    crate::audit::log(
        root,
        "skill.run",
        &[
            ("skill", Json::Str(sk.id.clone())),
            ("ok", Json::Bool(out.get("ok").and_then(|v| v.as_bool()).unwrap_or(false))),
            ("seconds", Json::Num(elapsed)),
        ],
    );

    Ok(out)
}
