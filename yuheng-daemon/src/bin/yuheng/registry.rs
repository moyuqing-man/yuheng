//! 工具注册表（内核侧）：内建表只放通用能力，领域能力由插件在启动时注入。
//!
//! 结构上分两层：
//! 1. `BUILTIN`：编译期常量表（fs / agent / audit / rag / mcp）；
//! 2. 运行时插件表：扫描 `yuheng-*.exe`，读它们的 `describe` 输出，
//!    把字符串 `Box::leak` 成静态串后追加进来。
//!
//! CLI、HTTP、模型 tool-call 仍然只读这一张表，调用方拿到的都是
//! `&'static ToolSpec`，和拆分前一致。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

use yuheng_daemon::json::Json;
pub use yuheng_daemon::spec::{ArgSpec, Safety, ToolSpec};
use yuheng_daemon::error::ToolError;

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
    ArgSpec { name: "session", ty: "string", required: false, default: "main", desc: "会话名，决定对话文件 <工作区>/.yuheng/sessions/<session>.json" },
    ArgSpec { name: "approve", ty: "bool", required: false, default: "", desc: "1 = 批准挂起的写/执行工具" },
    ArgSpec { name: "deny", ty: "bool", required: false, default: "", desc: "1 = 拒绝挂起的工具" },
    ArgSpec { name: "max_steps", ty: "int", required: false, default: "6", desc: "最多几轮工具调用" },
];

const A_FILE: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "相对项目根的路径" },
    ArgSpec { name: "max_bytes", ty: "int", required: false, default: "65536", desc: "最多读取字节数" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；读 .yuheng/team/dm 时用于可见性守卫" },
];

const A_FS_WRITE: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "相对项目根的路径，禁止 .. 越界" },
    ArgSpec { name: "content", ty: "string", required: true, default: "", desc: "完整文件内容（UTF-8）" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；写 .yuheng/team/dm 时用于可见性守卫" },
    ArgSpec { name: "allow_scope", ty: "bool", required: false, default: "false", desc: "1 = 明确越界写入 docs/tools/sandbox 或新顶层目录（默认拒绝，需审批）" },
];

const A_LIST: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: false, default: ".", desc: "目录，默认项目根" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "200", desc: "最多条目" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；列 .yuheng/team/dm 时用于可见性守卫" },
];

/* ---------------------------- M1 核心手脚 ---------------------------- */

const A_FS_EDIT: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "相对项目根的文件路径" },
    ArgSpec { name: "old_string", ty: "string", required: true, default: "", desc: "要被替换的原文，必须与文件完全一致" },
    ArgSpec { name: "new_string", ty: "string", required: true, default: "", desc: "替换成什么；删掉就传空串" },
    ArgSpec { name: "replace_all", ty: "bool", required: false, default: "false", desc: "1 = 替换全部命中；默认要求唯一命中" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；写 .yuheng/team/dm 时用于可见性守卫" },
];

const A_FS_GREP: &[ArgSpec] = &[
    ArgSpec { name: "pattern", ty: "string", required: true, default: "", desc: "正则：支持 . * + ? {m,n} [] [^] \\d \\w \\s ^ $ \\b 与 (|)" },
    ArgSpec { name: "path", ty: "string", required: false, default: ".", desc: "只在这个目录/文件里找" },
    ArgSpec { name: "glob", ty: "string", required: false, default: "", desc: "文件名过滤，如 *.rs / **/*.ts" },
    ArgSpec { name: "case_sensitive", ty: "bool", required: false, default: "true", desc: "false = 忽略大小写" },
    ArgSpec { name: "context", ty: "int", required: false, default: "0", desc: "每条命中带几行上下文（0–5）" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "100", desc: "最多几条命中（1–500）" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；读 .yuheng/team/dm 时用于可见性守卫" },
];

const A_FS_GLOB: &[ArgSpec] = &[
    ArgSpec { name: "pattern", ty: "string", required: true, default: "", desc: "通配：* 不跨目录、** 跨层、? 单字符，如 **/*.rs" },
    ArgSpec { name: "path", ty: "string", required: false, default: ".", desc: "搜索起点目录" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "200", desc: "最多返回几个" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；列 .yuheng/team/dm 时用于可见性守卫" },
];

const A_FS_MV: &[ArgSpec] = &[
    ArgSpec { name: "from", ty: "string", required: true, default: "", desc: "源路径（相对项目根，必须存在）" },
    ArgSpec { name: "to", ty: "string", required: true, default: "", desc: "目标路径（必须不存在）" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；移动 .yuheng/team/dm 时用于可见性守卫" },
];

const A_FS_RM: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "要删的文件或空目录（相对项目根）" },
    ArgSpec { name: "recursive", ty: "bool", required: false, default: "false", desc: "1 = 连目录内容一起删（逐个文件先备份）" },
    ArgSpec { name: "reader", ty: "string", required: false, default: "", desc: "调用者 agent_id；删 .yuheng/team/dm 时用于可见性守卫" },
];

const A_FS_MKDIR: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "要建的目录（相对项目根，支持多级，如 labs/试水）" },
    ArgSpec { name: "allow_scope", ty: "bool", required: false, default: "false", desc: "1 = 明确越界新建 docs/tools/sandbox 或新顶层目录（默认拒绝，需审批）" },
];

const A_WEB_SEARCH: &[ArgSpec] = &[
    ArgSpec { name: "query", ty: "string", required: true, default: "", desc: "搜索关键词（中文/英文都可以）" },
    ArgSpec { name: "count", ty: "int", required: false, default: "8", desc: "返回几条结果（1–20）" },
    ArgSpec { name: "engine", ty: "string", required: false, default: "auto", desc: "auto / bing / ddg；默认先必应再 DuckDuckGo" },
];

const A_WEB_FETCH: &[ArgSpec] = &[
    ArgSpec { name: "url", ty: "string", required: true, default: "", desc: "要读的公开网页地址（http/https）" },
    ArgSpec { name: "max_chars", ty: "int", required: false, default: "6000", desc: "正文最多返回多少字符（500–20000）" },
];

const A_SHELL_RUN: &[ArgSpec] = &[
    ArgSpec { name: "cmd", ty: "string", required: true, default: "", desc: "要跑的命令行，如 cargo test --bin yuheng" },
    ArgSpec { name: "cwd", ty: "string", required: false, default: ".", desc: "工作目录（必须在项目根内）" },
    ArgSpec { name: "timeout_ms", ty: "int", required: false, default: "60000", desc: "超时毫秒（1000–600000），超时杀进程树" },
    ArgSpec { name: "background", ty: "bool", required: false, default: "false", desc: "1 = 不等待，立刻返回 task_id" },
    ArgSpec { name: "net", ty: "bool", required: false, default: "false", desc: "1 = 允许联网；默认断网" },
];

const A_SHELL_STATUS: &[ArgSpec] = &[
    ArgSpec { name: "task_id", ty: "string", required: false, default: "", desc: "后台任务 id；留空则列最近的任务" },
    ArgSpec { name: "action", ty: "string", required: false, default: "status", desc: "status 查状态 / stop 停止" },
    ArgSpec { name: "offset", ty: "int", required: false, default: "0", desc: "增量读日志的起始字符位置" },
];

const A_TODO_SET: &[ArgSpec] = &[
    ArgSpec { name: "items", ty: "string", required: false, default: "", desc: "整表替换：JSON 数组，如 [\"读项目\",{\"text\":\"出方案\",\"status\":\"in_progress\"}]" },
    ArgSpec { name: "text", ty: "string", required: false, default: "", desc: "只追加一条时用" },
    ArgSpec { name: "status", ty: "string", required: false, default: "pending", desc: "pending / in_progress / done" },
    ArgSpec { name: "session", ty: "string", required: false, default: "main", desc: "会话名（agent 内自动带上）" },
];

const A_TODO_GET: &[ArgSpec] = &[
    ArgSpec { name: "session", ty: "string", required: false, default: "main", desc: "会话名（agent 内自动带上）" },
];

const A_TOOL_SEARCH: &[ArgSpec] = &[
    ArgSpec { name: "query", ty: "string", required: true, default: "", desc: "关键词，如 pcb / 仿真 / 固件；留空按组列出" },
    ArgSpec { name: "category", ty: "string", required: false, default: "", desc: "只看某一组，如 lab / hardware" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "8", desc: "最多几条（1–40）" },
];

const A_TOOL_LOAD: &[ArgSpec] = &[
    ArgSpec { name: "tools", ty: "string", required: true, default: "", desc: "要挂载的工具名：JSON 数组或逗号分隔" },
];

const A_TOOL_UNLOAD: &[ArgSpec] = &[
    ArgSpec { name: "tools", ty: "string", required: false, default: "", desc: "要释放的工具名；留空 = 清空本会话已挂载的领域工具" },
];

const A_TOOL_CALL: &[ArgSpec] = &[
    ArgSpec { name: "tool", ty: "string", required: true, default: "", desc: "目标工具规范名，如 lab.estimate" },
    ArgSpec { name: "args", ty: "string", required: false, default: "{}", desc: "目标工具的参数 JSON 对象" },
];

const A_MEMORY_ADD: &[ArgSpec] = &[
    ArgSpec { name: "text", ty: "string", required: true, default: "", desc: "要记住的一条事实/偏好" },
];

const A_TASK_EXPLORE: &[ArgSpec] = &[
    ArgSpec { name: "question", ty: "string", required: true, default: "", desc: "要查清的问题（越具体越好）" },
    ArgSpec { name: "max_steps", ty: "int", required: false, default: "4", desc: "子代理最多几步只读调用（1–8）" },
];

const A_TASK_ORCH: &[ArgSpec] = &[
    ArgSpec { name: "goal", ty: "string", required: true, default: "", desc: "要拆给多个子代理查证并汇总的目标（越具体越好）" },
    ArgSpec { name: "max_tasks", ty: "int", required: false, default: "3", desc: "最多几个子任务（1–4）" },
    ArgSpec { name: "max_steps", ty: "int", required: false, default: "3", desc: "每个子代理最多几步只读调用（1–5）" },
];

const A_TOOL_CREATE: &[ArgSpec] = &[
    ArgSpec { name: "name", ty: "string", required: true, default: "", desc: "工具短名：小写字母开头，只用 a-z 0-9 _，如 count_logs" },
    ArgSpec { name: "title", ty: "string", required: false, default: "", desc: "展示标题（默认用 name）" },
    ArgSpec { name: "description", ty: "string", required: true, default: "", desc: "做什么（入库标准必填，写进它的工具说明）" },
    ArgSpec { name: "when", ty: "string", required: true, default: "", desc: "什么时候该用它（入库标准必填）" },
    ArgSpec { name: "not_for", ty: "string", required: true, default: "", desc: "什么时候不该用/哪里不适用（入库标准必填）" },
    ArgSpec { name: "outputs", ty: "string", required: true, default: "", desc: "输出什么、什么格式（入库标准必填）" },
    ArgSpec { name: "interpreter", ty: "string", required: false, default: "powershell", desc: "脚本解释器：powershell / python / node / cmd" },
    ArgSpec { name: "params", ty: "string", required: false, default: "[]", desc: "参数 JSON 数组 [{\"name\":\"path\",\"type\":\"string\",\"required\":true,\"desc\":\"...\"}]；每个参数必须有 desc；无参数传 []" },
    ArgSpec { name: "examples", ty: "string", required: true, default: "", desc: "验收示例 JSON 数组（至少 1 条）：[{\"args\":{...},\"expect\":\"期望输出关键字\"}]" },
    ArgSpec { name: "code", ty: "string", required: true, default: "", desc: "脚本源码：从 YUHENG_ARGS 读参数 JSON（也收到 --key value）；结果打印到 stdout，成功退出码 0" },
    ArgSpec { name: "version", ty: "string", required: false, default: "1.0.0", desc: "版本 semver（默认 1.0.0）" },
    ArgSpec { name: "category", ty: "string", required: false, default: "general", desc: "分类（默认 general，如 text/data/file）" },
    ArgSpec { name: "rollback", ty: "string", required: false, default: "", desc: "回滚到历史版本：1/prev=上一版，或历史时间戳（见 tool.list 的 history_count；回滚只需 name + rollback，其余字段可省）" },
];

const A_TOOL_LIST: &[ArgSpec] = &[
    ArgSpec { name: "template", ty: "bool", required: false, default: "false", desc: "1 = 返回自制工具入库标准与模板（不列工具）" },
];

const A_TOOL_RATE: &[ArgSpec] = &[
    ArgSpec { name: "name", ty: "string", required: true, default: "", desc: "工具名，如 local.count_logs" },
    ArgSpec { name: "score", ty: "number", required: true, default: "", desc: "评分 1–5（5=很好用），均分取所有评分的算术平均" },
    ArgSpec { name: "good", ty: "string", required: false, default: "", desc: "好用在哪（可选，记进反馈）" },
    ArgSpec { name: "bad", ty: "string", required: false, default: "", desc: "哪里不好用/有问题（可选）" },
    ArgSpec { name: "not_for", ty: "string", required: false, default: "", desc: "哪里不适用（可选，追加记录到反馈）" },
    ArgSpec { name: "task", ty: "string", required: false, default: "", desc: "本次用它的任务说明（可选）" },
];

