//! 多刚体装配静力 + 预紧 / 过盈 / 热内应力（PC-15）。
//!
//! 与整机体素等效体不同：这里每个 Part 是**独立刚体**（每件 6 DOF：平动 + 小转动），
//! Joint 是连接刚体的弹簧/约束/预紧/初始应变；载荷来自 loadcase（重力、外载、温差）。
//! 逐 Joint 输出反力、预紧、接触压力、滑移裕度；逐 Part 输出界面合力/力矩与净残差。
//!
//! 同时内置三类解析基准（手算可复核，误差进单测）：
//!   1) 螺栓预紧：被连接件/螺栓刚度分配 C = kb/(kb+kc)、F_b = F0 + C·Fe、残余夹紧 F_c = F0 − (1−C)·Fe
//!   2) 厚壁筒过盈：Lamé 公式接触压力 p、轮毂/轴套应力、传递扭矩 T = 2πb²Lμp
//!   3) 热膨胀失配：完全约束 σ = E·α·ΔT/(1−ν)；双材料串联约束 F = (α1L1+α2L2)ΔT / (L1/E1A1 + L2/E2A2)
//!
//! ```text
//! deliverables/<name>/lab/assembly.json
//! ```
//!
//! 边界：不做全接触非线性、不做 RANS；体素等效体仅保留为概念初筛。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::lab;

pub const SOLVER: &str = "yuheng.assembly.static/1";
const G0: f64 = 9.80665;

fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10000.0).round() / 10000.0
}

fn gs<'a>(j: &'a Json, key: &str) -> Option<&'a str> {
    j.get(key).and_then(|x| x.as_str())
}

fn gn(j: &Json, key: &str, default: f64) -> f64 {
    j.get(key).and_then(|x| x.as_f64()).unwrap_or(default)
}

fn arr3(j: &Json, key: &str, default: [f64; 3]) -> [f64; 3] {
    match j.get(key).and_then(|x| x.as_arr()) {
        Some(a) if a.len() >= 3 => [
            a[0].as_f64().unwrap_or(default[0]),
            a[1].as_f64().unwrap_or(default[1]),
            a[2].as_f64().unwrap_or(default[2]),
        ],
        _ => default,
    }
}

fn norm3(v: [f64; 3]) -> [f64; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if n < 1e-12 {
        [0.0, 0.0, 1.0]
    } else {
        [v[0] / n, v[1] / n, v[2] / n]
    }
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale3(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn arr3_json(v: [f64; 3]) -> Json {
    Json::Arr(vec![Json::Num(rnd(v[0])), Json::Num(rnd(v[1])), Json::Num(rnd(v[2]))])
}

fn obj_arr_mut<'a>(j: &'a mut Json, key: &str) -> Option<&'a mut Vec<Json>> {
    if let Json::Obj(items) = j {
        for (k, v) in items.iter_mut() {
            if k == key {
                if let Json::Arr(a) = v {
                    return Some(a);
                }
            }
        }
    }
    None
}

/// 线膨胀系数（1/K）。
fn cte(mat: &str) -> f64 {
    match mat {
        "aluminum6061" => 23.6e-6,
        "steel304" => 17.3e-6,
        "titanium_tc4" => 8.6e-6,
        "cfrp" => 2.0e-6,
        "pa12" => 100.0e-6,
        "abs" => 80.0e-6,
        "tpu95" => 150.0e-6,
        "fr4" => 16.0e-6,
        "epp_foam" => 60.0e-6,
        _ => 20.0e-6,
    }
}

/// 螺栓性能等级 → 屈服强度 MPa（4.8/5.8/8.8/10.9/12.9）。
fn grade_yield_mpa(grade: f64) -> f64 {
    match grade {
        g if g < 5.0 => 320.0,
        g if g < 7.0 => 400.0,
        g if g < 9.5 => 640.0,
        g if g < 11.5 => 940.0,
        _ => 1100.0,
    }
}

/// 螺纹公称径 → 拉伸应力面积 A_t（mm²，按 0.7854·(0.85d)² 近似）。
fn tensile_area(d_mm: f64) -> f64 {
    std::f64::consts::PI / 4.0 * (0.85 * d_mm).powi(2)
}

/* ============================ 三类解析基准 ============================ */

#[derive(Clone, Debug)]
pub struct BoltOut {
    pub kb_n_mm: f64,
    pub kc_n_mm: f64,
    pub joint_constant_c: f64,
    pub bolt_load_n: f64,
    pub clamp_load_n: f64,
    pub bolt_stress_mpa: f64,
    pub allowable_mpa: f64,
    pub utilization: f64,
    pub slip_margin: f64,
    pub pass_preload: bool,
    pub pass_separation: bool,
    pub pass_slip: bool,
}

/// 螺栓预紧解析：刚度分配 + 拉伸应力 + 夹紧残余 + 摩擦滑移裕度。
///
/// 手算口径：kb = Eb·At/Lb，kc = Ec·Ac/Lc，C = kb/(kb+kc)，
/// F_b = F0 + C·Fe，F_c = F0 − (1−C)·Fe，σ_b = F_b/At。
pub fn bolt_preload_analytic(
    d_mm: f64,
    a_t_mm2: f64,
    e_b_mpa: f64,
    l_b_mm: f64,
    e_c_mpa: f64,
    a_c_mm2: f64,
    l_c_mm: f64,
    f0_n: f64,
    fe_n: f64,
    mu: f64,
    shear_n: f64,
    n_if: f64,
    sy_mpa: f64,
) -> BoltOut {
    let kb = e_b_mpa * a_t_mm2 / l_b_mm.max(1e-9);
    let kc = e_c_mpa * a_c_mm2 / l_c_mm.max(1e-9);
    let c = if kb + kc > 0.0 { kb / (kb + kc) } else { 0.0 };
    let bolt_load = f0_n + c * fe_n;
    let clamp_load = f0_n - (1.0 - c) * fe_n;
    let at = if a_t_mm2 > 0.0 { a_t_mm2 } else { tensile_area(d_mm) };
    let stress = bolt_load / at.max(1e-9);
    let allowable = 0.8 * sy_mpa;
    let util = if allowable > 0.0 { stress / allowable } else { 0.0 };
    let slip_cap = mu * clamp_load.max(0.0) * n_if.max(1.0);
    let slip_margin = if shear_n > 1e-9 { slip_cap / shear_n } else { 999.0 };
    BoltOut {
        kb_n_mm: kb,
        kc_n_mm: kc,
        joint_constant_c: c,
        bolt_load_n: bolt_load,
        clamp_load_n: clamp_load,
        bolt_stress_mpa: stress,
        allowable_mpa: allowable,
        utilization: util,
        slip_margin,
        pass_preload: util <= 1.0 + 1e-9,
        pass_separation: clamp_load > 0.0,
        pass_slip: slip_margin >= 1.5 - 1e-9,
    }
}

#[derive(Clone, Debug)]
pub struct LameOut {
    pub contact_pressure_mpa: f64,
    pub hub_hoop_mpa: f64,
    pub hub_vm_mpa: f64,
    pub shaft_vm_mpa: f64,
    pub torque_capacity_nmm: f64,
    pub slip_margin: f64,
}

