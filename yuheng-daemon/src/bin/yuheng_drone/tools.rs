//! 无人机交付链领域工具实现：只读报告 + 受控外部进程。
//!
//! 本文件只属于插件可执行文件 `yuheng-drone`，内核不会编译它。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use crate::audit;
use crate::json::{self, Json};
use crate::py;
pub use yuheng_daemon::error::ToolError;
use yuheng_daemon::fsutil::{backup_file, read_json};

fn perr(message: impl Into<String>) -> ToolError {
    ToolError::new("path", message)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key).map(|s| s.as_str())
}

fn arg_or<'a>(args: &'a HashMap<String, String>, key: &str, default: &'a str) -> &'a str {
    args.get(key).map(|s| s.as_str()).unwrap_or(default)
}

fn arg_bool(args: &HashMap<String, String>, key: &str, default: bool) -> bool {
    match args.get(key) {
        Some(v) => !(v == "false" || v == "0" || v == "no"),
        None => default,
    }
}

/// 只读当前工作区相对路径：不再悄悄回退到 fixtures/demo（演示样件已清理）。
/// 注意：只按「文件」判断，空目录（如启动时自动建的 deliverables/）不能算命中。
fn data_path(root: &Path, rel: &str) -> (PathBuf, &'static str) {
    let direct = root.join(rel);
    if direct.is_file() {
        return (direct, "workspace");
    }
    (direct, "missing")
}

fn data_dir(root: &Path, rel: &str) -> PathBuf {
    root.join(rel)
}

fn source_label(_path: &Path) -> &'static str {
    "workspace"
}

fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && !name.contains("..")
}

fn env_pick(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| is_safe_name(s))
}

fn sorted_subdirs(root: &Path, rel: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(root.join(rel)) {
        for ent in rd.flatten() {
            if ent.path().is_dir() {
                let name = ent.file_name().to_string_lossy().to_string();
                if is_safe_name(&name) {
                    out.push(name);
                }
            }
        }
    }
    out.sort();
    out
}

/// 交付包候选：deliverables 下含 chain_report.json 或 gates 目录的一级目录。
fn project_candidates(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for name in sorted_subdirs(root, "deliverables") {
        let p = root.join("deliverables").join(&name);
        if p.join("chain_report.json").is_file() || p.join("gates").is_dir() {
            out.push(name);
        }
    }
    out
}

/// 资产候选：deliverables 下含 asset.json 的一级目录。
fn asset_candidates(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for name in sorted_subdirs(root, "deliverables") {
        if root.join("deliverables").join(&name).join("asset.json").is_file() {
            out.push(name);
        }
    }
    out
}

/// 解析当前交付包：显式 project → 环境变量 → 当前工作区唯一可用交付包。
/// 多个候选或没有候选时返回 None，由调用方返回明确 no_project，不再默认无人机样件。
fn resolve_project(
    root: &Path,
    args: &HashMap<String, String>,
) -> Result<Option<String>, ToolError> {
    if let Some(p) = arg(args, "project").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !is_safe_name(p) {
            return Err(perr(format!("非法 project 名：{}", p)));
        }
        return Ok(Some(p.to_string()));
    }
    if let Some(p) = env_pick("YUHENG_PROJECT") {
        if root.join("deliverables").join(&p).is_dir() {
            return Ok(Some(p));
        }
    }
    let cands = project_candidates(root);
    if cands.len() == 1 {
        return Ok(cands.into_iter().next());
    }
    Ok(None)
}

/// 解析当前资产：显式 name → 环境变量 → 当前工作区唯一含 asset.json 的交付包。
fn resolve_asset(
    root: &Path,
    args: &HashMap<String, String>,
) -> Result<Option<String>, ToolError> {
    if let Some(name) = arg(args, "name").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !is_safe_name(name) {
            return Err(perr(format!("非法资产名：{}", name)));
        }
        return Ok(Some(name.to_string()));
    }
    if let Some(name) = env_pick("YUHENG_ASSET") {
        if root.join("deliverables").join(&name).join("asset.json").is_file() {
            return Ok(Some(name));
        }
    }
    let cands = asset_candidates(root);
    if cands.len() == 1 {
        return Ok(cands.into_iter().next());
    }
    Ok(None)
}

/// 没有可用交付包时的明确空结果。
fn no_project(tool: &str) -> Json {
    let mut out = Json::obj();
    out.set("project", Json::Str(String::new()));
    out.set("source", Json::Str("empty".into()));
    out.set("code", Json::Str("no_project".into()));
    out.set(
        "note",
        Json::Str(
            "当前工作区没有唯一可用的交付包（deliverables/<name>/chain_report.json 或 gates/）；请显式指定 project，或先在当前工作区新建/选择项目。"
                .into(),
        ),
    );
    out.set("tool", Json::Str(tool.to_string()));
    out.set("pass", Json::Bool(false));
    out.set("count", Json::Num(0.0));
    out.set("entries", Json::Arr(Vec::new()));
    out.set("gates", Json::Arr(Vec::new()));
    out
}

fn no_asset(root: &Path, tool: &str) -> Json {
    let available: Vec<Json> = asset_candidates(root)
        .into_iter()
        .map(Json::Str)
        .collect();
    let mut out = Json::obj();
    out.set("source", Json::Str("empty".into()));
    out.set("code", Json::Str("no_asset".into()));
    out.set("tool", Json::Str(tool.to_string()));
    out.set("name", Json::Str(String::new()));
    out.set("part_count", Json::Num(0.0));
    out.set("parts", Json::Arr(Vec::new()));
    out.set("assets", Json::Arr(Vec::new()));
    out.set("available", Json::Arr(available));
    out.set(
        "note",
        Json::Str(
            "当前工作区没有指定资产，也不存在唯一可选资产；请显式传 name，或在 deliverables/<name>/ 放置 asset.json。"
                .into(),
        ),
    );
    out
}

fn default_run(root: &Path) -> Option<String> {
    let projects = project_candidates(root);
    if projects.len() == 1 {
        return projects.into_iter().next().map(|p| format!("runs/{}", p));
    }
    let assets = asset_candidates(root);
    if assets.len() == 1 {
        return assets.into_iter().next().map(|a| format!("runs/{}", a));
    }
    None
}

fn project_status(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let project = match resolve_project(root, args)? {
        Some(p) => p,
        None => return Ok(no_project("project.status")),
    };
    let (path, source) = data_path(root, &format!("deliverables/{}/chain_report.json", project));
    let v = read_json(&path)?;
    let mut out = Json::obj();
    out.set("project", Json::Str(project.to_string()));
    out.set("source", Json::Str(source.to_string()));
    for key in ["schema", "product", "subject", "generated_at", "stats"] {
        if let Some(x) = v.get(key) {
            out.set(key, x.clone());
        }
    }
    let pass = v
        .get("pass")
        .and_then(|x| x.as_bool())
        .or_else(|| v.get("summary").and_then(|s| s.get("pass")).and_then(|x| x.as_bool()))
        .unwrap_or(false);
    out.set("pass", Json::Bool(pass));

    let mut rows = Vec::new();
    match v.get("gates") {
        Some(Json::Arr(list)) => {
            for g in list {
                let mut o = Json::obj();
                for k in ["gate", "name", "pass", "status", "severity"] {
                    if let Some(x) = g.get(k) {
                        o.set(k, x.clone());
                    }
                }
                rows.push(o);
            }
        }
        Some(Json::Obj(map)) => {
            for (key, g) in map {
                let mut o = Json::obj();
                o.set("gate", Json::Str(key.clone()));
                for k in ["name", "pass", "status", "severity"] {
                    if let Some(x) = g.get(k) {
                        o.set(k, x.clone());
                    }
                }
                rows.push(o);
            }
        }
        _ => {}
    }
    out.set("gates", Json::Arr(rows));
    Ok(out)
}

