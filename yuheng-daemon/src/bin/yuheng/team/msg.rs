//! 消息层：群聊 `team` 与私聊 `dm`，JSONL 追加写，按可见性过滤。
//!
//! 可见性在内核强制（PLAN_v1 §7.2）：所有读取先过 `can_read`，
//! `fs.*` 落到 `.yuheng/team/dm/` 时还要过目录守卫，不靠提示词。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use yuheng_daemon::json::{self, Json};

use crate::team::{self, identity, repo};
use crate::tools::ToolError;

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

pub const GROUP_ROOM: &str = "team";
const MAX_BODY_CHARS: usize = 1500;
const DM_WINDOW_S: f64 = 3600.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Room {
    pub id: String,
    pub group: bool,
    pub a: String,
    pub b: String,
}

#[derive(Clone, Debug)]
pub struct Sender {
    pub kind: String,
    pub agent_id: String,
    pub name: String,
    pub role: String,
}

fn gs(v: &Json, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

fn ts_of(v: &Json) -> f64 {
    v.get("ts")
        .and_then(|x| x.as_f64())
        .or_else(|| v.get("at").and_then(|x| x.as_f64()))
        .unwrap_or(0.0)
}

fn sender_id(v: &Json) -> String {
    v.get("sender")
        .and_then(|x| x.get("agent_id"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// `team` 或 `dm:<a>__<b>`；私聊房间名做一次性归一（owner 在左，其余按字典序）。
pub fn parse_room(raw: &str) -> Result<Room, ToolError> {
    let raw = raw.trim();
    if raw.is_empty() || raw == GROUP_ROOM {
        return Ok(Room {
            id: GROUP_ROOM.to_string(),
            group: true,
            a: String::new(),
            b: String::new(),
        });
    }
    let rest = raw
        .strip_prefix("dm:")
        .ok_or_else(|| err("room", format!("room 只支持 team 或 dm:<a>__<b>，收到 {}", raw)))?;
    let (x, y) = rest
        .split_once("__")
        .ok_or_else(|| err("room", "私聊房间要写成 dm:<a>__<b>"))?;
    let (x, y) = (x.trim(), y.trim());
    for seg in [x, y] {
        if seg.is_empty() || team::safe_seg(seg) != seg {
            return Err(err("room", format!("参与者 id 不合法: {}", seg)));
        }
    }
    if x == y {
        return Err(err("room", "私聊两端不能是同一个人"));
    }
    let (a, b) = if x == "owner" || y == "owner" {
        if x == "owner" {
            (x, y)
        } else {
            (y, x)
        }
    } else if x <= y {
        (x, y)
    } else {
        (y, x)
    };
    Ok(Room {
        id: format!("dm:{}__{}", a, b),
        group: false,
        a: a.to_string(),
        b: b.to_string(),
    })
}

fn room_dir(root: &Path, room: &Room) -> PathBuf {
    let base = team::team_dir(root);
    if room.group {
        base.join("room")
    } else {
        base.join("dm").join(format!("{}__{}", room.a, room.b))
    }
}

pub fn room_of(msg: &Json) -> String {
    gs(msg, "room")
}

/// 读取过滤：owner 全可见；planner 全可见；其余 agent 只看群与自己参与的私聊。
pub fn can_read(msg: &Json, reader: &str, planner: bool) -> bool {
    let reader = reader.trim();
    if reader.is_empty() || reader == "owner" {
        return true;
    }
    let room = room_of(msg);
    if room.is_empty() || room == GROUP_ROOM {
        return true;
    }
    let rest = match room.strip_prefix("dm:") {
        Some(r) => r,
        None => return true,
    };
    if planner {
        return true;
    }
    match rest.split_once("__") {
        Some((a, b)) => a == reader || b == reader,
        None => false,
    }
}

pub fn is_planner(reader: &str) -> bool {
    let reader = reader.trim();
    if reader.is_empty() {
        return false;
    }
    match repo::open() {
        Ok(c) => {
            let project = repo::project_slug();
            repo::current_slot(&c, &project, reader)
                .map(|s| s == "planner")
                .unwrap_or(false)
        }
        Err(_) => false,
    }
}

/// `fs.read` / `fs.list` / `fs.write` 的私聊目录守卫（PLAN_v1 §7.2 落地要求）。
pub fn guard_fs(reader: &str, rel: &str) -> Result<(), ToolError> {
    let norm = rel.replace('\\', "/");
    let norm = norm.trim();
    let norm = norm.strip_prefix("./").unwrap_or(norm);
    let rest = match norm.strip_prefix(".yuheng/team/dm") {
        Some(r) => r,
        None => return Ok(()),
    };
    let reader = reader.trim();
    // 空 = 你本人（界面/CLI 直连内核），可以旁听
    if reader.is_empty() || reader == "owner" {
        return Ok(());
    }
    if is_planner(reader) {
        return Ok(());
    }
    let pair = rest.trim_start_matches('/').split('/').next().unwrap_or("");
    if pair.is_empty() {
        return Err(err(
            "forbidden",
            format!("{} 无权列出私聊目录，只能由参与者、主策划或本人访问", reader),
        ));
    }
    let mut parts = pair.split("__");
    let a = parts.next().unwrap_or("");
    let b = parts.next().unwrap_or("");
    if reader == a || reader == b {
        return Ok(());
    }
    Err(err(
        "forbidden",
        format!("{} 不是 {} 的参与者，私聊内容不可读", reader, pair),
    ))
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
    // 文件名是 YYYYMMDD.jsonl，倒序即新到旧
    files.sort();
    files.reverse();
    files
}

pub fn append(root: &Path, room: &Room, msg: &Json) -> Result<PathBuf, ToolError> {
    let dir = room_dir(root, room);
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建消息目录失败: {}", e)))?;
    let ts = ts_of(msg);
    let path = dir.join(format!("{}.jsonl", team::day_key(ts)));
    let mut line = msg.to_compact();
    line.push('\n');
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| err("io", format!("打开消息文件失败 {}: {}", path.display(), e)))?;
    f.write_all(line.as_bytes())
        .map_err(|e| err("io", format!("写消息失败: {}", e)))?;
    Ok(path)
}

fn make_msg(
    sender: &Sender,
    room: &Room,
    body: &str,
    reply_to: &str,
    refs: Vec<Json>,
    cycle: &str,
) -> Json {
    let now = team::now_ts();
    let text = team::truncate_chars(body, MAX_BODY_CHARS);
    let mut m = Json::obj();
    m.set("v", Json::Num(1.0));
    m.set("msg_id", Json::Str(team::gen_id("msg")));
    m.set("room", Json::Str(room.id.clone()));
    m.set("at", Json::Str(team::iso_local(now)));
    m.set("ts", Json::Num(now));
    let mut s = Json::obj();
    s.set("kind", Json::Str(sender.kind.clone()));
    s.set("agent_id", Json::Str(sender.agent_id.clone()));
    s.set("name", Json::Str(sender.name.clone()));
    s.set("role", Json::Str(sender.role.clone()));
    m.set("sender", s);
    m.set("body", Json::Str(text.clone()));
    if text.chars().count() < body.chars().count() {
        m.set("truncated", Json::Bool(true));
    }
    if !reply_to.trim().is_empty() {
        m.set("reply_to", Json::Str(reply_to.trim().to_string()));
    }
    m.set("refs", Json::Arr(refs));
    m.set(
        "visibility",
        Json::Str(if room.group { "public" } else { "pair" }.to_string()),
    );
    m.set("tokens", Json::Num(0.0));
    if !cycle.trim().is_empty() {
        m.set("cycle", Json::Str(cycle.trim().to_string()));
    }
    m
}

fn parse_refs(raw: Option<&String>) -> Result<Vec<Json>, ToolError> {
    let raw = raw.map(|s| s.trim()).unwrap_or("");
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    match json::parse(raw) {
        Ok(Json::Arr(items)) => Ok(items),
        Ok(_) => Err(err("bad_json", "refs 必须是 JSON 数组")),
        Err(e) => Err(err("bad_json", format!("refs 不是合法 JSON: {}", e))),
    }
}

fn config_num(root: &Path, key: &str, default: f64) -> f64 {
    let p = root.join("config").join("team.json");
    fs::read_to_string(p)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
        .and_then(|v| v.get(key).and_then(|x| x.as_f64()))
        .filter(|n| *n >= 0.0)
        .unwrap_or(default)
}

fn count_since(
    root: &Path,
    room: &Room,
    since: f64,
    by_agent: Option<&str>,
    cycle: &str,
) -> usize {
    let mut n = 0usize;
    for f in day_files(&room_dir(root, room)) {
        for m in read_jsonl(&f) {
            if ts_of(&m) < since {
                continue;
            }
            if let Some(agent) = by_agent {
                if sender_id(&m) != agent {
                    continue;
                }
            }
            if !cycle.is_empty() && gs(&m, "cycle") != cycle {
                continue;
            }
            n += 1;
        }
    }
    n
}

/// 限流（PLAN_v1 §7.3）：私聊每对每小时 ≤ dm_per_hour；群聊同一 cycle 每位 ≤ room_turns_per_agent。
fn check_rate(
    root: &Path,
    room: &Room,
    me: &str,
    cycle: &str,
) -> Result<(), ToolError> {
    let dm_limit = config_num(root, "dm_per_hour", 20.0) as usize;
    let group_limit = config_num(root, "room_turns_per_agent", 3.0) as usize;
    check_rate_with(root, room, me, cycle, dm_limit, group_limit)
}

fn check_rate_with(
    root: &Path,
    room: &Room,
    me: &str,
    cycle: &str,
    dm_limit: usize,
    group_limit: usize,
) -> Result<(), ToolError> {
    if !room.group {
        if dm_limit == 0 {
            return Ok(());
        }
        let n = count_since(root, room, team::now_ts() - DM_WINDOW_S, None, "");
        if n >= dm_limit {
            return Err(err(
                "rate_limited",
                format!("{} 一小时内已有 {} 条，上限 {}", room.id, n, dm_limit),
            ));
        }
    } else if !cycle.is_empty() && group_limit > 0 {
        let n = count_since(root, room, 0.0, Some(me), cycle);
        if n >= group_limit {
            return Err(err(
                "rate_limited",
                format!("本轮的群发言已达上限 {} 条", group_limit),
            ));
        }
    }
    Ok(())
}

fn resolve_sender(agent: &str) -> Result<Sender, ToolError> {
    let agent = agent.trim();
    if agent.is_empty() || agent == "owner" {
        return Ok(Sender {
            kind: "owner".to_string(),
            agent_id: "owner".to_string(),
            name: "你".to_string(),
            role: "决策者".to_string(),
        });
    }
    let c = repo::open()?;
    let project = repo::project_slug();
    let a = repo::agent(&c, &project, agent)?
        .ok_or_else(|| err("not_found", format!("没有这个 agent: {}", agent)))?;
    let slot = a.get("slot").and_then(|x| x.as_str()).unwrap_or("");
    Ok(Sender {
        kind: if slot == "planner" {
            "planner".to_string()
        } else {
            "member".to_string()
        },
        agent_id: agent.to_string(),
        name: a
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or(agent)
            .to_string(),
        role: a
            .get("role_title")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

/// PC-34：给消息发送者附上解析后的模型标签（未绑定/失效也如实标注）。
fn attach_model(root: &Path, m: &mut Json, sender: &Sender, override_info: Option<&Json>) {
    if sender.kind == "owner" {
        return;
    }
    let info = match override_info {
        Some(v) => v.clone(),
        None => repo::open()
            .map(|c| {
                let project = repo::project_slug();
                identity::model_of(&c, &project, &sender.agent_id)
            })
            .unwrap_or_else(|_| Json::obj()),
    };
    let model_name = gs(&info, "model");
    let sender_v = match m.get("sender").cloned() {
        Some(v) => v,
        None => return,
    };
    let mut sv = sender_v;
    if !model_name.is_empty() {
        sv.set("model", Json::Str(model_name));
    }
    if let Some(v) = info.get("route_id") {
        sv.set("model_route_id", v.clone());
    }
    if let Some(v) = info.get("status") {
        sv.set("model_status", v.clone());
    }
    if let Some(v) = info.get("note").and_then(|x| x.as_str()).filter(|t| !t.is_empty()) {
        sv.set("model_note", Json::Str(v.to_string()));
    }
    m.set("sender", sv);
    let _ = root;
}

pub fn send(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    send_inner(root, args, None)
}

fn send_inner(
    root: &Path,
    args: &HashMap<String, String>,
    model_override: Option<&Json>,
) -> Result<Json, ToolError> {
    let room = parse_room(args.get("room").map(|s| s.as_str()).unwrap_or(""))?;
    let body = args
        .get("body")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("usage", "缺少 body"))?;
    let reply_to = args.get("reply_to").map(|s| s.as_str()).unwrap_or("");
    let cycle = args.get("cycle").map(|s| s.as_str()).unwrap_or("");
    let refs = parse_refs(args.get("refs"))?;
    let sender = resolve_sender(args.get("agent").map(|s| s.as_str()).unwrap_or(""))?;
    let me = sender.agent_id.clone();

    if !room.group {
        if room.a != me && room.b != me {
            return Err(err(
                "forbidden",
                format!("{} 不是 {} 的参与者，队员私聊只能旁听", me, room.id),
            ));
        }
        let c = repo::open()?;
        let project = repo::project_slug();
        for p in [room.a.as_str(), room.b.as_str()] {
            if p == "owner" || p == me {
                continue;
            }
            if repo::agent(&c, &project, p)?.is_none() {
                return Err(err("not_found", format!("私聊对象不存在: {}", p)));
            }
        }
    }

    check_rate(root, &room, &me, cycle)?;

    let mut msg = {
        let mut m = make_msg(&sender, &room, body, reply_to, refs, cycle);
        if room.group {
            let chat_id = args
                .get("chat_id")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(GROUP_ROOM);
            m.set("chat_id", Json::Str(chat_id.to_string()));
            let chat_name = args
                .get("chat_name")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(if chat_id == GROUP_ROOM { "全员群" } else { chat_id });
            m.set("chat_name", Json::Str(chat_name.to_string()));
        }
        m
    };
    attach_model(root, &mut msg, &sender, model_override);
    let path = append(root, &room, &msg)?;

    if let Ok(c) = repo::open() {
        let project = repo::project_slug();
        let refs_text = msg
            .get("refs")
            .map(|x| x.to_compact())
            .unwrap_or_else(|| "[]".to_string());
        let _ = repo::insert_msg(
            &c,
            &project,
            &gs(&msg, "msg_id"),
            &room.id,
            ts_of(&msg),
            &me,
            &sender.role,
            &refs_text,
        );
    }
    crate::audit::log(
        root,
        "team.msg.send",
        &[
            ("room", Json::Str(room.id.clone())),
            ("msg", Json::Str(gs(&msg, "msg_id"))),
            ("sender", Json::Str(me.clone())),
            ("path", Json::Str(team::rel(root, &path))),
        ],
    );

    let mut out = Json::obj();
    out.set("room", Json::Str(room.id.clone()));
    out.set("path", Json::Str(team::rel(root, &path)));
    out.set("message", msg.clone());

    // 群聊才做前文关联（PLAN_v2 §1）：私聊绝不进关联包，避免内容外泄。
    if room.group {
        let chat_id = args
            .get("chat_id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(GROUP_ROOM);
        let chat_name = args
            .get("chat_name")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(if chat_id == GROUP_ROOM { "全员群" } else { chat_id });
        let source = args.get("source").map(|s| s.trim()).unwrap_or("");        match crate::team::thread::on_group_message(root, &msg, chat_id, chat_name, source) {
            Ok(v) => {
                out.set("thread", v);
            }
            Err(e) => {
                out.set("thread_error", Json::Str(e.message));
            }
        }
    }
    Ok(out)
}

/// PC-52：成员对话——把用户消息发给指定成员，按其身份卡 + 绑定模型生成回复并落消息流。
pub fn ask(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let agent = args
        .get("agent")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("usage", "缺少 agent"))?;
    let body = args
        .get("body")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| err("usage", "缺少 body"))?;
    let c = repo::open()?;
    let project = repo::project_slug();
    let a = repo::agent(&c, &project, agent)?
        .ok_or_else(|| err("not_found", format!("没有这个 agent: {}", agent)))?;
    let cycle = args.get("cycle").map(|x| x.as_str()).unwrap_or("");
    let room_raw = args
        .get("room")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .map(|x| x.to_string())
        .unwrap_or_else(|| format!("dm:owner__{}", agent));
    let room = parse_room(&room_raw)?;
    if !room.group && room.a != agent && room.b != agent {
        return Err(err(
            "forbidden",
            format!("{} 不是 {} 的参与者", agent, room.id),
        ));
    }

    // 1) 用户消息先落盘
    let mut oa: HashMap<String, String> = HashMap::new();
    oa.insert("room".into(), room.id.clone());
    oa.insert("body".into(), body.to_string());
    if !cycle.trim().is_empty() {
        oa.insert("cycle".into(), cycle.to_string());
    }
    let sent = send_inner(root, &oa, None)?;
    let owner_msg = sent.get("message").cloned().unwrap_or_else(Json::obj);
    let owner_msg_id = gs(&owner_msg, "msg_id");

    // 2) 取最近对话（按该成员可读范围过滤）
    let mut convo = String::new();
    let mut la: HashMap<String, String> = HashMap::new();
    la.insert("room".into(), room.id.clone());
    la.insert("reader".into(), agent.to_string());
    la.insert("limit".into(), "14".into());
    if let Ok(h) = list(root, &la) {
        if let Some(list_v) = h.get("messages").and_then(|x| x.as_arr()) {
            for m in list_v {
                let sd = m.get("sender").cloned().unwrap_or_else(Json::obj);
                convo.push_str(&format!(
                    "{}（{}）：{}\n",
                    gs(&sd, "name"),
                    gs(&sd, "kind"),
                    gs(m, "body")
                ));
            }
        }
    }
    let prompt = format!(
        "你在{}里收到了新消息，请以你的岗位身份直接回复最新一条。\n最近对话：\n{}\n",
        if room.group { "群聊" } else { "私聊" },
        if convo.trim().is_empty() {
            "（暂无）".to_string()
        } else {
            convo
        }
    );
    let extra = "成员对话规则：只输出回复正文（不超过 500 字），中文短句，不要 JSON、不要 markdown 代码块；没查过的事不要说已经查过，不要声称已经调用工具或改了文件。";
    let r = identity::run_agent(root, &c, &project, agent, &prompt, extra)?;
    let model_info = r.get("model").cloned().unwrap_or_else(Json::obj);
    let text = gs(&r, "text").trim().to_string();
    let reply_text = if text.is_empty() {
        "（本轮没有生成有效回复）".to_string()
    } else {
        team::truncate_chars(&text, MAX_BODY_CHARS)
    };

    // 3) 成员回复落盘（带本次实际模型标注）
    let mut ra: HashMap<String, String> = HashMap::new();
    ra.insert("room".into(), room.id.clone());
    ra.insert("agent".into(), agent.to_string());
    ra.insert("body".into(), reply_text);
    if !owner_msg_id.is_empty() {
        ra.insert("reply_to".into(), owner_msg_id.clone());
    }
    if !cycle.trim().is_empty() {
        ra.insert("cycle".into(), cycle.to_string());
    }
    let reply = send_inner(root, &ra, Some(&model_info))?;
    crate::audit::log(
        root,
        "team.msg.ask",
        &[
            ("room", Json::Str(room.id.clone())),
            ("agent", Json::Str(agent.to_string())),
            (
                "model",
                model_info
                    .get("model")
                    .cloned()
                    .unwrap_or_else(|| Json::Str(String::new())),
            ),
            (
                "model_status",
                model_info
                    .get("status")
                    .cloned()
                    .unwrap_or_else(|| Json::Str(String::new())),
            ),
        ],
    );
    let mut out = Json::obj();
    out.set("agent_id", Json::Str(agent.to_string()));
    out.set(
        "role_title",
        a.get("role_title")
            .cloned()
            .unwrap_or_else(|| Json::Str(String::new())),
    );
    out.set("room", Json::Str(room.id));
    out.set("asked", owner_msg);
    out.set("reply", reply.get("message").cloned().unwrap_or_else(Json::obj));
    out.set("model", model_info);
    out.set("usage", r.get("usage").cloned().unwrap_or(Json::Null));
    out.set("json", r.get("json").cloned().unwrap_or(Json::Null));
    out.set(
        "proposed_actions",
        r.get("proposed_actions")
            .cloned()
            .unwrap_or_else(|| Json::Arr(Vec::new())),
    );
    Ok(out)
}

fn list_impl(
    root: &Path,
    room: &Room,
    reader: &str,
    planner: bool,
    limit: usize,
    before: &str,
) -> Result<Json, ToolError> {
    let dir = room_dir(root, room);
    let numeric_cut = before.trim().parse::<f64>().ok();
    let mut found = before.trim().is_empty() || numeric_cut.is_some();
    let mut picked: Vec<Json> = Vec::new();
    let mut total = 0usize;

    for f in day_files(&dir) {
        let mut day = read_jsonl(&f);
        day.sort_by(|x, y| {
            ts_of(x)
                .partial_cmp(&ts_of(y))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for m in day.into_iter().rev() {
            if !found {
                if gs(&m, "msg_id") == before.trim() {
                    found = true;
                }
                continue;
            }
            if let Some(cut) = numeric_cut {
                if ts_of(&m) >= cut {
                    continue;
                }
            }
            if !can_read(&m, reader, planner) {
                continue;
            }
            total += 1;
            if picked.len() < limit {
                picked.push(m);
            }
        }
        if (!before.trim().is_empty() && found) || picked.len() >= limit {
            break;
        }
    }
    picked.reverse();

    let mut out = Json::obj();
    out.set("room", Json::Str(room.id.clone()));
    out.set("reader", Json::Str(reader.to_string()));
    out.set("count", Json::Num(picked.len() as f64));
    out.set("total", Json::Num(total as f64));
    out.set("has_more", Json::Bool(total > picked.len()));
    out.set("messages", Json::Arr(picked));
    Ok(out)
}

pub fn list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let room = parse_room(args.get("room").map(|s| s.as_str()).unwrap_or(""))?;
    let reader = args.get("reader").map(|s| s.as_str()).unwrap_or("").trim();
    let limit: usize = args
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    let before = args.get("before").map(|s| s.as_str()).unwrap_or("");
    let planner = is_planner(reader);
    list_impl(root, &room, reader, planner, limit, before)
}

/// 可见房间清单：群聊恒在；私聊按「参与者 / 主策划 / 本人」过滤。
pub fn rooms(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let reader = args.get("reader").map(|s| s.as_str()).unwrap_or("").trim();
    let see_all = reader.is_empty() || reader == "owner" || is_planner(reader);

    let mut list: Vec<(f64, Json)> = Vec::new();
    let group = parse_room(GROUP_ROOM)?;
    let mut g = Json::obj();
    g.set("room", Json::Str(GROUP_ROOM.to_string()));
    g.set("kind", Json::Str("group".to_string()));
    g.set("participants", Json::Arr(Vec::new()));
    let gfiles = day_files(&room_dir(root, &group));
    let mut glast = 0.0;
    if let Some(f) = gfiles.first() {
        if let Some(m) = read_jsonl(f).last() {
            glast = ts_of(&m);
        }
    }
    g.set("last_at", Json::Num(glast));
    list.push((glast, g));

    let base = team::team_dir(root).join("dm");
    if let Ok(rd) = fs::read_dir(&base) {
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_dir() {
                continue;
            }
            let pair = ent.file_name().to_string_lossy().to_string();
            let room = match parse_room(&format!("dm:{}", pair)) {
                Ok(r) => r,
                Err(_) => continue,
            };
            if !see_all && room.a != reader && room.b != reader {
                continue;
            }
            let mut last = 0.0;
            let files = day_files(&p);
            if let Some(f) = files.first() {
                if let Some(m) = read_jsonl(f).last() {
                    last = ts_of(&m);
                }
            }
            let mut o = Json::obj();
            o.set("room", Json::Str(room.id.clone()));
            o.set("kind", Json::Str("dm".to_string()));
            o.set(
                "participants",
                Json::Arr(vec![
                    Json::Str(room.a.clone()),
                    Json::Str(room.b.clone()),
                ]),
            );
            o.set("last_at", Json::Num(last));
            list.push((last, o));
        }
    }
    list.sort_by(|x, y| y.0.partial_cmp(&x.0).unwrap_or(std::cmp::Ordering::Equal));

    let mut out = Json::obj();
    out.set("reader", Json::Str(reader.to_string()));
    out.set("rooms", Json::Arr(list.into_iter().map(|x| x.1).collect()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sender(id: &str, kind: &str) -> Sender {
        Sender {
            kind: kind.to_string(),
            agent_id: id.to_string(),
            name: id.to_string(),
            role: "".to_string(),
        }
    }

    #[test]
    fn room_id_is_canonical() {
        assert_eq!(parse_room("").unwrap().id, "team");
        assert_eq!(parse_room("team").unwrap().group, true);
        assert_eq!(
            parse_room("dm:agent_b__agent_a").unwrap().id,
            "dm:agent_a__agent_b"
        );
        assert_eq!(
            parse_room("dm:agent_x__owner").unwrap().id,
            "dm:owner__agent_x"
        );
        assert!(parse_room("dm:agent_a").is_err());
        assert!(parse_room("room:1").is_err());
    }

    #[test]
    fn dm_is_invisible_to_third_party() {
        let env = team::test_support::TeamTestEnv::new("msg-vis");
        let root = env.root();
        let room = parse_room("dm:agent_a__agent_b").unwrap();
        let m = make_msg(&sender("agent_a", "member"), &room, "机臂 3mm", "", Vec::new(), "");
        append(&root, &room, &m).unwrap();

        let c = list_impl(&root, &room, "agent_c", false, 50, "").unwrap();
        assert_eq!(c.get("count").and_then(|x| x.as_f64()), Some(0.0));

        let a = list_impl(&root, &room, "agent_a", false, 50, "").unwrap();
        assert_eq!(a.get("count").and_then(|x| x.as_f64()), Some(1.0));

        // 主策划与本人可读
        let p = list_impl(&root, &room, "agent_p", true, 50, "").unwrap();
        assert_eq!(p.get("count").and_then(|x| x.as_f64()), Some(1.0));
        let o = list_impl(&root, &room, "", false, 50, "").unwrap();
        assert_eq!(o.get("count").and_then(|x| x.as_f64()), Some(1.0));
    }

    #[test]
    fn group_is_readable_by_everyone() {
        let env = team::test_support::TeamTestEnv::new("msg-group");
        let root = env.root();
        let room = parse_room("team").unwrap();
        let m = make_msg(&sender("agent_a", "member"), &room, "早上好", "", Vec::new(), "");
        append(&root, &room, &m).unwrap();
        let out = list_impl(&root, &room, "agent_z", false, 50, "").unwrap();
        assert_eq!(out.get("count").and_then(|x| x.as_f64()), Some(1.0));
    }

    #[test]
    fn fs_guard_blocks_outsiders() {
        let env = team::test_support::TeamTestEnv::new("msg-fs-guard");
        let db_path = env.db_path();
        assert!(db_path.starts_with(env.db.dir()));
        assert_ne!(db_path, crate::legacy::user_dirs()[0].join("yuheng.db"));
        assert!(guard_fs("", ".yuheng/team/dm/agent_a__agent_b/20261215.jsonl").is_ok());
        assert!(guard_fs("agent_a", ".yuheng/team/dm/agent_a__agent_b/20261215.jsonl").is_ok());
        assert!(guard_fs("agent_c", ".yuheng/team/dm/agent_a__agent_b/20261215.jsonl").is_err());
        assert!(guard_fs("agent_c", ".yuheng/team/dm").is_err());
        assert!(guard_fs("agent_c", ".yuheng/team/room/20261215.jsonl").is_ok());
    }

    #[test]
    fn rate_limit_counts_pair() {
        let env = team::test_support::TeamTestEnv::new("msg-rate");
        let root = env.root();
        let room = parse_room("dm:agent_a__agent_b").unwrap();
        for i in 0..2 {
            let m = make_msg(
                &sender("agent_a", "member"),
                &room,
                &format!("第{}条", i),
                "",
                Vec::new(),
                "",
            );
            append(&root, &room, &m).unwrap();
        }
        assert!(check_rate_with(&root, &room, "agent_a", "", 2, 3).is_err());
        assert!(check_rate_with(&root, &room, "agent_a", "", 3, 3).is_ok());
    }

    #[test]
    fn before_cursor_trims_window() {
        let env = team::test_support::TeamTestEnv::new("msg-cursor");
        let root = env.root();
        let room = parse_room("team").unwrap();
        let mut ids = Vec::new();
        for i in 0..3 {
            let m = make_msg(
                &sender("agent_a", "member"),
                &room,
                &format!("m{}", i),
                "",
                Vec::new(),
                "",
            );
            ids.push(gs(&m, "msg_id"));
            append(&root, &room, &m).unwrap();
        }
        let out = list_impl(&root, &room, "", false, 50, &ids[2]).unwrap();
        assert_eq!(out.get("count").and_then(|x| x.as_f64()), Some(2.0));
    }
}