const A_SKILL_CREATE: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "技能 id，形如 domain.verb（小写字母/数字/下划线，至少一个点），如 log.analyze" },
    ArgSpec { name: "name", ty: "string", required: true, default: "", desc: "技能名" },
    ArgSpec { name: "summary", ty: "string", required: true, default: "", desc: "一句话说明（≤120 字，会进系统提示的技能摘要）" },
    ArgSpec { name: "when", ty: "string", required: true, default: "", desc: "什么时候该用这个技能（必填）" },
    ArgSpec { name: "not_for", ty: "string", required: true, default: "", desc: "什么时候不该用/哪里不适用（入库标准必填）" },
    ArgSpec { name: "steps", ty: "string", required: true, default: "", desc: "步骤 JSON 数组：[{\"id\":\"s1\",\"tool\":\"local.count_lines\",\"args\":{\"path\":\"${dir}\"},\"desc\":\"这一步做什么\"}]；每步必须写 desc；tool 为注册表工具或 local.<name>" },
    ArgSpec { name: "expects", ty: "string", required: true, default: "", desc: "验收判据：期望产物相对路径，逗号分隔或 JSON 数组（如 out/report.md）" },
    ArgSpec { name: "tools", ty: "string", required: false, default: "", desc: "可选：技能自带的工具 JSON 数组（每项符合 tool.create 入库标准），先入库后 steps 即可引用 local.<name>" },
    ArgSpec { name: "inputs", ty: "string", required: false, default: "", desc: "输入 JSON 数组 [{\"name\":\"dir\",\"type\":\"string\",\"required\":true,\"default\":\"\",\"desc\":\"...\"}]；留空从步骤里的 ${占位符} 自动推断" },
    ArgSpec { name: "hint", ty: "string", required: false, default: "", desc: "给模型的使用提示（可选）" },
    ArgSpec { name: "domain", ty: "string", required: false, default: "generic", desc: "领域名（默认 generic）" },
];

const A_PLUGIN_CREATE: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "插件 id：小写字母开头，只用 a-z 0-9 _，2–32 字符（如 logkit）" },
    ArgSpec { name: "name", ty: "string", required: false, default: "", desc: "插件名（创建时必填；回滚可省）" },
    ArgSpec { name: "description", ty: "string", required: false, default: "", desc: "这个插件解决什么（创建时必填；回滚可省）" },
    ArgSpec { name: "version", ty: "string", required: false, default: "1.0.0", desc: "版本 semver（默认 1.0.0）" },
    ArgSpec { name: "category", ty: "string", required: false, default: "general", desc: "分类（默认 general）" },
    ArgSpec { name: "tools", ty: "string", required: false, default: "[]", desc: "插件包含的工具 JSON 数组（每项符合 tool.create 入库标准：description/when/not_for/outputs/params/examples/code）" },
    ArgSpec { name: "skills", ty: "string", required: false, default: "[]", desc: "插件包含的技能 JSON 数组（每项符合 skill.create 入库标准：id/name/summary/when/not_for/steps/expects）；可引用同插件的 local.<name>" },
    ArgSpec { name: "rollback", ty: "string", required: false, default: "", desc: "回滚插件到历史版本：1/prev=上一版，或历史时间戳（只给 id + rollback 即可，按归档里的 tools/skills 定义重新入库）" },
];

const A_PLUGIN_SELF: &[ArgSpec] = &[
    ArgSpec { name: "template", ty: "bool", required: false, default: "false", desc: "1 = 返回插件入库标准与模板（不列插件）" },
];

const A_IMAGE_INFO: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "图片路径（相对项目根，如 sandbox/uploads/a.png）" },
];

const A_IMAGE_DESCRIBE: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "项目内图片路径（png/jpg/jpeg/webp/gif/bmp，≤4MB）" },
    ArgSpec { name: "mode", ty: "string", required: false, default: "auto", desc: "auto=文字+描述 / describe=画面描述 / ocr=逐字提取文字" },
    ArgSpec { name: "prompt", ty: "string", required: false, default: "", desc: "自定义提示词（可选，覆盖 mode 的默认提示）" },
];

const A_CODE_INDEX: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: false, default: ".", desc: "要索引的目录或文件（相对项目根，默认整个项目）" },
    ArgSpec { name: "max_files", ty: "int", required: false, default: "4000", desc: "最多索引多少个源码文件（1–20000）" },
];

const A_CODE_SEARCH: &[ArgSpec] = &[
    ArgSpec { name: "query", ty: "string", required: true, default: "", desc: "符号名或文件路径关键字（如 helper / Engine / config）" },
    ArgSpec { name: "kind", ty: "string", required: false, default: "", desc: "只看某类符号：fn / struct / class / interface / enum / mod / type / const / file" },
    ArgSpec { name: "lang", ty: "string", required: false, default: "", desc: "只看某语言：rust / python / javascript / typescript / go / c / cpp / java / csharp …" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "20", desc: "最多返回几条（1–100）" },
];

const A_CODE_OUTLINE: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "单个源码文件路径（相对项目根）" },
];

const A_CODE_DIAG: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: false, default: ".", desc: "源码文件（.rs/.py/.js）或 Rust 工程目录" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "30", desc: "最多返回多少条诊断（1–200）" },
    ArgSpec { name: "timeout_ms", ty: "int", required: false, default: "45000", desc: "最长时间毫秒（3000–300000）" },
];

const A_TEST_RUN: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: false, default: ".", desc: "测试目录或单个测试文件（相对项目根，默认整个工程目录）" },
    ArgSpec { name: "framework", ty: "string", required: false, default: "auto", desc: "auto / cargo / pytest / unittest / node / go；auto 按工程标记识别" },
    ArgSpec { name: "filter", ty: "string", required: false, default: "", desc: "只跑匹配的用例（cargo 测试名 / pytest -k / node --test-name-pattern / go -run）" },
    ArgSpec { name: "timeout_ms", ty: "int", required: false, default: "180000", desc: "最长时间毫秒（3000–600000），超时杀进程树" },
];

const A_DOC_READ: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "文档路径（相对项目根；支持 md/txt/html/json/csv/xml/docx/xlsx/pptx/pdf）" },
    ArgSpec { name: "max_chars", ty: "int", required: false, default: "12000", desc: "最多返回多少字符（500–60000）" },
];

const A_DOC_RENDER: &[ArgSpec] = &[
    ArgSpec { name: "path", ty: "string", required: true, default: "", desc: "输出文件路径（相对项目根，如 docs/report.pdf）" },
    ArgSpec { name: "format", ty: "string", required: false, default: "", desc: "输出格式：md / html / txt / pdf；留空按扩展名判断" },
    ArgSpec { name: "source", ty: "string", required: false, default: "", desc: "Markdown 源文件路径（相对项目根）" },
    ArgSpec { name: "content", ty: "string", required: false, default: "", desc: "直接给 Markdown 文本（与 source 二选一，content 优先）" },
    ArgSpec { name: "title", ty: "string", required: false, default: "", desc: "文档标题（默认取首个一级标题或文件名）" },
];

const A_ENV_SETUP: &[ArgSpec] = &[
    ArgSpec { name: "install", ty: "string", required: false, default: "", desc: "空的或 0 = 只探测并写配置；1/all = 自动安装缺失组件；也可逗号分隔 action id" },
];

const A_EVAL_RUN: &[ArgSpec] = &[
    ArgSpec { name: "suite", ty: "string", required: false, default: "", desc: "自定义套件 JSON 路径（相对项目根）；留空跑内置套件" },
    ArgSpec { name: "filter", ty: "string", required: false, default: "", desc: "只跑 id/title/tool 含该关键字的用例" },
    ArgSpec { name: "report", ty: "string", required: false, default: ".yuheng/eval/last-report.json", desc: "评测报告输出路径（相对项目根）" },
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

const A_TEAM_IDENTITY: &[ArgSpec] = &[
    ArgSpec { name: "agent", ty: "string", required: true, default: "", desc: "agent_id" },
];

const A_MSG_ASK: &[ArgSpec] = &[
    ArgSpec { name: "agent", ty: "string", required: true, default: "", desc: "被问的成员 agent_id" },
    ArgSpec { name: "body", ty: "string", required: true, default: "", desc: "发给成员的消息正文" },
    ArgSpec { name: "room", ty: "string", required: false, default: "", desc: "房间；留空 = 与成员私聊 dm:owner__<agent>" },
    ArgSpec { name: "cycle", ty: "string", required: false, default: "", desc: "所属 cycle（可选）" },
];

const A_MEETING_SPEAK: &[ArgSpec] = &[
    ArgSpec { name: "cycle", ty: "string", required: true, default: "", desc: "cycle_id" },
    ArgSpec { name: "agent", ty: "string", required: true, default: "", desc: "发言成员 agent_id" },
    ArgSpec { name: "round", ty: "int", required: false, default: "1", desc: "轮次（1–2）" },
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
    ArgSpec { name: "rules", ty: "bool", required: false, default: "0", desc: "1 = 强制规则模板出计划（不调用主策划模型）" },
    ArgSpec { name: "execute", ty: "bool", required: false, default: "0", desc: "1 = 派活后由队员按身份卡+绑定路由执行任务并提交结果" },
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
    ArgSpec { name: "manual", ty: "bool", required: false, default: "0", desc: "1 = 不自动调用成员模型，只投征集信等人工回复" },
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
    ArgSpec { name: "auto", ty: "bool", required: false, default: "0", desc: "1 = 按成员身份卡自动生成第一轮发言" },
];

const A_MEETING_CLOSE: &[ArgSpec] = &[
    ArgSpec { name: "cycle", ty: "string", required: true, default: "", desc: "cycle_id" },
    ArgSpec { name: "resolved", ty: "string", required: true, default: "", desc: "决议清单（JSON 数组或；分隔）" },
    ArgSpec { name: "pending", ty: "string", required: true, default: "", desc: "待决清单" },
    ArgSpec { name: "undecided", ty: "string", required: true, default: "", desc: "待定清单" },
    ArgSpec { name: "turns", ty: "string", required: false, default: "", desc: "发言 JSON 数组 [{agent_id,role,round,text,stance}]" },
    ArgSpec { name: "disagreement", ty: "string", required: false, default: "", desc: "分歧摘要，留空自动汇总" },
];

const A_ASSIST_STATE: &[ArgSpec] = &[
    ArgSpec { name: "limit", ty: "int", required: false, default: "50", desc: "最多返回多少条建议" },
];

const A_ASSIST_SUGGEST: &[ArgSpec] = &[
    ArgSpec { name: "action", ty: "string", required: false, default: "create", desc: "create / approve / done / dismiss / list" },
    ArgSpec { name: "id", ty: "string", required: false, default: "", desc: "建议 id（approve/done/dismiss 必填）" },
    ArgSpec { name: "trigger", ty: "string", required: false, default: "manual", desc: "manual / schedule / gate / message / goal / status" },
    ArgSpec { name: "ref", ty: "string", required: false, default: "", desc: "触发源引用（job id / event id / gate id / goal id）" },
    ArgSpec { name: "title", ty: "string", required: false, default: "", desc: "触发标题" },
    ArgSpec { name: "text", ty: "string", required: false, default: "", desc: "触发正文/违规详情" },
    ArgSpec { name: "headline", ty: "string", required: false, default: "", desc: "一句话结论（≤40 字）；留空按触发模板生成" },
    ArgSpec { name: "recommendation", ty: "string", required: false, default: "", desc: "推荐路线；留空按触发模板生成" },
    ArgSpec { name: "options", ty: "string", required: false, default: "", desc: "备选与代价：JSON 数组或 A:标签; B:标签；留空给默认两项" },
    ArgSpec { name: "impact", ty: "string", required: false, default: "", desc: "影响面" },
    ArgSpec { name: "priority", ty: "string", required: false, default: "normal", desc: "high / normal / low" },
    ArgSpec { name: "need_user", ty: "string", required: false, default: "1", desc: "是否需要用户拍板（默认 1）" },
    ArgSpec { name: "exec_tool", ty: "string", required: false, default: "", desc: "批准后派活的工具：agent.run / skill.run" },
    ArgSpec { name: "exec_args", ty: "string", required: false, default: "", desc: "派活工具参数 JSON 对象" },
    ArgSpec { name: "doc_path", ty: "string", required: false, default: "", desc: "详细文档路径（留空自动 .yuheng/cards/<day>/<id>.md）" },
    ArgSpec { name: "doc_note", ty: "string", required: false, default: "", desc: "写入详细文档的补充说明" },
    ArgSpec { name: "dedupe_key", ty: "string", required: false, default: "", desc: "去重键；留空按 trigger+ref+内容" },
    ArgSpec { name: "chat_type", ty: "string", required: false, default: "", desc: "message 触发用：p2p 会被跳过（私聊不召回）" },
];

const A_ASSIST_REMIND: &[ArgSpec] = &[
    ArgSpec { name: "action", ty: "string", required: false, default: "add", desc: "add / list / done / cancel / fire_due" },
    ArgSpec { name: "id", ty: "string", required: false, default: "", desc: "提醒 id（done/cancel 必填）" },
    ArgSpec { name: "title", ty: "string", required: false, default: "", desc: "提醒内容" },
    ArgSpec { name: "note", ty: "string", required: false, default: "", desc: "补充说明" },
    ArgSpec { name: "at", ty: "string", required: false, default: "", desc: "提醒时间：2026-12-16T18:00 或 +30m / 30m" },
    ArgSpec { name: "delay_s", ty: "string", required: false, default: "", desc: "相对当前延后多少秒" },
];

const A_ASSIST_GOAL: &[ArgSpec] = &[
    ArgSpec { name: "action", ty: "string", required: false, default: "", desc: "list / add / done / drop；留空有 title 视为 add" },
    ArgSpec { name: "id", ty: "string", required: false, default: "", desc: "目标 id（done/drop 必填）" },
    ArgSpec { name: "title", ty: "string", required: false, default: "", desc: "目标名称" },
    ArgSpec { name: "due", ty: "string", required: false, default: "", desc: "截止时间：2026-12-20T18:00 或 +2d" },
    ArgSpec { name: "note", ty: "string", required: false, default: "", desc: "备注" },
];

const A_ASSIST_MODE: &[ArgSpec] = &[
    ArgSpec { name: "action", ty: "string", required: false, default: "get", desc: "get / set" },
    ArgSpec { name: "mode", ty: "string", required: false, default: "", desc: "set 时必填：solo / team" },
    ArgSpec { name: "confirm_shared", ty: "string", required: false, default: "0", desc: "同一模型多角色时确认开启=1（仅结构化视角）" },
];

const A_CHANNEL_STATUS: &[ArgSpec] = &[
    ArgSpec { name: "limit", ty: "int", required: false, default: "20", desc: "最近投递记录条数" },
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
    ArgSpec { name: "headline", ty: "string", required: false, default: "", desc: "一句话结论（≤40 字）；留空从 question 截取。超 40 字判无效" },
    ArgSpec { name: "impact", ty: "string", required: false, default: "", desc: "影响面（门禁/成本/工期/下游环节）" },
    ArgSpec { name: "risks", ty: "string", required: false, default: "", desc: "风险清单 JSON 数组（可选）" },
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

const A_ASK_USER: &[ArgSpec] = &[
    ArgSpec { name: "question", ty: "string", required: true, default: "", desc: "要问用户的话" },
    ArgSpec { name: "options", ty: "string", required: false, default: "", desc: "选项 JSON 数组：[{id,label,desc,recommended}]" },
    ArgSpec { name: "multi", ty: "bool", required: false, default: "false", desc: "是否多选" },
    ArgSpec { name: "allow_free_text", ty: "bool", required: false, default: "false", desc: "是否允许自由输入" },
    ArgSpec { name: "default_option", ty: "string", required: false, default: "", desc: "超时默认选项 id" },
    ArgSpec { name: "timeout_s", ty: "int", required: false, default: "120", desc: "超时秒数（0=不超时）" },
    ArgSpec { name: "context_doc", ty: "string", required: false, default: "", desc: "相关文档路径（可选）" },
];

const A_AGENT_ANSWER: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "选项卡 id" },
    ArgSpec { name: "session", ty: "string", required: false, default: "main", desc: "所属会话" },
    ArgSpec { name: "action", ty: "string", required: false, default: "submit", desc: "submit / timeout / cancel" },
    ArgSpec { name: "selected", ty: "string", required: false, default: "", desc: "选中项 id（逗号分隔或 JSON 数组）" },
    ArgSpec { name: "free_text", ty: "string", required: false, default: "", desc: "自由输入/理由" },
];

