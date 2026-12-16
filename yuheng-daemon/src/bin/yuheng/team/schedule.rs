//! 定时任务（PLAN_v1 §12）：真源 `config/schedules.json`，DB 只存运行态。
//!
//! 表达式只支持最小集：`daily HH:MM`、`every Nm`、`weekly Mon,Thu HH:MM`、`once <ISO8601>`。
//! 到点后把工具结果封成 `kind=schedule` 的信封投给主策划，不直接触达写/执行闸门。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use yuheng_daemon::json::{self, Json};

use crate::db::Conn;
use crate::team::{self, decision, envelope, repo, thread};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

/// 同一时刻最多 1 个定时任务在跑（PLAN_v1 §12.2 第 4 条）。
static RUNNING: AtomicBool = AtomicBool::new(false);

const MAX_FAILS: i64 = 3;
const MAX_RESULT_CHARS: usize = 2000;

struct Busy;

impl Drop for Busy {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

fn acquire() -> Result<Busy, ToolError> {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err(err("busy", "已有定时任务在跑，等它结束"));
    }
    Ok(Busy)
}

pub fn schedules_path(root: &Path) -> PathBuf {
    root.join("config").join("schedules.json")
}

pub fn job_dir(root: &Path, job_id: &str) -> PathBuf {
    team::team_dir(root)
        .join("schedules")
        .join(team::safe_seg(job_id))
}

/* ------------------------------ 表达式 ------------------------------ */

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Daily { h: u32, m: u32 },
    Every { minutes: u32 },
    Weekly { days: Vec<u32>, h: u32, m: u32 },
    Once { at: f64 },
}

fn parse_hm(raw: &str) -> Option<(u32, u32)> {
    let (h, m) = raw.trim().split_once(':')?;
    let h: u32 = h.trim().parse().ok()?;
    let m: u32 = m.trim().parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some((h, m))
}

fn day_index(raw: &str) -> Option<u32> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mon" | "monday" | "周一" => Some(0),
        "tue" | "tuesday" | "周二" => Some(1),
        "wed" | "wednesday" | "周三" => Some(2),
        "thu" | "thursday" | "周四" => Some(3),
        "fri" | "friday" | "周五" => Some(4),
        "sat" | "saturday" | "周六" => Some(5),
        "sun" | "sunday" | "周日" | "周天" => Some(6),
        _ => None,
    }
}

pub fn parse_expr(raw: &str) -> Result<Expr, ToolError> {
    let text = raw.trim();
    let mut parts = text.split_whitespace();
    let head = parts.next().unwrap_or("").to_ascii_lowercase();
    match head.as_str() {
        "daily" => {
            let (h, m) = parts
                .next()
                .and_then(parse_hm)
                .ok_or_else(|| err("schedule_invalid", "daily 要写成 `daily HH:MM`"))?;
            Ok(Expr::Daily { h, m })
        }
        "every" => {
            let raw_n = parts
                .next()
                .ok_or_else(|| err("schedule_invalid", "every 要写成 `every Nm`（N 为分钟）"))?;
            let n: u32 = raw_n
                .trim()
                .trim_end_matches('m')
                .trim_end_matches('分')
                .parse()
                .map_err(|_| err("schedule_invalid", "every 后面只认分钟数，如 `every 30m`"))?;
            if n == 0 {
                return Err(err("schedule_invalid", "every 的分钟数必须大于 0"));
            }
            Ok(Expr::Every { minutes: n })
        }
        "weekly" => {
            let days_raw = parts
                .next()
                .ok_or_else(|| err("schedule_invalid", "weekly 要写成 `weekly Mon,Thu HH:MM`"))?;
            let mut days = Vec::new();
            for d in days_raw.split(',') {
                let d = d.trim();
                if d.is_empty() {
                    continue;
                }
                let idx = day_index(d)
                    .ok_or_else(|| err("schedule_invalid", format!("不认识的星期：{}", d)))?;
                if !days.contains(&idx) {
                    days.push(idx);
                }
            }
            if days.is_empty() {
                return Err(err("schedule_invalid", "weekly 至少要给一个星期"));
            }
            let (h, m) = parts
                .next()
                .and_then(parse_hm)
                .ok_or_else(|| err("schedule_invalid", "weekly 缺少 HH:MM"))?;
            days.sort();
            Ok(Expr::Weekly { days, h, m })
        }
        "once" => {
            let rest = text[head.len()..].trim();
            let at = decision::parse_iso_local(rest)
                .ok_or_else(|| err("schedule_invalid", "once 要写成 `once 2026-12-16T09:00`"))?;
            Ok(Expr::Once { at })
        }
        _ => Err(err(
            "schedule_invalid",
            "表达式只支持 `daily HH:MM`、`every Nm`、`weekly Mon,Thu HH:MM`、`once <ISO8601>`",
        )),
    }
}

