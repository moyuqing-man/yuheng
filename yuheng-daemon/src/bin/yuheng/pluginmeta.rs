//! 插件元数据层（M2）：manifest v2、分类排序、依赖/触发探测、内置插件锁校验。
//!
//! 设计要点：
//! 1. 内置插件的能力仍然在 `registry::BUILTIN` 里，一个都不搬走、不删除（C1）；
//!    本模块只回答「这个工具属于哪个插件、哪个分类、当前项目里能不能用」。
//! 2. 分类顺序固定为 UI 主导航顺序；组内按 `priority` 升序，再按 `id`。
//! 3. `plugins.lock.json` 记录内置插件的 id/version/sha256/排序位；运行时校验，
//!    对不上就标「已损坏/禁用」，对应领域工具不进 schema、不可挂载。
//! 4. `admin` 分类（workspace / plugin / sandbox / mcp / agent 控制面）永不进模型 schema。
//! 5. `kw:` 触发只作为 `tool.search` 的关键词加分，不构成可用性门槛。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use yuheng_daemon::json::{self, Json};

use crate::registry;

/* ------------------------------ 分类 ------------------------------ */

pub const MANIFEST_SCHEMA: &str = "yuheng/plugin@2";
pub const LOCK_SCHEMA: &str = "yuheng/plugins-lock@1";

/// 分类固定顺序（§4.2）：与 UI 主导航顺序一致，`admin` 永远在最后且不进模型 schema。
pub const CATEGORY_ORDER: &[&str] = &[
    "core",
    "design",
    "hardware.pcb",
    "hardware.firmware",
    "hardware.productchain",
    "physics.lab",
    "team",
    "assistant",
    "channel",
    "mobile",
    "voice",
    "web",
    "admin",
];

/// 分类排位；未知分类排在已知分类之后、第三方插件之前。
pub fn category_rank(category: &str) -> usize {
    CATEGORY_ORDER
        .iter()
        .position(|c| *c == category)
        .unwrap_or(CATEGORY_ORDER.len())
}

/* ------------------------------ 内置插件表 ------------------------------ */

/// 一个内置插件的静态元数据（manifest v2 去掉运行期字段后的部分）。
#[derive(Debug, Clone, Copy)]
pub struct PluginMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub category: &'static str,
    pub priority: u32,
    pub builtin: bool,
    pub description: &'static str,
    /// 依赖：`file:<项目内相对路径>`、`python>=3.10`；后缀 `*可选` 表示缺了也不拦。
    pub requires: &'static [&'static str],
    /// 触发：`dir:` / `file:` / `glob:` 构成可用性门槛；`kw:` 只给搜索加分。
    pub triggers: &'static [&'static str],
    pub system_hint: &'static str,
}

