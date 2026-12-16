//! 实验室（lab）：材料库 + 质量属性 + 工况 + 刚体求解。
//!
//! 这一层和领域无关：任何 `deliverables/<name>/` 资产都能当试件丢进来，
//! 用「材料 + 工况 + 判据」跑一遍，给出曲线、峰值和合格/不合格结论。
//! P0 只做平动刚体（重力/推力/气动阻力/地面接触摩擦），转动与多体在后续阶段。
//!
//! ```text
//! deliverables/<name>/lab/<case>.json          工况：scenario + params + criteria
//! deliverables/<name>/lab/<case>.result.json   结果：summary + criteria + series
//! ```
//!
//! 求解器不依赖任何外部库，f64 积分，结果可复现（同参数同结论）。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ToolError;
use crate::json::{self, Json};

/// 工况目录（相对资产目录）。
pub const DIR: &str = "lab";
/// 求解器标识：报告里带它，方便以后换算法时区分结果来源。
pub const SOLVER: &str = "yuheng.rigid/1";

const G: f64 = 9.80665;
const RHO_AIR: f64 = 1.225;

/* -------------------------------- 材料库 -------------------------------- */

pub struct Mat {
    pub id: &'static str,
    pub name: &'static str,
    /// 密度 kg/m³
    pub rho: f64,
    /// 弹性模量 GPa
    pub e_gpa: f64,
    /// 泊松比
    pub nu: f64,
    /// 屈服/抗拉 MPa
    pub strength_mpa: f64,
    /// 导热 W/(m·K)
    pub k_wmk: f64,
    /// 比热 J/(kg·K)
    pub cp: f64,
    /// 长期工作温度上限 ℃
    pub t_max_c: f64,
}

pub const MATERIALS: &[Mat] = &[
    Mat { id: "aluminum6061", name: "铝合金 6061-T6", rho: 2700.0, e_gpa: 69.0, nu: 0.33, strength_mpa: 276.0, k_wmk: 167.0, cp: 896.0, t_max_c: 150.0 },
    Mat { id: "steel304", name: "不锈钢 304", rho: 7930.0, e_gpa: 193.0, nu: 0.29, strength_mpa: 215.0, k_wmk: 16.2, cp: 500.0, t_max_c: 400.0 },
    Mat { id: "titanium_tc4", name: "钛合金 TC4", rho: 4430.0, e_gpa: 113.8, nu: 0.342, strength_mpa: 880.0, k_wmk: 6.7, cp: 520.0, t_max_c: 400.0 },
    Mat { id: "cfrp", name: "碳纤维复合材料", rho: 1600.0, e_gpa: 70.0, nu: 0.30, strength_mpa: 600.0, k_wmk: 5.0, cp: 900.0, t_max_c: 120.0 },
    Mat { id: "pa12", name: "尼龙 PA12（SLS）", rho: 1010.0, e_gpa: 1.7, nu: 0.39, strength_mpa: 48.0, k_wmk: 0.25, cp: 1700.0, t_max_c: 90.0 },
    Mat { id: "abs", name: "ABS", rho: 1040.0, e_gpa: 2.3, nu: 0.35, strength_mpa: 42.0, k_wmk: 0.18, cp: 1300.0, t_max_c: 80.0 },
    Mat { id: "tpu95", name: "TPU 95A", rho: 1200.0, e_gpa: 0.05, nu: 0.45, strength_mpa: 20.0, k_wmk: 0.15, cp: 1500.0, t_max_c: 70.0 },
    Mat { id: "fr4", name: "FR-4 板材", rho: 1850.0, e_gpa: 22.0, nu: 0.15, strength_mpa: 300.0, k_wmk: 0.30, cp: 1200.0, t_max_c: 130.0 },
    Mat { id: "epp_foam", name: "EPP 发泡", rho: 60.0, e_gpa: 0.02, nu: 0.30, strength_mpa: 1.2, k_wmk: 0.04, cp: 1500.0, t_max_c: 70.0 },
];

pub(crate) fn find_mat(id: &str) -> Option<&'static Mat> {
    MATERIALS.iter().find(|m| m.id == id || m.name == id)
}

fn mat_json(m: &Mat) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(m.id.into()));
    o.set("name", Json::Str(m.name.into()));
    o.set("rho", Json::Num(m.rho));
    o.set("e_gpa", Json::Num(m.e_gpa));
    o.set("nu", Json::Num(m.nu));
    o.set("strength_mpa", Json::Num(m.strength_mpa));
    o.set("k_wmk", Json::Num(m.k_wmk));
    o.set("cp", Json::Num(m.cp));
    o.set("t_max_c", Json::Num(m.t_max_c));
    o
}

/* -------------------------------- 小工具 -------------------------------- */

pub(crate) fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

pub(crate) fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key).map(|s| s.trim()).filter(|s| !s.is_empty())
}

pub(crate) fn num_arg(args: &HashMap<String, String>, key: &str, default: f64) -> f64 {
    arg(args, key)
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

pub(crate) fn bool_arg(args: &HashMap<String, String>, key: &str) -> bool {
    matches!(arg(args, key), Some("1") | Some("true") | Some("yes"))
}

pub(crate) fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10000.0).round() / 10000.0
}

fn norm3(v: [f64; 3]) -> f64 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn valid_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
}

pub(crate) fn asset_dir(root: &Path, asset: &str) -> Result<PathBuf, ToolError> {
    if !valid_name(asset) {
        return Err(err("path", "asset 只能是一级目录名"));
    }
    let dir = root.join("deliverables").join(asset);
    if !dir.is_dir() {
        return Err(err("not_found", format!("没有资产目录 deliverables/{}", asset)));
    }
    Ok(dir)
}

pub(crate) fn lab_dir(root: &Path, asset: &str) -> Result<PathBuf, ToolError> {
    let dir = asset_dir(root, asset)?.join(DIR);
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建 lab 目录失败: {}", e)))?;
    Ok(dir)
}

pub(crate) fn read_asset(root: &Path, asset: &str) -> Result<Json, ToolError> {
    let path = asset_dir(root, asset)?.join("asset.json");
    let txt = fs::read_to_string(&path)
        .map_err(|e| err("io", format!("读 asset.json 失败: {}", e)))?;
    json::parse(txt.trim_start_matches('\u{feff}')).map_err(|e| err("json", e))
}

fn jf(v: Option<&Json>) -> Option<f64> {
    v.and_then(|x| x.as_f64())
}

/* ------------------------------ 材料 / 质量 ------------------------------ */

pub fn material(_root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let id = arg(args, "id");
    match id {
        Some(id) => match find_mat(id) {
            Some(m) => Ok(mat_json(m)),
            None => Err(err("not_found", format!("没有材料 {}（用 lab.material 列出）", id))),
        },
        None => {
            let mut o = Json::obj();
            o.set("count", Json::Num(MATERIALS.len() as f64));
            o.set(
                "materials",
                Json::Arr(MATERIALS.iter().map(mat_json).collect()),
            );
            o.set("note", Json::Str("密度/模量/强度/导热取自常见手册值，工况里可用 mass_kg 覆盖".into()));
            Ok(o)
        }
    }
}

/// 从 asset.json 的部件体积算出质量与惯量（盒式近似）。
///
/// `volume` 的单位是资产自身的单位³，`scale` 是「1 资产单位 = 多少米」。
/// 给出 `mass_kg` 时按质量反推等效密度，几何比例不变。
pub fn mass(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = arg(args, "asset").ok_or_else(|| err("usage", "缺少 asset（deliverables/<name>）"))?;
    let meta = read_asset(root, asset)?;
    let mid = arg(args, "material").unwrap_or("aluminum6061");
    let mat = find_mat(mid).ok_or_else(|| err("not_found", format!("没有材料 {}", mid)))?;
    let scale = num_arg(args, "scale", 0.1).max(1e-6);
    let mass_override = num_arg(args, "mass_kg", 0.0);

    let mut volume_units3 = 0.0;
    let mut parts: Vec<Json> = Vec::new();
    if let Some(list) = meta.get("parts").and_then(|p| p.as_arr()) {
        for p in list {
            let vol = jf(p.get("mesh_stats").and_then(|m| m.get("volume"))).unwrap_or(0.0);
            if vol <= 0.0 {
                continue;
            }
            volume_units3 += vol;
            let id = p.get("id").and_then(|x| x.as_str()).unwrap_or("");
            let label = p.get("label").and_then(|x| x.as_str()).unwrap_or(id);
            let mut o = Json::obj();
            o.set("id", Json::Str(id.into()));
            o.set("label", Json::Str(label.into()));
            o.set("volume_units3", Json::Num(rnd(vol)));
            parts.push(o);
        }
    }
    let size = meta
        .get("stats")
        .and_then(|s| s.get("size"))
        .and_then(|s| s.as_arr())
        .map(|a| {
            [
                a.first().and_then(|x| x.as_f64()).unwrap_or(0.0),
                a.get(1).and_then(|x| x.as_f64()).unwrap_or(0.0),
                a.get(2).and_then(|x| x.as_f64()).unwrap_or(0.0),
            ]
        })
        .unwrap_or([0.0, 0.0, 0.0]);
    let volume_m3 = volume_units3 * scale * scale * scale;
    let mass_kg = if mass_override > 0.0 {
        mass_override
    } else {
        volume_m3 * mat.rho
    };
    let rho = if volume_m3 > 0.0 { mass_kg / volume_m3 } else { mat.rho };
    // 盒式惯量：绕三个轴的 (b²+c²)/12
    let sx = size[0] * scale;
    let sy = size[1] * scale;
    let sz = size[2] * scale;
    let ixx = mass_kg * (sy * sy + sz * sz) / 12.0;
    let iyy = mass_kg * (sx * sx + sz * sz) / 12.0;
    let izz = mass_kg * (sx * sx + sy * sy) / 12.0;

    // 部件质量按体积占比分摊
    if volume_units3 > 0.0 {
        for p in parts.iter_mut() {
            let vol = p.get("volume_units3").and_then(|x| x.as_f64()).unwrap_or(0.0);
            p.set("mass_kg", Json::Num(rnd(mass_kg * vol / volume_units3)));
        }
    }

    let mut o = Json::obj();
    o.set("asset", Json::Str(asset.into()));
    o.set("material", Json::Str(mat.id.into()));
    o.set("material_name", Json::Str(mat.name.into()));
    o.set("scale", Json::Num(scale));
    o.set("density_effective", Json::Num(rnd(rho)));
    o.set("volume_units3", Json::Num(rnd(volume_units3)));
    o.set("volume_m3", Json::Num(rnd(volume_m3)));
    o.set("mass_kg", Json::Num(rnd(mass_kg)));
    o.set(
        "inertia_kgm2",
        Json::Arr(vec![
            Json::Num(rnd(ixx)),
            Json::Num(rnd(iyy)),
            Json::Num(rnd(izz)),
        ]),
    );
    o.set(
        "size_m",
        Json::Arr(vec![
            Json::Num(rnd(sx)),
            Json::Num(rnd(sy)),
            Json::Num(rnd(sz)),
        ]),
    );
    o.set("part_count", Json::Num(parts.len() as f64));
    o.set("parts", Json::Arr(parts));
    o.set("note", Json::Str("体积来自 asset.json 的 mesh_stats.volume；scale 是资产单位到米的换算，可用 mass_kg 直接标定".into()));
    Ok(o)
}

