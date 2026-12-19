//! 会话级自制工具（`tool.create` → `local.<name>`）：
//! 模型遇到现有工具不够用时，自己写一个小脚本并登记成工具，下一轮自动出现在它的工具表里。
//!
//! 入库标准（`tool.create` 强校验，模板见 `tool.list --template=1` 与 docs/工具入库规范.md）：
//! - 名称 / `description` / `when`（何时用）/ `not_for`（哪里不适用）/ `outputs` 五样必填；
//! - `params` 用 JSON 数组写明类型与说明；`examples` 至少 1 条验收示例；
//! - 脚本只落在 `<项目>/.yuheng/tools/` 下；参数走 `YUHENG_ARGS` 环境变量与 `--key value`；
//! - 打分：每次运行自动记 runs/ok/fail；`tool.rate` 给 1–5 分并记录好用/不好用/不适用，均分取算术平均；
//! - 自动验收：`tool.create` 写入后自动按 `examples` 逐条试跑（检查退出码 0 且输出含 `expect`），结果写进清单 `validation`；
//! - 版本与回滚：同名再建先把旧清单+旧脚本归档到 `.yuheng/tools/.history/<name>/<ts>/` 并递增 `revision`，
//!   用 `tool.create --name <name> --rollback=1|prev|<ts>` 可回滚（当前状态也会先归档，可再回滚撤回）；
//! - 低分降级提示：均分 < 2.5 且评价次数 ≥ 2 时，在工具描述、`tool.list` 与运行结果里提示「慎用」。
//!
//! 安全边界：调用属于执行类（主循环先走审批链，子代理工具表不暴露）；固定 30s 超时；输出截断。

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use yuheng_daemon::fsutil::safe_new_path;
use yuheng_daemon::json::{self, Json};

use crate::tools::ToolError;

const MANIFEST_SCHEMA: &str = "yuheng/local-tool@2";
const RUN_TIMEOUT_SECS: u64 = 30;
const VALIDATE_TIMEOUT_SECS: u64 = 20;
const HISTORY_KEEP: usize = 10;
const LOW_SCORE_MIN_COUNT: f64 = 2.0;
const LOW_SCORE_THRESHOLD: f64 = 2.5;
const OUT_LIMIT: usize = 12_000;
const FEEDBACK_KEEP: usize = 50;
const DOC_PATH: &str = "docs/工具入库规范.md";

/// 入库标准逐条（`tool.list --template=1` 原样返回给模型）。
pub const TOOL_STANDARD: &[&str] = &[
    "1. 名称：小写字母开头，只用 a-z 0-9 _，≤32 字符；登记后对外名 local_<name>。",
    "2. 必填四要素：description（做什么）、when（什么时候用）、not_for（什么时候不该用/哪里不适用）、outputs（输出什么、什么格式）。",
    "3. 参数：params 用 JSON 数组 [{\"name\":\"path\",\"type\":\"string\",\"required\":true,\"desc\":\"要处理的文件\"}]；type 仅 string/int/bool/number；每个参数必须写 desc；无参数传 []。",
    "4. 示例：examples 至少 1 条 [{\"args\":{\"path\":\"a.log\"},\"expect\":\"期望输出里包含的关键字\"}]；tool.create 入库时会自动逐条试跑（每条限时 20s，要求退出码 0 且输出含 expect），结果写进清单 validation 并在返回里给出。",
    "5. 脚本：interpreter 可选 powershell/python/node/cmd；参数从环境变量 YUHENG_ARGS 读 JSON（也收到 --key value）；结果打印 stdout，成功退出码 0；30s 超时；不访问项目外路径、不写外部服务。",
    "6. 落盘固定为 .yuheng/tools/<name>.<ext> 与 <name>.json；同名再建会先把旧清单+脚本归档到 .yuheng/tools/.history/<name>/<时间戳>/ 并递增 revision，保留历史评分/统计；回滚用 tool.create name=<name> rollback=1（或历史时间戳）。",
    "7. 评分：每次运行自动记 runs/ok/fail/last_used；用 tool.rate 给 1–5 分并写 good（好用在哪）/bad（问题）/not_for（不适用场景）；工具均分 = 所有评分算术平均；均分低于 2.5 且评价 ≥ 2 次会标低分提醒（慎用），tool.list / 工具描述 / 运行结果都会提示。",
];

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
}

fn now_ts() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn clip(s: &str, max: usize) -> (String, bool) {
    if s.chars().count() <= max {
        (s.to_string(), false)
    } else {
        (s.chars().take(max).collect(), true)
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/* ------------------------------ 名称与类型 ------------------------------ */

/// 规范化工具短名：允许传 `count_logs` / `local.count_logs` / `local_count_logs`；只留小写字母数字下划线。
fn normalize_name(raw: &str) -> Result<String, String> {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(rest) = s.strip_prefix("local.") {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("local_") {
        s = rest.to_string();
    }
    s = s.replace('-', "_");
    if s.is_empty() || s.len() > 32 {
        return Err("name 长度需在 1–32 个字符之间".into());
    }
    let mut chars = s.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() {
        return Err("name 必须以小写字母开头".into());
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err("name 只能用 a-z、0-9、下划线".into());
    }
    Ok(s)
}

fn normalize_interpreter(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "ps" | "ps1" | "powershell" | "pwsh" => Ok("powershell"),
        "py" | "python" | "python3" => Ok("python"),
        "js" | "node" | "javascript" => Ok("node"),
        "cmd" | "bat" | "batch" => Ok("cmd"),
        other => Err(format!(
            "不支持的 interpreter：{}（可选 powershell / python / node / cmd）",
            other
        )),
    }
}

fn ext_of(interpreter: &str) -> &'static str {
    match interpreter {
        "python" => "py",
        "node" => "js",
        "cmd" => "cmd",
        _ => "ps1",
    }
}

fn normalize_type(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "int" | "integer" => "int",
        "bool" | "boolean" => "bool",
        "number" | "float" | "double" => "number",
        _ => "string",
    }
}

#[derive(Debug, Clone)]
struct ParamDef {
    name: String,
    ty: String,
    required: bool,
    desc: String,
}

/// 解析参数声明：入库标准要求 JSON 数组 `[{name,type,required,desc}]`；每个参数都要有 desc。
fn parse_params(raw: &str) -> Result<Vec<ParamDef>, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let v = json::parse(text).map_err(|e| {
        format!(
            "params 需为 JSON 数组 [{{name,type,required,desc}}]（解析失败：{}）；无参数请传 []",
            e
        )
    })?;
    let arr = v.as_arr().ok_or_else(|| {
        "params 需为 JSON 数组 [{\"name\":\"path\",\"type\":\"string\",\"required\":true,\"desc\":\"...\"}]".to_string()
    })?;
    let mut out: Vec<ParamDef> = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let name_raw = match item.get("name").and_then(|x| x.as_str()) {
            Some(s) => s,
            None => return Err(format!("params[{}] 缺少 name", i)),
        };
        let name = normalize_name(name_raw)
            .map_err(|e| format!("params[{}] name 非法：{}", i, e))?;
        let desc = item
            .get("desc")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if desc.is_empty() {
            return Err(format!(
                "params[{}]（{}）缺少 desc：入库标准要求每个参数写清用途",
                i, name
            ));
        }
        if out.iter().any(|p| p.name == name) {
            return Err(format!("params 里 {} 重复", name));
        }
        out.push(ParamDef {
            ty: normalize_type(item.get("type").and_then(|x| x.as_str()).unwrap_or("string"))
                .to_string(),
            required: item
                .get("required")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            desc: desc.chars().take(200).collect(),
            name,
        });
    }
    if out.len() > 12 {
        return Err("params 最多 12 个".into());
    }
    Ok(out)
}

/// 解析验收示例：必须至少 1 条，每条是 `{args:{...}, expect:"..."}`。
fn parse_examples(raw: &str) -> Result<Vec<Json>, String> {
    let text = raw.trim();
    let v = json::parse(text).map_err(|e| {
        format!(
            "examples 需为 JSON 数组 [{{\"args\":{{...}},\"expect\":\"期望输出关键字\"}}]（解析失败：{}）",
            e
        )
    })?;
    let arr = v
        .as_arr()
        .ok_or_else(|| "examples 需为 JSON 数组 [{\"args\":{},\"expect\":\"...\"}]".to_string())?;
    if arr.is_empty() {
        return Err("examples 至少要有 1 条（入库标准：没有验收示例的工具不入库）".into());
    }
    let mut out: Vec<Json> = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let expect = item
            .get("expect")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if expect.is_empty() {
            return Err(format!("examples[{}] 缺少 expect（期望输出里出现的关键字）", i));
        }
        let args_obj = match item.get("args") {
            Some(Json::Obj(_)) => item.get("args").cloned().unwrap_or_else(Json::obj),
            Some(Json::Null) | None => Json::obj(),
            Some(_) => return Err(format!("examples[{}].args 必须是 JSON 对象", i)),
        };
        let mut o = Json::obj();
        o.set("args", args_obj);
        o.set("expect", Json::Str(expect));
        out.push(o);
    }
    Ok(out)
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