/// 厚壁筒过盈配合（Lamé）：实心轴/空心轴嵌入轮毂，给接触压力、应力与传递扭矩。
///
/// 直径过盈 δ → 半径过盈 δr = δ/2；
/// p = δr / [ b/Ei·((b²+a²)/(b²−a²) − νi) + b/Eo·((c²+b²)/(c²−b²) + νo) ]
/// 轮毂内壁周向应力 σθ = p·(c²+b²)/(c²−b²)；传递扭矩 T = 2πb²Lμp。
pub fn lame_interference_analytic(
    a_i_mm: f64,
    b_mm: f64,
    c_mm: f64,
    e_i_mpa: f64,
    nu_i: f64,
    e_o_mpa: f64,
    nu_o: f64,
    delta_d_mm: f64,
    length_mm: f64,
    mu: f64,
    torque_demand_nmm: f64,
) -> LameOut {
    let a = a_i_mm.max(0.0);
    let b = b_mm.max(1e-6);
    let c = c_mm.max(b + 1e-6);
    let delta_r = delta_d_mm / 2.0;
    let inner_term = if a > 1e-9 {
        (b * b + a * a) / (b * b - a * a) - nu_i
    } else {
        1.0 - nu_i
    };
    let outer_term = (c * c + b * b) / (c * c - b * b) + nu_o;
    let denom = b / e_i_mpa * inner_term + b / e_o_mpa * outer_term;
    let p = if denom > 0.0 { delta_r / denom } else { 0.0 };
    let hub_hoop = p * (c * c + b * b) / (c * c - b * b);
    // 轮毂内壁（平面应力，σr = −p）：vm = sqrt(σθ² + p² + σθ·p)
    let hub_vm = (hub_hoop * hub_hoop + p * p + hub_hoop * p).sqrt();
    // 轴套内壁：σθ = σr = −p（实心轴）→ vm = p；空心轴取界面周向 −p·(b²+a²)/(b²−a²) 与 −p
    let shaft_hoop = -p * if a > 1e-9 {
        (b * b + a * a) / (b * b - a * a)
    } else {
        1.0
    };
    let shaft_vm = (shaft_hoop * shaft_hoop + p * p + shaft_hoop * p).max(0.0).sqrt();
    let t_cap = 2.0 * std::f64::consts::PI * b * b * length_mm * mu * p;
    let slip_margin = if torque_demand_nmm > 1e-9 {
        t_cap / torque_demand_nmm
    } else {
        999.0
    };
    LameOut {
        contact_pressure_mpa: p,
        hub_hoop_mpa: hub_hoop,
        hub_vm_mpa: hub_vm,
        shaft_vm_mpa: shaft_vm,
        torque_capacity_nmm: t_cap,
        slip_margin,
    }
}

#[derive(Clone, Debug)]
pub struct ThermalOut {
    pub alpha_effective: f64,
    pub strain: f64,
    pub stress_mpa: f64,
    pub pass: bool,
}

/// 热膨胀约束应力：完全约束 σ = E·α·ΔT/(1−ν)（三维约束）；一维杆 σ = E·α·ΔT。
pub fn thermal_stress_analytic(e_mpa: f64, alpha: f64, dt_k: f64, nu: f64) -> ThermalOut {
    let eps = alpha * dt_k;
    let stress = e_mpa * eps / (1.0 - nu).max(1e-6);
    ThermalOut {
        alpha_effective: alpha,
        strain: eps,
        stress_mpa: stress,
        pass: true,
    }
}

/// 双材料串联约束（两端固支）：F = (α1L1+α2L2)ΔT / (L1/(E1A1) + L2/(E2A2))。
pub fn thermal_mismatch_force(
    alpha1: f64, l1_mm: f64, e1_mpa: f64, a1_mm2: f64,
    alpha2: f64, l2_mm: f64, e2_mpa: f64, a2_mm2: f64,
    dt_k: f64,
) -> f64 {
    let free = (alpha1 * l1_mm + alpha2 * l2_mm) * dt_k;
    let comp = l1_mm / (e1_mpa * a1_mm2).max(1e-12) + l2_mm / (e2_mpa * a2_mm2).max(1e-12);
    if comp > 0.0 {
        free / comp
    } else {
        0.0
    }
}