fn local_day_start(ts: f64) -> f64 {
    let local = ts as i64 + 8 * 3600;
    let days = local.div_euclid(86400);
    (days * 86400 - 8 * 3600) as f64
}

/// 下一次该跑的时间；`once` 过期后返回 None（不再排期）。
pub fn next_after(expr: &Expr, from: f64) -> Option<f64> {
    match expr {
        Expr::Every { minutes } => Some(from + *minutes as f64 * 60.0),
        Expr::Once { at } => {
            if *at > from + 1.0 {
                Some(*at)
            } else {
                None
            }
        }
        Expr::Daily { h, m } => {
            let start = local_day_start(from);
            for i in 0..400 {
                let ts = start + i as f64 * 86400.0 + *h as f64 * 3600.0 + *m as f64 * 60.0;
                if ts > from + 1.0 {
                    return Some(ts);
                }
            }
            None
        }
        Expr::Weekly { days, h, m } => {
            let start = local_day_start(from);
            for i in 0..400 {
                let ts = start + i as f64 * 86400.0 + *h as f64 * 3600.0 + *m as f64 * 60.0;
                if ts <= from + 1.0 {
                    continue;
                }
                if days.contains(&team::weekday(ts)) {
                    return Some(ts);
                }
            }
            None
        }
    }
}

/* ------------------------------ 配置读写 ------------------------------ */

#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub expr_raw: String,
    pub expr: Expr,
    pub tool: String,
    pub args: Vec<(String, String)>,
    pub relate: bool,
    pub threshold: f64,
    pub enabled: bool,
}

fn s(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> &'a str {
    args.get(key).map(|x| x.trim()).unwrap_or("")
}

fn flag(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(
        args.get(key).map(|x| x.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

fn scalar(v: &Json) -> String {
    match v {
        Json::Str(s) => s.clone(),
        Json::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Json::Num(n) => format!("{}", n),
        Json::Null => String::new(),
        other => other.to_compact(),
    }
}

fn job_args(v: &Json) -> Vec<(String, String)> {
    match v.get("args").and_then(|x| x.as_obj()) {
        Some(kv) => kv
            .iter()
            .map(|(k, val)| (k.clone(), scalar(val)))
            .filter(|(_, val)| !val.is_empty())
            .collect(),
        None => Vec::new(),
    }
}

fn job_from(v: &Json) -> Result<Job, ToolError> {
    let id = s(v, "id");
    if id.trim().is_empty() {
        return Err(err("schedule_invalid", "任务缺少 id"));
    }
    let name = s(v, "name");
    if name.trim().is_empty() {
        return Err(err("schedule_invalid", format!("任务 {} 缺少 name", id)));
    }
    let expr_raw = s(v, "expr");
    let expr = parse_expr(&expr_raw)?;
    let tool = s(v, "tool");
    if tool.trim().is_empty() {
        return Err(err("schedule_invalid", format!("任务 {} 缺少 tool", id)));
    }
    let relate = v.get("relate_to_goal").and_then(|x| x.as_bool()).unwrap_or(true);
    let threshold = v
        .get("notify_threshold")
        .and_then(|x| x.as_f64())
        .filter(|x| x.is_finite())
        .map(|x| x.clamp(0.0, 1.0))
        .unwrap_or(0.6);
    let enabled = v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
    Ok(Job {
        id: team::safe_seg(&id),
        name: team::truncate_chars(name.trim(), 40),
        expr_raw,
        expr,
        tool: tool.trim().to_string(),
        args: job_args(v),
        relate,
        threshold,
        enabled,
    })
}

fn parse_jobs(text: &str) -> (Vec<Json>, Vec<Job>, Vec<String>) {
    let mut raw: Vec<Json> = Vec::new();
    let mut jobs: Vec<Job> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let v = match json::parse(text.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("schedules.json 不是合法 JSON：{}", e));
            return (raw, jobs, warnings);
        }
    };
    let list = v
        .get("jobs")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    for it in list {
        if !matches!(it, Json::Obj(_)) {
            warnings.push("jobs 里有一项不是对象，已跳过".to_string());
            continue;
        }
        match job_from(&it) {
            Ok(j) => {
                raw.push(it);
                jobs.push(j);
            }
            Err(e) => warnings.push(format!("任务被跳过：{}", e.message)),
        }
    }
    (raw, jobs, warnings)
}

/// 读配置；文件不存在时返回空列表（不自动建文件）。
pub fn load(root: &Path) -> (Vec<Json>, Vec<Job>, Vec<String>) {
    match fs::read_to_string(schedules_path(root)) {
        Ok(text) => parse_jobs(&text),
        Err(_) => (Vec::new(), Vec::new(), Vec::new()),
    }
}

fn write_jobs(root: &Path, raw: &[Json]) -> Result<(), ToolError> {
    let p = schedules_path(root);
    if let Some(dir) = p.parent() {
        fs::create_dir_all(dir).map_err(|e| err("io", format!("建 config 目录失败: {}", e)))?;
    }
    let mut out = Json::obj();
    out.set("v", Json::Num(1.0));
    out.set("jobs", Json::Arr(raw.to_vec()));
    fs::write(&p, out.to_pretty())
        .map_err(|e| err("io", format!("写 schedules.json 失败: {}", e)))
}

fn read_json(path: &Path) -> Option<Json> {
    let text = fs::read_to_string(path).ok()?;
    json::parse(text.trim_start_matches('\u{feff}')).ok()
}

fn write_json(path: &Path, v: &Json) -> Result<(), ToolError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| err("io", format!("建目录失败: {}", e)))?;
    }
    fs::write(path, v.to_pretty())
        .map_err(|e| err("io", format!("写入失败 {}: {}", path.display(), e)))
}