/* ------------------------------ 清单读写 ------------------------------ */

#[derive(Debug, Clone, Default)]
struct Stats {
    runs: f64,
    ok: f64,
    fail: f64,
    score_count: f64,
    avg_score: Option<f64>,
    last_used: f64,
}

fn stats_of(v: &Json) -> Stats {
    let st = v.get("stats");
    let sum = st.and_then(|s| s.get("score_sum")).and_then(|x| x.as_f64()).unwrap_or(0.0);
    let cnt = st.and_then(|s| s.get("score_count")).and_then(|x| x.as_f64()).unwrap_or(0.0);
    let avg = if cnt > 0.0 {
        Some(round2(sum / cnt))
    } else {
        st.and_then(|s| s.get("avg_score"))
            .and_then(|x| x.as_f64())
            .filter(|x| *x > 0.0)
    };
    Stats {
        runs: st.and_then(|s| s.get("runs")).and_then(|x| x.as_f64()).unwrap_or(0.0),
        ok: st.and_then(|s| s.get("ok")).and_then(|x| x.as_f64()).unwrap_or(0.0),
        fail: st.and_then(|s| s.get("fail")).and_then(|x| x.as_f64()).unwrap_or(0.0),
        score_count: cnt,
        avg_score: avg,
        last_used: st
            .and_then(|s| s.get("last_used"))
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0),
    }
}

fn params_of(v: &Json) -> Vec<ParamDef> {
    let mut out = Vec::new();
    if let Some(arr) = v.get("params").and_then(|x| x.as_arr()) {
        for p in arr {
            let name = match p {
                Json::Str(s) => s.clone(),
                Json::Obj(_) => p.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                _ => continue,
            };
            let Ok(name) = normalize_name(&name) else { continue };
            let ty = match p {
                Json::Obj(_) => normalize_type(p.get("type").and_then(|x| x.as_str()).unwrap_or("string")),
                _ => "string",
            };
            let desc = match p {
                Json::Obj(_) => p.get("desc").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                _ => String::new(),
            };
            let required = match p {
                Json::Obj(_) => p.get("required").and_then(|x| x.as_bool()).unwrap_or(false),
                _ => false,
            };
            if !out.iter().any(|x: &ParamDef| x.name == name) {
                out.push(ParamDef {
                    name,
                    ty: ty.to_string(),
                    required,
                    desc,
                });
            }
        }
    }
    out
}

struct LocalTool {
    name: String,
    title: String,
    version: String,
    category: String,
    description: String,
    when: String,
    not_for: String,
    interpreter: String,
    script: String,
    params: Vec<ParamDef>,
    outputs: String,
    examples: Vec<Json>,
    stats: Stats,
    revision: f64,
    validation: Option<Json>,
}

fn parse_manifest(v: &Json) -> Option<LocalTool> {
    let schema = v.get("schema").and_then(|x| x.as_str()).unwrap_or("");
    if schema != MANIFEST_SCHEMA && schema != "yuheng/local-tool@1" {
        return None;
    }
    let name = normalize_name(v.get("name").and_then(|x| x.as_str()).unwrap_or("")).ok()?;
    let interpreter =
        normalize_interpreter(v.get("interpreter").and_then(|x| x.as_str()).unwrap_or(""))
            .ok()?
            .to_string();
    let script = v.get("script").and_then(|x| x.as_str())?.to_string();
    Some(LocalTool {
        title: v
            .get("title")
            .and_then(|x| x.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&name)
            .to_string(),
        version: v
            .get("version")
            .and_then(|x| x.as_str())
            .unwrap_or("1.0.0")
            .to_string(),
        category: v
            .get("category")
            .and_then(|x| x.as_str())
            .unwrap_or("general")
            .to_string(),
        description: v
            .get("description")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        when: v.get("when").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        not_for: v.get("not_for").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        outputs: v.get("outputs").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        examples: v
            .get("examples")
            .and_then(|x| x.as_arr())
            .cloned()
            .unwrap_or_default(),
        stats: stats_of(v),
        params: params_of(v),
        revision: revision_of(v),
        validation: v.get("validation").filter(|x| !x.is_null()).cloned(),
        name,
        interpreter,
        script,
    })
}

fn tools_dir_rel() -> &'static str {
    ".yuheng/tools"
}

fn manifest_rel(name: &str) -> String {
    format!("{}/{}.json", tools_dir_rel(), name)
}

fn read_raw(root: &Path, name: &str) -> Option<Json> {
    let p = root.join(manifest_rel(name));
    let text = fs::read_to_string(p).ok()?;
    json::parse(text.trim_start_matches('\u{feff}')).ok()
}

fn write_raw(root: &Path, name: &str, v: &Json) -> Result<(), ToolError> {
    let p = safe_new_path(root, &manifest_rel(name))?;
    let mut txt = v.to_pretty();
    txt.push('\n');
    fs::write(&p, txt).map_err(|e| terr("io", format!("写清单失败 {}：{}", manifest_rel(name), e)))
}

/* ------------------------------ 版本历史 / 低分提醒 ------------------------------ */

fn history_root_rel(name: &str) -> String {
    format!("{}/.history/{}", tools_dir_rel(), name)
}

fn now_ms() -> u64 {
    (now_ts() * 1000.0) as u64
}

/// 某工具的历史版本时间戳（升序；目录名是毫秒时间戳）。
fn list_history(root: &Path, name: &str) -> Vec<String> {
    let dir = root.join(history_root_rel(name));
    let mut out: Vec<String> = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for ent in rd.flatten() {
            if !ent.path().is_dir() {
                continue;
            }
            let n = ent.file_name().to_string_lossy().to_string();
            if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
                out.push(n);
            }
        }
    }
    out.sort_by_key(|s| s.parse::<u64>().unwrap_or(0));
    out
}

fn unique_history_ts(root: &Path, name: &str) -> String {
    let mut ts = now_ms();
    loop {
        if !root.join(history_root_rel(name)).join(ts.to_string()).exists() {
            return ts.to_string();
        }
        ts += 1;
    }
}

fn prune_history(root: &Path, name: &str) {
    let hist = list_history(root, name);
    if hist.len() > HISTORY_KEEP {
        for ts in &hist[..hist.len() - HISTORY_KEEP] {
            let _ = fs::remove_dir_all(root.join(history_root_rel(name)).join(ts));
        }
    }
}

/// 把当前清单与脚本归档到 `.yuheng/tools/.history/<name>/<ts>/`；没有旧清单返回 None。
fn archive_current(root: &Path, name: &str) -> Result<Option<String>, ToolError> {
    let Some(raw) = read_raw(root, name) else {
        return Ok(None);
    };
    let ts = unique_history_ts(root, name);
    let hist_rel = format!("{}/{}", history_root_rel(name), ts);
    let dir = root.join(&hist_rel);
    fs::create_dir_all(&dir).map_err(|e| terr("io", format!("建历史目录失败：{}", e)))?;
    let mp = safe_new_path(root, &format!("{}/manifest.json", hist_rel))?;
    let mut txt = raw.to_pretty();
    txt.push('\n');
    fs::write(&mp, txt).map_err(|e| terr("io", format!("归档旧清单失败：{}", e)))?;
    let script_rel = raw.get("script").and_then(|x| x.as_str()).unwrap_or("");
    if !script_rel.is_empty() {
        let src = root.join(script_rel);
        if src.is_file() {
            let ext = Path::new(script_rel)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("txt");
            let sp = safe_new_path(root, &format!("{}/script.{}", hist_rel, ext))?;
            fs::copy(&src, &sp).map_err(|e| terr("io", format!("归档旧脚本失败：{}", e)))?;
        }
    }
    prune_history(root, name);
    Ok(Some(ts))
}