/* ============================ 装配静力模型 ============================ */

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct Body {
    id: String,
    name: String,
    kind: String,
    material: String,
    fixed: bool,
    center: [f64; 3],
    volume_mm3: f64,
    mass_kg: f64,
    e_mpa: f64,
    nu: f64,
    strength_mpa: f64,
    bmin: [f64; 3],
    bmax: [f64; 3],
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct Link {
    id: String,
    jtype: String,
    a: usize,
    b: usize,
    anchor: [f64; 3],
    tau: [f64; 3],
    k_ax: f64,
    k_sh: f64,
    k_rot: f64,
    stiffness_xyz: Option<[f64; 3]>,
    preload_n: f64,
    interference_mm: f64,
    contact_area_mm2: f64,
    mu: f64,
    tool: String,
    torque_nm: f64,
    thread: String,
    screw_d_mm: f64,
    bolt_grade: f64,
    thermal_length_mm: f64,
    thermal_mismatch_mm: f64,
    declared_interference: bool,
}

fn parse_float_from_thread(thread: &str) -> f64 {
    if let Some(rest) = thread.strip_prefix('M') {
        let num: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        if let Ok(v) = num.parse::<f64>() {
            return v;
        }
    }
    3.0
}

fn mat_props(mat_id: &str) -> (f64, f64, f64, f64) {
    if let Some(m) = lab::find_mat(mat_id) {
        (m.e_gpa * 1000.0, m.nu, m.strength_mpa, m.rho)
    } else {
        (69000.0, 0.33, 276.0, 2700.0)
    }
}

fn build_bodies(graph: &Json) -> Vec<Body> {
    let mut out = Vec::new();
    if let Some(list) = graph.get("parts").and_then(|x| x.as_arr()) {
        for p in list {
            let id = match gs(p, "part_id").or_else(|| gs(p, "id")) {
                Some(s) => s.to_string(),
                None => continue,
            };
            let placement = arr3(p, "placement_mm", [0.0, 0.0, 0.0]);
            let (bmin, bmax) = if let Some(bb) = p.get("bbox_mm") {
                // bbox_mm 已是世界坐标（含 placement），不重复加
                (arr3(bb, "min", [0.0, 0.0, 0.0]), arr3(bb, "max", [1.0, 1.0, 1.0]))
            } else if let Some(bb) = p.get("bbox_local_mm") {
                let a = arr3(bb, "min", [0.0, 0.0, 0.0]);
                let b = arr3(bb, "max", [1.0, 1.0, 1.0]);
                (
                    [a[0] + placement[0], a[1] + placement[1], a[2] + placement[2]],
                    [b[0] + placement[0], b[1] + placement[1], b[2] + placement[2]],
                )
            } else {
                (placement, [placement[0] + 1.0, placement[1] + 1.0, placement[2] + 1.0])
            };
            let center = [
                0.5 * (bmin[0] + bmax[0]),
                0.5 * (bmin[1] + bmax[1]),
                0.5 * (bmin[2] + bmax[2]),
            ];
            let material = gs(p, "material").unwrap_or("aluminum6061").to_string();
            let (e_mpa, nu, strength, rho) = mat_props(&material);
            let vol = (bmax[0] - bmin[0]).abs()
                * (bmax[1] - bmin[1]).abs()
                * (bmax[2] - bmin[2]).abs();
            let vol = p
                .get("geometry")
                .and_then(|g| g.get("volume_mm3"))
                .and_then(|x| x.as_f64())
                .filter(|v| *v > 0.0)
                .unwrap_or(vol);
            let mass = gn(p, "mass_kg", 0.0);
            let mass = if mass > 0.0 { mass } else { vol * 1e-9 * rho };
            out.push(Body {
                id,
                name: gs(p, "name").unwrap_or("").to_string(),
                kind: gs(p, "kind").unwrap_or("part").to_string(),
                material,
                fixed: p.get("fixed").and_then(|x| x.as_bool()).unwrap_or(false),
                center,
                volume_mm3: vol,
                mass_kg: mass.max(1e-9),
                e_mpa,
                nu,
                strength_mpa: strength,
                bmin,
                bmax,
            });
        }
    }
    out
}

fn is_fastener_kind(k: &str) -> bool {
    matches!(k, "fastener" | "screw" | "bolt" | "pin" | "standard" | "washer" | "nut")
}

fn parse_links(graph: &Json, bodies: &[Body], overrides: &HashMap<String, String>) -> Vec<Link> {
    let mut out = Vec::new();
    let idx: HashMap<&str, usize> = bodies.iter().enumerate().map(|(i, b)| (b.id.as_str(), i)).collect();
    let feat_map: HashMap<&str, &Json> = graph
        .get("features")
        .and_then(|x| x.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|f| gs(f, "feature_id").map(|id| (id, f)))
                .collect()
        })
        .unwrap_or_default();
    let preload_override = lab::arg(overrides, "preload_n").and_then(|s| s.parse::<f64>().ok());
    let grade_override = lab::arg(overrides, "bolt_grade").and_then(|s| s.parse::<f64>().ok());
    let dt_k = lab::arg(overrides, "temperature_delta_k")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);

    if let Some(joints) = graph.get("joints").and_then(|x| x.as_arr()) {
        for j in joints {
            let jid = gs(j, "joint_id").or_else(|| gs(j, "id")).unwrap_or("").to_string();
            let jtype = gs(j, "type").unwrap_or("").to_lowercase();
            let jparts: Vec<String> = j
                .get("parts")
                .and_then(|x| x.as_arr())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            // 连接主体：优先非紧固件对；否则前两件
            let mut solid: Vec<usize> = jparts
                .iter()
                .filter_map(|p| idx.get(p.as_str()).copied())
                .filter(|i| !is_fastener_kind(&bodies[*i].kind))
                .collect();
            if solid.len() < 2 {
                solid = jparts
                    .iter()
                    .filter_map(|p| idx.get(p.as_str()).copied())
                    .collect();
            }
            if solid.len() < 2 {
                continue;
            }
            let (ia, ib) = (solid[0], solid[1]);
            // 连接点：引用特征世界坐标均值；否则取两件中点/重叠区中心
            let placement = |i: usize| {
                let b = &bodies[i];
                b.center
            };
            let mut anchors: Vec<[f64; 3]> = Vec::new();
            if let Some(refs) = j.get("feature_refs").and_then(|x| x.as_arr()) {
                for r in refs {
                    if let Some(fid) = r.as_str() {
                        if let Some(f) = feat_map.get(fid) {
                            let c = arr3(f, "center_mm", [0.0, 0.0, 0.0]);
                            let part_id = gs(f, "part").unwrap_or("");
                            let pl = graph
                                .get("parts")
                                .and_then(|x| x.as_arr())
                                .and_then(|a| {
                                    a.iter().find(|p| {
                                        gs(p, "part_id").or_else(|| gs(p, "id")) == Some(part_id)
                                    })
                                })
                                .map(|p| arr3(p, "placement_mm", [0.0, 0.0, 0.0]))
                                .unwrap_or([0.0, 0.0, 0.0]);
                            anchors.push(add3(c, pl));
                        }
                    }
                }
            }
            let anchor = if !anchors.is_empty() {
                let mut s = [0.0; 3];
                for a in &anchors {
                    s = add3(s, *a);
                }
                scale3(s, 1.0 / anchors.len() as f64)
            } else {
                scale3(add3(bodies[ia].center, bodies[ib].center), 0.5)
            };
            let mut tau = sub3(placement(ib), placement(ia));
            if dot3(tau, tau) < 1e-12 {
                tau = arr3(j, "axis", [0.0, 0.0, 1.0]);
            }
            let tau = norm3(tau);
            let raw_preload = gn(j, "preload_n", 0.0);
            let preload = if matches!(jtype.as_str(), "screw" | "bolt") {
                preload_override.unwrap_or(raw_preload)
            } else {
                raw_preload
            };
            let thread = gs(j, "thread").unwrap_or("").to_string();
            let d = gn(j, "screw_d_mm", 0.0);
            let d = if d > 0.0 { d } else { parse_float_from_thread(&thread) };
            let grade = grade_override.unwrap_or(gn(j, "bolt_grade", 8.8));
            let mut k_ax = gn(j, "stiffness_n_mm", 0.0);
            let mut k_sh = gn(j, "shear_stiffness_n_mm", 0.0);
            let mut k_rot = gn(j, "rot_stiffness_nmm_rad", 0.0);
            if k_ax <= 0.0 {
                k_ax = match jtype.as_str() {
                    "fixed" | "welded" => 1e8,
                    "screw" | "bolt" => 20000.0,
                    // 定位销主要受剪/定心，轴向只留很小的保持刚度（不抢螺栓预紧路径）
                    "pin" => 100.0,
                    "press_fit" | "interference" => 100000.0,
                    _ => 20000.0,
                };
            }
            if k_sh <= 0.0 {
                k_sh = match jtype.as_str() {
                    "fixed" | "welded" => 1e8,
                    "screw" | "bolt" => 20000.0,
                    "pin" | "press_fit" | "interference" => 100000.0,
                    _ => 20000.0,
                };
            }
            if k_rot <= 0.0 {
                k_rot = k_ax * 100.0;
            }
            let stiffness_xyz = j.get("stiffness").and_then(|s| {
                let x = s.get("x").and_then(|v| v.as_f64())?;
                let y = s.get("y").and_then(|v| v.as_f64())?;
                let z = s.get("z").and_then(|v| v.as_f64())?;
                Some([x, y, z])
            });
            let interference = gn(j, "interference_mm", 0.0);
            let contact_area = gn(
                j,
                "contact_area_mm2",
                if jtype == "screw" || jtype == "bolt" {
                    // 螺钉头承压环面：D_head ≈ 1.8d，内径为过孔 d+0.4
                    let dh = 1.8 * d;
                    let dhole = d + 0.4;
                    std::f64::consts::PI / 4.0 * (dh * dh - dhole * dhole).max(1.0)
                } else {
                    std::f64::consts::PI * (0.5 * d.max(3.0)).powi(2) * 4.0
                },
            );
            let thermal_len = gn(j, "thermal_length_mm", 0.0);
            let mut thermal_mismatch = 0.0;
            if dt_k != 0.0 && thermal_len > 0.0 {
                let a1 = cte(&bodies[ia].material);
                let a2 = cte(&bodies[ib].material);
                thermal_mismatch = (a1 - a2) * dt_k * thermal_len;
            }
            let declared_interference = matches!(jtype.as_str(), "press_fit" | "interference")
                || j.get("declared_interference").and_then(|x| x.as_bool()).unwrap_or(false);
            out.push(Link {
                id: jid,
                jtype,
                a: ia,
                b: ib,
                anchor,
                tau,
                k_ax,
                k_sh,
                k_rot,
                stiffness_xyz,
                preload_n: preload,
                interference_mm: interference,
                contact_area_mm2: contact_area.max(1e-6),
                mu: gn(j, "friction_mu", 0.15),
                tool: gs(j, "tool").unwrap_or("").to_string(),
                torque_nm: gn(j, "torque_nm", 0.0),
                thread,
                screw_d_mm: d,
                bolt_grade: grade,
                thermal_length_mm: thermal_len,
                thermal_mismatch_mm: thermal_mismatch,
                declared_interference,
            });
        }
    }
    out
}

/// 稠密高斯消元（部分主元）：解 K u = f。
fn solve_dense(mut a: Vec<Vec<f64>>, mut f: Vec<f64>) -> Vec<f64> {
    let n = f.len();
    if n == 0 {
        return Vec::new();
    }
    for k in 0..n {
        let mut piv = k;
        let mut best = a[k][k].abs();
        for i in (k + 1)..n {
            let v = a[i][k].abs();
            if v > best {
                best = v;
                piv = i;
            }
        }
        if best < 1e-18 {
            continue;
        }
        if piv != k {
            a.swap(k, piv);
            f.swap(k, piv);
        }
        let akk = a[k][k];
        for i in (k + 1)..n {
            let factor = a[i][k] / akk;
            if factor == 0.0 {
                continue;
            }
            a[i][k] = 0.0;
            for j in (k + 1)..n {
                a[i][j] -= factor * a[k][j];
            }
            f[i] -= factor * f[k];
        }
    }
    let mut x = vec![0.0f64; n];
    for i in (0..n).rev() {
        let mut s = f[i];
        for j in (i + 1)..n {
            s -= a[i][j] * x[j];
        }
        x[i] = if a[i][i].abs() > 1e-18 { s / a[i][i] } else { 0.0 };
    }
    x
}

