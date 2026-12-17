//! 无人机交付链领域的工具描述表。
//!
//! 这张表只属于插件：内核不知道门禁、试验台、仿真、链路的任何字段。
//! `describe` 子命令把它连同 HTTP 路由一起交给内核。

use yuheng_daemon::json::Json;
use yuheng_daemon::spec::{self, ArgSpec, Safety, ToolSpec};

pub const PLUGIN_NAME: &str = "drone";
pub const PLUGIN_DESC: &str = "无人机交付链领域工具：门禁 / 试验台 / 仿真 / 链路 / 3D 资产 / 交付件";

pub const SYSTEM_HINT: &str = "\
本项目默认值按当前工作区动态解析（用户没特别说就自动选唯一可用项，不再写死样件名）：
- 交付包 project = 当前工作区 deliverables 下唯一含 chain_report.json / gates 的目录；多个或没有时需显式选择
- 链路 run = runs/<project>（或显式指定 runs/<name>）
- 3D 资产 name = 当前工作区唯一含 asset.json 的交付包；多个或没有时需显式选择
- 查门禁先调 gate.brief（不需要参数，直接回「哪几道没过」），再按需 gates.open / gate.get
- 仿真与实测：sim.list → sim.report / rig.report / aero.levels / sim.physics
- 3D 试验台：bench.report / bench.scene；3D 资产：model.asset
- 跑全链路：chain.run（写/执行类，会先挂起等用户批准）";

const A_BENCH: &[ArgSpec] = &[ArgSpec {
    name: "case",
    ty: "string",
    required: false,
    default: "",
    desc: "案例号 BC-01…BC-07，留空返回全部",
}];

const A_CHAIN_RUN: &[ArgSpec] = &[
    ArgSpec { name: "mode", ty: "string", required: false, default: "audit", desc: "audit（G0–G7）或 all（全链 G0–G13）" },
    ArgSpec { name: "run", ty: "string", required: false, default: "", desc: "runs/<name>，留空按当前交付包推断" },
    ArgSpec { name: "fast", ty: "bool", required: false, default: "true", desc: "跳过慢步骤（3D 重建）" },
    ArgSpec {
        name: "deliverable",
        ty: "string",
        required: false,
        default: "",
        desc: "3D 交付目录 deliverables/<name>，留空取当前唯一交付包；多个时需选择",
    },
];

const A_CHAIN_STATE: &[ArgSpec] = &[
    ArgSpec { name: "mode", ty: "string", required: false, default: "audit", desc: "audit 或 all，与 chain.run 一致" },
    ArgSpec { name: "run", ty: "string", required: false, default: "", desc: "runs/<name>，留空按当前交付包推断" },
];

const A_GATE: &[ArgSpec] = &[
    ArgSpec { name: "project", ty: "string", required: false, default: "", desc: "交付包名 deliverables/<project>，留空取当前唯一交付包" },
    ArgSpec { name: "gate", ty: "string", required: true, default: "", desc: "门禁号，如 G10" },
];

const A_PROJECT: &[ArgSpec] = &[ArgSpec {
    name: "project",
    ty: "string",
    required: false,
    default: "",
    desc: "交付包名 deliverables/<project>，留空取当前唯一交付包",
}];

const A_PROJECT_RUN: &[ArgSpec] = &[
    ArgSpec { name: "project", ty: "string", required: false, default: "", desc: "交付包名，留空取当前唯一交付包" },
    ArgSpec { name: "run", ty: "string", required: false, default: "", desc: "runs/<name>，读 G0–G6 用；留空按当前交付包推断" },
];

const A_RUN: &[ArgSpec] = &[
    ArgSpec { name: "run", ty: "string", required: true, default: "", desc: "runs/<name> 目录" },
    ArgSpec { name: "fast", ty: "bool", required: false, default: "true", desc: "跳过 slow 步骤" },
];

const A_SIM: &[ArgSpec] = &[ArgSpec {
    name: "name",
    ty: "string",
    required: false,
    default: "",
    desc: "报告名（不含 .json），如 rig_report；留空返回索引",
}];

const A_STREAM: &[ArgSpec] = &[
    ArgSpec { name: "mode", ty: "string", required: false, default: "audit", desc: "audit 或 all" },
    ArgSpec { name: "run", ty: "string", required: false, default: "", desc: "runs/<name>，留空按当前交付包推断" },
    ArgSpec { name: "offset", ty: "int", required: false, default: "0", desc: "已推送的日志字节数（由内核递增）" },
];