fn gates_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let project = match resolve_project(root, args)? {
        Some(p) => p,
        None => return Ok(no_project("gates.list")),
    };
    let (path, source) = data_path(root, &format!("deliverables/{}/gates/index.json", project));
    if !path.is_file() {
        let mut out = no_project("gates.list");
        out.set("project", Json::Str(project.clone()));
        out.set("code", Json::Str("no_gates".into()));
        out.set(
            "note",
            Json::Str(format!("交付包 {} 下没有 gates/index.json；请先运行链路或选择其他交付包。", project)),
        );
        return Ok(out);
    }
    let v = read_json(&path)?;
    let mut out = Json::obj();
    out.set("project", Json::Str(project.clone()));
    out.set("source", Json::Str(source.to_string()));
    for key in ["schema", "generated_at", "span", "pass", "new_chain_pass", "hard_blocking", "counts"] {
        if let Some(x) = v.get(key) {
            out.set(key, x.clone());
        }
    }
    let mut rows = Vec::new();
    if let Some(entries) = v.get("entries").and_then(|e| e.as_arr()) {
        for e in entries {
            let mut o = Json::obj();
            if let Some(id) = e.get("id") {
                o.set("id", id.clone());
            }
            if let Some(name) = e.get("name") {
                o.set("name", name.clone());
            }
            if let Some(sev) = e.get("severity") {
                o.set("severity", sev.clone());
            }
            let eff = e.get("effective");
            let pass = eff
                .and_then(|x| x.get("pass"))
                .and_then(|x| x.as_bool())
                .or_else(|| e.get("original").and_then(|x| x.get("pass")).and_then(|x| x.as_bool()))
                .unwrap_or(false);
            let status = eff
                .and_then(|x| x.get("status"))
                .and_then(|x| x.as_str())
                .unwrap_or(if pass { "pass" } else { "fail" });
            o.set("pass", Json::Bool(pass));
            o.set("status", Json::Str(status.to_string()));
            rows.push(o);
        }
    }
    out.set("entries", Json::Arr(rows));
    Ok(out)
}

fn gate_get(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let gate = arg(args, "gate").ok_or_else(|| perr("缺少 gate"))?;
    if !is_safe_name(gate) {
        return Err(perr(format!("非法 gate 名：{}", gate)));
    }
    let project = match resolve_project(root, args)? {
        Some(p) => p,
        None => {
            let mut out = no_project("gate.get");
            out.set("gate", Json::Str(gate.to_string()));
            out.set("report", Json::Null);
            return Ok(out);
        }
    };
    let (path, _source) = data_path(
        root,
        &format!("deliverables/{}/gates/{}.json", project, gate),
    );
    if !path.is_file() {
        let mut out = no_project("gate.get");
        out.set("project", Json::Str(project));
        out.set("gate", Json::Str(gate.to_string()));
        out.set("code", Json::Str("no_gates".into()));
        out.set("report", Json::Null);
        out.set(
            "note",
            Json::Str(format!("交付包下没有门禁报告 gates/{}.json。", gate)),
        );
        return Ok(out);
    }
    let v = read_json(&path)?;
    let mut out = Json::obj();
    out.set("project", Json::Str(project));
    for key in ["schema", "gate", "name", "pass", "status", "severity", "stats", "generated_at", "checked_at"] {
        if let Some(x) = v.get(key) {
            out.set(key, x.clone());
        }
    }
    out.set("report", v);
    Ok(out)
}

/// 遍历当前工作区 output/*/docs/sim/bench_report.json，按修改时间倒序（新的优先），
/// 时间相同按目录名排序；不再对 drone-full 做直连特判，也不回退 fixtures。
fn find_bench_report(root: &Path) -> Option<PathBuf> {
    let base = root.join("output");
    let mut cands: Vec<(f64, String, PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir(&base) {
        for ent in rd.flatten() {
            let p = ent.path().join("docs").join("sim").join("bench_report.json");
            if !p.is_file() {
                continue;
            }
            let mtime = fs::metadata(&p)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            cands.push((mtime, ent.file_name().to_string_lossy().to_string(), p));
        }
    }
    cands.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.cmp(&b.1))
    });
    cands.into_iter().next().map(|x| x.2)
}

fn bench_report(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let path = find_bench_report(root)
        .ok_or_else(|| ToolError::new("not_found", "未找到 docs/sim/bench_report.json"))?;
    let v = read_json(&path)?;
    let only = arg(args, "case").unwrap_or("");
    let mut out = Json::obj();
    for key in ["schema", "generated_at", "scope", "summary"] {
        if let Some(x) = v.get(key) {
            out.set(key, x.clone());
        }
    }
    let mut cases = Vec::new();
    if let Some(list) = v.get("cases").and_then(|c| c.as_arr()) {
        for c in list {
            let id = c.get("id").and_then(|x| x.as_str()).unwrap_or("");
            if !only.is_empty() && id != only {
                continue;
            }
            let mut o = Json::obj();
            for key in ["id", "object", "tier", "model", "why", "max_abs_residual_pct", "residual_by_variant_pct", "predicted"] {
                if let Some(x) = c.get(key) {
                    o.set(key, x.clone());
                }
            }
            cases.push(o);
        }
    }
    if !only.is_empty() && cases.is_empty() {
        return Err(ToolError::new("not_found", format!("没有案例 {}", only)));
    }
    out.set("count", Json::Num(cases.len() as f64));
    out.set("cases", Json::Arr(cases));
    out.set("source", Json::Str(source_label(&path).to_string()));
    Ok(out)
}

// ---------------------------------------------------------------- 3D 试验台场景
// 把 bench_report（判据/残差）+ bench_cases（公开几何参数）合成一份可直接渲染的场景。
// 尺寸只用于可视化，不参与任何受力计算，所以单独标 geometry_note。

const PROBES_ROTOR: &[(&str, &str, &str)] = &[
    ("meas_thrust_n", "推力", "N"),
    ("meas_p_w", "功率", "W"),
    ("rpm", "转速", "rpm"),
    ("ct_nominal", "CT nominal", ""),
    ("cp_nominal", "CP nominal", ""),
    ("fm_nominal", "FM nominal", ""),
    ("ct_measured", "CT measured", ""),
    ("cp_measured", "CP measured", ""),
    ("fm_measured", "FM measured", ""),
];