fn now_next(job: &Job, from: f64) -> f64 {
    if !job.enabled {
        return 0.0;
    }
    next_after(&job.expr, from).unwrap_or(0.0)
}

fn job_row(job: &Job, next_run_at: f64, last_run_at: f64, fail_count: i64) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(job.id.clone()));
    o.set("name", Json::Str(job.name.clone()));
    o.set("expr", Json::Str(job.expr_raw.clone()));
    o.set("tool", Json::Str(job.tool.clone()));
    let mut args = Json::obj();
    for (k, v) in &job.args {
        args.set(k, Json::Str(v.clone()));
    }
    o.set("args", args);
    o.set("relate_to_goal", Json::Bool(job.relate));
    o.set("notify_threshold", Json::Num(job.threshold));
    o.set("enabled", Json::Bool(job.enabled));
    o.set("next_run_at", Json::Num(next_run_at));
    o.set("next_run", Json::Str(if next_run_at > 0.0 {
        team::iso_local(next_run_at)
    } else {
        "".to_string()
    }));
    o.set("last_run_at", Json::Num(last_run_at));
    o.set("last_run", Json::Str(if last_run_at > 0.0 {
        team::iso_local(last_run_at)
    } else {
        "".to_string()
    }));
    o.set("fail_count", Json::Num(fail_count as f64));
    o
}

/* ------------------------------ 工具入口 ------------------------------ */

pub fn list(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let (_raw, jobs, warnings) = load(root);
    let rows = repo::schedules(&c, &project)?;
    let now = team::now_ts();

    let mut items = Vec::new();
    for job in &jobs {
        let row = rows.iter().find(|r| s(r, "job_id") == job.id);
        let mut next = row.and_then(|r| r.get("next_run_at")).and_then(|x| x.as_f64()).unwrap_or(0.0);
        if next <= 0.0 {
            next = now_next(job, now);
        }
        let last = row
            .and_then(|r| r.get("last_run_at"))
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        let fails = row
            .and_then(|r| r.get("fail_count"))
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0) as i64;
        let mut o = job_row(job, next, last, fails);
        let last_path = job_dir(root, &job.id).join("last.json");
        if let Some(v) = read_json(&last_path) {
            o.set("last", v);
        }
        o.set("last_path", Json::Str(team::rel(root, &last_path)));
        items.push(o);
    }

    let mut out = Json::obj();
    out.set("project", Json::Str(project));
    out.set("path", Json::Str(team::rel(root, &schedules_path(root))));
    out.set("count", Json::Num(items.len() as f64));
    out.set("jobs", Json::Arr(items));
    out.set("running", Json::Bool(RUNNING.load(Ordering::SeqCst)));
    if !warnings.is_empty() {
        out.set(
            "warnings",
            Json::Arr(warnings.into_iter().map(Json::Str).collect()),
        );
    }
    Ok(out)
}