const A_QUESTION_ID: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "选项卡 id" },
];

const A_QUESTION_LIST: &[ArgSpec] = &[
    ArgSpec { name: "session", ty: "string", required: false, default: "", desc: "只看某会话（空=全部）" },
    ArgSpec { name: "status", ty: "string", required: false, default: "", desc: "只看某状态：pending / answered / timeout_default / cancelled / expired" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "20", desc: "最多几张" },
];

const A_QUESTION_PENDING: &[ArgSpec] = &[
    ArgSpec { name: "session", ty: "string", required: false, default: "", desc: "会话名（空=任意）" },
];

const A_PLUGIN_INSTALL: &[ArgSpec] = &[
    ArgSpec { name: "zip", ty: "string", required: false, default: "", desc: "插件 zip 的 base64（也可用 path）" },
    ArgSpec { name: "path", ty: "string", required: false, default: "", desc: "项目根内 zip 文件的相对路径" },
    ArgSpec { name: "update", ty: "bool", required: false, default: "false", desc: "已安装时是否覆盖升级" },
];

const A_PLUGIN_ID: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "插件 id（manifest.id）" },
];

const A_PLUGIN_LOGS: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "插件 id" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "50", desc: "最多几条" },
];

const A_PLUGIN_HEALTH: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: false, default: "", desc: "只看某插件（空=全部）" },
];

const A_VOICE_UPLOAD: &[ArgSpec] = &[
    ArgSpec { name: "filename", ty: "string", required: false, default: "recording.webm", desc: "音频文件名（决定扩展名）" },
    ArgSpec { name: "data", ty: "string", required: true, default: "", desc: "音频 base64（≤20MB）" },
    ArgSpec { name: "duration_s", ty: "number", required: false, default: "0", desc: "时长（秒，≤300）" },
    ArgSpec { name: "mime", ty: "string", required: false, default: "", desc: "MIME 类型" },
];

const A_VOICE_ID: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "语音记录 id" },
];

const A_VOICE_TRANSCRIBE: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "语音记录 id" },
    ArgSpec { name: "engine", ty: "string", required: false, default: "local", desc: "local（默认，whisper.cpp）/ cloud（需同意）/ auto" },
    ArgSpec { name: "consent", ty: "bool", required: false, default: "false", desc: "云端转写显式同意（会落同意记录）" },
    ArgSpec { name: "lang", ty: "string", required: false, default: "zh", desc: "语言（auto=自动）" },
];

const A_VOICE_CHOOSE: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "语音记录 id（或 voice-<id>）" },
    ArgSpec { name: "option", ty: "string", required: true, default: "", desc: "选项 id：do / not_do / plan_b …" },
    ArgSpec { name: "free_text", ty: "string", required: false, default: "", desc: "补充说明" },
    ArgSpec { name: "by", ty: "string", required: false, default: "owner", desc: "决策人" },
];

const A_VOICE_DELETE: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "语音记录 id" },
    ArgSpec { name: "purge", ty: "bool", required: false, default: "false", desc: "连元信息/观点卡/纪要文档一起删" },
];

const A_SKILL_DRYRUN: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "技能 id" },
    ArgSpec { name: "stop_after", ty: "int", required: false, default: "0", desc: "只试运行到第 N 步（1 起；0=全部）" },
];

const A_SKILL_IMPORT: &[ArgSpec] = &[
    ArgSpec { name: "json", ty: "string", required: false, default: "", desc: "技能 JSON 文本（也可用 path）" },
    ArgSpec { name: "path", ty: "string", required: false, default: "", desc: "项目根内技能 JSON 文件相对路径" },
    ArgSpec { name: "rename", ty: "string", required: false, default: "", desc: "导入时改名的新 id" },
];

const A_SKILL_REVIEW: &[ArgSpec] = &[
    ArgSpec { name: "action", ty: "string", required: false, default: "", desc: "空=列出审查队列；approve / reject / weight" },
    ArgSpec { name: "id", ty: "string", required: false, default: "", desc: "草稿技能 id" },
    ArgSpec { name: "weight", ty: "int", required: false, default: "", desc: "新权重 1–100（0 仅内置）" },
];

const A_SKILL_ID: &[ArgSpec] = &[
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "技能 id" },
];

const A_DEVICE_EMPTY: &[ArgSpec] = &[];

const A_MOBILE_LINK: &[ArgSpec] = &[
    ArgSpec { name: "kind", ty: "string", required: true, default: "", desc: "question / opinion / decision / tool" },
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "卡片 id" },
    ArgSpec { name: "ttl_s", ty: "int", required: false, default: "900", desc: "有效期秒（60–3600）" },
];

const A_MOBILE_CARD_TEXT: &[ArgSpec] = &[
    ArgSpec { name: "kind", ty: "string", required: false, default: "", desc: "卡片类型（可空）" },
    ArgSpec { name: "id", ty: "string", required: false, default: "", desc: "卡片 id（可空）" },
    ArgSpec { name: "title", ty: "string", required: false, default: "", desc: "无卡时文本标题" },
    ArgSpec { name: "body", ty: "string", required: false, default: "", desc: "无卡时文本正文" },
];

const A_MOBILE_DECIDE: &[ArgSpec] = &[
    ArgSpec { name: "kind", ty: "string", required: true, default: "", desc: "question / opinion / decision / tool" },
    ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "卡片 id（tool 类型时是会话名）" },
    ArgSpec { name: "option", ty: "string", required: false, default: "", desc: "选项 id" },
    ArgSpec { name: "action", ty: "string", required: false, default: "", desc: "approve / deny / submit / cancel" },
    ArgSpec { name: "confirm", ty: "bool", required: true, default: "false", desc: "二次确认（必须为 true）" },
];

/// M1 核心手脚：每轮常驻模型 schema 的通用能力（方案 §4.1）。
///
/// 其余内置能力不删、不搬家（C1），只是默认不进 schema：模型按需用
/// `tool.search` 找、`tool.load` 挂载后再调用，或由技能内部编排调用。
pub const CORE_TOOLS: &[&str] = &[
    "fs.list",
    "fs.read",
    "fs.stat",
    "fs.write",
    "fs.edit",
    "fs.grep",
    "fs.glob",
    "fs.mv",
    "fs.rm",
    "fs.mkdir",
    "shell.run",
    "shell.status",
    "ask.user",
    "todo.set",
    "todo.get",
    "skill.list",
    "skill.get",
    "skill.run",
    "skill.create",
    "tool.search",
    "tool.load",
    "tool.unload",
    "tool.call",
    "tool.create",
    "tool.list",
    "tool.rate",
    "plugin.create",
    "plugin.self",
    "image.info",
    "image.describe",
    "code.index",
    "code.search",
    "code.outline",
    "code.diagnostics",
    "test.run",
    "doc.read",
    "doc.render",
    "env.check",
    "env.setup",
    "memory.add",
    "memory.read",
    "task.explore",
    "task.orchestrate",
    "rag.search",
];

/// 是否属于常驻 schema 的核心工具。
pub fn is_core(name: &str) -> bool {
    CORE_TOOLS.contains(&name)
}

/* ---------------------------- M5 PCB 插件 ---------------------------- */

const A_PCB_LIB: &[ArgSpec] = &[
    ArgSpec { name: "query", ty: "string", required: false, default: "", desc: "关键词，如 充电 / 电阻 / usb / 电池" },
    ArgSpec { name: "category", ty: "string", required: false, default: "", desc: "只看某类：ic / connector / resistor / capacitor / led" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "40", desc: "最多返回几条（1–100）" },
];

const A_PCB_SCH: &[ArgSpec] = &[
    ArgSpec { name: "spec", ty: "string", required: false, default: "", desc: "一句话规格，如「TP4056 充放电板，5V 输入 1A 充电 3.7V 锂电」" },
    ArgSpec { name: "board", ty: "string", required: false, default: "charge-1s", desc: "板名（写进 BOM/网表/manifest）" },
    ArgSpec { name: "out", ty: "string", required: false, default: "pcb", desc: "输出目录（相对项目根，默认 pcb/）" },
];

const A_PCB_ROUTE: &[ArgSpec] = &[
    ArgSpec { name: "out", ty: "string", required: false, default: "pcb", desc: "pcb.sch 的输出目录" },
];

const A_PCB_DFM: &[ArgSpec] = &[
    ArgSpec { name: "out", ty: "string", required: false, default: "pcb", desc: "含 board.json 的目录" },
];

const A_PCB_PACK: &[ArgSpec] = &[
    ArgSpec { name: "out", ty: "string", required: false, default: "pcb", desc: "含全部产物的目录" },
];

