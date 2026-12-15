//! 工具注册表（内核侧）：内建表只放通用能力，领域能力由插件在启动时注入。
//!
//! 结构上分两层：
//! 1. `BUILTIN`：编译期常量表（fs / agent / audit / rag / mcp）；
//! 2. 运行时插件表：扫描 `tuzhu-*.exe`，读它们的 `describe` 输出，
//!    把字符串 `Box::leak` 成静态串后追加进来。
//!
//! CLI、HTTP、模型 tool-call 仍然只读这一张表，调用方拿到的都是
//! `&'static ToolSpec`，和拆分前一致。

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use tuzhu_daemon::json::Json;
pub use tuzhu_daemon::spec::{ArgSpec, Safety, ToolSpec};
use tuzhu_daemon::error::ToolError;

use crate::plugin::{self, PluginInfo, Route};

const A_AGENT_CONFIG: &[ArgSpec] = &[
    ArgSpec { name: "action", ty: "string", required: false, default: "get", desc: "get 读（key 掩码）或 set 写" },
    ArgSpec { name: "base_url", ty: "string", required: false, default: "", desc: "OpenAI 兼容地址，如 https://ark.cn-beijing.volces.com/api/v3" },
    ArgSpec { name: "api_key", ty: "string", required: false, default: "", desc: "模型 key，只写本机 config/agent.json" },
    ArgSpec { name: "model", ty: "string", required: false, default: "", desc: "模型名或接入点 ID" },
    ArgSpec { name: "temperature", ty: "number", required: false, default: "0.2", desc: "采样温度" },
    ArgSpec { name: "max_steps", ty: "int", required: false, default: "6", desc: "一轮最多几次工具调用" },
    ArgSpec { name: "rag", ty: "bool", required: false, default: "true", desc: "是否在每轮注入本机文档片段" },
    ArgSpec { name: "rag_k", ty: "int", required: false, default: "4", desc: "注入几条片段" },
    ArgSpec { name: "rag_rerank", ty: "bool", required: false, default: "false", desc: "用本地 embedding 对检索结果重排" },
    ArgSpec { name: "mcp", ty: "bool", required: false, default: "true", desc: "是否把 MCP 工具并入工具表" },
    ArgSpec { name: "embedding_model", ty: "string", required: false, default: "", desc: "向量重排用的 embedding 模型名" },
];

const A_AGENT_ORCH: &[ArgSpec] = &[
    ArgSpec { name: "message", ty: "string", required: true, default: "", desc: "这轮用户目标" },
    ArgSpec { name: "session", ty: "string", required: false, default: "main", desc: "会话名（轨迹落 runs/agent/orchestra）" },
    ArgSpec { name: "max_tasks", ty: "int", required: false, default: "3", desc: "最多几个子任务（1–4）" },
    ArgSpec { name: "max_steps", ty: "int", required: false, default: "3", desc: "每个子 agent 最多几步工具调用" },
    ArgSpec { name: "rag", ty: "string", required: false, default: "1", desc: "0 = 不给主管注入检索片段" },
];

const A_AGENT_PLAN: &[ArgSpec] = &[
    ArgSpec { name: "message", ty: "string", required: true, default: "", desc: "要拆解的目标" },
];

const A_AGENT_RUN: &[ArgSpec] = &[
    ArgSpec { name: "message", ty: "string", required: false, default: "", desc: "这轮用户说的话" },
    ArgSpec { name: "session", ty: "string", required: false, default: "main", desc: "会话名，决定对话文件 <工作区>/.tuzhu/sessions/<session>.json" },
    ArgSpec { name: "approve", ty: "bool", required: false, default: "", desc: "1 = 批准挂起的写/执行工具" },
    ArgSpec { name: "deny", ty: "bool", required: false, default: "", desc: "1 = 拒绝挂起的工具" },
    ArgSpec { name: "max_steps", ty: "int", required: false, default: "6", desc: "最多几轮工具调用" },
];

const A_FILE: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "相对项目根的路径" },
    ArgSpec { name: "max_bytes", ty: "int", required: false, default: "65536", desc: "最多读取字节数" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；读 .tuzhu/team/dm 时用于可见性守卫" },
];

const A_FS_WRITE: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "相对项目根的路径，禁止 .. 越界" },
    ArgSpec { name: "content", ty: "string", required: true, default: "", desc: "完整文件内容（UTF-8）" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；写 .tuzhu/team/dm 时用于可见性守卫" },
];

const A_LIST: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: false, default: ".", desc: "目录，默认项目根" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "200", desc: "最多条目" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；列 .tuzhu/team/dm 时用于可见性守卫" },
];

const A_MCP_CALL: &[ArgSpec] = &[
    ArgSpec { name: "server", ty: "string", required: true, default: "", desc: "MCP server 名，如 designchain" },
    ArgSpec { name: "tool", ty: "string", required: true, default: "", desc: "该 server 的工具名" },
    ArgSpec { name: "args", ty: "string", required: false, default: "{}", desc: "工具参数 JSON 字符串" },
];

const A_MCP_SERVERS: &[ArgSpec] = &[
    ArgSpec { name: "refresh", ty: "bool", required: false, default: "false", desc: "1 = 重新起进程发现工具" },
];

const A_PATH: &[ArgSpec] = &[ArgSpec {
    name: "path",
    ty: "string",
    required: true,
    default: "",
    desc: "相对项目根的路径",
}];

const A_RAG_BUILD: &[ArgSpec] = &[
    ArgSpec { name: "force", ty: "bool", required: false, default: "false", desc: "1 = 强制重建（默认按 mtime 自动判断）" },
];

const A_RAG_SEARCH: &[ArgSpec] = &[
    ArgSpec { name: "query", ty: "string", required: true, default: "", desc: "检索问题（中文/英文都行）" },
    ArgSpec { name: "k", ty: "int", required: false, default: "6", desc: "返回条数，1–20" },
    ArgSpec { name: "path", ty: "string", required: false, default: "", desc: "只看某个前缀下的文件，如 docs/" },
    ArgSpec { name: "rerank", ty: "string", required: false, default: "", desc: "on / off；留空看配置 rag_rerank" },
];

const A_TEAM_EMPTY: &[ArgSpec] = &[];

const A_TEAM_HIRE: &[ArgSpec] = &[
    ArgSpec { name: "slot", ty: "string", required: true, default: "", desc: "岗位：planner / search / verify / build / model / doc" },
    ArgSpec { name: "name", ty: "string", required: false, default: "", desc: "昵称，留空自动取（模型不可用时走词表）" },
    ArgSpec { name: "model_route_id", ty: "int", required: false, default: "0", desc: "绑定的模型路由 id，0 = 用默认路由" },
];

const A_TEAM_ASSIGN: &[ArgSpec] = &[
    ArgSpec { name: "agent", ty: "string", required: true, default: "", desc: "agent_id" },
    ArgSpec { name: "slot", ty: "string", required: true, default: "", desc: "目标岗位" },
    ArgSpec { name: "reason", ty: "string", required: false, default: "", desc: "调岗理由，写入履历" },
];

const A_EVENT_PUSH: &[ArgSpec] = &[
    ArgSpec { name: "envelope", ty: "string", required: true, default: "", desc: "完整信封的 JSON 字符串" },
    ArgSpec { name: "to", ty: "string", required: false, default: "", desc: "指定收件 agent_id，留空投主策划" },
];

const A_EVENT_LIST: &[ArgSpec] = &[
    ArgSpec { name: "kind", ty: "string", required: false, default: "", desc: "按类型过滤" },
    ArgSpec { name: "status", ty: "string", required: false, default: "", desc: "按状态过滤" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "30", desc: "最多条数" },
];

const A_MAIL_LIST: &[ArgSpec] = &[
    ArgSpec { name: "agent", ty: "string", required: false, default: "", desc: "agent_id，留空扫全部" },
    ArgSpec { name: "state", ty: "string", required: false, default: "inbox", desc: "inbox / processing / done / dead" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "50", desc: "最多条数" },
];

const A_MAIL_CLAIM: &[ArgSpec] = &[
    ArgSpec { name: "agent", ty: "string", required: true, default: "", desc: "agent_id" },
    ArgSpec { name: "event_id", ty: "string", required: false, default: "", desc: "留空取最早一封" },
];

const A_MAIL_DONE: &[ArgSpec] = &[
    ArgSpec { name: "agent", ty: "string", required: true, default: "", desc: "agent_id" },
    ArgSpec { name: "event_id", ty: "string", required: true, default: "", desc: "信封 id" },
    ArgSpec { name: "result", ty: "string", required: false, default: "", desc: "结果 JSON 或一句话" },
];

const A_MSG_SEND: &[ArgSpec] = &[
    ArgSpec { name: "room", ty: "string", required: false, default: "team", desc: "team 或 dm:<a>__<b>" },
    ArgSpec { name: "body", ty: "string", required: true, default: "", desc: "消息正文，≤1500 字" },
    ArgSpec { name: "agent", ty: "string", required: false, default: "", desc: "发言者 agent_id，留空 = 你本人" },
    ArgSpec { name: "reply_to", ty: "string", required: false, default: "", desc: "被回复的 msg_id" },
    ArgSpec { name: "refs", ty: "string", required: false, default: "[]", desc: "引用清单 JSON 数组" },
    ArgSpec { name: "cycle", ty: "string", required: false, default: "", desc: "所属 cycle，群发言按轮限流" },
    ArgSpec { name: "chat_id", ty: "string", required: false, default: "team", desc: "群消息来源聊天；前文关联按它分桶" },
    ArgSpec { name: "chat_name", ty: "string", required: false, default: "", desc: "群名，用于信封标题" },
    ArgSpec { name: "source", ty: "string", required: false, default: "", desc: "im/external 表示外部群消息，会按三档升级成信封" },
];

const A_MSG_LIST: &[ArgSpec] = &[
    ArgSpec { name: "room", ty: "string", required: false, default: "team", desc: "team 或 dm:<a>__<b>" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "读取者 agent_id，留空 = 你本人" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "50", desc: "最多条数，1–500" },
    ArgSpec { name: "before", ty: "string", required: false, default: "", desc: "翻页游标：msg_id 或时间戳" },
];

