//! 无人机交付链领域的工具描述表。
//!
//! 这张表只属于插件：内核不知道门禁、试验台、仿真、链路的任何字段。
//! `describe` 子命令把它连同 HTTP 路由一起交给内核。

use yuheng_daemon::json::Json;
use yuheng_daemon::spec::{self, ArgSpec, Safety, ToolSpec};

pub const PLUGIN_NAME: &str = "drone";
pub const PLUGIN_DESC: &str = "无人机交付链领域工具：门禁 / 试验台 / 仿真 / 链路 / 3D 资产 / 交付件";

pub const SYSTEM_HINT: &str = "\
本项目固定默认值（用户没特别说就用这些）：
- 交付包 project = drone-product
- 链路 run = runs/drone
- 3D 包名 name = drone3d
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
    ArgSpec { name: "run", ty: "string", required: false, default: "runs/drone", desc: "runs/<name>，audit 模式写这里" },
    ArgSpec { name: "fast", ty: "bool", required: false, default: "true", desc: "跳过慢步骤（3D 重建）" },
    ArgSpec {
        name: "deliverable",
        ty: "string",
        required: false,
        default: "deliverables/drone3d",
        desc: "3D 交付目录，让 G5 真正被判",
    },
];

const A_CHAIN_STATE: &[ArgSpec] = &[
    ArgSpec { name: "mode", ty: "string", required: false, default: "audit", desc: "audit 或 all，与 chain.run 一致" },
    ArgSpec { name: "run", ty: "string", required: false, default: "runs/drone", desc: "runs/<name>" },
];

const A_GATE: &[ArgSpec] = &[
    ArgSpec { name: "project", ty: "string", required: false, default: "drone-product", desc: "交付包名" },
    ArgSpec { name: "gate", ty: "string", required: true, default: "", desc: "门禁号，如 G10" },
];

const A_PROJECT: &[ArgSpec] = &[ArgSpec {
    name: "project",
    ty: "string",
    required: false,
    default: "drone-product",
    desc: "deliverables/<project>",
}];

const A_PROJECT_RUN: &[ArgSpec] = &[
    ArgSpec { name: "project", ty: "string", required: false, default: "drone-product", desc: "交付包名" },
    ArgSpec { name: "run", ty: "string", required: false, default: "runs/drone", desc: "runs/<name>，读 G0–G6 用" },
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
    ArgSpec { name: "run", ty: "string", required: false, default: "runs/drone", desc: "runs/<name>" },
    ArgSpec { name: "offset", ty: "int", required: false, default: "0", desc: "已推送的日志字节数（由内核递增）" },
];

pub static TOOLS: &[ToolSpec] = &[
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
        summary: "3D 资产结构：29 个部位、材质、变换、网格统计。",
        safety: Safety::ReadOnly,
        args: &[ArgSpec { name: "name", ty: "string", required: false, default: "drone3d", desc: "deliverables/<name>" }],
        returns: "{name,stats,parts:[{id,label,level,material,mesh_stats}]}",
        lite: true,
    },
    ToolSpec {
        name: "sim.list",
        group: "sim",
        summary: "仿真报告索引：15 份 docs/sim/*.json 的通过数、软硬计数、实测标记。",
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
        summary: "实时物理参数：质量/旋翼几何/CT·CP/冲击 600g/强度 SF/模态/阈值，供前端逐帧积分。",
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
        args: &[ArgSpec { name: "name", ty: "string", required: false, default: "drone3d", desc: "deliverables/<name>" }],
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
        args: &[ArgSpec { name: "name", ty: "string", required: false, default: "drone3d", desc: "deliverables/<name>" }],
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
}