const PROBES_BOLT: &[(&str, &str, &str)] = &[
    ("as_mm2", "应力面积", "mm²"),
    ("fp_kn", "保证载荷", "kN"),
    ("fm_kn", "装配预紧", "kN"),
    ("torque_nm", "拧紧扭矩", "N·m"),
];

const PROBES_SPRING: &[(&str, &str, &str)] = &[
    ("k_n_per_mm", "刚度", "N/mm"),
    ("index", "旋绕比", ""),
    ("mean_d_mm", "中径", "mm"),
];

const PROBES_LEADSCREW: &[(&str, &str, &str)] = &[
    ("eff", "效率", ""),
    ("torque_nm", "驱动扭矩", "N·m"),
    ("lead_angle_deg", "螺旋角", "°"),
];

fn round4(x: f64) -> f64 {
    (x * 10000.0).round() / 10000.0
}

fn num(x: f64) -> Json {
    Json::Num(round4(x))
}

fn pval<'a>(params: &'a Json, key: &str) -> Option<&'a Json> {
    params.get(key).and_then(|x| x.get("value"))
}

fn pnum(params: &Json, key: &str) -> Option<f64> {
    pval(params, key).and_then(|x| x.as_f64())
}

/// 从「APC 10x4.7SF」这样的公开型号名里取直径/螺距（英寸）。
fn prop_size(object: &str) -> Option<(f64, f64)> {
    for tok in object.split_whitespace() {
        let t: String = tok
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == 'x' || *c == '.')
            .collect();
        if let Some((a, b)) = t.split_once('x') {
            if let (Ok(d), Ok(p)) = (a.parse::<f64>(), b.parse::<f64>()) {
                return Some((d, p));
            }
        }
    }
    None
}

fn part(id: &str, label: &str, primitive: &str, color: &str, pos: [f64; 3]) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.into()));
    o.set("label", Json::Str(label.into()));
    o.set("primitive", Json::Str(primitive.into()));
    let mut tf = Json::obj();
    tf.set("pos", Json::Arr(pos.iter().map(|v| num(*v)).collect()));
    o.set("transform", tf);
    let mut mat = Json::obj();
    mat.set("base_color", Json::Str(color.into()));
    mat.set("metallic", Json::Num(0.25));
    mat.set("roughness", Json::Num(0.42));
    o.set("material", mat);
    o
}

fn motion_channel(node: &str, channel: &str, axis: &str) -> Json {
    let mut o = Json::obj();
    o.set("node", Json::Str(node.into()));
    o.set("channel", Json::Str(channel.into()));
    o.set("axis", Json::Str(axis.into()));
    o
}

fn camera(yaw: f64, pitch: f64, distance: f64) -> Json {
    let mut o = Json::obj();
    o.set("yaw", num(yaw));
    o.set("pitch", num(pitch));
    o.set("distance", num(distance));
    o
}

fn add_probes(out: &mut Vec<Json>, predicted: &Json, spec: &[(&str, &str, &str)]) {
    for &(key, label, unit) in spec {
        let v = match predicted.get(key) {
            Some(x) if x.as_f64().is_some() => x.clone(),
            _ => continue,
        };
        let mut o = Json::obj();
        o.set("id", Json::Str(key.into()));
        o.set("label", Json::Str(label.into()));
        o.set("unit", Json::Str(unit.into()));
        o.set("value", v);
        out.push(o);
    }
}