pub const BUILTIN_PLUGINS: &[PluginMeta] = &[
    PluginMeta {
        id: "core",
        name: "核心手脚",
        version: "1.0.0",
        category: "core",
        priority: 0,
        builtin: true,
        description: "文件读写/检索、命令执行、待办、记忆、技能、检索、工具发现（常驻 schema）",
        requires: &[],
        triggers: &[],
        system_hint: "",
    },
    PluginMeta {
        id: "hardware.pcb",
        name: "PCB 设计",
        version: "0.2.0",
        category: "hardware.pcb",
        priority: 10,
        builtin: true,
        description: "原理图/网表/布线/Gerber/DFM 打包",
        // 原生 Rust 生成链路，不依赖 Python 或本机 KiCad
        requires: &[],
        // 只用关键词触发：干净项目里也能被 tool.search 找到（M5）
        triggers: &[
            "kw:pcb",
            "kw:电路板",
            "kw:原理图",
            "kw:布线",
            "kw:gerber",
            "kw:dfm",
            "kw:充电板",
        ],
        system_hint: "PCB 插件（hardware.pcb）已挂载：pcb.lib 查器件库；pcb.sch 把一句话规格变成原理图/网表/BOM/ERC；pcb.route 布局布线出 Gerber；pcb.dfm 查制造规则；pcb.pack 打制造包。布不通或 DFM 不通过时按返回的真实原因处理，不要自己编结果。",
    },
    PluginMeta {
        id: "hardware.firmware",
        name: "固件构建",
        version: "0.1.0",
        category: "hardware.firmware",
        priority: 10,
        builtin: true,
        description: "固件目标、构建、仿真、烧录（fwlab.*）",
        requires: &["file:chain/fwlab/cli.py"],
        triggers: &["dir:chain/fwlab"],
        system_hint: "固件插件（hardware.firmware）已挂载：先用 fwlab.targets 看可用目标，再 fwlab.build；仿真或烧录用 fwlab.run，长任务加 wait。",
    },
    PluginMeta {
        id: "hardware.productchain",
        name: "产品交付链",
        version: "0.1.0",
        category: "hardware.productchain",
        priority: 20,
        builtin: true,
        description: "交付链步骤、场景、环境检查（chain.* / bench.* / sim.* / model.* / env.*）",
        requires: &[],
        triggers: &["dir:chain", "dir:deliverables"],
        system_hint: "交付链插件（hardware.productchain）已挂载：chain.run 跑交付步骤，bench.scene 出场景，env.setup 检查环境；每步结果以返回为准。",
    },
    PluginMeta {
        id: "physics.lab",
        name: "物理校验",
        version: "0.1.0",
        category: "physics.lab",
        priority: 10,
        builtin: true,
        description: "材料/质量/有限元/模态/流体/疲劳等本机校验与资产读写",
        requires: &[],
        triggers: &["kw:物理", "kw:仿真", "kw:强度", "kw:材料", "kw:校验"],
        system_hint: "物理校验插件（physics.lab）已挂载：先用 lab.estimate 粗算，再按需要 lab.experiment / lab.fea / lab.shell 做完整校验；结果里的数字直接引用，不要自己换算。",
    },
    PluginMeta {
        id: "web",
        name: "联网检索",
        version: "0.1.0",
        category: "web",
        priority: 10,
        builtin: true,
        description: "联网搜索与网页读取（只查东西，不登录、不写入外部服务）",
        // 走系统自带 curl.exe，不依赖 Python 或第三方库
        requires: &[],
        // 只用关键词触发：干净项目里也能被 tool.search 按需找到
        triggers: &[
            "kw:搜索",
            "kw:搜一下",
            "kw:查一下",
            "kw:查询",
            "kw:联网",
            "kw:网上",
            "kw:网页",
            "kw:最新",
            "kw:新闻",
        ],
        system_hint: "联网检索插件（web）已挂载：不知道或需要最新信息时用 web.search 按关键词搜（返回标题/链接/摘要），需要原文细节再用 web.fetch 读网页正文；回答里给出来源 URL，搜不到或失败就如实说，不要编造链接。",
    },
    PluginMeta {
        id: "team",
        name: "团队协作",
        version: "0.1.0",
        category: "team",
        priority: 10,
        builtin: true,
        description: "成员、信箱、消息、计划、会议、决策、排期、线程",
        requires: &[],
        triggers: &["dir:.yuheng/team"],
        system_hint: "团队插件（team）已挂载：team.state 看当前成员与分工，msg.send / mailbox.claim 走团队消息，plan.cycle 推进计划。",
    },
    PluginMeta {
        id: "assistant",
        name: "主动助手",
        version: "0.1.0",
        category: "assistant",
        priority: 10,
        builtin: true,
        description: "主动建议、提醒、目标与模式（assistant.*）",
        requires: &[],
        triggers: &["dir:.yuheng/assistant"],
        system_hint: "",
    },
    PluginMeta {
        id: "mobile",
        name: "移动端",
        version: "0.1.0",
        category: "mobile",
        priority: 10,
        builtin: true,
        description: "设备配对、移动卡片与签名链接",
        requires: &[],
        triggers: &["dir:.yuheng/devices"],
        system_hint: "",
    },
    PluginMeta {
        id: "voice",
        name: "语音",
        version: "0.1.0",
        category: "voice",
        priority: 10,
        builtin: true,
        description: "录音上传、转写、摘要、选择与删除",
        requires: &[],
        triggers: &["dir:.yuheng/voice"],
        system_hint: "",
    },
    PluginMeta {
        id: "admin",
        name: "管理面",
        version: "1.0.0",
        category: "admin",
        priority: 10,
        builtin: true,
        description: "项目/路由/会话、插件管理、沙箱、MCP、内控（只走 UI/CLI，不进模型 schema）",
        requires: &[],
        triggers: &[],
        system_hint: "",
    },
];

pub fn builtin_meta(id: &str) -> Option<&'static PluginMeta> {
    BUILTIN_PLUGINS.iter().find(|m| m.id == id)
}

/// 按分类顺序 + priority + id 排好的内置插件。
pub fn sorted_builtin() -> Vec<&'static PluginMeta> {
    let mut list: Vec<&'static PluginMeta> = BUILTIN_PLUGINS.iter().collect();
    list.sort_by(|a, b| {
        category_rank(a.category)
            .cmp(&category_rank(b.category))
            .then_with(|| a.priority.cmp(&b.priority))
            .then_with(|| a.id.cmp(b.id))
    });
    list
}

/// 内置插件的排序位（写进锁，运行时校验）。
pub fn builtin_order_index(id: &str) -> Option<usize> {
    sorted_builtin().iter().position(|m| m.id == id)
}

/* ------------------------------ 工具归属 ------------------------------ */