fn read_history_entry(root: &Path, name: &str, ts: &str) -> Result<(Json, Vec<u8>), ToolError> {
    let hist_rel = format!("{}/{}", history_root_rel(name), ts);
    let mp = root.join(&hist_rel).join("manifest.json");
    let txt = fs::read_to_string(&mp)
        .map_err(|e| terr("not_found", format!("读不到历史清单 {}：{}", hist_rel, e)))?;
    let manifest = json::parse(txt.trim_start_matches('\u{feff}'))
        .map_err(|e| terr("io", format!("历史清单损坏（{}）：{}", hist_rel, e)))?;
    let mut script_bytes: Option<Vec<u8>> = None;
    if let Ok(rd) = fs::read_dir(root.join(&hist_rel)) {
        for ent in rd.flatten() {
            let fname = ent.file_name().to_string_lossy().to_string();
            if fname.starts_with("script.") {
                if let Ok(b) = fs::read(ent.path()) {
                    script_bytes = Some(b);
                    break;
                }
            }
        }
    }
    let bytes = script_bytes.ok_or_else(|| {
        terr(
            "io",
            format!("历史版本 {} 缺少脚本文件，无法回滚", hist_rel),
        )
    })?;
    Ok((manifest, bytes))
}

fn revision_of(v: &Json) -> f64 {
    v.get("revision")
        .and_then(|x| x.as_f64())
        .filter(|x| *x >= 1.0)
        .unwrap_or(1.0)
}

fn is_low_score(st: &Stats) -> bool {
    matches!(st.avg_score, Some(a) if st.score_count >= LOW_SCORE_MIN_COUNT && a < LOW_SCORE_THRESHOLD)
}

fn low_score_warning(st: &Stats) -> Option<String> {
    if !is_low_score(st) {
        return None;
    }
    let avg = st.avg_score.unwrap_or(0.0);
    Some(format!(
        "低分提醒：该工具均分偏低（{:.2}/5，{} 次评价）：降低使用优先级，先看 tool.list 有没有更合适的工具；继续用请留意 bad/not_for 反馈，必要时重写或用 tool.create --rollback=1 回滚旧版本",
        avg, st.score_count as i64
    ))
}

/// 已登记的短名列表（skills.rs 用它把 local.<name> 算进技能可引用的工具表）。
pub fn names(root: &Path) -> Vec<String> {
    list(root).into_iter().map(|t| t.name).collect()
}