fn one_scene(case: &Json, params: &Json, checks: &[Json]) -> Json {
    let id = case.get("id").and_then(|x| x.as_str()).unwrap_or("");
    let object = case.get("object").and_then(|x| x.as_str()).unwrap_or("");
    let model = case.get("model").and_then(|x| x.as_str()).unwrap_or("");
    let kind = match model {
        "bemt_static" => "rotor",
        "bolt_metrics" => "bolt",
        "spring_rate" => "spring",
        "leadscrew_torque" => "leadscrew",
        _ => "assembly",
    };
    let predicted = case.get("predicted").cloned().unwrap_or_else(Json::obj);
    let mut nodes: Vec<Json> = Vec::new();
    let mut motion: Vec<Json> = Vec::new();
    let mut probes: Vec<Json> = Vec::new();
    let mut cam = camera(0.62, 0.30, 3.2);

    match kind {
        "rotor" => {
            let (dia_in, pitch_in) = prop_size(object).unwrap_or((10.0, 4.7));
            let radius_mm = dia_in * 25.4 / 2.0;
            let rpm = predicted.get("rpm").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let blades = predicted.get("blades").and_then(|x| x.as_f64()).unwrap_or(2.0);
            let mut hub = part("hub", "桨毂", "cylinder", "#cfe6f3", [0.0, 0.0, 0.0]);
            hub.set("radius_mm", num(11.0));
            hub.set("height_mm", num(9.0));
            nodes.push(hub);
            let mut prop = part(
                "prop",
                &format!("{:.1}x{:.1}", dia_in, pitch_in),
                "blade_set",
                "#8ed2f0",
                [0.0, 9.0, 0.0],
            );
            prop.set("blades", num(blades));
            prop.set("radius_mm", num(radius_mm));
            prop.set("pitch_in", num(pitch_in));
            prop.set("pitch_mm", num(pitch_in * 25.4));
            nodes.push(prop);
            let mut shaft = part("shaft", "电机轴", "cylinder", "#9fc0d4", [0.0, -16.0, 0.0]);
            shaft.set("radius_mm", num(4.0));
            shaft.set("height_mm", num(24.0));
            nodes.push(shaft);
            let mut m = motion_channel("prop", "spin", "y");
            m.set("rpm", num(rpm));
            motion.push(m);
            add_probes(&mut probes, &predicted, PROBES_ROTOR);
            cam = camera(0.62, 0.30, radius_mm / 1000.0 * 4.2);
        }
        "bolt" => {
            let d = pnum(params, "d_mm").unwrap_or(6.0);
            let pitch = pnum(params, "pitch_mm").unwrap_or(1.0);
            let len = (d * 5.0).max(20.0);
            let af = d * 1.5;
            let mut head = part("head", "六角头", "hex_prism", "#b9c6cf", [0.0, len / 2.0 + d * 0.35, 0.0]);
            head.set("across_flats_mm", num(af));
            head.set("height_mm", num(d * 0.7));
            nodes.push(head);
            let mut shank = part("shank", "螺杆", "cylinder", "#c8d4dc", [0.0, 0.0, 0.0]);
            shank.set("radius_mm", num(d / 2.0));
            shank.set("height_mm", num(len));
            shank.set("thread_pitch_mm", num(pitch));
            nodes.push(shank);
            let mut nut = part("nut", "螺母", "hex_prism", "#9fb2bd", [0.0, -len / 2.0 + d, 0.0]);
            nut.set("across_flats_mm", num(af));
            nut.set("height_mm", num(d * 0.8));
            nodes.push(nut);
            let mut m = motion_channel("nut", "screw", "y");
            m.set("pitch_mm", num(pitch));
            m.set("turns", num(3.0));
            motion.push(m);
            add_probes(&mut probes, &predicted, PROBES_BOLT);
            cam = camera(0.55, 0.22, len / 1000.0 * 3.4);
        }
        "spring" => {
            let wire = pnum(params, "d_mm").unwrap_or(3.0);
            let od = pnum(params, "od_mm").unwrap_or(15.24);
            let coils = pnum(params, "active_coils").unwrap_or(6.55);
            let mean = pnum(params, "od_mm").map(|o| o - wire).unwrap_or(od - wire);
            let mut coil = part("coil", "簧身", "helix", "#cfe0ea", [0.0, 0.0, 0.0]);
            coil.set("wire_mm", num(wire));
            coil.set("mean_d_mm", num(mean));
            coil.set("od_mm", num(od));
            coil.set("coils", num(coils));
            coil.set("solid_length_mm", num((coils + 2.0) * wire));
            nodes.push(coil);
            let mut top = part("seat_top", "上座", "disk", "#aebfca", [0.0, coils * wire * 0.5 + wire, 0.0]);
            top.set("radius_mm", num(od / 2.0));
            top.set("height_mm", num(wire * 0.6));
            nodes.push(top);
            let mut bot = part("seat_bottom", "下座", "disk", "#aebfca", [0.0, -(coils * wire * 0.5 + wire), 0.0]);
            bot.set("radius_mm", num(od / 2.0));
            bot.set("height_mm", num(wire * 0.6));
            nodes.push(bot);
            let mut m = motion_channel("coil", "compress", "y");
            m.set("stroke_pct", num(20.0));
            m.set("limit_mm", num((coils + 2.0) * wire));
            motion.push(m);
            add_probes(&mut probes, &predicted, PROBES_SPRING);
            cam = camera(0.7, 0.18, od / 1000.0 * 5.0);
        }
        "leadscrew" => {
            let d = pnum(params, "d_nominal_mm").unwrap_or(18.0);
            let lead = pnum(params, "lead_mm").unwrap_or(4.0);
            let len = 120.0;
            let mut shaft = part("screw", "丝杠", "thread", "#c3d3de", [0.0, 0.0, 0.0]);
            shaft.set("radius_mm", num(d / 2.0));
            shaft.set("height_mm", num(len));
            shaft.set("lead_mm", num(lead));
            shaft.set("starts", num(1.0));
            nodes.push(shaft);
            let mut nut = part("nut", "螺母", "ring", "#93a8b6", [0.0, 18.0, 0.0]);
            nut.set("inner_radius_mm", num(d / 2.0));
            nut.set("outer_radius_mm", num(d / 2.0 + 7.0));
            nut.set("height_mm", num(12.0));
            nodes.push(nut);
            let mut m = motion_channel("screw", "spin", "y");
            m.set("rpm", num(30.0));
            m.set("advance_mm_per_rev", num(lead));
            motion.push(m);
            add_probes(&mut probes, &predicted, PROBES_LEADSCREW);
            cam = camera(0.6, 0.16, len / 1000.0 * 2.6);
        }
        _ => {
            add_probes(&mut probes, &predicted, &[]);
        }
    }

    // 只取本案例的判据（报告里的 check id 以案例号为前缀）
    let mut rows = Vec::new();
    for ck in checks {
        let cid = ck.get("id").and_then(|x| x.as_str()).unwrap_or("");
        if !cid.starts_with(id) {
            continue;
        }
        let mut o = Json::obj();
        for key in [
            "id", "name", "formula", "substitution", "value", "unit", "limit", "status",
            "severity", "expected", "residual_pct", "tol_pct", "source",
        ] {
            if let Some(x) = ck.get(key) {
                o.set(key, x.clone());
            }
        }
        rows.push(o);
    }

    // 公开参数 + 来源，保证 3D 里每个数字都能追到出处
    let mut parr = Vec::new();
    if let Json::Obj(items) = params {
        for (k, v) in items {
            let mut o = Json::obj();
            o.set("key", Json::Str(k.clone()));
            for key in ["value", "unit", "source"] {
                if let Some(x) = v.get(key) {
                    o.set(key, x.clone());
                }
            }
            parr.push(o);
        }
    }

    let mut out = Json::obj();
    out.set("id", Json::Str(id.into()));
    out.set("title", Json::Str(object.into()));
    out.set("kind", Json::Str(kind.into()));
    out.set("model", Json::Str(model.into()));
    for key in ["tier", "why", "max_abs_residual_pct", "residual_by_variant_pct"] {
        if let Some(x) = case.get(key) {
            out.set(key, x.clone());
        }
    }
    out.set("units", Json::Str("mm".into()));
    out.set(
        "geometry_note",
        Json::Str("几何尺寸仅用于可视化；受力与判据全部来自 bench_report/reference，未在此重算".into()),
    );
    out.set("camera", cam);
    out.set("params", Json::Arr(parr));
    out.set("nodes", Json::Arr(nodes));
    out.set("motion", Json::Arr(motion));
    out.set("probes", Json::Arr(probes));
    out.set("checks", Json::Arr(rows));
    out
}

fn bench_scene(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let report_path = find_bench_report(root)
        .ok_or_else(|| ToolError::new("not_found", "未找到 docs/sim/bench_report.json"))?;
    let report = read_json(&report_path)?;
    let cases_path = root
        .join("engine")
        .join("skills")
        .join("product-chain")
        .join("scripts")
        .join("bench_cases.json");
    let cases_ok = cases_path.is_file();
    let reg = if cases_ok {
        read_json(&cases_path).unwrap_or_else(|_| Json::obj())
    } else {
        Json::obj()
    };
    let only = arg(args, "case").unwrap_or("");
    let empty: Vec<Json> = Vec::new();
    let checks = report.get("checks").and_then(|c| c.as_arr()).map(|v| v.clone()).unwrap_or(empty);

    let mut scenes = Vec::new();
    if let Some(list) = report.get("cases").and_then(|c| c.as_arr()) {
        for case in list {
            let id = case.get("id").and_then(|x| x.as_str()).unwrap_or("");
            if !only.is_empty() && id != only {
                continue;
            }
            let params = reg
                .get("cases")
                .and_then(|x| x.as_arr())
                .and_then(|arr| {
                    arr.iter()
                        .find(|k| k.get("id").and_then(|x| x.as_str()) == Some(id))
                })
                .and_then(|k| k.get("params"))
                .cloned()
                .unwrap_or_else(Json::obj);
            scenes.push(one_scene(case, &params, &checks));
        }
    }
    if !only.is_empty() && scenes.is_empty() {
        return Err(ToolError::new("not_found", format!("没有案例 {}", only)));
    }

    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng/bench-scene@1".into()));
    for key in ["generated_at", "scope"] {
        if let Some(x) = report.get(key) {
            out.set(key, x.clone());
        }
    }
    let mut src = Json::obj();
    src.set("bench_report", Json::Str(report_path.display().to_string()));
    out.set("source", Json::Str(source_label(&report_path).to_string()));
    if cases_ok {
        src.set("bench_cases", Json::Str(cases_path.display().to_string()));
    }
    out.set("source", src);
    out.set("count", Json::Num(scenes.len() as f64));
    out.set("scenes", Json::Arr(scenes));
    Ok(out)
}