/* -------------------------------- 工况读写 -------------------------------- */

fn case_file(root: &Path, asset: &str, name: &str) -> Result<PathBuf, ToolError> {
    if !valid_name(name) {
        return Err(err("path", "case 只能是文件名（不含路径）"));
    }
    Ok(lab_dir(root, asset)?.join(format!("{}.json", name)))
}

fn result_file(root: &Path, asset: &str, name: &str) -> Result<PathBuf, ToolError> {
    if !valid_name(name) {
        return Err(err("path", "case 只能是文件名（不含路径）"));
    }
    Ok(lab_dir(root, asset)?.join(format!("{}.result.json", name)))
}

pub fn case_list(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = arg(args, "asset").ok_or_else(|| err("usage", "缺少 asset"))?;
    let dir = lab_dir(root, asset)?;
    let mut rows: Vec<Json> = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            if !name.ends_with(".json") || name.ends_with(".result.json") {
                continue;
            }
            let stem = name.trim_end_matches(".json").to_string();
            let body = fs::read_to_string(&p)
                .ok()
                .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok());
            let mut o = Json::obj();
            o.set("name", Json::Str(stem.clone()));
            if let Some(b) = &body {
                for key in ["scenario", "title", "note"] {
                    if let Some(v) = b.get(key) {
                        o.set(key, v.clone());
                    }
                }
                if let Some(pr) = b.get("params").and_then(|x| x.as_obj()) {
                    for (k, v) in pr {
                        if k == "mass_kg" || k == "thrust_n" || k == "wind_ms" || k == "drop_height_m" {
                            o.set(&format!("p_{}", k), v.clone());
                        }
                    }
                }
            }
            o.set("file", Json::Str(format!("deliverables/{}/{}/{}", asset, DIR, name)));
            if let Ok(meta) = fs::metadata(&p) {
                let ts = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                o.set("mtime", Json::Num(ts));
            }
            // 有对应结果就把结论带上，列表里直接看合格/不合格
            let rf = dir.join(format!("{}.result.json", stem));
            if let Some(r) = fs::read_to_string(&rf)
                .ok()
                .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
            {
                if let Some(v) = r.get("pass") {
                    o.set("pass", v.clone());
                }
                if let Some(v) = r.get("generated_at") {
                    o.set("result_at", v.clone());
                }
            }
            rows.push(o);
        }
    }
    rows.sort_by(|a, b| {
        let at = a.get("mtime").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let bt = b.get("mtime").and_then(|x| x.as_f64()).unwrap_or(0.0);
        bt.partial_cmp(&at).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut o = Json::obj();
    o.set("asset", Json::Str(asset.into()));
    o.set("dir", Json::Str(format!("deliverables/{}/{}", asset, DIR)));
    o.set("count", Json::Num(rows.len() as f64));
    o.set("cases", Json::Arr(rows));
    Ok(o)
}

/// 保存工况：`case` 参数是完整 JSON 串；同时把 name/asset 补进文件。
pub fn case_save(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = arg(args, "asset").ok_or_else(|| err("usage", "缺少 asset"))?;
    let name = arg(args, "case").unwrap_or("case");
    let raw = arg(args, "case_json")
        .or_else(|| arg(args, "json"))
        .ok_or_else(|| err("usage", "缺少 case_json（完整工况 JSON）"))?;
    let mut body = json::parse(raw).map_err(|e| err("json", format!("工况不是合法 JSON: {}", e)))?;
    if body.get("name").is_none() {
        body.set("name", Json::Str(name.into()));
    }
    if body.get("asset").is_none() {
        body.set("asset", Json::Str(asset.into()));
    }
    let path = case_file(root, asset, name)?;
    fs::write(&path, body.to_pretty()).map_err(|e| err("io", format!("写工况失败: {}", e)))?;
    let mut o = Json::obj();
    o.set("saved", Json::Bool(true));
    o.set("case", Json::Str(name.into()));
    o.set("asset", Json::Str(asset.into()));
    o.set("file", Json::Str(format!("deliverables/{}/{}/{}.json", asset, DIR, name)));
    o.set("bytes", Json::Num(body.to_pretty().len() as f64));
    Ok(o)
}

pub fn result_get(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = arg(args, "asset").ok_or_else(|| err("usage", "缺少 asset"))?;
    let name = arg(args, "case").unwrap_or("ui");
    let path = result_file(root, asset, name)?;
    if !path.is_file() {
        return Err(err(
            "not_found",
            format!("还没有结果：deliverables/{}/{}/{}.result.json", asset, DIR, name),
        ));
    }
    let txt = fs::read_to_string(&path).map_err(|e| err("io", format!("读结果失败: {}", e)))?;
    json::parse(txt.trim_start_matches('\u{feff}')).map_err(|e| err("json", e))
}

/* -------------------------------- 刚体求解 -------------------------------- */

struct P {
    mass: f64,
    area: f64,
    cd: f64,
    wind: f64,
    gust: f64,
    gust_at: f64,
    gust_len: f64,
    thrust: f64,
    ramp: f64,
    h0: f64,
    v0: f64,
    rest: f64,
    mu: f64,
    /// 碰撞脉冲持续时间（用于把冲量换成峰值力，避免结果随 dt 漂）
    contact_time: f64,
    dt: f64,
    dur: f64,
}

impl P {
    fn defaults(scenario: &str, mass: f64) -> P {
        let base = P {
            mass,
            area: 0.08,
            cd: 0.7,
            wind: 0.0,
            gust: 0.0,
            gust_at: 2.0,
            gust_len: 2.0,
            thrust: 0.0,
            ramp: 0.0,
            h0: 5.0,
            v0: 0.0,
            rest: 0.35,
            mu: 0.6,
            contact_time: 0.005,
            dt: 0.002,
            dur: 8.0,
        };
        match scenario {
            "drop" => P { h0: 8.0, dur: 6.0, ..base },
            "hover" => P { thrust: mass * G, h0: 5.0, dur: 10.0, ..base },
            "gust" => P {
                thrust: mass * G,
                h0: 5.0,
                wind: 4.0,
                gust: 14.0,
                gust_at: 2.0,
                gust_len: 2.0,
                dur: 12.0,
                ..base
            },
            "impact" => P { h0: 0.6, v0: 8.0, dur: 2.0, ..base },
            _ => base,
        }
    }
}

struct Crit {
    key: String,
    label: String,
    unit: String,
    op: String,
    value: f64,
}

fn default_criteria(scenario: &str) -> Vec<Crit> {
    let mk = |key: &str, label: &str, unit: &str, op: &str, value: f64| Crit {
        key: key.into(),
        label: label.into(),
        unit: unit.into(),
        op: op.into(),
        value,
    };
    match scenario {
        "hover" => vec![
            mk("peak_accel_g", "峰值过载", "g", "<=", 3.0),
            mk("horizontal_drift_m", "水平漂移", "m", "<=", 0.5),
            mk("max_tilt_deg", "最大倾角", "°", "<=", 10.0),
            mk("max_penetration_m", "地面侵入", "m", "<=", 0.01),
        ],
        "gust" => vec![
            mk("horizontal_drift_m", "阵风漂移", "m", "<=", 3.0),
            mk("max_tilt_deg", "最大倾角", "°", "<=", 25.0),
            mk("peak_accel_g", "峰值过载", "g", "<=", 6.0),
        ],
        "impact" => vec![
            mk("peak_accel_g", "撞击过载", "g", "<=", 200.0),
            mk("peak_contact_force_n", "峰值接触力", "N", "<=", 30000.0),
            mk("max_penetration_m", "地面侵入", "m", "<=", 0.04),
        ],
        "drop" => vec![
            mk("peak_accel_g", "落地过载", "g", "<=", 80.0),
            mk("peak_contact_force_n", "峰值接触力", "N", "<=", 20000.0),
            mk("max_penetration_m", "地面侵入", "m", "<=", 0.03),
        ],
        _ => vec![
            mk("peak_accel_g", "峰值过载", "g", "<=", 15.0),
            mk("peak_contact_force_n", "峰值接触力", "N", "<=", 8000.0),
        ],
    }
}

fn criteria_from(case: &Json, scenario: &str) -> Vec<Crit> {
    let mut out: Vec<Crit> = Vec::new();
    if let Some(list) = case.get("criteria").and_then(|c| c.as_arr()) {
        for c in list {
            let key = c.get("key").and_then(|x| x.as_str()).unwrap_or("");
            if key.is_empty() {
                continue;
            }
            let op = c.get("op").and_then(|x| x.as_str()).unwrap_or("<=");
            let value = jf(c.get("value")).unwrap_or(0.0);
            let label = c.get("label").and_then(|x| x.as_str()).unwrap_or(key);
            let unit = c.get("unit").and_then(|x| x.as_str()).unwrap_or("");
            out.push(Crit {
                key: key.into(),
                label: label.into(),
                unit: unit.into(),
                op: op.into(),
                value,
            });
        }
    }
    if out.is_empty() {
        out = default_criteria(scenario);
    }
    out
}

fn param_f(p: &Json, key: &str, default: f64) -> f64 {
    jf(p.get(key)).unwrap_or(default)
}

fn params_from(case: &Json, scenario: &str, args: &HashMap<String, String>) -> P {
    // 先用工况里的 mass 决定默认推力，再逐项覆盖
    let mass_hint = case
        .get("params")
        .and_then(|p| p.get("mass_kg"))
        .and_then(|x| x.as_f64())
        .filter(|v| *v > 0.0);
    let mut p = P::defaults(scenario, mass_hint.unwrap_or(2.0));
    if let Some(obj) = case.get("params") {
        p.mass = param_f(obj, "mass_kg", p.mass).max(1e-6);
        p.area = param_f(obj, "area_m2", p.area).max(0.0);
        p.cd = param_f(obj, "cd", p.cd).max(0.0);
        p.wind = param_f(obj, "wind_ms", p.wind);
        p.gust = param_f(obj, "gust_ms", p.gust);
        p.gust_at = param_f(obj, "gust_at_s", p.gust_at);
        p.gust_len = param_f(obj, "gust_len_s", p.gust_len);
        // 推力默认按「刚够悬停」给，改质量后仍然悬停
        let thrust_default = match scenario {
            "hover" | "gust" => p.mass * G,
            _ => 0.0,
        };
        p.thrust = param_f(obj, "thrust_n", thrust_default).max(0.0);
        p.ramp = param_f(obj, "thrust_ramp_s", p.ramp).max(0.0);
        p.h0 = param_f(obj, "drop_height_m", p.h0).max(0.0);
        p.v0 = param_f(obj, "impact_speed_ms", p.v0).max(0.0);
        p.rest = param_f(obj, "restitution", p.rest).clamp(0.0, 1.0);
        p.mu = param_f(obj, "friction", p.mu).max(0.0);
        p.contact_time = param_f(obj, "contact_time_s", p.contact_time).clamp(0.0005, 0.2);
        p.dt = param_f(obj, "dt_s", p.dt).clamp(0.0002, 0.01);
        p.dur = param_f(obj, "duration_s", p.dur).clamp(0.1, 120.0);
    }
    // 命令行/HTTP 直传覆盖
    if let Some(v) = arg(args, "mass_kg").and_then(|s| s.parse::<f64>().ok()) {
        p.mass = v.max(1e-6);
        if scenario == "hover" || scenario == "gust" {
            p.thrust = p.mass * G * 1.02;
        }
    }
    if let Some(v) = arg(args, "thrust_n").and_then(|s| s.parse::<f64>().ok()) {
        p.thrust = v.max(0.0);
    }
    if let Some(v) = arg(args, "wind_ms").and_then(|s| s.parse::<f64>().ok()) {
        p.wind = v;
    }
    if let Some(v) = arg(args, "drop_height_m").and_then(|s| s.parse::<f64>().ok()) {
        p.h0 = v.max(0.0);
    }
    p
}

struct Series {
    t: Vec<f64>,
    y: Vec<f64>,
    vy: Vec<f64>,
    ag: Vec<f64>,
    f: Vec<f64>,
}

struct Outcome {
    peak_accel_g: f64,
    peak_vel: f64,
    peak_force: f64,
    max_pen: f64,
    final_speed: f64,
    drift: f64,
    max_tilt: f64,
    energy_drift: f64,
    touchdown: f64,
    series: Series,
}

fn simulate(p: &P) -> Outcome {
    let m = p.mass.max(1e-6);
    let steps = ((p.dur / p.dt).ceil() as usize).clamp(1, 400_000);
    let keep_every = (steps / 180).max(1);
    let mut y = p.h0;
    let mut v = [0.0, -p.v0, 0.0];
    let mut x = 0.0;
    let mut z = 0.0;
    let mut peak_ag: f64 = 0.0;
    let mut peak_force: f64 = 0.0;
    let mut peak_vel: f64 = 0.0;
    let mut max_pen: f64 = 0.0;
    let mut max_tilt: f64 = 0.0;
    let mut energy_drift: f64 = 0.0;
    let mut touchdown = -1.0;
    let flying = p.thrust <= 0.0;
    let e0 = 0.5 * m * (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]) + m * G * y;
    let mut s = Series {
        t: Vec::new(),
        y: Vec::new(),
        vy: Vec::new(),
        ag: Vec::new(),
        f: Vec::new(),
    };
    let mut landed = false;

    for i in 0..steps {
        let t = i as f64 * p.dt;
        // 阵风：正弦包络，避免阶跃把数值打飞
        let gust = if p.gust > 0.0 && t >= p.gust_at && t <= p.gust_at + p.gust_len {
            let u = (t - p.gust_at) / p.gust_len.max(1e-6);
            p.gust * (std::f64::consts::PI * u).sin()
        } else {
            0.0
        };
        let wind = p.wind + gust;
        let rel = [v[0] - wind, v[1], v[2]];
        let relm = norm3(rel);
        let drag = -0.5 * RHO_AIR * p.cd * p.area * relm;
        let ramp = if p.ramp > 0.0 {
            (t / p.ramp).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let mut f = [
            drag * rel[0],
            -m * G + drag * rel[1] + p.thrust * ramp,
            drag * rel[2],
        ];
        // 地面接触放到积分之后按冲量处理，峰值力 = 法向冲量 / dt

        let a = [f[0] / m, f[1] / m, f[2] / m];
        // 过载按「除重力外的合力」算（结构受载口径）
        let proper = [a[0], a[1] + G, a[2]];
        peak_ag = peak_ag.max(norm3(proper) / G);
        peak_vel = peak_vel.max(norm3(v));
        if p.thrust > 0.0 {
            let horiz = (f[0] * f[0] + f[2] * f[2]).sqrt();
            let tilt = horiz.atan2((p.thrust * ramp).max(1e-6)).to_degrees();
            max_tilt = max_tilt.max(tilt);
        }
        // 无动力段检查能量守恒（求解器自检；有推力/接触后不再算）
        if flying && !landed && p.cd <= 0.0 {
            let e = 0.5 * m * (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]) + m * G * y;
            let d = (e - e0).abs() / e0.abs().max(1.0);
            energy_drift = energy_drift.max(d);
        }
        v[0] += a[0] * p.dt;
        v[1] += a[1] * p.dt;
        v[2] += a[2] * p.dt;
        y += v[1] * p.dt;
        x += v[0] * p.dt;
        z += v[2] * p.dt;

        // 接触：先积分再判越界；法向冲量 j = m·|vin|·(1+e)，摩擦受 μ·j 限制
        let mut fn_now = 0.0;
        if y < 0.0 {
            let pen = -y;
            max_pen = max_pen.max(pen);
            if touchdown < 0.0 && t > 0.0 {
                touchdown = t;
            }
            landed = true;
            let vin = v[1];
            let mut jn = 0.0;
            if vin < 0.0 {
                jn = m * (-vin) * (1.0 + p.rest);
                v[1] = -vin * p.rest;
            } else {
                // 静止支撑：这一步重力没被抵消的部分由地面承担
                jn = (m * G - p.thrust).max(0.0) * p.dt;
                if v[1] < 0.0 {
                    v[1] = 0.0;
                }
            }
            // 冲量换算成峰值力用固定的碰撞脉宽，避免「dt 越小力越大」
            let dv = jn / m;
            let support = (m * G - p.thrust).max(0.0);
            fn_now = (m * dv / p.contact_time).max(support);
            peak_force = peak_force.max(fn_now);
            peak_ag = peak_ag.max(fn_now / m / G);
            let vtm = (v[0] * v[0] + v[2] * v[2]).sqrt();
            if vtm > 1e-9 && jn > 0.0 {
                let jt = (m * vtm).min(p.mu * jn);
                v[0] -= jt * v[0] / vtm / m;
                v[2] -= jt * v[2] / vtm / m;
            }
            y = 0.0;
        }
        if i % keep_every == 0 || i + 1 == steps {
            s.t.push(rnd(t));
            s.y.push(rnd(y));
            s.vy.push(rnd(v[1]));
            s.ag.push(rnd(norm3(proper) / G));
            s.f.push(rnd(fn_now));
        }
    }

    Outcome {
        peak_accel_g: peak_ag,
        peak_vel,
        peak_force,
        max_pen,
        final_speed: norm3(v),
        drift: (x * x + z * z).sqrt(),
        max_tilt,
        energy_drift,
        touchdown,
        series: s,
    }
}