fn list(root: &Path) -> Vec<LocalTool> {
    let dir = root.join(tools_dir_rel());
    let mut out: Vec<LocalTool> = Vec::new();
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
        let Some(tool) = parse_manifest(&v) else { continue };
        if !root.join(&tool.script).is_file() {
            continue;
        }
        out.push(tool);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn find(root: &Path, name: &str) -> Option<LocalTool> {
    if !name.starts_with("local.") && !name.starts_with("local_") {
        return None;
    }
    let short = name
        .strip_prefix("local.")
        .or_else(|| name.strip_prefix("local_"))
        .unwrap_or(name);
    list(root).into_iter().find(|t| t.name == short)
}

/// 这个工具名是不是已登记的会话级自制工具（主循环据此判断要走审批）。
pub fn exists(root: &Path, name: &str) -> bool {
    find(root, name).is_some()
}

fn score_label(st: &Stats) -> String {
    match st.avg_score {
        Some(a) => format!("均分 {:.1}/5（{} 次评价）", a, st.score_count as i64),
        None => "暂无评分".to_string(),
    }
}

/// 给模型工具表用的 OpenAI function schema：对外名字 `local_<name>`。
/// 描述里带 when / not_for / 均分，模型可按这些判断该不该用。
pub fn schema_items(root: &Path) -> Vec<Json> {
    list(root)
        .into_iter()
        .map(|t| {
            let mut props = Json::obj();
            let mut req: Vec<Json> = Vec::new();
            for p in &t.params {
                let mut o = Json::obj();
                o.set("type", Json::Str(p.ty.clone()));
                o.set(
                    "description",
                    Json::Str(if p.desc.is_empty() {
                        format!("参数 {}", p.name)
                    } else {
                        p.desc.clone()
                    }),
                );
                props.set(&p.name, o);
                if p.required {
                    req.push(Json::Str(p.name.clone()));
                }
            }
            let mut params = Json::obj();
            params.set("type", Json::Str("object".into()));
            params.set("properties", props);
            params.set("required", Json::Arr(req));

            let mut f = Json::obj();
            f.set("name", Json::Str(format!("local_{}", t.name)));
            let mut desc = format!("{}（自制工具）", t.description);
            if !t.when.is_empty() {
                desc.push_str(&format!("；适用：{}", t.when));
            }
            if !t.not_for.is_empty() {
                desc.push_str(&format!("；不适用：{}", t.not_for));
            }
            if is_low_score(&t.stats) {
                desc.push_str("；低分提醒：均分偏低，慎用，先看 tool.list 有无替代");
            }
            desc.push_str(&format!(
                "；{}；已运行 {} 次{}；执行类。返回：{{exit_code,stdout,stderr}}",
                score_label(&t.stats),
                t.stats.runs as i64,
                if t.outputs.is_empty() {
                    String::new()
                } else {
                    format!("；输出：{}", t.outputs)
                }
            ));
            f.set("description", Json::Str(desc));
            f.set("parameters", params);
            let mut wrap = Json::obj();
            wrap.set("type", Json::Str("function".into()));
            wrap.set("function", f);
            wrap
        })
        .collect()
}

/* ------------------------------ 入库模板 ------------------------------ */

fn template_json() -> Json {
    let mut tpl = Json::obj();
    tpl.set("schema", Json::Str(MANIFEST_SCHEMA.into()));
    tpl.set("name", Json::Str("count_lines".into()));
    tpl.set("title", Json::Str("统计文件行数".into()));
    tpl.set("version", Json::Str("1.0.0".into()));
    tpl.set("category", Json::Str("text".into()));
    tpl.set("description", Json::Str("统计指定文本文件的行数".into()));
    tpl.set("when", Json::Str("需要知道一个文本文件有多少行时".into()));
    tpl.set("not_for", Json::Str("二进制文件、需要按字段统计的任务".into()));
    tpl.set("interpreter", Json::Str("python".into()));
    let mut p = Json::obj();
    p.set("name", Json::Str("path".into()));
    p.set("type", Json::Str("string".into()));
    p.set("required", Json::Bool(true));
    p.set("desc", Json::Str("要统计的文件（相对项目根）".into()));
    tpl.set("params", Json::Arr(vec![p]));
    tpl.set("outputs", Json::Str("stdout 一行 JSON：{\"lines\": 行数}".into()));
    let mut ex = Json::obj();
    let mut ex_args = Json::obj();
    ex_args.set("path", Json::Str("README.md".into()));
    ex.set("args", ex_args);
    ex.set("expect", Json::Str("lines".into()));
    tpl.set("examples", Json::Arr(vec![ex]));
    tpl.set("code", Json::Str("import os,json\nargs=json.loads(os.environ.get('YUHENG_ARGS','{}'))\nprint(json.dumps({'lines': sum(1 for _ in open(args['path'], encoding='utf-8', errors='ignore'))}))".into()));
    tpl.set("stats", Json::obj());
    tpl
}

/* ------------------------------ tool.create ------------------------------ */

fn example_args(v: &Json) -> HashMap<String, String> {
    let mut m: HashMap<String, String> = HashMap::new();
    if let Some(Json::Obj(kv)) = v.get("args") {
        for (k, val) in kv {
            if k.starts_with('_') || k == "reader" {
                continue;
            }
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

/// 按 examples 逐条试跑（不走审批、不计入 stats）：退出码 0 且 stdout/stderr 含 expect 关键字才算通过。
fn validate_examples(root: &Path, tool: &LocalTool, examples: &[Json]) -> Json {
    let mut results: Vec<Json> = Vec::new();
    let mut passed = 0usize;
    let mut failed = 0usize;
    for (i, ex) in examples.iter().enumerate() {
        let a = example_args(ex);
        let expect = ex.get("expect").and_then(|x| x.as_str()).unwrap_or("");
        let mut r = Json::obj();
        r.set("index", Json::Num(i as f64));
        r.set("args", ex.get("args").cloned().unwrap_or_else(Json::obj));
        r.set("expect", Json::Str(expect.to_string()));
        let (ok, matched, exit_code, timed_out, detail) =
            match exec_script(root, tool, &a, VALIDATE_TIMEOUT_SECS) {
                Ok(ex_out) => {
                    let combined = format!("{}\n{}", ex_out.stdout, ex_out.stderr);
                    let matched = !expect.is_empty() && combined.contains(expect);
                    let ok = !ex_out.timed_out && ex_out.exit_code == 0 && matched;
                    let detail = if ex_out.timed_out {
                        format!("超时（>{}s）", VALIDATE_TIMEOUT_SECS)
                    } else if ex_out.exit_code != 0 {
                        format!(
                            "退出码 {}：{}",
                            ex_out.exit_code,
                            clip(ex_out.stderr.trim(), 160).0
                        )
                    } else if !matched {
                        format!(
                            "输出里没找到 expect「{}」；实际输出：{}",
                            expect,
                            clip(ex_out.stdout.trim(), 160).0
                        )
                    } else {
                        "通过".to_string()
                    };
                    (ok, matched, ex_out.exit_code, ex_out.timed_out, detail)
                }
                Err(e) => (false, false, -1, false, format!("启动失败：{}", e.message)),
            };
        r.set("ok", Json::Bool(ok));
        r.set("matched", Json::Bool(matched));
        r.set("exit_code", Json::Num(exit_code as f64));
        r.set("timed_out", Json::Bool(timed_out));
        r.set("detail", Json::Str(detail));
        results.push(r);
        if ok {
            passed += 1;
        } else {
            failed += 1;
        }
    }
    let mut out = Json::obj();
    out.set("ran_at", Json::Num(now_ts()));
    out.set("total", Json::Num((passed + failed) as f64));
    out.set("passed", Json::Num(passed as f64));
    out.set("failed", Json::Num(failed as f64));
    out.set("ok", Json::Bool(failed == 0 && passed > 0));
    out.set("timeout_secs", Json::Num(VALIDATE_TIMEOUT_SECS as f64));
    out.set("results", Json::Arr(results));
    out
}

/// `tool.create --name <name> --rollback=1|prev|<ts>`：回滚到历史版本（当前状态先归档，可再次回滚撤回）。
fn tool_rollback(root: &Path, args: &HashMap<String, String>, rb_raw: &str) -> Result<Json, ToolError> {
    let raw_name = arg(args, "name")
        .ok_or_else(|| terr("bad_args", "回滚需要 name（如 local.count_logs；或 tool.list 看已入库工具）"))?;
    let name = normalize_name(raw_name).map_err(|e| terr("bad_args", e))?;
    let hist = list_history(root, &name);
    if hist.is_empty() {
        return Err(terr(
            "not_found",
            format!(
                "local.{} 没有可回滚的历史版本（{} 为空）；历史只在同名重新 tool.create 时自动归档",
                name,
                history_root_rel(&name)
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
    let (archived, script_bytes) = read_history_entry(root, &name, &chosen)?;
    let archived_script_rel = archived
        .get("script")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| terr("io", format!("历史版本 {} 的清单缺少 script 字段", chosen)))?
        .to_string();
    let cur_raw = read_raw(root, &name);
    let cur_rev = cur_raw.as_ref().map(revision_of).unwrap_or(0.0);
    let cur_script_rel = cur_raw
        .as_ref()
        .and_then(|o| o.get("script"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    // 先归档当前状态，再恢复归档版本；最后把用掉的历史目录移除（这样再 rollback=1 就是撤回本次回滚）
    if cur_raw.is_some() {
        archive_current(root, &name)?;
    }
    let sp = safe_new_path(root, &archived_script_rel)?;
    if let Some(parent) = sp.parent() {
        fs::create_dir_all(parent).map_err(|e| terr("io", format!("建目录失败：{}", e)))?;
    }
    fs::write(&sp, &script_bytes).map_err(|e| terr("io", format!("恢复脚本失败：{}", e)))?;
    if !cur_script_rel.is_empty() && cur_script_rel != archived_script_rel {
        if let Ok(old_sp) = safe_new_path(root, &cur_script_rel) {
            let _ = fs::remove_file(old_sp);
        }
    }
    let mut restored = archived;
    restored.set("revision", Json::Num(cur_rev + 1.0));
    restored.set("updated_at", Json::Num(now_ts()));
    restored.set("rolled_back_from", Json::Str(chosen.clone()));
    restored.set("rolled_back_at", Json::Num(now_ts()));
    write_raw(root, &name, &restored)?;
    let _ = fs::remove_dir_all(root.join(history_root_rel(&name)).join(&chosen));

    let validation = restored.get("validation").cloned().unwrap_or(Json::Null);
    let history_count = list_history(root, &name).len();
    let revision = revision_of(&restored);
    crate::audit::log(
        root,
        "tool.rollback",
        &[
            ("tool", Json::Str("tool.rollback".into())),
            ("name", Json::Str(format!("local.{}", name))),
            ("restored_from", Json::Str(chosen.clone())),
            ("revision", Json::Num(revision)),
            ("ok", Json::Bool(true)),
        ],
    );

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("rolled_back", Json::Bool(true));
    out.set("name", Json::Str(format!("local.{}", name)));
    out.set("restored_from", Json::Str(chosen));
    out.set("revision", Json::Num(revision));
    out.set("script", Json::Str(archived_script_rel));
    out.set("manifest", Json::Str(manifest_rel(&name)));
    out.set("validation", validation);
    out.set("history_count", Json::Num(history_count as f64));
    out.set(
        "note",
        Json::Str(format!(
            "已回滚 local.{} 到历史版本（revision {}）；回滚前的状态已归档，再执行 tool.create name={} rollback=1 可撤回本次回滚。",
            name, revision as i64, name
        )),
    );
    Ok(out)
}

/// `tool.create`：模型自己写一个小脚本并登记成 `local.<name>`（写类，走审批）。
/// 按入库标准强校验：description / when / not_for / outputs / params / examples 缺一不可。
/// 写入后自动跑 examples 验收；同名再建先归档旧版本；传 rollback 时改走回滚。
pub fn tool_create(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    if let Some(rb) = arg(args, "rollback") {
        return tool_rollback(root, args, rb);
    }
    let raw_name = arg(args, "name").ok_or_else(|| terr("bad_args", "缺少 name"))?;
    let name = normalize_name(raw_name).map_err(|e| terr("bad_args", format!("{}；模板见 tool.list --template=1", e)))?;
    let need = |key: &str| -> Result<String, ToolError> {
        let v = arg(args, key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                terr(
                    "bad_args",
                    format!(
                        "缺少 {}（入库标准必填：description / when / not_for / outputs / examples）；先看模板：tool.list --template=1",
                        key
                    ),
                )
            })?;
        Ok(v.to_string())
    };
    let description = need("description")?.chars().take(300).collect::<String>();
    let when = need("when")?.chars().take(200).collect::<String>();
    let not_for = need("not_for")?.chars().take(200).collect::<String>();
    let outputs = need("outputs")?.chars().take(200).collect::<String>();
    let examples = parse_examples(&need("examples")?).map_err(|e| terr("bad_args", e))?;
    let params = parse_params(arg(args, "params").unwrap_or("[]")).map_err(|e| terr("bad_args", e))?;
    let interpreter = normalize_interpreter(arg(args, "interpreter").unwrap_or(""))
        .map_err(|e| terr("bad_args", e))?;
    let version = check_semver(arg(args, "version").unwrap_or("1.0.0"))
        .map_err(|e| terr("bad_args", e))?;
    let title = arg(args, "title")
        .map(|s| s.trim().chars().take(80).collect::<String>())
        .unwrap_or_else(|| name.clone());
    let category = arg(args, "category")
        .map(|s| s.trim().chars().take(24).collect::<String>())
        .unwrap_or_else(|| "general".into());
    let code = need("code")?;
    if code.trim().is_empty() {
        return Err(terr("bad_args", "code 不能为空"));
    }

    let dir = root.join(tools_dir_rel());
    fs::create_dir_all(&dir).map_err(|e| terr("io", format!("建目录失败：{}", e)))?;

    // 同名再建：先归档旧清单+旧脚本，保留历史统计/评分/首次创建时间
    let old = read_raw(root, &name);
    let archived = if old.is_some() {
        archive_current(root, &name)?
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
    let stats = old
        .as_ref()
        .and_then(|o| o.get("stats"))
        .cloned()
        .unwrap_or_else(Json::obj);
    let feedback = old
        .as_ref()
        .and_then(|o| o.get("feedback"))
        .cloned()
        .unwrap_or(Json::Arr(Vec::new()));

    let script_rel = format!("{}/{}.{}", tools_dir_rel(), name, ext_of(interpreter));
    let script_path = safe_new_path(root, &script_rel)?;
    fs::write(&script_path, code.as_bytes())
        .map_err(|e| terr("io", format!("写脚本失败 {}：{}", script_rel, e)))?;

    let mut manifest = Json::obj();
    manifest.set("schema", Json::Str(MANIFEST_SCHEMA.into()));
    manifest.set("name", Json::Str(name.clone()));
    manifest.set("title", Json::Str(title));
    manifest.set("version", Json::Str(version));
    manifest.set("category", Json::Str(category));
    manifest.set("description", Json::Str(description));
    manifest.set("when", Json::Str(when));
    manifest.set("not_for", Json::Str(not_for));
    manifest.set("interpreter", Json::Str(interpreter.into()));
    manifest.set("script", Json::Str(script_rel.clone()));
    manifest.set(
        "params",
        Json::Arr(
            params
                .iter()
                .map(|p| {
                    let mut o = Json::obj();
                    o.set("name", Json::Str(p.name.clone()));
                    o.set("type", Json::Str(p.ty.clone()));
                    o.set("required", Json::Bool(p.required));
                    o.set("desc", Json::Str(p.desc.clone()));
                    o
                })
                .collect(),
        ),
    );
    manifest.set("outputs", Json::Str(outputs));
    manifest.set("examples", Json::Arr(examples.clone()));
    manifest.set("author", Json::Str("model".into()));
    manifest.set("revision", Json::Num(revision));
    manifest.set("created_at", Json::Num(created_at));
    manifest.set("updated_at", Json::Num(now_ts()));
    manifest.set("stats", stats);
    manifest.set("feedback", feedback);
    write_raw(root, &name, &manifest)?;

    // 自动验收：按 examples 逐条试跑（不计入 stats），结果写回清单
    let tool_now = parse_manifest(&manifest)
        .ok_or_else(|| terr("io", "内部错误：刚写入的工具清单无法解析".to_string()))?;
    let validation = validate_examples(root, &tool_now, &examples);
    let validated = validation.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
    manifest.set("validation", validation.clone());
    write_raw(root, &name, &manifest)?;
    let history_count = list_history(root, &name).len();

    crate::audit::log(
        root,
        "tool.create",
        &[
            ("tool", Json::Str("tool.create".into())),
            ("name", Json::Str(format!("local.{}", name))),
            ("interpreter", Json::Str(interpreter.into())),
            ("script", Json::Str(script_rel.clone())),
            ("revision", Json::Num(revision)),
            ("validated", Json::Bool(validated)),
            ("ok", Json::Bool(true)),
        ],
    );

    let passed = validation.get("passed").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
    let total = validation.get("total").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
    let note = if validated {
        format!(
            "入库成功且自动验收通过（{}/{} 条示例）：下一轮起出现在工具表（local_<name>），首次调用是执行类会先请求批准；同名再建会归档旧版本，可用 tool.create name={} rollback=1 回滚。用完后请用 tool.rate 打分并写 good/bad/not_for。",
            passed, total, name
        )
    } else {
        format!(
            "已入库（revision {}）但自动验收未全部通过（{}/{} 条）：看 validation.results 的 detail 修正 code 或 examples 后重新 tool.create；旧版本已归档，可用 tool.create name={} rollback=1 回滚。",
            revision as i64, passed, total, name
        )
    };

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("name", Json::Str(format!("local.{}", name)));
    out.set("tool_name", Json::Str(format!("local_{}", name)));
    out.set("description", Json::Str(manifest.get("description").and_then(|x| x.as_str()).unwrap_or("").into()));
    out.set("interpreter", Json::Str(interpreter.into()));
    out.set(
        "params",
        Json::Arr(params.iter().map(|p| Json::Str(p.name.clone())).collect()),
    );
    out.set("script", Json::Str(script_rel));
    out.set("manifest", Json::Str(manifest_rel(&name)));
    out.set("examples", Json::Num(examples.len() as f64));
    out.set("revision", Json::Num(revision));
    out.set("archived", match archived {
        Some(ts) => Json::Str(ts),
        None => Json::Null,
    });
    out.set("history_count", Json::Num(history_count as f64));
    out.set("validated", Json::Bool(validated));
    out.set("validation", validation);
    out.set("note", Json::Str(note));
    Ok(out)
}

/* ------------------------------ tool.list / tool.rate ------------------------------ */

/// `tool.list`：列出已入库的自制工具（含均分/运行统计/适用与不适用）；`template=1` 返回入库标准与模板。
pub fn tool_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let want_template = matches!(
        args.get("template").map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes")
    );
    let mut out = Json::obj();
    if want_template {
        out.set("schema", Json::Str(MANIFEST_SCHEMA.into()));
        out.set(
            "standard",
            Json::Arr(TOOL_STANDARD.iter().map(|s| Json::Str((*s).into())).collect()),
        );
        out.set("template", template_json());
        out.set("doc", Json::Str(DOC_PATH.into()));
        out.set(
            "note",
            Json::Str("照着 template 的字段填，缺 description/when/not_for/outputs/examples 会被 tool.create 拒绝。".into()),
        );
        return Ok(out);
    }
    let tools = list(root);
    let rows: Vec<Json> = tools
        .iter()
        .map(|t| {
            let mut o = Json::obj();
            o.set("name", Json::Str(format!("local.{}", t.name)));
            o.set("title", Json::Str(t.title.clone()));
            o.set("version", Json::Str(t.version.clone()));
            o.set("category", Json::Str(t.category.clone()));
            o.set("description", Json::Str(t.description.clone()));
            o.set("when", Json::Str(t.when.clone()));
            o.set("not_for", Json::Str(t.not_for.clone()));
            o.set("outputs", Json::Str(t.outputs.clone()));
            o.set("examples", Json::Arr(t.examples.clone()));
            o.set("interpreter", Json::Str(t.interpreter.clone()));
            o.set(
                "params",
                Json::Arr(
                    t.params
                        .iter()
                        .map(|p| {
                            let mut x = Json::obj();
                            x.set("name", Json::Str(p.name.clone()));
                            x.set("type", Json::Str(p.ty.clone()));
                            x.set("required", Json::Bool(p.required));
                            x.set("desc", Json::Str(p.desc.clone()));
                            x
                        })
                        .collect(),
                ),
            );
            o.set(
                "avg_score",
                match t.stats.avg_score {
                    Some(a) => Json::Num(a),
                    None => Json::Null,
                },
            );
            o.set("score_count", Json::Num(t.stats.score_count));
            o.set("runs", Json::Num(t.stats.runs));
            o.set("ok", Json::Num(t.stats.ok));
            o.set("fail", Json::Num(t.stats.fail));
            o.set("last_used", Json::Num(t.stats.last_used));
            o.set("script", Json::Str(t.script.clone()));
            o.set("revision", Json::Num(t.revision));
            o.set(
                "validation",
                t.validation.clone().unwrap_or(Json::Null),
            );
            o.set("history_count", Json::Num(list_history(root, &t.name).len() as f64));
            let low = is_low_score(&t.stats);
            o.set("low_score", Json::Bool(low));
            if let Some(w) = low_score_warning(&t.stats) {
                o.set("warning", Json::Str(w));
            }
            o
        })
        .collect();
    let n = rows.len();
    out.set("count", Json::Num(n as f64));
    out.set("tools", Json::Arr(rows));
    out.set("doc", Json::Str(DOC_PATH.into()));
    out.set(
        "note",
        Json::Str("均分 = 所有评分（1–5）的算术平均；运行次数/成败在执行 local.<name> 时自动累计；revision 为当前版本号，history_count 为可回滚的历史版本数（tool.create name=<name> rollback=1 回滚）；均分 <2.5 且评价 ≥2 次会标 low_score 与 warning（慎用）。".into()),
    );
    Ok(out)
}

/// `tool.rate`：记录好不好用、哪里不适用（1–5 分，更新工具自己的均分与统计；不动项目文件）。
pub fn tool_rate(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let raw_name = arg(args, "name").ok_or_else(|| terr("bad_args", "缺少 name（如 local.count_logs）"))?;
    let short = raw_name
        .trim()
        .strip_prefix("local.")
        .or_else(|| raw_name.trim().strip_prefix("local_"))
        .unwrap_or(raw_name.trim())
        .to_ascii_lowercase();
    let tool = list(root)
        .into_iter()
        .find(|t| t.name == short)
        .ok_or_else(|| {
            terr(
                "not_found",
                format!("没有这个自制工具：{}（先用 tool.list 看已入库工具）", raw_name),
            )
        })?;
    let score_raw = arg(args, "score").ok_or_else(|| terr("bad_args", "缺少 score（1–5 的整数）"))?;
    let score: f64 = score_raw
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 1.0 && *v <= 5.0)
        .ok_or_else(|| terr("bad_args", format!("score 需为 1–5 的数字，当前「{}」", score_raw)))?;
    let good = arg(args, "good").unwrap_or("").trim().chars().take(200).collect::<String>();
    let bad = arg(args, "bad").unwrap_or("").trim().chars().take(200).collect::<String>();
    let not_for = arg(args, "not_for").unwrap_or("").trim().chars().take(200).collect::<String>();
    let task = arg(args, "task").unwrap_or("").trim().chars().take(200).collect::<String>();

    let mut raw = read_raw(root, &short)
        .ok_or_else(|| terr("io", format!("读不到 {} 的清单", tool.name)))?;
    let old_stats = raw.get("stats").cloned().unwrap_or_else(Json::obj);
    let mut sum = old_stats.get("score_sum").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let mut cnt = old_stats.get("score_count").and_then(|x| x.as_f64()).unwrap_or(0.0);
    sum += score;
    cnt += 1.0;
    let avg = round2(sum / cnt);

    let mut stats = old_stats.clone();
    stats.set("score_sum", Json::Num(round2(sum)));
    stats.set("score_count", Json::Num(cnt));
    stats.set("avg_score", Json::Num(avg));
    if stats.get("runs").is_none() {
        stats.set("runs", Json::Num(0.0));
        stats.set("ok", Json::Num(0.0));
        stats.set("fail", Json::Num(0.0));
        stats.set("last_used", Json::Num(0.0));
    }
    raw.set("stats", stats);

    let mut fb = raw
        .get("feedback")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut entry = Json::obj();
    entry.set("ts", Json::Num(now_ts()));
    entry.set("score", Json::Num(score));
    entry.set("good", Json::Str(good.clone()));
    entry.set("bad", Json::Str(bad.clone()));
    entry.set("not_for", Json::Str(not_for.clone()));
    entry.set("task", Json::Str(task));
    fb.push(entry.clone());
    if fb.len() > FEEDBACK_KEEP {
        let cut = fb.len() - FEEDBACK_KEEP;
        fb.drain(0..cut);
    }
    raw.set("feedback", Json::Arr(fb));
    raw.set("updated_at", Json::Num(now_ts()));
    write_raw(root, &short, &raw)?;

    let st = stats_of(&raw);
    crate::audit::log(
        root,
        "tool.rate",
        &[
            ("tool", Json::Str("tool.rate".into())),
            ("name", Json::Str(format!("local.{}", short))),
            ("score", Json::Num(score)),
            ("avg_score", Json::Num(avg)),
            ("ok", Json::Bool(true)),
        ],
    );

    let mut out = Json::obj();
    out.set("ok", Json::Bool(true));
    out.set("name", Json::Str(format!("local.{}", short)));
    out.set("score", Json::Num(score));
    out.set("avg_score", Json::Num(avg));
    out.set("score_count", Json::Num(cnt));
    out.set("runs", Json::Num(st.runs));
    out.set("ok_runs", Json::Num(st.ok));
    out.set("fail_runs", Json::Num(st.fail));
    out.set("feedback", entry);
    let mut note = format!(
        "已记录：{} 当前均分 {:.2}/5（{} 次评价）；均分按所有评分算术平均计算。",
        tool.name, avg, cnt as i64
    );
    if let Some(w) = low_score_warning(&st) {
        note.push(' ');
        note.push_str(&w);
        out.set("warning", Json::Str(w));
    }
    out.set("note", Json::Str(note));
    Ok(out)
}

/* ------------------------------ 执行 local.<name> ------------------------------ */

fn record_outcome(root: &Path, short: &str, ok: bool) {
    if let Some(mut raw) = read_raw(root, short) {
        let mut st = raw.get("stats").cloned().unwrap_or_else(Json::obj);
        for k in ["runs", "ok", "fail"] {
            if st.get(k).is_none() {
                st.set(k, Json::Num(0.0));
            }
        }
        st.set("runs", Json::Num(st.get("runs").and_then(|x| x.as_f64()).unwrap_or(0.0) + 1.0));
        let key = if ok { "ok" } else { "fail" };
        st.set(key, Json::Num(st.get(key).and_then(|x| x.as_f64()).unwrap_or(0.0) + 1.0));
        st.set("last_used", Json::Num(now_ts()));
        raw.set("stats", st);
        raw.set("updated_at", Json::Num(now_ts()));
        let _ = write_raw(root, short, &raw);
    }
}

struct ExecOut {
    exit_code: i64,
    timed_out: bool,
    stdout: String,
    stderr: String,
    truncated: bool,
}

/// 底层执行：按清单里的 interpreter/script 起子进程，限时强杀并截断输出（不记 stats）。
fn exec_script(
    root: &Path,
    tool: &LocalTool,
    args: &HashMap<String, String>,
    timeout_secs: u64,
) -> Result<ExecOut, ToolError> {
    let script_path = root.join(&tool.script);
    if !script_path.is_file() {
        return Err(terr("env_missing", format!("脚本文件不存在：{}", tool.script)));
    }
    // 真实参数（去掉内核注入的 _session / _approval_* 等）
    let mut pairs: Vec<(String, String)> = args
        .iter()
        .filter(|(k, _)| !k.starts_with('_') && k.as_str() != "reader")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut arg_json = Json::obj();
    for (k, v) in &pairs {
        arg_json.set(k, Json::Str(v.clone()));
    }
    let args_env = arg_json.to_compact();

    let mut cmd = match tool.interpreter.as_str() {
        "python" => Command::new(if cfg!(windows) { "python" } else { "python3" }),
        "node" => Command::new("node"),
        "cmd" => {
            let mut c = Command::new("cmd");
            c.arg("/C");
            c
        }
        _ => {
            let mut c = Command::new(if cfg!(windows) { "powershell" } else { "pwsh" });
            c.arg("-NoProfile");
            c.arg("-ExecutionPolicy").arg("Bypass");
            c.arg("-File");
            c
        }
    };
    cmd.arg(&script_path);
    for (k, v) in &pairs {
        cmd.arg(format!("--{}", k)).arg(v);
    }
    cmd.current_dir(root)
        .env("YUHENG_ARGS", &args_env)
        .env("YUHENG_TOOL", format!("local.{}", tool.name))
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| terr("exec", format!("启动 {:?} 失败：{}", tool.interpreter, e)))?;
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    timed_out = true;
                    break child.wait().map_err(|e| terr("exec", format!("等待脚本失败：{}", e)))?;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(terr("exec", format!("等待脚本失败：{}", e))),
        }
    };
    let output = child
        .wait_with_output()
        .map_err(|e| terr("exec", format!("读取脚本输出失败：{}", e)))?;
    let (stdout, t1) = clip(&String::from_utf8_lossy(&output.stdout), OUT_LIMIT);
    let (stderr, t2) = clip(&String::from_utf8_lossy(&output.stderr), OUT_LIMIT);
    Ok(ExecOut {
        exit_code: status.code().unwrap_or(-1) as i64,
        timed_out,
        stdout,
        stderr,
        truncated: t1 || t2,
    })
}

/// 执行已登记的 `local.<name>`（主循环里已先过审批链）。
pub fn run(root: &Path, name: &str, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let tool = find(root, name)
        .ok_or_else(|| terr("not_found", format!("没有这个自制工具：{}（用 tool.create 先创建）", name)))?;
    let ex = exec_script(root, &tool, args, RUN_TIMEOUT_SECS)?;
    let success = !ex.timed_out && ex.exit_code == 0;
    record_outcome(root, &tool.name, success);

    let mut o = Json::obj();
    o.set("tool", Json::Str(format!("local.{}", tool.name)));
    o.set("exit_code", Json::Num(ex.exit_code as f64));
    o.set("timed_out", Json::Bool(ex.timed_out));
    o.set("stdout", Json::Str(ex.stdout));
    o.set("stderr", Json::Str(ex.stderr));
    o.set("truncated", Json::Bool(ex.truncated));
    if ex.timed_out {
        o.set(
            "note",
            Json::Str(format!("脚本超过 {}s 被终止；请缩小任务或优化脚本", RUN_TIMEOUT_SECS)),
        );
    } else if ex.exit_code != 0 {
        o.set(
            "note",
            Json::Str("脚本退出码非 0：看 stderr 修参数或改脚本（重新 tool.create 覆盖同名即可）".into()),
        );
    }
    if let Some(w) = low_score_warning(&tool.stats) {
        o.set("warning", Json::Str(w));
    }
    o.set("avg_score", match tool.stats.avg_score {
        Some(a) => Json::Num(a),
        None => Json::Null,
    });
    Ok(o)
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-localtool-{}-{}-{}",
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

    /// 符合入库标准的一套创建参数（cmd 解释器，便于测试）。
    fn good_tool_args() -> HashMap<String, String> {
        amap(&[
            ("name", "local.echo_args"),
            ("title", "回显参数"),
            ("description", "回显收到的参数，用于自测"),
            ("when", "需要确认参数 JSON 是否传对时"),
            ("not_for", "处理真实业务数据、需要联网的任务"),
            ("outputs", "stdout 打印 got:<YUHENG_ARGS>"),
            ("interpreter", "cmd"),
            ("params", r#"[{"name":"path","type":"string","required":true,"desc":"要处理的文件"},{"name":"pattern","type":"string","required":false,"desc":"匹配模式"}]"#),
            ("examples", r#"[{"args":{"path":"a.txt"},"expect":"got:"}]"#),
            ("code", "@echo off\r\necho got:%YUHENG_ARGS%\r\necho tol:%YUHENG_TOOL%\r\nexit /b 0\r\n"),
            ("version", "1.2.0"),
            ("category", "text"),
        ])
    }

    #[test]
    fn names_and_interpreters_are_normalized() {
        assert_eq!(normalize_name("local.Count_Logs").unwrap(), "count_logs");
        assert_eq!(normalize_name("local-count").unwrap(), "local_count");
        assert_eq!(normalize_name("local.my-tool").unwrap(), "my_tool");
        assert!(normalize_name("1abc").is_err());
        assert!(normalize_name("a/b").is_err());
        assert!(normalize_name("").is_err());
        assert_eq!(normalize_interpreter("python3").unwrap(), "python");
        assert_eq!(normalize_interpreter("PS1").unwrap(), "powershell");
        assert!(normalize_interpreter("ruby").is_err());
        assert!(check_semver("1.2.3").is_ok());
        assert!(check_semver("v1.2").is_err());
    }

    #[test]
    fn create_registers_tool_and_exposes_schema() {
        let root = tmp_root("create");
        let out = tool_create(&root, &good_tool_args()).unwrap();
        assert_eq!(out.get("name").and_then(|x| x.as_str()), Some("local.echo_args"));
        assert_eq!(
            out.get("tool_name").and_then(|x| x.as_str()),
            Some("local_echo_args")
        );
        assert!(root.join(".yuheng/tools/echo_args.cmd").is_file());
        assert!(root.join(".yuheng/tools/echo_args.json").is_file());
        assert!(exists(&root, "local.echo_args"));
        assert!(exists(&root, "local_echo_args"));
        assert!(!exists(&root, "local.not_here"));

        let schema = schema_items(&root);
        assert_eq!(schema.len(), 1);
        let f = schema[0].get("function").unwrap();
        assert_eq!(f.get("name").and_then(|x| x.as_str()), Some("local_echo_args"));
        let desc = f.get("description").and_then(|x| x.as_str()).unwrap_or("");
        assert!(desc.contains("适用："), "desc={}", desc);
        assert!(desc.contains("不适用："), "desc={}", desc);
        assert!(desc.contains("暂无评分"), "desc={}", desc);
        let props = f
            .get("parameters")
            .and_then(|p| p.get("properties"))
            .unwrap();
        assert!(props.get("path").is_some());
        assert!(props.get("pattern").is_some());
        let req = f
            .get("parameters")
            .and_then(|p| p.get("required"))
            .and_then(|x| x.as_arr())
            .unwrap();
        assert_eq!(req.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_enforces_entry_standard() {
        let root = tmp_root("std");
        for missing in ["description", "when", "not_for", "outputs", "examples", "code"] {
            let mut a = good_tool_args();
            a.remove(missing);
            let e = tool_create(&root, &a).unwrap_err();
            assert!(e.message.contains(missing), "缺 {} 应报错，得到：{}", missing, e.message);
        }
        // params 必须带 desc
        let mut a = good_tool_args();
        a.insert("params".into(), r#"[{"name":"path","type":"string"}]"#.into());
        assert!(tool_create(&root, &a).unwrap_err().message.contains("desc"));
        // examples 至少 1 条且有 expect
        let mut a = good_tool_args();
        a.insert("examples".into(), "[]".into());
        assert!(tool_create(&root, &a).unwrap_err().message.contains("至少"));
        let mut a = good_tool_args();
        a.insert("examples".into(), r#"[{"args":{}}]"#.into());
        assert!(tool_create(&root, &a).unwrap_err().message.contains("expect"));
        // 非法名字 / 越界没有落盘
        let mut a = good_tool_args();
        a.insert("name".into(), "../evil".into());
        assert!(tool_create(&root, &a).is_err());
        assert!(!root.parent().unwrap().join("evil.cmd").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn run_executes_and_counts_stats() {
        if !cfg!(windows) {
            return;
        }
        let root = tmp_root("run");
        tool_create(&root, &good_tool_args()).unwrap();
        let out = run(&root, "local_echo_args", &amap(&[("path", "a.txt"), ("_session", "s1")])).unwrap();
        assert_eq!(out.get("exit_code").and_then(|x| x.as_f64()), Some(0.0));
        let stdout = out.get("stdout").and_then(|x| x.as_str()).unwrap_or("");
        assert!(stdout.contains(r#"got:{"path":"a.txt"}"#), "stdout={}", stdout);
        assert!(stdout.contains("tol:local.echo_args"), "stdout={}", stdout);
        assert_eq!(out.get("timed_out").and_then(|x| x.as_bool()), Some(false));

        // 运行统计自动累计：runs=1 ok=1 fail=0
        let listed = tool_list(&root, &amap(&[])).unwrap();
        let row = &listed.get("tools").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(row.get("runs").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(row.get("ok").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(row.get("fail").and_then(|x| x.as_f64()), Some(0.0));
        assert!(row.get("avg_score").map(|x| x.is_null()).unwrap_or(false));

        // 失败脚本计入 fail：再造一个退出码 1 的
        let mut bad = good_tool_args();
        bad.insert("name".into(), "failing".into());
        bad.insert("code".into(), "@echo off\r\nexit /b 1\r\n".into());
        tool_create(&root, &bad).unwrap();
        let r = run(&root, "local.failing", &amap(&[])).unwrap();
        assert_eq!(r.get("exit_code").and_then(|x| x.as_f64()), Some(1.0));
        let listed_fail = tool_list(&root, &amap(&[])).unwrap();
        let row = &listed_fail.get("tools").and_then(|x| x.as_arr()).unwrap()[1];
        assert_eq!(row.get("fail").and_then(|x| x.as_f64()), Some(1.0));

        // 未登记的名字明确报错
        let err = run(&root, "local_missing", &amap(&[])).unwrap_err();
        assert_eq!(err.code, "not_found");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rate_records_feedback_and_averages_scores() {
        let root = tmp_root("rate");
        tool_create(&root, &good_tool_args()).unwrap();
        let r1 = tool_rate(
            &root,
            &amap(&[
                ("name", "local.echo_args"),
                ("score", "5"),
                ("good", "参数回显清楚"),
                ("bad", ""),
                ("not_for", "大文件统计"),
                ("task", "回显测试"),
            ]),
        )
        .unwrap();
        assert_eq!(r1.get("avg_score").and_then(|x| x.as_f64()), Some(5.0));
        assert_eq!(r1.get("score_count").and_then(|x| x.as_f64()), Some(1.0));
        let r2 = tool_rate(
            &root,
            &amap(&[
                ("name", "local_echo_args"),
                ("score", "3"),
                ("good", "快"),
                ("bad", "不支持中文路径"),
            ]),
        )
        .unwrap();
        // 均分 = (5+3)/2 = 4
        assert_eq!(r2.get("avg_score").and_then(|x| x.as_f64()), Some(4.0));
        assert_eq!(r2.get("score_count").and_then(|x| x.as_f64()), Some(2.0));

        // tool_list 能看到均分与评分次数；反馈原文保存在清单
        let listed = tool_list(&root, &amap(&[])).unwrap();
        let row = &listed.get("tools").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(row.get("avg_score").and_then(|x| x.as_f64()), Some(4.0));
        assert_eq!(row.get("score_count").and_then(|x| x.as_f64()), Some(2.0));
        let raw = read_raw(&root, "echo_args").unwrap();
        let fb = raw.get("feedback").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(fb.len(), 2);
        assert_eq!(fb[0].get("good").and_then(|x| x.as_str()), Some("参数回显清楚"));
        assert_eq!(fb[0].get("not_for").and_then(|x| x.as_str()), Some("大文件统计"));
        assert_eq!(fb[1].get("bad").and_then(|x| x.as_str()), Some("不支持中文路径"));

        // 重新入库同名：保留既有评分与统计
        tool_create(&root, &good_tool_args()).unwrap();
        let listed_again = tool_list(&root, &amap(&[])).unwrap();
        let row = &listed_again.get("tools").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(row.get("avg_score").and_then(|x| x.as_f64()), Some(4.0));
        assert_eq!(row.get("score_count").and_then(|x| x.as_f64()), Some(2.0));

        // 非法分数 / 未知工具报错
        assert!(tool_rate(&root, &amap(&[("name", "local.echo_args"), ("score", "9")])).is_err());
        assert!(tool_rate(&root, &amap(&[("name", "local.nope"), ("score", "3")])).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn list_template_returns_standard_and_skeleton() {
        let root = tmp_root("tpl");
        let out = tool_list(&root, &amap(&[("template", "1")])).unwrap();
        assert_eq!(out.get("schema").and_then(|x| x.as_str()), Some(MANIFEST_SCHEMA));
        let std = out.get("standard").and_then(|x| x.as_arr()).unwrap();
        assert!(std.len() >= 7);
        let tpl = out.get("template").unwrap();
        for k in ["name", "description", "when", "not_for", "outputs", "params", "examples", "code"] {
            assert!(tpl.get(k).is_some(), "模板缺字段 {}", k);
        }
        assert_eq!(out.get("doc").and_then(|x| x.as_str()), Some(DOC_PATH));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_auto_validates_examples_and_archives_old_revision() {
        if !cfg!(windows) {
            return;
        }
        let root = tmp_root("validate");
        let out = tool_create(&root, &good_tool_args()).unwrap();
        assert_eq!(out.get("revision").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(out.get("history_count").and_then(|x| x.as_f64()), Some(0.0));
        assert_eq!(out.get("validated").and_then(|x| x.as_bool()), Some(true));
        let val = out.get("validation").unwrap();
        assert_eq!(val.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(val.get("total").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(val.get("passed").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(val.get("failed").and_then(|x| x.as_f64()), Some(0.0));
        let r0 = &val.get("results").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(r0.get("matched").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(r0.get("exit_code").and_then(|x| x.as_f64()), Some(0.0));
        // 验收不计入运行统计；清单落盘 revision / validation
        let raw = read_raw(&root, "echo_args").unwrap();
        assert_eq!(raw.get("revision").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(
            raw.get("validation").and_then(|v| v.get("ok")).and_then(|x| x.as_bool()),
            Some(true)
        );
        assert!(raw.get("stats").and_then(|s| s.get("runs")).is_none());

        // 同名再建：旧版本归档（清单+脚本），revision 递增
        let mut v2 = good_tool_args();
        v2.insert(
            "code".into(),
            "@echo off\r\necho v2-got:%YUHENG_ARGS%\r\nexit /b 0\r\n".into(),
        );
        v2.insert(
            "examples".into(),
            r#"[{"args":{"path":"b.txt"},"expect":"v2-got:"}]"#.into(),
        );
        let out2 = tool_create(&root, &v2).unwrap();
        assert_eq!(out2.get("revision").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(out2.get("history_count").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(out2.get("validated").and_then(|x| x.as_bool()), Some(true));
        let ts = out2
            .get("archived")
            .and_then(|x| x.as_str())
            .expect("应返回归档时间戳")
            .to_string();
        let hist_dir = root.join(".yuheng/tools/.history/echo_args").join(&ts);
        assert!(hist_dir.join("manifest.json").is_file(), "历史目录缺清单");
        let hist_scripts: Vec<_> = fs::read_dir(&hist_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("script."))
            .collect();
        assert_eq!(hist_scripts.len(), 1, "历史目录缺脚本");

        // tool.list 带 revision / validation / history_count / low_score
        let listed = tool_list(&root, &amap(&[])).unwrap();
        let row = &listed.get("tools").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(row.get("revision").and_then(|x| x.as_f64()), Some(2.0));
        assert_eq!(row.get("history_count").and_then(|x| x.as_f64()), Some(1.0));
        assert_eq!(
            row.get("validation").and_then(|v| v.get("ok")).and_then(|x| x.as_bool()),
            Some(true)
        );
        assert_eq!(row.get("low_score").and_then(|x| x.as_bool()), Some(false));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_reports_failed_validation_and_rollback_restores_previous() {
        if !cfg!(windows) {
            return;
        }
        let root = tmp_root("rollback");
        let out1 = tool_create(&root, &good_tool_args()).unwrap();
        assert_eq!(out1.get("validated").and_then(|x| x.as_bool()), Some(true));

        // v2：脚本输出与 expect 不匹配 → 自动验收失败，但入库仍成功且返回里明确指出
        let mut bad = good_tool_args();
        bad.insert(
            "code".into(),
            "@echo off\r\necho hello-v2\r\nexit /b 0\r\n".into(),
        );
        let out2 = tool_create(&root, &bad).unwrap();
        assert_eq!(out2.get("validated").and_then(|x| x.as_bool()), Some(false));
        let val2 = out2.get("validation").unwrap();
        assert_eq!(val2.get("ok").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(val2.get("failed").and_then(|x| x.as_f64()), Some(1.0));
        let r0 = &val2.get("results").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(r0.get("matched").and_then(|x| x.as_bool()), Some(false));
        assert_eq!(r0.get("ok").and_then(|x| x.as_bool()), Some(false));
        assert!(r0
            .get("detail")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("expect"));
        assert!(out2
            .get("note")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("验收"));

        // rollback=1 恢复 v1（got: 输出），回滚前状态也归档
        let rb = tool_create(
            &root,
            &amap(&[("name", "local.echo_args"), ("rollback", "1")]),
        )
        .unwrap();
        assert_eq!(rb.get("rolled_back").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(rb.get("revision").and_then(|x| x.as_f64()), Some(3.0));
        let run_out = run(&root, "local.echo_args", &amap(&[("path", "a.txt")])).unwrap();
        assert!(run_out
            .get("stdout")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("got:"));

        // 再 rollback=prev 撤回本次回滚 → 回到 v2（hello-v2）
        let rb2 = tool_create(
            &root,
            &amap(&[("name", "echo_args"), ("rollback", "prev")]),
        )
        .unwrap();
        assert_eq!(rb2.get("revision").and_then(|x| x.as_f64()), Some(4.0));
        let run_out2 = run(&root, "local.echo_args", &amap(&[("path", "a.txt")])).unwrap();
        assert!(run_out2
            .get("stdout")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("hello-v2"));

        // 未知时间戳 / 没有历史版本：明确报错
        let e = tool_create(
            &root,
            &amap(&[("name", "echo_args"), ("rollback", "9999999999999")]),
        )
        .unwrap_err();
        assert_eq!(e.code, "not_found");
        let mut fresh = good_tool_args();
        fresh.insert("name".into(), "fresh_one".into());
        tool_create(&root, &fresh).unwrap();
        let e2 = tool_create(
            &root,
            &amap(&[("name", "fresh_one"), ("rollback", "1")]),
        )
        .unwrap_err();
        assert_eq!(e2.code, "not_found");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn low_score_marks_warning_in_list_schema_and_run() {
        if !cfg!(windows) {
            return;
        }
        let root = tmp_root("lowscore");
        tool_create(&root, &good_tool_args()).unwrap();
        // 1 次评价还不触发（要求 ≥2 次）
        tool_rate(
            &root,
            &amap(&[("name", "local.echo_args"), ("score", "1"), ("bad", "输出不准")]),
        )
        .unwrap();
        let listed1 = tool_list(&root, &amap(&[])).unwrap();
        let row1 = &listed1.get("tools").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(row1.get("low_score").and_then(|x| x.as_bool()), Some(false));
        assert!(row1.get("warning").is_none());

        // 第 2 次低分：(1+2)/2 = 1.5 < 2.5 → 低分提醒
        let r2 = tool_rate(&root, &amap(&[("name", "local.echo_args"), ("score", "2")])).unwrap();
        assert!(r2
            .get("warning")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("均分偏低"));
        let listed = tool_list(&root, &amap(&[])).unwrap();
        let row = &listed.get("tools").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(row.get("low_score").and_then(|x| x.as_bool()), Some(true));
        assert!(row
            .get("warning")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("均分偏低"));
        let schema = schema_items(&root);
        let desc = schema[0]
            .get("function")
            .unwrap()
            .get("description")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        assert!(desc.contains("低分提醒"), "desc={}", desc);
        let out = run(&root, "local.echo_args", &amap(&[("path", "a.txt")])).unwrap();
        assert!(out
            .get("warning")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .contains("均分偏低"));

        // 再评 5 分拉回均分 (1+2+5)/3 = 2.67 ≥ 2.5 → 提醒消失
        tool_rate(&root, &amap(&[("name", "local.echo_args"), ("score", "5")])).unwrap();
        let listed2 = tool_list(&root, &amap(&[])).unwrap();
        let row2 = &listed2.get("tools").and_then(|x| x.as_arr()).unwrap()[0];
        assert_eq!(row2.get("low_score").and_then(|x| x.as_bool()), Some(false));
        assert!(row2.get("warning").is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