const A_MSG_ROOMS: &[ArgSpec] = &[
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "读取者 agent_id，留空 = 你本人" },
];

const A_PLAN_CYCLE: &[ArgSpec] = &[
    ArgSpec { name: "agent", ty: "string", required: false, default: "", desc: "主策划 agent_id，留空自动保证有一个" },
    ArgSpec { name: "plan", ty: "string", required: false, default: "", desc: "显式计划的 JSON；留空按信封 kind 走模板" },
];

const A_PLAN_RESULT: &[ArgSpec] = &[
    ArgSpec { name: "task", ty: "string", required: true, default: "", desc: "task_id" },
    ArgSpec { name: "agent", ty: "string", required: false, default: "", desc: "交结果的人；留空按任务归属校验" },
    ArgSpec { name: "ok", ty: "string", required: false, default: "1", desc: "1 成功 / 0 失败" },
    ArgSpec { name: "result", ty: "string", required: false, default: "", desc: "结果 JSON 或一句话" },
    ArgSpec { name: "facts", ty: "string", required: false, default: "", desc: "关键事实 JSON 对象，用于跨任务冲突检测" },
];

const A_PLAN_STATE: &[ArgSpec] = &[
    ArgSpec { name: "limit", ty: "int", required: false, default: "20", desc: "最近多少个 cycle" },
];

const A_OPINION_COLLECT: &[ArgSpec] = &[
    ArgSpec { name: "cycle", ty: "string", required: true, default: "", desc: "cycle_id" },
    ArgSpec { name: "question", ty: "string", required: true, default: "", desc: "要征集的问题" },
    ArgSpec { name: "mode", ty: "string", required: false, default: "quick", desc: "quick（会议用 meeting.open）" },
    ArgSpec { name: "slots", ty: "string", required: false, default: "", desc: "岗位或 agent_id，逗号分隔；留空 = 全部队员" },
];

const A_OPINION_SUBMIT: &[ArgSpec] = &[
    ArgSpec { name: "cycle", ty: "string", required: true, default: "", desc: "cycle_id" },
    ArgSpec { name: "agent", ty: "string", required: true, default: "", desc: "发言者 agent_id" },
    ArgSpec { name: "stance", ty: "string", required: false, default: "unsure", desc: "support / oppose / unsure" },
    ArgSpec { name: "text", ty: "string", required: false, default: "", desc: "理由，≤200 字" },
    ArgSpec { name: "confidence", ty: "string", required: false, default: "0.5", desc: "置信度 0–1" },
];

const A_OPINION_CLOSE: &[ArgSpec] = &[
    ArgSpec { name: "cycle", ty: "string", required: true, default: "", desc: "cycle_id" },
];

const A_MEETING_OPEN: &[ArgSpec] = &[
    ArgSpec { name: "cycle", ty: "string", required: true, default: "", desc: "cycle_id" },
    ArgSpec { name: "topic", ty: "string", required: true, default: "", desc: "议题（24 小时内不重复）" },
    ArgSpec { name: "agenda", ty: "string", required: false, default: "", desc: "议程，留空同议题" },
    ArgSpec { name: "participants", ty: "string", required: false, default: "", desc: "岗位或 agent_id，逗号分隔；留空 = 全部队员" },
];

const A_MEETING_CLOSE: &[ArgSpec] = &[
    ArgSpec { name: "cycle", ty: "string", required: true, default: "", desc: "cycle_id" },
    ArgSpec { name: "resolved", ty: "string", required: true, default: "", desc: "决议清单（JSON 数组或；分隔）" },
    ArgSpec { name: "pending", ty: "string", required: true, default: "", desc: "待决清单" },
    ArgSpec { name: "undecided", ty: "string", required: true, default: "", desc: "待定清单" },
    ArgSpec { name: "turns", ty: "string", required: false, default: "", desc: "发言 JSON 数组 [{agent_id,role,round,text,stance}]" },
    ArgSpec { name: "disagreement", ty: "string", required: false, default: "", desc: "分歧摘要，留空自动汇总" },
];

const A_DECISION_CREATE: &[ArgSpec] = &[
    ArgSpec { name: "cycle", ty: "string", required: false, default: "", desc: "cycle_id，可留空" },
    ArgSpec { name: "question", ty: "string", required: true, default: "", desc: "要你裁决的问题" },
    ArgSpec { name: "options", ty: "string", required: true, default: "", desc: "选项：JSON 数组或 A:标签; B:标签" },
    ArgSpec { name: "opinions", ty: "string", required: true, default: "", desc: "意见 JSON 数组，至少 1 条" },
    ArgSpec { name: "planner_opinion", ty: "string", required: true, default: "", desc: "主策划意见" },
    ArgSpec { name: "disagreement", ty: "string", required: true, default: "", desc: "分歧摘要；无人反对也要写" },
    ArgSpec { name: "default", ty: "string", required: false, default: "", desc: "默认选项，留空取推荐或首个" },
    ArgSpec { name: "recommendation", ty: "string", required: false, default: "", desc: "主策划推荐选项" },
    ArgSpec { name: "kind", ty: "string", required: false, default: "choice", desc: "choice / write / publish / pay / delete（后四类永不自动沿用）" },
    ArgSpec { name: "evidence", ty: "string", required: false, default: "", desc: "证据 JSON 数组 [{path,quote}]" },
    ArgSpec { name: "due", ty: "string", required: false, default: "", desc: "截止时间 2026-12-16T12:00（+08:00）" },
    ArgSpec { name: "due_hours", ty: "string", required: false, default: "24", desc: "没给 due 时按小时算截止" },
];

const A_DECISION_DECIDE: &[ArgSpec] = &[
    ArgSpec { name: "decision", ty: "string", required: true, default: "", desc: "decision_id" },
    ArgSpec { name: "option", ty: "string", required: false, default: "", desc: "选项 id；留空采纳 default" },
    ArgSpec { name: "note", ty: "string", required: false, default: "", desc: "批注" },
    ArgSpec { name: "change", ty: "string", required: false, default: "0", desc: "1 = 你说「改」：计数清零并记 owner_override" },
    ArgSpec { name: "standing", ty: "string", required: false, default: "0", desc: "1 = 以后都这样，写长期授权" },
    ArgSpec { name: "revoke", ty: "string", required: false, default: "0", desc: "1 = 撤销这张卡的裁决" },
];

const A_DECISION_POOL: &[ArgSpec] = &[
    ArgSpec { name: "state", ty: "string", required: false, default: "", desc: "pending / decided / auto / revoked，留空 = 四列全给" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "100", desc: "最多多少张卡" },
];

const A_SCHEDULE_EMPTY: &[ArgSpec] = &[];

const A_SCHEDULE_SAVE: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: false, default: "", desc: "任务 id；留空新建" },
    ArgSpec { name: "name", ty: "string", required: false, default: "", desc: "任务名，≤40 字" },
    ArgSpec { name: "expr", ty: "string", required: false, default: "", desc: "daily 09:00 / every 30m / weekly Mon,Thu 08:30 / once 2026-12-20T09:00" },
    ArgSpec { name: "tool", ty: "string", required: false, default: "", desc: "到点要跑的工具，如 rag.search" },
    ArgSpec { name: "args", ty: "string", required: false, default: "", desc: "工具参数 JSON 对象；留空沿用旧值，`{}` 清空" },
    ArgSpec { name: "enabled", ty: "string", required: false, default: "", desc: "1 启用 / 0 停用；留空沿用" },
    ArgSpec { name: "relate_to_goal", ty: "string", required: false, default: "", desc: "1 = 与目标相关才升 p1" },
    ArgSpec { name: "notify_threshold", ty: "string", required: false, default: "0.6", desc: "相关度阈值 0–1" },
    ArgSpec { name: "delete", ty: "string", required: false, default: "0", desc: "1 = 删除这个任务" },
];

const A_SCHEDULE_RUN: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "任务 id" },
];

const A_THREAD_CONTEXT: &[ArgSpec] = &[
    ArgSpec { name: "msg_id", ty: "string", required: true, default: "", desc: "群消息 msg_id" },
    ArgSpec { name: "chat_id", ty: "string", required: false, default: "team", desc: "聊天 id，默认全员群" },
];

const A_THREAD_REPLAY: &[ArgSpec] = &[
    ArgSpec { name: "chat_id", ty: "string", required: false, default: "team", desc: "聊天 id" },
    ArgSpec { name: "date", ty: "string", required: false, default: "", desc: "YYYYMMDD，留空今天" },
];

const A_THREAD_LIST: &[ArgSpec] = &[
    ArgSpec { name: "chat_id", ty: "string", required: false, default: "team", desc: "聊天 id" },
    ArgSpec { name: "date", ty: "string", required: false, default: "", desc: "YYYYMMDD，留空今天" },
];

const A_CHANNEL_LIST: &[ArgSpec] = &[
    ArgSpec { name: "limit", ty: "int", required: false, default: "20", desc: "最近投递条数" },
];

const A_CHANNEL_SAVE: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "int", required: false, default: "0", desc: "通道 id；0 = 新建" },
    ArgSpec { name: "kind", ty: "string", required: false, default: "", desc: "feishu / wecom / douyin / webhook / email / local" },
    ArgSpec { name: "label", ty: "string", required: false, default: "", desc: "显示名" },
    ArgSpec { name: "target", ty: "string", required: false, default: "", desc: "群 id / user_id / 邮箱" },
    ArgSpec { name: "secret", ty: "string", required: false, default: "", desc: "写入即存（只进 %LOCALAPPDATA%），读接口只回掩码" },
    ArgSpec { name: "secret_ref", ty: "string", required: false, default: "", desc: "凭据键名；留空自动生成" },
    ArgSpec { name: "caps", ty: "string", required: false, default: "", desc: "reply,exec 简写或 JSON {can_reply,can_exec,max_len}" },
    ArgSpec { name: "enabled", ty: "string", required: false, default: "", desc: "1 启用 / 0 停用；留空沿用" },
    ArgSpec { name: "delete", ty: "string", required: false, default: "0", desc: "1 = 删除通道与凭据" },
];

const A_CHANNEL_TEST: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "int", required: true, default: "", desc: "通道 id" },
];