fn actual_of(key: &str, o: &Outcome) -> Option<f64> {
    Some(match key {
        "peak_accel_g" => o.peak_accel_g,
        "peak_velocity_ms" => o.peak_vel,
        "peak_contact_force_n" => o.peak_force,
        "max_penetration_m" => o.max_pen,
        "final_speed_ms" => o.final_speed,
        "horizontal_drift_m" => o.drift,
        "max_tilt_deg" => o.max_tilt,
        "energy_drift" => o.energy_drift,
        "touchdown_s" => o.touchdown,
        _ => return None,
    })
}

fn judge(op: &str, actual: f64, limit: f64) -> bool {
    match op {
        "<=" => actual <= limit,
        "<" => actual < limit,
        ">=" => actual >= limit,
        ">" => actual > limit,
        "==" => (actual - limit).abs() < 1e-9,
        _ => actual <= limit,
    }
}

/// 跑一次工况：读（或接收）工况 → 求解 → 判据 → 写结果。
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = arg(args, "asset").ok_or_else(|| err("usage", "缺少 asset（deliverables/<name>）"))?;
    let asset = asset.to_string();
    let case_name = {
        let n = arg(args, "case").unwrap_or("ui");
        if !valid_name(n) {
            return Err(err("path", "case 只能是文件名"));
        }
        n.to_string()
    };

    // 工况来源：case_json 直传 > 已存工况文件 > 空
    let mut case = if let Some(raw) = arg(args, "case_json") {
        json::parse(raw).map_err(|e| err("json", format!("工况不是合法 JSON: {}", e)))?
    } else {
        let path = case_file(root, &asset, &case_name)?;
        if path.is_file() {
            let txt = fs::read_to_string(&path).map_err(|e| err("io", format!("读工况失败: {}", e)))?;
            json::parse(txt.trim_start_matches('\u{feff}')).map_err(|e| err("json", e))?
        } else {
            Json::obj()
        }
    };
    if case.get("name").is_none() {
        case.set("name", Json::Str(case_name.clone()));
    }
    if case.get("asset").is_none() {
        case.set("asset", Json::Str(asset.clone()));
    }

    let scenario = arg(args, "scenario")
        .map(|s| s.to_string())
        .or_else(|| case.get("scenario").and_then(|s| s.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| "drop".to_string());
    if case.get("scenario").is_none() {
        case.set("scenario", Json::Str(scenario.clone()));
    }

    // args 里的 params / criteria 合并进工况
    if let Some(raw) = arg(args, "params") {
        if let Ok(patch) = json::parse(raw) {
            let mut merged = case.get("params").cloned().unwrap_or_else(Json::obj);
            if let Json::Obj(kv) = patch {
                for (k, v) in kv {
                    merged.set(&k, v);
                }
            }
            case.set("params", merged);
        }
    }
    if let Some(raw) = arg(args, "criteria") {
        if let Ok(patch) = json::parse(raw) {
            case.set("criteria", patch);
        }
    }

    let params = params_from(&case, &scenario, args);
    let crit = criteria_from(&case, &scenario);
    let out = simulate(&params);

    let mut rows: Vec<Json> = Vec::new();
    let mut pass = true;
    for c in crit.iter() {
        let actual = actual_of(&c.key, &out);
        let ok = match actual {
            Some(a) => judge(&c.op, a, c.value),
            None => false,
        };
        if !ok {
            pass = false;
        }
        let mut o = Json::obj();
        o.set("key", Json::Str(c.key.clone()));
        o.set("label", Json::Str(c.label.clone()));
        o.set("unit", Json::Str(c.unit.clone()));
        o.set("op", Json::Str(c.op.clone()));
        o.set("limit", Json::Num(c.value));
        o.set("actual", Json::Num(rnd(actual.unwrap_or(0.0))));
        o.set("pass", Json::Bool(ok));
        rows.push(o);
    }
    let violations: Vec<Json> = rows
        .iter()
        .filter(|r| !r.get("pass").and_then(|b| b.as_bool()).unwrap_or(true))
        .cloned()
        .collect();

    let tds = if out.touchdown >= 0.0 { out.touchdown } else { -1.0 };
    let mut summary = Json::obj();
    summary.set("mass_kg", Json::Num(rnd(params.mass)));
    summary.set("peak_accel_g", Json::Num(rnd(out.peak_accel_g)));
    summary.set("peak_velocity_ms", Json::Num(rnd(out.peak_vel)));
    summary.set("peak_contact_force_n", Json::Num(rnd(out.peak_force)));
    summary.set("max_penetration_m", Json::Num(rnd(out.max_pen)));
    summary.set("final_speed_ms", Json::Num(rnd(out.final_speed)));
    summary.set("horizontal_drift_m", Json::Num(rnd(out.drift)));
    summary.set("max_tilt_deg", Json::Num(rnd(out.max_tilt)));
    summary.set("energy_drift", Json::Num(rnd(out.energy_drift)));
    summary.set("touchdown_s", Json::Num(rnd(tds)));

    let mut params_json = Json::obj();
    params_json.set("mass_kg", Json::Num(rnd(params.mass)));
    params_json.set("thrust_n", Json::Num(rnd(params.thrust)));
    params_json.set("wind_ms", Json::Num(rnd(params.wind)));
    params_json.set("gust_ms", Json::Num(rnd(params.gust)));
    params_json.set("drop_height_m", Json::Num(rnd(params.h0)));
    params_json.set("impact_speed_ms", Json::Num(rnd(params.v0)));
    params_json.set("area_m2", Json::Num(rnd(params.area)));
    params_json.set("cd", Json::Num(rnd(params.cd)));
    params_json.set("restitution", Json::Num(rnd(params.rest)));
    params_json.set("friction", Json::Num(rnd(params.mu)));
    params_json.set("contact_time_s", Json::Num(rnd(params.contact_time)));
    params_json.set("dt_s", Json::Num(rnd(params.dt)));
    params_json.set("duration_s", Json::Num(rnd(params.dur)));

    let mut series = Json::obj();
    series.set("t", Json::Arr(out.series.t.iter().map(|v| Json::Num(*v)).collect()));
    series.set("y", Json::Arr(out.series.y.iter().map(|v| Json::Num(*v)).collect()));
    series.set("vy", Json::Arr(out.series.vy.iter().map(|v| Json::Num(*v)).collect()));
    series.set("ag", Json::Arr(out.series.ag.iter().map(|v| Json::Num(*v)).collect()));
    series.set("f", Json::Arr(out.series.f.iter().map(|v| Json::Num(*v)).collect()));

    let mut res = Json::obj();
    res.set("asset", Json::Str(asset.clone()));
    res.set("case", Json::Str(case_name.clone()));
    res.set("scenario", Json::Str(scenario.clone()));
    res.set("solver", Json::Str(SOLVER.into()));
    res.set("pass", Json::Bool(pass));
    res.set(
        "generated_at",
        Json::Num(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0),
        ),
    );
    res.set("summary", summary);
    res.set("criteria", Json::Arr(rows));
    res.set("violation_count", Json::Num(violations.len() as f64));
    res.set("violations", Json::Arr(violations));
    res.set(
        "verdict",
        Json::Str(if pass {
            "合格：所有判据都在阈值内".into()
        } else {
            "不合格：先按 violations 返工，再重跑本工况".into()
        }),
    );
    res.set("params", params_json);
    res.set("series", series);
    res.set("steps", Json::Num((params.dur / params.dt).ceil()));

    let path = result_file(root, &asset, &case_name)?;
    if let Err(e) = fs::write(&path, res.to_pretty()) {
        return Err(err("io", format!("写结果失败: {}", e)));
    }
    let mut out_json = res;
    out_json.set(
        "result_file",
        Json::Str(format!("deliverables/{}/{}/{}.result.json", asset, DIR, case_name)),
    );
    // 把本次工况一并存盘（ui 直跑时没有文件，也要能复现）
    if bool_arg(args, "save_case") {
        let mut saved = case.clone();
        saved.set("scenario", Json::Str(scenario));
        let mut pj = Json::obj();
        pj.set("mass_kg", Json::Num(rnd(params.mass)));
        pj.set("thrust_n", Json::Num(rnd(params.thrust)));
        pj.set("wind_ms", Json::Num(rnd(params.wind)));
        pj.set("gust_ms", Json::Num(rnd(params.gust)));
        pj.set("drop_height_m", Json::Num(rnd(params.h0)));
        pj.set("impact_speed_ms", Json::Num(rnd(params.v0)));
        pj.set("area_m2", Json::Num(rnd(params.area)));
        pj.set("cd", Json::Num(rnd(params.cd)));
        pj.set("restitution", Json::Num(rnd(params.rest)));
        pj.set("friction", Json::Num(rnd(params.mu)));
        pj.set("dt_s", Json::Num(rnd(params.dt)));
        pj.set("duration_s", Json::Num(rnd(params.dur)));
        saved.set("params", pj);
        let cp = case_file(root, &asset, &case_name)?;
        let _ = fs::write(&cp, saved.to_pretty());
        out_json.set("case_file", Json::Str(format!("deliverables/{}/{}/{}.json", asset, DIR, case_name)));
    }
    Ok(out_json)
}