fn model_asset(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let name = match resolve_asset(root, args)? {
        Some(n) => n,
        None => return Ok(no_asset(root, "model.asset")),
    };
    let (path, source) = data_path(root, &format!("deliverables/{}/asset.json", name));
    let v = read_json(&path)?;
    let mut out = Json::obj();
    out.set("name", Json::Str(name));
    out.set("source", Json::Str(source.to_string()));
    for key in ["name", "subject_type", "meta", "stats"] {
        if let Some(x) = v.get(key) {
            out.set(key, x.clone());
        }
    }
    let mut parts = Vec::new();
    if let Some(list) = v.get("parts").and_then(|p| p.as_arr()) {
        for p in list {
            let mut o = Json::obj();
            for key in ["id", "label", "level", "parent", "material", "transform", "mesh_stats", "tags"] {
                if let Some(x) = p.get(key) {
                    o.set(key, x.clone());
                }
            }
            parts.push(o);
        }
    }
    out.set("part_count", Json::Num(parts.len() as f64));
    out.set("parts", Json::Arr(parts));
    Ok(out)
}

fn model_selfcheck(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let name = match resolve_asset(root, args)? {
        Some(n) => n,
        None => return Ok(no_asset(root, "model.selfcheck")),
    };
    let (path, source) = data_path(root, &format!("deliverables/{}/selfcheck.json", name));
    if !path.is_file() {
        let mut out = no_asset(root, "model.selfcheck");
        out.set("code", Json::Str("no_selfcheck".into()));
        out.set("name", Json::Str(name));
        out.set(
            "note",
            Json::Str("当前资产下没有 selfcheck.json；请先运行 3D 自检或选择其他资产。".into()),
        );
        return Ok(out);
    }
    let v = read_json(&path)?;
    let mut out = Json::obj();
    out.set("name", Json::Str(name));
    out.set("source", Json::Str(source.to_string()));
    for key in ["pass", "checked_at", "thresholds", "metrics", "deficiencies", "rework"] {
        if let Some(x) = v.get(key) {
            out.set(key, x.clone());
        }
    }
    Ok(out)
}

fn python_version(root: &Path) -> Json {
    // 与主 daemon 的 py.rs 共用 YUHENG_PYTHON / 项目 .venv / 系统候选顺序。
    for cand in yuheng_daemon::py::candidates(root) {
        let mut cmd = Command::new(&cand[0]);
        for extra in &cand[1..] {
            cmd.arg(extra);
        }
        if let Ok(out) = cmd.arg("--version").output() {
            if out.status.success() {
                let mut s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if s.is_empty() {
                    s = String::from_utf8_lossy(&out.stderr).trim().to_string();
                }
                let display = cand
                    .iter()
                    .map(|part| part.to_string_lossy().to_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut o = Json::obj();
                o.set("ok", Json::Bool(true));
                o.set("cmd", Json::Str(display));
                o.set("version", Json::Str(s));
                return o;
            }
        }
    }
    let mut o = Json::obj();
    o.set("ok", Json::Bool(false));
    o.set("cmd", Json::Str(String::new()));
    o.set("version", Json::Str("未找到 Python".into()));
    o
}

fn env_doctor(root: &Path) -> Result<Json, ToolError> {
    let mut out = Json::obj();
    out.set("root", Json::Str(root.display().to_string()));
    out.set("python", python_version(root));
    let scripts = [
        "chain/run_chain.py",
        "engine/skills/product-chain/scripts/bench_run.py",
        "engine/skills/product-chain/scripts/bench_models.py",
        "engine/skills/model3d-output/scripts/mf/cli.py",
        "engine/skills/model3d-output/scripts/mf/selfcheck.py",
    ];
    let mut srows = Vec::new();
    for s in scripts {
        let p = root.join(s);
        let mut o = Json::obj();
        o.set("name", Json::Str(s.into()));
        o.set("exists", Json::Bool(p.is_file()));
        srows.push(o);
    }
    out.set("scripts", Json::Arr(srows));

    // 报告路径按当前工作区动态发现：优先当前唯一交付包/资产，没有时给出空路径与 exists=false。
    let mut reports: Vec<(&str, String, bool)> = Vec::new();
    let project = resolve_project(root, &HashMap::new())
        .ok()
        .flatten()
        .or_else(|| project_candidates(root).into_iter().next());
    match project {
        Some(p) => {
            let cr = format!("deliverables/{}/chain_report.json", p);
            let gi = format!("deliverables/{}/gates/index.json", p);
            reports.push(("chain_report", cr.clone(), root.join(&cr).is_file()));
            reports.push(("gate_index", gi.clone(), root.join(&gi).is_file()));
        }
        None => {
            reports.push(("chain_report", String::new(), false));
            reports.push(("gate_index", String::new(), false));
        }
    }
    match find_bench_report(root) {
        Some(p) => {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            reports.push(("bench_report", rel, true));
        }
        None => reports.push(("bench_report", String::new(), false)),
    }
    let asset = resolve_asset(root, &HashMap::new())
        .ok()
        .flatten()
        .or_else(|| asset_candidates(root).into_iter().next());
    match asset {
        Some(a) => {
            let ap = format!("deliverables/{}/asset.json", a);
            let sp = format!("deliverables/{}/selfcheck.json", a);
            reports.push(("asset", ap.clone(), root.join(&ap).is_file()));
            reports.push(("selfcheck", sp.clone(), root.join(&sp).is_file()));
        }
        None => {
            reports.push(("asset", String::new(), false));
            reports.push(("selfcheck", String::new(), false));
        }
    }
    let mut rrows = Vec::new();
    for (name, rel, exists) in reports {
        let mut o = Json::obj();
        o.set("name", Json::Str(name.into()));
        o.set("path", Json::Str(rel));
        o.set("exists", Json::Bool(exists));
        rrows.push(o);
    }
    out.set("reports", Json::Arr(rrows));
    Ok(out)
}

fn chain_audit(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let run = arg(args, "run").ok_or_else(|| perr("缺少 run（例如 runs/<name>）"))?;
    let script = root.join("chain").join("run_chain.py");
    if !script.is_file() {
        return Err(ToolError::new("not_found", "chain/run_chain.py 不存在"));
    }
    // run_chain.py 只在落盘模式下写 chain_report.json；--no-write 只打印人类可读行。
    // 所以这里不传 --no-write，改为读它写出的报告，再也不用猜 stdout 格式。
    let mut py_args: Vec<String> = vec!["--run".into(), run.into()];
    if let Some(out) = arg(args, "out") {
        py_args.push("--out".into());
        py_args.push(out.into());
    }
    if arg_bool(args, "fast", true) {
        py_args.push("--fast".into());
    }
    let refs: Vec<&str> = py_args.iter().map(|s| s.as_str()).collect();
    let out = py::run_script(root, &script, &refs, 900)?;

    let out_dir = match arg(args, "out") {
        Some(o) => root.join(o),
        None => root.join(run).join("chain"),
    };
    let report_path = out_dir.join("chain_report.json");
    let mut v = if report_path.is_file() {
        read_json(&report_path)?
    } else if let Some(t) = py::last_json(&out.stdout) {
        json::parse(t).map_err(|e| ToolError::new("json", e))?
    } else {
        return Err(ToolError::new(
            "process",
            format!(
                "未找到 {} 且 stdout 无 JSON（exit={}）\n{}",
                report_path.display(),
                out.code,
                tail(&out.stderr, 800)
            ),
        ));
    };
    if let Json::Obj(_) = &v {
        v.set(
            "process",
            Json::Obj(vec![
                ("code".into(), Json::Num(out.code as f64)),
                ("timed_out".into(), Json::Bool(out.timed_out)),
                ("interpreter".into(), Json::Str(out.interpreter)),
                ("report".into(), Json::Str(report_path.display().to_string())),
            ]),
        );
    }
    Ok(v)
}

fn bench_check(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let script = root.join("engine").join("skills").join("product-chain").join("scripts").join("bench_run.py");
    if !script.is_file() {
        return Err(ToolError::new("not_found", "bench_run.py 不存在"));
    }
    let out_dir = root.join("runs").join("bench-check");
    let _ = fs::create_dir_all(&out_dir);
    let out_s = out_dir.to_string_lossy().to_string();
    let out = py::run_script(root, &script, &["--check", "--out", out_s.as_str()], 180)?;
    let text = py::last_json(&out.stdout).ok_or_else(|| {
        ToolError::new("process", format!("bench --check 无 JSON（exit={}）\n{}", out.code, tail(&out.stderr, 600)))
    })?;
    json::parse(text).map_err(|e| ToolError::new("json", e))
}

fn bench_run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let script = root.join("engine").join("skills").join("product-chain").join("scripts").join("bench_run.py");
    if !script.is_file() {
        return Err(ToolError::new("not_found", "bench_run.py 不存在"));
    }
    let out_rel = arg_or(args, "out", "runs/bench");
    let out_dir = if Path::new(out_rel).is_absolute() {
        PathBuf::from(out_rel)
    } else {
        root.join(out_rel)
    };
    let root_canon = root.canonicalize().map_err(|e| perr(e.to_string()))?;
    let parent = out_dir.parent().unwrap_or(root);
    let _ = fs::create_dir_all(parent);
    let parent_canon = parent.canonicalize().map_err(|e| perr(e.to_string()))?;
    if !parent_canon.starts_with(&root_canon) {
        return Err(perr("输出目录必须在项目根内"));
    }
    let out_str = out_dir.to_string_lossy().to_string();
    let out = py::run_script(root, &script, &["--out", out_str.as_str()], 1200)?;
    let text = py::last_json(&out.stdout).ok_or_else(|| {
        ToolError::new("process", format!("bench_run 无 JSON（exit={}）\n{}", out.code, tail(&out.stderr, 600)))
    })?;
    json::parse(text).map_err(|e| ToolError::new("json", e))
}