const FW_TARGET: ArgSpec = ArgSpec { name: "target", ty: "string", required: true, default: "", desc: "target id，如 atl-fc405 / esp32s3-bringup" };
const FW_WORK: ArgSpec = ArgSpec { name: "work", ty: "string", required: false, default: "", desc: "项目内 work 目录，如 work/atlas4" };
const FW_FIRMWARE: ArgSpec = ArgSpec { name: "firmware", ty: "string", required: false, default: "", desc: "项目内固件根；缺省由 work/firmware 解析" };
const FW_NETLIST: ArgSpec = ArgSpec { name: "netlist", ty: "string", required: false, default: "", desc: "可选网表路径；必须位于项目根内" };
const FW_TASK_ID: ArgSpec = ArgSpec { name: "task_id", ty: "string", required: false, default: "", desc: "任务 id；status 省略时取最近/当前任务" };
const FW_TASK_ID_REQ: ArgSpec = ArgSpec { name: "task_id", ty: "string", required: true, default: "", desc: "任务 id" };

const A_FW_TARGETS: &[ArgSpec] = &[FW_WORK];
const A_FW_BOARD: &[ArgSpec] = &[FW_TARGET, FW_WORK, FW_FIRMWARE, FW_NETLIST];
const A_FW_PREPARE: &[ArgSpec] = &[FW_TARGET, FW_WORK, FW_FIRMWARE, FW_NETLIST];
const A_FW_BUILD: &[ArgSpec] = &[
    FW_TARGET,
    FW_WORK,
    FW_FIRMWARE,
    ArgSpec { name: "timeout", ty: "int", required: false, default: "1200", desc: "固定构建脚本超时秒数 1..3600" },
];
const A_FW_IDENTIFY: &[ArgSpec] = &[
    FW_TARGET,
    ArgSpec { name: "port", ty: "string", required: false, default: "", desc: "显式串口；禁止自动选口写入" },
    ArgSpec { name: "probe", ty: "string", required: false, default: "", desc: "调试探针类型/序列号" },
];
const A_FW_RUN: &[ArgSpec] = &[
    FW_TARGET,
    ArgSpec { name: "mode", ty: "string", required: true, default: "", desc: "visual=仅演练；simulate=真实指令仿真；flash=真实写入（独立证据等级）" },
    FW_WORK,
    FW_FIRMWARE,
    FW_NETLIST,
    ArgSpec { name: "wait", ty: "bool", required: false, default: "false", desc: "false=创建后台任务立即返回；true=等待终态" },
    ArgSpec { name: "timeout", ty: "int", required: false, default: "", desc: "任务总超时秒数 1..3600；simulate 缺省取 target timeout" },
    ArgSpec { name: "port", ty: "string", required: false, default: "", desc: "真实 flash 必须显式指定端口" },
    ArgSpec { name: "probe", ty: "string", required: false, default: "", desc: "SWD/JTAG 探针" },
    ArgSpec { name: "scenario", ty: "string", required: false, default: "", desc: "仅 visual：wrong_chip/hash_mismatch/missing_swd" },
    ArgSpec { name: "physical_confirm", ty: "bool", required: false, default: "false", desc: "真实 flash 必须 true；仍需一次性审批，不代表已接线/上电" },
    ArgSpec { name: "erase_all", ty: "bool", required: false, default: "false", desc: "危险：全片擦除（含固件与校准数据）；默认仅写清单声明区域" },
];
const A_FW_STATUS: &[ArgSpec] = &[
    FW_TASK_ID,
    ArgSpec { name: "target", ty: "string", required: false, default: "", desc: "按 target 取最近任务" },
    FW_WORK,
    FW_FIRMWARE,
];
const A_FW_LOG: &[ArgSpec] = &[
    FW_TASK_ID_REQ,
    FW_WORK,
    FW_FIRMWARE,
    ArgSpec { name: "offset", ty: "int", required: false, default: "0", desc: "字节偏移（不是行数）" },
    ArgSpec { name: "limit", ty: "int", required: false, default: "65536", desc: "最多读取字节数，上限 262144" },
];
const A_FW_CANCEL: &[ArgSpec] = &[FW_TASK_ID_REQ, FW_WORK, FW_FIRMWARE];
const A_FW_REPORT: &[ArgSpec] = &[
    FW_TASK_ID,
    ArgSpec { name: "target", ty: "string", required: false, default: "", desc: "读该 target 的 latest 报告；与 task_id 至少一个" },
    FW_WORK,
    FW_FIRMWARE,
];
const A_FW_EXPORT: &[ArgSpec] = &[
    FW_WORK,
    FW_TASK_ID,
    ArgSpec { name: "package", ty: "string", required: true, default: "", desc: "项目内交付包目录；只写 <package>/firmware/fwlab/" },
];