pub static BUILTIN: &[ToolSpec] = &[
    ToolSpec {
        name: "fs.list",
        group: "fs",
        summary: "列目录（只读）。返回名称、类型、大小、修改时间。",
        safety: Safety::ReadOnly,
        args: A_LIST,
        returns: "{path, entries:[{name,dir,size,mtime}], total}",
        lite: true,
    },
    ToolSpec {
        name: "fs.read",
        group: "fs",
        summary: "读文本文件（只读，默认最多 64KB）。",
        safety: Safety::ReadOnly,
        args: A_FILE,
        returns: "{path,size,truncated,content}",
        lite: true,
    },
    ToolSpec {
        name: "fs.stat",
        group: "fs",
        summary: "查看文件/目录元信息（只读）。",
        safety: Safety::ReadOnly,
        args: A_PATH,
        returns: "{path,dir,size,mtime}",
        lite: true,
    },
    ToolSpec {
        name: "fs.write",
        group: "fs",
        summary: "写文本文件（相对项目根，禁止越界；父目录不存在会自动创建；覆盖前自动备份到 runs/agent/backup）。",
        safety: Safety::WritesFs,
        args: A_FS_WRITE,
        returns: "{path,bytes,lines,changed,backup?,note?}",
        lite: true,
    },
    ToolSpec {
        name: "fs.edit",
        group: "fs",
        summary: "精确替换文件里的一段原文（写类，会弹审批）：old_string 必须与文件完全一致且唯一，命中多处或零处都返回可读错误；覆盖前自动备份，改完给出改动行预览。",
        safety: Safety::WritesFs,
        args: A_FS_EDIT,
        returns: "{path,replacements,changed,before_lines,after_lines,sha256,preview[],backup_rel,backup_id}",
        lite: true,
    },
    ToolSpec {
        name: "fs.grep",
        group: "fs",
        summary: "按正则检索文件内容（只读）：返回路径/行号/列/该行文本，可带上下文行；默认跳过 node_modules/target/dist/__pycache__/.git 等目录。",
        safety: Safety::ReadOnly,
        args: A_FS_GREP,
        returns: "{pattern,scanned_files,hit_files,total,truncated,matches:[{path,line,col,text,before?,after?}]}",
        lite: true,
    },
    ToolSpec {
        name: "fs.glob",
        group: "fs",
        summary: "按文件名通配找文件（只读）：* 不跨目录、? 单字符、** 跨层，如 **/*.rs；结果按修改时间倒序。",
        safety: Safety::ReadOnly,
        args: A_FS_GLOB,
        returns: "{pattern,total,truncated,matches:[{path,size,mtime}]}",
        lite: true,
    },
    ToolSpec {
        name: "fs.mv",
        group: "fs",
        summary: "在项目内移动/重命名文件或目录（写类，会弹审批）；目标已存在时报错，不覆盖。",
        safety: Safety::WritesFs,
        args: A_FS_MV,
        returns: "{from,to,dir,moved}",
        lite: true,
    },
    ToolSpec {
        name: "fs.rm",
        group: "fs",
        summary: "删除项目内的文件或目录（写类，会弹审批）：非空目录要 recursive=1；删前逐个文件备份，可从备份恢复。",
        safety: Safety::WritesFs,
        args: A_FS_RM,
        returns: "{path,deleted:file|dir,bytes,backups,backup_ids[]}",
        lite: true,
    },
    ToolSpec {
        name: "fs.mkdir",
        group: "fs",
        summary: "新建目录（写类，会弹审批）：支持多级（如 docs/notes），已存在同名目录返回 created=false；已存在同名文件会报错。",
        safety: Safety::WritesFs,
        args: A_FS_MKDIR,
        returns: "{path,created}",
        lite: true,
    },
    ToolSpec {
        name: "shell.run",
        group: "shell",
        summary: "在项目根内跑一条命令（执行类，会弹审批）：返回 exit_code/stdout/stderr；默认断网、超时杀进程树、输出截断；background=1 立刻给 task_id 用 shell.status 轮询。",
        safety: Safety::Executes,
        args: A_SHELL_RUN,
        returns: "{cmd,cwd,exit_code,stdout,stderr,truncated,timed_out,duration_ms,net_enforced}；后台为 {task_id,pid,status,log}",
        lite: true,
    },
    ToolSpec {
        name: "shell.status",
        group: "shell",
        summary: "查后台命令的状态、增量读日志或停止它（只读，stop 除外）；不给 task_id 就列最近任务。",
        safety: Safety::ReadOnly,
        args: A_SHELL_STATUS,
        returns: "{task_id,status:running|exited,exit_code,duration_ms,log,output,offset_next,truncated}",
        lite: true,
    },
    ToolSpec {
        name: "todo.set",
        group: "todo",
        summary: "写会话级任务清单（多步任务先列 3–6 项，做完一项把 status 改成 done）；items 整表替换，text 追加一条。",
        safety: Safety::ReadOnly,
        args: A_TODO_SET,
        returns: "{action,session,total,done,in_progress,pending,next,items:[{id,text,status}]}",
        lite: true,
    },
    ToolSpec {
        name: "todo.get",
        group: "todo",
        summary: "读会话级任务清单（只读）：拿到每项状态与下一个该做的。",
        safety: Safety::ReadOnly,
        args: A_TODO_GET,
        returns: "{action,session,total,done,in_progress,pending,next,items:[{id,text,status}]}",
        lite: true,
    },
    ToolSpec {
        name: "tool.search",
        group: "tool",
        summary: "领域工具是延迟加载的：按关键词查注册表，拿到规范名、一句话说明与入参摘要（不塞完整 schema）。",
        safety: Safety::ReadOnly,
        args: A_TOOL_SEARCH,
        returns: "{query,total,count,tools:[{name,group,summary,safety,core,loaded,args[]}]}",
        lite: true,
    },
    ToolSpec {
        name: "tool.load",
        group: "tool",
        summary: "把领域工具挂到本会话（下一轮起进入工具表，最多 12 个）；写/执行类工具挂载后直接调用才走审批链。",
        safety: Safety::ReadOnly,
        args: A_TOOL_LOAD,
        returns: "{session,added[],skipped:[{tool,reason}],loaded[],count}",
        lite: true,
    },
    ToolSpec {
        name: "tool.unload",
        group: "tool",
        summary: "从本会话释放已挂载的领域工具（不带 tools 就清空），给工具表腾地方。",
        safety: Safety::ReadOnly,
        args: A_TOOL_UNLOAD,
        returns: "{session,loaded[],count}",
        lite: true,
    },
    ToolSpec {
        name: "tool.call",
        group: "tool",
        summary: "二段式调用：不改工具表直接调一个只读领域工具（写/执行类会被拒绝，必须先 tool.load 后直接调）。",
        safety: Safety::ReadOnly,
        args: A_TOOL_CALL,
        returns: "{tool,ok,result}",
        lite: true,
    },
    ToolSpec {
        name: "tool.create",
        group: "tool",
        summary: "给自己造工具（写类，会弹审批）：按入库标准写一个小脚本登记成 local.<name>，写入后自动跑 examples 验收并把结果写进 validation；同名再建先归档旧版本并递增 revision；传 rollback=1|prev|<ts> 可回滚（只需 name+rollback）。",
        safety: Safety::WritesFs,
        args: A_TOOL_CREATE,
        returns: "{ok,name,tool_name,description,interpreter,params[],script,manifest,revision,archived?,history_count,validated,validation:{ok,total,passed,failed,results[]},note}；rollback 为 {ok,rolled_back,restored_from,revision,validation,history_count,note}",
        lite: false,
    },
    ToolSpec {
        name: "tool.list",
        group: "tool",
        summary: "列出自制工具库（只读）：每个工具的 title/description/when/not_for/params/均分 avg_score/运行统计/revision/自动验收 validation/可回滚历史数；均分 <2.5 且评价 ≥2 次标 low_score+warning（慎用）；template=1 返回入库标准与模板。",
        safety: Safety::ReadOnly,
        args: A_TOOL_LIST,
        returns: "{count,tools:[{name,title,version,revision,description,when,not_for,outputs,avg_score,score_count,runs,ok,fail,validation,history_count,low_score,warning?}]} | template=1 为 {schema,standard[],template,doc}",
        lite: false,
    },
    ToolSpec {
        name: "tool.rate",
        group: "tool",
        summary: "给自制工具打分并记录反馈（只更新工具自己的评分记录，不动项目文件）：score 1–5，good 写好用在哪、bad 写问题、not_for 写哪里不适用；均分按所有评分算术平均。",
        safety: Safety::ReadOnly,
        args: A_TOOL_RATE,
        returns: "{ok,name,score,avg_score,score_count,runs,ok_runs,fail_runs,feedback:{ts,score,good,bad,not_for,task}}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.create",
        group: "tool",
        summary: "给自己造插件（写类，会弹审批）：插件=工具+技能的打包；tools 按 tool.create 标准先入库、skills 按 skill.create 标准再入库，至少包含 1 项；清单记 revision+definitions，同名再建先归档旧清单，传 rollback=1|prev|<ts> 按归档定义回滚（只需 id+rollback）。",
        safety: Safety::WritesFs,
        args: A_PLUGIN_CREATE,
        returns: "{ok,id,name,version,path,revision,archived?,history_count,tool_count,skill_count,tools[],skills[],note}；rollback 为 {ok,rolled_back,restored_from,revision,history_count,...}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.self",
        group: "tool",
        summary: "自制插件库（只读）：列出所有自制插件及它们包含的工具（local.<name>）与技能、revision 与可回滚历史数；template=1 返回插件入库标准与模板 JSON。",
        safety: Safety::ReadOnly,
        args: A_PLUGIN_SELF,
        returns: "{count,plugins:[{id,name,version,revision,description,category,tools[],skills[],history_count}]} | template=1 为 {schema,standard[],template,doc}",
        lite: false,
    },
    ToolSpec {
        name: "image.info",
        group: "image",
        summary: "看图片元信息（只读，零依赖）：读文件头返回格式、宽高、大小、MIME；要看懂图片内容或提取图中文字用 image.describe。",
        safety: Safety::ReadOnly,
        args: A_IMAGE_INFO,
        returns: "{ok,path,format,mime,width,height,bytes,note?}",
        lite: false,
    },
    ToolSpec {
        name: "image.describe",
        group: "image",
        summary: "OCR / 视觉代理（只读，走已配置的视觉模型）：把项目内图片发给视觉端点，mode=ocr 逐字提文字、describe 描述画面、auto 两者都要；纯文本模型也能借此看图；优先用 YUHENG_VISION_BASE_URL/API_KEY/MODEL，否则自动挑已启用的视觉模型路由，没有配置返回 code=config。",
        safety: Safety::ReadOnly,
        args: A_IMAGE_DESCRIBE,
        returns: "{ok,path,format,mime,width,height,bytes,mode,prompt,model,endpoint_source,text,chars,truncated,note}",
        lite: false,
    },
    ToolSpec {
        name: "code.index",
        group: "code",
        summary: "建代码索引（写类，会弹审批）：扫描项目源码（rust/python/js/ts/go/c/cpp/java/csharp/ruby/php/kotlin/swift）提取函数、类、结构体等符号，写入 .yuheng/index/code-index.json；返回文件数、符号数、语言分布。",
        safety: Safety::WritesFs,
        args: A_CODE_INDEX,
        returns: "{ok,index,files,symbols,languages,symbols_by_kind,truncated,ms}",
        lite: false,
    },
    ToolSpec {
        name: "code.search",
        group: "code",
        summary: "查代码符号索引（只读）：按名称/路径关键字找函数、类、结构体的位置（path:line），可按 kind/lang 过滤；索引不存在时自动在内存里扫描。",
        safety: Safety::ReadOnly,
        args: A_CODE_SEARCH,
        returns: "{query,index_used,total,count,matches:[{path,line,kind,name,lang}],hint}",
        lite: false,
    },
    ToolSpec {
        name: "code.outline",
        group: "code",
        summary: "看单个源码文件的符号大纲（只读）：列出函数、类、结构体等定义及行号，读大文件前先看结构。",
        safety: Safety::ReadOnly,
        args: A_CODE_OUTLINE,
        returns: "{path,lang,lines,count,symbols:[{name,kind,line}]}",
        lite: false,
    },
    ToolSpec {
        name: "code.diagnostics",
        group: "code",
        summary: "代码诊断（执行类，会弹审批；LSP 风格）：Rust 优先 rust-analyzer、Python 优先 pylsp，LSP 不可用时自动兜底 cargo check / python ast / node --check；统一返回 file/line/col/severity/message。",
        safety: Safety::Executes,
        args: A_CODE_DIAG,
        returns: "{ok,supported,path,lang,backend,count,errors,warnings,diagnostics:[{file,line,col,severity,message,source}],elapsed_ms,note?}",
        lite: false,
    },
    ToolSpec {
        name: "test.run",
        group: "code",
        summary: "跑工程测试并解析统计（执行类，会弹审批）：自动识别 cargo / pytest / unittest / node --test / go test，返回 passed/failed/skipped、failed_tests 与 summary；失败时看 output_tail 定位后修、再重跑。",
        safety: Safety::Executes,
        args: A_TEST_RUN,
        returns: "{ok,framework,cmd,cwd,exit_code,timed_out,parsed,passed,failed,skipped,total,failed_tests,summary,duration_ms,output_tail,hint}",
        lite: false,
    },
    ToolSpec {
        name: "doc.read",
        group: "doc",
        summary: "读文档并抽取文本（只读，零依赖）：支持 md/txt/html/json/csv/xml、docx/xlsx/pptx（内置 ZIP+DEFLATE 解包）与 PDF（尽力而为抽取）；图片请用 image.info。",
        safety: Safety::ReadOnly,
        args: A_DOC_READ,
        returns: "{ok,path,format,chars,total_chars,truncated,text,note?}",
        lite: false,
    },
    ToolSpec {
        name: "doc.render",
        group: "doc",
        summary: "把 Markdown 渲染成 md/html/txt/pdf（写类，会弹审批）：html 自带打印样式；pdf 用标准中文 CID 字体不嵌入、体积小；按 docs/输出规范.md 产出交付文档。",
        safety: Safety::WritesFs,
        args: A_DOC_RENDER,
        returns: "{ok,path,format,bytes,title,source_kind,blocks,spec,pdf_note?,notes?}",
        lite: false,
    },
    ToolSpec {
        name: "env.check",
        group: "env",
        summary: "探测代码环境（只读）：python/pytest/pylsp/node/cargo/rustc/rust-analyzer/go 是否可用、代码诊断与测试就绪度，以及可自动安装的 action 清单。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{ok,schema,root,platform,config_exists,config_path,tools,readiness,actions,elapsed_ms}",
        lite: false,
    },
    ToolSpec {
        name: "env.setup",
        group: "env",
        summary: "自动配置代码环境（执行类，会弹审批）：重新探测并写 .yuheng/env.json（后续诊断/测试自动使用解析到的可执行文件）；install=1 时安装缺失组件（rust-analyzer 走 rustup；pytest/python-lsp-server 装进项目 .venv）。",
        safety: Safety::Executes,
        args: A_ENV_SETUP,
        returns: "{ok,schema,config_path,written,installed:[{id,ok,steps}],env}",
        lite: false,
    },
    ToolSpec {
        name: "eval.run",
        group: "tool",
        summary: "本地评测/回放基准（写类，会弹审批；不调用大模型）：按内置或自定义套件确定性跑工具用例（图片元信息、文档渲染/PDF 中文往返、代码索引、越界守卫、环境就绪、可选 Python 诊断），逐条判通过/失败写报告，并和上次结果对比给出 pass_rate 变化；自定义套件格式见 docs/评测基准.md。",
        safety: Safety::WritesFs,
        args: A_EVAL_RUN,
        returns: "{ok,suite,total,passed,failed,skipped,pass_rate,duration_ms,cases:[{id,title,tool,ok,skipped,ms,detail}],report_path,previous?,delta_pass_rate?,trend?}",
        lite: false,
    },
    ToolSpec {
        name: "memory.add",
        group: "memory",
        summary: "往项目级长期记忆追加一条（写类，会弹审批）：记用户偏好、项目约定、踩过的坑。",
        safety: Safety::WritesFs,
        args: A_MEMORY_ADD,
        returns: "{project,store,count,entries[]}",
        lite: true,
    },
    ToolSpec {
        name: "memory.read",
        group: "memory",
        summary: "读项目级长期记忆（只读，最近 50 条）：先看有没有相关约定再动手。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{project,store,count,entries[]}",
        lite: true,
    },
    ToolSpec {
        name: "task.explore",
        group: "task",
        summary: "只读探索子代理：给一个问题，它在隔离上下文里翻文件/检索，回摘要与证据路径，不污染主对话。",
        safety: Safety::ReadOnly,
        args: A_TASK_EXPLORE,
        returns: "{question,summary,verified,evidence[],steps:[]}",
        lite: false,
    },
    ToolSpec {
        name: "task.orchestrate",
        group: "task",
        summary: "多角色只读编排（只读，较慢）：主管拆解目标 → 多个只读子代理分头查证 → 主管汇总；写操作只列为建议不执行。任务复杂、需要多角度查证时由你判断是否使用。",
        safety: Safety::ReadOnly,
        args: A_TASK_ORCH,
        returns: "{status,reply,plan?,workers[],proposed_actions[]}",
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
        name: "agent.context",
        group: "agent",
        summary: "只读：按当前路由窗口计算 output_reserve / available_input / history_limit；窗口装不下工具注入时返回 context_config_invalid。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "history_input_tokens", ty: "int", required: false, default: "0", desc: "手动历史上限；0=按窗口自动" },
            ArgSpec { name: "system_tools_tokens", ty: "int", required: false, default: "0", desc: "系统/工具/RAG 注入估算；0=按真实系统提示与工具 schema 估算" },
            ArgSpec { name: "session", ty: "string", required: false, default: "", desc: "会话名；给出时附带该会话当前上下文用量估算" },
        ],
        returns: "{action,plan:{context_window,window_known,window_estimated,output_reserve,system_tools_tokens,safety_margin,available_input,history_limit,history_limit_source,context_auto},budget_chars,route_id,model,context?:{session,messages,estimated_tokens,tools_tokens_estimate,used_tokens,context_window,window_known,compressions,last_prompt_tokens?}}",
        lite: false,
    },
    ToolSpec {
        name: "agent.context.compress",
        group: "agent",
        summary: "写操作：立即压缩指定会话的请求历史，被折叠的原始消息归档到 compressed_archive，可恢复。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "session", ty: "string", required: false, default: "main", desc: "要压缩的会话名" },
            ArgSpec { name: "history_input_tokens", ty: "int", required: false, default: "0", desc: "手动历史上限；0=按窗口自动" },
            ArgSpec { name: "system_tools_tokens", ty: "int", required: false, default: "0", desc: "系统/工具/RAG 注入估算；0=按真实系统提示与工具 schema 估算" },
        ],
        returns: "{action,plan,budget_chars,route_id,model,compressed,before_messages,after_messages,info?,note?}",
        lite: false,
    },
    ToolSpec {
        name: "agent.local",
        group: "agent",
        summary: "本机模型体检：有限发现 llama-server、扫描 GGUF、按当前路由端口健康检查；probe_devices=1 时枚举 Vulkan GPU。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "probe_devices", ty: "bool", required: false, default: "false", desc: "1=执行 --list-devices（最多 10 秒）" },
            ArgSpec { name: "port", ty: "int", required: false, default: "", desc: "无本地路由时的检查端口，默认 8090" },
        ],
        returns: "{llama:{found,path},llama_path,models:[{name,display_name,group,path,file,gb}],running:{port,ok,managed,pid,stale},backend,devices:[{id,name,total_mib,free_mib,recommended}],log_path,warning,instances}",
        lite: false,
    },
    ToolSpec {
        name: "agent.local.start",
        group: "agent",
        summary: "启动或接入本地 llama.cpp：健康检查和模型匹配后才写路由；Vulkan 优先独显，日志与 PID 运行记录落用户目录。",
        safety: Safety::Executes,
        args: &[
            ArgSpec { name: "model", ty: "string", required: false, default: "", desc: ".gguf 完整路径（model_path 的兼容别名）" },
            ArgSpec { name: "model_path", ty: "string", required: false, default: "", desc: ".gguf 完整路径" },
            ArgSpec { name: "llama", ty: "string", required: false, default: "", desc: "llama-server 路径（llama_path 兼容别名）" },
            ArgSpec { name: "llama_path", ty: "string", required: false, default: "", desc: "llama-server 路径" },
            ArgSpec { name: "route_id", ty: "int", required: false, default: "", desc: "从已保存路由读取 model_path" },
            ArgSpec { name: "port", ty: "int", required: false, default: "当前本地路由或 8090", desc: "1–65535；显式非法值返回 invalid_argument" },
            ArgSpec { name: "device", ty: "string", required: false, default: "推荐独显", desc: "cpu / Vulkan0 / VulkanN" },
            ArgSpec { name: "gpu_device", ty: "string", required: false, default: "", desc: "device 的兼容别名" },
            ArgSpec { name: "gpu_layers", ty: "int", required: false, default: "99(Vulkan)/0(CPU)", desc: "-ngl 层数" },
            ArgSpec { name: "context_window", ty: "int", required: false, default: "8192", desc: "llama.cpp -c 上下文" },
            ArgSpec { name: "flash_attention", ty: "bool", required: false, default: "true", desc: "旧版本不支持时最多兼容重试一次" },
        ],
        returns: "{ok,reused,port,pid,base_url,model,route_id,device,context_window,log_path,flash_retry}；错误对象含 log_path/log_tail/suggestion（早期路径/参数错误给预期日志路径）",
        lite: false,
    },
    ToolSpec {
        name: "agent.local.stop",
        group: "agent",
        summary: "只停止有玉衡运行记录且 PID/路径/启动时间匹配的 llama-server；绝不停止外部已有服务或同名进程。",
        safety: Safety::Executes,
        args: &[ArgSpec { name: "port", ty: "int", required: false, default: "当前本地路由端口", desc: "运行记录端口" }],
        returns: "{ok,stopped,pid,port} 或 stale_process/identity_mismatch/not_managed",
        lite: false,
    },
    ToolSpec {
        name: "agent.local.status",
        group: "agent",
        summary: "查看当前或指定本地路由的健康、模型匹配、PID 记录、stale 与是否可停止。未指定期望模型时 model_match=null，仅报告 compatible。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "route_id", ty: "int", required: false, default: "", desc: "路由 id；留空取当前本地路由" },
            ArgSpec { name: "port", ty: "int", required: false, default: "", desc: "无路由时指定端口" },
        ],
        returns: "{port,port_open,ok,running,healthy,compatible,model_match,match_basis,managed,can_stop,external,pid,stale,log_path}",
        lite: false,
    },
    ToolSpec {
        name: "agent.local.log",
        group: "agent",
        summary: "读取当前本地模型日志末尾；只返回 llama 自身输出，不含 API Key。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "port", ty: "int", required: false, default: "当前本地路由端口", desc: "日志端口" },
            ArgSpec { name: "lines", ty: "int", required: false, default: "40", desc: "末尾行数，最多 400" },
            ArgSpec { name: "device", ty: "bool", required: false, default: "false", desc: "1=读 GPU 枚举日志" },
        ],
        returns: "{port,log_path,log_tail,lines}",
        lite: false,
    },
    ToolSpec {
        name: "deps.catalog",
        group: "agent",
        summary: "依赖清单：报告本机 llama-server / GGUF 现状，并列出可自动获取的运行包与模型（每条含多个下载源）。只读，不下载。",
        safety: Safety::ReadOnly,
        args: &[
            ArgSpec { name: "probe_devices", ty: "bool", required: false, default: "false", desc: "1=执行 --list-devices 枚举 Vulkan/CPU 设备" },
        ],
        returns: "{llama:{found,path},llama_dir,models_dir,models_found,models:[{name,path,gb}],entries:[{id,kind,title,note,approx_mb,dest,sources:[{id,label,url,github}]}],log_path,devices?,note}",
        lite: false,
    },
    ToolSpec {
        name: "deps.fetch",
        group: "agent",
        summary: "按 deps.catalog 的 id 下载依赖：多源顺序兜底（官方 → 镜像 → 代理），下载完整才落盘，llama 包用 tar 解压、GGUF 校验文件头；永远需要人工批准。",
        safety: Safety::Executes,
        args: &[
            ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "deps.catalog 的 entries[].id，如 llama-win-vulkan / gguf-qwen25-coder-3b" },
            ArgSpec { name: "kind", ty: "string", required: false, default: "", desc: "自定义 url 时必填：llama | gguf" },
            ArgSpec { name: "url", ty: "string", required: false, default: "", desc: "自定义直链（覆盖内置源）" },
            ArgSpec { name: "mirror", ty: "string", required: false, default: "auto", desc: "只用一个源，取值见 sources[].id；留空按顺序全试" },
            ArgSpec { name: "dest", ty: "string", required: false, default: "<项目>/tools/llama 或 <项目>/models", desc: "落地目录" },
            ArgSpec { name: "overwrite", ty: "bool", required: false, default: "false", desc: "1=已存在也重下；默认复用已有文件" },
            ArgSpec { name: "sha256", ty: "string", required: false, default: "", desc: "期望哈希；当前只记录不强校验（大文件不做全量哈希）" },
        ],
        returns: "{ok,reused,id,kind,dest,path?,llama_path?,url,source_used,bytes,attempts:[{source,label,url,ok,bytes,ms,error?}],verify:{method,ok,sha256_verified,note},log_path,next}",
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
        lite: true,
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
        summary: "重建检索索引（当前工作区 docs / deliverables / output 等动态发现），写 runs/rag/chunks.json。",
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
            ArgSpec { name: "path", ty: "string", required: false, default: "", desc: "项目根目录，留空放用户目录 yuheng-projects/<slug>" },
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
            ArgSpec { name: "api_key", ty: "string", required: false, default: "", desc: "更新时空值不修改；非空替换；clear_api_key=1 才清空" },
            ArgSpec { name: "model", ty: "string", required: false, default: "", desc: "模型名或接入点 ID" },
            ArgSpec { name: "priority", ty: "int", required: false, default: "", desc: "越小越先试" },
            ArgSpec { name: "enabled", ty: "bool", required: false, default: "true", desc: "1/0" },
            ArgSpec { name: "timeout", ty: "int", required: false, default: "120", desc: "单次请求超时秒（timeout_s 同义）" },
            ArgSpec { name: "timeout_s", ty: "int", required: false, default: "", desc: "单次请求超时秒" },
            ArgSpec { name: "provider", ty: "string", required: false, default: "", desc: "llama.cpp / deepseek / openai-compatible 等" },
            ArgSpec { name: "context_window", ty: "int", required: false, default: "0", desc: "总上下文 tokens；0=未知（WP4 使用）" },
            ArgSpec { name: "max_output_tokens", ty: "int", required: false, default: "0", desc: "输出上限；0=保守默认 2048" },
            ArgSpec { name: "context_auto", ty: "bool", required: false, default: "true", desc: "是否允许 WP4 自动上下文预算/压缩" },
            ArgSpec { name: "llama_path", ty: "string", required: false, default: "", desc: "本地 llama-server 路径" },
            ArgSpec { name: "model_path", ty: "string", required: false, default: "", desc: "本地 GGUF 路径" },
            ArgSpec { name: "gpu_device", ty: "string", required: false, default: "", desc: "cpu / Vulkan0 / VulkanN" },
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
            ArgSpec { name: "xzb_dir", ty: "string", required: false, default: "", desc: "xzb-sandbox 目录，留空用 YUHENG_XZB 或默认路径" },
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
            desc: "deliverables 下的一级目录名（例如当前工作区的某个资产包）",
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
        name: "assembly.check",
        group: "lab",
        summary: "装配约束图 + 装配性门禁（PC-14）：读 assembly/graph.json 或 model.graph.json，检查连通性（无浮动件）、干涉（声明过盈除外）、公差链（间隙/过盈/同轴度）、装配顺序拓扑、插入/工具可达、拆卸顺序；写 assembly.check.json 与 assembly.plan.json（D 包教学直接引用）。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" },
            ArgSpec { name: "graph", ty: "string", required: false, default: "", desc: "可选：装配图路径，默认 assembly/graph.json → model.graph.json" },
        ],
        returns: "{pass,checks[{id,pass,detail}],violations[{code,part_id,joint_id,feature_id,message}],tolerance_chain,tool_access,plan_step_count,file,plan_file,conclusion}",
        lite: true,
    },
    ToolSpec {
        name: "lab.assembly",
        group: "lab",
        summary: "多刚体装配静力（PC-15）：每件独立刚体 6 DOF、Joint 为弹簧/约束/预紧/初始应变；逐件输出界面合力/力矩，逐接头输出反力/预紧/接触压力/滑移裕度；判据含预紧应力/分离/接触压溃/滑移/热应力与改法建议；rework=1 可在预紧/等级/规格里自动找解。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>，需先有 assembly/graph.json" },
            ArgSpec { name: "loadcase", ty: "string", required: false, default: "", desc: "可选载荷 JSON（重力/外力/温差），默认 assembly/loadcase.json" },
            ArgSpec { name: "preload_n", ty: "number", required: false, default: "", desc: "覆盖所有螺栓预紧力 N（试算/超限验证用）" },
            ArgSpec { name: "bolt_grade", ty: "number", required: false, default: "", desc: "覆盖螺栓性能等级（8.8/10.9/12.9）" },
            ArgSpec { name: "temperature_delta_k", ty: "number", required: false, default: "", desc: "温差 ΔT（K）：每件完全约束热应力 E·α·ΔT/(1−ν)" },
            ArgSpec { name: "rework", ty: "bool", required: false, default: "0", desc: "1 = 超限时自动在预紧/等级/规格里找解（不改固定工况）" },
        ],
        returns: "{pass,summary,parts[{part_id,interface_force_n,interface_moment_nmm,displacement_mm}],joints[{joint_id,reaction_n,preload_n,contact_pressure_mpa,slip_margin,normal_clamp_n}],criteria,violations,advice[{key,what,action}],conclusion,file}",
        lite: true,
    },
    ToolSpec {
        name: "lab.multibody",
        group: "lab",
        summary: "多刚体运动学/动力学（PC-17）：fixed/revolute/prismatic/cylindrical 关节约束顺序冲量 + 位置投影；输出每 body 位移/速度与关节反力；可由 assembly/graph.json 生成开合/翻转工况（assembly/motion_case.json）或直接给 mechanism JSON。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: false, default: "", desc: "deliverables/<name>（从 assembly/graph.json 取 kinematic 关节）" },
            ArgSpec { name: "mechanism", ty: "string", required: false, default: "", desc: "可选：机构 JSON 路径（SI）" },
            ArgSpec { name: "loadcase", ty: "string", required: false, default: "", desc: "可选：初速/力矩/重力 JSON 路径" },
            ArgSpec { name: "duration_s", ty: "number", required: false, default: "1.5", desc: "仿真时长 s" },
            ArgSpec { name: "dt_s", ty: "number", required: false, default: "0.0002", desc: "时间步 s" },
            ArgSpec { name: "iterations", ty: "int", required: false, default: "30", desc: "每步约束迭代次数" },
        ],
        returns: "{summary{steps,energy_drift_pct,max_displacement_m},bodies[{body_id,pos,quat,vel,omega,displacement_m}],joints[{joint_id,reaction_force_mag_n,peak_force_n}],series,joint_series,file}",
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
        name: "lab.part_fea",
        group: "lab",
        summary: "子模型回代零件 FEA（PC-16）：从 assembly.json 取界面载荷/预紧/过盈，对每件真实几何（分件 STL 体素化）做局部 Hex8 FEA，输出 per-part 应力/安全系数/热点/云图与假设；整机等效体降级为概念初筛。也支持无资产最小接口（size_mm+force_n+fixed_face+material）。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "asset", ty: "string", required: false, default: "", desc: "deliverables/<name>；不给则走最小接口" },
            ArgSpec { name: "part", ty: "string", required: false, default: "all", desc: "只算某个零件 id（默认 all）" },
            ArgSpec { name: "cells", ty: "int", required: false, default: "12", desc: "最大边体素格数（4–20）" },
            ArgSpec { name: "fixed_face", ty: "string", required: false, default: "", desc: "覆盖固定面：x_min/x_max/y_min/y_max/z_min/z_max" },
            ArgSpec { name: "material", ty: "string", required: false, default: "", desc: "覆盖材料 id" },
            ArgSpec { name: "safety", ty: "number", required: false, default: "1.6", desc: "要求安全系数" },
            ArgSpec { name: "size_mm", ty: "string", required: false, default: "", desc: "最小接口：长,宽,厚 mm" },
            ArgSpec { name: "force_n", ty: "string", required: false, default: "", desc: "最小接口：力 fx,fy,fz N" },
            ArgSpec { name: "load_pos_mm", ty: "string", required: false, default: "", desc: "最小接口：作用点 x,y,z mm" },
        ],
        returns: "{pass,truth_level,parts[{part_id,geometry_source,max_stress_mpa,safety_factor,danger,color,hotspot_mm,assumptions,cloud}],criteria,conclusion,file}",
        lite: true,
    },
    ToolSpec {
        name: "assembly.view",
        group: "lab",
        summary: "验证台只读视图（PC-16）：一次取回某资产的逐零件 FEA 结果/云图、assembly.check/plan、以及逐接头反力/预紧/接触压力/滑移裕度，供前端切换零件与接头查看。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec { name: "asset", ty: "string", required: true, default: "", desc: "deliverables/<name>" }],
        returns: "{asset,parts[{part_id,label,safety_factor,color,cloud,hotspot_mm,geometry_source,...}],joints[{joint_id,prefix,reaction_n,preload_n,contact_pressure_mpa,slip_margin}],check,plan,has_part_fea,has_assembly}",
        lite: false,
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
        args: &[
            ArgSpec {
                name: "domain",
                ty: "string",
                required: false,
                default: "",
                desc: "只看某个领域，如 generic / handheld / rotorcraft",
            },
            ArgSpec {
                name: "template",
                ty: "bool",
                required: false,
                default: "false",
                desc: "1 = 返回技能入库标准与模板（不列技能）",
            },
        ],
        returns: "{total,groups:[{domain,skills:[…]}],broken:[…]} | template=1 为 {schema,standard[],template,doc}",
        lite: true,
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
        lite: true,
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
        returns: "{skill,ok,kind,weight,level,version,seconds,vars,steps:[{id,tool,ok,ms,data|error}],artifacts:[{path,exists}],gates,hint}",
        lite: true,
    },
    ToolSpec {
        name: "skill.create",
        group: "skill",
        summary: "给自己造技能（写类，会弹审批）：把重复流程沉淀成外部技能 .yuheng/skills/<id>.json（步骤可调用注册表工具或自制 local.<name>）；自动推断输入、自动声明 risk、按八条审计校验；下一轮起进技能摘要，可用 skill.get / skill.run 直接执行。",
        safety: Safety::WritesFs,
        args: A_SKILL_CREATE,
        returns: "{ok,id,group:external,path,review_status,weight,steps,tools[],note} | 不合法时返回明确错误原因",
        lite: false,
    },
    ToolSpec {
        name: "skill.audit",
        group: "skill",
        summary: "技能合法性审计（八条）：协议/引用/安全/可验收/来源哈希/权重/合并重复/命名冲突；返回 legal/errors/warnings/weight/builtin/hash 与 need_merge 候选。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec {
            name: "id",
            ty: "string",
            required: false,
            default: "",
            desc: "只审计某条技能 id（留空审计全部）",
        }],
        returns: "{legal,total,legal_count,illegal_count,skills:[{id,path,legal,builtin,weight,level,hash,errors,warnings}],broken[],need_merge[],lock{},policy{}}",
        lite: false,
    },
    ToolSpec {
        name: "skill.lock",
        group: "skill",
        summary: "重算并写入 skills.lock.json：把 skills/ 顶层内置技能的 id/version/path/sha256/weight/source/builtin/aliases 锁定；dry_run=1 只算不写。",
        safety: Safety::WritesFs,
        args: &[ArgSpec {
            name: "dry_run",
            ty: "bool",
            required: false,
            default: "0",
            desc: "1 = 只返回重算结果，不写 skills.lock.json",
        }],
        returns: "{ok,path,count,lock{schema,aliases,skills[]}}",
        lite: false,
    },
    ToolSpec {
        name: "skill.merge",
        group: "skill",
        summary: "合并同 direction 且只差域/默认值的技能：domains 并集 + profiles + merged_from + 版本 +1；逐域回归一致才落盘，旧文件归档 skills/_archive/，旧 id 保留为别名。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "ids", ty: "string", required: true, default: "", desc: "逗号分隔的技能 id，第一条为主技能（保留其 id 与文件）" },
            ArgSpec { name: "dry_run", ty: "bool", required: false, default: "0", desc: "1 = 只返回合并草案，不落盘不归档" },
        ],
        returns: "{ok,merged_id,path,version,domains,aliases,merged_from,archived[],regression[],lock_updated}",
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
        name: "team.identity",
        group: "team",
        summary: "成员身份卡 team.identity@1：昵称/岗位/职责/能力/权限 can_write/绑定模型解析（provider、masked base_url）/输出契约/工具白名单/系统提示。",
        safety: Safety::ReadOnly,
        args: A_TEAM_IDENTITY,
        returns: "{schema,agent_id,name,role_title,slot_key,duties,capabilities,can_write,permissions,model{route_id,requested_route_id,bound,status,label,model,provider,base_url_masked,note},output_contract,tools{whitelist,count,readonly_count,write_count},system_prompt}",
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
        summary: "手写事件信封投放：校验 kind/优先级、算去重键、落 .yuheng/events，再投到收件人信箱。",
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
        name: "msg.ask",
        group: "team",
        summary: "成员对话：给某成员发消息并按其身份卡 + 绑定模型生成回复，回复落消息流并标注实际模型。",
        safety: Safety::Executes,
        args: A_MSG_ASK,
        returns: "{agent_id,role_title,room,asked,reply,model{route_id,model,provider,status,note,fallback},usage,json,proposed_actions}",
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
        name: "meeting.speak",
        group: "team",
        summary: "会议发言：按成员身份卡 + 绑定模型生成一轮发言，追加到 meeting.json（带 agent_id/role_title/model）。",
        safety: Safety::Executes,
        args: A_MEETING_SPEAK,
        returns: "{cycle_id,turn{agent_id,role,role_title,round,text,stance,confidence,model,model_status,model_route_id},meeting,model,usage}",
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
        returns: "{decision_id,decision_key,state,default,auto_replay,hits,last_opt,standing_order,due,path,headline,doc_path,need_user}",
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
        name: "assistant.state",
        group: "assistant",
        summary: "个人助手总览：模式（solo/team）、top-1 路线、建议卡、提醒、目标、本地收件箱、确定性自检清单、真实通道状态。",
        safety: Safety::ReadOnly,
        args: A_ASSIST_STATE,
        returns: "{schema,mode{effective,pref,reason,stats,budget,solo_checklist},top_route,suggestions[],reminders[],goals[],inbox[],solo_checklist[],channel{},counts{}}",
        lite: false,
    },
    ToolSpec {
        name: "assistant.route",
        group: "assistant",
        summary: "提前想好路子：返回当前 top-1 下一步路线（一句话 + 推荐 + 来源/详细文档）与备选路线。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{schema,top{headline,recommendation,why,source,suggestion_id?,doc_path?,options?},alternatives[],generated_at,mode}",
        lite: false,
    },
    ToolSpec {
        name: "assistant.suggest",
        group: "assistant",
        summary: "主动建议卡（opinion.card@1）：触发→去重/静默/限频→写详细文档→通知中心/收件箱；action=approve 时才派活 agent.run/skill.run 并回填结果。",
        safety: Safety::WritesFs,
        args: A_ASSIST_SUGGEST,
        returns: "{created,id,headline,recommendation,doc_path,notified,suppressed,dedupe_key,suggestion} | {created:false,skipped:true,reason} | {ok,status,suggestion}",
        lite: false,
    },
    ToolSpec {
        name: "assistant.remind",
        group: "assistant",
        summary: "提醒：到点入本地收件箱并通知；已连接飞书时同步外发，未连接/失败如实标注不假装已发。",
        safety: Safety::WritesFs,
        args: A_ASSIST_REMIND,
        returns: "{saved,reminder} | {count,pending,reminders[],inbox[]} | {fired,items[]}",
        lite: false,
    },
    ToolSpec {
        name: "assistant.goal",
        group: "assistant",
        summary: "助手目标清单（goals.json）：到期前由主动引擎产出建议卡；支持 add/list/done/drop。",
        safety: Safety::WritesFs,
        args: A_ASSIST_GOAL,
        returns: "{goal} | {count,active,goals[]}",
        lite: false,
    },
    ToolSpec {
        name: "assistant.mode",
        group: "assistant",
        summary: "模式切换：按不同模型路由（provider+model+base_url 去重、未失败）判定 solo/team；<2 强制 solo；≥2 默认 solo，set mode=team 才开启；停用/失败自动降级并提示。",
        safety: Safety::WritesFs,
        args: A_ASSIST_MODE,
        returns: "{schema,effective,pref,label,reason,downgraded,downgrade_reason,stats{distinct,models[],failed[]},shared_model,shared_model_note,role_models[],budget{today_tokens,today_calls,by_model[],token_daily_limit},solo_checklist[]}",
        lite: false,
    },
    ToolSpec {
        name: "assistant.tick",
        group: "assistant",
        summary: "内部主动引擎一次 tick（服务端每 15 秒调一次）：到期提醒、模式降级、目标到期、门禁 fail、任务失败、入站群消息相关性建议。",
        safety: Safety::WritesFs,
        args: &[],
        returns: "{ran,at,mode{effective,downgraded,reason},reminders_fired,created[],skipped[],scanned{}}",
        lite: false,
    },
    ToolSpec {
        name: "channel.list",
        group: "team",
        summary: "通道视图：真实飞书连接器状态（含 real）、最近投递记录与兼容旧通道清单（旧 outbox 不再用于决定卡外发）。",
        safety: Safety::ReadOnly,
        args: A_CHANNEL_LIST,
        returns: "{project,connected,real{provider,state,connected,mode,supports_callback,note},deliveries[],channels[],outbox[]}",
        lite: false,
    },
    ToolSpec {
        name: "channel.status",
        group: "team",
        summary: "团队真实通知通道状态（飞书连接器）：是否已连接、是否支持按钮回调、最近真实投递记录；未连接明确标注。",
        safety: Safety::ReadOnly,
        args: A_CHANNEL_STATUS,
        returns: "{schema,provider,connected,state,state_label,mode,mode_label,supports_callback,target_masked,note,deliveries[],legacy_channel_count}",
        lite: false,
    },
    ToolSpec {
        name: "channel.save",
        group: "team",
        summary: "新增/编辑/启停/删除通道；secret 只写不读，落 %LOCALAPPDATA%\\yuheng\\channels.json。",
        safety: Safety::WritesFs,
        args: A_CHANNEL_SAVE,
        returns: "{id,kind,label,caps,enabled,callback,secret_set,saved,created}",
        lite: false,
    },
    ToolSpec {
        name: "channel.test",
        group: "team",
        summary: "通过真实飞书连接器发送测试卡片/消息；未连接时明确报错（不再写假 outbox）。",
        safety: Safety::Executes,
        args: A_CHANNEL_TEST,
        returns: "{connected,provider,result,note}",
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
    ToolSpec {
        name: "ask.user",
        group: "question",
        summary: "需要用户拍板时弹出选项卡（question.card@1）：挂起本轮，用户选完/超时默认/取消后作为工具结果返回。",
        safety: Safety::ReadOnly,
        args: A_ASK_USER,
        returns: "{question_id,status:answered|timeout_default|cancelled|expired,selected:[id],selected_labels:[label],free_text,action,note?}",
        lite: true,
    },
    ToolSpec {
        name: "agent.answer",
        group: "agent",
        summary: "核销一张待答选项卡并恢复 agent 工具循环（POST /agent/answer 的内核实现）。",
        safety: Safety::WritesFs,
        args: A_AGENT_ANSWER,
        returns: "{status,session,reply,steps:[...],question:{...}}",
        lite: false,
    },
    ToolSpec {
        name: "question.list",
        group: "question",
        summary: "列出交互选项卡（先做超时收口），可按会话/状态过滤。",
        safety: Safety::ReadOnly,
        args: A_QUESTION_LIST,
        returns: "{count,cards:[question.card@1]}",
        lite: false,
    },
    ToolSpec {
        name: "question.get",
        group: "question",
        summary: "读一张交互选项卡（含超时收口），刷新恢复时用。",
        safety: Safety::ReadOnly,
        args: A_QUESTION_ID,
        returns: "{question.card@1}",
        lite: false,
    },
    ToolSpec {
        name: "question.pending",
        group: "question",
        summary: "查某会话当前待答的选项卡（刷新页面后恢复待答卡）。",
        safety: Safety::ReadOnly,
        args: A_QUESTION_PENDING,
        returns: "{session,pending:question.card@1|null}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.list",
        group: "plugin",
        summary: "插件管理：列出已安装插件（manifest/权限/启停/工具/健康）与传统发现路径插件。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{root,count,plugins:[{id,installed,enabled,version,entry_exists,permissions,tools}],legacy:[...]}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.install",
        group: "plugin",
        summary: "安装插件 zip（base64 或项目内 path）：校验 manifest/entry/权限后解压到 .yuheng/plugins/<id>/ 并热加载工具。",
        safety: Safety::Executes,
        args: A_PLUGIN_INSTALL,
        returns: "{id,installed,enabled,tools:[...],permissions,installed_now}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.update",
        group: "plugin",
        summary: "升级已安装插件（= plugin.install + update=1，替换同名 id 目录并重载）。",
        safety: Safety::Executes,
        args: A_PLUGIN_INSTALL,
        returns: "{id,installed,enabled,tools:[...],installed_now}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.uninstall",
        group: "plugin",
        summary: "卸载插件：删除 .yuheng/plugins/<id>/ 并重载注册表（其工具从 /tools 消失）。",
        safety: Safety::WritesFs,
        args: A_PLUGIN_ID,
        returns: "{ok,id,removed}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.enable",
        group: "plugin",
        summary: "启用插件（移除 .disabled 标记并重载注册表）。",
        safety: Safety::WritesFs,
        args: A_PLUGIN_ID,
        returns: "{id,enabled,loaded,tools}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.disable",
        group: "plugin",
        summary: "停用插件（写 .disabled 标记并重载：/tools 不再出现其工具，子进程调用被拒）。",
        safety: Safety::WritesFs,
        args: A_PLUGIN_ID,
        returns: "{id,enabled,loaded,tools}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.health",
        group: "plugin",
        summary: "插件健康：入口存在/manifest 合法/是否加载/调用与越权统计。",
        safety: Safety::ReadOnly,
        args: A_PLUGIN_HEALTH,
        returns: "{count,plugins:[{id,status,manifest_ok,entry_exists,enabled,loaded,calls,ok_calls,deny_calls,timeout_calls,last}]}",
        lite: false,
    },
    ToolSpec {
        name: "plugin.logs",
        group: "plugin",
        summary: "插件日志：调用/越权拒绝/超时（最新在前）。",
        safety: Safety::ReadOnly,
        args: A_PLUGIN_LOGS,
        returns: "{id,path,count,entries:[{ts,kind,tool,ok,ms,arg?,value?,reason?,code?,error?}]}",
        lite: false,
    },
    ToolSpec {
        name: "voice.upload",
        group: "voice",
        summary: "上传/保存一段语音到 .yuheng/voice/（≤5 分钟、≤20MB；支持 wav/mp3/m4a/ogg/webm/opus/flac）。",
        safety: Safety::WritesFs,
        args: A_VOICE_UPLOAD,
        returns: "{id,filename,bytes,duration_s,audio_file,created_at}",
        lite: false,
    },
    ToolSpec {
        name: "voice.transcribe",
        group: "voice",
        summary: "语音转写（带时间戳）：默认本地 whisper.cpp sidecar；云端需显式同意（先记同意再发请求）；无引擎时回安装引导。",
        safety: Safety::Executes,
        args: A_VOICE_TRANSCRIBE,
        returns: "{ok,id,engine,model,text,segments:[{start,end,text}],guide?|code?|message?}",
        lite: false,
    },
    ToolSpec {
        name: "voice.summarize",
        group: "voice",
        summary: "转写 → 模型纪要 + opinion.card@1 观点卡选项 + 详细文档（docs/voice/<id>-discussion.md）；无模型只回转写。",
        safety: Safety::Executes,
        args: A_VOICE_ID,
        returns: "{ok,id,card:{opinion.card@1},doc_path} | {ok:false,code:no_model,transcript_only:true,text,segments}",
        lite: false,
    },
    ToolSpec {
        name: "voice.list",
        group: "voice",
        summary: "列出语音记录（文件、时长、是否有转写/纪要/选择）。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{dir,count,items:[{id,filename,duration_s,bytes,audio_deleted,has_transcript,has_summary,has_choice,headline,chosen}],limits}",
        lite: false,
    },
    ToolSpec {
        name: "voice.get",
        group: "voice",
        summary: "读一条语音记录的完整内容（转写/纪要观点卡/选择）。",
        safety: Safety::ReadOnly,
        args: A_VOICE_ID,
        returns: "{voice.item@1}",
        lite: false,
    },
    ToolSpec {
        name: "voice.choose",
        group: "voice",
        summary: "对观点卡选项拍板：决定落 .yuheng/decisions/，非「不做」选项再建任务 .yuheng/tasks/。",
        safety: Safety::WritesFs,
        args: A_VOICE_CHOOSE,
        returns: "{ok,id,choice,decision_path,task_path|null}",
        lite: false,
    },
    ToolSpec {
        name: "voice.delete",
        group: "voice",
        summary: "删除语音：默认只删音频文件并标记 audio_deleted；purge=1 连元信息/观点卡/纪要一起删。",
        safety: Safety::WritesFs,
        args: A_VOICE_DELETE,
        returns: "{ok,id,audio_deleted,purge,deleted:[path]}",
        lite: false,
    },
    ToolSpec {
        name: "skill.dryrun",
        group: "skill",
        summary: "技能逐步试运行：只读步骤真调工具，写/执行步骤跳过并注明；可用 stop_after 只试前 N 步。",
        safety: Safety::ReadOnly,
        args: A_SKILL_DRYRUN,
        returns: "{skill,ok,executed,skipped,steps:[{id,tool,ok,data?,skipped?,note?,error?}]}",
        lite: false,
    },
    ToolSpec {
        name: "skill.import",
        group: "skill",
        summary: "导入技能 JSON（yuheng/skill@1，兼容旧协议 1 个版本）：校验缺工具/占位符/schema/id 冲突 → 写草稿区待审查。",
        safety: Safety::WritesFs,
        args: A_SKILL_IMPORT,
        returns: "{ok,id,group:draft,path,review_status,weight} | {ok:false,code:invalid,problems:[...]}",
        lite: false,
    },
    ToolSpec {
        name: "skill.export",
        group: "skill",
        summary: "导出技能 JSON（原样文本 + 文件名）。",
        safety: Safety::ReadOnly,
        args: A_SKILL_ID,
        returns: "{id,group,filename,json}",
        lite: false,
    },
    ToolSpec {
        name: "skill.review",
        group: "skill",
        summary: "审查队列：列出待审草稿；approve / reject / weight 处理草稿（内置技能不由这里改）。",
        safety: Safety::WritesFs,
        args: A_SKILL_REVIEW,
        returns: "{count,items:[...]} | {ok,id,action,review_status,weight,note}",
        lite: false,
    },
    ToolSpec {
        name: "skill.delete_draft",
        group: "skill",
        summary: "删除草稿/外部技能文件（内置技能受 lock 保护不可删）。",
        safety: Safety::WritesFs,
        args: A_SKILL_ID,
        returns: "{ok,id,removed}",
        lite: false,
    },
    ToolSpec {
        name: "device.pair.start",
        group: "mobile",
        summary: "PC 端发起手机配对：一次性 6 位配对码（5 分钟）+ 局域网地址 + 二维码矩阵（无云中继）。",
        safety: Safety::WritesFs,
        args: A_DEVICE_EMPTY,
        returns: "{code,expires_at,ttl_s,host,port,url,qr:{version,size,modules:[...]}}",
        lite: false,
    },
    ToolSpec {
        name: "device.pair.claim",
        group: "mobile",
        summary: "提交配对码换设备 token（一次性码；限流；token 只存摘要）。",
        safety: Safety::WritesFs,
        args: &[
            ArgSpec { name: "code", ty: "string", required: true, default: "", desc: "6 位配对码" },
            ArgSpec { name: "device_name", ty: "string", required: false, default: "", desc: "设备名" },
        ],
        returns: "{ok,device_id,name,token,created_at}",
        lite: false,
    },
    ToolSpec {
        name: "device.list",
        group: "mobile",
        summary: "已配对设备列表（不含令牌）与手机端地址。",
        safety: Safety::ReadOnly,
        args: A_DEVICE_EMPTY,
        returns: "{count,active,devices:[{id,name,created_at,last_seen_at,revoked}],mobile_url}",
        lite: false,
    },
    ToolSpec {
        name: "device.revoke",
        group: "mobile",
        summary: "撤销设备（id 或 all）：撤销后该设备调 /m/api/* 立即被拒。",
        safety: Safety::WritesFs,
        args: &[ArgSpec { name: "id", ty: "string", required: true, default: "", desc: "设备 id 或 all" }],
        returns: "{ok,revoked,devices:[...]}",
        lite: false,
    },
    ToolSpec {
        name: "mobile.cards",
        group: "mobile",
        summary: "手机端卡片聚合：待答选项卡 / 观点卡 / 待决决定卡 / 挂起工具审批。",
        safety: Safety::ReadOnly,
        args: A_DEVICE_EMPTY,
        returns: "{generated_at,counts,{question,opinion,decision,tool,total},cards:[{kind,id,title,card}]}",
        lite: false,
    },
    ToolSpec {
        name: "mobile.decide",
        group: "mobile",
        summary: "手机/飞书回调/签名链接共用的审批与决定入口：必须 confirm=true、限流、写审计。",
        safety: Safety::WritesFs,
        args: A_MOBILE_DECIDE,
        returns: "{ok,kind,id,via,result}",
        lite: false,
    },
    ToolSpec {
        name: "mobile.signed_link",
        group: "mobile",
        summary: "为一张卡生成一次性签名深链（/m?link=token），过期或使用后失效。",
        safety: Safety::WritesFs,
        args: A_MOBILE_LINK,
        returns: "{token,kind,id,url,expires_at}",
        lite: false,
    },
    ToolSpec {
        name: "mobile.card_text",
        group: "mobile",
        summary: "IM 降级协议：把一张卡编成文本摘要 + 深链（一次性签名链接）。",
        safety: Safety::WritesFs,
        args: A_MOBILE_CARD_TEXT,
        returns: "{text,url,mobile_url}",
        lite: false,
    },
    ToolSpec {
        name: "pcb.lib",
        group: "pcb",
        summary: "查本机器件库（只读）：按关键词/分类返回封装、引脚数、间距与备注，供选型与 BOM 用。",
        safety: Safety::ReadOnly,
        args: A_PCB_LIB,
        returns: "{query,category,total,parts:[{key,name,category,package,pins,pitch_mm,body_mm,mount,tags,note}]}",
        lite: false,
    },
    ToolSpec {
        name: "pcb.sch",
        group: "pcb",
        summary: "一句话规格 → 原理图/网表/BOM/ERC（写类，会弹审批）：产出 bom.csv、netlist.json、schematic.svg/json、erc.json；超出 TP4056 线性充电拓扑的规格会明确拒绝。",
        safety: Safety::WritesFs,
        args: A_PCB_SCH,
        returns: "{ok,board,out,parts,pads,connected_pads,nets,ichg_ma,rprog,files[],erc,warnings[]}",
        lite: false,
    },
    ToolSpec {
        name: "pcb.route",
        group: "pcb",
        summary: "按网表布局并做两层 A* 布线（写类，会弹审批）：产出 board.json 与 Gerber/钻孔；布不通会如实报失败且不产出 Gerber。",
        safety: Safety::WritesFs,
        args: A_PCB_ROUTE,
        returns: "{ok,out,board,size_mm,layers,nets,routed_nets,segments,vias,trace_len_mm,files[]}",
        lite: false,
    },
    ToolSpec {
        name: "pcb.dfm",
        group: "pcb",
        summary: "制造规则检查（只读，不写盘）：查最小线宽/间距/焊盘间距/板边距/孔径环宽/网络连通性，返回 JSON。",
        safety: Safety::ReadOnly,
        args: A_PCB_DFM,
        returns: "{schema,board,ok,rules:[{id,ok,detail}],errors[],summary{min_trace_width_mm,min_clearance_mm,min_edge_mm,min_drill_mm,annular_ring_mm,nets,unrouted}}",
        lite: false,
    },
    ToolSpec {
        name: "pcb.pack",
        group: "pcb",
        summary: "先复算 DFM（不通过就拒绝），再把全部产物打成 fab-package.zip + manifest.json（sha256）（写类，会弹审批）。",
        safety: Safety::WritesFs,
        args: A_PCB_PACK,
        returns: "{ok,out,package,package_bytes,file_count,total_bytes,manifest,dfm_ok,files[]}",
        lite: false,
    },
    ToolSpec {
        name: "web.search",
        group: "web",
        summary: "联网搜索（查资料/查一下/最新信息/新闻/网页）：用关键词在公开搜索引擎里查，返回标题、链接与摘要；只读，只查东西，不登录、不写入。",
        safety: Safety::ReadOnly,
        args: A_WEB_SEARCH,
        returns: "{query,engine,count,results:[{title,url,snippet}],note}",
        lite: false,
    },
    ToolSpec {
        name: "web.fetch",
        group: "web",
        summary: "读取公开网页正文（只读，只查东西）：抓取 http/https 页面并转成纯文本返回，可限制返回字符数；内网与本机地址会被拒绝。",
        safety: Safety::ReadOnly,
        args: A_WEB_FETCH,
        returns: "{url,final_url,status,chars,truncated,text}",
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

/// 注册表快照：切片整体 leak 成 &'static，调用方拿到的仍是 &'static ToolSpec；
/// 安装/启停/卸载插件后 `reload()` 原子替换整份快照（旧快照很小，进程生命周期内可忽略）。
struct Snap {
    tools: &'static [ToolSpec],
    owner: HashMap<&'static str, usize>,
    plugins: &'static [PluginInfo],
    routes: &'static [Route],
    hints: &'static [&'static str],
}

static REG: OnceLock<RwLock<Snap>> = OnceLock::new();
static INITED: AtomicBool = AtomicBool::new(false);

fn freeze(reg: Reg) -> Snap {
    Snap {
        tools: Box::leak(reg.tools.into_boxed_slice()),
        owner: reg.owner,
        plugins: Box::leak(reg.plugins.into_boxed_slice()),
        routes: Box::leak(reg.routes.into_boxed_slice()),
        hints: Box::leak(reg.hints.into_boxed_slice()),
    }
}

fn builtin_snap() -> Snap {
    freeze(Reg {
        tools: BUILTIN.to_vec(),
        owner: HashMap::new(),
        plugins: Vec::new(),
        routes: Vec::new(),
        hints: Vec::new(),
    })
}

/// 启动时调用一次：扫描并加载插件。失败只打日志，不影响内核启动。
pub fn init(root: &Path) {
    if INITED.swap(true, Ordering::SeqCst) {
        return;
    }
    let snap = freeze(build(root));
    let lock = REG.get_or_init(|| RwLock::new(builtin_snap()));
    *lock.write().unwrap_or_else(|e| e.into_inner()) = snap;
}

/// 插件安装/启停/卸载后重建注册表快照（动态生效，不需要重启内核）。
pub fn reload(root: &Path) {
    let snap = freeze(build(root));
    let lock = REG.get_or_init(|| RwLock::new(builtin_snap()));
    *lock.write().unwrap_or_else(|e| e.into_inner()) = snap;
}

/// 单元测试不启动插件进程，仅注入工具元数据以验证安全级别/审批规则。
#[cfg(test)]
pub fn register_test_tool(tool: ToolSpec) {
    let lock = REG.get_or_init(|| RwLock::new(builtin_snap()));
    let mut guard = lock.write().unwrap_or_else(|e| e.into_inner());
    if guard.tools.iter().any(|t| t.name == tool.name) {
        return;
    }
    // 在当前快照上追加；不能像旧实现那样先替换成 builtin_snap，
    // 否则并行测试每注册一个工具都会丢掉其他测试刚注册的插件工具。
    let mut tools = guard.tools.to_vec();
    tools.push(tool);
    *guard = freeze(Reg {
        tools,
        owner: guard.owner.clone(),
        plugins: guard.plugins.to_vec(),
        routes: guard.routes.to_vec(),
        hints: guard.hints.to_vec(),
    });
}

fn absorb(reg: &mut Reg, mut info: PluginInfo, tools: Vec<ToolSpec>, routes: Vec<Route>, hint: &'static str) {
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
    info.system_hint = hint;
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

fn build(root: &Path) -> Reg {
    let mut reg = Reg {
        tools: BUILTIN.to_vec(),
        owner: HashMap::new(),
        plugins: Vec::new(),
        routes: Vec::new(),
        hints: Vec::new(),
    };
    // 1) 传统发现路径（exe 同目录 / plugins/ / YUHENG_PLUGINS）
    for exe in plugin::discover(root) {
        match plugin::describe(&exe) {
            Ok(d) => {
                let info = d.info;
                let (tools, routes) = (d.tools, d.routes);
                let hint = info.system_hint;
                absorb(&mut reg, info, tools, routes, hint);
            }
            Err(e) => eprintln!("[plugin] {} 跳过：{}", exe.display(), e),
        }
    }
    // 2) 管理式插件：<root>/.yuheng/plugins/<id>/manifest.json（停用或带 .disabled 标记的不加载）
    for (dir, m, exe) in plugin::discover_managed(root) {
        if !m.enabled || plugin::is_disabled_marker(&dir) {
            continue;
        }
        if !exe.is_file() {
            eprintln!("[plugin] {} 入口不存在：{}", m.id, exe.display());
            continue;
        }
        match plugin::describe(&exe) {
            Ok(d) => {
                let mut info = d.info;
                info.managed = true;
                info.plugin_id = m.id.clone();
                info.dir = Some(dir.clone());
                info.manifest = Some(m.clone());
                if info.name.trim().is_empty() {
                    info.name = m.id.clone();
                }
                let (tools, routes) = (d.tools, d.routes);
                let hint = info.system_hint;
                absorb(&mut reg, info, tools, routes, hint);
            }
            Err(e) => eprintln!("[plugin] {}（{}）跳过：{}", m.id, exe.display(), e),
        }
    }
    reg
}

fn reg() -> std::sync::RwLockReadGuard<'static, Snap> {
    let lock = REG.get_or_init(|| RwLock::new(builtin_snap()));
    lock.read().unwrap_or_else(|e| e.into_inner())
}

pub fn all() -> &'static [ToolSpec] {
    let tools: &'static [ToolSpec] = reg().tools;
    tools
}