/// 工具 → 内置插件 id；空串表示第三方插件的工具。
///
/// 规则来源 §4.4：fs 等通用能力归 core；lab/asset 归 physics-lab；team/assistant/
/// voice/mobile 各自成组；workspace/plugin/sandbox/mcp/agent 归 admin；
/// drone 的 fwlab.* 归 hardware.firmware，chain/bench/model/sim/env 归 hardware.productchain。
pub fn plugin_of(group: &str, name: &str) -> &'static str {
    if registry::is_core(name) {
        return "core";
    }
    match group {
        "fs" | "shell" | "todo" | "tool" | "memory" | "task" | "rag" | "skill" | "question" => {
            "core"
        }
        "lab" | "asset" => "physics.lab",
        "web" => "web",
        "team" => "team",
        "assistant" => "assistant",
        "voice" => "voice",
        "mobile" => "mobile",
        "agent" | "workspace" | "plugin" | "sandbox" | "mcp" => "admin",
        // drone 插件（随包发布）按分组直接归到两个硬件插件
        "firmware" => "hardware.firmware",
        "chain" | "bench" | "model" | "sim" | "env" => "hardware.productchain",
        _ => {
            if name.starts_with("pcb.") {
                "hardware.pcb"
            } else if name.starts_with("fwlab.") {
                "hardware.firmware"
            } else if ["chain.", "bench.", "model.", "sim.", "env."]
                .iter()
                .any(|p| name.starts_with(p))
            {
                "hardware.productchain"
            } else {
                ""
            }
        }
    }
}

/// 编译期内置工具里属于某插件的工具名（稳定、与运行期加载了哪些插件无关）。
pub fn builtin_tools_of(plugin_id: &str) -> Vec<&'static str> {
    registry::BUILTIN
        .iter()
        .filter(|t| plugin_of(t.group, t.name) == plugin_id)
        .map(|t| t.name)
        .collect()
}

/// 运行期（含外部插件 exe）属于某插件的工具名，按名字排序。
pub fn runtime_tools_of(plugin_id: &str) -> Vec<String> {
    let mut out: Vec<String> = registry::all()
        .iter()
        .filter(|t| plugin_of(t.group, t.name) == plugin_id)
        .map(|t| t.name.to_string())
        .collect();
    out.sort();
    out
}

/* ------------------------------ 依赖与触发 ------------------------------ */

fn skip_dir(name: &str) -> bool {
    matches!(
        name,
        "target" | "node_modules" | "dist" | "__pycache__" | ".git" | ".yuheng" | "vendor"
    )
}

/// 有界遍历：深度 ≤ 4、最多看 4000 个条目，避免大项目里一次探测扫全盘。
fn any_file_matches(root: &Path, pattern: &str) -> bool {
    fn walk(dir: &Path, root: &Path, pattern: &str, depth: usize, budget: &mut usize) -> bool {
        if *budget == 0 || depth > 4 {
            return false;
        }
        let rd = match fs::read_dir(dir) {
            Ok(r) => r,
            Err(_) => return false,
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            let p = e.path();
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let rel = p
                .strip_prefix(root)
                .map(|x| x.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| name.clone());
            if p.is_dir() {
                if skip_dir(&name) {
                    continue;
                }
                if crate::plugin::glob_match(pattern, &rel) {
                    return true;
                }
                if walk(&p, root, pattern, depth + 1, budget) {
                    return true;
                }
            } else if crate::plugin::glob_match(pattern, &rel)
                || crate::plugin::glob_match(pattern, &format!("**/{}", name))
            {
                return true;
            }
        }
        false
    }
    let mut budget = 4000usize;
    walk(root, root, pattern, 0, &mut budget)
}

fn trigger_hit(root: &Path, trigger: &str) -> bool {
    let t = trigger.trim();
    if let Some(rest) = t.strip_prefix("dir:") {
        return root.join(rest).is_dir();
    }
    if let Some(rest) = t.strip_prefix("file:") {
        return root.join(rest).is_file();
    }
    if let Some(pat) = t.strip_prefix("glob:") {
        return any_file_matches(root, pat);
    }
    false
}

/// PATH 里能不能找到 python（pcb 等可选依赖只需要知道「有没有」）。
fn path_has_python() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let names: &[&str] = if cfg!(windows) {
            &["python.exe", "python3.exe"]
        } else {
            &["python", "python3"]
        };
        let path = std::env::var("PATH").unwrap_or_default();
        for dir in std::env::split_paths(&path) {
            if names.iter().any(|n| dir.join(n).is_file()) {
                return true;
            }
        }
        false
    })
}

/// 返回 `Some(原因)` 表示这个依赖没满足。
fn require_missing(root: &Path, req: &str) -> Option<String> {
    let spec = req.trim();
    if spec.is_empty() || spec.ends_with("*可选") {
        return None;
    }
    let satisfied = if let Some(rel) = spec.strip_prefix("file:") {
        root.join(rel).is_file()
    } else if let Some(ver) = spec.strip_prefix("python>=") {
        let _ = ver;
        path_has_python()
    } else {
        root.join(spec).is_file()
    };
    if satisfied {
        None
    } else {
        Some(format!("缺少依赖 {}（当前项目里找不到）", spec))
    }
}

#[derive(Debug, Clone)]
pub struct Availability {
    pub ok: bool,
    /// 触发条件命中（可按需发现），不代表自动进 schema。
    pub auto: bool,
    pub reason: String,
}