pub static TOOLS: &[ToolSpec] = &[
    ToolSpec {
        name: "fwlab.doctor", group: "firmware",
        summary: "只读探测 Python、esptool、QEMU、Renode、OpenOCD、Arm GCC、PlatformIO 与 pyserial；installed 不等于目标板模型已验证。",
        safety: Safety::ReadOnly, args: &[],
        returns: "{tools:{...},target_support_verified,note}", lite: true,
    },
    ToolSpec {
        name: "fwlab.targets", group: "firmware",
        summary: "列出固件目标、角色、MCU、仿真后端与镜像清单配置。",
        safety: Safety::ReadOnly, args: A_FW_TARGETS,
        returns: "{targets:[{id,role,mcu,backend,images_manifest,required_role}]}", lite: true,
    },
    ToolSpec {
        name: "fwlab.scan", group: "firmware",
        summary: "只读枚举 COM/USB/PnP/调试器候选；不连接、不复位、不写入。普通串口 guess 不能自动认定目标板。",
        safety: Safety::ReadOnly, args: &[],
        returns: "{candidates:[{kind,port,description,vid,pid,probe,confidence}]}", lite: true,
    },
    ToolSpec {
        name: "fwlab.build", group: "firmware",
        summary: "只运行 target 绑定的项目内固定构建脚本（ESP32-S3 为离线优先 PlatformIO），校验真实 flasher 偏移后生成镜像清单；不接受任意命令，不产生仿真/烧录证据。",
        safety: Safety::Executes, args: A_FW_BUILD,
        returns: "{built,images,source_set_sha256,image_set_sha256,manifest_sha256,build}", lite: false,
    },
    ToolSpec {
        name: "fwlab.prepare", group: "firmware",
        summary: "校验网表、源码集、已有镜像清单和实际文件哈希，写 work/firmware/fwlab/prepare.json；不重新构建或掩盖源码变脏。",
        safety: Safety::WritesFs, args: A_FW_PREPARE,
        returns: "{ready,prepare_path,source_set_sha256,image_set_sha256,manifest_sha256,netlist}", lite: false,
    },
    ToolSpec {
        name: "fwlab.board", group: "firmware",
        summary: "只读返回真实 PCB 焊盘坐标、U1/J7/J8、SWD/UART 网络与封装脚号缺失状态；不猜坐标或封装。",
        safety: Safety::ReadOnly, args: A_FW_BOARD,
        returns: "{pass,status,pads,nets,checks,package_pin_verified}", lite: false,
    },
    ToolSpec {
        name: "fwlab.identify", group: "firmware",
        summary: "对显式 port 执行只读 chip_id/flash_id，解析 MAC/Flash 并核对 ESP32-S3；可能复位目标但不写 Flash。禁止自动选口，属于 executes，禁止自动审批。",
        safety: Safety::Executes, args: A_FW_IDENTIFY,
        returns: "{chip,chip_id,mac,flash_id,flash_size_bytes,write_performed:false}", lite: false,
    },
    ToolSpec {
        name: "fwlab.run", group: "firmware",
        summary: "创建受控任务。visual 仅演示流程且绝不操作硬件；simulate 执行真实指令仿真但不证明电气/外设/试飞；flash 真实写入需 physical_confirm + 一次性审批，成功也不等于启动或飞行正常。默认后台，wait=true 等待终态。",
        safety: Safety::Executes, args: A_FW_RUN,
        returns: "后台 {task_id,state,pid,timeout_s}；wait 返回 {state,verdict,report,report_path}", lite: false,
    },
    ToolSpec {
        name: "fwlab.status", group: "firmware",
        summary: "读取 queued/preparing/running/verifying/collecting/succeeded/failed/cancelled/timed_out 状态、真实阶段权重、pid/exit_code 与报告路径。",
        safety: Safety::ReadOnly, args: A_FW_STATUS,
        returns: "task.json + report_available/log_available", lite: true,
    },
    ToolSpec {
        name: "fwlab.log", group: "firmware",
        summary: "按字节 offset 增量读取任务主执行日志；UTF-8 边界安全，单次最多 256KiB。",
        safety: Safety::ReadOnly, args: A_FW_LOG,
        returns: "{text,next_offset,eof,size_bytes,files}", lite: true,
    },
    ToolSpec {
        name: "fwlab.cancel", group: "firmware",
        summary: "向任务写 cancel_requested；runner 每 200ms 检查，5 秒未退出才 taskkill 本任务进程树。属于 executes，禁止自动审批。",
        safety: Safety::Executes, args: A_FW_CANCEL,
        returns: "{task_id,state,cancel_requested,note}", lite: false,
    },
    ToolSpec {
        name: "fwlab.report", group: "firmware",
        summary: "按 task_id 读完整报告，或按 target 读 latest 指向且经哈希复核路径的报告；visual/simulate/real_flash/hardware_boot 证据等级严格分开。",
        safety: Safety::ReadOnly, args: A_FW_REPORT,
        returns: "{report,report_path,report_sha256,latest_summary?}", lite: false,
    },
    ToolSpec {
        name: "fwlab.export", group: "firmware",
        summary: "把参与构建的源码、target 快照、latest 报告与日志同步到项目内 <package>/firmware/；默认不含二进制，保留报告/日志原始字节，不复制审批或队列秘密。",
        safety: Safety::WritesFs, args: A_FW_EXPORT,
        returns: "{ok,policy,target_ids,task_id,files_copied,files,image_binaries_included,rerun_simulation_requires_build}", lite: false,
    },
    ToolSpec {
        name: "project.status",
        group: "chain",
        summary: "项目总览：链报告里的门禁状态 + 交付统计。",
        safety: Safety::ReadOnly,
        args: A_PROJECT,
        returns: "{project,pass,gates:[{gate,name,status,severity}],stats}",
        lite: false,
    },
    ToolSpec {
        name: "gates.list",
        group: "chain",
        summary: "门禁索引：G0–G13 有效状态、计数、硬阻断项。",
        safety: Safety::ReadOnly,
        args: A_PROJECT,
        returns: "{pass,counts,entries:[{id,name,status,severity}]}",
        lite: false,
    },
    ToolSpec {
        name: "gate.get",
        group: "chain",
        summary: "单个门禁的完整报告与统计字段。",
        safety: Safety::ReadOnly,
        args: A_GATE,
        returns: "{gate,name,pass,status,severity,stats}",
        lite: false,
    },
    ToolSpec {
        name: "bench.report",
        group: "bench",
        summary: "3D 试验台数据：案例、模型、预测值、残差、判据汇总。",
        safety: Safety::ReadOnly,
        args: A_BENCH,
        returns: "{summary,cases:[{id,object,model,tier,residual,predicted}]}",
        lite: true,
    },
    ToolSpec {
        name: "bench.scene",
        group: "bench",
        summary: "3D 试验台场景：案例几何 + 运动 + 探针 + 判据，可直接渲染。",
        safety: Safety::ReadOnly,
        args: A_BENCH,
        returns: "{scenes:[{id,kind,title,camera,nodes,motion,probes,checks,params}]}",
        lite: false,
    },
    ToolSpec {
        name: "model.asset",
        group: "model",
        summary: "3D 资产结构：部位、材质、变换、网格统计（按当前工作区唯一资产或显式 name）。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec { name: "name", ty: "string", required: false, default: "", desc: "deliverables/<name>，留空取当前唯一资产；多个时需选择" }],
        returns: "{name,stats,parts:[{id,label,level,material,mesh_stats}]}",
        lite: true,
    },
    ToolSpec {
        name: "sim.list",
        group: "sim",
        summary: "仿真报告索引：当前工作区 output/*/docs/sim/*.json 的通过数、软硬计数、实测标记。",
        safety: Safety::ReadOnly,
        args: A_SIM,
        returns: "{dir,count,reports:[{name,title,pass,hard,soft,measured,checks,size}]}",
        lite: true,
    },
    ToolSpec {
        name: "sim.report",
        group: "sim",
        summary: "单份仿真报告原文（大于 200KB 时只回 summary+checks 并列出被省略的键）。",
        safety: Safety::ReadOnly,
        args: A_SIM,
        returns: "{name,path,size,document} 或 {name,summary,checks,omitted}",
        lite: true,
    },
    ToolSpec {
        name: "rig.report",
        group: "sim",
        summary: "风洞台架实测：台架能力、不确定度、标定、RG-01…03 逐点残差、留出检验、判据。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{rigs,uncertainty,calibration,cases[points],holdout,tol,project,checks}",
        lite: false,
    },
    ToolSpec {
        name: "aero.levels",
        group: "sim",
        summary: "气动保真度三档：L1 已算 / L2 L3 算例规格、预算与算例包清单。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{ref,levels,cases,checks,summary}",
        lite: false,
    },
    ToolSpec {
        name: "sim.physics",
        group: "sim",
        summary: "实时物理参数：质量/旋翼几何/CT·CP/冲击/强度 SF/模态/阈值，供前端逐帧积分。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{body,rotor,hover,impact,strength,rig,limits,source}",
        lite: false,
    },
    ToolSpec {
        name: "gates.open",
        group: "chain",
        summary: "一次拿齐 G0–G13 的报告：状态、严重度、每条违规项（code/detail/expected）。",
        safety: Safety::ReadOnly,
        args: A_PROJECT_RUN,
        returns: "{count,entries:[{id,name,status,severity,pass,violations:[{code,detail,expected}],source}]}",
        lite: true,
    },
    ToolSpec {
        name: "gate.brief",
        group: "chain",
        summary: "门禁结论视图：只列没过的编号、违规条数、第一条违规，和通过的编号。",
        safety: Safety::ReadOnly,
        args: A_PROJECT_RUN,
        returns: "{pass,summary,failed:[{id,violations,first}],skipped:[id],passed:[id]}",
        lite: true,
    },
    ToolSpec {
        name: "deliverable.bom",
        group: "model",
        summary: "按 asset.json 的真实部位生成 BOM.csv + BOM.md：价格/报价状态/来源/更新时间取自 bom_prices.json（与 5+1 B 包同模型），未提供保持 unquoted，不编价格。",
        safety: Safety::WritesFs,
        args: &[ArgSpec { name: "name", ty: "string", required: false, default: "", desc: "deliverables/<name>，留空取当前唯一资产；多个时需选择" }],
        returns: "{dir,rows,quoted,unquoted,other_status,quoted_total,currency,files:[...],note}",
        lite: false,
    },
    ToolSpec {
        name: "chain.cancel",
        group: "chain",
        summary: "取消正在跑的链路：杀掉 python 进程树，状态立刻改成已取消。",
        safety: Safety::Executes,
        args: &[],
        returns: "{ok,pid?,note}",
        lite: false,
    },
    ToolSpec {
        name: "task.history",
        group: "chain",
        summary: "运行历史：按时间倒序列出每次链路的模式、耗时、退出码、门禁通过数。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec { name: "limit", ty: "int", required: false, default: "20", desc: "最多几条" }],
        returns: "{count,items:[{mode,run,running,exit_code,note,started_at,duration_s,gates}]}",
        lite: false,
    },
    ToolSpec {
        name: "chain.run",
        group: "chain",
        summary: "后台真跑 chain/run_chain.py（audit 或 all），进度写 ui_progress.log（需要 --yes）。",
        safety: Safety::Executes,
        args: A_CHAIN_RUN,
        returns: "{started,mode,run,state_dir}",
        lite: false,
    },
    ToolSpec {
        name: "chain.state",
        group: "chain",
        summary: "读真实链路运行态：是否在跑、已完成门禁、日志尾、报告结论。",
        safety: Safety::ReadOnly,
        args: A_CHAIN_STATE,
        returns: "{running,progress_pct,gates:[...],lines:[...],report}",
        lite: false,
    },
    ToolSpec {
        name: "chain.stream",
        group: "chain",
        summary: "链路进度增量：按 offset 返回新增日志行与运行状态（给内核 /events 用）。",
        safety: Safety::ReadOnly,
        args: A_STREAM,
        returns: "{offset,lines:[...],running}",
        lite: false,
    },
    ToolSpec {
        name: "model.selfcheck",
        group: "model",
        summary: "3D 自检报告：轮廓 IoU、部位误差、色彩 ΔE、UV 指标。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec { name: "name", ty: "string", required: false, default: "", desc: "deliverables/<name>，留空取当前唯一资产；多个时需选择" }],
        returns: "{pass,metrics,thresholds,deficiencies}",
        lite: false,
    },
    ToolSpec {
        name: "env.doctor",
        group: "env",
        summary: "环境自检：Python、脚本路径、报告是否就位。",
        safety: Safety::ReadOnly,
        args: &[],
        returns: "{root,python,scripts:[{name,path,exists}],reports:[{name,path,exists}]}",
        lite: false,
    },
    ToolSpec {
        name: "chain.audit",
        group: "chain",
        summary: "调用 chain/run_chain.py 跑一次只读审计（需要 --yes）。",
        safety: Safety::Executes,
        args: A_RUN,
        returns: "run_chain.py 的 JSON 输出",
        lite: false,
    },
    ToolSpec {
        name: "bench.check",
        group: "bench",
        summary: "调用 bench_run.py --check 做案例库自检（需要 --yes）。",
        safety: Safety::Executes,
        args: &[],
        returns: "{pass,errors}",
        lite: false,
    },
    ToolSpec {
        name: "bench.run",
        group: "bench",
        summary: "调用 bench_run.py 跑全部案例并写报告（需要 --yes）。",
        safety: Safety::WritesFs,
        args: &[ArgSpec { name: "out", ty: "string", required: false, default: "runs/bench", desc: "输出目录" }],
        returns: "{pass,summary,...}",
        lite: false,
    },
    ToolSpec {
        name: "model.doctor",
        group: "model",
        summary: "调用 meshforge cli doctor 检查建模后端（需要 --yes）。",
        safety: Safety::Executes,
        args: &[],
        returns: "cli doctor 的输出",
        lite: false,
    },
];