/* ---------------------- spec 分支树（每个资产一棵） ---------------------- */

/// 分支树落在 `deliverables/<asset>/spec/lab.json`，和项目级 `spec/` 目录并列，
/// 但只描述「这个资产怎么在实验室里过验收」，不碰产品定义树。
pub const SPEC_SUB: &str = "spec/lab.json";

fn spec_path(root: &Path, asset: &str) -> Result<PathBuf, ToolError> {
    let dir = asset_dir(root, asset)?.join("spec");
    fs::create_dir_all(&dir).map_err(|e| err("io", format!("建 spec 目录失败: {}", e)))?;
    Ok(dir.join("lab.json"))
}

fn jnum(v: Option<&Json>, default: f64) -> f64 {
    v.and_then(|x| x.as_f64()).unwrap_or(default)
}

fn jstr<'a>(v: Option<&'a Json>, default: &'a str) -> &'a str {
    v.and_then(|x| x.as_str()).unwrap_or(default)
}

fn node_json(
    id: &str,
    parent: &str,
    level: f64,
    title: &str,
    kind: &str,
    intent: &str,
    status: &str,
    hypothesis: bool,
    confidence: f64,
    acceptance: Vec<&str>,
    note: &str,
) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.into()));
    o.set("parent", Json::Str(parent.into()));
    o.set("level", Json::Num(level));
    o.set("title", Json::Str(title.into()));
    o.set("kind", Json::Str(kind.into()));
    o.set("intent", Json::Str(intent.into()));
    o.set("status", Json::Str(status.into()));
    o.set("hypothesis", Json::Bool(hypothesis));
    o.set("confidence", Json::Num(confidence));
    o.set(
        "acceptance",
        Json::Arr(acceptance.into_iter().map(|a| Json::Str(a.into())).collect()),
    );
    o.set("note", Json::Str(note.into()));
    o
}