const A_STATS: &[ArgSpec] = &[
    ArgSpec { name: "dim", ty: "string", required: false, default: "all", desc: "all / slots / funnel / talk / cost" },
    ArgSpec { name: "range", ty: "string", required: false, default: "30d", desc: "时间范围，目前按全量统计，仅回显" },
];

pub static BUILTIN: &[ToolSpec] = &[
    ToolSpec {
        name: "fs.list",
        group: "fs",
        summary: "列目录（只读）。返回名称、类型、大小、修改时间。",
        safety: Safety::ReadOnly,
        args: A_LIST,
        returns: "{path, entries:[{name,dir,size,mtime}], total}",
        lite: false,
    },
    ToolSpec {
        name: "fs.read",
        group: "fs",
        summary: "读文本文件（只读，默认最多 64KB）。",
        safety: Safety::ReadOnly,
        args: A_FILE,
        returns: "{path,size,truncated,content}",
        lite: false,
    },
    ToolSpec {
        name: "fs.stat",
        group: "fs",
        summary: "查看文件/目录元信息（只读）。",
        safety: Safety::ReadOnly,
        args: A_PATH,
        returns: "{path,dir,size,mtime}",
        lite: false,
    },
    ToolSpec {
        name: "fs.write",
        group: "fs",
        summary: "写文本文件（相对项目根，禁止越界；覆盖前自动备份到 runs/agent/backup）。",
        safety: Safety::WritesFs,
        args: A_FS_WRITE,
        returns: "{path,bytes,lines,changed,backup?,note?}",
        lite: false,
    },
    ToolSpec {
        name: "agent.config",
        group: "agent",
        summary: "模型配置：读（key 只回掩码）或写 base_url / api_key / model / temperature / max_steps。",
        safety: Safety::WritesFs,
        args: A_AGENT_CONFIG,
        returns: "{path,configured,base_url,model,api_key(掩码),temperature,max_steps}",
        lite: false,
    },
    ToolSpec {
        name: "agent.local",
        group: "agent",
        summary: "本机模型体检：找 llama-server、扫 .gguf 模型、看 8090 是否已在跑。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{llama:{found,path},models:[{name,path,file,gb}],running:{port,ok},base_url,model}",
        lite: false,
    },
    ToolSpec {
        name: "agent.local.start",
        group: "agent",
        summary: "一键启用本地模型：起 llama-server（无窗口）、等端口、把地址写进配置。",
        safety: Safety::Executes,
        args: &[
            ArgSpec { name: "model", ty: "string", required: true, default: "", desc: ".gguf 完整路径" },
            ArgSpec { name: "llama", ty: "string", required: false, default: "", desc: "llama-server 路径，留空自动找" },
            ArgSpec { name: "port", ty: "int", required: false, default: "8090", desc: "监听端口" },
        ],
        returns: "{ok,reused,port,base_url,model,config}",
        lite: false,
    },
    ToolSpec {
        name: "agent.models",
        group: "agent",
        summary: "拉模型列表：依次试 OpenAI /models、/v1/models、Ollama /api/tags，本地服务不需要 key。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "base_url", ty: "string", required: false, default: "", desc: "留空用已保存的配置" },
            ArgSpec { name: "api_key", ty: "string", required: false, default: "", desc: "留空用已保存的 key" },
        ],
        returns: "{base_url,local,source,count,models:[{id}],error?}",
        lite: false,
    },
    ToolSpec {
        name: "agent.chat",
        group: "agent",
        summary: "单轮对话：把一句话发给已配置的模型，回文本（可当连通性测试）。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "message", ty: "string", required: true, default: "", desc: "要问的话" },
            ArgSpec { name: "system", ty: "string", required: false, default: "", desc: "可选的系统提示" },
        ],
        returns: "{model,reply}",
        lite: false,
    },
    ToolSpec {
        name: "agent.run",
        group: "agent",
        summary: "工具循环：模型自己决定调哪个工具、读结果再回答；写/执行类先挂起等批准。",
        safety: Safety::Executes,
        args: A_AGENT_RUN,
        returns: "{status:done|need_confirm|max_steps|cancelled,session,reply,steps:[...],pending?,context:{messages,chars,budget,compressions},usage:{turn,session,model}}",
        lite: false,
    },
    ToolSpec {
        name: "agent.cancel",
        group: "agent",
        summary: "取消正在跑的 agent 轮次：杀掉模型请求，本轮以 cancelled 收尾。",
        safety: Safety::Executes,
        args: &[],
        returns: "{ok,pid?,note}",
        lite: false,
    },
    ToolSpec {
        name: "audit.list",
        group: "agent",
        summary: "审计日志：最近的写文件 / 执行工具 / 审批 / 取消 / 上下文压缩记录（最新在前）。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "limit", ty: "int", required: false, default: "50", desc: "最多几条" },
            ArgSpec { name: "action", ty: "string", required: false, default: "", desc: "只看某个动作，如 fs.write" },
        ],
        returns: "{path,total,count,entries:[{ts,action,tool?,path?,ok?,session?,...}]}",
        lite: false,
    },
    ToolSpec {
        name: "agent.memory",
        group: "agent",
        summary: "长期记忆：追加或读取 runs/agent/memory.jsonl（最多回最近 50 条）。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "action", ty: "string", required: false, default: "list", desc: "append 或 list" },
            ArgSpec { name: "text", ty: "string", required: false, default: "", desc: "要记的内容" },
        ],
        returns: "{path,count,entries:[{ts,text}]}",
        lite: false,
    },
    ToolSpec {
        name: "agent.usage",
        group: "agent",
        summary: "token 用量统计：按项目/会话累计 prompt、completion、total 与调用次数；服务端没回 usage 的调用按字符估算并标 estimate。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "session", ty: "string", required: false, default: "", desc: "只看某个会话；空=整个项目" },
            ArgSpec { name: "limit", ty: "int", required: false, default: "10", desc: "分组与明细最多几条" },
        ],
        returns: "{project,session,calls,prompt,completion,total,source,by_session:[...],by_model:[...],recent:[...]}",
        lite: false,
    },
    ToolSpec {
        name: "rag.search",
        group: "rag",
        summary: "本机文档检索（BM25，中文二元切分；可选本地 embedding 重排），返回路径/行号/片段。",
        safety: Safety::ReadOnly,
        args: A_RAG_SEARCH,
        returns: "{query,count,mode,hits:[{rank,path,start,end,score,snippet}]}",
        lite: false,
    },
    ToolSpec {
        name: "rag.stats",
        group: "rag",
        summary: "检索索引状态：文件数、块数、建库时间、是否过期（不建库）。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{path,exists,chunks,files,built_at,stale}",
        lite: false,
    },
    ToolSpec {
        name: "rag.build",
        group: "rag",
        summary: "重建检索索引（docs / spec / gates / sim 等），写 runs/rag/chunks.json。",
        safety: Safety::WritesFs,
        args: A_RAG_BUILD,
        returns: "{path,exists,chunks,files,built_at,state}",
        lite: false,
    },
    ToolSpec {
        name: "mcp.servers",
        group: "mcp",
        summary: "MCP server 总览：配置了几台、每台是否连通、工具数（缓存过期会自动发现一次）。",
        safety: Safety::ReadOnly,
        args: A_MCP_SERVERS,
        returns: "{configured,built_at,servers:[{name,ok,tools,error?}]}",
        lite: false,
    },
    ToolSpec {
        name: "mcp.tools",
        group: "mcp",
        summary: "MCP 工具目录：全名 mcp__server__tool、是否只读、描述（读缓存）。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{count,built_at,tools:[{name,server,tool,read_only,description}]}",
        lite: false,
    },
    ToolSpec {
        name: "mcp.refresh",
        group: "mcp",
        summary: "重新起 stdio MCP server 做 initialize + tools/list，刷新 runs/mcp/catalog.json。",
        safety: Safety::Executes,
        args: &[],
        returns: "{servers,tools,detail:[{name,ok,count,tools}]}",
        lite: false,
    },
    ToolSpec {
        name: "mcp.call",
        group: "mcp",
        summary: "直接调用一个 MCP 工具（一次性起进程，结果里的 data 是工具返回 JSON）。",
        safety: Safety::Executes,
        args: A_MCP_CALL,
        returns: "{server,tool,data}",
        lite: false,
    },
    ToolSpec {
        name: "agent.plan",
        group: "agent",
        summary: "主管只拆任务：把目标拆成 2–4 个只读子任务，不执行（便宜、可先给用户看）。",
        safety: Safety::ReadOnly,
        args: A_AGENT_PLAN,
        returns: "{goal,model,tasks:[{id,role,goal,why}],rag,parsed}",
        lite: false,
    },
    ToolSpec {
        name: "agent.orchestrate",
        group: "agent",
        summary: "主从编排：主管派活 → 子 agent 只读工具循环 → 主管汇总；写操作只进 proposed_actions。",
        safety: Safety::Executes,
        args: A_AGENT_ORCH,
        returns: "{status,mode,reply,tasks,workers:[{id,role,summary,verified,steps}],proposed_actions,rag}",
        lite: false,
    },
    ToolSpec {
        name: "project.list",
        group: "workspace",
        summary: "已登记的项目（SQLite）：slug / 名称 / 根目录 / 交付包通过数，标出当前项目。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{db,db_path,active,count,projects:[{slug,name,root,active,deliverable_count,deliverable_pass}]}",
        lite: false,
    },
    ToolSpec {
        name: "project.current",
        group: "workspace",
        summary: "当前项目：根目录、交付包清单与通过状态。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{slug,name,root,source,deliverables,deliverable_count,deliverable_pass}",
        lite: false,
    },
    ToolSpec {
        name: "project.create",
        group: "workspace",
        summary: "新建项目目录（deliverables/runs/output/docs/models）并设为当前项目。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "name", ty: "string", required: true, default: "", desc: "项目名（中文可以）" },
            ArgSpec { name: "slug", ty: "string", required: false, default: "", desc: "目录/标识，留空按名字生成" },
            ArgSpec { name: "path", ty: "string", required: false, default: "", desc: "项目根目录，留空放用户目录 tuzhu-projects/<slug>" },
        ],
        returns: "{slug,name,root,active,created}",
        lite: false,
    },
    ToolSpec {
        name: "project.switch",
        group: "workspace",
        summary: "切换当前项目：之后所有工具与对话都作用在该项目根下。",
        safety: Safety::WritesFs,
        args: &[ArgSpec { name: "slug", ty: "string", required: true, default: "", desc: "项目标识（projects 里能看到）" }],
        returns: "{slug,name,root,active,switched}",
        lite: false,
    },
    ToolSpec {
        name: "model.routes",
        group: "workspace",
        summary: "模型路由列表（按优先级降级）：地址、模型、启用状态、上次成功/失败。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{action,routes:[{id,label,base_url,model,priority,enabled,last_status,last_error}]}",
        lite: false,
    },
    ToolSpec {
        name: "model.route.set",
        group: "workspace",
        summary: "增删改模型路由：add / update / delete / move / test；顺序即降级顺序。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "action", ty: "string", required: true, default: "list", desc: "add|update|delete|move|test" },
            ArgSpec { name: "id", ty: "int", required: false, default: "", desc: "路由 id（update/delete/move/test）" },
            ArgSpec { name: "label", ty: "string", required: false, default: "", desc: "显示名，如 本地 / 云端" },
            ArgSpec { name: "base_url", ty: "string", required: false, default: "", desc: "OpenAI 兼容地址" },
            ArgSpec { name: "api_key", ty: "string", required: false, default: "", desc: "key 只写本机数据库" },
            ArgSpec { name: "model", ty: "string", required: false, default: "", desc: "模型名或接入点 ID" },
            ArgSpec { name: "priority", ty: "int", required: false, default: "", desc: "越小越先试" },
            ArgSpec { name: "enabled", ty: "bool", required: false, default: "true", desc: "1/0" },
            ArgSpec { name: "timeout", ty: "int", required: false, default: "120", desc: "单次请求超时秒" },
            ArgSpec { name: "dir", ty: "string", required: false, default: "up", desc: "move 方向 up/down" },
        ],
        returns: "{action,routes:[...],results?}",
        lite: false,
    },
    ToolSpec {
        name: "session.list",
        group: "workspace",
        summary: "当前项目的会话列表（SQLite）：名称、消息数、最后一条、更新时间。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec { name: "limit", ty: "int", required: false, default: "30", desc: "最多几条" }],
        returns: "{project,root,dir,count,sessions:[{name,messages,last,updated_at,file}]}",
        lite: false,
    },
    ToolSpec {
        name: "setup.state",
        group: "workspace",
        summary: "首启向导状态：项目/模型两步是否就绪、数据库位置、当前项目与路由。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{done,first_run,steps:{project,model},hint,db,projects,routes,active}",
        lite: false,
    },
    ToolSpec {
        name: "setup.complete",
        group: "workspace",
        summary: "把首启向导标记为完成（以后可在设置里重开）。",
        safety: Safety::WritesFs,
        args: &[],
        returns: "{done,note}",
        lite: false,
    },
    ToolSpec {
        name: "sandbox.write",
        group: "sandbox",
        summary: "往项目沙箱 sandbox/ 写文本：只收沙箱内相对路径，..、盘符、软链接逃逸一律拒绝。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "沙箱内相对路径，如 notes/a.txt" },
            ArgSpec { name: "content", ty: "string", required: true, default: "", desc: "完整文本（单文件 ≤ 8MB）" },
        ],
        returns: "{path,bytes,lines,created,sandbox}",
        lite: false,
    },
    ToolSpec {
        name: "sandbox.read",
        group: "sandbox",
        summary: "读项目沙箱内的文件（默认截断到 64KB）。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "沙箱内相对路径" },
            ArgSpec { name: "max_bytes", ty: "int", required: false, default: "65536", desc: "最多读取字节数" },
        ],
        returns: "{path,size,truncated,content}",
        lite: false,
    },
    ToolSpec {
        name: "sandbox.list",
        group: "sandbox",
        summary: "列项目沙箱目录（默认沙箱根）。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "path", ty: "string", required: false, default: ".", desc: "沙箱内目录，默认根" },
            ArgSpec { name: "limit", ty: "int", required: false, default: "200", desc: "最多条目" },
        ],
        returns: "{path,total,entries:[{name,dir,size}]}",
        lite: false,
    },
    ToolSpec {
        name: "sandbox.rm",
        group: "sandbox",
        summary: "删沙箱内的文件或空目录；沙箱根本身不可删。",
        safety: Safety::Executes,
        args: &[ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "沙箱内相对路径" }],
        returns: "{path,dir,removed}",
        lite: false,
    },
    ToolSpec {
        name: "sandbox.run",
        group: "sandbox",
        summary: "在沙箱内跑白名单解释器（python/py/node/deno/bun）：cwd 锁死、超时杀进程树、输出截断；默认断网，net=allow 需批准。",
        safety: Safety::Executes,
        args: &[
            ArgSpec { name: "program", ty: "string", required: true, default: "", desc: "python / py / node / deno / bun（不带路径）" },
            ArgSpec { name: "args", ty: "string", required: false, default: "[]", desc: "JSON 数组，如 [\"-c\",\"print(1)\"]" },
            ArgSpec { name: "cwd", ty: "string", required: false, default: ".", desc: "沙箱内工作目录" },
            ArgSpec { name: "timeout", ty: "int", required: false, default: "30", desc: "超时秒（1–300）" },
            ArgSpec { name: "max_output", ty: "int", required: false, default: "65536", desc: "stdout/stderr 各自字节上限" },
            ArgSpec { name: "net", ty: "string", required: false, default: "deny", desc: "deny 默认断网；allow 需用户批准" },
        ],
        returns: "{program,args,cwd,exit_code,timed_out,ms,net,net_enforced,stdout,stderr,...}",
        lite: false,
    },
    ToolSpec {
        name: "sandbox.emulate",
        group: "sandbox",
        summary: "把沙箱内的 x86-64 PE 交给本机 xzb 模拟器跑（不落真机、不出网）；缺 unicorn 等依赖时返回安装提示。",
        safety: Safety::Executes,
        args: &[
            ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "沙箱内的 PE 文件" },
            ArgSpec { name: "steps", ty: "int", required: false, default: "2000000", desc: "指令预算（1000–50000000）" },
            ArgSpec { name: "timeout", ty: "int", required: false, default: "120", desc: "模拟超时秒（5–600）" },
            ArgSpec { name: "xzb_dir", ty: "string", required: false, default: "", desc: "xzb-sandbox 目录，留空用 TUZHU_XZB 或默认路径" },
        ],
        returns: "{engine,sample,steps,why,api_count,api_seq,sec_hits,rip_top,disclaimer}",
        lite: false,
    },
    ToolSpec {
        name: "asset.list",
        group: "asset",
        summary: "列可交付资产包：deliverables/<name>/ 下只要有 asset.json 就算一个，按有无主网格与修改时间排序。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{total,dir,assets:[{name,dir,title,subject_type,part_count,glb_count,glb_main,main_file,meshes_js,bytes,mtime}]}",
        lite: false,
    },
    ToolSpec {
        name: "asset.get",
        group: "asset",
        summary: "读一个资产包：元数据 + glb 列表 + meshes.js / step_validate.json 路径；缺的文件回 null，前端据此降级。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec {
            name: "name",
            ty: "string",
            required: true,
            default: "",
            desc: "deliverables 下的一级目录名，如 drone3d",
        }],
        returns: "{name,dir,title,subject_type,stats,part_count,parts,glb,glb_main,glb_exploded,meshes_js,meshes_global,step_validate,selfcheck}",
        lite: false,
    },
    ToolSpec {
        name: "lab.material",
        group: "lab",
        summary: "材料库：密度 / 弹性模量 / 泊松比 / 强度 / 导热 / 比热 / 耐温。不带 id 列全部，带 id 取一条。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec {
            name: "id",
            ty: "string",
            required: false,
            default: "",
            desc: "材料 id，如 aluminum6061 / cfrp / pa12",
        }],
        returns: "{count,materials:[{id,name,rho,e_gpa,nu,strength_mpa,k_wmk,cp,t_max_c}]} 或单条",
        lite: false,
    },
    ToolSpec {
        name: "lab.mass",
        group: "lab",
        summary: "质量属性：按 asset.json 各部件体积 × 材料密度算质量、等效密度、盒式惯量与尺寸；mass_kg 可直接标定。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id" },
            ArgSpec { name: "scale", ty: "number", required: false, default: "0.1", desc: "1 资产单位 = 多少米" },
            ArgSpec { name: "mass_kg", ty: "number", required: false, default: "0", desc: "直接给总质量（>0 时反推等效密度）" },
        ],
        returns: "{asset,material,mass_kg,volume_m3,density_effective,inertia_kgm2,size_m,parts:[{id,label,mass_kg}]}",
        lite: false,
    },
    ToolSpec {
        name: "lab.case.list",
        group: "lab",
        summary: "列工况：deliverables/<asset>/lab/*.json，带场景、关键参数、最近一次结果是否合格。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec {
            name: "asset",
            ty: "string",
            required: true,
            default: "",
            desc: "deliverables/<name>",
        }],
        returns: "{asset,dir,count,cases:[{name,scenario,file,mtime,pass?}]}",
        lite: false,
    },
    ToolSpec {
        name: "lab.result",
        group: "lab",
        summary: "读最近一次实验结果：summary + criteria + series（曲线）。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "case", ty: "string", required: false, default: "ui", desc: "工况名" },
        ],
        returns: "{asset,case,scenario,pass,summary,criteria,violations,series}",
        lite: false,
    },
    ToolSpec {
        name: "lab.case.save",
        group: "lab",
        summary: "保存工况（完整 JSON）：deliverables/<asset>/lab/<case>.json，之后可复现同一实验。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "case", ty: "string", required: false, default: "case", desc: "工况名（文件名）" },
            ArgSpec { name: "case_json", ty: "string", required: true, default: "", desc: "完整工况 JSON 字符串" },
        ],
        returns: "{saved,asset,case,file,bytes}",
        lite: false,
    },
    ToolSpec {
        name: "lab.run",
        group: "lab",
        summary: "跑一次物理实验：按 scenario（drop/hover/gust/impact）解平动刚体，出曲线与判据，不合格回 violations；结果写 lab/<case>.result.json。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "case", ty: "string", required: false, default: "ui", desc: "工况名" },
            ArgSpec { name: "scenario", ty: "string", required: false, default: "drop", desc: "drop / hover / gust / impact" },
            ArgSpec { name: "params", ty: "string", required: false, default: "", desc: "参数 JSON，如 {\"mass_kg\":2,\"wind_ms\":8}" },
            ArgSpec { name: "criteria", ty: "string", required: false, default: "", desc: "判据 JSON 数组，留空用场景默认" },
            ArgSpec { name: "mass_kg", ty: "number", required: false, default: "", desc: "质量快捷覆盖" },
            ArgSpec { name: "thrust_n", ty: "number", required: false, default: "", desc: "推力快捷覆盖" },
            ArgSpec { name: "wind_ms", ty: "number", required: false, default: "", desc: "风速快捷覆盖" },
            ArgSpec { name: "drop_height_m", ty: "number", required: false, default: "", desc: "投放高度快捷覆盖" },
            ArgSpec { name: "save_case", ty: "bool", required: false, default: "false", desc: "1 = 同时把本次工况存盘" },
        ],
        returns: "{asset,case,scenario,solver,pass,summary,criteria,violations,verdict,series,result_file}",
        lite: false,
    },
    ToolSpec {
        name: "lab.fea",
        group: "lab",
        summary: "有限元：voxel hex8 线弹性静力 + 一阶模态 + 稳态热，出安全系数/变形/频率/温度与单元应力云图；含 n 与 n+1 两套网格的无关性对比。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id（决定 E/ν/ρ/强度/导热）" },
            ArgSpec { name: "wall_cells", ty: "int", required: false, default: "0", desc: "0 = 实体；1/2 = 只留外层单元，模拟薄壁壳体" },
            ArgSpec { name: "cells", ty: "int", required: false, default: "8", desc: "每个方向的网格单元数（3–20）" },
            ArgSpec { name: "accel_g", ty: "number", required: false, default: "100", desc: "体积力等效过载（g），来自定强工况" },
            ArgSpec { name: "load_dir", ty: "string", required: false, default: "x", desc: "惯性载荷方向 x/y/z" },
            ArgSpec { name: "mass_kg", ty: "number", required: false, default: "", desc: "直接给模型质量（>0 时反推等效密度）" },
            ArgSpec { name: "power_w", ty: "number", required: false, default: "0", desc: "体热源功率，0 = 不算温升" },
            ArgSpec { name: "ambient_c", ty: "number", required: false, default: "25", desc: "环境温度" },
            ArgSpec { name: "h_conv", ty: "number", required: false, default: "10", desc: "外表面自然对流系数 W/(m²·K)" },
            ArgSpec { name: "criteria", ty: "string", required: false, default: "", desc: "判据 JSON 数组，留空用默认（安全系数≥1.5 等）" },
            ArgSpec { name: "modal", ty: "bool", required: false, default: "true", desc: "0 = 跳过模态" },
            ArgSpec { name: "mesh_check", ty: "bool", required: false, default: "true", desc: "0 = 跳过网格无关性对比" },
        ],
        returns: "{asset,solver,pass,summary{max_stress_mpa,safety_factor,max_defl_mm,first_freq_hz,max_temp_c,mesh_delta_pct},criteria,violations,grid,cloud{vm_mpa[],defl_mm[]},limits,result_file}",
        lite: false,
    },
    ToolSpec {
        name: "lab.spec",
        group: "lab",
        summary: "资产级实验分支树（deliverables/<asset>/spec/lab.json）：get 读/缺省生成，save 覆盖，reset 重建。定强工况 + 判据 + 可变设计变量 + 返工历史。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "action", ty: "string", required: false, default: "get", desc: "get / save / reset" },
            ArgSpec { name: "spec_json", ty: "string", required: false, default: "", desc: "action=save 时的整棵树" },
        ],
        returns: "{asset,file,action,spec{schema_version,spec_version,branch,fixed,variables,nodes,acceptance,history}}",
        lite: false,
    },
    ToolSpec {
        name: "lab.iterate",
        group: "lab",
        summary: "自动返工（P0.5）：工况定强不变，只在「材料 × 结构（壁厚/壳体）」上逐档试，每次跑刚体+有限元并写入分支树 history，到次数上限即停。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "max_attempts", ty: "int", required: false, default: "6", desc: "最多试几档（1–24）" },
            ArgSpec { name: "cells", ty: "int", required: false, default: "8", desc: "有限元网格密度" },
            ArgSpec { name: "material", ty: "string", required: false, default: "", desc: "起始材料（默认用分支树里记的）" },
            ArgSpec { name: "wall_cells", ty: "int", required: false, default: "0", desc: "起始壳体层数" },
        ],
        returns: "{asset,pass,solver,attempts,attempt_log[],best,final_material,final_wall_cells,final_ribs,final_mass_kg,spec_file,verdict,result_file}",
        lite: false,
    },
    ToolSpec {
        name: "lab.env",
        group: "lab",
        summary: "产品定位画像（env）：list 列全部画像，get 取本资产解析后的环境参数，save 覆盖个别字段，reset 清覆盖。画像决定跌落高度/风速/雨量/环温/浸深/振动/判据阈值。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "action", ty: "string", required: false, default: "list", desc: "list / get / save / reset" },
            ArgSpec { name: "asset", ty: "string", required: false, default: "", desc: "deliverables/<name>（get/save/reset 必填）" },
            ArgSpec { name: "profile", ty: "string", required: false, default: "", desc: "画像 id：micro-drone / cargo-drone / handheld / outdoor-fixed / underwater / vehicle" },
            ArgSpec { name: "wind_ms", ty: "number", required: false, default: "", desc: "作业风速上限 m/s" },
            ArgSpec { name: "rain_mm_h", ty: "number", required: false, default: "", desc: "降雨强度 mm/h" },
            ArgSpec { name: "ambient_c", ty: "number", required: false, default: "", desc: "环境温度 ℃" },
            ArgSpec { name: "altitude_m", ty: "number", required: false, default: "", desc: "使用海拔 m" },
            ArgSpec { name: "submerge_m", ty: "number", required: false, default: "", desc: "浸没深度 m" },
            ArgSpec { name: "current_ms", ty: "number", required: false, default: "", desc: "水流速度 m/s" },
            ArgSpec { name: "vib_g", ty: "number", required: false, default: "", desc: "振动量级 g" },
            ArgSpec { name: "vib_hz", ty: "number", required: false, default: "", desc: "振动主频 Hz" },
            ArgSpec { name: "power_w", ty: "number", required: false, default: "", desc: "整机功耗 W" },
            ArgSpec { name: "temp_limit_c", ty: "number", required: false, default: "", desc: "允许最高温度 ℃" },
            ArgSpec { name: "safety", ty: "number", required: false, default: "", desc: "安全系数判据" },
        ],
        returns: "{count,profiles[]} 或 {asset,values,overrides,file}",
        lite: false,
    },
    ToolSpec {
        name: "lab.mix",
        group: "lab",
        summary: "混合条件实验：按产品定位画像把风 + 雨 + 浸水 + 温度 + 振动叠加成一次求解，出安全系数/温升/振动过载/屈曲/疲劳与两条曲线，结果写 lab/mix.json。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "profile", ty: "string", required: false, default: "", desc: "画像 id，留空用资产 env.json 或默认" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id" },
            ArgSpec { name: "scale", ty: "number", required: false, default: "0.1", desc: "1 资产单位 = 多少米" },
            ArgSpec { name: "mass_kg", ty: "number", required: false, default: "", desc: "直接给模型质量" },
            ArgSpec { name: "cells", ty: "int", required: false, default: "6", desc: "有限元网格密度（3–16）" },
            ArgSpec { name: "wall_cells", ty: "int", required: false, default: "0", desc: "壳体层数" },
            ArgSpec { name: "ribs", ty: "int", required: false, default: "0", desc: "竖向加强筋条数" },
            ArgSpec { name: "wind_ms", ty: "number", required: false, default: "", desc: "覆盖平均风速 m/s" },
            ArgSpec { name: "rain_mm_h", ty: "number", required: false, default: "", desc: "覆盖雨量 mm/h" },
            ArgSpec { name: "ambient_c", ty: "number", required: false, default: "", desc: "覆盖环境温度 ℃" },
            ArgSpec { name: "submerge_m", ty: "number", required: false, default: "", desc: "覆盖浸没深度 m" },
            ArgSpec { name: "vib_g", ty: "number", required: false, default: "", desc: "覆盖振动 g" },
            ArgSpec { name: "duration_s", ty: "number", required: false, default: "600", desc: "温升曲线时长 s" },
        ],
        returns: "{asset,solver,pass,env,summary{max_stress_mpa,safety_factor,max_temp_c,vib_ampl_g,buckling_margin,fatigue_life_h},criteria,violations,series{temp,wind},grid,cloud,limits,result_file}",
        lite: false,
    },
    ToolSpec {
        name: "asset.pack",
        group: "lab",
        summary: "把资产打成交付包 ZIP：按工艺（增材/板材/机加/采购/电子）分目录，附打印参数与耗材、采购清单、PCB 打样说明、参数与实验结论、分步装配、白话说明书、manifest 校验和。分类只看几何与材料，不看品类。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "scale", ty: "number", required: false, default: "0.1", desc: "1 资产单位 = 多少米" },
            ArgSpec { name: "material", ty: "string", required: false, default: "pa12", desc: "打印/主结构材料 id（决定耗材与工艺偏好）" },
        ],
        returns: "{asset,zip,zip_bytes,entries,categories,sections,warnings,solver}",
        lite: true,
    },
    ToolSpec {
        name: "lab.motion",
        group: "lab",
        summary: "6DOF 刚体运动（四元数姿态）：重力/推力/阻力/地面接触，输出最大倾角、峰值过载、是否翻倒与轨迹。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "mass_kg", ty: "number", required: false, default: "1", desc: "质量 kg" },
            ArgSpec { name: "size_m", ty: "string", required: false, default: "0.3,0.3,0.1", desc: "外形尺寸（米），用于惯量与触地判定" },
            ArgSpec { name: "thrust_n", ty: "number", required: false, default: "0", desc: "沿机体 +z 的推力 N" },
            ArgSpec { name: "cg_offset_m", ty: "number", required: false, default: "0", desc: "推力偏心（沿 x），产生翻覆力矩" },
            ArgSpec { name: "drop_m", ty: "number", required: false, default: "0", desc: "初始离地高度 m" },
            ArgSpec { name: "tilt_deg", ty: "number", required: false, default: "0", desc: "初始倾角（绕 y）" },
            ArgSpec { name: "duration_s", ty: "number", required: false, default: "2", desc: "仿真时长 s" },
            ArgSpec { name: "asset", ty: "string", required: false, default: "", desc: "给了就写 lab/motion.json" },
        ],
        returns: "{max_tilt_deg,peak_accel_g,tipped_over,passed,verdict,series[{t,z,tilt_deg,accel_g}]}",
        lite: true,
    },
    ToolSpec {
        name: "lab.transient",
        group: "lab",
        summary: "显式冲击动力学（中心差分）：给撞击速度算应力波峰值、峰值变形与安全系数，含 CFL 时间步与能量。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id" },
            ArgSpec { name: "impact_v_ms", ty: "number", required: false, default: "3", desc: "撞击速度 m/s" },
            ArgSpec { name: "duration_ms", ty: "number", required: false, default: "2", desc: "仿真时长 ms" },
            ArgSpec { name: "cells", ty: "int", required: false, default: "4", desc: "每向单元数（2–8）" },
            ArgSpec { name: "wall_cells", ty: "int", required: false, default: "1", desc: "壳层数" },
            ArgSpec { name: "scale", ty: "number", required: false, default: "0.1", desc: "资产单位到米" },
        ],
        returns: "{peak_stress_mpa,peak_defl_mm,safety_factor,dt_us,steps,verdict,series[{t_ms,stress_mpa,defl_mm}]}",
        lite: true,
    },
    ToolSpec {
        name: "lab.aero",
        group: "lab",
        summary: "气动弹性：涡脱频率与一阶频率的锁频风险、颤振动压裕度、水中附加质量、阻力弯曲应力。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "thickness_mm", ty: "number", required: false, default: "2", desc: "壁厚 mm" },
            ArgSpec { name: "a_m", ty: "number", required: false, default: "0.2", desc: "展向尺寸 m" },
            ArgSpec { name: "b_m", ty: "number", required: false, default: "0.2", desc: "特征尺寸 m（涡脱与阻力）" },
            ArgSpec { name: "f1_hz", ty: "number", required: false, default: "100", desc: "一阶固有频率 Hz" },
            ArgSpec { name: "wind_ms", ty: "number", required: false, default: "10", desc: "风速或水流速度 m/s" },
            ArgSpec { name: "submerged", ty: "bool", required: false, default: "0", desc: "1 = 浸在水中（算附加质量）" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id" },
            ArgSpec { name: "asset", ty: "string", required: false, default: "", desc: "给了就写 lab/aero.json" },
        ],
        returns: "{vortex_shed_hz,lock_in,flutter_margin,added_mass_kg,drag_stress_mpa,pass,verdict}",
        lite: true,
    },
    ToolSpec {
        name: "lab.rainflow",
        group: "lab",
        summary: "多轴雨流疲劳：4 点雨流计数 + Goodman 平均应力修正 + Basquin + Miner，输出损伤与寿命；可读 lab/load_history.csv 实测载荷。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: false, default: "", desc: "有 lab/load_history.csv 就读它（单列应力 MPa）" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id" },
            ArgSpec { name: "stress_amp_mpa", ty: "number", required: false, default: "40", desc: "无实测数据时生成正弦的幅值" },
            ArgSpec { name: "stress_mean_mpa", ty: "number", required: false, default: "0", desc: "正弦均值" },
            ArgSpec { name: "cycles_per_h", ty: "number", required: false, default: "3600", desc: "每小时循环数，用于换算小时寿命" },
        ],
        returns: "{cycles_detected,damage,life_h,max_equiv_amp_mpa,top_cycles,pass,verdict}",
        lite: true,
    },
    ToolSpec {
        name: "lab.shell",
        group: "lab",
        summary: "薄壁板格校核（真实壁厚）：四节点平板壳（膜 Q4 + Mindlin 板 Q4），给壁厚/板格尺寸/载荷算挠度、弯曲应力、安全系数与屈曲裕度。用来替代体素等效厚度那种偏刚的结果。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "thickness_mm", ty: "number", required: false, default: "2", desc: "真实壁厚 mm" },
            ArgSpec { name: "a_m", ty: "number", required: false, default: "0.15", desc: "板格边长 a（米）" },
            ArgSpec { name: "b_m", ty: "number", required: false, default: "0.15", desc: "板格边长 b（米）" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id" },
            ArgSpec { name: "bc", ty: "string", required: false, default: "clamp", desc: "边界：clamp 固支 / simply 简支 / free" },
            ArgSpec { name: "pressure_pa", ty: "number", required: false, default: "0", desc: "均布压力 Pa；不给则用 mass_kg×accel_g/面积" },
            ArgSpec { name: "accel_g", ty: "number", required: false, default: "0", desc: "过载 g，用于把质量折成压力" },
            ArgSpec { name: "mass_kg", ty: "number", required: false, default: "0", desc: "压在板上的质量 kg" },
            ArgSpec { name: "edge_load_n_m", ty: "number", required: false, default: "0", desc: "面内压缩线载荷 N/m，用于屈曲裕度" },
            ArgSpec { name: "nx", ty: "int", required: false, default: "8", desc: "x 向单元数（2–16）" },
            ArgSpec { name: "ny", ty: "int", required: false, default: "8", desc: "y 向单元数（2–16）" },
            ArgSpec { name: "asset", ty: "string", required: false, default: "", desc: "给了就写 lab/shell.json" },
        ],
        returns: "{pass,summary{max_defl_mm,max_stress_mpa,allow_stress_mpa,safety_factor,buckling_margin,buckling_n_cr},criteria,verdict}",
        lite: true,
    },
    ToolSpec {
        name: "lab.advanced",
        group: "lab",
        summary: "进阶判据（组二）：屈服裕度/塑性倒塌、螺栓群连接、热-应力耦合、Tsai-Wu 铺层、电池 I²R 电芯温度、插拔力与触点温升、PSD 随机振动寿命、接触侵入。缺参数的项标 skipped，不假装通过。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>，需先有 lab/fea.json" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id（强度/模量/CTE）" },
            ArgSpec { name: "bolts", ty: "number", required: false, default: "0", desc: "紧固件数量，0=跳过连接判据" },
            ArgSpec { name: "bolt_d_mm", ty: "number", required: false, default: "3", desc: "螺纹公称直径 mm" },
            ArgSpec { name: "bolt_grade", ty: "number", required: false, default: "8.8", desc: "螺栓性能等级（8.8 → 800 MPa）" },
            ArgSpec { name: "current_a", ty: "number", required: false, default: "0", desc: "工作电流 A，用于电芯与触点温升" },
            ArgSpec { name: "pack_mohm", ty: "number", required: false, default: "60", desc: "电池包内阻 mΩ" },
            ArgSpec { name: "contact_mohm", ty: "number", required: false, default: "0", desc: "触点接触电阻 mΩ" },
            ArgSpec { name: "insert_force_n", ty: "number", required: false, default: "0", desc: "插拔力 N（连接器限 50 N）" },
            ArgSpec { name: "psd_g2hz", ty: "number", required: false, default: "0", desc: "随机振动功率谱密度 g²/Hz" },
            ArgSpec { name: "q_factor", ty: "number", required: false, default: "10", desc: "共振放大 Q（PSD 用）" },
            ArgSpec { name: "contact_stiff_n_mm", ty: "number", required: false, default: "0", desc: "接触刚度 N/mm，用于侵入量" },
        ],
        returns: "{checked,failed,skipped,rows[{key,name,value,unit,pass,note}],conclusion,file}",
        lite: true,
    },
    ToolSpec {
        name: "asset.annotate",
        group: "lab",
        summary: "把有限元应力场折算回部位：每个部位的危险度、颜色、建议壁厚与改法，写入 analysis/hotspots.json，供 3D 视口着色与热点标记。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>，需先有 lab/fea.json" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id（取强度算安全系数）" },
            ArgSpec { name: "safety", ty: "number", required: false, default: "1.6", desc: "要求的安全系数，决定危险度基准" },
            ArgSpec { name: "scale", ty: "number", required: false, default: "0.1", desc: "资产单位到米的换算（与 lab.mass 一致）" },
        ],
        returns: "{asset,parts_mapped,flagged,grid,hotspots[{part_id,label,max_stress_mpa,safety_factor,danger,wall_now_mm,wall_suggest_mm,action,color}],file}",
        lite: true,
    },
    ToolSpec {
        name: "lab.estimate",
        group: "lab",
        summary: "量级预判（不是结论、不可交付）：只给尺寸/材料/画像先出质量、应力、温度、频率、跌落过载、屈曲、疲劳，让用户第一时间有个数。几何照样必须建，建完必须跑 lab.experiment 才算验过。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "size_m", ty: "string", required: false, default: "0.2,0.2,0.1", desc: "包围盒尺寸（米），三个数，如 0.25,0.12,0.08" },
            ArgSpec { name: "profile", ty: "string", required: false, default: "auto-part", desc: "产品画像 id，决定环境上限与阈值" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "材料 id" },
            ArgSpec { name: "mass_kg", ty: "number", required: false, default: "0", desc: "已知质量时直接给，否则按体积×实体率估" },
            ArgSpec { name: "wall_cells", ty: "int", required: false, default: "1", desc: "壳层数（0=实心）" },
            ArgSpec { name: "ribs", ty: "int", required: false, default: "0", desc: "加强筋条数" },
            ArgSpec { name: "cells", ty: "int", required: false, default: "6", desc: "估算网格（3–12）" },
        ],
        returns: "{pass,summary{size_m,mass_kg,safety_factor,max_temp_c,first_freq_hz,vib_ampl_g,buckling_margin,fatigue_life_h,drop_accel_g},criteria,advice[{key,what,action}],conclusion,verdict,limits}",
        lite: true,
    },
    ToolSpec {
        name: "lab.experiment",
        group: "lab",
        summary: "Agent 侧单入口：一次跑完「产品画像 → 定强分支树 → 自动返工 → 六向有限元 → 混合环境 → 证据链」，只回紧凑结论与超限项（云图/曲线请再单独调 lab.fea / lab.mix）。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "profile", ty: "string", required: false, default: "", desc: "产品画像 id（会写进该资产）；留空用已存的或按元数据自动识别" },
            ArgSpec { name: "material", ty: "string", required: false, default: "aluminum6061", desc: "起始材料" },
            ArgSpec { name: "scale", ty: "number", required: false, default: "0.1", desc: "1 资产单位 = 多少米" },
            ArgSpec { name: "cells", ty: "int", required: false, default: "8", desc: "返工阶段有限元网格（4–12）" },
            ArgSpec { name: "mix_cells", ty: "int", required: false, default: "6", desc: "混合阶段网格（3–10，越小越快）" },
            ArgSpec { name: "wall_cells", ty: "int", required: false, default: "0", desc: "起始壳体层数" },
            ArgSpec { name: "ribs", ty: "int", required: false, default: "0", desc: "起始加强筋条数" },
            ArgSpec { name: "max_attempts", ty: "int", required: false, default: "6", desc: "返工最多试几档" },
        ],
        returns: "{asset,solver,pass,steps[{step,ok,detail}],summary{profile,material,wall_cells,ribs,mass_kg,fea,mix,violation_count},violations,files,verdict}",
        lite: true,
    },
    ToolSpec {
        name: "lab.evidence",
        group: "lab",
        summary: "证据链汇总：把 spec（分支树）/ fea / rework / mix 四份结果折成一张过没过表，写 lab/evidence.json，缺哪项直接列出来。",
        safety: Safety::WritesFs,
        args: &[ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" }],
        returns: "{asset,pass,checked,total,missing[],items[{key,label,present,pass,file,detail}],attach,verdict}",
        lite: false,
    },
    ToolSpec {
        name: "skill.list",
        group: "skill",
        summary: "列出技能（把工具编排成的工程流程），按 domain 分组，并标出缺插件/占位符错误的技能。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec {
            name: "domain",
            ty: "string",
            required: false,
            default: "",
            desc: "只看某个领域，如 generic / handheld / rotorcraft",
        }],
        returns: "{total,groups:[{domain,skills:[…]}],broken:[…]}",
        lite: false,
    },
    ToolSpec {
        name: "skill.get",
        group: "skill",
        summary: "看一个技能的完整定义：输入契约、步骤、验收口径、校验问题。运行前先看这个。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec {
            name: "id",
            ty: "string",
            required: true,
            default: "",
            desc: "技能 id，如 generic.make-product",
        }],
        returns: "{id,name,inputs,steps,expects,gates,ok,problems}",
        lite: false,
    },
    ToolSpec {
        name: "skill.run",
        group: "skill",
        summary: "按顺序执行技能步骤（会写文件/起进程），逐步返回耗时与结果，最后核对产物是否生成。",
        safety: Safety::Executes,
        args: &[
            ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "技能 id" },
            ArgSpec { name: "domain", ty: "string", required: false, default: "", desc: "仅用于筛选提示，运行时可省略" },
        ],
        returns: "{skill,ok,seconds,vars,steps:[{id,tool,ok,ms,data|error}],artifacts:[{path,exists}],gates,hint}",
        lite: false,
    },
    ToolSpec {
        name: "team.state",
        group: "team",
        summary: "团队快照：成员与当前岗位、岗位先验、每个 agent 的信箱积压、信封状态计数。",
        safety: Safety::ReadOnly,
        args: A_TEAM_EMPTY,
        returns: "{project,agents[],slots[],mail{agent:{inbox,processing,done,dead}},mail_backlog,events{},dirs{}}",
        lite: false,
    },
    ToolSpec {
        name: "team.agent.hire",
        group: "team",
        summary: "招一个 agent 并直接上岗：自动取昵称、生成确定性头像、写岗位履历。",
        safety: Safety::WritesFs,
        args: A_TEAM_HIRE,
        returns: "{agent:{agent_id,name,role_title,display,avatar,capabilities,slot},hint}",
        lite: false,
    },
    ToolSpec {
        name: "team.slot.assign",
        group: "team",
        summary: "调岗：关闭旧岗位记录、写新岗位与理由，返回该 agent 的完整履历。",
        safety: Safety::WritesFs,
        args: A_TEAM_ASSIGN,
        returns: "{agent:{...},history:[{slot_key,from_at,to_at,reason,active}]}",
        lite: false,
    },
    ToolSpec {
        name: "event.push",
        group: "team",
        summary: "手写事件信封投放：校验 kind/优先级、算去重键、落 .tuzhu/events，再投到收件人信箱。",
        safety: Safety::WritesFs,
        args: A_EVENT_PUSH,
        returns: "{event_id,kind,priority,status,path,mailbox,duplicate,duplicate_of?}",
        lite: false,
    },
    ToolSpec {
        name: "event.list",
        group: "team",
        summary: "按类型/状态列事件信封索引（真源是文件，库只做索引）。",
        safety: Safety::ReadOnly,
        args: A_EVENT_LIST,
        returns: "{project,count,events:[{event_id,kind,source_type,priority,status,path,received_at}]}",
        lite: false,
    },
    ToolSpec {
        name: "mailbox.list",
        group: "team",
        summary: "列信箱：默认 inbox，可指定 processing/done/dead；顺带把超时的 processing 退回 inbox。",
        safety: Safety::ReadOnly,
        args: A_MAIL_LIST,
        returns: "{agent,state,total,count,items:[{agent_id,event_id,kind,title,priority,status,file,mtime}]}",
        lite: false,
    },
    ToolSpec {
        name: "mailbox.claim",
        group: "team",
        summary: "认领一封信：inbox 改名到 processing（原子、幂等），返回信封全文。",
        safety: Safety::WritesFs,
        args: A_MAIL_CLAIM,
        returns: "{agent,event_id,file,envelope{...}}",
        lite: false,
    },
    ToolSpec {
        name: "mailbox.done",
        group: "team",
        summary: "结掉一封信：processing → done，结果写回信封并更新索引。",
        safety: Safety::WritesFs,
        args: A_MAIL_DONE,
        returns: "{agent,event_id,file}",
        lite: false,
    },
    ToolSpec {
        name: "msg.send",
        group: "team",
        summary: "发一条群消息或私聊：校验参与者与限流，追加写 JSONL，索引落库。",
        safety: Safety::WritesFs,
        args: A_MSG_SEND,
        returns: "{room,path,message:{msg_id,room,at,sender,body,refs,visibility}}",
        lite: false,
    },
    ToolSpec {
        name: "msg.list",
        group: "team",
        summary: "按可见性过滤地读消息：owner 全可见，主策划全可见，队员只看群与自己参与的私聊。",
        safety: Safety::ReadOnly,
        args: A_MSG_LIST,
        returns: "{room,reader,count,total,has_more,messages:[…]}",
        lite: false,
    },
    ToolSpec {
        name: "msg.rooms",
        group: "team",
        summary: "可见房间清单：群聊恒在，私聊按参与者/主策划/本人过滤，带最近时间。",
        safety: Safety::ReadOnly,
        args: A_MSG_ROOMS,
        returns: "{reader,rooms:[{room,kind,participants,last_at}]}",
        lite: false,
    },
    ToolSpec {
        name: "plan.cycle",
        group: "team",
        summary: "主策划跑一轮：按优先级认领信封 → 组装上下文 → 出 plan.json → 打分派活投队员信箱 → 按需开征集/会议。",
        safety: Safety::WritesFs,
        args: A_PLAN_CYCLE,
        returns: "{empty,cycle_id,event_id,verdict,plan,plan_path,dispatched,warnings[],opinion}",
        lite: false,
    },
    ToolSpec {
        name: "plan.result",
        group: "team",
        summary: "队员交结果：写 results/<task>.json、更新任务状态、检测跨任务数字冲突；任务全齐就关 cycle。",
        safety: Safety::WritesFs,
        args: A_PLAN_RESULT,
        returns: "{task_id,cycle_id,state,cycle_state,results_path,conflicts[],outcome}",
        lite: false,
    },
    ToolSpec {
        name: "plan.state",
        group: "team",
        summary: "计划快照：最近 cycle、正在跑的 cycle、任务状态计数与目录位置。",
        safety: Safety::ReadOnly,
        args: A_PLAN_STATE,
        returns: "{project,cycles{count,cycles[]},running[],tasks{},dirs{}}",
        lite: false,
    },
    ToolSpec {
        name: "opinion.collect",
        group: "team",
        summary: "开一轮快速征集：写 opinions.json 并给目标投征集信；彼此不可见，超时未回记 abstain。",
        safety: Safety::Executes,
        args: A_OPINION_COLLECT,
        returns: "{poll_id,cycle_id,mode,targets[],deadline,path}",
        lite: false,
    },
    ToolSpec {
        name: "opinion.submit",
        group: "team",
        summary: "队员提交征集意见：立场 + ≤200 字理由 + 置信度；同一人重复提交覆盖旧值。",
        safety: Safety::WritesFs,
        args: A_OPINION_SUBMIT,
        returns: "{cycle_id,item,count}",
        lite: false,
    },
    ToolSpec {
        name: "opinion.close",
        group: "team",
        summary: "关闭快速征集：给未回的人补 abstain、写分歧摘要并落 opinions 统计。",
        safety: Safety::WritesFs,
        args: A_OPINION_CLOSE,
        returns: "{already,opinions,path}",
        lite: false,
    },
    ToolSpec {
        name: "meeting.open",
        group: "team",
        summary: "开公开会议：校验 24 小时不重复、轮次 ≤2，写 meeting.json 并列出参与者。",
        safety: Safety::WritesFs,
        args: A_MEETING_OPEN,
        returns: "{meeting,path}",
        lite: false,
    },
    ToolSpec {
        name: "meeting.close",
        group: "team",
        summary: "关闭会议：必须同时给出决议/待决/待定三类，校验轮次上限，同步写 opinions.json。",
        safety: Safety::WritesFs,
        args: A_MEETING_CLOSE,
        returns: "{meeting,opinions_path}",
        lite: false,
    },
    ToolSpec {
        name: "decision.create",
        group: "team",
        summary: "出一张决定卡：校验意见/主策划意见/分歧/默认项，按 3 次规则标「沿用」，安全阀四类永不自动。",
        safety: Safety::WritesFs,
        args: A_DECISION_CREATE,
        returns: "{decision_id,decision_key,state,default,auto_replay,hits,last_opt,standing_order,due,path}",
        lite: false,
    },
    ToolSpec {
        name: "decision.decide",
        group: "team",
        summary: "你的裁决回写：采纳/改选项/批注/以后都这样/撤销；「改」会清零该 key 的计数。",
        safety: Safety::WritesFs,
        args: A_DECISION_DECIDE,
        returns: "{decision_id,state,option,change,decision_key,hits,last_opt,auto_replay}",
        lite: false,
    },
    ToolSpec {
        name: "decision.pool",
        group: "team",
        summary: "决定池：待决 / 已决 / 自动沿用 / 已撤销四列，过期卡自动标 expired 并入已撤销。",
        safety: Safety::ReadOnly,
        args: A_DECISION_POOL,
        returns: "{counts{pending,decided,auto,revoked},columns{...},filter}",
        lite: false,
    },
    ToolSpec {
        name: "schedule.list",
        group: "team",
        summary: "定时任务清单：表达式、下次时间、上次结果、连续失败数；真源是 config/schedules.json。",
        safety: Safety::ReadOnly,
        args: A_SCHEDULE_EMPTY,
        returns: "{project,path,count,jobs[{id,name,expr,tool,args,enabled,next_run,last_run,fail_count,last}],running}",
        lite: false,
    },
    ToolSpec {
        name: "schedule.save",
        group: "team",
        summary: "新增/编辑/启停/删除定时任务；保存即生效，next_run_at 立刻重算。",
        safety: Safety::WritesFs,
        args: A_SCHEDULE_SAVE,
        returns: "{id,name,expr,tool,args,enabled,next_run,last_run,fail_count,saved,created,path}",
        lite: false,
    },
    ToolSpec {
        name: "schedule.run",
        group: "team",
        summary: "立刻跑一次定时任务：结果封成 schedule 信封投主策划，连续失败 3 次自动停用并出卡。",
        safety: Safety::Executes,
        args: A_SCHEDULE_RUN,
        returns: "{job_id,ok,event_id,priority,relevance,ms,fail_count,disabled,next_run,last_path}",
        lite: false,
    },
    ToolSpec {
        name: "schedule.tick",
        group: "team",
        summary: "内部用：挑一个到点的任务跑。服务端每 15 秒调一次，同一时刻最多 1 个在跑。",
        safety: Safety::Executes,
        args: A_SCHEDULE_EMPTY,
        returns: "{ran,due,job?,note?,result?}",
        lite: false,
    },
    ToolSpec {
        name: "thread.context",
        group: "team",
        summary: "查一条群消息的前文关联包：实体、引用清单、分数与升级结论。",
        safety: Safety::ReadOnly,
        args: A_THREAD_CONTEXT,
        returns: "{found,path,context{msg_id,thread_id,entities,refs,top_score,decision}}",
        lite: false,
    },
    ToolSpec {
        name: "thread.list",
        group: "team",
        summary: "列某天某个聊天的关联日志（一行一条上下文包）。",
        safety: Safety::ReadOnly,
        args: A_THREAD_LIST,
        returns: "{chat_id,date,path,count,items[]}",
        lite: false,
    },
    ToolSpec {
        name: "thread.replay",
        group: "team",
        summary: "回放：重算某天关联结果并逐条比对，输出差异清单（同输入必须同输出）。",
        safety: Safety::ReadOnly,
        args: A_THREAD_REPLAY,
        returns: "{chat_id,date,checked,same,diffs[{msg_id,field,before,after}]}",
        lite: false,
    },
    ToolSpec {
        name: "channel.list",
        group: "team",
        summary: "授权板：通道清单（密钥掩码）、回调地址、最近投递状态。",
        safety: Safety::ReadOnly,
        args: A_CHANNEL_LIST,
        returns: "{project,count,channels[{id,kind,label,target,secret_ref,caps,enabled,callback,outbox}],outbox[]}",
        lite: false,
    },
    ToolSpec {
        name: "channel.save",
        group: "team",
        summary: "新增/编辑/启停/删除通道；secret 只写不读，落 %LOCALAPPDATA%\\tuzhu\\channels.json。",
        safety: Safety::WritesFs,
        args: A_CHANNEL_SAVE,
        returns: "{id,kind,label,caps,enabled,callback,secret_set,saved,created}",
        lite: false,
    },
    ToolSpec {
        name: "channel.test",
        group: "team",
        summary: "发一张测试卡到该通道的 outbox（正文留本地，只出摘要与回调说明）。",
        safety: Safety::Executes,
        args: A_CHANNEL_TEST,
        returns: "{channel_id,outbox_id,state,card,path,callback,ready,sign_hint}",
        lite: false,
    },
    ToolSpec {
        name: "stats.team",
        group: "team",
        summary: "统计与岗位绩效排行：完成率/一次通过/成本/采纳率加权，样本 <5 标样本不足。",
        safety: Safety::ReadOnly,
        args: A_STATS,
        returns: "{slots[{slot_key,title,holders,agents[],best}],funnel,talk,cost}",
        lite: false,
    },
];