/// 插件声明的 HTTP 路由：内核按这张表把漂亮路径映射到工具。
fn route(
    method: &str,
    path: &str,
    tool: &str,
    params: &[&str],
    confirm: bool,
    if_param: &str,
    if_tool: &str,
) -> Json {
    let mut o = Json::obj();
    o.set("method", Json::Str(method.into()));
    o.set("path", Json::Str(path.into()));
    o.set("tool", Json::Str(tool.into()));
    let mut ps = Vec::new();
    for p in params {
        ps.push(Json::Str((*p).into()));
    }
    o.set("params", Json::Arr(ps));
    if confirm {
        o.set("confirm", Json::Bool(true));
    }
    if !if_param.is_empty() {
        o.set("if_param", Json::Str(if_param.into()));
        o.set("if_tool", Json::Str(if_tool.into()));
    }
    o
}

fn routes_json() -> Json {
    Json::Arr(vec![
        route("GET", "/gates", "gates.list", &["project"], false, "", ""),
        route("GET", "/bench", "bench.report", &["case"], false, "", ""),
        route("GET", "/scene", "bench.scene", &["case"], false, "", ""),
        route("GET", "/sim", "sim.list", &["name"], false, "name", "sim.report"),
        route("GET", "/rig", "rig.report", &[], false, "", ""),
        route("GET", "/aero", "aero.levels", &[], false, "", ""),
        route("GET", "/physics", "sim.physics", &[], false, "", ""),
        route("GET", "/model", "model.asset", &["name"], false, "", ""),
        route("GET", "/chain/state", "chain.state", &["mode", "run"], false, "", ""),
        route("POST", "/chain/run", "chain.run", &[], true, "", ""),
        route("POST", "/chain/cancel", "chain.cancel", &[], true, "", ""),
        route("POST", "/deliverable/bom", "deliverable.bom", &[], true, "", ""),
        route("GET", "/fwlab/doctor", "fwlab.doctor", &[], false, "", ""),
        route("GET", "/fwlab/targets", "fwlab.targets", &["work"], false, "", ""),
        route("GET", "/fwlab/scan", "fwlab.scan", &[], false, "", ""),
        route("GET", "/fwlab/status", "fwlab.status", &["task_id", "target", "work", "firmware"], false, "", ""),
        route("GET", "/fwlab/log", "fwlab.log", &["task_id", "work", "firmware", "offset", "limit"], false, "", ""),
        route("GET", "/fwlab/report", "fwlab.report", &["task_id", "target", "work", "firmware"], false, "", ""),
        route("GET", "/fwlab/board", "fwlab.board", &["target", "work", "firmware", "netlist"], false, "", ""),
        route("POST", "/fwlab/build", "fwlab.build", &[], true, "", ""),
        route("POST", "/fwlab/prepare", "fwlab.prepare", &[], true, "", ""),
        route("POST", "/fwlab/identify", "fwlab.identify", &[], true, "", ""),
        route("POST", "/fwlab/run", "fwlab.run", &[], true, "", ""),
        route("POST", "/fwlab/cancel", "fwlab.cancel", &[], true, "", ""),
        route("POST", "/fwlab/export", "fwlab.export", &[], true, "", ""),
    ])
}