fn model_doctor(root: &Path) -> Result<Json, ToolError> {
    let script = root.join("engine").join("skills").join("model3d-output").join("scripts").join("mf").join("cli.py");
    if !script.is_file() {
        return Err(ToolError::new("not_found", "mf/cli.py 不存在"));
    }
    let out = py::run_script(root, &script, &["doctor"], 180)?;
    let mut o = Json::obj();
    o.set("code", Json::Num(out.code as f64));
    o.set("interpreter", Json::Str(out.interpreter));
    o.set("stdout", Json::Str(out.stdout));
    if !out.stderr.is_empty() {
        o.set("stderr", Json::Str(out.stderr));
    }
    Ok(o)
}

fn tail(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_string();
    }
    chars[chars.len() - n..].iter().collect()
}

/* --------------------------- 写 / 生成类 --------------------------- */

fn gate_no(id: &str) -> i64 {
    let digits: String = id.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(999)
}

fn gates_open(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let project = match resolve_project(root, args)? {
        Some(p) => p,
        None => return Ok(no_project("gates.open")),
    };
    let run = arg(args, "run")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            let own = format!("runs/{}", project);
            if root.join(&own).is_dir() {
                own
            } else {
                default_run(root).unwrap_or_default()
            }
        });
    let mut dirs = vec![root.join("deliverables").join(&project).join("gates")];
    if !run.is_empty() {
        dirs.push(root.join(&run).join("chain").join("gates"));
    }
    let mut rows: Vec<Json> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for dir in dirs {
        let rd = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let fname = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
            if fname == "index.json" {
                continue;
            }
            let v = match read_json(&p) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let id = v
                .get("gate")
                .and_then(|x| x.as_str())
                .unwrap_or(fname.trim_end_matches(".json"))
                .to_string();
            if seen.iter().any(|s| s == &id) {
                continue;
            }
            seen.push(id.clone());
            let pass = v.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
            let mut o = Json::obj();
            o.set("id", Json::Str(id.clone()));
            for key in ["name", "severity", "rule_set", "checked_at"] {
                if let Some(x) = v.get(key) {
                    o.set(key, x.clone());
                }
            }
            o.set("pass", Json::Bool(pass));
            let status = v
                .get("status")
                .and_then(|x| x.as_str())
                .unwrap_or(if pass { "pass" } else { "fail" })
                .to_string();
            o.set("status", Json::Str(status));
            let mut vio = Vec::new();
            if let Some(list) = v.get("violations").and_then(|x| x.as_arr()) {
                for x in list {
                    let mut vo = Json::obj();
                    for key in ["code", "detail", "expected"] {
                        if let Some(y) = x.get(key) {
                            vo.set(key, y.clone());
                        }
                    }
                    vio.push(vo);
                }
            }
            o.set("violations", Json::Arr(vio));
            o.set("source", Json::Str(p.display().to_string()));
            rows.push(o);
        }
    }
    rows.sort_by(|a, b| {
        let ai = a.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let bi = b.get("id").and_then(|x| x.as_str()).unwrap_or("");
        gate_no(ai).cmp(&gate_no(bi))
    });
    let mut out = Json::obj();
    out.set("project", Json::Str(project.to_string()));
    out.set("run", Json::Str(run.to_string()));
    out.set(
        "source",
        Json::Str(if rows.is_empty() {
            "empty".to_string()
        } else {
            "workspace".to_string()
        }),
    );
    if rows.is_empty() {
        out.set("code", Json::Str("no_gates".into()));
        out.set(
            "note",
            Json::Str("当前工作区该交付包下暂无门禁报告（gates/*.json）；请刷新、切换工作区或先运行链路。".into()),
        );
    }
    out.set("count", Json::Num(rows.len() as f64));
    out.set("entries", Json::Arr(rows));
    Ok(out)
}