/// 对装配图做多刚体装配静力求解（纯函数，便于单测与回代 FEA）。
pub fn solve_multibody(graph: &Json, loadcase: &Json, overrides: &HashMap<String, String>) -> Json {
    let bodies = build_bodies(graph);
    let links = parse_links(graph, &bodies, overrides);

    // 自由度编号：非固定刚体 6 DOF
    let nb = bodies.len();
    let ndof = nb * 6;
    let mut free_map = vec![-1i32; ndof];
    let mut nfree = 0usize;
    for (i, b) in bodies.iter().enumerate() {
        if b.fixed {
            continue;
        }
        for d in 0..6 {
            free_map[i * 6 + d] = nfree as i32;
            nfree += 1;
        }
    }
    let mut k_mat = vec![vec![0.0f64; nfree]; nfree];
    let mut f_vec = vec![0.0f64; nfree];

    // 相对位移 Δu = (u_b + θ_b×r_b) − (u_a + θ_a×r_a) = B_b·q_b + (−B_a)·q_a
    // (θ×r)_d = θ_{d1} r_{d2} − θ_{d2} r_{d1}
    let kinematic_rows = |r: [f64; 3]| -> [[f64; 6]; 3] {
        let mut m = [[0.0f64; 6]; 3];
        for d in 0..3 {
            m[d][d] = 1.0;
        }
        m[0][4] = r[2];
        m[0][5] = -r[1];
        m[1][3] = -r[2];
        m[1][5] = r[0];
        m[2][3] = r[1];
        m[2][4] = -r[0];
        m
    };
    let mut fixed_forces: Vec<(usize, [f64; 3], [f64; 3])> = Vec::new(); // (body, force, moment)

    for j in &links {
        let ra = sub3(j.anchor, bodies[j.a].center);
        let rb = sub3(j.anchor, bodies[j.b].center);
        let ba = kinematic_rows(ra);
        let bb = kinematic_rows(rb);
        // 3x3 世界坐标刚度矩阵：显式 xyz 或（轴向 k_ax + 两垂向 k_sh）
        let mut s = [[0.0f64; 3]; 3];
        if let Some(v) = j.stiffness_xyz {
            for d in 0..3 {
                s[d][d] = v[d];
            }
        } else {
            let t = j.tau;
            let mut perp1 = cross3(t, [0.0, 0.0, 1.0]);
            if dot3(perp1, perp1) < 1e-9 {
                perp1 = cross3(t, [0.0, 1.0, 0.0]);
            }
            let p1 = norm3(perp1);
            let p2 = cross3(t, p1);
            for a in 0..3 {
                for b in 0..3 {
                    s[a][b] = j.k_ax * t[a] * t[b]
                        + j.k_sh * (p1[a] * p1[b] + p2[a] * p2[b]);
                }
            }
        }
        // 平动刚度装配：K = R^T S R，rows: Δu 对 q_a 系数 = −B_a，对 q_b = B_b
        let mut rows_a = [[0.0f64; 6]; 3];
        let mut rows_b = [[0.0f64; 6]; 3];
        for d in 0..3 {
            for c in 0..6 {
                rows_a[d][c] = -ba[d][c];
                rows_b[d][c] = bb[d][c];
            }
        }
        let pair = [(j.a, rows_a), (j.b, rows_b)];
        for (bi, ri) in pair.iter() {
            for (bj, rj) in pair.iter() {
                for x in 0..6 {
                    let fx = free_map[*bi * 6 + x];
                    if fx < 0 {
                        continue;
                    }
                    for y in 0..6 {
                        let fy = free_map[*bj * 6 + y];
                        if fy < 0 {
                            continue;
                        }
                        let mut val = 0.0;
                        for d in 0..3 {
                            for e in 0..3 {
                                val += ri[d][x] * s[d][e] * rj[e][y];
                            }
                        }
                        k_mat[fx as usize][fy as usize] += val;
                    }
                }
            }
        }
        // 转动刚度：相对转角 θ_b − θ_a
        for d in 0..3 {
            let fa = free_map[j.a * 6 + 3 + d];
            let fb = free_map[j.b * 6 + 3 + d];
            if fb >= 0 {
                k_mat[fb as usize][fb as usize] += j.k_rot;
            }
            if fa >= 0 {
                k_mat[fa as usize][fa as usize] += j.k_rot;
            }
            if fa >= 0 && fb >= 0 {
                k_mat[fa as usize][fb as usize] -= j.k_rot;
                k_mat[fb as usize][fa as usize] -= j.k_rot;
            }
        }

        // 初始内力（预紧压缩 + 热失配/过盈初始应变）→ 等效节点力
        // 规定 +tau 从 A 指向 B；预紧 P：作用在 B 上 −P·tau，A 上 +P·tau
        // 热失配/过盈 δ（mm，沿 tau 膨胀为正）：B 上 +k_ax·δ·tau，A 上 −
        let strain_mm = j.thermal_mismatch_mm + j.interference_mm * 0.5;
        let f_ax = j.k_ax * strain_mm;
        let on_b = add3(scale3(j.tau, -j.preload_n), scale3(j.tau, f_ax));
        let fa = j.a;
        let fb = j.b;
        let ma = cross3(sub3(j.anchor, bodies[fa].center), scale3(on_b, -1.0));
        let mb = cross3(sub3(j.anchor, bodies[fb].center), on_b);
        fixed_forces.push((fb, on_b, mb));
        fixed_forces.push((fa, scale3(on_b, -1.0), ma));
    }
    // 载荷：外载 + 重力
    let mut ext_forces: Vec<(usize, [f64; 3], [f64; 3])> = fixed_forces;
    let g_dir = arr3(loadcase, "gravity", [0.0, 0.0, 0.0]); // 单位 g 向量
    if dot3(g_dir, g_dir) > 1e-12 {
        for (i, b) in bodies.iter().enumerate() {
            let f = scale3(g_dir, b.mass_kg * G0);
            ext_forces.push((i, f, [0.0, 0.0, 0.0]));
        }
    }
    if let Some(list) = loadcase.get("forces").and_then(|x| x.as_arr()) {
        for fe in list {
            let pid = gs(fe, "part_id").unwrap_or("");
            let Some(i) = bodies.iter().position(|b| b.id == pid) else {
                continue;
            };
            let f = arr3(fe, "force_n", [0.0, 0.0, 0.0]);
            let m = arr3(fe, "moment_nmm", [0.0, 0.0, 0.0]);
            let point = fe
                .get("point_mm")
                .map(|_| arr3(fe, "point_mm", [0.0, 0.0, 0.0]));
            let mut mm = m;
            if let Some(p) = point {
                // 以零件中心为参考的力臂
                let r = sub3(p, bodies[i].center);
                mm = add3(mm, cross3(r, f));
            }
            ext_forces.push((i, f, mm));
        }
    }
    for (i, f, m) in &ext_forces {
        for d in 0..3 {
            let fd = free_map[*i * 6 + d];
            if fd >= 0 {
                f_vec[fd as usize] += f[d];
            }
            let fm = free_map[*i * 6 + 3 + d];
            if fm >= 0 {
                f_vec[fm as usize] += m[d];
            }
        }
    }

    let u = solve_dense(k_mat, f_vec);
    let disp = |i: usize| -> [f64; 6] {
        let mut out = [0.0f64; 6];
        for d in 0..6 {
            let idx = free_map[i * 6 + d];
            if idx >= 0 {
                out[d] = u[idx as usize];
            }
        }
        out
    };

    // 逐 joint 反力
    let mut joint_out: Vec<Json> = Vec::new();
    let mut per_part_f: Vec<[f64; 3]> = vec![[0.0; 3]; nb];
    let mut per_part_m: Vec<[f64; 3]> = vec![[0.0; 3]; nb];
    let mut violations: Vec<Json> = Vec::new();
    let mut criteria: Vec<Json> = Vec::new();
    let mut advice: Vec<Json> = Vec::new();
    let mut worst_bolt_util = 0.0f64;
    let mut worst_slip = 999.0f64;
    let mut worst_contact = 0.0f64;

    let push_crit = |criteria: &mut Vec<Json>, key: &str, name: &str, value: f64, unit: &str,
                     pass: bool, limit: f64, op: &str, note: String| {
        let mut o = Json::obj();
        o.set("key", Json::Str(key.into()));
        o.set("name", Json::Str(name.into()));
        o.set("value", Json::Num(rnd(value)));
        o.set("unit", Json::Str(unit.into()));
        o.set("pass", Json::Bool(pass));
        o.set("op", Json::Str(op.into()));
        o.set("limit", Json::Num(rnd(limit)));
        o.set("note", Json::Str(note));
        criteria.push(o);
    };

    for j in &links {
        let da = disp(j.a);
        let db = disp(j.b);
        let ra = sub3(j.anchor, bodies[j.a].center);
        let rb = sub3(j.anchor, bodies[j.b].center);
        let theta_a = [da[3], da[4], da[5]];
        let theta_b = [db[3], db[4], db[5]];
        let u_a_anchor = add3([da[0], da[1], da[2]], cross3(theta_a, ra));
        let u_b_anchor = add3([db[0], db[1], db[2]], cross3(theta_b, rb));
        let rel = sub3(u_b_anchor, u_a_anchor);
        // 弹簧/接触反力（作用在 B 上）：Δu 为负（B 压向 A）时沿 +tau 推 B → 压缩为正
        let rel_ax = dot3(rel, j.tau);
        let rel_par = scale3(j.tau, rel_ax);
        let rel_perp = sub3(rel, rel_par);
        let spring_on_b = add3(scale3(rel_par, -j.k_ax), scale3(rel_perp, -j.k_sh));
        let strain_mm = j.thermal_mismatch_mm + j.interference_mm * 0.5;
        let f0_on_b = add3(scale3(j.tau, -j.preload_n), scale3(j.tau, j.k_ax * strain_mm));
        // 接触/弹簧对 B 的法向反力（压缩时为正）：零外载、仅预紧时 spring_on_b = +P·tau
        let contact_on_b = spring_on_b;
        let normal = dot3(contact_on_b, j.tau);
        // 界面合力（含预紧内力；无外载时自平衡 ≈ 0）
        let react_on_b = add3(contact_on_b, f0_on_b);
        let react_on_a = scale3(react_on_b, -1.0);
        // 接头剪力 = 接触反力的垂向分量
        let shear_vec = sub3(contact_on_b, scale3(j.tau, dot3(contact_on_b, j.tau)));
        let shear_mag = dot3(shear_vec, shear_vec).sqrt();
        let friction_cap = j.mu * normal.max(0.0);
        let slip_margin = if shear_mag > 1e-6 {
            friction_cap / shear_mag
        } else {
            999.0
        };
        let contact_p = normal.max(0.0) / j.contact_area_mm2;
        let reaction_mag = dot3(react_on_b, react_on_b).sqrt();

        // 累加到 per-part 界面力/力矩
        per_part_f[j.b] = add3(per_part_f[j.b], react_on_b);
        per_part_m[j.b] = add3(per_part_m[j.b], cross3(rb, react_on_b));
        per_part_f[j.a] = add3(per_part_f[j.a], react_on_a);
        per_part_m[j.a] = add3(per_part_m[j.a], cross3(ra, react_on_a));

        let is_bolt = matches!(j.jtype.as_str(), "screw" | "bolt" | "pin" | "press_fit" | "interference");
        let mut jr = Json::obj();
        jr.set("joint_id", Json::Str(j.id.clone()));
        jr.set("type", Json::Str(j.jtype.clone()));
        jr.set("parts", Json::Arr(vec![
            Json::Str(bodies[j.a].id.clone()),
            Json::Str(bodies[j.b].id.clone()),
        ]));
        jr.set("reaction_n", Json::Num(rnd(reaction_mag)));
        jr.set("reaction_vector_n", arr3_json(contact_on_b));
        jr.set("initial_force_vector_n", arr3_json(f0_on_b));
        jr.set("normal_clamp_n", Json::Num(rnd(normal)));
        jr.set("shear_n", Json::Num(rnd(shear_mag)));
        jr.set("preload_n", Json::Num(rnd(j.preload_n)));
        jr.set("thermal_mismatch_mm", Json::Num(rnd(j.thermal_mismatch_mm)));
        jr.set("interference_mm", Json::Num(rnd(j.interference_mm)));
        jr.set("contact_pressure_mpa", Json::Num(rnd(contact_p)));
        jr.set("contact_area_mm2", Json::Num(rnd(j.contact_area_mm2)));
        jr.set("slip_margin", Json::Num(rnd(slip_margin.min(999.0))));
        jr.set("friction_capacity_n", Json::Num(rnd(friction_cap)));
        jr.set("relative_deflection_mm", Json::Num(rnd(rel_ax)));
        jr.set("separation", Json::Bool(normal <= 1e-6));

        // 判据：预紧应力
        if matches!(j.jtype.as_str(), "screw" | "bolt") {
            let at = tensile_area(j.screw_d_mm.max(1.0));
            // 螺栓拉力取「预紧力」与「接触法向力」中的较大者（预紧主导；分离工况法向掉零）
            let bolt_tension = j.preload_n.max(normal.max(0.0));
            let sigma_b = bolt_tension / at;
            let sy = grade_yield_mpa(j.bolt_grade);
            let allowable = 0.8 * sy;
            let util = sigma_b / allowable.max(1e-9);
            worst_bolt_util = worst_bolt_util.max(util);
            jr.set("bolt_stress_mpa", Json::Num(rnd(sigma_b)));
            jr.set("bolt_allowable_mpa", Json::Num(rnd(allowable)));
            jr.set("bolt_grade", Json::Num(j.bolt_grade));
            jr.set("bolt_utilization", Json::Num(rnd(util)));
            let pass_b = util <= 1.0 + 1e-9;
            push_crit(
                &mut criteria,
                &format!("bolt_preload.{}", j.id),
                &format!("{} 螺栓预紧应力（≤0.8σy）", j.id),
                sigma_b,
                "MPa",
                pass_b,
                allowable,
                "<=",
                format!(
                    "M{:.1} {} 级，At {:.2} mm²，σb {:.1} MPa；许用 0.8×{:.0}={:.0} MPa；预紧 {:.0} N",
                    j.screw_d_mm, j.bolt_grade, at, sigma_b, sy, allowable, j.preload_n
                ),
            );
            if !pass_b {
                let f_max = allowable * at;
                let t_ratio = if j.preload_n > 0.0 {
                    (f_max / j.preload_n).max(0.0)
                } else {
                    0.0
                };
                let mut v = Json::obj();
                v.set("key", Json::Str(format!("bolt_preload.{}", j.id)));
                v.set("actual", Json::Num(rnd(sigma_b)));
                v.set("limit", Json::Num(rnd(allowable)));
                violations.push(v);
                let mut a = Json::obj();
                a.set("key", Json::Str(format!("bolt_preload.{}", j.id)));
                a.set("what", Json::Str(format!(
                    "{} 预紧超限：螺栓应力 {:.0} MPa > 许用 {:.0} MPa（利用率 {:.2}）",
                    j.id, sigma_b, allowable, util
                )));
                let t_txt = if j.torque_nm > 0.0 {
                    format!("，约 {:.2} N·m", j.torque_nm * t_ratio)
                } else {
                    String::new()
                };
                a.set("action", Json::Str(format!(
                    "把预紧力降到 ≤ {:.0} N{}；或换 10.9 级 / 加大一档规格后复算",
                    f_max, t_txt
                )));
                advice.push(a);
            }
            // 分离判据
            let pass_sep = normal > 1e-3 * j.preload_n.max(1.0) && normal > 0.0;
            push_crit(
                &mut criteria,
                &format!("joint_separation.{}", j.id),
                &format!("{} 残余夹紧（不分离）", j.id),
                normal,
                "N",
                pass_sep,
                0.0,
                ">",
                format!("工作载荷下残余夹紧力 {:.0} N（预紧 {:.0} N，滑移剪力 {:.0} N）", normal, j.preload_n, shear_mag),
            );
            if !pass_sep {
                let mut v = Json::obj();
                v.set("key", Json::Str(format!("joint_separation.{}", j.id)));
                v.set("actual", Json::Num(rnd(normal)));
                v.set("limit", Json::Num(0.0));
                violations.push(v);
                let mut a = Json::obj();
                a.set("key", Json::Str(format!("joint_separation.{}", j.id)));
                a.set("what", Json::Str(format!("{} 接头出现分离：残余夹紧力 {:.0} N ≤ 0", j.id, normal)));
                a.set("action", Json::Str("提高预紧力（在螺栓许用内）或增大螺栓规格/减少外载偏心".into()));
                advice.push(a);
            }
            // 接触压应力
            let softer = bodies[j.a].strength_mpa.min(bodies[j.b].strength_mpa);
            let allow_p = 0.8 * softer;
            worst_contact = worst_contact.max(contact_p / allow_p.max(1e-9));
            let pass_p = contact_p <= allow_p + 1e-9;
            jr.set("contact_allowable_mpa", Json::Num(rnd(allow_p)));
            if !pass_p {
                let mut v = Json::obj();
                v.set("key", Json::Str(format!("contact_pressure.{}", j.id)));
                v.set("actual", Json::Num(rnd(contact_p)));
                v.set("limit", Json::Num(rnd(allow_p)));
                violations.push(v);
                let mut a = Json::obj();
                a.set("key", Json::Str(format!("contact_pressure.{}", j.id)));
                a.set("what", Json::Str(format!(
                    "{} 接触压力 {:.1} MPa > 许用 {:.1} MPa（压溃/压痕风险）",
                    j.id, contact_p, allow_p
                )));
                a.set("action", Json::Str("加大垫圈/接触面积、降预紧或换更高强度被连接件".into()));
                advice.push(a);
            }
            // 滑移裕度
            worst_slip = worst_slip.min(slip_margin);
            let pass_slip = slip_margin >= 1.5 - 1e-9;
            push_crit(
                &mut criteria,
                &format!("slip_margin.{}", j.id),
                &format!("{} 摩擦滑移裕度（≥1.5）", j.id),
                slip_margin.min(999.0),
                "×",
                pass_slip,
                1.5,
                ">=",
                format!(
                    "摩擦 μ={:.2}，法向 {:.0} N → 抗滑 {:.0} N；剪力 {:.0} N",
                    j.mu, normal, friction_cap, shear_mag
                ),
            );
            if !pass_slip {
                let mut v = Json::obj();
                v.set("key", Json::Str(format!("slip_margin.{}", j.id)));
                v.set("actual", Json::Num(rnd(slip_margin)));
                v.set("limit", Json::Num(1.5));
                violations.push(v);
                let mut a = Json::obj();
                a.set("key", Json::Str(format!("slip_margin.{}", j.id)));
                a.set("what", Json::Str(format!(
                    "{} 滑移裕度 {:.2} < 1.5（抗滑 {:.0} N / 剪力 {:.0} N）",
                    j.id, slip_margin, friction_cap, shear_mag
                )));
                a.set("action", Json::Str("加防松/定位销（销抗剪）或提高预紧/摩擦系数，必要时增加螺栓数量".into()));
                advice.push(a);
            }
        }
        let _ = is_bolt;
        joint_out.push(jr);
    }

    // 热应力判据（全局 ΔT）
    let dt_k = lab::arg(overrides, "temperature_delta_k")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let mut max_thermal_stress = 0.0f64;
    if dt_k.abs() > 1e-9 {
        for b in &bodies {
            let th = thermal_stress_analytic(b.e_mpa, cte(&b.material), dt_k, b.nu);
            let allow = b.strength_mpa / 1.5;
            max_thermal_stress = max_thermal_stress.max(th.stress_mpa);
            let pass_t = th.stress_mpa <= allow + 1e-9;
            push_crit(
                &mut criteria,
                &format!("thermal_stress.{}", b.id),
                &format!("{} 热应力（完全约束）", b.id),
                th.stress_mpa,
                "MPa",
                pass_t,
                allow,
                "<=",
                format!(
                    "{} ΔT {:.0} K，α {:.1}e-6/K，E {:.0} MPa → σ=EαΔT/(1−ν)={:.1} MPa，许用 {} MPa",
                    b.material, dt_k, cte(&b.material) * 1e6, b.e_mpa, th.stress_mpa, allow
                ),
            );
            if !pass_t {
                let mut v = Json::obj();
                v.set("key", Json::Str(format!("thermal_stress.{}", b.id)));
                v.set("actual", Json::Num(rnd(th.stress_mpa)));
                v.set("limit", Json::Num(rnd(allow)));
                violations.push(v);
                let mut a = Json::obj();
                a.set("key", Json::Str(format!("thermal_stress.{}", b.id)));
                a.set("what", Json::Str(format!(
                    "{} 热应力 {:.0} MPa 超许用 {:.0} MPa（ΔT {:.0} K）",
                    b.id, th.stress_mpa, allow, dt_k
                )));
                a.set("action", Json::Str("加柔性补偿/滑动支承释放约束，降低 ΔT 或选低 α/高强度材料".into()));
                advice.push(a);
            }
        }
    }

    // 逐 part 输出
    let mut part_out: Vec<Json> = Vec::new();
    for (i, b) in bodies.iter().enumerate() {
        let disp_i = disp(i);
        let mut po = Json::obj();
        po.set("part_id", Json::Str(b.id.clone()));
        po.set("name", Json::Str(b.name.clone()));
        po.set("material", Json::Str(b.material.clone()));
        po.set("fixed", Json::Bool(b.fixed));
        po.set("mass_kg", Json::Num(rnd(b.mass_kg)));
        po.set("displacement_mm", arr3_json([disp_i[0], disp_i[1], disp_i[2]]));
        po.set(
            "rotation_mrad",
            arr3_json([disp_i[3] * 1000.0, disp_i[4] * 1000.0, disp_i[5] * 1000.0]),
        );
        po.set("interface_force_n", arr3_json(per_part_f[i]));
        let fmag = dot3(per_part_f[i], per_part_f[i]).sqrt();
        po.set("interface_force_mag_n", Json::Num(rnd(fmag)));
        po.set("interface_moment_nmm", arr3_json(per_part_m[i]));
        let mmag = dot3(per_part_m[i], per_part_m[i]).sqrt();
        po.set("interface_moment_mag_nmm", Json::Num(rnd(mmag)));
        part_out.push(po);
    }

    let pass = violations.is_empty();
    let mut summary = Json::obj();
    summary.set("parts", Json::Num(nb as f64));
    summary.set("joints", Json::Num(links.len() as f64));
    summary.set("criteria", Json::Num(criteria.len() as f64));
    summary.set("violations", Json::Num(violations.len() as f64));
    summary.set(
        "max_bolt_utilization",
        Json::Num(rnd(if worst_bolt_util == 0.0 { 0.0 } else { worst_bolt_util })),
    );
    summary.set(
        "min_slip_margin",
        Json::Num(rnd(if worst_slip >= 999.0 { 999.0 } else { worst_slip })),
    );
    summary.set("max_contact_ratio", Json::Num(rnd(worst_contact)));
    summary.set("max_thermal_stress_mpa", Json::Num(rnd(max_thermal_stress)));
    let max_disp = bodies
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let d = disp(i);
            (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
        })
        .fold(0.0f64, f64::max);
    summary.set("max_displacement_mm", Json::Num(rnd(max_disp)));

    let conclusion = if pass {
        format!(
            "装配静力通过：{} 件 / {} 接头，预紧利用率 {:.2}，最小滑移裕度 {:.2}，最大位移 {:.4} mm",
            nb,
            links.len(),
            summary.get("max_bolt_utilization").and_then(|x| x.as_f64()).unwrap_or(0.0),
            summary.get("min_slip_margin").and_then(|x| x.as_f64()).unwrap_or(0.0),
            max_disp
        )
    } else {
        format!(
            "装配静力有 {} 项超限：{}",
            violations.len(),
            advice
                .iter()
                .filter_map(|a| a.get("what").and_then(|x| x.as_str()))
                .collect::<Vec<_>>()
                .join("；")
        )
    };
    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng.assembly.static@1".into()));
    out.set("solver", Json::Str(SOLVER.into()));
    out.set("pass", Json::Bool(pass));
    out.set("summary", summary);
    out.set("parts", Json::Arr(part_out));
    out.set("joints", Json::Arr(joint_out));
    out.set("criteria", Json::Arr(criteria));
    out.set("violations", Json::Arr(violations));
    out.set("advice", Json::Arr(advice));
    out.set("conclusion", Json::Str(conclusion));
    out
}

