//! 自制插件（`plugin.create` / `plugin.self`）：把工具与技能打成"属于自己的插件"包。
//!
//! - 存储：`<项目>/.yuheng/selfplugins/<id>.json`（schema `yuheng/self-plugin@1`），
//!   与外部 exe 插件目录 `.yuheng/plugins/` 分开，不干扰插件进程发现。
//! - 入库标准：`id`（小写字母/数字/下划线，2–32）/ `name` / `version`(semver) / `description` 必填；
//!   `tools` 与 `skills` 至少一个非空；每个工具按 `tool.create` 标准入库，
//!   每个技能按 `skill.create` 标准入库（技能可以引用同插件里的工具，tools 先入库）。
//! - 插件里的工具会出现在 `local.<name>` 工具库与模型工具表；技能会进技能摘要，可直接 `skill.run`；
//! - 版本与回滚：清单记录 `revision` 与本次的 `definitions{tools,skills}`；同名再建先把旧清单归档到
//!   `.yuheng/selfplugins/.history/<id>/<ts>.json`；`plugin.create id=<id> rollback=1|prev|<ts>`
//!   按归档里的定义重新入库工具/技能并恢复清单（当前版本同样先归档，可再回滚撤回）。

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use yuheng_daemon::fsutil::safe_new_path;
use yuheng_daemon::json::{self, Json};

use crate::tools::ToolError;

pub const SELF_PLUGIN_SCHEMA: &str = "yuheng/self-plugin@1";
pub const SELF_PLUGIN_DOC: &str = "docs/插件入库规范.md";
const HISTORY_KEEP: usize = 10;

/// 插件入库标准（`plugin.self --template=1` 原样返回给模型）。
pub const PLUGIN_STANDARD: &[&str] = &[
    "1. id：小写字母开头，只用 a-z 0-9 _，2–32 字符（如 logkit）。",
    "2. 必填：name、version（semver，如 1.0.0）、description（这个插件解决什么）、category（默认 general）。",
    "3. 至少包含 1 个工具或 1 个技能：tools 数组（每项同 tool.create 入库标准：description/when/not_for/outputs/params/examples/code）与 skills 数组（每项同 skill.create 入库标准：id/name/summary/when/not_for/steps/expects，步骤必须写 desc）。",
    "4. 处理顺序：先入库 tools，再入库 skills，所以技能步骤可以直接调用同插件里的 local.<name>；任何一项不合规整包失败并指出原因。",
    "5. 落盘 .yuheng/selfplugins/<id>.json（含 revision 与本次 tools/skills 定义）；同名重新 plugin.create 会先把旧清单归档到 .yuheng/selfplugins/.history/<id>/<时间戳>.json，再覆盖插件清单与工具/技能（工具评分、运行统计与历史版本保留，可回滚）。",
    "6. 入库后：工具可被模型下一轮直接调用（执行类走审批），技能进系统提示摘要（skill.get / skill.run）；可用 plugin.self 查看所有自制插件及包含的工具与技能；回滚用 plugin.create id=<id> rollback=1（或历史时间戳）。",
];

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
}

fn flag(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        args.get(key).map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn normalize_id(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase().replace('-', "_");
    if s.len() < 2 || s.len() > 32 {
        return Err("id 长度需在 2–32 个字符之间".into());
    }
    let mut chars = s.chars();
    if !chars.next().unwrap().is_ascii_lowercase() {
        return Err("id 必须以小写字母开头".into());
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err("id 只能用 a-z、0-9、下划线".into());
    }
    Ok(s)
}

fn check_semver(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
    {
        return Err(format!("version 需为 semver（如 1.0.0），当前「{}」", s));
    }
    Ok(s.to_string())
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

fn dir_rel() -> &'static str {
    ".yuheng/selfplugins"
}

fn manifest_rel(id: &str) -> String {
    format!("{}/{}.json", dir_rel(), id)
}

fn history_rel(id: &str) -> String {
    format!("{}/.history/{}", dir_rel(), id)
}

fn now_ms() -> u64 {
    (now_ts() * 1000.0) as u64
}

fn revision_of(v: &Json) -> f64 {
    v.get("revision")
        .and_then(|x| x.as_f64())
        .filter(|x| *x >= 1.0)
        .unwrap_or(1.0)
}

fn read_manifest(root: &Path, id: &str) -> Option<Json> {
    let text = fs::read_to_string(root.join(manifest_rel(id))).ok()?;
    json::parse(text.trim_start_matches('\u{feff}')).ok()
}

/// 该插件的历史归档时间戳（升序；文件名 `<ts>.json`）。
fn list_history(root: &Path, id: &str) -> Vec<String> {
    let dir = root.join(history_rel(id));
    let mut out: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                if !stem.is_empty() && stem.chars().all(|c| c.is_ascii_digit()) {
                    out.push(stem.to_string());
                }
            }
        }
    }
    out.sort_by_key(|s| s.parse::<u64>().unwrap_or(0));
    out
}