/// `describe` 的输出：内核据此把工具与路由注入注册表。
pub fn describe() -> Json {
    let mut o = Json::obj();
    o.set("schema", Json::Str("yuheng/plugin@1".into()));
    o.set("name", Json::Str(PLUGIN_NAME.into()));
    o.set("version", Json::Str(env!("CARGO_PKG_VERSION").into()));
    o.set("description", Json::Str(PLUGIN_DESC.into()));
    o.set("system_hint", Json::Str(SYSTEM_HINT.into()));
    o.set("tools", spec::tools_json(TOOLS));
    o.set("http", routes_json());
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn names_are_unique() {
        let mut seen = HashSet::new();
        for t in TOOLS {
            assert!(seen.insert(t.name), "重复工具名: {}", t.name);
        }
    }

    #[test]
    fn describe_has_schema_and_routes() {
        let v = describe();
        assert_eq!(v.get("schema").and_then(|x| x.as_str()), Some("yuheng/plugin@1"));
        let routes = v.get("http").and_then(|x| x.as_arr()).unwrap();
        assert!(routes.iter().any(|r| r.get("path").and_then(|x| x.as_str()) == Some("/gates")));
    }

    #[test]
    fn fwlab_tools_have_complete_safety_and_routes() {
        let expected: &[(&str, Safety)] = &[
            ("fwlab.doctor", Safety::ReadOnly),
            ("fwlab.targets", Safety::ReadOnly),
            ("fwlab.scan", Safety::ReadOnly),
            ("fwlab.build", Safety::Executes),
            ("fwlab.prepare", Safety::WritesFs),
            ("fwlab.board", Safety::ReadOnly),
            ("fwlab.identify", Safety::Executes),
            ("fwlab.run", Safety::Executes),
            ("fwlab.status", Safety::ReadOnly),
            ("fwlab.log", Safety::ReadOnly),
            ("fwlab.cancel", Safety::Executes),
            ("fwlab.report", Safety::ReadOnly),
            ("fwlab.export", Safety::WritesFs),
        ];
        for (name, safety) in expected {
            let tool = TOOLS.iter().find(|t| t.name == *name)
                .unwrap_or_else(|| panic!("缺少 {name}"));
            assert_eq!(tool.safety, *safety, "{name} safety");
        }
        let v = describe();
        let routes = v.get("http").and_then(|x| x.as_arr()).unwrap();
        for (method, path, tool) in [
            ("GET", "/fwlab/doctor", "fwlab.doctor"),
            ("GET", "/fwlab/targets", "fwlab.targets"),
            ("GET", "/fwlab/scan", "fwlab.scan"),
            ("GET", "/fwlab/status", "fwlab.status"),
            ("GET", "/fwlab/log", "fwlab.log"),
            ("GET", "/fwlab/report", "fwlab.report"),
            ("GET", "/fwlab/board", "fwlab.board"),
            ("POST", "/fwlab/build", "fwlab.build"),
            ("POST", "/fwlab/prepare", "fwlab.prepare"),
            ("POST", "/fwlab/identify", "fwlab.identify"),
            ("POST", "/fwlab/run", "fwlab.run"),
            ("POST", "/fwlab/cancel", "fwlab.cancel"),
            ("POST", "/fwlab/export", "fwlab.export"),
        ] {
            assert!(routes.iter().any(|r| {
                r.get("method").and_then(|x| x.as_str()) == Some(method)
                    && r.get("path").and_then(|x| x.as_str()) == Some(path)
                    && r.get("tool").and_then(|x| x.as_str()) == Some(tool)
            }), "缺少路由 {method} {path} -> {tool}");
        }
        let run = TOOLS.iter().find(|t| t.name == "fwlab.run").unwrap();
        assert!(run.summary.contains("visual"));
        assert!(run.summary.contains("simulate"));
        assert!(run.summary.contains("flash"));
        assert!(run.summary.contains("一次性审批"));
    }
}