struct Reg {
    tools: Vec<ToolSpec>,
    /// 工具名 → 插件下标（内建工具不在表里）
    owner: HashMap<&'static str, usize>,
    plugins: Vec<PluginInfo>,
    routes: Vec<Route>,
    hints: Vec<&'static str>,
}

static REG: OnceLock<Reg> = OnceLock::new();

fn builtin_reg() -> Reg {
    Reg {
        tools: BUILTIN.to_vec(),
        owner: HashMap::new(),
        plugins: Vec::new(),
        routes: Vec::new(),
        hints: Vec::new(),
    }
}

/// 启动时调用一次：扫描并加载插件。失败只打日志，不影响内核启动。
pub fn init(root: &Path) {
    if REG.get().is_some() {
        return;
    }
    let _ = REG.set(build(root));
}

fn build(root: &Path) -> Reg {
    let mut reg = builtin_reg();
    for exe in plugin::discover(root) {
        match plugin::describe(&exe) {
            Ok(d) => {
                let mut info = d.info;
                let (tools, routes) = (d.tools, d.routes);
                let idx = reg.plugins.len();
                let mut added = 0usize;
                for t in tools {
                    if reg.tools.iter().any(|x| x.name == t.name) {
                        eprintln!("[plugin] {} 的工具 {} 与内核重名，已跳过", info.name, t.name);
                        continue;
                    }
                    reg.owner.insert(t.name, idx);
                    reg.tools.push(t);
                    added += 1;
                }
                info.tool_count = added;
                if !info.system_hint.is_empty() {
                    reg.hints.push(info.system_hint);
                }
                for mut r in routes {
                    r.owner = idx;
                    reg.routes.push(r);
                }
                eprintln!("[plugin] 已加载 {}（{} 个工具）", info.name, added);
                reg.plugins.push(info);
            }
            Err(e) => eprintln!("[plugin] {} 跳过：{}", exe.display(), e),
        }
    }
    reg
}