fn unique_history_ts(root: &Path, id: &str) -> String {
    let mut ts = now_ms();
    loop {
        if !root
            .join(history_rel(id))
            .join(format!("{}.json", ts))
            .exists()
        {
            return ts.to_string();
        }
        ts += 1;
    }
}

/// 把当前插件清单归档到 `.yuheng/selfplugins/.history/<id>/<ts>.json`；没有旧清单返回 None。
fn archive_manifest(root: &Path, id: &str) -> Result<Option<String>, ToolError> {
    let Some(old) = read_manifest(root, id) else {
        return Ok(None);
    };
    let ts = unique_history_ts(root, id);
    let rel = format!("{}/{}.json", history_rel(id), ts);
    let p = safe_new_path(root, &rel)?;
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| terr("io", format!("建历史目录失败：{}", e)))?;
    }
    let mut txt = old.to_pretty();
    txt.push('\n');
    fs::write(&p, txt).map_err(|e| terr("io", format!("归档旧插件清单失败：{}", e)))?;
    let hist = list_history(root, id);
    if hist.len() > HISTORY_KEEP {
        for t in &hist[..hist.len() - HISTORY_KEEP] {
            let _ = fs::remove_file(root.join(history_rel(id)).join(format!("{}.json", t)));
        }
    }
    Ok(Some(ts))
}

pub fn list(root: &Path) -> Vec<Json> {
    let dir = root.join(dir_rel());
    let mut out: Vec<Json> = Vec::new();
    let Ok(rd) = fs::read_dir(&dir) else {
        return out;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&p) else { continue };
        let Ok(v) = json::parse(text.trim_start_matches('\u{feff}')) else {
            continue;
        };
        if v.get("schema").and_then(|x| x.as_str()) != Some(SELF_PLUGIN_SCHEMA) {
            continue;
        }
        out.push(v);
    }
    out.sort_by(|a, b| {
        a.get("id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .cmp(b.get("id").and_then(|x| x.as_str()).unwrap_or(""))
    });
    out
}

fn template_json() -> Json {
    json::parse(
        r#"{
  "id": "logkit",
  "name": "日志工具箱",
  "version": "1.0.0",
  "description": "日志统计相关工具与技能打包",
  "category": "text",
  "tools": [
    {
      "name": "count_lines",
      "title": "统计文件行数",
      "version": "1.0.0",
      "category": "text",
      "description": "统计文本文件行数",
      "when": "需要知道文本文件有多少行时",
      "not_for": "二进制文件或需要按字段统计的任务",
      "interpreter": "python",
      "params": [{"name":"path","type":"string","required":true,"desc":"要统计的文件（相对项目根）"}],
      "outputs": "stdout 一行 lines=<行数>",
      "examples": [{"args":{"path":"README.md"},"expect":"lines="}],
      "code": "import os,json\na=json.loads(os.environ.get('YUHENG_ARGS','{}'))\nprint('lines=' + str(sum(1 for _ in open(a['path'], encoding='utf-8', errors='ignore'))))"
    }
  ],
  "skills": [
    {
      "id": "log.analyze",
      "name": "日志分析",
      "summary": "调用插件里的工具统计日志行数",
      "when": "用户要快速知道日志文件行数时",
      "not_for": "需要按业务字段聚合分析时",
      "steps": [{"id":"s1","tool":"local.count_lines","args":{"path":"${file}"},"desc":"统计目标文件行数"}],
      "expects": ["out/report.md"]
    }
  ]
}"#,
    )
    .unwrap_or_else(|_| Json::obj())
}