/// 可用性 = 锁校验 + requires + triggers（`kw:` 不算门槛）。
pub fn availability(root: &Path, meta: &PluginMeta) -> Availability {
    if let Some(reason) = damaged_reason(meta.id) {
        // core 是编译进内核的手脚，锁对不上也不能把模型的手砍掉（C1），只报告。
        if meta.category != "core" {
            return Availability {
                ok: false,
                auto: false,
                reason: format!("内置插件已损坏/禁用：{}", reason),
            };
        }
    }
    for req in meta.requires {
        if let Some(reason) = require_missing(root, req) {
            return Availability {
                ok: false,
                auto: false,
                reason,
            };
        }
    }
    let gates: Vec<&str> = meta
        .triggers
        .iter()
        .copied()
        .filter(|t| !t.starts_with("kw:"))
        .collect();
    if gates.is_empty() {
        return Availability {
            ok: true,
            auto: false,
            reason: String::new(),
        };
    }
    if gates.iter().any(|t| trigger_hit(root, t)) {
        Availability {
            ok: true,
            auto: true,
            reason: String::new(),
        }
    } else {
        Availability {
            ok: false,
            auto: false,
            reason: format!("本项目的触发条件没命中：{}", gates.join(" / ")),
        }
    }
}

/* ------------------------------ 单个工具的视图 ------------------------------ */

#[derive(Debug, Clone)]
pub struct ToolState {
    pub plugin: String,
    pub category: String,
    pub priority: u32,
    pub builtin: bool,
    /// 管理面工具：存在、可用，但永不进模型 schema。
    pub admin: bool,
    pub ok: bool,
    pub auto: bool,
    pub reason: String,
}

impl ToolState {
    fn unknown(reason: impl Into<String>) -> ToolState {
        ToolState {
            plugin: String::new(),
            category: String::new(),
            priority: 0,
            builtin: true,
            admin: false,
            ok: false,
            auto: false,
            reason: reason.into(),
        }
    }
}

pub fn tool_state(root: &Path, name: &str) -> ToolState {
    let spec = match registry::find(name) {
        Some(s) => s,
        None => return ToolState::unknown("注册表里没有这个工具"),
    };
    let pid = plugin_of(spec.group, spec.name);
    if let Some(meta) = builtin_meta(pid) {
        let admin = meta.category == "admin";
        let av = if meta.category == "core" {
            Availability {
                ok: true,
                auto: false,
                reason: String::new(),
            }
        } else {
            availability(root, meta)
        };
        return ToolState {
            plugin: meta.id.to_string(),
            category: meta.category.to_string(),
            priority: meta.priority,
            builtin: true,
            admin,
            ok: av.ok,
            auto: av.auto,
            reason: av.reason,
        };
    }
    // 第三方插件：排在所有内置之后，分类落在 design。
    let plugin = registry::owner_of(spec.name)
        .and_then(registry::plugin_at)
        .map(|p| {
            if p.plugin_id.trim().is_empty() {
                p.name.clone()
            } else {
                p.plugin_id.clone()
            }
        })
        .unwrap_or_default();
    ToolState {
        plugin,
        category: "design".into(),
        priority: 1000,
        builtin: false,
        admin: false,
        ok: true,
        auto: true,
        reason: String::new(),
    }
}

/// `tool.search` 的 category 过滤：兼容 v2 分类名、旧 group 名、插件 id。
pub fn category_matches(st: &ToolState, group: &str, category: &str) -> bool {
    if category.is_empty() {
        return true;
    }
    st.category == category
        || group == category
        || st.plugin == category
        || st.category.starts_with(&format!("{}.", category))
}

/* ------------------------------ 插件索引 ------------------------------ */

#[derive(Debug, Clone)]
pub struct PluginView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub category: String,
    pub priority: u32,
    pub builtin: bool,
    pub description: String,
    pub requires: Vec<String>,
    pub triggers: Vec<String>,
    pub system_hint: String,
    pub tools: Vec<String>,
    pub ok: bool,
    pub auto: bool,
    pub reason: String,
    pub damaged: Option<String>,
}

impl PluginView {
    pub fn to_json(&self) -> Json {
        let mut o = Json::obj();
        o.set("id", Json::Str(self.id.clone()));
        o.set("name", Json::Str(self.name.clone()));
        o.set("version", Json::Str(self.version.clone()));
        o.set("category", Json::Str(self.category.clone()));
        o.set("priority", Json::Num(self.priority as f64));
        o.set("builtin", Json::Bool(self.builtin));
        o.set("description", Json::Str(self.description.clone()));
        o.set(
            "requires",
            Json::Arr(self.requires.iter().cloned().map(Json::Str).collect()),
        );
        o.set(
            "triggers",
            Json::Arr(self.triggers.iter().cloned().map(Json::Str).collect()),
        );
        o.set(
            "tools",
            Json::Arr(self.tools.iter().cloned().map(Json::Str).collect()),
        );
        o.set("tool_count", Json::Num(self.tools.len() as f64));
        o.set("available", Json::Bool(self.ok));
        o.set("auto", Json::Bool(self.auto));
        o.set("reason", Json::Str(self.reason.clone()));
        o.set("hidden", Json::Bool(self.category == "admin"));
        if !self.system_hint.trim().is_empty() {
            o.set("system_hint", Json::Str(self.system_hint.clone()));
        }
        match &self.damaged {
            Some(r) => {
                o.set("damaged", Json::Bool(true));
                o.set("damaged_reason", Json::Str(r.clone()));
            }
            None => {
                o.set("damaged", Json::Bool(false));
            }
        }
        o
    }
}