fn ac_json(id: &str, node: &str, criterion: &str, verify: &str) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(id.into()));
    o.set("node", Json::Str(node.into()));
    o.set("criterion", Json::Str(criterion.into()));
    o.set("verify", Json::Str(verify.into()));
    o
}

/// 默认分支树：工况定强（现实可达的最高参数），材料与结构可变。
fn build_default_spec(root: &Path, asset: &str, scale: f64) -> Result<Json, ToolError> {
    let meta = read_asset(root, asset)?;
    let title = jstr(meta.get("title"), asset).to_string();

    let mut ma: HashMap<String, String> = HashMap::new();
    ma.insert("asset".into(), asset.to_string());
    ma.insert("material".into(), "aluminum6061".into());
    ma.insert("scale".into(), scale.to_string());
    let mj = mass(root, &ma)?;
    let mass0 = jnum(mj.get("mass_kg"), 1.0).max(1e-3);
    let size = mj
        .get("size_m")
        .and_then(|s| s.as_arr())
        .map(|a| {
            [
                jnum(a.first(), 0.1),
                jnum(a.get(1), 0.1),
                jnum(a.get(2), 0.1),
            ]
        })
        .unwrap_or([0.1, 0.1, 0.1]);

    // 定强参数来自产品定位画像：不同产品用不同环境上限，而不是一刀切
    let empty_args: HashMap<String, String> = HashMap::new();
    let envp = crate::env::resolve(root, asset, &empty_args).unwrap_or_else(|_| crate::env::default_env());
    let drop_h = envp.drop_h.max(if envp.drop_h > 0.0 { 0.0 } else { 1.0 });
    let v_imp = (2.0 * G * drop_h).sqrt().max(1.0);
    let gust_ms = envp.wind_ms * envp.gust;

    let mut ip = P::defaults("impact", mass0);
    ip.v0 = v_imp;
    ip.h0 = 1.0;
    ip.dur = 2.0;
    let io = simulate(&ip);
    let accel_g = (io.peak_accel_g * 1.2).clamp(30.0, 400.0);

    let mut lc = |name: &str, scenario: &str, params: Vec<(&str, f64)>| {
        let mut o = Json::obj();
        o.set("case", Json::Str(name.into()));
        o.set("scenario", Json::Str(scenario.into()));
        let mut p = Json::obj();
        for (k, v) in params {
            p.set(k, Json::Num(v));
        }
        o.set("params", p);
        o
    };
    let crit = |key: &str, label: &str, unit: &str, op: &str, value: f64| {
        let mut o = Json::obj();
        o.set("key", Json::Str(key.into()));
        o.set("label", Json::Str(label.into()));
        o.set("unit", Json::Str(unit.into()));
        o.set("op", Json::Str(op.into()));
        o.set("value", Json::Num(value));
        o
    };
    let mut lc_list = vec![
        // 该定位的最高投放高度 + 最高作业风速
        lc("drop_max", "drop", vec![("drop_height_m", drop_h.max(0.5)), ("wind_ms", envp.wind_ms)]),
        // 最高触地速度（由投放高度换算）
        lc("impact_max", "impact", vec![("impact_speed_ms", v_imp), ("drop_height_m", 1.0)]),
        // 最烈阵风：风速上限 × 阵风系数
        lc("gust_max", "gust", vec![("drop_height_m", 30.0), ("wind_ms", envp.wind_ms), ("gust_ms", gust_ms)]),
    ];
    lc_list[0].set(
        "criteria",
        Json::Arr(vec![
            crit("peak_accel_g", "落地过载", "g", "<=", 80.0),
            crit("peak_contact_force_n", "峰值接触力", "N", "<=", 20000.0),
            crit("max_penetration_m", "地面侵入", "m", "<=", 0.03),
        ]),
    );
    lc_list[1].set(
        "criteria",
        Json::Arr(vec![
            crit("peak_accel_g", "撞击过载", "g", "<=", 200.0),
            crit("peak_contact_force_n", "峰值接触力", "N", "<=", 30000.0),
            crit("max_penetration_m", "地面侵入", "m", "<=", 0.04),
        ]),
    );
    lc_list[2].set(
        "criteria",
        Json::Arr(vec![crit("peak_accel_g", "阵风载荷", "g", "<=", 6.0)]),
    );
    let load_cases = Json::Arr(lc_list);

    let fea_crit = crate::fea::crit_vec_json(&crate::fea::default_crit_vec(
        envp.safety,
        (size[0].max(size[1]).max(size[2]) * 1000.0 * 0.02).max(1.0),
        20.0,
        envp.temp_limit_c,
    ));

    let domain: Vec<Json> = MATERIALS
        .iter()
        .map(|m| Json::Str(m.id.into()))
        .collect();

    let mut fixed = Json::obj();
    fixed.set("note", Json::Str("定强：这些是该定位产品使用过程中能达到的最高参数，返工只改材料与结构，不改这里".into()));
    fixed.set("env", envp.to_json());
    fixed.set("base_material", Json::Str("aluminum6061".into()));
    fixed.set("base_mass_kg", Json::Num(rnd(mass0)));
    fixed.set("mass_budget_kg", Json::Num(rnd(mass0 * 1.20)));
    fixed.set("load_cases", load_cases);
    let mut fea = Json::obj();
    fea.set("accel_g", Json::Num(rnd(accel_g)));
    fea.set("accel_from", Json::Str("impact_max".into()));
    fea.set("margin", Json::Num(1.2));
    fea.set("load_dir", Json::Str("x".into()));
    fea.set("cells", Json::Num(8.0));
    fea.set("power_w", Json::Num(envp.power_w));
    fea.set("ambient_c", Json::Num(envp.ambient_c));
    fea.set("h_conv", Json::Num(10.0));
    fea.set("note", Json::Str(format!(
        "过载按 impact_max 的 {:.2} m/s（{} 高度换算）与缓冲时间反算再留 20% 余量（基准缓冲 4 ms 时约 {:.0} g）；热耗 {:.0} W 按该定位整机电耗估",
        v_imp, envp.id, accel_g, envp.power_w
    )));
    fixed.set("fea", fea);
    fixed.set("fea_criteria", fea_crit);

    let mut variables = Json::obj();
    let mut matv = Json::obj();
    matv.set("value", Json::Str("aluminum6061".into()));
    matv.set("domain", Json::Arr(domain));
    matv.set("note", Json::Str("返工只在这个域里选，越靠前比强度越高".into()));
    variables.set("material", matv);
    let mut strv = Json::obj();
    let mut walls = Json::obj();
    walls.set("value", Json::Num(0.0));
    walls.set("domain", Json::Arr(vec![Json::Num(0.0), Json::Num(1.0), Json::Num(2.0)]));
    walls.set("note", Json::Str("0 = 实体，1/2 = 只留 1/2 层外壳：减重但刚度下降".into()));
    strv.set("wall_cells", walls);
    let mut ribs = Json::obj();
    ribs.set("value", Json::Num(0.0));
    ribs.set(
        "domain",
        Json::Arr(vec![Json::Num(0.0), Json::Num(1.0), Json::Num(2.0)]),
    );
    ribs.set(
        "note",
        Json::Str("竖向加强筋条数：把薄壁板格分小，屈曲裕度与刚度上升，质量小幅增加".into()),
    );
    strv.set("ribs", ribs);
    let mut tau = Json::obj();
    tau.set("value", Json::Num(0.004));
    tau.set(
        "domain",
        Json::Arr(vec![Json::Num(0.004), Json::Num(0.008), Json::Num(0.014)]),
    );
    tau.set(
        "note",
        Json::Str("触地缓冲时间：加吸能结构把它拉长，过载成反比下降，代价是质量".into()),
    );
    strv.set("contact_time_s", tau);
    variables.set("structure", strv);

    let mut root_node = node_json(
        "LAB-00",
        "",
        1.0,
        &format!("{} 实验室分支", title),
        "module",
        "把定强工况、判据、可变设计变量和返工历史装在一棵树里，让每次返工可追溯",
        "confirmed",
        false,
        1.0,
        vec!["AC-005", "AC-006"],
        "分支树只描述实验口径，产品定义树仍在项目级 spec/ 下",
    );
    root_node.set("parent", Json::Null);

    let nodes = Json::Arr(vec![
        root_node,
        node_json(
            "LAB-01",
            "LAB-00",
            2.0,
            "定强工况",
            "test",
            "跌落/撞击/阵风都取现实使用中能到的最高参数，返工不允许放松",
            "confirmed",
            false,
            1.0,
            vec!["AC-001"],
            "frozen: true",
        ),
        node_json(
            "LAB-02",
            "LAB-00",
            2.0,
            "判据池",
            "test",
            "刚体看峰值过载/接触力/侵入，连续体看安全系数/变形/频率/温度",
            "confirmed",
            false,
            1.0,
            vec!["AC-002"],
            "判据阈值全部落盘，结论不许口述",
        ),
        node_json(
            "MAT-01",
            "LAB-00",
            2.0,
            "材料",
            "structure",
            "在材料库里换牌号，同时改变密度（质量）与模量/强度（承载）",
            "inferred",
            true,
            0.9,
            vec!["AC-003"],
            "变量：只允许换已有材料，不新增材料参数",
        ),
        node_json(
            "STR-01",
            "LAB-00",
            2.0,
            "结构（壁厚/壳体）",
            "structure",
            "改壁厚与挖空层数，改变刚度与质量分布",
            "inferred",
            true,
            0.9,
            vec!["AC-004"],
            "变量：wall_cells",
        ),
        node_json(
            "TASK-01",
            "LAB-00",
            2.0,
            "返工策略",
            "task",
            "按比强度排序的候选梯子逐档试，每次跑完刚体 + 有限元并留档，超次数上限即停",
            "confirmed",
            false,
            1.0,
            vec!["AC-006"],
            "规则式 + 网格枚举 + 次数上限，不做随机搜索",
        ),
    ]);

    let acceptance = Json::Arr(vec![
        ac_json("AC-001", "LAB-01", "三个定强工况存在且参数与 fixed 一致，未被返工修改", "脚本"),
        ac_json("AC-002", "LAB-02", "每条判据都有 key/op/value，且能被求解器算出实际值", "脚本"),
        ac_json("AC-003", "MAT-01", "选中的材料在材料库 domain 内", "脚本"),
        ac_json("AC-004", "STR-01", "wall_cells 在 domain 内且小于网格层数一半", "脚本"),
        ac_json("AC-005", "LAB-00", "最终方案所有定强工况与有限元判据全部合格", "脚本"),
        ac_json("AC-006", "LAB-00", "每次尝试都写进 history（材料/结构/结果/超限项）", "脚本"),
    ]);

    let mut spec = Json::obj();
    spec.set("schema_version", Json::Str("1.0".into()));
    spec.set("spec_version", Json::Str("v1".into()));
    spec.set("branch", Json::Str("lab".into()));
    spec.set("profile", Json::Str("product-lab".into()));
    spec.set("asset", Json::Str(asset.into()));
    let mut product = Json::obj();
    product.set("name", Json::Str(title));
    product.set("goal", Json::Str("在定强工况下通过刚体与连续体验收".into()));
    product.set(
        "users",
        Json::Arr(vec![Json::Str("结构工程师".into()), Json::Str("评审专家".into())]),
    );
    spec.set("product", product);
    spec.set("fixed", fixed);
    spec.set("variables", variables);
    spec.set("nodes", nodes);
    spec.set("acceptance", acceptance);
    spec.set("history", Json::Arr(vec![]));
    let mut meta2 = Json::obj();
    meta2.set("created_at", Json::Num(now_ts()));
    meta2.set("updated_at", Json::Num(now_ts()));
    meta2.set("generator", Json::Str("yuheng.lab/1".into()));
    meta2.set("scale", Json::Num(scale));
    spec.set("meta", meta2);
    Ok(spec)
}