/// `plugin.self`：template=1 返回插件入库标准与模板；否则列出所有自制插件及包含的工具/技能。
pub fn plugin_self(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    if flag(args, "template") {
        let mut out = Json::obj();
        out.set("schema", Json::Str(SELF_PLUGIN_SCHEMA.into()));
        out.set(
            "standard",
            Json::Arr(PLUGIN_STANDARD.iter().map(|s| Json::Str((*s).into())).collect()),
        );
        out.set("template", template_json());
        out.set("doc", Json::Str(SELF_PLUGIN_DOC.into()));
        out.set(
            "note",
            Json::Str("照着 template 填 plugin.create：tools 先入库、skills 后入库，技能步骤可直接调用同插件的 local.<name>。".into()),
        );
        return Ok(out);
    }
    let items = list(root);
    let rows: Vec<Json> = items
        .iter()
        .map(|p| {
            let mut o = Json::obj();
            o.set("id", Json::Str(p.get("id").and_then(|x| x.as_str()).unwrap_or("").into()));
            o.set("name", Json::Str(p.get("name").and_then(|x| x.as_str()).unwrap_or("").into()));
            o.set("version", Json::Str(p.get("version").and_then(|x| x.as_str()).unwrap_or("").into()));
            o.set("description", Json::Str(p.get("description").and_then(|x| x.as_str()).unwrap_or("").into()));
            o.set("category", Json::Str(p.get("category").and_then(|x| x.as_str()).unwrap_or("general").into()));
            o.set(
                "tools",
                p.get("tools").cloned().unwrap_or_else(|| Json::Arr(Vec::new())),
            );
            o.set(
                "skills",
                p.get("skills").cloned().unwrap_or_else(|| Json::Arr(Vec::new())),
            );
            o.set("created_at", Json::Num(p.get("created_at").and_then(|x| x.as_f64()).unwrap_or(0.0)));
            o.set("updated_at", Json::Num(p.get("updated_at").and_then(|x| x.as_f64()).unwrap_or(0.0)));
            let id = p.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            o.set("revision", Json::Num(revision_of(p)));
            o.set("history_count", Json::Num(list_history(root, &id).len() as f64));
            o
        })
        .collect();
    let n = rows.len();
    let mut out = Json::obj();
    out.set("count", Json::Num(n as f64));
    out.set("plugins", Json::Arr(rows));
    out.set("doc", Json::Str(SELF_PLUGIN_DOC.into()));
    out.set(
        "note",
        Json::Str("自制插件是工具 + 技能的打包：包含的 local.<name> 工具在 tool.list 里，技能在 skill.list 里；template=1 看入库标准与模板。".into()),
    );
    Ok(out)
}

/// `plugin.create`：按标准创建/覆盖一个自制插件（工具 + 技能打包）；写类，走审批。
/// 传 `rollback`（1/prev/<时间戳>）时改走回滚：读归档清单里的 definitions 重新入库。
pub fn plugin_create(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    if let Some(rb) = arg(args, "rollback") {
        return plugin_rollback(root, args, rb);
    }
    create_inner(root, args)
}