fn view_of(root: &Path, meta: &'static PluginMeta) -> PluginView {
    let av = availability(root, meta);
    PluginView {
        id: meta.id.to_string(),
        name: meta.name.to_string(),
        version: meta.version.to_string(),
        category: meta.category.to_string(),
        priority: meta.priority,
        builtin: true,
        description: meta.description.to_string(),
        requires: meta.requires.iter().map(|s| s.to_string()).collect(),
        triggers: meta.triggers.iter().map(|s| s.to_string()).collect(),
        system_hint: meta.system_hint.to_string(),
        tools: runtime_tools_of(meta.id),
        ok: av.ok,
        auto: av.auto,
        reason: av.reason,
        damaged: damaged_reason(meta.id),
    }
}

/// 插件索引：内置插件按分类顺序在前，第三方插件（`.yuheng/plugins/`）全部排在内置之后。
pub fn index(root: &Path) -> Vec<PluginView> {
    let mut out: Vec<PluginView> = sorted_builtin().into_iter().map(|m| view_of(root, m)).collect();
    for (idx, p) in registry::plugins().iter().enumerate() {
        let pid = if p.plugin_id.trim().is_empty() {
            p.name.clone()
        } else {
            p.plugin_id.clone()
        };
        if BUILTIN_PLUGINS.iter().any(|m| m.id == pid) {
            continue;
        }
        let mut tools: Vec<String> = registry::all()
            .iter()
            .filter(|t| registry::owner_of(t.name) == Some(idx))
            .filter(|t| plugin_of(t.group, t.name).is_empty())
            .map(|t| t.name.to_string())
            .collect();
        if tools.is_empty() {
            continue;
        }
        tools.sort();
        out.push(PluginView {
            id: pid,
            name: p.name.clone(),
            version: p.version.clone(),
            category: "design".into(),
            priority: 1000,
            builtin: false,
            description: p.description.clone(),
            requires: Vec::new(),
            triggers: Vec::new(),
            system_hint: p.system_hint.to_string(),
            tools,
            ok: true,
            auto: true,
            reason: String::new(),
            damaged: None,
        });
    }
    out
}

/* ------------------------------ system_hint（挂载才注入） ------------------------------ */

/// 从一段提示里抽出像工具名的词（含 `.` 的 ASCII 标识符），用于守住 C2。
pub fn tool_tokens(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-'))
        .filter(|t| {
            t.contains('.')
                && !t.starts_with('.')
                && !t.ends_with('.')
                && t.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
        })
        .collect()
}

/// 只注入「本会话真的挂载了它工具」的插件提示；提示里点到的工具必须真实存在（C2）。
pub fn hints_for_loaded(root: &Path, loaded: &[String]) -> Vec<String> {
    if loaded.is_empty() {
        return Vec::new();
    }
    let mut mounted: Vec<&'static str> = Vec::new();
    for name in loaded {
        let st = tool_state(root, name);
        if st.ok && !st.admin && builtin_meta(&st.plugin).is_some() {
            if let Some(id) = BUILTIN_PLUGINS.iter().find(|m| m.id == st.plugin) {
                if !mounted.contains(&id.id) {
                    mounted.push(id.id);
                }
            }
        }
    }
    let mut out = Vec::new();
    for meta in BUILTIN_PLUGINS {
        if !mounted.contains(&meta.id) || meta.system_hint.trim().is_empty() {
            continue;
        }
        // C2：提示里提到的工具名必须当轮真实存在于注册表，否则整段不注入；
        // 带点的插件 id（如 physics.lab）不算工具名。
        let missing: Vec<&str> = tool_tokens(meta.system_hint)
            .into_iter()
            .filter(|t| registry::find(t).is_none() && builtin_meta(t).is_none())
            .collect();
        if !missing.is_empty() {
            eprintln!(
                "[plugin] {} 的 system_hint 提到不存在的工具 {:?}，已跳过注入",
                meta.id, missing
            );
            continue;
        }
        out.push(meta.system_hint.to_string());
    }
    out
}

/* ------------------------------ 内置插件锁 ------------------------------ */

#[derive(Debug, Clone)]
pub struct LockEntry {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub order: usize,
}

#[derive(Debug, Clone)]
pub struct Lock {
    pub schema: String,
    pub plugins: Vec<LockEntry>,
}