pub fn find(name: &str) -> Option<&'static ToolSpec> {
    let g = reg();
    let tools: &'static [ToolSpec] = g.tools;
    for t in tools {
        if t.name == name {
            return Some(t);
        }
    }
    None
}

/// 该工具属于哪个插件；None = 内核内建。
pub fn owner_of(name: &str) -> Option<usize> {
    reg().owner.get(name).copied()
}

pub fn plugin_at(idx: usize) -> Option<&'static PluginInfo> {
    let g = reg();
    let plugins: &'static [PluginInfo] = g.plugins;
    plugins.get(idx)
}

pub fn plugins() -> &'static [PluginInfo] {
    let plugins: &'static [PluginInfo] = reg().plugins;
    plugins
}

/// 按 `METHOD + path` 找插件声明的 HTTP 路由。
pub fn route(method: &str, path: &str) -> Option<&'static Route> {
    let g = reg();
    let routes: &'static [Route] = g.routes;
    for r in routes {
        if r.method == method && r.path == path {
            return Some(r);
        }
    }
    None
}

/// 插件自带的系统提示附加段（领域默认值、推荐工具顺序等）。
pub fn system_hints() -> &'static [&'static str] {
    let hints: &'static [&'static str] = reg().hints;
    hints
}

pub fn tools_json(root: &Path) -> Json {
    let r = reg();
    let mut arr = Vec::new();
    for t in r.tools {
        let mut o = t.json();
        if let Some(i) = r.owner.get(t.name) {
            if let Some(p) = r.plugins.get(*i) {
                o.set("plugin", Json::Str(p.name.clone()));
                if p.managed {
                    o.set("managed", Json::Bool(true));
                }
            }
        }
        // M2：归属插件/分类/当前项目是否可用（manifest v2）
        let st = crate::pluginmeta::tool_state(root, t.name);
        o.set("plugin_id", Json::Str(st.plugin.clone()));
        o.set("category", Json::Str(st.category.clone()));
        o.set("priority", Json::Num(st.priority as f64));
        o.set("available", Json::Bool(st.ok));
        o.set("admin", Json::Bool(st.admin));
        if !st.reason.is_empty() {
            o.set("unavailable_reason", Json::Str(st.reason.clone()));
        }
        arr.push(o);
    }
    Json::Arr(arr)
}