fn plugin_rollback(
    root: &Path,
    args: &HashMap<String, String>,
    rb_raw: &str,
) -> Result<Json, ToolError> {
    let raw_id = arg(args, "id").ok_or_else(|| terr("bad_args", "回滚需要 id（如 logkit；先看 plugin.self 列表）"))?;
    let id = normalize_id(raw_id).map_err(|e| terr("bad_args", e))?;
    let hist = list_history(root, &id);
    if hist.is_empty() {
        return Err(terr(
            "not_found",
            format!(
                "插件 {} 没有可回滚的历史版本（{} 为空）；历史只在同名重新 plugin.create 时自动归档",
                id,
                history_rel(&id)
            ),
        ));
    }
    let want = rb_raw.trim().to_ascii_lowercase();
    let chosen = if matches!(want.as_str(), "1" | "prev" | "last" | "previous" | "true" | "yes") {
        hist.last().cloned().unwrap_or_default()
    } else {
        hist.iter()
            .find(|ts| ts.as_str() == want)
            .cloned()
            .or_else(|| hist.iter().rev().find(|ts| ts.starts_with(&want)).cloned())
            .ok_or_else(|| {
                terr(
                    "not_found",
                    format!("找不到历史版本「{}」；可用时间戳：{}", rb_raw, hist.join(", ")),
                )
            })?
    };
    let arc_path = root.join(history_rel(&id)).join(format!("{}.json", chosen));
    let arc_text = fs::read_to_string(&arc_path)
        .map_err(|e| terr("not_found", format!("读不到历史插件清单 {}：{}", chosen, e)))?;
    let archived = json::parse(arc_text.trim_start_matches('\u{feff}'))
        .map_err(|e| terr("io", format!("历史插件清单损坏（{}）：{}", chosen, e)))?;
    let defs = archived.get("definitions").ok_or_else(|| {
        terr(
            "bad_args",
            format!(
                "历史版本 {} 没有保存 tools/skills 定义（旧版清单），无法按定义回滚；请重新 plugin.create 覆盖",
                chosen
            ),
        )
    })?;
    let tools_arr = defs
        .get("tools")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let skills_arr = defs
        .get("skills")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    if tools_arr.is_empty() && skills_arr.is_empty() {
        return Err(terr(
            "bad_args",
            format!("历史版本 {} 的 tools/skills 定义都是空的，无法回滚", chosen),
        ));
    }
    let mut argv: HashMap<String, String> = HashMap::new();
    argv.insert("id".into(), id.clone());
    for key in ["name", "version", "description", "category"] {
        if let Some(v) = archived.get(key).and_then(|x| x.as_str()) {
            argv.insert(key.into(), v.to_string());
        }
    }
    argv.insert("tools".into(), Json::Arr(tools_arr).to_compact());
    argv.insert("skills".into(), Json::Arr(skills_arr).to_compact());
    let mut out = create_inner(root, &argv)?;
    // 回滚完成后把用掉的历史条目移除，并给新清单打上回滚标记（再 rollback 即撤回本次回滚）
    let _ = fs::remove_file(&arc_path);
    if let Some(mut cur) = read_manifest(root, &id) {
        cur.set("rolled_back_from", Json::Str(chosen.clone()));
        cur.set("rolled_back_at", Json::Num(now_ts()));
        let p = safe_new_path(root, &manifest_rel(&id))?;
        let mut txt = cur.to_pretty();
        txt.push('\n');
        fs::write(&p, txt).map_err(|e| terr("io", format!("更新回滚标记失败：{}", e)))?;
    }
    let revision = read_manifest(root, &id).map(|m| revision_of(&m)).unwrap_or(1.0);
    let history_count = list_history(root, &id).len();
    crate::audit::log(
        root,
        "plugin.rollback",
        &[
            ("tool", Json::Str("plugin.rollback".into())),
            ("id", Json::Str(id.clone())),
            ("restored_from", Json::Str(chosen.clone())),
            ("revision", Json::Num(revision)),
            ("ok", Json::Bool(true)),
        ],
    );
    out.set("rolled_back", Json::Bool(true));
    out.set("restored_from", Json::Str(chosen));
    out.set("revision", Json::Num(revision));
    out.set("history_count", Json::Num(history_count as f64));
    out.set(
        "note",
        Json::Str(format!(
            "已把插件 {} 回滚到历史版本（revision {}）：工具/技能已按归档定义重新入库，回滚前的版本也已归档，再执行 plugin.create id={} rollback=1 可撤回本次回滚。",
            id, revision as i64, id
        )),
    );
    Ok(out)
}