/// 新增 / 编辑 / 启停 / 删除。保存即生效：`next_run_at` 立刻重算。
pub fn save(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let (mut raw, jobs, _) = load(root);
    let want = arg(args, "id").to_string();
    let now = team::now_ts();

    if flag(args, "delete") {
        if want.is_empty() {
            return Err(err("usage", "删除时缺少 id"));
        }
        let id = team::safe_seg(&want);
        let before = raw.len();
        raw.retain(|j| team::safe_seg(&s(j, "id")) != id);
        if raw.len() == before {
            return Err(err("not_found", format!("没有这个定时任务：{}", want)));
        }
        write_jobs(root, &raw)?;
        repo::delete_schedule(&c, &id)?;
        crate::audit::log(root, "team.schedule.delete", &[("job", Json::Str(id.clone()))]);
        let mut out = Json::obj();
        out.set("deleted", Json::Bool(true));
        out.set("id", Json::Str(id));
        out.set("count", Json::Num(raw.len() as f64));
        return Ok(out);
    }

    let existing = jobs.iter().find(|j| j.id == team::safe_seg(&want));
    let id = match existing {
        Some(j) => j.id.clone(),
        None => {
            if want.is_empty() {
                team::gen_id("sch")
            } else {
                team::safe_seg(&want)
            }
        }
    };

    let name = {
        let v = arg(args, "name");
        if v.is_empty() {
            existing.map(|j| j.name.clone()).unwrap_or_default()
        } else {
            v.to_string()
        }
    };
    if name.trim().is_empty() {
        return Err(err("usage", "缺少 name"));
    }
    let expr_raw = {
        let v = arg(args, "expr");
        if v.is_empty() {
            existing.map(|j| j.expr_raw.clone()).unwrap_or_default()
        } else {
            v.to_string()
        }
    };
    let expr = parse_expr(&expr_raw)?;
    let tool = {
        let v = arg(args, "tool");
        if v.is_empty() {
            existing.map(|j| j.tool.clone()).unwrap_or_default()
        } else {
            v.to_string()
        }
    };
    if tool.trim().is_empty() {
        return Err(err("usage", "缺少 tool"));
    }
    let enabled = if args.contains_key("enabled") {
        flag(args, "enabled")
    } else {
        existing.map(|j| j.enabled).unwrap_or(true)
    };
    let relate = if args.contains_key("relate_to_goal") {
        flag(args, "relate_to_goal")
    } else {
        existing.map(|j| j.relate).unwrap_or(true)
    };
    let threshold = args
        .get("notify_threshold")
        .and_then(|x| x.trim().parse::<f64>().ok())
        .filter(|x| x.is_finite())
        .map(|x| x.clamp(0.0, 1.0))
        .or_else(|| existing.map(|j| j.threshold))
        .unwrap_or(0.6);

    // args：留空沿用旧值；给 `{}` 表示清空。
    let args_raw = arg(args, "args");
    let args_json = if args_raw.is_empty() {
        existing
            .map(|j| {
                let mut o = Json::obj();
                for (k, v) in &j.args {
                    o.set(k, Json::Str(v.clone()));
                }
                o
            })
            .unwrap_or_else(Json::obj)
    } else {
        match json::parse(args_raw) {
            Ok(v @ Json::Obj(_)) => v,
            _ => return Err(err("bad_json", "args 必须是 JSON 对象，如 {\"q\":\"AI 大事\"}")),
        }
    };

    let mut rec = Json::obj();
    rec.set("id", Json::Str(id.clone()));
    rec.set("name", Json::Str(team::truncate_chars(name.trim(), 40)));
    rec.set("expr", Json::Str(expr_raw.clone()));
    rec.set("tool", Json::Str(tool.trim().to_string()));
    rec.set("args", args_json.clone());
    rec.set("yield_kind", Json::Str("schedule".into()));
    rec.set("relate_to_goal", Json::Bool(relate));
    rec.set("notify_threshold", Json::Num(threshold));
    rec.set("enabled", Json::Bool(enabled));

    let mut replaced = false;
    for j in raw.iter_mut() {
        if team::safe_seg(&s(j, "id")) == id {
            *j = rec.clone();
            replaced = true;
            break;
        }
    }
    if !replaced {
        raw.push(rec.clone());
    }
    write_jobs(root, &raw)?;

    let job = job_from(&rec)?;
    let next = now_next(&job, now);
    let args_text = args_json.to_compact();
    repo::upsert_schedule(
        &c,
        &project,
        &id,
        &job.name,
        &job.expr_raw,
        &job.tool,
        &args_text,
        enabled,
        next,
    )?;

    crate::audit::log(
        root,
        "team.schedule.save",
        &[
            ("job", Json::Str(id.clone())),
            ("expr", Json::Str(expr_raw)),
            ("enabled", Json::Bool(enabled)),
        ],
    );

    let mut out = job_row(&job, next, 0.0, 0);
    out.set("saved", Json::Bool(true));
    out.set("created", Json::Bool(!replaced));
    out.set("path", Json::Str(team::rel(root, &schedules_path(root))));
    Ok(out)
}