/* ============================ 返工（预紧/材料/规格） ============================ */

/// 装配返工：只在「预紧 / 螺栓等级 / 规格 / 接触面积」这类结构与连接参数里找解，
/// 不改 loadcase 的固定工况参数（载荷、温差、重力）。
pub fn rework_assembly(graph: &Json, loadcase: &Json, overrides: &HashMap<String, String>) -> Json {
    let mut attempts: Vec<Json> = Vec::new();
    let mut best = solve_multibody(graph, loadcase, overrides);
    let mut best_ov = overrides.clone();
    let mut found = best.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
    for (round, label, patch) in [
        (1usize, "降预紧至许用（0.8σy 对应预紧力的 0.95）", "clamp_preload"),
        (2, "升螺栓等级到 10.9", "grade_10_9"),
        (3, "加大一档螺栓直径", "d_up"),
    ] {
        if found {
            break;
        }
        let mut ov = best_ov.clone();
        let mut g2 = graph.clone();
        match patch {
            "clamp_preload" => {
                // 若有螺栓预紧超限：按最小允许比值回算预紧
                let util = best
                    .get("summary")
                    .and_then(|s| s.get("max_bolt_utilization"))
                    .and_then(|x| x.as_f64())
                    .unwrap_or(1.0);
                if util > 1.0 {
                    let cur: f64 = ov
                        .get("preload_n")
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or_else(|| {
                            graph
                                .get("joints")
                                .and_then(|x| x.as_arr())
                                .and_then(|a| a.first())
                                .map(|j| gn(j, "preload_n", 0.0))
                                .unwrap_or(0.0)
                        });
                    let new_p = (cur / util * 0.95).floor();
                    if new_p > 0.0 {
                        ov.insert("preload_n".into(), format!("{:.0}", new_p));
                    }
                }
            }
            "grade_10_9" => {
                ov.insert("bolt_grade".into(), "10.9".into());
            }
            "d_up" => {
                // 通过修改图中 screw_d_mm 与 thread 模拟加大一档（M3→M4）
                if let Some(joints) = obj_arr_mut(&mut g2, "joints") {
                    for j in joints.iter_mut() {
                        if let Some(Json::Str(t)) = j.get("thread").cloned() {
                            let next = match t.as_str() {
                                "M2" => "M2.5",
                                "M2.5" => "M3",
                                "M3" => "M4",
                                "M4" => "M5",
                                "M5" => "M6",
                                _ => t.as_str(),
                            };
                            j.set("thread", Json::Str(next.into()));
                            if let Some(d) = j.get("screw_d_mm").and_then(|x| x.as_f64()) {
                                j.set("screw_d_mm", Json::Num(d + 1.0));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        let r = solve_multibody(&g2, loadcase, &ov);
        let ok = r.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
        let mut rec = Json::obj();
        rec.set("round", Json::Num(round as f64));
        rec.set("action", Json::Str(label.into()));
        rec.set("pass", Json::Bool(ok));
        rec.set(
            "conclusion",
            Json::Str(r.get("conclusion").and_then(|x| x.as_str()).unwrap_or("").to_string()),
        );
        attempts.push(rec);
        if ok || (best.get("pass").and_then(|x| x.as_bool()) != Some(true) && ok) {
            best = r;
            best_ov = ov;
            found = ok;
            if ok {
                break;
            }
        }
    }
    let mut out = Json::obj();
    out.set("pass", Json::Bool(found));
    out.set("attempts", Json::Arr(attempts));
    out.set("final", best);
    out.set("overrides", Json::Str(best_ov.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join(",")));
    out
}

/* ============================ 文件入口 / 工具 ============================ */

fn read_json(p: &Path) -> Option<Json> {
    let txt = fs::read_to_string(p).ok()?;
    json::parse(txt.trim_start_matches('\u{feff}')).ok()
}

pub fn locate_graph(root: &Path, asset: &str) -> Result<std::path::PathBuf, ToolError> {
    let dir = lab::asset_dir(root, asset)?;
    for cand in [
        dir.join("assembly").join("graph.json"),
        dir.join("model.graph.json"),
    ] {
        if cand.is_file() {
            return Ok(cand);
        }
    }
    Err(lab::err(
        "missing",
        "没有 assembly/graph.json 或 model.graph.json：先运行 PC-13 生成连接特征与装配图",
    ))
}

/// `lab.assembly`：多刚体装配静力 + 预紧/过盈/热内应力，写 `lab/assembly.json`。
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| lab::err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let dir = lab::asset_dir(root, &asset)?;
    let graph_path = if let Some(g) = lab::arg(args, "graph") {
        let p = Path::new(g);
        if p.is_absolute() {
            p.to_path_buf()
        } else if dir.join(g).is_file() {
            dir.join(g)
        } else {
            p.to_path_buf()
        }
    } else {
        locate_graph(root, &asset)?
    };
    let graph = read_json(&graph_path)
        .ok_or_else(|| lab::err("json", format!("读装配图失败 {}", graph_path.display())))?;

    let loadcase = if let Some(lc) = lab::arg(args, "loadcase") {
        let p = Path::new(lc);
        let p = if p.is_absolute() { p.to_path_buf() } else if dir.join(lc).is_file() { dir.join(lc) } else { p.to_path_buf() };
        read_json(&p).unwrap_or_else(Json::obj)
    } else {
        read_json(&dir.join("assembly").join("loadcase.json")).unwrap_or_else(Json::obj)
    };

    let mut overrides: HashMap<String, String> = HashMap::new();
    for k in ["preload_n", "bolt_grade", "temperature_delta_k"] {
        if let Some(v) = lab::arg(args, k) {
            overrides.insert(k.to_string(), v.to_string());
        }
    }
    let do_rework = lab::bool_arg(args, "rework");
    let res = if do_rework {
        let rw = rework_assembly(&graph, &loadcase, &overrides);
        // 返工成功就用返工的最终结果；否则保留首轮结果并附 rework 记录
        let ok = rw.get("pass").and_then(|x| x.as_bool()).unwrap_or(false);
        let mut out = if ok {
            rw.get("final").cloned().unwrap_or_else(|| solve_multibody(&graph, &loadcase, &overrides))
        } else {
            solve_multibody(&graph, &loadcase, &overrides)
        };
        out.set("rework", rw);
        out
    } else {
        solve_multibody(&graph, &loadcase, &overrides)
    };

    let mut final_out = res;
    final_out.set("asset", Json::Str(asset.clone()));
    final_out.set("graph", Json::Str(graph_path.display().to_string()));
    let ldir = lab::lab_dir(root, &asset)?;
    fs::write(ldir.join("assembly.json"), final_out.to_pretty())
        .map_err(|e| lab::err("io", format!("写 lab/assembly.json 失败: {}", e)))?;
    final_out.set(
        "file",
        Json::Str(format!("deliverables/{}/lab/assembly.json", asset)),
    );
    Ok(final_out)
}

/* ============================ 单测 ============================ */

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, rel: f64) -> bool {
        (a - b).abs() <= rel * b.abs().max(1e-9)
    }

    #[test]
    fn bolt_preload_matches_hand_calc() {
        // M8 8.8：d=8、At=36.6 mm²、Eb=200 GPa、Lb=40 mm；铝件 Ec=70 GPa、Ac=200 mm²、Lc=30 mm
        // 手算：kb=183000 N/mm（? 200000*36.6/40=183000），kc=70000*200/30=466666.7，
        //       C=0.2816，F0=15000、Fe=8000 → Fb=17253 N、Fc=9253 N、σb=471.4 MPa
        let r = bolt_preload_analytic(
            8.0, 36.6, 200_000.0, 40.0, 70_000.0, 200.0, 30.0, 15_000.0, 8_000.0, 0.15, 5_000.0, 1.0, 640.0,
        );
        let kb = 200_000.0 * 36.6 / 40.0;
        let kc = 70_000.0 * 200.0 / 30.0;
        let c = kb / (kb + kc);
        let fb = 15_000.0 + c * 8_000.0;
        let fc = 15_000.0 - (1.0 - c) * 8_000.0;
        assert!(close(r.kb_n_mm, kb, 1e-6));
        assert!(close(r.kc_n_mm, kc, 1e-6));
        assert!(close(r.joint_constant_c, c, 1e-6));
        assert!(close(r.bolt_load_n, fb, 1e-6), "Fb {} vs {}", r.bolt_load_n, fb);
        assert!(close(r.clamp_load_n, fc, 1e-6));
        assert!(close(r.bolt_stress_mpa, fb / 36.6, 1e-6));
        // 应力 471 MPa / 许用 512 MPa（0.8×640）→ 合格
        assert!(r.pass_preload);
        assert!(r.pass_separation);
        // 滑移：μ·Fc / 5000 N
        let m = 0.15 * fc / 5_000.0;
        assert!(close(r.slip_margin, m, 1e-6));
    }

    #[test]
    fn lame_interference_matches_hand_calc() {
        // 实心钢轴 b=10 嵌入钢轮毂 c=25，E=200 GPa、ν=0.3、直径过盈 δ=0.03 mm、L=25、μ=0.15
        // 手算：δr=0.015；denom = b/E[(1−ν)+((c²+b²)/(c²−b²)+ν)]
        //   = 10/200000*(0.7+1.380952+0.3)=1.190476e-4 → p=126.0 MPa
        let r = lame_interference_analytic(
            0.0, 10.0, 25.0, 200_000.0, 0.3, 200_000.0, 0.3, 0.03, 25.0, 0.15, 0.0,
        );
        let b = 10.0f64;
        let c = 25.0f64;
        let denom = b / 200_000.0 * ((1.0 - 0.3) + (c * c + b * b) / (c * c - b * b) + 0.3);
        let p = 0.015 / denom;
        assert!(close(r.contact_pressure_mpa, p, 1e-6), "p {} vs {}", r.contact_pressure_mpa, p);
        let hoop = p * (c * c + b * b) / (c * c - b * b);
        assert!(close(r.hub_hoop_mpa, hoop, 1e-6));
        let vm = (hoop * hoop + p * p + hoop * p).sqrt();
        assert!(close(r.hub_vm_mpa, vm, 1e-6));
        assert!(close(r.shaft_vm_mpa, p, 1e-6));
        let t_cap = 2.0 * std::f64::consts::PI * b * b * 25.0 * 0.15 * p;
        assert!(close(r.torque_capacity_nmm, t_cap, 1e-6));
        // 与「手算 126 MPa」同量级（误差 < 5%）
        assert!((r.contact_pressure_mpa - 126.0).abs() / 126.0 < 0.05);
    }

    #[test]
    fn thermal_stress_matches_hand_calc() {
        // 铝 6061：E=69 GPa、α=23.6e-6、ν=0.33、ΔT=80 K
        // σ = 69000*23.6e-6*80/(1-0.33) = 194.46 MPa
        let r = thermal_stress_analytic(69_000.0, 23.6e-6, 80.0, 0.33);
        let hand = 69_000.0 * 23.6e-6 * 80.0 / (1.0 - 0.33);
        assert!(close(r.stress_mpa, hand, 1e-6));
        assert!((r.stress_mpa - 194.46).abs() < 0.5);
        // 双材料串联：铝 30 mm + 钢 30 mm，各 100 mm²、ΔT 60 K
        let f = thermal_mismatch_force(
            23.6e-6, 30.0, 69_000.0, 100.0, 17.3e-6, 30.0, 193_000.0, 100.0, 60.0,
        );
        let free = (23.6e-6 * 30.0 + 17.3e-6 * 30.0) * 60.0;
        let comp = 30.0 / (69_000.0 * 100.0) + 30.0 / (193_000.0 * 100.0);
        assert!(close(f, free / comp, 1e-6));
    }

    fn two_plate_graph(preload_n: f64) -> Json {
        let txt = format!(
            r#"{{
              "asset":"two-plates",
              "parts":[
                {{"part_id":"plate_bottom","name":"底板","kind":"plate","material":"aluminum6061","fixed":true,"placement_mm":[0,0,0],"bbox_local_mm":{{"min":[0,0,0],"max":[100,60,4]}},"features":["F-bot-1"]}},
                {{"part_id":"plate_top","name":"上板","kind":"plate","material":"aluminum6061","placement_mm":[0,0,4],"bbox_local_mm":{{"min":[0,0,0],"max":[100,60,4]}},"features":["F-top-1"]}}
              ],
              "joints":[
                {{"joint_id":"J1","type":"screw","parts":["plate_bottom","plate_top"],"feature_refs":["F-bot-1","F-top-1"],"thread":"M3","screw_d_mm":3.0,"preload_n":{},"tool":"hex_key_2.5","torque_nm":1.2,"direction":[0,0,1],"tolerance":{{"coaxiality_mm":0.05}}}}
              ],
              "features":[
                {{"feature_id":"F-bot-1","part":"plate_bottom","type":"through_hole","center_mm":[50,30,2],"d_mm":3.4}},
                {{"feature_id":"F-top-1","part":"plate_top","type":"through_hole","center_mm":[50,30,2],"d_mm":3.4}}
              ]
            }}"#,
            preload_n
        );
        json::parse(&txt).unwrap()
    }

    #[test]
    fn two_part_assembly_outputs_per_part_and_per_joint() {
        let g = two_plate_graph(1800.0);
        let lc = json::parse(r#"{"gravity":[0,0,-1],"forces":[{"part_id":"plate_top","force_n":[0,0,300]}]}"#).unwrap();
        let ov = HashMap::new();
        let r = solve_multibody(&g, &lc, &ov);
        let parts = r.get("parts").and_then(|x| x.as_arr()).unwrap();
        let joints = r.get("joints").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(joints.len(), 1);
        for p in parts {
            for k in ["interface_force_n", "interface_moment_nmm", "displacement_mm", "rotation_mrad", "mass_kg"] {
                assert!(p.get(k).is_some(), "per-part 缺字段 {}", k);
            }
        }
        let j = &joints[0];
        for k in ["reaction_n", "preload_n", "contact_pressure_mpa", "slip_margin", "normal_clamp_n"] {
            assert!(j.get(k).is_some(), "per-joint 缺字段 {}", k);
        }
        // 预紧 1800 N 时：反力应量级合理（>0），残余夹紧 >0
        let normal = j.get("normal_clamp_n").and_then(|x| x.as_f64()).unwrap();
        assert!(normal > 1500.0, "残余夹紧 {} 应接近预紧 1800 N", normal);
        assert!(r.get("pass").and_then(|x| x.as_bool()).unwrap_or(false), "{}", r.to_compact());
    }

    #[test]
    fn excessive_preload_fails_with_advice() {
        // M3 8.8：At≈5.1 mm²，许用 512 MPa → 许用预紧 ~2610 N；给 6000 N 必超限
        let g = two_plate_graph(6000.0);
        let lc = Json::obj();
        let ov = HashMap::new();
        let r = solve_multibody(&g, &lc, &ov);
        assert!(!r.get("pass").and_then(|x| x.as_bool()).unwrap_or(true));
        let advice = r.get("advice").and_then(|x| x.as_arr()).unwrap();
        assert!(!advice.is_empty());
        let txt = advice
            .iter()
            .filter_map(|a| a.get("action").and_then(|x| x.as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(txt.contains("预紧力降到"), "改法建议应给可执行数值: {}", txt);
        let violations = r.get("violations").and_then(|x| x.as_arr()).unwrap();
        assert!(violations.iter().any(|v| v.get("key").and_then(|x| x.as_str()).unwrap_or("").starts_with("bolt_preload")));
    }

    #[test]
    fn rework_lowers_preload_into_allowable() {
        let g = two_plate_graph(6000.0);
        let lc = Json::obj();
        let mut ov = HashMap::new();
        ov.insert("preload_n".into(), "6000".into());
        let rw = rework_assembly(&g, &lc, &ov);
        assert!(rw.get("pass").and_then(|x| x.as_bool()).unwrap_or(false), "返工应把预紧降到许用内");
        assert!(!rw.get("attempts").and_then(|x| x.as_arr()).unwrap().is_empty());
    }

    #[test]
    fn thermal_mismatch_generates_internal_force() {
        let mut g = two_plate_graph(0.0);
        // 给 joint 接触长度 20 mm、铝-钢双材料做热失配
        if let Some(parts) = obj_arr_mut(&mut g, "parts") {
            parts[1].set("material", Json::Str("steel304".into()));
        }
        if let Some(joints) = obj_arr_mut(&mut g, "joints") {
            joints[0].set("thermal_length_mm", Json::Num(20.0));
        }
        let mut ov = HashMap::new();
        ov.insert("temperature_delta_k".into(), "80".into());
        let r = solve_multibody(&g, &Json::obj(), &ov);
        let j = &r.get("joints").and_then(|x| x.as_arr()).unwrap()[0];
        let th = j.get("thermal_mismatch_mm").and_then(|x| x.as_f64()).unwrap();
        // (23.6e-6 − 17.3e-6)*80*20 = 0.01008 mm（输出保留 4 位小数 0.0101，容差 5e-5）
        let expect = (23.6e-6 - 17.3e-6) * 80.0 * 20.0;
        assert!((th - expect).abs() < 5e-5, "thermal_mismatch {} vs {}", th, expect);
    }
}