pub fn plugins_json() -> Json {
    let g = reg();
    let mut arr = Vec::new();
    for p in g.plugins {
        let mut o = Json::obj();
        o.set("name", Json::Str(p.name.clone()));
        o.set("version", Json::Str(p.version.clone()));
        o.set("description", Json::Str(p.description.clone()));
        o.set("exe", Json::Str(p.exe.display().to_string()));
        o.set("tools", Json::Num(p.tool_count as f64));
        o.set("managed", Json::Bool(p.managed));
        if !p.plugin_id.is_empty() {
            o.set("id", Json::Str(p.plugin_id.clone()));
        }
        if let Some(m) = &p.manifest {
            o.set("permissions", m.permissions.to_json());
            o.set("timeout_s", Json::Num(m.timeout_s as f64));
        }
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
    let (exe, policy) = {
        let g = reg();
        match g.plugins.get(idx) {
            Some(p) => (p.exe.clone(), p.dir.clone().zip(p.manifest.clone())),
            None => return Err(ToolError::new("plugin", format!("插件下标 {} 不存在", idx))),
        }
    };
    // fwlab.run --wait 的 Python 桥最长可到 1000 秒；插件进程本身必须比它
    // 多留收尾时间，不能在内核默认 60 秒处被提前终止。后台 run 仍很快返回。
    let is_fwlab_wait = tool == "fwlab.run"
        && args.get("wait").map(|v| v != "false" && v != "0").unwrap_or(false);
    let timeout = if is_fwlab_wait {
        let task_timeout = args
            .get("timeout")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or_else(|| if args.get("mode").map(String::as_str) == Some("simulate") {
                90
            } else {
                120
            });
        // 必须大于 Python 桥的 timeout+30；最大任务 3600s 时为 3660s。
        Some(task_timeout.saturating_add(60))
    } else {
        None
    };
    match policy {
        Some((dir, m)) => {
            if let Some(limit) = timeout {
                plugin::call_managed_with_timeout(root, &dir, &m, &exe, tool, args, limit)
            } else {
                plugin::call_managed(root, &dir, &m, &exe, tool, args)
            }
        }
        None => plugin::call_with_timeout(root, &exe, tool, args, timeout),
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