/* ------------------------------ 执行 ------------------------------ */

fn goal_texts(root: &Path, c: &Conn, project: &str, cap: usize) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(list) = repo::events(c, project, "goal", "active", cap) {
        if let Some(arr) = list.get("events").and_then(|x| x.as_arr()) {
            for e in arr {
                let path = s(e, "path");
                if path.is_empty() {
                    continue;
                }
                if let Some(v) = read_json(&root.join(&path)) {
                    let mut text = s(&v, "title");
                    let body = s(&v, "body");
                    if !body.trim().is_empty() {
                        text.push('\n');
                        text.push_str(&body);
                    }
                    if !text.trim().is_empty() {
                        out.push(team::truncate_chars(&text, 400));
                    }
                }
            }
        }
    }
    out
}

/// 相关度：目标里的关键实体/关键词/数字，在结果里出现了多少（0–1）。
fn relevance_of(text: &str, goals: &[String], cfg: &thread::Cfg) -> f64 {
    if goals.is_empty() || text.trim().is_empty() {
        return 0.0;
    }
    let lower = text.to_lowercase();
    let mut best = 0.0f64;
    for g in goals {
        let terms = thread::key_terms(g, cfg);
        let score = if terms.is_empty() {
            thread::bigram_overlap(g, text)
        } else {
            let hit = terms.iter().filter(|t| lower.contains(&t.to_lowercase())).count();
            hit as f64 / terms.len() as f64
        };
        if score > best {
            best = score;
        }
    }
    (best * 100.0).round() / 100.0
}

fn result_text(v: &Json) -> String {
    for key in ["text", "content", "answer", "summary", "result"] {
        if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() {
                return team::truncate_chars(s.trim(), MAX_RESULT_CHARS);
            }
        }
    }
    team::truncate_chars(&v.to_compact(), MAX_RESULT_CHARS)
}

fn fail_card(root: &Path, job: &Job, fails: i64, last_err: &str) -> String {
    let mut a: HashMap<String, String> = HashMap::new();
    a.insert(
        "question".to_string(),
        format!(
            "定时任务「{}」连续 {} 次失败，已自动停用，怎么处理？",
            job.name, fails
        ),
    );
    a.insert(
        "options".to_string(),
        "A:立即重试并重新启用; B:保持停用，我稍后手动处理".to_string(),
    );
    a.insert(
        "opinions".to_string(),
        Json::Arr(vec![{
            let mut o = Json::obj();
            o.set("agent_id", Json::Str("kernel".into()));
            o.set("role", Json::Str("内核".into()));
            o.set("stance", Json::Str("B".into()));
            o.set(
                "text",
                Json::Str(team::truncate_chars(&format!("最近一次失败：{}", last_err), 200)),
            );
            o.set("confidence", Json::Num(0.7));
            o
        }])
        .to_compact(),
    );
    a.insert(
        "planner_opinion".to_string(),
        "连续失败通常是工具不可用或参数过期；建议先保持停用，检查配置后再开。".to_string(),
    );
    a.insert("disagreement".to_string(), "无人反对".to_string());
    a.insert("kind".to_string(), "choice".to_string());
    a.insert("default".to_string(), "B".to_string());
    a.insert("recommendation".to_string(), "B".to_string());
    match decision::create(root, &a) {
        Ok(v) => v
            .get("decision_id")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        Err(_) => String::new(),
    }
}