fn create_inner(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let raw_id = arg(args, "id").ok_or_else(|| terr("bad_args", "缺少 id（如 logkit）"))?;
    let id = normalize_id(raw_id).map_err(|e| terr("bad_args", e))?;
    let need = |key: &str| -> Result<String, ToolError> {
        let v = arg(args, key).ok_or_else(|| {
            terr(
                "bad_args",
                format!(
                    "缺少 {}（插件入库标准必填：id/name/version/description，且 tools 与 skills 至少一个非空）；先看模板：plugin.self --template=1",
                    key
                ),
            )
        })?;
        Ok(v.trim().to_string())
    };
    let name = need("name")?;
    let description = need("description")?.chars().take(300).collect::<String>();
    let version =
        check_semver(arg(args, "version").unwrap_or("1.0.0")).map_err(|e| terr("bad_args", e))?;
    let category = arg(args, "category")
        .map(|s| s.trim().chars().take(24).collect::<String>())
        .unwrap_or_else(|| "general".into());

    let tools_raw = args.get("tools").map(|s| s.trim()).unwrap_or("[]");
    let skills_raw = args.get("skills").map(|s| s.trim()).unwrap_or("[]");
    let tools_v = json::parse(if tools_raw.is_empty() { "[]" } else { tools_raw })
        .map_err(|e| terr("bad_args", format!("tools JSON 解析失败：{}", e)))?;
    let tools_arr = tools_v
        .as_arr()
        .ok_or_else(|| terr("bad_args", "tools 需为 JSON 数组（每项同 tool.create 入库标准）"))?;
    let skills_v = json::parse(if skills_raw.is_empty() { "[]" } else { skills_raw })
        .map_err(|e| terr("bad_args", format!("skills JSON 解析失败：{}", e)))?;
    let skills_arr = skills_v
        .as_arr()
        .ok_or_else(|| terr("bad_args", "skills 需为 JSON 数组（每项同 skill.create 入库标准）"))?;
    if tools_arr.is_empty() && skills_arr.is_empty() {
        return Err(terr(
            "bad_args",
            "自制插件至少要包含 1 个工具或 1 个技能（tools 与 skills 不能同时为空）；模板见 plugin.self --template=1",
        ));
    }

    // 1) 先入库工具（每项走 tool.create 标准）
    let mut tool_names: Vec<String> = Vec::new();
    for (i, item) in tools_arr.iter().enumerate() {
        if !matches!(item, Json::Obj(_)) {
            return Err(terr("bad_args", format!("tools[{}] 必须是 JSON 对象", i)));
        }
        let map = json_obj_to_args(item);
        match crate::localtools::tool_create(root, &map) {
            Ok(o) => {
                if let Some(n) = o.get("name").and_then(|x| x.as_str()) {
                    tool_names.push(n.to_string());
                }
            }
            Err(e) => {
                return Err(terr(
                    "bad_args",
                    format!("tools[{}] 入库失败（按 tool.create 标准）：{}", i, e.message),
                ))
            }
        }
    }

    // 2) 再入库技能（每项走 skill.create 标准，可引用上面刚入库的 local.<name>）
    let mut skill_ids: Vec<String> = Vec::new();
    for (i, item) in skills_arr.iter().enumerate() {
        if !matches!(item, Json::Obj(_)) {
            return Err(terr("bad_args", format!("skills[{}] 必须是 JSON 对象", i)));
        }
        let map = json_obj_to_args(item);
        match crate::skills::skill_create(root, &map) {
            Ok(o) => {
                if let Some(n) = o.get("id").and_then(|x| x.as_str()) {
                    skill_ids.push(n.to_string());
                }
            }
            Err(e) => {
                return Err(terr(
                    "bad_args",
                    format!("skills[{}] 入库失败（按 skill.create 标准）：{}", i, e.message),
                ))
            }
        }
    }

    let rel = manifest_rel(&id);
    let old = read_manifest(root, &id);
    let archived = if old.is_some() {
        archive_manifest(root, &id)?
    } else {
        None
    };
    let revision = match &old {
        Some(o) => revision_of(o) + 1.0,
        None => 1.0,
    };
    let created_at = old
        .as_ref()
        .and_then(|o| o.get("created_at"))
        .and_then(|x| x.as_f64())
        .unwrap_or_else(now_ts);
    let mut definitions = Json::obj();
    definitions.set("tools", Json::Arr(tools_arr.clone()));
    definitions.set("skills", Json::Arr(skills_arr.clone()));
    let mut manifest = Json::obj();
    manifest.set("schema", Json::Str(SELF_PLUGIN_SCHEMA.into()));
    manifest.set("id", Json::Str(id.clone()));
    manifest.set("name", Json::Str(name.clone()));
    manifest.set("version", Json::Str(version.clone()));
    manifest.set("description", Json::Str(description.clone()));
    manifest.set("category", Json::Str(category.clone()));
    manifest.set("author", Json::Str("model".into()));
    manifest.set("revision", Json::Num(revision));
    manifest.set("created_at", Json::Num(created_at));
    manifest.set("updated_at", Json::Num(now_ts()));
    manifest.set(
        "tools",
        Json::Arr(tool_names.iter().map(|x| Json::Str(x.clone())).collect()),
    );
    manifest.set(
        "skills",
        Json::Arr(skill_ids.iter().map(|x| Json::Str(x.clone())).collect()),
    );
    manifest.set("definitions", definitions);
    let dir = root.join(dir_rel());
    fs::create_dir_all(&dir).map_err(|e| terr("io", format!("建目录失败：{}", e)))?;
    let path = safe_new_path(root, &rel)?;
    let mut txt = manifest.to_pretty();
    txt.push('\n');
    fs::write(&path, txt).map_err(|e| terr("io", format!("写插件清单失败 {}：{}", rel, e)))?;
    let history_count = list_history(root, &id).len();

    crate::audit::log(
        root,
        "plugin.create",
        &[
            ("tool", Json::Str("plugin.create".into())),
            ("id", Json::Str(id.clone())),
            ("revision", Json::Num(revision)),
            ("tools", Json::Num(tool_names.len() as f64)),
            ("skills", Json::Num(skill_ids.len() as f64)),
            ("ok", Json::Bool(true)),
        ],
    );

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("id", Json::Str(id.clone()));
    out.set("name", Json::Str(name));
    out.set("version", Json::Str(version));
    out.set("description", Json::Str(description));
    out.set("category", Json::Str(category));
    out.set("path", Json::Str(rel));
    out.set("revision", Json::Num(revision));
    out.set("archived", match archived {
        Some(ts) => Json::Str(ts),
        None => Json::Null,
    });
    out.set("history_count", Json::Num(history_count as f64));
    out.set("tool_count", Json::Num(tool_names.len() as f64));
    out.set("skill_count", Json::Num(skill_ids.len() as f64));
    out.set(
        "tools",
        Json::Arr(tool_names.into_iter().map(Json::Str).collect()),
    );
    out.set(
        "skills",
        Json::Arr(skill_ids.into_iter().map(Json::Str).collect()),
    );
    out.set(
        "note",
        Json::Str(format!(
            "自制插件已入库（revision {}）：包含的工具出现在工具库（local.<name>，下一轮可直接调用，执行类走审批），包含的技能进入技能摘要（可 skill.get / skill.run）；同名再建会归档旧版本，可用 plugin.create id={} rollback=1 回滚；用 plugin.self 查看全部自制插件。",
            revision as i64, id
        )),
    );
    Ok(out)
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-selfplugin-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn sample_plugin_json() -> (String, String) {
        let tools = r#"[{
            "name": "echo2",
            "description": "回显参数",
            "when": "测试时",
            "not_for": "正式业务",
            "outputs": "stdout got:<args>",
            "interpreter": "cmd",
            "params": [{"name":"path","type":"string","required":true,"desc":"文件"}],
            "examples": [{"args":{"path":"a"},"expect":"got:"}],
            "code": "@echo off\r\necho got:%YUHENG_ARGS%\r\nexit /b 0\r\n"
        }]"#
        .to_string();
        let skills = r#"[{
            "id": "log.echo",
            "name": "回显流程",
            "summary": "调用插件工具回显参数",
            "when": "测试插件内技能时",
            "not_for": "真实日志分析",
            "steps": [{"id":"s1","tool":"local.echo2","args":{"path":"${file}"},"desc":"调用回显工具"}],
            "expects": ["out/log.txt"]
        }]"#
        .to_string();
        (tools, skills)
    }

    #[test]
    fn plugin_standard_template_and_empty_list() {
        let root = tmp_root("tpl");
        let tpl = plugin_self(&root, &amap(&[("template", "1")])).unwrap();
        assert_eq!(tpl.get("schema").and_then(|x| x.as_str()), Some(SELF_PLUGIN_SCHEMA));
        let std = tpl.get("standard").and_then(|x| x.as_arr()).unwrap();
        assert!(std.len() >= 6);
        let tmp = tpl.get("template").unwrap();
        assert!(tmp.get("tools").and_then(|x| x.as_arr()).map(|a| !a.is_empty()).unwrap_or(false));
        assert!(tmp.get("skills").and_then(|x| x.as_arr()).map(|a| !a.is_empty()).unwrap_or(false));
        let listed = plugin_self(&root, &amap(&[])).unwrap();
        assert_eq!(listed.get("count").and_then(|x| x.as_f64()), Some(0.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_bundles_tools_and_skills() {
        let root = tmp_root("create");
        let (tools, skills) = sample_plugin_json();
        let out = plugin_create(
            &root,
            &amap(&[
                ("id", "logkit"),
                ("name", "日志工具箱"),
                ("version", "1.1.0"),
                ("description", "日志相关工具与技能打包"),
                ("category", "text"),
                ("tools", &tools),
                ("skills", &skills),
            ]),
        )
        .unwrap();
        assert_eq!(out.get("id").and_then(|x| x.as_str()), Some("logkit"));
        assert_eq!(out.get("tool_count").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(out.get("skill_count").and_then(|x| x.as_f64()), Some(1.0));
        assert!(root.join(".yuheng/selfplugins/logkit.json").is_file());
        // 工具真的入库了，能按 local.<name> 解析
        assert!(crate::localtools::exists(&root, "local.echo2"));
        assert!(root.join(".yuheng/tools/echo2.cmd").is_file());
        // 技能真的落盘且合法（能引用插件内工具）
        assert!(root.join(".yuheng/skills/log.echo.json").is_file());
        // plugin.self 能看到这个插件及包含项
        let listed = plugin_self(&root, &amap(&[])).unwrap();
        let row = &listed.get("plugins").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(row.get("id").and_then(|x| x.as_str()), Some("logkit"));
        assert_eq!(
            row.get("tools").and_then(|x| x.as_arr()).unwrap()[0].as_str(),
            Some("local.echo2")
        );
        assert_eq!(
            row.get("skills").and_then(|x| x.as_arr()).unwrap()[0].as_str(),
            Some("log.echo")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_enforces_plugin_standard() {
        let root = tmp_root("bad");
        // 空包拒绝
        let e = plugin_create(
            &root,
            &amap(&[
                ("id", "emptyplug"),
                ("name", "空插件"),
                ("description", "x"),
            ]),
        )
        .unwrap_err();
        assert!(e.message.contains("至少"), "err={}", e.message);
        // 缺 description
        let (tools, _) = sample_plugin_json();
        assert!(plugin_create(
            &root,
            &amap(&[("id", "p1"), ("name", "P"), ("tools", &tools)]),
        )
        .is_err());
        // 非法 id
        assert!(plugin_create(
            &root,
            &amap(&[
                ("id", "Bad-Id!"),
                ("name", "P"),
                ("description", "d"),
                ("tools", &tools),
            ]),
        )
        .is_err());
        // 工具不合规 → 整包失败，不写插件清单
        let bad_tools = r#"[{"name":"x1","description":"只有描述"}]"#;
        let e = plugin_create(
            &root,
            &amap(&[
                ("id", "p2"),
                ("name", "P"),
                ("description", "d"),
                ("tools", bad_tools),
            ]),
        )
        .unwrap_err();
        assert!(e.message.contains("tools[0]"), "err={}", e.message);
        assert!(!root.join(".yuheng/selfplugins/p2.json").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn overwrite_archives_revision_and_rollback_restores_definitions() {
        let root = tmp_root("rollback");
        let (tools, skills) = sample_plugin_json();
        let base = |ver: &str, code: &str| {
            let t = tools.replace(r"echo got:%YUHENG_ARGS%", code);
            let mut a = amap(&[
                ("id", "logkit"),
                ("name", "日志工具箱"),
                ("version", ver),
                ("description", "日志相关工具与技能打包"),
                ("category", "text"),
                ("skills", skills.as_str()),
            ]);
            a.insert("tools".into(), t);
            a
        };
        let out1 = plugin_create(&root, &base("1.0.0", "echo got:v1")).unwrap();
        assert_eq!(out1.get("revision").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(out1.get("history_count").and_then(|x| x.as_f64()), Some(0.0));
        let m1 = read_manifest(&root, "logkit").unwrap();
        assert!(m1.get("definitions").is_some(), "清单应保存本次定义以便回滚");

        // 覆盖：旧清单归档到 .history/logkit/<ts>.json，revision 递增
        let out2 = plugin_create(&root, &base("2.0.0", "echo got:v2")).unwrap();
        assert_eq!(out2.get("revision").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(out2.get("history_count").and_then(|x| x.as_f64()), Some(1.0));
        let ts = out2
            .get("archived")
            .and_then(|x| x.as_str())
            .expect("应返回归档时间戳")
            .to_string();
        assert!(root
            .join(".yuheng/selfplugins/.history/logkit")
            .join(format!("{}.json", ts))
            .is_file());
        // plugin.self 带 revision / history_count
        let listed = plugin_self(&root, &amap(&[])).unwrap();
        let row = &listed.get("plugins").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(row.get("revision").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(row.get("history_count").and_then(|x| x.as_f64()), Some(1.0));

        // 回滚只给 id + rollback：按归档定义重新入库 v1 的工具，清单回到 v1
        let rb = plugin_create(
            &root,
            &amap(&[("id", "logkit"), ("rollback", "1")]),
        )
        .unwrap();
        assert_eq!(rb.get("rolled_back").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(rb.get("revision").and_then(|x| x.as_f64()), Some(3.0));
        assert_eq!(rb.get("version").and_then(|x| x.as_str()), Some("1.0.0"));
        let script = fs::read_to_string(root.join(".yuheng/tools/echo2.cmd")).unwrap();
        assert!(script.contains("got:v1"), "回滚后脚本应回到 v1：{}", script);
        let m3 = read_manifest(&root, "logkit").unwrap();
        assert_eq!(m3.get("rolled_back_from").and_then(|x| x.as_str()), Some(ts.as_str()));
        assert_eq!(
            m3.get("definitions")
                .and_then(|d| d.get("tools"))
                .and_then(|t| t.as_arr())
                .map(|a| a.len()),
            Some(1)
        );

        // 再 rollback=prev 撤回本次回滚 → 回到 v2（got:v2）
        let rb2 = plugin_create(&root, &amap(&[("id", "logkit"), ("rollback", "prev")])).unwrap();
        assert_eq!(rb2.get("revision").and_then(|x| x.as_f64()), Some(4.0));
        assert_eq!(rb2.get("version").and_then(|x| x.as_str()), Some("2.0.0"));
        let script2 = fs::read_to_string(root.join(".yuheng/tools/echo2.cmd")).unwrap();
        assert!(script2.contains("got:v2"), "撤回回滚后脚本应为 v2：{}", script2);

        // 未知时间戳 / 无历史：报错
        let e = plugin_create(
            &root,
            &amap(&[("id", "logkit"), ("rollback", "9999999999999")]),
        )
        .unwrap_err();
        assert_eq!(e.code, "not_found");
        let e2 = plugin_create(&root, &amap(&[("id", "nohistory"), ("rollback", "1")])).unwrap_err();
        assert_eq!(e2.code, "not_found");
        let _ = fs::remove_dir_all(&root);
    }
}