fn reg() -> &'static Reg {
    REG.get_or_init(builtin_reg)
}

pub fn all() -> &'static [ToolSpec] {
    &reg().tools
}

pub fn find(name: &str) -> Option<&'static ToolSpec> {
    reg().tools.iter().find(|t| t.name == name)
}

/// 该工具属于哪个插件；None = 内核内建。
pub fn owner_of(name: &str) -> Option<usize> {
    reg().owner.get(name).copied()
}

pub fn plugin_at(idx: usize) -> Option<&'static PluginInfo> {
    reg().plugins.get(idx)
}

pub fn plugins() -> &'static [PluginInfo] {
    &reg().plugins
}

/// 按 `METHOD + path` 找插件声明的 HTTP 路由。
pub fn route(method: &str, path: &str) -> Option<&'static Route> {
    reg()
        .routes
        .iter()
        .find(|r| r.method == method && r.path == path)
}

/// 插件自带的系统提示附加段（领域默认值、推荐工具顺序等）。
pub fn system_hints() -> &'static [&'static str] {
    &reg().hints
}

pub fn tools_json() -> Json {
    let r = reg();
    let mut arr = Vec::new();
    for t in &r.tools {
        let mut o = t.json();
        if let Some(i) = r.owner.get(t.name) {
            if let Some(p) = r.plugins.get(*i) {
                o.set("plugin", Json::Str(p.name.clone()));
            }
        }
        arr.push(o);
    }
    Json::Arr(arr)
}

pub fn plugins_json() -> Json {
    let mut arr = Vec::new();
    for p in &reg().plugins {
        let mut o = Json::obj();
        o.set("name", Json::Str(p.name.clone()));
        o.set("version", Json::Str(p.version.clone()));
        o.set("description", Json::Str(p.description.clone()));
        o.set("exe", Json::Str(p.exe.display().to_string()));
        o.set("tools", Json::Num(p.tool_count as f64));
        arr.push(o);
    }
    Json::Arr(arr)
}

/// 把调用转给插件进程。
pub fn call_plugin(
    root: &Path,
    idx: usize,
    tool: &str,
    args: &HashMap<String, String>,
) -> Result<Json, ToolError> {
    match reg().plugins.get(idx) {
        Some(p) => plugin::call(root, &p.exe, tool, args),
        None => Err(ToolError::new("plugin", format!("插件下标 {} 不存在", idx))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn builtin_names_are_unique() {
        let mut seen = HashSet::new();
        for t in BUILTIN {
            assert!(seen.insert(t.name), "重复工具名: {}", t.name);
        }
    }

    #[test]
    fn every_builtin_found() {
        for t in BUILTIN {
            assert!(find(t.name).is_some());
        }
    }
}