fn now_ts() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn write_spec(root: &Path, asset: &str, spec: &Json) -> Result<String, ToolError> {
    let path = spec_path(root, asset)?;
    fs::write(&path, spec.to_pretty()).map_err(|e| err("io", format!("写分支树失败: {}", e)))?;
    Ok(format!("deliverables/{}/{}", asset, SPEC_SUB))
}

/// 读分支树；不存在就按当前资产生成一份（不覆盖已有）。
pub fn ensure_spec(root: &Path, asset: &str, scale: f64) -> Result<Json, ToolError> {
    let path = spec_path(root, asset)?;
    if path.is_file() {
        let txt = fs::read_to_string(&path).map_err(|e| err("io", format!("读分支树失败: {}", e)))?;
        return json::parse(txt.trim_start_matches('\u{feff}')).map_err(|e| err("json", e));
    }
    let spec = build_default_spec(root, asset, scale)?;
    write_spec(root, asset, &spec)?;
    Ok(spec)
}

/// `lab.spec`：get 读（缺省生成）/ save 覆盖 / reset 重建。
pub fn spec(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = arg(args, "asset").ok_or_else(|| err("usage", "缺少 asset（deliverables/<name>）"))?;
    let action = arg(args, "action").unwrap_or("get");
    let scale = num_arg(args, "scale", 0.1).max(1e-6);
    let mut body = match action {
        "save" => {
            let raw = arg(args, "spec_json")
                .ok_or_else(|| err("usage", "save 需要 spec_json（整棵树）"))?;
            json::parse(raw).map_err(|e| err("json", format!("分支树不是合法 JSON: {}", e)))?
        }
        "reset" => {
            let s = build_default_spec(root, asset, scale)?;
            write_spec(root, asset, &s)?;
            s
        }
        _ => ensure_spec(root, asset, scale)?,
    };
    if body.get("asset").is_none() {
        body.set("asset", Json::Str(asset.into()));
    }
    body.set("branch", Json::Str("lab".into()));
    if action == "save" {
        write_spec(root, asset, &body)?;
    }
    let mut out = Json::obj();
    out.set("asset", Json::Str(asset.into()));
    out.set("file", Json::Str(format!("deliverables/{}/{}", asset, SPEC_SUB)));
    out.set("action", Json::Str(action.into()));
    out.set("spec", body);
    Ok(out)
}

/* ------------------------------ 自动返工 ------------------------------ */

fn rigid_case_run(lc: &Json, mass_kg: f64, contact_time_s: f64) -> Json {
    let scenario = jstr(lc.get("scenario"), "drop").to_string();
    let mut case = Json::obj();
    case.set("scenario", Json::Str(scenario.clone()));
    let mut params = Json::obj();
    if let Some(obj) = lc.get("params") {
        if let Json::Obj(kv) = obj {
            for (k, v) in kv {
                params.set(k, v.clone());
            }
        }
    }
    params.set("mass_kg", Json::Num(mass_kg));
    params.set("contact_time_s", Json::Num(contact_time_s));
    case.set("params", params);
    if let Some(c) = lc.get("criteria") {
        case.set("criteria", c.clone());
    }

    let empty: HashMap<String, String> = HashMap::new();
    let p = params_from(&case, &scenario, &empty);
    let crit = criteria_from(&case, &scenario);
    let out = simulate(&p);

    let mut rows: Vec<Json> = Vec::new();
    let mut pass = true;
    for c in crit.iter() {
        let actual = actual_of(&c.key, &out).unwrap_or(0.0);
        if !judge(&c.op, actual, c.value) {
            pass = false;
        }
        let mut o = Json::obj();
        o.set("key", Json::Str(c.key.clone()));
        o.set("label", Json::Str(c.label.clone()));
        o.set("unit", Json::Str(c.unit.clone()));
        o.set("op", Json::Str(c.op.clone()));
        o.set("limit", Json::Num(rnd(c.value)));
        o.set("actual", Json::Num(rnd(actual)));
        o.set("pass", Json::Bool(judge(&c.op, actual, c.value)));
        rows.push(o);
    }
    let mut o = Json::obj();
    o.set("case", lc.get("case").cloned().unwrap_or(Json::Str(scenario.clone())));
    o.set("scenario", Json::Str(scenario));
    o.set("pass", Json::Bool(pass));
    o.set("peak_accel_g", Json::Num(rnd(out.peak_accel_g)));
    o.set("peak_contact_force_n", Json::Num(rnd(out.peak_force)));
    o.set("max_penetration_m", Json::Num(rnd(out.max_pen)));
    o.set("touchdown_s", Json::Num(rnd(out.touchdown)));
    o.set("criteria", Json::Arr(rows));
    o
}