/// 给本地小模型看的“结论级”门禁视图：只回没过/跳过的编号和第一条违规，
/// 避免 3B 在 14 条完整报告里挑错行。
fn gate_brief(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let full = gates_open(root, args)?;
    if full.get("code").and_then(|x| x.as_str()) == Some("no_project") {
        let mut out = Json::obj();
        out.set("project", Json::Str(String::new()));
        out.set("source", Json::Str("empty".into()));
        out.set("code", Json::Str("no_project".into()));
        out.set("pass", Json::Bool(false));
        out.set(
            "summary",
            Json::Str("当前工作区没有唯一可用交付包（no_project）；请先选择或新建交付包。".into()),
        );
        out.set("failed", Json::Arr(Vec::new()));
        out.set("skipped", Json::Arr(Vec::new()));
        out.set("passed", Json::Arr(Vec::new()));
        return Ok(out);
    }
    let entries = full
        .get("entries")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut passed: Vec<Json> = Vec::new();
    let mut failed: Vec<Json> = Vec::new();
    let mut skipped: Vec<Json> = Vec::new();
    for e in entries {
        let id = e.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let status = e.get("status").and_then(|x| x.as_str()).unwrap_or("");
        if status == "pass" {
            passed.push(Json::Str(id));
        } else if status == "fail" {
            let vio = e
                .get("violations")
                .and_then(|x| x.as_arr())
                .cloned()
                .unwrap_or_default();
            let first = vio
                .first()
                .and_then(|v| v.get("detail"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let mut o = Json::obj();
            o.set("id", Json::Str(id));
            o.set("violations", Json::Num(vio.len() as f64));
            o.set("first", Json::Str(first.chars().take(100).collect::<String>()));
            failed.push(o);
        } else {
            skipped.push(Json::Str(id));
        }
    }
    let mut out = Json::obj();
    out.set("pass", Json::Bool(failed.is_empty()));
    out.set(
        "summary",
        Json::Str(format!(
            "没过 {} 道，跳过 {} 道，通过 {} 道",
            failed.len(),
            skipped.len(),
            passed.len()
        )),
    );
    out.set("failed", Json::Arr(failed));
    out.set("skipped", Json::Arr(skipped));
    out.set("passed", Json::Arr(passed));
    Ok(out)
}

fn jstr_of(o: &Json, key: &str) -> String {
    o.get(key)
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn jnum_of(o: &Json, key: &str) -> Option<f64> {
    o.get(key).and_then(|x| x.as_f64())
}

fn csv_cell(s: &str) -> String {
    let t = s.trim();
    if t.contains(',') || t.contains('"') || t.contains('\n') {
        format!("\"{}\"", t.replace('"', "\"\""))
    } else {
        t.to_string()
    }
}

/// 逐件询价覆盖：与 5+1 交付包（pack.rs）共用同一份 `deliverables/<name>/bom_prices.json`。
fn load_bom_price_overrides(dir: &Path) -> HashMap<String, Json> {
    let mut out = HashMap::new();
    let p = dir.join("bom_prices.json");
    if let Ok(v) = read_json(&p) {
        let lines = v.get("lines").cloned().unwrap_or_else(|| v.clone());
        if let Some(obj) = lines.as_obj() {
            for (k, val) in obj.iter() {
                if k == "schema" || k == "note" || k == "lines" {
                    continue;
                }
                if val.as_obj().is_some() {
                    out.insert(k.clone(), val.clone());
                }
            }
        }
    }
    out
}

fn deliverable_bom(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let name = match resolve_asset(root, args)? {
        Some(n) => n,
        None => {
            let available = asset_candidates(root);
            let hint = if available.is_empty() {
                "当前工作区没有可用资产（deliverables/<name>/asset.json）".to_string()
            } else {
                format!("当前工作区有多个资产（{}），请显式指定 name", available.join("、"))
            };
            return Err(ToolError::new("no_asset", format!("{}；不会默认选择无人机样件。", hint)));
        }
    };
    let dir = data_dir(root, &format!("deliverables/{}", name));
    let asset_p = dir.join("asset.json");
    if !asset_p.is_file() {
        return Err(ToolError::new("not_found", format!("{} 不存在", asset_p.display())));
    }
    let asset = read_json(&asset_p)?;
    let parts = asset
        .get("parts")
        .and_then(|p| p.as_arr())
        .cloned()
        .unwrap_or_default();
    if parts.is_empty() {
        return Err(ToolError::new("empty", "asset.json 里没有 parts，先跑 3D 重建"));
    }

    let overrides = load_bom_price_overrides(&dir);
    let mut csv = String::from("\u{feff}序号,层级,部位,数量,材质,料号,单价,小计,币种,供应商,交期,MOQ,价格来源,报价状态,价格更新时间,链接,备注,体积(模型单位)\n");
    let mut md = String::from(
        "# BOM · 结构件清单（价格来源契约见 docs；逐件询价写 deliverables/<name>/bom_prices.json）\n\n\
| 序号 | 层级 | 部位 | 数量 | 材质 | 料号 | 单价 | 小计 | 币种 | 供应商 | 交期 | MOQ | 价格来源 | 报价状态 | 更新时间 |\n\
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    let mut n = 0;
    let mut quoted_n = 0;
    let mut other_n = 0;
    let mut unquoted_n = 0;
    let mut quoted_total = 0.0f64;
    let mut currency = "CNY".to_string();
    for p in &parts {
        n += 1;
        let id = p.get("id").and_then(|x| x.as_str()).unwrap_or("");
        let label = p.get("label").and_then(|x| x.as_str()).unwrap_or(id);
        let level = p.get("level").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
        let mat = p
            .get("material")
            .and_then(|m| m.get("name"))
            .and_then(|x| x.as_str())
            .unwrap_or("-");
        let vol = p
            .get("mesh_stats")
            .and_then(|m| m.get("volume"))
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0);
        let ov = overrides.get(id);
        let get_s = |keys: &[&str]| -> String {
            if let Some(o) = ov {
                for k in keys {
                    let v = jstr_of(o, k);
                    if !v.is_empty() {
                        return v;
                    }
                }
            }
            String::new()
        };
        let supplier = get_s(&["supplier", "vendor"]);
        let sku = get_s(&["sku", "mpn"]);
        let sku_show = if sku.is_empty() { id.to_string() } else { sku.clone() };
        let lead = get_s(&["lead_time", "lead_time_days"]);
        let moq = get_s(&["moq"]);
        let url = get_s(&["url", "link"]);
        let remark = get_s(&["notes", "note", "remark"]);
        let cur = get_s(&["currency"]);
        if !cur.is_empty() {
            currency = cur;
        }
        let unit_price = ov.and_then(|o| jnum_of(o, "unit_price"));
        let subtotal = ov.and_then(|o| jnum_of(o, "subtotal")).or(unit_price);
        let status_raw = get_s(&["quote_status"]).to_lowercase();
        let quote_status = if !status_raw.is_empty() {
            status_raw
        } else if unit_price.is_some() {
            "quoted".to_string()
        } else {
            "unquoted".to_string()
        };
        let price_source = {
            let v = get_s(&["price_source"]);
            if v.is_empty() {
                if unit_price.is_some() {
                    "bom_prices.json（逐件询价覆盖）".to_string()
                } else {
                    "无（未提供报价）".to_string()
                }
            } else {
                v
            }
        };
        let updated = get_s(&["price_updated_at"]);
        match quote_status.as_str() {
            "quoted" => {
                quoted_n += 1;
                if let Some(st) = subtotal {
                    quoted_total += st;
                }
            }
            "unquoted" => unquoted_n += 1,
            _ => other_n += 1,
        }
        let up = unit_price.map(|x| format!("{:.2}", x)).unwrap_or_else(|| "-".to_string());
        let sub = subtotal.map(|x| format!("{:.2}", x)).unwrap_or_else(|| "-".to_string());
        let dash_s = |s: &str| if s.trim().is_empty() { "-".to_string() } else { s.trim().to_string() };
        let supplier_d = dash_s(&supplier);
        let lead_d = dash_s(&lead);
        let moq_d = dash_s(&moq);
        let updated_d = dash_s(&updated);
        let url_d = dash_s(&url);
        let remark_d = dash_s(&remark);
        let cur_show = if currency.is_empty() { "CNY".to_string() } else { currency.clone() };
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:.6}\n",
            n,
            level,
            csv_cell(empty_dash(label)),
            1,
            csv_cell(empty_dash(mat)),
            csv_cell(empty_dash(&sku_show)),
            up,
            sub,
            csv_cell(&cur_show),
            csv_cell(&supplier_d),
            csv_cell(&lead_d),
            csv_cell(&moq_d),
            csv_cell(&price_source),
            csv_cell(&quote_status),
            csv_cell(&updated_d),
            csv_cell(&url_d),
            csv_cell(&remark_d),
            vol
        ));
        md.push_str(&format!(
            "| {} | L{} | {} | 1 | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            n,
            level,
            label,
            mat,
            sku_show,
            up,
            sub,
            cur_show,
            supplier_d,
            lead_d,
            moq_d,
            price_source,
            quote_status,
            updated_d
        ));
    }
    md.push_str(&format!(
        "\n## 成本汇总\n\n- 行数：{}；已报价 quoted：{}；其他状态：{}；未报价 unquoted：{}\n- 已报价小计：{:.2} {}（仅 quote_status=quoted 行；未报价行不编造价格）\n\n> 价格字段取自 `deliverables/<name>/bom_prices.json`（逐件询价覆盖），与 5+1 交付包 B 包共用同一份数据；完整采购清单 + 成本汇总由 `asset.pack` 生成。未提供价格的行保持 `unquoted`，不生成任何假价格。\n",
        n, quoted_n, other_n, unquoted_n, quoted_total, currency
    ));

    // 覆盖旧 BOM 前先备份，采购字段填错过还能找回上一版
    let mut backups: Vec<Json> = Vec::new();
    for (name, body) in [("BOM.csv", csv.as_bytes()), ("BOM.md", md.as_bytes())] {
        let target = dir.join(name);
        if let Some(b) = backup_file(root, &target, "bom") {
            let mut o = Json::obj();
            o.set("file", Json::Str(name.into()));
            o.set("path", Json::Str(b.display().to_string()));
            backups.push(o);
        }
        fs::write(&target, body)
            .map_err(|e| ToolError::new("io", format!("写 {} 失败: {}", name, e)))?;
    }
    audit::log(
        root,
        "deliverable.bom",
        &[
            ("tool", Json::Str("deliverable.bom".into())),
            ("dir", Json::Str(dir.display().to_string())),
            ("rows", Json::Num(n as f64)),
            ("backups", Json::Num(backups.len() as f64)),
            ("ok", Json::Bool(true)),
        ],
    );

    let mut files = Vec::new();
    for f in ["BOM.csv", "BOM.md"] {
        let p = dir.join(f);
        let mut o = Json::obj();
        o.set("path", Json::Str(p.display().to_string()));
        o.set("bytes", Json::Num(fs::metadata(&p).map(|m| m.len()).unwrap_or(0) as f64));
        files.push(o);
    }
    let mut out = Json::obj();
    out.set("dir", Json::Str(dir.display().to_string()));
    out.set("rows", Json::Num(n as f64));
    out.set("quoted", Json::Num(quoted_n as f64));
    out.set("unquoted", Json::Num(unquoted_n as f64));
    out.set("other_status", Json::Num(other_n as f64));
    out.set("quoted_total", Json::Num((quoted_total * 100.0).round() / 100.0));
    out.set("currency", Json::Str(if currency.is_empty() { "CNY".into() } else { currency.clone() }));
    out.set("files", Json::Arr(files));
    out.set("backups", Json::Arr(backups));
    out.set(
        "note",
        Json::Str("数量按每个部位 1 件记；价格/报价状态/来源/更新时间取自 bom_prices.json（与 5+1 B 包同模型），未提供保持 unquoted，不编造价格；完整采购包由 asset.pack 生成。".into()),
    );
    Ok(out)
}