fn run_once(
    root: &Path,
    c: &Conn,
    project: &str,
    job: &Job,
    trigger: &str,
    cfg: &thread::Cfg,
) -> Result<Json, ToolError> {
    let _busy = acquire()?;
    let started = team::now_ts();
    let mut args: HashMap<String, String> = HashMap::new();
    for (k, v) in &job.args {
        args.insert(k.clone(), v.clone());
    }
    let result = crate::tools::call(root, &job.tool, &args);
    let elapsed_ms = ((team::now_ts() - started) * 1000.0).round();

    let mut rec = Json::obj();
    rec.set("job_id", Json::Str(job.id.clone()));
    rec.set("tool", Json::Str(job.tool.clone()));
    rec.set("trigger", Json::Str(trigger.to_string()));
    rec.set("at", Json::Num(started));
    rec.set("at_iso", Json::Str(team::iso_local(started)));
    rec.set("ms", Json::Num(elapsed_ms));

    let mut fail_count = 0i64;
    let mut disabled = false;
    let mut next = 0.0f64;

    match result {
        Ok(v) => {
            let text = result_text(&v);
            let relevance = if job.relate {
                relevance_of(&text, &goal_texts(root, c, project, 5), cfg)
            } else {
                0.0
            };
            let priority = if job.relate && relevance >= job.threshold {
                "p1"
            } else {
                "p2"
            };

            let mut env = Json::obj();
            env.set("v", Json::Num(1.0));
            env.set("kind", Json::Str("schedule".into()));
            env.set("title", Json::Str(team::truncate_chars(&job.name, 40)));
            let mut body = text.clone();
            // 检索类工具给的是 hits/results：摊成短行，别把整段 JSON 塞给主策划。
            let mut lines: Vec<String> = Vec::new();
            for key in ["results", "hits"] {
                if let Some(list) = v.get(key).and_then(|x| x.as_arr()) {
                    for it in list.iter().take(5) {
                        let line = it
                            .get("title")
                            .and_then(|x| x.as_str())
                            .or_else(|| it.get("text").and_then(|x| x.as_str()))
                            .or_else(|| it.get("snippet").and_then(|x| x.as_str()))
                            .unwrap_or("");
                        if line.trim().is_empty() {
                            continue;
                        }
                        let path = it
                            .get("path")
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        if path.is_empty() {
                            lines.push(team::truncate_chars(line.trim(), 160));
                        } else {
                            lines.push(format!(
                                "{} · {}",
                                path,
                                team::truncate_chars(line.trim(), 140)
                            ));
                        }
                    }
                    if !lines.is_empty() {
                        break;
                    }
                }
            }
            if !lines.is_empty() {
                body = lines.join("\n");
            }
            env.set("body", Json::Str(team::truncate_chars(&body, 2000)));
            let mut src = Json::obj();
            src.set("type", Json::Str("scheduler".into()));
            src.set("ref", Json::Str(job.id.clone()));
            src.set("actor", Json::Str(job.name.clone()));
            src.set("trust", Json::Str("internal".into()));
            env.set("source", src);
            env.set("priority", Json::Str(priority.to_string()));
            let mut scope = Json::obj();
            scope.set("project", Json::Str(project.to_string()));
            scope.set(
                "tags",
                Json::Arr(vec![Json::Str(job.id.clone()), Json::Str("schedule".into())]),
            );
            env.set("scope", scope);
            env.set("status", Json::Str("new".into()));

            envelope::normalize(&mut env)?;
            let delivered = envelope::deliver(root, env)?;
            rec.set("ok", Json::Bool(true));
            rec.set("event_id", Json::Str(s(&delivered, "event_id")));
            rec.set("priority", Json::Str(priority.to_string()));
            rec.set("relevance", Json::Num(relevance));
            rec.set("duplicate", Json::Bool(
                delivered.get("duplicate").and_then(|x| x.as_bool()).unwrap_or(false),
            ));
            rec.set("sample", Json::Str(team::truncate_chars(&text, 400)));
        }
        Err(e) => {
            fail_count = 1;
            if let Ok(rows) = repo::schedules(c, project) {
                if let Some(row) = rows.iter().find(|r| s(r, "job_id") == job.id) {
                    fail_count = row
                        .get("fail_count")
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0) as i64
                        + 1;
                }
            }
            rec.set("ok", Json::Bool(false));
            rec.set("error", Json::Str(team::truncate_chars(&e.message, 300)));
            rec.set("code", Json::Str(e.code.to_string()));
            if fail_count >= MAX_FAILS {
                disabled = true;
                let card = fail_card(root, job, fail_count, &e.message);
                rec.set("decision_id", Json::Str(card));
            }
        }
    }

    if disabled {
        next = 0.0;
        repo::set_schedule_enabled(c, &job.id, false, 0.0)?;
        let (raw, _jobs, _w) = load(root);
        let mut fixed = raw.clone();
        for j in fixed.iter_mut() {
            if team::safe_seg(&s(j, "id")) == job.id {
                j.set("enabled", Json::Bool(false));
            }
        }
        let _ = write_jobs(root, &fixed);
        let _ = envelope::event_push(
            root,
            &{
                let mut a = HashMap::new();
                a.insert(
                    "envelope".to_string(),
                    {
                        let mut env = Json::obj();
                        env.set("kind", Json::Str("timeout".into()));
                        env.set(
                            "title",
                            Json::Str(team::truncate_chars(
                                &format!("定时任务挂了：{}", job.name),
                                40,
                            )),
                        );
                        env.set(
                            "body",
                            Json::Str(format!(
                                "任务 {}（{}）连续 {} 次失败，已自动停用。",
                                job.id, job.expr_raw, fail_count
                            )),
                        );
                        let mut src = Json::obj();
                        src.set("type", Json::Str("scheduler".into()));
                        src.set("ref", Json::Str(job.id.clone()));
                        src.set("actor", Json::Str("内核".into()));
                        src.set("trust", Json::Str("internal".into()));
                        env.set("source", src);
                        env.set("priority", Json::Str("p1".into()));
                        env.to_compact()
                    },
                );
                a
            },
        );
    } else {
        next = now_next(job, team::now_ts());
        if matches!(job.expr, Expr::Once { .. }) && !disabled {
            // 一次性任务跑完就停用，但保留配置方便再改时间
            disabled = next <= 0.0;
        }
    }

    let last_ts = team::now_ts();
    repo::set_schedule_run(c, &job.id, last_ts, next, fail_count)?;
    if disabled && next <= 0.0 {
        repo::set_schedule_enabled(c, &job.id, false, 0.0)?;
    }
    rec.set("fail_count", Json::Num(fail_count as f64));
    rec.set("disabled", Json::Bool(disabled));
    rec.set("next_run_at", Json::Num(next));
    rec.set("next_run", Json::Str(if next > 0.0 {
        team::iso_local(next)
    } else {
        "".to_string()
    }));

    let last_path = job_dir(root, &job.id).join("last.json");
    let _ = write_json(&last_path, &rec);
    rec.set("last_path", Json::Str(team::rel(root, &last_path)));

    crate::audit::log(
        root,
        "team.schedule.run",
        &[
            ("job", Json::Str(job.id.clone())),
            ("tool", Json::Str(job.tool.clone())),
            ("trigger", Json::Str(trigger.to_string())),
            ("ok", Json::Bool(rec.get("ok").and_then(|x| x.as_bool()).unwrap_or(false))),
            ("fails", Json::Num(fail_count as f64)),
        ],
    );
    Ok(rec)
}