fn fails_of(list: &[Json]) -> Vec<String> {
    let mut out = Vec::new();
    for row in list.iter() {
        if row.get("pass").and_then(|b| b.as_bool()).unwrap_or(true) {
            continue;
        }
        let case_name = row
            .get("case")
            .and_then(|x| x.as_str())
            .unwrap_or("case")
            .to_string();
        for c in row.get("criteria").and_then(|x| x.as_arr()).into_iter().flatten() {
            if c.get("pass").and_then(|b| b.as_bool()).unwrap_or(true) {
                continue;
            }
            let key = jstr(c.get("key"), "?").to_string();
            let actual = jnum(c.get("actual"), 0.0);
            let limit = jnum(c.get("limit"), 0.0);
            let unit = jstr(c.get("unit"), "").to_string();
            out.push(format!(
                "{}/{}={}{} 超 {}{}",
                case_name,
                key,
                actual,
                unit,
                limit,
                unit
            ));
        }
    }
    out
}

/// `lab.iterate`（P0.5）：定强工况不动，只在「材料 × 结构」上逐档返工，
/// 每次尝试跑刚体 + 有限元并写入分支树 history，超次数上限就带着超限项收工。
pub fn iterate(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = arg(args, "asset").ok_or_else(|| err("usage", "缺少 asset（deliverables/<name>）"))?;
    let asset = asset.to_string();
    let scale = num_arg(args, "scale", 0.1).max(1e-6);
    let max_attempts = num_arg(args, "max_attempts", 6.0).clamp(1.0, 24.0) as usize;
    let cells = num_arg(args, "cells", 8.0).clamp(4.0, 16.0) as usize;
    let mut spec = ensure_spec(root, &asset, scale)?;

    let fixed = spec.get("fixed").cloned().unwrap_or_else(Json::obj);
    let load_cases = fixed
        .get("load_cases")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let base_mat = jstr(fixed.get("base_material"), "aluminum6061").to_string();
    let base_mass = jnum(fixed.get("base_mass_kg"), 1.0).max(1e-3);
    let budget = jnum(fixed.get("mass_budget_kg"), base_mass * 1.15);
    let fea_fixed = fixed.get("fea").cloned().unwrap_or_else(Json::obj);
    let _accel_g = jnum(fea_fixed.get("accel_g"), 100.0);
    let load_dir = jstr(fea_fixed.get("load_dir"), "x").to_string();
    let power_w = jnum(fea_fixed.get("power_w"), 30.0);
    let ambient_c = jnum(fea_fixed.get("ambient_c"), 25.0);
    let h_conv = jnum(fea_fixed.get("h_conv"), 10.0);
    let fea_crit = fixed
        .get("fea_criteria")
        .cloned()
        .unwrap_or(Json::Null);

    // 可变域
    let mat_domain: Vec<String> = spec
        .get("variables")
        .and_then(|v| v.get("material"))
        .and_then(|m| m.get("domain"))
        .and_then(|d| d.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_else(|| MATERIALS.iter().map(|m| m.id.to_string()).collect());
    let walls: Vec<usize> = spec
        .get("variables")
        .and_then(|v| v.get("structure"))
        .and_then(|s| s.get("wall_cells"))
        .and_then(|d| d.get("domain").or(Some(d)))
        .and_then(|d| d.as_arr())
        .map(|a| a.iter().filter_map(|x| x.as_f64().map(|v| v.max(0.0) as usize)).collect())
        .unwrap_or_else(|| vec![0, 1, 2]);
    let taus: Vec<f64> = spec
        .get("variables")
        .and_then(|v| v.get("structure"))
        .and_then(|s| s.get("contact_time_s"))
        .and_then(|d| d.get("domain").or(Some(d)))
        .and_then(|d| d.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_f64())
                .map(|v| v.clamp(0.0005, 0.05))
                .collect()
        })
        .unwrap_or_else(|| vec![0.004, 0.008, 0.014]);
    let ribs_dom: Vec<usize> = spec
        .get("variables")
        .and_then(|v| v.get("structure"))
        .and_then(|s| s.get("ribs"))
        .and_then(|d| d.get("domain").or(Some(d)))
        .and_then(|d| d.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_f64().map(|v| v.max(0.0).min(4.0) as usize))
                .collect()
        })
        .unwrap_or_else(|| vec![0, 1, 2]);
    let _ = &walls;
    let _ = &taus;
    let start_mat = arg(args, "material")
        .map(|s| s.to_string())
        .unwrap_or_else(|| jstr(spec.get("variables").and_then(|v| v.get("material")).and_then(|m| m.get("value")), &base_mat).to_string());
    let start_wall = arg(args, "wall_cells")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let start_ribs = arg(args, "ribs")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let start_tau = taus.first().cloned().unwrap_or(0.004);

    // 触地速度按分支树的定强工况换算：impact_max 直接给，drop_max 用高度算
    let v_imp = load_cases
        .iter()
        .find(|lc| jstr(lc.get("scenario"), "") == "impact")
        .and_then(|lc| {
            lc.get("params")
                .and_then(|p| p.get("impact_speed_ms"))
                .and_then(|x| x.as_f64())
        })
        .or_else(|| {
            load_cases
                .iter()
                .find(|lc| jstr(lc.get("scenario"), "") == "drop")
                .and_then(|lc| {
                    lc.get("params")
                        .and_then(|p| p.get("drop_height_m"))
                        .and_then(|x| x.as_f64())
                })
                .map(|h| (2.0 * G * h.max(0.0)).sqrt())
        })
        .unwrap_or(6.0)
        .max(0.5);

    let base = find_mat(&base_mat).map(|m| m.rho).unwrap_or(2700.0);
    // 吸能结构的质量代价：缓冲时间从 4 ms 拉到 14 ms 加 12% 质量
    let crush = |tau: f64| 1.0 + 12.0 * (tau - 0.004).max(0.0);

    // 候选梯子：基准档 → 同材料加缓冲/加壳 → 按比强度从高到低换材料
    let mut ordered: Vec<&'static Mat> = mat_domain.iter().filter_map(|id| find_mat(id)).collect();
    ordered.sort_by(|a, b| {
        let sa = a.strength_mpa / a.rho;
        let sb = b.strength_mpa / b.rho;
        sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut ladder: Vec<(String, usize, usize, f64)> = Vec::new();
    let mut push = |m: String, w: usize, r: usize, t: f64, ladder: &mut Vec<(String, usize, usize, f64)>| {
        if !ladder.iter().any(|(mm, ww, rr, tt)| *mm == m && *ww == w && *rr == r && (*tt - t).abs() < 1e-9) {
            ladder.push((m, w, r, t));
        }
    };
    push(start_mat.clone(), start_wall, start_ribs, start_tau, &mut ladder);
    for w in walls.iter() {
        for r in ribs_dom.iter() {
            for t in taus.iter() {
                push(start_mat.clone(), *w, *r, *t, &mut ladder);
            }
        }
    }
    for m in ordered.iter() {
        for w in walls.iter() {
            for r in ribs_dom.iter() {
                for t in taus.iter() {
                    push(m.id.to_string(), *w, *r, *t, &mut ladder);
                }
            }
        }
    }
    ladder.truncate(max_attempts);
    let restitution = 0.35;

    let mut attempts: Vec<Json> = Vec::new();
    let mut best: Option<Json> = None;
    let mut best_score = f64::NEG_INFINITY;
    let mut solved = false;

    for (idx, (mat_id, wall, ribs, tau)) in ladder.iter().enumerate() {
        let mat = match find_mat(mat_id) {
            Some(m) => m,
            None => continue,
        };
        let solidity = crate::fea::solidity_ex(cells, *wall, *ribs);
        let mass_kg = base_mass * (mat.rho / base) * solidity * crush(*tau);

        // 刚体：三个定强工况；缓冲时间来自结构档位
        let mut rigid: Vec<Json> = Vec::new();
        let mut rigid_pass = true;
        for lc in load_cases.iter() {
            let r = rigid_case_run(lc, mass_kg, *tau);
            if !r.get("pass").and_then(|b| b.as_bool()).unwrap_or(false) {
                rigid_pass = false;
            }
            rigid.push(r);
        }
        let mut fails = fails_of(&rigid);
        if mass_kg > budget {
            fails.push(format!("mass_kg={:.3} 超预算 {:.3}", mass_kg, budget));
        }

        // 连续体：结构承受的过载由「该定位的触地速度 + 该档缓冲时间」反算
        let accel_g = (1.0 + restitution) * v_imp / tau / G * 1.2;

        // 连续体：有限元
        let mut fa: HashMap<String, String> = HashMap::new();
        fa.insert("asset".into(), asset.clone());
        fa.insert("material".into(), mat.id.into());
        fa.insert("wall_cells".into(), wall.to_string());
        fa.insert("ribs".into(), ribs.to_string());
        fa.insert("cells".into(), cells.to_string());
        fa.insert("accel_g".into(), accel_g.to_string());
        fa.insert("load_dir".into(), load_dir.clone());
        fa.insert("power_w".into(), power_w.to_string());
        fa.insert("ambient_c".into(), ambient_c.to_string());
        fa.insert("h_conv".into(), h_conv.to_string());
        fa.insert("mass_kg".into(), mass_kg.to_string());
        if let Json::Arr(list) = &fea_crit {
            fa.insert("criteria".into(), Json::Arr(list.clone()).to_compact());
        }
        let (fea_out, fea_err) = match crate::fea::run(root, &fa) {
            Ok(v) => (v, String::new()),
            Err(e) => (Json::obj(), e.message.clone()),
        };
        let fea_pass = fea_out.get("pass").and_then(|b| b.as_bool()).unwrap_or(false);
        if !fea_pass {
            let mut items: Vec<String> = Vec::new();
            if let Some(v) = fea_out.get("violations").and_then(|x| x.as_arr()) {
                for c in v.iter() {
                    items.push(format!(
                        "fea/{}= {}{} 超 {}{}",
                        jstr(c.get("key"), "?"),
                        jnum(c.get("actual"), 0.0),
                        jstr(c.get("unit"), ""),
                        jnum(c.get("limit"), 0.0),
                        jstr(c.get("unit"), "")
                    ));
                }
            }
            if !fea_err.is_empty() {
                items.push(format!("fea 求解失败: {}", fea_err));
            }
            fails.extend(items);
        }
        let pass = rigid_pass && fea_pass && mass_kg <= budget;
        let safety = jnum(
            fea_out.get("summary").and_then(|s| s.get("safety_factor")),
            0.0,
        );
        let score = if pass {
            1000.0 - mass_kg
        } else {
            -(fails.len() as f64) + safety * 0.01
        };

        let mut rec = Json::obj();
        rec.set("attempt", Json::Num((idx + 1) as f64));
        rec.set("material", Json::Str(mat.id.into()));
        rec.set("material_name", Json::Str(mat.name.into()));
        rec.set("wall_cells", Json::Num(*wall as f64));
        rec.set("ribs", Json::Num(*ribs as f64));
        rec.set("contact_time_s", Json::Num(rnd(*tau)));
        rec.set("accel_g", Json::Num(rnd(accel_g)));
        rec.set("mass_kg", Json::Num(rnd(mass_kg)));
        rec.set("pass", Json::Bool(pass));
        rec.set("rigid_pass", Json::Bool(rigid_pass));
        rec.set("fea_pass", Json::Bool(fea_pass));
        rec.set("safety_factor", Json::Num(rnd(safety)));
        rec.set(
            "max_stress_mpa",
            Json::Num(rnd(jnum(
                fea_out.get("summary").and_then(|s| s.get("max_stress_mpa")),
                0.0,
            ))),
        );
        rec.set(
            "max_defl_mm",
            Json::Num(rnd(jnum(
                fea_out.get("summary").and_then(|s| s.get("max_defl_mm")),
                0.0,
            ))),
        );
        rec.set(
            "first_freq_hz",
            Json::Num(rnd(jnum(
                fea_out.get("summary").and_then(|s| s.get("first_freq_hz")),
                0.0,
            ))),
        );
        rec.set(
            "max_temp_c",
            Json::Num(rnd(jnum(
                fea_out.get("summary").and_then(|s| s.get("max_temp_c")),
                0.0,
            ))),
        );
        rec.set("rigid", Json::Arr(rigid));
        rec.set(
            "fails",
            Json::Arr(fails.iter().map(|f| Json::Str(f.clone())).collect()),
        );
        rec.set("score", Json::Num(rnd(score)));
        attempts.push(rec.clone());
        if score > best_score {
            best_score = score;
            best = Some(rec.clone());
        }
        if pass {
            solved = true;
            break;
        }
    }

    let best_json = best.clone().unwrap_or_else(Json::obj);
    let best_mat = jstr(best_json.get("material"), &base_mat).to_string();
    let best_wall = jnum(best_json.get("wall_cells"), 0.0) as usize;
    let best_ribs = jnum(best_json.get("ribs"), 0.0) as usize;
    let best_tau = jnum(best_json.get("contact_time_s"), 0.004);
    let final_mass = jnum(best_json.get("mass_kg"), base_mass);

    // 回写分支树：变量当前值 + history + 结论
    if let Some(vars) = spec.get("variables").cloned() {
        let mut nv = vars;
        if let Some(m) = nv.get("material").cloned() {
            let mut m2 = m;
            m2.set("value", Json::Str(best_mat.clone()));
            nv.set("material", m2);
        }
        if let Some(s) = nv.get("structure").cloned() {
            let mut s2 = s;
            if let Some(w) = s2.get("wall_cells").cloned() {
                let mut w2 = w;
                w2.set("value", Json::Num(best_wall as f64));
                s2.set("wall_cells", w2);
            }
            if let Some(t) = s2.get("contact_time_s").cloned() {
                let mut t2 = t;
                t2.set("value", Json::Num(best_tau));
                s2.set("contact_time_s", t2);
            }
            if let Some(r) = s2.get("ribs").cloned() {
                let mut r2 = r;
                r2.set("value", Json::Num(best_ribs as f64));
                s2.set("ribs", r2);
            }
            nv.set("structure", s2);
        }
        spec.set("variables", nv);
    }
    spec.set("history", Json::Arr(attempts.clone()));
    if let Some(meta) = spec.get("meta").cloned() {
        let mut m = meta;
        m.set("updated_at", Json::Num(now_ts()));
        m.set(
            "last_result",
            Json::Str(if solved { "pass".into() } else { "unresolved".into() }),
        );
        spec.set("meta", m);
    }
    let spec_file = write_spec(root, &asset, &spec)?;

    let mut out = Json::obj();
    out.set("asset", Json::Str(asset.clone()));
    out.set("pass", Json::Bool(solved));
    out.set("solver", Json::Str(format!("{}+{}", SOLVER, crate::fea::SOLVER)));
    out.set("attempts", Json::Num(attempts.len() as f64));
    out.set("max_attempts", Json::Num(max_attempts as f64));
    out.set("attempt_log", Json::Arr(attempts));
    out.set("best", best_json);
    out.set("final_material", Json::Str(best_mat));
    out.set("final_wall_cells", Json::Num(best_wall as f64));
    out.set("final_ribs", Json::Num(best_ribs as f64));
    out.set("final_contact_time_s", Json::Num(best_tau));
    out.set("final_mass_kg", Json::Num(rnd(final_mass)));
    out.set("mass_budget_kg", Json::Num(rnd(budget)));
    out.set("spec_file", Json::Str(spec_file));
    out.set(
        "strategy",
        Json::Str("规则式候选梯子：基准档 → 同材料加壳 → 按比强度换材料；每次跑刚体+有限元并留档，到上限即停".into()),
    );
    out.set(
        "verdict",
        Json::Str(if solved {
            "合格：在定强工况下找到可制造的材料+结构组合".into()
        } else {
            "未收敛：达到尝试上限仍超限，需改结构拓扑或放宽质量预算".into()
        }),
    );

    let dir = lab_dir(root, &asset)?;
    let path = dir.join("rework.json");
    fs::write(&path, out.to_pretty()).map_err(|e| err("io", format!("写 rework.json 失败: {}", e)))?;
    out.set("result_file", Json::Str(format!("deliverables/{}/lab/rework.json", asset)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn materials_have_core_fields() {
        assert!(MATERIALS.len() >= 8);
        for m in MATERIALS {
            assert!(m.rho > 0.0 && m.e_gpa > 0.0 && m.strength_mpa > 0.0);
        }
    }

    #[test]
    fn free_fall_matches_analytic() {
        let p = P {
            mass: 2.0,
            area: 0.0,
            cd: 0.0,
            wind: 0.0,
            gust: 0.0,
            gust_at: 0.0,
            gust_len: 0.0,
            thrust: 0.0,
            ramp: 0.0,
            h0: 10.0,
            v0: 0.0,
            rest: 0.0,
            mu: 0.0,
            contact_time: 0.005,
            dt: 0.001,
            dur: 4.0,
        };
        let o = simulate(&p);
        let t_analytic = (2.0 * 10.0 / G).sqrt();
        assert!((o.touchdown - t_analytic).abs() < 0.02, "touchdown {} vs {}", o.touchdown, t_analytic);
        // 触地峰值力按冲量/脉宽：m·v/τ = 2*14/0.005
        assert!(
            (o.peak_force - 2.0 * (2.0 * G * 10.0_f64).sqrt() / 0.005).abs() < 1500.0,
            "peak force {}",
            o.peak_force
        );
        // 撞击过载应该显著大于 1g（说明接触被真正算进来）
        assert!(o.peak_accel_g > 100.0, "impact g {}", o.peak_accel_g);
    }

    #[test]
    fn hard_threshold_fails() {
        let p = P::defaults("drop", 2.0);
        let o = simulate(&p);
        let crit = default_criteria("drop");
        let mut failed = 0;
        for c in crit.iter() {
            if let Some(a) = actual_of(&c.key, &o) {
                if !judge(&c.op, a, c.value) {
                    failed += 1;
                }
            }
        }
        // 8 m 硬地跌落必然出现高过载或大侵入，默认判据要能抓出来
        assert!(failed > 0, "8m drop 应该至少违反一条默认判据");
    }

    #[test]
    fn hover_stays_up() {
        let p = P::defaults("hover", 2.0);
        let o = simulate(&p);
        assert!(o.final_speed < 0.5, "悬停末速 {}", o.final_speed);
        assert!(o.max_pen < 0.01, "悬停不该砸地 {}", o.max_pen);
    }
}