fn empty_dash(s: &str) -> &str {
    if s.trim().is_empty() {
        "-"
    } else {
        s
    }
}

fn fwlab_unavailable(code: &'static str, message: &str) -> Result<Json, ToolError> {
    Err(ToolError::new(code, message))
}

fn fwlab_dispatch(root: &Path, name: &str, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let command = name.strip_prefix("fwlab.").unwrap_or("");
    match command {
        // P3 已接通的 Python 命令。
        "doctor" | "targets" | "scan" | "prepare" | "board" | "build" | "identify"
        | "run" | "status" | "log" | "cancel" | "report" | "export" => {
            crate::fw::call(root, command, args)
        }
        _ => fwlab_unavailable("FW_INPUT_INVALID", "未知 fwlab 工具"),
    }
}

pub fn call(root: &Path, name: &str, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    if name.starts_with("fwlab.") {
        return fwlab_dispatch(root, name, args);
    }
    match name {
        "deliverable.bom" => deliverable_bom(root, args),
        "project.status" => project_status(root, args),
        "gates.list" => gates_list(root, args),
        "gate.get" => gate_get(root, args),
        "gates.open" => gates_open(root, args),
        "gate.brief" => gate_brief(root, args),
        "bench.report" => bench_report(root, args),
        "bench.scene" => bench_scene(root, args),
        "bench.check" => bench_check(root, args),
        "bench.run" => bench_run(root, args),
        "model.asset" => model_asset(root, args),
        "model.selfcheck" => model_selfcheck(root, args),
        "model.doctor" => model_doctor(root),
        "sim.list" => crate::sim::sim_list(root, args),
        "sim.report" => crate::sim::sim_report(root, args),
        "rig.report" => crate::sim::rig_report(root, args),
        "aero.levels" => crate::sim::aero_levels(root, args),
        "sim.physics" => crate::sim::sim_physics(root, args),
        "chain.run" => crate::chainrun::chain_run(root, args),
        "chain.state" => crate::chainrun::chain_state(root, args),
        "chain.stream" => crate::chainrun::chain_stream(root, args),
        "chain.cancel" => crate::chainrun::chain_cancel(root, args),
        "task.history" => crate::chainrun::task_history(root, args),
        "chain.audit" => chain_audit(root, args),
        "env.doctor" => env_doctor(root),
        _ => Err(ToolError::new(
            "unknown_tool",
            format!("未知工具 {}（用 tools 查看注册表）", name),
        )),
    }
}