/// manifest v2 的规范 JSON（也是摘要计算的输入）。
pub fn manifest_json(meta: &PluginMeta) -> Json {
    let mut o = Json::obj();
    o.set("schema", Json::Str(MANIFEST_SCHEMA.into()));
    o.set("id", Json::Str(meta.id.into()));
    o.set("name", Json::Str(meta.name.into()));
    o.set("version", Json::Str(meta.version.into()));
    o.set("category", Json::Str(meta.category.into()));
    o.set("priority", Json::Num(meta.priority as f64));
    o.set("builtin", Json::Bool(meta.builtin));
    o.set("description", Json::Str(meta.description.into()));
    o.set(
        "requires",
        Json::Arr(meta.requires.iter().map(|s| Json::Str((*s).into())).collect()),
    );
    o.set(
        "triggers",
        Json::Arr(meta.triggers.iter().map(|s| Json::Str((*s).into())).collect()),
    );
    let mut tools: Vec<&str> = builtin_tools_of(meta.id);
    tools.sort();
    o.set(
        "tools",
        Json::Arr(tools.into_iter().map(|s| Json::Str(s.into())).collect()),
    );
    o.set(
        "routes",
        Json::Arr(builtin_routes_of(meta.id).into_iter().map(Json::Str).collect()),
    );
    o.set("system_hint", Json::Str(meta.system_hint.into()));
    o
}

/// 内置插件目前不声明 HTTP 路由（路由仍是外部插件的 describe 输出）。
fn builtin_routes_of(_plugin_id: &str) -> Vec<String> {
    Vec::new()
}

pub fn digest(meta: &PluginMeta) -> String {
    sha256_hex(manifest_json(meta).to_compact().as_bytes())
}

pub fn build_lock() -> Lock {
    let plugins = sorted_builtin()
        .into_iter()
        .enumerate()
        .map(|(i, m)| LockEntry {
            id: m.id.to_string(),
            version: m.version.to_string(),
            sha256: digest(m),
            order: i,
        })
        .collect();
    Lock {
        schema: LOCK_SCHEMA.to_string(),
        plugins,
    }
}

pub fn lock_json(lock: &Lock) -> Json {
    let mut o = Json::obj();
    o.set("schema", Json::Str(lock.schema.clone()));
    o.set(
        "generated_by",
        Json::Str(format!("yuheng-daemon {}", env!("CARGO_PKG_VERSION"))),
    );
    let mut arr = Vec::new();
    for e in &lock.plugins {
        let mut x = Json::obj();
        x.set("id", Json::Str(e.id.clone()));
        x.set("version", Json::Str(e.version.clone()));
        x.set("sha256", Json::Str(e.sha256.clone()));
        x.set("order", Json::Num(e.order as f64));
        arr.push(x);
    }
    o.set("plugins", Json::Arr(arr));
    o
}

pub fn parse_lock(v: &Json) -> Lock {
    let schema = v
        .get("schema")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let mut plugins = Vec::new();
    if let Some(arr) = v.get("plugins").and_then(|x| x.as_arr()) {
        for p in arr {
            plugins.push(LockEntry {
                id: p.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                version: p
                    .get("version")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                sha256: p
                    .get("sha256")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                order: p.get("order").and_then(|x| x.as_f64()).unwrap_or(-1.0) as usize,
            });
        }
    }
    Lock { schema, plugins }
}

/// 锁文件候选：exe 同目录（打包位置），其次源码目录（开发态）。
pub fn lock_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            v.push(dir.join("plugins.lock.json"));
        }
    }
    v.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins.lock.json"));
    v
}

fn lock_cached() -> Option<&'static Lock> {
    static LOCK: OnceLock<Option<Lock>> = OnceLock::new();
    LOCK.get_or_init(|| {
        for p in lock_candidates() {
            if !p.is_file() {
                continue;
            }
            let text = fs::read_to_string(&p).ok()?;
            let v = json::parse(text.trim_start_matches('\u{feff}')).ok()?;
            let lock = parse_lock(&v);
            if lock.schema == LOCK_SCHEMA {
                return Some(lock);
            }
        }
        None
    })
    .as_ref()
}

/// 锁里对不上的内置插件 → 原因。锁文件整体缺失时视为开发态（不判损坏）。
pub fn verify_lock(lock: &Lock) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for meta in BUILTIN_PLUGINS {
        let Some(entry) = lock.plugins.iter().find(|e| e.id == meta.id) else {
            out.push((meta.id.to_string(), "锁文件里没有这条内置插件记录".into()));
            continue;
        };
        if entry.version != meta.version {
            out.push((
                meta.id.to_string(),
                format!("版本与锁不符（锁 {} / 当前 {}）", entry.version, meta.version),
            ));
            continue;
        }
        if !entry.sha256.eq_ignore_ascii_case(&digest(meta)) {
            out.push((meta.id.to_string(), "摘要校验失败（manifest 被改过）".into()));
            continue;
        }
        let order = builtin_order_index(meta.id).unwrap_or(usize::MAX);
        if entry.order != order {
            out.push((
                meta.id.to_string(),
                format!("排序位与锁不符（锁 {} / 当前 {}）", entry.order, order),
            ));
        }
    }
    out
}

/// 单个内置插件的损坏原因（运行时调用）。
pub fn damaged_reason(id: &str) -> Option<String> {
    let lock = lock_cached()?;
    verify_lock(lock)
        .into_iter()
        .find(|(pid, _)| pid == id)
        .map(|(_, reason)| reason)
}