/// 立即跑一次（前端按钮 / `schedule.run`）。
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let want = arg(args, "id");
    if want.is_empty() {
        return Err(err("usage", "缺少 id"));
    }
    let c = repo::open()?;
    let project = repo::project_slug();
    let (_raw, jobs, _w) = load(root);
    let id = team::safe_seg(want);
    let job = jobs
        .iter()
        .find(|j| j.id == id)
        .ok_or_else(|| err("not_found", format!("没有这个定时任务：{}", want)))?;
    let cfg = thread::Cfg::load(root);
    run_once(root, &c, &project, job, "manual", &cfg)
}

/// 内部：服务端每 15 秒调一次，最多跑一个到点的任务。
pub fn tick(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let c = repo::open()?;
    let project = repo::project_slug();
    let (_raw, jobs, _w) = load(root);
    let now = team::now_ts();
    let rows = repo::schedules(&c, &project)?;

    let mut due: Vec<(f64, &Job)> = Vec::new();
    let mut first_scheduled = 0usize;
    for job in jobs.iter().filter(|j| j.enabled) {
        let next = rows
            .iter()
            .find(|r| s(r, "job_id") == job.id)
            .and_then(|r| r.get("next_run_at"))
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        if next > 0.0 && next <= now {
            due.push((next, job));
            continue;
        }
        if next <= 0.0 {
            // 手写进 config/schedules.json 的任务还没排过期：首次排期并落库，
            // 否则它永远等不到「到点」。
            let fresh = now_next(job, now);
            if fresh > 0.0 {
                let mut args = Json::obj();
                for (k, v) in &job.args {
                    args.set(k, Json::Str(v.clone()));
                }
                let _ = repo::upsert_schedule(
                    &c,
                    &project,
                    &job.id,
                    &job.name,
                    &job.expr_raw,
                    &job.tool,
                    &args.to_compact(),
                    true,
                    fresh,
                );
                first_scheduled += 1;
            }
        }
    }
    due.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    let job = match due.first() {
        Some((_, j)) => *j,
        None => {
            let mut out = Json::obj();
            out.set("ran", Json::Bool(false));
            out.set("due", Json::Num(0.0));
            if first_scheduled > 0 {
                out.set("first_scheduled", Json::Num(first_scheduled as f64));
            }
            return Ok(out);
        }
    };
    let cfg = thread::Cfg::load(root);
    match run_once(root, &c, &project, job, "tick", &cfg) {
        Ok(v) => {
            let mut out = Json::obj();
            out.set("ran", Json::Bool(true));
            out.set("due", Json::Num(due.len() as f64));
            out.set("job", Json::Str(job.id.clone()));
            out.set("result", v);
            Ok(out)
        }
        Err(e) if e.code == "busy" => {
            let mut out = Json::obj();
            out.set("ran", Json::Bool(false));
            out.set("due", Json::Num(due.len() as f64));
            out.set("note", Json::Str("已有任务在跑".into()));
            Ok(out)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expr_variants_parse() {
        assert_eq!(parse_expr("daily 09:00").unwrap(), Expr::Daily { h: 9, m: 0 });
        assert_eq!(parse_expr("every 30m").unwrap(), Expr::Every { minutes: 30 });
        assert_eq!(
            parse_expr("weekly Mon,Thu 08:30").unwrap(),
            Expr::Weekly { days: vec![0, 3], h: 8, m: 30 }
        );
        assert!(matches!(parse_expr("once 2026-12-20T09:00").unwrap(), Expr::Once { .. }));
        assert!(parse_expr("*/5 * * * *").is_err());
        assert!(parse_expr("daily 25:00").is_err());
        assert!(parse_expr("every 0m").is_err());
    }

    #[test]
    fn daily_next_is_tomorrow_after_today_passed() {
        // 2026-12-15T10:00 本地
        let base = team::ts_from_local(2026, 12, 15, 10, 0, 0);
        let next = next_after(&Expr::Daily { h: 9, m: 0 }, base).unwrap();
        assert_eq!(team::iso_local(next), "2026-12-16T09:00:00+08:00");
        let next2 = next_after(&Expr::Daily { h: 18, m: 0 }, base).unwrap();
        assert_eq!(team::iso_local(next2), "2026-12-15T18:00:00+08:00");
    }

    #[test]
    fn weekly_skips_to_allowed_day() {
        // 2026-12-15 是周二
        let base = team::ts_from_local(2026, 12, 15, 10, 0, 0);
        assert_eq!(team::weekday(base), 1);
        let next = next_after(&Expr::Weekly { days: vec![0, 3], h: 8, m: 0 }, base).unwrap();
        assert_eq!(team::iso_local(next), "2026-12-17T08:00:00+08:00");
    }

    #[test]
    fn once_is_not_scheduled_twice() {
        let at = team::ts_from_local(2026, 12, 16, 9, 0, 0);
        let e = Expr::Once { at };
        assert_eq!(next_after(&e, at - 100.0), Some(at));
        assert_eq!(next_after(&e, at + 1.0), None);
        assert_eq!(next_after(&Expr::Every { minutes: 15 }, at), Some(at + 900.0));
    }

    #[test]
    fn bad_jobs_are_skipped_with_warning() {
        let text = r#"{"v":1,"jobs":[
            {"id":"a","name":"好","expr":"daily 09:00","tool":"rag.search"},
            {"id":"b","name":"坏","expr":"每天","tool":"rag.search"}
        ]}"#;
        let (raw, jobs, warns) = parse_jobs(text);
        assert_eq!(raw.len(), 1);
        assert_eq!(jobs.len(), 1);
        assert_eq!(warns.len(), 1);
    }
}