/// 实际读到的锁文件路径（没有则 None）。
pub fn disk_lock_path() -> Option<PathBuf> {
    lock_candidates().into_iter().find(|p| p.is_file())
}

/// 用磁盘上的锁做校验；`None` = 没找到锁文件（开发态）。
pub fn disk_lock_verify() -> Option<Vec<(String, String)>> {
    let lock = lock_cached()?;
    Some(verify_lock(lock))
}

/// 写锁文件（CLI `plugins lock --write`）。
pub fn write_lock(path: &Path) -> Result<Json, String> {
    let lock = build_lock();
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(|e| format!("建目录失败 {}: {}", d.display(), e))?;
    }
    fs::write(path, format!("{}\n", lock_json(&lock).to_pretty()))
        .map_err(|e| format!("写锁文件失败 {}: {}", path.display(), e))?;
    let mut o = lock_json(&lock);
    o.set("path", Json::Str(path.display().to_string()));
    o.set("written", Json::Bool(true));
    Ok(o)
}

/* ------------------------------ SHA-256 ------------------------------ */

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// 零依赖 SHA-256（内置插件锁校验用）。
pub fn sha256_hex(data: &[u8]) -> String {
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

    for chunk in msg.chunks(64) {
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
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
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
    h.iter().map(|x| format!("{:08x}", x)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-meta-{}-{}-{}",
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

    #[test]
    fn category_order_matches_spec() {
        assert_eq!(
            CATEGORY_ORDER,
            &[
                "core",
                "design",
                "hardware.pcb",
                "hardware.firmware",
                "hardware.productchain",
                "physics.lab",
                "team",
                "assistant",
                "channel",
                "mobile",
                "voice",
                "web",
                "admin",
            ]
        );
        assert_eq!(category_rank("core"), 0);
        assert!(category_rank("admin") < category_rank("不存在"));
    }

    #[test]
    fn every_builtin_tool_has_exactly_one_plugin() {
        for t in registry::BUILTIN {
            let pid = plugin_of(t.group, t.name);
            assert!(!pid.is_empty(), "工具 {} 没有归属插件（违反 C1）", t.name);
            assert!(builtin_meta(pid).is_some(), "工具 {} 归属到未知插件 {}", t.name, pid);
            if registry::is_core(t.name) {
                assert_eq!(pid, "core", "核心工具 {} 应在 core", t.name);
            }
            if t.group == "agent" || t.group == "workspace" || t.group == "plugin" {
                assert_eq!(pid, "admin", "{} 应归管理面", t.name);
            }
        }
        // 逐插件工具数之和 = 内置工具总数（一个都不丢）
        let total: usize = BUILTIN_PLUGINS
            .iter()
            .map(|m| builtin_tools_of(m.id).len())
            .sum();
        assert_eq!(total, registry::BUILTIN.len());
    }

    #[test]
    fn index_orders_builtin_by_category_then_priority() {
        let root = tmp_root("index");
        let idx = index(&root);
        let ids: Vec<&str> = idx.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "core",
                "hardware.pcb",
                "hardware.firmware",
                "hardware.productchain",
                "physics.lab",
                "team",
                "assistant",
                "mobile",
                "voice",
                "web",
                "admin",
            ]
        );
        // 排序位连续且与锁一致
        for (i, v) in idx.iter().enumerate() {
            assert_eq!(builtin_order_index(&v.id), Some(i));
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_project_hides_triggered_plugins_but_keeps_admin_available() {
        let root = tmp_root("empty");
        for id in [
            "hardware.firmware",
            "hardware.productchain",
            "team",
            "assistant",
            "mobile",
            "voice",
        ] {
            let meta = builtin_meta(id).unwrap();
            let av = availability(&root, meta);
            assert!(!av.ok, "{} 在空项目不该可用", id);
            assert!(!av.reason.is_empty(), "{} 不可用必须给原因", id);
        }
        // 只有关键词触发的插件不构成门槛（靠 tool.search 按需发现）
        assert!(availability(&root, builtin_meta("physics.lab").unwrap()).ok);
        assert!(availability(&root, builtin_meta("hardware.pcb").unwrap()).ok);
        // 管理面可用，但不进 schema（hidden）
        let admin = availability(&root, builtin_meta("admin").unwrap());
        assert!(admin.ok && !admin.auto);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pcb_plugin_is_discoverable_in_empty_project() {
        let root = tmp_root("pcb");
        // M5：PCB 生成不依赖本机 KiCad/Python，空项目也应能按需发现（auto=false，只在 tool.search 里出现）
        let av = availability(&root, builtin_meta("hardware.pcb").unwrap());
        assert!(av.ok, "空项目里 PCB 插件应可被发现");
        assert!(!av.auto, "关键词触发不算自动挂载");
        fs::write(root.join("main.kicad_pcb"), b"(kicad_pcb)").unwrap();
        let av = availability(&root, builtin_meta("hardware.pcb").unwrap());
        assert!(av.ok);
        let view = index(&root)
            .into_iter()
            .find(|v| v.id == "hardware.pcb")
            .unwrap();
        assert!(view.ok);
        assert!(view.tools.contains(&"pcb.sch".to_string()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn web_plugin_is_discoverable_in_empty_project() {
        let root = tmp_root("web");
        // 联网检索走系统 curl.exe，不依赖项目文件：空项目也应能被 tool.search 找到
        let av = availability(&root, builtin_meta("web").unwrap());
        assert!(av.ok, "空项目里联网检索插件应可被发现");
        assert!(!av.auto, "关键词触发不算自动挂载");
        let st = tool_state(&root, "web.search");
        assert!(st.ok && st.plugin == "web");
        assert_eq!(
            builtin_tools_of("web"),
            vec!["web.search", "web.fetch"],
            "web 插件应正好包含搜索与网页读取两个工具"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn firmware_requires_fwlab_cli() {
        let root = tmp_root("fw");
        let meta = builtin_meta("hardware.firmware").unwrap();
        let av = availability(&root, meta);
        assert!(!av.ok);
        assert!(av.reason.contains("chain/fwlab/cli.py"), "reason={}", av.reason);
        fs::create_dir_all(root.join("chain").join("fwlab")).unwrap();
        fs::write(root.join("chain").join("fwlab").join("cli.py"), b"#").unwrap();
        assert!(availability(&root, meta).ok);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn admin_tools_are_marked_hidden() {
        for name in ["sandbox.run", "project.list", "plugin.list", "agent.config"] {
            let st = tool_state(Path::new("."), name);
            assert!(st.admin, "{} 应在管理面", name);
            assert_eq!(st.category, "admin");
        }
        for name in ["fs.read", "lab.estimate", "team.state"] {
            assert!(!tool_state(Path::new("."), name).admin, "{} 不该是管理面", name);
        }
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn lock_roundtrip_and_tamper_detection() {
        let lock = build_lock();
        assert!(verify_lock(&lock).is_empty());
        assert_eq!(lock.plugins.len(), BUILTIN_PLUGINS.len());

        // 摘要被改
        let mut bad = lock.clone();
        bad.plugins[1].sha256 = "0".repeat(64);
        let hits = verify_lock(&bad);
        assert!(hits.iter().any(|(id, _)| id == "hardware.pcb"), "{:?}", hits);

        // 少一条记录
        let mut missing = lock.clone();
        missing.plugins.retain(|e| e.id != "team");
        assert!(verify_lock(&missing).iter().any(|(id, _)| id == "team"));

        // 排序位不符
        let mut order = lock.clone();
        order.plugins[0].order = 9;
        assert!(verify_lock(&order).iter().any(|(id, _)| id == "core"));

        // 文件往返
        let root = tmp_root("lock");
        let path = root.join("plugins.lock.json");
        write_lock(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let v = json::parse(&text).unwrap();
        let back = parse_lock(&v);
        assert_eq!(back.schema, LOCK_SCHEMA);
        assert!(verify_lock(&back).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn committed_lock_file_is_up_to_date() {
        // 改过 manifest 却忘记重新生成锁，这里必须红：`yuheng plugins lock --write`
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins.lock.json");
        assert!(path.is_file(), "缺少 {}，请运行 yuheng plugins lock --write", path.display());
        let text = fs::read_to_string(&path).unwrap();
        let v = json::parse(&text).unwrap();
        let lock = parse_lock(&v);
        assert_eq!(lock.schema, LOCK_SCHEMA);
        let bad = verify_lock(&lock);
        assert!(bad.is_empty(), "内置插件锁已过期：{:?}", bad);
    }

    #[test]
    fn hints_only_for_mounted_plugins_and_tools_exist() {
        let root = tmp_root("hint");
        assert!(hints_for_loaded(&root, &[]).is_empty());
        let hints = hints_for_loaded(&root, &["lab.estimate".to_string()]);
        assert_eq!(hints.len(), 1, "只注入 physics.lab 的提示：{:?}", hints);
        assert!(hints[0].contains("lab.estimate"));
        for tok in tool_tokens(&hints[0]) {
            assert!(
                registry::find(tok).is_some() || builtin_meta(tok).is_some(),
                "提示词提到不存在的工具 {}（违反 C2）",
                tok
            );
        }
        // 未挂载 / 工具不存在时不注入（测试环境没有 drone 的 fwlab.*）
        assert!(hints_for_loaded(&root, &["fwlab.targets".to_string()]).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tool_state_reports_reason_for_unavailable_tools() {
        let root = tmp_root("state");
        let st = tool_state(&root, "team.state");
        assert!(!st.ok);
        assert_eq!(st.plugin, "team");
        assert!(st.reason.contains("触发条件"), "reason={}", st.reason);
        let lab = tool_state(&root, "lab.estimate");
        assert!(lab.ok, "关键词触发的插件应可按需发现");
        let unknown = tool_state(&root, "nope.tool");
        assert!(!unknown.ok);
        let _ = fs::remove_dir_all(&root);
    }
}
