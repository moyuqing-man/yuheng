//! 多刚体运动学 / 动力学（PC-17）：fixed / revolute / prismatic / cylindrical 关节约束。
//!
//! 数值方法：最大坐标刚体（位置 + 单位四元数 + 线速度 + 角速度），
//! 速度级顺序冲量求解约束（Baumgarte 稳定项）+ 位置投影；半隐式欧拉步进。
//! 每步输出关节约束反力（对 B 体的力/力矩冲量 / dt）。SI 单位（m、kg、s、N、N·m）。
//!
//! 基准（单测写死阈值）：
//!   * 双摆：与独立 RK4 参考解（均匀细杆 2-DOF 方程）比较角度误差 + 能量守恒；
//!   * 滑块曲柄：滑块位置与解析式 x = r·cosθ + √(l² − r²·sin²θ) 比较 + 能量守恒；
//!   * 装配件开合/翻转：由 `assembly/graph.json` 的 kinematic 关节生成机构并加初速/力矩。
//!
//! 边界：不做柔性多体、不做全接触碰撞；本模块只管运动学/动力学，装配静力在 PC-15。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::lab;

pub const SOLVER: &str = "yuheng.multibody/1";

fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 100000.0).round() / 100000.0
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

fn arr3_json(v: [f64; 3]) -> Json {
    Json::Arr(vec![Json::Num(rnd(v[0])), Json::Num(rnd(v[1])), Json::Num(rnd(v[2]))])
}

/* ------------------------------ 向量 / 四元数 ------------------------------ */

type V3 = [f64; 3];
type Q4 = [f64; 4]; // [w, x, y, z]

fn add3(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub3(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn scale3(a: V3, s: f64) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot3(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross3(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn norm3(a: V3) -> f64 {
    dot3(a, a).sqrt()
}
fn unit3(a: V3) -> V3 {
    let n = norm3(a);
    if n < 1e-15 {
        [0.0, 0.0, 1.0]
    } else {
        scale3(a, 1.0 / n)
    }
}

fn q_unit(q: Q4) -> Q4 {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n < 1e-15 {
        [1.0, 0.0, 0.0, 0.0]
    } else {
        [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
    }
}
fn q_mul(a: Q4, b: Q4) -> Q4 {
    [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ]
}
fn q_conj(q: Q4) -> Q4 {
    [q[0], -q[1], -q[2], -q[3]]
}
fn q_from_axis_angle(axis: V3, angle: f64) -> Q4 {
    let u = unit3(axis);
    let h = angle * 0.5;
    let s = h.sin();
    q_unit([h.cos(), u[0] * s, u[1] * s, u[2] * s])
}
/// 旋转矩阵（行主序）：R * v。
fn q_mat(q: Q4) -> [[f64; 3]; 3] {
    let (w, x, y, z) = (q[0], q[1], q[2], q[3]);
    [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - w * z), 2.0 * (x * z + w * y)],
        [2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - w * x)],
        [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), 1.0 - 2.0 * (x * x + y * y)],
    ]
}
fn mat_vec(m: &[[f64; 3]; 3], v: V3) -> V3 {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}
fn mat_t_vec(m: &[[f64; 3]; 3], v: V3) -> V3 {
    [
        m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2],
        m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2],
        m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2],
    ]
}
#[allow(dead_code)]
fn q_vec(q: Q4) -> V3 {
    [q[1], q[2], q[3]]
}
/// 小角度旋转向量（弧度）：2·vec(q)（保证 w ≥ 0）。
fn q_rotvec(q: Q4) -> V3 {
    let q = if q[0] < 0.0 { [-q[0], -q[1], -q[2], -q[3]] } else { q };
    let s = q[0].abs().max(1e-12);
    if s > 0.999999 {
        return [2.0 * q[1], 2.0 * q[2], 2.0 * q[3]];
    }
    let n = (q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt().max(1e-15);
    let ang = 2.0 * n.atan2(q[0]);
    [q[1] / n * ang, q[2] / n * ang, q[3] / n * ang]
}
fn q_from_rotvec(v: V3) -> Q4 {
    let a = norm3(v);
    if a < 1e-15 {
        [1.0, 0.5 * v[0], 0.5 * v[1], 0.5 * v[2]]
    } else {
        q_from_axis_angle(v, a)
    }
}

/* ------------------------------ 机构数据结构 ------------------------------ */

#[derive(Clone)]
struct Body {
    id: String,
    fixed: bool,
    mass: f64,
    inv_mass: f64,
    inertia_body: V3, // 主惯性 diag（机体坐标）
    inv_inertia_diag: V3,
    p: V3,
    q: Q4,
    v: V3,
    w: V3,
}

impl Body {
    fn inv_inertia_apply(&self, v: V3) -> V3 {
        if self.fixed {
            return [0.0; 3];
        }
        let r = q_mat(self.q);
        let local = mat_t_vec(&r, v);
        let scaled = [
            local[0] * self.inv_inertia_diag[0],
            local[1] * self.inv_inertia_diag[1],
            local[2] * self.inv_inertia_diag[2],
        ];
        mat_vec(&r, scaled)
    }
    fn inertia_world_apply(&self, v: V3) -> V3 {
        let r = q_mat(self.q);
        let local = mat_t_vec(&r, v);
        let scaled = [
            local[0] * self.inertia_body[0],
            local[1] * self.inertia_body[1],
            local[2] * self.inertia_body[2],
        ];
        mat_vec(&r, scaled)
    }
    fn kinetic(&self) -> f64 {
        0.5 * self.mass * dot3(self.v, self.v) + 0.5 * dot3(self.w, self.inertia_world_apply(self.w))
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum JType {
    Fixed,
    Revolute,
    Prismatic,
    Cylindrical,
    Spherical,
}

impl JType {
    fn parse(s: &str) -> Option<JType> {
        match s.to_lowercase().as_str() {
            "fixed" | "weld" => Some(JType::Fixed),
            "revolute" | "hinge" => Some(JType::Revolute),
            "prismatic" | "slider" => Some(JType::Prismatic),
            "cylindrical" => Some(JType::Cylindrical),
            "spherical" | "ball" => Some(JType::Spherical),
            _ => None,
        }
    }
}

#[derive(Clone)]
#[allow(dead_code)]
struct MJoint {
    id: String,
    jtype: JType,
    a: usize,
    b: usize,
    anchor_a: V3, // A 体局部
    anchor_b: V3, // B 体局部
    axis_a: V3,   // A 体局部轴向
    axis_b: V3,
    q_rel0: Q4, // 固定/移动副的目标相对姿态 qA^-1 qB
    reaction_force: V3,
    reaction_torque: V3,
    peak_force: f64,
    peak_torque: f64,
}

#[derive(Clone)]
struct Row {
    joint: usize,
    a: usize,
    b: usize,
    ra: V3,
    rb: V3,
    e: V3,
    angular: bool,
    bias: f64,
}

struct Mech {
    bodies: Vec<Body>,
    joints: Vec<MJoint>,
    gravity: V3,
    torques: Vec<(usize, V3)>,
}

fn parse_mech(mech: &Json, loadcase: &Json) -> Result<Mech, ToolError> {
    let mut bodies: Vec<Body> = Vec::new();
    let list = mech
        .get("bodies")
        .and_then(|x| x.as_arr())
        .ok_or_else(|| lab::err("bad", "mechanism 缺少 bodies"))?;
    for b in list {
        let id = gs(b, "body_id").or_else(|| gs(b, "id")).unwrap_or("").to_string();
        if id.is_empty() {
            continue;
        }
        let fixed = b.get("fixed").and_then(|x| x.as_bool()).unwrap_or(false);
        let mass = gn(b, "mass_kg", 1.0).max(1e-9);
        let inertia = b
            .get("inertia")
            .and_then(|x| x.as_arr())
            .map(|a| {
                [
                    a.first().and_then(|v| v.as_f64()).unwrap_or(0.01),
                    a.get(1).and_then(|v| v.as_f64()).unwrap_or(0.01),
                    a.get(2).and_then(|v| v.as_f64()).unwrap_or(0.01),
                ]
            })
            .unwrap_or_else(|| {
                // 盒体近似：给 size_m 或默认 0.1m 立方体
                let s = arr3(b, "size_m", [0.1, 0.1, 0.1]);
                [
                    mass / 12.0 * (s[1] * s[1] + s[2] * s[2]),
                    mass / 12.0 * (s[0] * s[0] + s[2] * s[2]),
                    mass / 12.0 * (s[0] * s[0] + s[1] * s[1]),
                ]
            });
        let ini = b.get("initial");
        let p = ini.map(|i| arr3(i, "pos", [0.0, 0.0, 0.0])).unwrap_or([0.0, 0.0, 0.0]);
        let q = ini
            .and_then(|i| i.get("quat").and_then(|x| x.as_arr()))
            .map(|a| {
                q_unit([
                    a.first().and_then(|v| v.as_f64()).unwrap_or(1.0),
                    a.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0),
                    a.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0),
                    a.get(3).and_then(|v| v.as_f64()).unwrap_or(0.0),
                ])
            })
            .unwrap_or([1.0, 0.0, 0.0, 0.0]);
        let v = ini.map(|i| arr3(i, "vel", [0.0, 0.0, 0.0])).unwrap_or([0.0, 0.0, 0.0]);
        let w = ini.map(|i| arr3(i, "omega", [0.0, 0.0, 0.0])).unwrap_or([0.0, 0.0, 0.0]);
        bodies.push(Body {
            id,
            fixed,
            mass: if fixed { 1e9 } else { mass },
            inv_mass: if fixed { 0.0 } else { 1.0 / mass },
            inertia_body: inertia,
            inv_inertia_diag: [
                if fixed { 0.0 } else { 1.0 / inertia[0].max(1e-12) },
                if fixed { 0.0 } else { 1.0 / inertia[1].max(1e-12) },
                if fixed { 0.0 } else { 1.0 / inertia[2].max(1e-12) },
            ],
            p,
            q,
            v,
            w,
        });
    }
    let idx: HashMap<String, usize> = bodies.iter().enumerate().map(|(i, b)| (b.id.clone(), i)).collect();

    // 初始速度/力矩可来自 loadcase
    if let Some(iw) = loadcase.get("initial_omega").and_then(|x| x.as_obj()) {
        for (k, v) in iw {
            if let Some(&i) = idx.get(k.as_str()) {
                let w = match v {
                    Json::Arr(a) if a.len() >= 3 => [
                        a[0].as_f64().unwrap_or(0.0),
                        a[1].as_f64().unwrap_or(0.0),
                        a[2].as_f64().unwrap_or(0.0),
                    ],
                    _ => [0.0, 0.0, 0.0],
                };
                bodies[i].w = add3(bodies[i].w, w);
            }
        }
    }
    let mut torques: Vec<(usize, V3)> = Vec::new();
    if let Some(ts) = loadcase.get("torques").and_then(|x| x.as_obj()) {
        for (k, v) in ts {
            if let Some(&i) = idx.get(k.as_str()) {
                let t = match v {
                    Json::Arr(a) if a.len() >= 3 => [
                        a[0].as_f64().unwrap_or(0.0),
                        a[1].as_f64().unwrap_or(0.0),
                        a[2].as_f64().unwrap_or(0.0),
                    ],
                    _ => [0.0, 0.0, 0.0],
                };
                torques.push((i, t));
            }
        }
    }
    let mut joints: Vec<MJoint> = Vec::new();
    if let Some(jl) = mech.get("joints").and_then(|x| x.as_arr()) {
        for j in jl {
            let jt = match JType::parse(gs(j, "type").unwrap_or("")) {
                Some(t) => t,
                None => continue,
            };
            let a_id = gs(j, "a").or_else(|| gs(j, "body_a")).unwrap_or("");
            let b_id = gs(j, "b").or_else(|| gs(j, "body_b")).unwrap_or("");
            let (Some(ia), Some(ib)) = (idx.get(a_id).copied(), idx.get(b_id).copied()) else {
                continue;
            };
            let anchor_a = arr3(j, "anchor_a", [0.0, 0.0, 0.0]);
            let anchor_b = arr3(j, "anchor_b", [0.0, 0.0, 0.0]);
            let axis = arr3(j, "axis", [0.0, 0.0, 1.0]);
            let axis_a = unit3(arr3(j, "axis_a", axis));
            let axis_b = unit3(arr3(j, "axis_b", axis));
            // q_rel0 = qA^-1 ⊗ qB（初始相对姿态）
            let q_rel0 = q_unit(q_mul(q_conj(bodies[ia].q), bodies[ib].q));
            joints.push(MJoint {
                id: gs(j, "joint_id").or_else(|| gs(j, "id")).unwrap_or("").to_string(),
                jtype: jt,
                a: ia,
                b: ib,
                anchor_a,
                anchor_b,
                axis_a,
                axis_b,
                q_rel0,
                reaction_force: [0.0; 3],
                reaction_torque: [0.0; 3],
                peak_force: 0.0,
                peak_torque: 0.0,
            });
        }
    }
    let gravity = loadcase
        .get("gravity")
        .map(|_| arr3(loadcase, "gravity", [0.0, 0.0, -9.80665]))
        .unwrap_or([0.0, 0.0, 0.0]);
    Ok(Mech { bodies, joints, gravity, torques })
}

/* ------------------------------ 约束行生成与求解 ------------------------------ */

fn perp_basis(w: V3) -> (V3, V3) {
    let u = unit3(w);
    let helper = if u[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
    let e1 = unit3(cross3(u, helper));
    let e2 = unit3(cross3(u, e1));
    (e1, e2)
}

fn body_anchor_off(b: &Body, local: V3) -> V3 {
    mat_vec(&q_mat(b.q), local)
}

fn build_rows(mech: &Mech, dt: f64, beta: f64) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let k = beta / dt;
    for (ji, j) in mech.joints.iter().enumerate() {
        let ba = &mech.bodies[j.a];
        let bb = &mech.bodies[j.b];
        let ra = body_anchor_off(ba, j.anchor_a);
        let rb = body_anchor_off(bb, j.anchor_b);
        let pa = add3(ba.p, ra);
        let pb = add3(bb.p, rb);
        let err = sub3(pb, pa);
        let ra_m = q_mat(ba.q);
        let axis_w = unit3(mat_vec(&ra_m, j.axis_a));
        let (e1, e2) = perp_basis(axis_w);

        let point_row = |rows: &mut Vec<Row>, e: V3| {
            let bias = -k * dot3(err, e);
            rows.push(Row { joint: ji, a: j.a, b: j.b, ra, rb, e, angular: false, bias });
        };
        // 角向误差（世界系）：当前相对姿态相对目标的偏差
        let rel_err_fixed = || -> V3 {
            let q_rel = q_unit(q_mul(q_conj(ba.q), bb.q));
            let q_delta = q_unit(q_mul(q_rel, q_conj(j.q_rel0)));
            mat_vec(&ra_m, q_rotvec(q_delta))
        };
        let rel_err_axis = || -> V3 {
            let q_rel = q_unit(q_mul(q_conj(ba.q), bb.q));
            let mut dv = q_rotvec(q_rel);
            // 去掉沿铰轴分量（局部 A 系）
            let ax = unit3(j.axis_a);
            let along = dot3(dv, ax);
            dv = sub3(dv, scale3(ax, along));
            mat_vec(&ra_m, dv)
        };
        let angular_row = |rows: &mut Vec<Row>, e: V3, err_w: V3| {
            // 目标：ω_rel·e = −(β/dt)·(θ_err·e)
            let bias = -k * dot3(err_w, e);
            rows.push(Row { joint: ji, a: j.a, b: j.b, ra, rb, e, angular: true, bias });
        };

        match j.jtype {
            JType::Fixed => {
                point_row(&mut rows, [1.0, 0.0, 0.0]);
                point_row(&mut rows, [0.0, 1.0, 0.0]);
                point_row(&mut rows, [0.0, 0.0, 1.0]);
                let ew = rel_err_fixed();
                angular_row(&mut rows, [1.0, 0.0, 0.0], ew);
                angular_row(&mut rows, [0.0, 1.0, 0.0], ew);
                angular_row(&mut rows, [0.0, 0.0, 1.0], ew);
            }
            JType::Revolute => {
                point_row(&mut rows, [1.0, 0.0, 0.0]);
                point_row(&mut rows, [0.0, 1.0, 0.0]);
                point_row(&mut rows, [0.0, 0.0, 1.0]);
                let ew = rel_err_axis();
                angular_row(&mut rows, e1, ew);
                angular_row(&mut rows, e2, ew);
            }
            JType::Prismatic => {
                let ew = rel_err_fixed();
                angular_row(&mut rows, [1.0, 0.0, 0.0], ew);
                angular_row(&mut rows, [0.0, 1.0, 0.0], ew);
                angular_row(&mut rows, [0.0, 0.0, 1.0], ew);
                point_row(&mut rows, e1);
                point_row(&mut rows, e2);
            }
            JType::Cylindrical => {
                let ew = rel_err_axis();
                angular_row(&mut rows, e1, ew);
                angular_row(&mut rows, e2, ew);
                point_row(&mut rows, e1);
                point_row(&mut rows, e2);
            }
            JType::Spherical => {
                point_row(&mut rows, [1.0, 0.0, 0.0]);
                point_row(&mut rows, [0.0, 1.0, 0.0]);
                point_row(&mut rows, [0.0, 0.0, 1.0]);
            }
        }
    }
    rows
}

fn row_jv(mech: &Mech, r: &Row) -> f64 {
    let ba = &mech.bodies[r.a];
    let bb = &mech.bodies[r.b];
    if r.angular {
        dot3(r.e, sub3(bb.w, ba.w))
    } else {
        let vb = add3(bb.v, cross3(bb.w, r.rb));
        let va = add3(ba.v, cross3(ba.w, r.ra));
        dot3(r.e, sub3(vb, va))
    }
}

fn row_k(mech: &Mech, r: &Row) -> f64 {
    let ba = &mech.bodies[r.a];
    let bb = &mech.bodies[r.b];
    if r.angular {
        let ia = ba.inv_inertia_apply(r.e);
        let ib = bb.inv_inertia_apply(r.e);
        dot3(r.e, add3(ia, ib))
    } else {
        let mut k = ba.inv_mass + bb.inv_mass;
        let ca = cross3(r.ra, r.e);
        let cb = cross3(r.rb, r.e);
        k += dot3(ca, ba.inv_inertia_apply(ca)) + dot3(cb, bb.inv_inertia_apply(cb));
        k
    }
}

fn apply_row_impulse(mech: &mut Mech, r: &Row, lambda: f64) {
    let (a, b) = (r.a, r.b);
    if r.angular {
        for body in [a, b] {
            let im = mech.bodies[body].inv_inertia_apply(r.e);
            let s = if body == b { lambda } else { -lambda };
            mech.bodies[body].w = add3(mech.bodies[body].w, scale3(im, s));
        }
    } else {
        let imp = scale3(r.e, lambda);
        // B：+imp
        {
            let ib = &mech.bodies[b];
            let dv = scale3(imp, ib.inv_mass);
            let dw = ib.inv_inertia_apply(cross3(r.rb, imp));
            let mut bb = mech.bodies[b].clone();
            bb.v = add3(bb.v, dv);
            bb.w = add3(bb.w, dw);
            mech.bodies[b] = bb;
        }
        // A：−imp
        {
            let ia = &mech.bodies[a];
            let dv = scale3(imp, -ia.inv_mass);
            let dw = ia.inv_inertia_apply(cross3(r.ra, scale3(imp, -1.0)));
            let mut ba = mech.bodies[a].clone();
            ba.v = add3(ba.v, dv);
            ba.w = add3(ba.w, dw);
            mech.bodies[a] = ba;
        }
    }
}

/// 位置投影：直接消除关节位置/姿态漂移（平移 + 四元数小角度修正）。
fn project_positions(mech: &mut Mech, iters: usize) {
    for _ in 0..iters {
        for j in mech.joints.iter().cloned().collect::<Vec<_>>() {
            let (a, b) = (j.a, j.b);
            let ba = mech.bodies[a].clone();
            let bb = mech.bodies[b].clone();
            let ra_m = q_mat(ba.q);
            let ra = body_anchor_off(&ba, j.anchor_a);
            let rb = body_anchor_off(&bb, j.anchor_b);
            let err = sub3(add3(bb.p, rb), add3(ba.p, ra));
            let axis_w = unit3(mat_vec(&ra_m, j.axis_a));
            let (e1, e2) = perp_basis(axis_w);
            let wsum = ba.inv_mass + bb.inv_mass;
            // 平移投影
            let dirs: Vec<V3> = match j.jtype {
                JType::Fixed | JType::Revolute | JType::Spherical => {
                    vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
                }
                JType::Prismatic | JType::Cylindrical => vec![e1, e2],
            };
            if wsum > 1e-15 {
                for e in dirs {
                    let c = dot3(err, e);
                    if c.abs() < 1e-14 {
                        continue;
                    }
                    let corr = scale3(e, c / wsum);
                    mech.bodies[b].p = sub3(mech.bodies[b].p, scale3(corr, bb.inv_mass));
                    mech.bodies[a].p = add3(mech.bodies[a].p, scale3(corr, ba.inv_mass));
                }
            }
            // 姿态投影
            let rot_fix: Option<V3> = match j.jtype {
                JType::Fixed | JType::Prismatic => {
                    let q_rel = q_unit(q_mul(q_conj(ba.q), bb.q));
                    let q_delta = q_unit(q_mul(q_rel, q_conj(j.q_rel0)));
                    Some(mat_vec(&ra_m, q_rotvec(q_delta)))
                }
                JType::Revolute | JType::Cylindrical => {
                    let q_rel = q_unit(q_mul(q_conj(ba.q), bb.q));
                    let mut dv = q_rotvec(q_rel);
                    let ax = unit3(j.axis_a);
                    dv = sub3(dv, scale3(ax, dot3(dv, ax)));
                    Some(mat_vec(&ra_m, dv))
                }
                JType::Spherical => None,
            };
            if let Some(err_w) = rot_fix {
                let mag = norm3(err_w);
                if mag > 1e-13 {
                    // 当前 B 相对 A 多转了 err_w（世界系），需要给 B 反向转回 err_w
                    let ta: f64 = ba.inv_inertia_diag.iter().sum();
                    let tb: f64 = bb.inv_inertia_diag.iter().sum();
                    let tot = ta + tb;
                    if tot > 1e-18 {
                        let share_b = tb / tot;
                        let share_a = ta / tot;
                        let q_b_corr = q_from_rotvec(scale3(err_w, -share_b));
                        let q_a_corr = q_from_rotvec(scale3(err_w, share_a));
                        mech.bodies[b].q = q_unit(q_mul(q_b_corr, bb.q));
                        mech.bodies[a].q = q_unit(q_mul(q_a_corr, ba.q));
                    }
                }
            }
        }
    }
}

fn total_energy(mech: &Mech) -> f64 {
    let mut e = 0.0;
    for b in &mech.bodies {
        if b.fixed {
            continue;
        }
        e += b.kinetic();
        e -= b.mass * dot3(mech.gravity, b.p);
    }
    e
}

pub struct SimOpts {
    pub dt: f64,
    pub duration: f64,
    pub iters: usize,
    pub beta: f64,
    pub projection_iters: usize,
    pub max_samples: usize,
}

impl Default for SimOpts {
    fn default() -> Self {
        SimOpts {
            dt: 2e-4,
            duration: 1.5,
            iters: 30,
            beta: 0.2,
            projection_iters: 2,
            max_samples: 60,
        }
    }
}

/// 运行多刚体仿真，返回轨迹、末态、关节反力峰值与能量。
pub fn simulate_with(mech_json: &Json, loadcase: &Json, opts: &SimOpts) -> Result<Json, ToolError> {
    let mut mech = parse_mech(mech_json, loadcase)?;
    let dt = opts.dt.max(1e-6);
    let steps = ((opts.duration / dt).round() as usize).max(1);
    let sample_every = (steps / opts.max_samples.max(1)).max(1);
    let e0 = total_energy(&mech);

    // 每步清零反力累计；series 采样
    let mut series: Vec<Json> = Vec::new();
    let mut max_pos_change: f64 = 0.0;
    let init_p: Vec<V3> = mech.bodies.iter().map(|b| b.p).collect();
    let mut joint_series: Vec<Json> = Vec::new();

    for step in 0..=steps {
        if step > 0 {
            // 1) 外力（重力 + 常值力矩）
            for i in 0..mech.bodies.len() {
                if mech.bodies[i].fixed {
                    continue;
                }
                let m = mech.bodies[i].mass;
                let a_g = mech.gravity;
                let f = scale3(a_g, m);
                let mut tau: V3 = [0.0; 3];
                for (bi, t) in &mech.torques {
                    if *bi == i {
                        tau = add3(tau, *t);
                    }
                }
                // 陀螺项：ω × (I ω)
                let iw = mech.bodies[i].inertia_world_apply(mech.bodies[i].w);
                let gyro = cross3(mech.bodies[i].w, iw);
                let alpha = mech.bodies[i].inv_inertia_apply(sub3(tau, gyro));
                let v = mech.bodies[i].v;
                let w = mech.bodies[i].w;
                mech.bodies[i].v = add3(v, scale3(f, dt / m));
                mech.bodies[i].w = add3(w, scale3(alpha, dt));
            }
            // 2) 速度约束（PGS）
            let rows = build_rows(&mech, dt, opts.beta);
            let mut impulses = vec![0.0f64; rows.len()];
            for _ in 0..opts.iters {
                for (ri, r) in rows.iter().enumerate() {
                    let jv = row_jv(&mech, r);
                    let k = row_k(&mech, r);
                    if k < 1e-18 {
                        continue;
                    }
                    // 目标：Jv = bias（-β/dt·C 或 -(β/dt)θ_err）
                    let lambda = (r.bias - jv) / k;
                    apply_row_impulse(&mut mech, r, lambda);
                    impulses[ri] += lambda;
                }
            }
            // 3) 积分位置
            for b in mech.bodies.iter_mut() {
                if b.fixed {
                    continue;
                }
                b.p = add3(b.p, scale3(b.v, dt));
                let dq = q_mul([0.0, b.w[0], b.w[1], b.w[2]], b.q);
                b.q = q_unit([
                    b.q[0] + 0.5 * dt * dq[0],
                    b.q[1] + 0.5 * dt * dq[1],
                    b.q[2] + 0.5 * dt * dq[2],
                    b.q[3] + 0.5 * dt * dq[3],
                ]);
            }
            // 4) 位置投影
            if opts.projection_iters > 0 {
                project_positions(&mut mech, opts.projection_iters);
            }
            // 5) 关节反力（冲量 / dt）
            for j in mech.joints.iter_mut() {
                j.reaction_force = [0.0; 3];
                j.reaction_torque = [0.0; 3];
            }
            for (ri, r) in rows.iter().enumerate() {
                let f = scale3(r.e, impulses[ri] / dt);
                if r.angular {
                    mech.joints[r.joint].reaction_torque =
                        add3(mech.joints[r.joint].reaction_torque, f);
                } else {
                    mech.joints[r.joint].reaction_force =
                        add3(mech.joints[r.joint].reaction_force, f);
                }
            }
            for j in mech.joints.iter_mut() {
                j.peak_force = j.peak_force.max(norm3(j.reaction_force));
                j.peak_torque = j.peak_torque.max(norm3(j.reaction_torque));
            }
        }
        // 采样
        if step % sample_every == 0 || step == steps {
            let mut sb = Json::obj();
            for (i, b) in mech.bodies.iter().enumerate() {
                let dc = norm3(sub3(b.p, init_p[i]));
                max_pos_change = max_pos_change.max(dc);
                if b.fixed {
                    continue;
                }
                let mut bo = Json::obj();
                bo.set("pos", arr3_json(b.p));
                bo.set(
                    "quat",
                    Json::Arr(vec![
                        Json::Num(rnd(b.q[0])),
                        Json::Num(rnd(b.q[1])),
                        Json::Num(rnd(b.q[2])),
                        Json::Num(rnd(b.q[3])),
                    ]),
                );
                bo.set("vel", arr3_json(b.v));
                bo.set("omega", arr3_json(b.w));
                sb.set(&b.id, bo);
            }
            let mut so = Json::obj();
            so.set("t", Json::Num(rnd(step as f64 * dt)));
            so.set("bodies", sb);
            series.push(so);
        }
        if step % sample_every == 0 && !mech.joints.is_empty() && step > 0 {
            let mut js = Json::obj();
            js.set("t", Json::Num(rnd(step as f64 * dt)));
            let mut arr = Vec::new();
            for j in &mech.joints {
                let mut o = Json::obj();
                o.set("joint_id", Json::Str(j.id.clone()));
                o.set("force_n", arr3_json(j.reaction_force));
                o.set("force_mag_n", Json::Num(rnd(norm3(j.reaction_force))));
                o.set("torque_nm", arr3_json(j.reaction_torque));
                arr.push(o);
            }
            js.set("joints", Json::Arr(arr));
            if joint_series.len() < opts.max_samples.max(1) {
                joint_series.push(js);
            }
        }
    }

    let e1 = total_energy(&mech);
    let mut bodies_out: Vec<Json> = Vec::new();
    for (i, b) in mech.bodies.iter().enumerate() {
        let mut o = Json::obj();
        o.set("body_id", Json::Str(b.id.clone()));
        o.set("fixed", Json::Bool(b.fixed));
        o.set("mass_kg", Json::Num(rnd(b.mass)));
        o.set("pos", arr3_json(b.p));
        o.set("quat", Json::Arr(vec![
            Json::Num(rnd(b.q[0])),
            Json::Num(rnd(b.q[1])),
            Json::Num(rnd(b.q[2])),
            Json::Num(rnd(b.q[3])),
        ]));
        o.set("vel", arr3_json(b.v));
        o.set("omega", arr3_json(b.w));
        o.set("displacement_m", Json::Num(rnd(norm3(sub3(b.p, init_p[i])))));
        bodies_out.push(o);
    }
    let mut joints_out: Vec<Json> = Vec::new();
    for j in &mech.joints {
        let mut o = Json::obj();
        o.set("joint_id", Json::Str(j.id.clone()));
        o.set("type", Json::Str(format!("{:?}", j.jtype).to_lowercase()));
        o.set("bodies", Json::Arr(vec![
            Json::Str(mech.bodies[j.a].id.clone()),
            Json::Str(mech.bodies[j.b].id.clone()),
        ]));
        o.set("reaction_force_n", arr3_json(j.reaction_force));
        o.set("reaction_force_mag_n", Json::Num(rnd(norm3(j.reaction_force))));
        o.set("reaction_torque_nm", arr3_json(j.reaction_torque));
        o.set("peak_force_n", Json::Num(rnd(j.peak_force)));
        o.set("peak_torque_nm", Json::Num(rnd(j.peak_torque)));
        joints_out.push(o);
    }

    let mut summary = Json::obj();
    summary.set("dt_s", Json::Num(dt));
    summary.set("steps", Json::Num(steps as f64));
    summary.set("bodies", Json::Num(mech.bodies.len() as f64));
    summary.set("joints", Json::Num(mech.joints.len() as f64));
    summary.set("energy_initial_j", Json::Num(rnd(e0)));
    summary.set("energy_final_j", Json::Num(rnd(e1)));
    summary.set(
        "energy_drift_pct",
        Json::Num(rnd(if e0.abs() > 1e-9 { (e1 - e0) / e0.abs() * 100.0 } else { 0.0 })),
    );
    summary.set("max_displacement_m", Json::Num(rnd(max_pos_change)));

    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng.multibody.result@1".into()));
    out.set("solver", Json::Str(SOLVER.into()));
    out.set("summary", summary);
    out.set("bodies", Json::Arr(bodies_out));
    out.set("joints", Json::Arr(joints_out));
    out.set("series", Json::Arr(series));
    out.set("joint_series", Json::Arr(joint_series));
    Ok(out)
}

pub fn simulate(mech_json: &Json, loadcase: &Json) -> Result<Json, ToolError> {
    let mut opts = SimOpts::default();
    if let Some(d) = loadcase.get("duration_s").and_then(|x| x.as_f64()) {
        opts.duration = d;
    }
    if let Some(dt) = loadcase.get("dt_s").and_then(|x| x.as_f64()) {
        opts.dt = dt;
    }
    if let Some(it) = loadcase.get("iterations").and_then(|x| x.as_f64()) {
        opts.iters = it as usize;
    }
    simulate_with(mech_json, loadcase, &opts)
}

/* ------------------------------ 从装配图生成机构 ------------------------------ */

fn mat_density(mat: &str) -> f64 {
    lab::find_mat(mat).map(|m| m.rho).unwrap_or(2700.0)
}

/// 把 `assembly/graph.json` 里的零件与 kinematic 关节（fixed/revolute/prismatic/cylindrical）
/// 转成 SI 机构定义（mm → m）；螺钉/销等连接视为固定连接（不参与运动学）。
pub fn mechanism_from_assembly_graph(graph: &Json) -> Json {
    let mut bodies: Vec<Json> = Vec::new();
    let mut bbox_by_id: HashMap<String, (V3, V3)> = HashMap::new();
    let mut origin_by_id: HashMap<String, V3> = HashMap::new();
    let mut mass_by_id: HashMap<String, f64> = HashMap::new();
    if let Some(list) = graph.get("parts").and_then(|x| x.as_arr()) {
        for p in list {
            let id = gs(p, "part_id").or_else(|| gs(p, "id")).unwrap_or("").to_string();
            if id.is_empty() {
                continue;
            }
            let (bmin, bmax) = if let Some(bb) = p.get("bbox_mm") {
                (arr3(bb, "min", [0.0, 0.0, 0.0]), arr3(bb, "max", [0.1, 0.1, 0.1]))
            } else if let Some(bb) = p.get("bbox_local_mm") {
                let pl = arr3(p, "placement_mm", [0.0, 0.0, 0.0]);
                let a = arr3(bb, "min", [0.0, 0.0, 0.0]);
                let b = arr3(bb, "max", [0.1, 0.1, 0.1]);
                (
                    [a[0] + pl[0], a[1] + pl[1], a[2] + pl[2]],
                    [b[0] + pl[0], b[1] + pl[1], b[2] + pl[2]],
                )
            } else {
                ([0.0; 3], [0.1; 3])
            };
            let lo = scale3(bmin, 0.001);
            let hi = scale3(bmax, 0.001);
            let center = scale3(add3(lo, hi), 0.5);
            let size = sub3(hi, lo);
            let mat = gs(p, "material").unwrap_or("aluminum6061");
            let rho = mat_density(mat);
            let vol = size[0].abs() * size[1].abs() * size[2].abs();
            let mass = gn(p, "mass_kg", 0.0);
            let mass = if mass > 0.0 { mass } else { (vol * rho).max(1e-3) };
            let fixed = p.get("fixed").and_then(|x| x.as_bool()).unwrap_or(false);
            bbox_by_id.insert(id.clone(), (lo, hi));
            origin_by_id.insert(id.clone(), center);
            mass_by_id.insert(id.clone(), mass);
            let inertia = [
                mass / 12.0 * (size[1] * size[1] + size[2] * size[2]),
                mass / 12.0 * (size[0] * size[0] + size[2] * size[2]),
                mass / 12.0 * (size[0] * size[0] + size[1] * size[1]),
            ];
            let mut b = Json::obj();
            b.set("body_id", Json::Str(id.clone()));
            b.set("fixed", Json::Bool(fixed));
            b.set("mass_kg", Json::Num(mass));
            b.set("size_m", arr3_json(size));
            b.set(
                "inertia",
                Json::Arr(vec![
                    Json::Num(rnd(inertia[0].max(1e-9))),
                    Json::Num(rnd(inertia[1].max(1e-9))),
                    Json::Num(rnd(inertia[2].max(1e-9))),
                ]),
            );
            let mut ini = Json::obj();
            ini.set("pos", arr3_json(center));
            ini.set(
                "quat",
                Json::Arr(vec![Json::Num(1.0), Json::Num(0.0), Json::Num(0.0), Json::Num(0.0)]),
            );
            b.set("initial", ini);
            bodies.push(b);
        }
    }
    // 特征世界坐标（mm→m）
    let mut feat_world: HashMap<String, (String, V3)> = HashMap::new();
    if let Some(fs) = graph.get("features").and_then(|x| x.as_arr()) {
        for f in fs {
            let fid = gs(f, "feature_id").unwrap_or("");
            let pid = gs(f, "part").unwrap_or("");
            let c = arr3(f, "center_mm", [0.0, 0.0, 0.0]);
            let pl = graph
                .get("parts")
                .and_then(|x| x.as_arr().cloned())
                .and_then(|a| {
                    a.iter()
                        .find(|p| gs(p, "part_id").or_else(|| gs(p, "id")) == Some(pid))
                        .map(|p| arr3(p, "placement_mm", [0.0, 0.0, 0.0]))
                })
                .unwrap_or([0.0, 0.0, 0.0]);
            feat_world.insert(fid.to_string(), (pid.to_string(), scale3(add3(c, pl), 0.001)));
        }
    }
    let mut joints: Vec<Json> = Vec::new();
    if let Some(jl) = graph.get("joints").and_then(|x| x.as_arr()) {
        for j in jl {
            let raw_type = gs(j, "type").unwrap_or("").to_lowercase();
            let jt = match raw_type.as_str() {
                "fixed" | "revolute" | "prismatic" | "cylindrical" | "spherical" => raw_type.clone(),
                _ => {
                    // 螺钉/销/过盈：把被连接的非紧固件视为固定连接（已装配后整体运动）
                    "fixed".to_string()
                }
            };
            let parts: Vec<String> = j
                .get("parts")
                .and_then(|x| x.as_arr())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            // 取前两个非"pin/screw"零件；没有则取前两个
            let mut pair: Vec<String> = Vec::new();
            for p in &parts {
                if bbox_by_id.contains_key(p) {
                    pair.push(p.clone());
                }
            }
            // 对固定连接：跳过纯紧固件零件（若其不是唯一零件）
            if jt == "fixed" {
                let non_fast: Vec<String> = pair
                    .iter()
                    .filter(|p| {
                        !p.starts_with("screw") && !p.starts_with("pin") && !p.starts_with("bolt")
                    })
                    .cloned()
                    .collect();
                if non_fast.len() >= 2 {
                    pair = non_fast;
                } else if jt == "fixed" && raw_type != "fixed" {
                    continue; // 螺栓/销不构成运动副
                }
            }
            if pair.len() < 2 {
                continue;
            }
            let (a, b) = (pair[0].clone(), pair[1].clone());
            // 锚点：joint.anchor_mm / 特征中心均值 / 两件中心中点
            let mut anchor_world: Option<V3> = j
                .get("anchor_mm")
                .map(|_| scale3(arr3(j, "anchor_mm", [0.0; 3]), 0.001));
            if anchor_world.is_none() {
                let mut pts: Vec<V3> = Vec::new();
                if let Some(refs) = j.get("feature_refs").and_then(|x| x.as_arr()) {
                    for r in refs {
                        if let Some(fid) = r.as_str() {
                            if let Some((_, w)) = feat_world.get(fid) {
                                pts.push(*w);
                            }
                        }
                    }
                }
                if !pts.is_empty() {
                    let mut s = [0.0; 3];
                    for p in &pts {
                        s = add3(s, *p);
                    }
                    anchor_world = Some(scale3(s, 1.0 / pts.len() as f64));
                }
            }
            let anchor = anchor_world.unwrap_or_else(|| {
                let ca = origin_by_id.get(&a).copied().unwrap_or([0.0; 3]);
                let cb = origin_by_id.get(&b).copied().unwrap_or([0.0; 3]);
                scale3(add3(ca, cb), 0.5)
            });
            let ca = origin_by_id.get(&a).copied().unwrap_or([0.0; 3]);
            let cb = origin_by_id.get(&b).copied().unwrap_or([0.0; 3]);
            let anchor_a = sub3(anchor, ca);
            let anchor_b = sub3(anchor, cb);
            let mut o = Json::obj();
            o.set("joint_id", Json::Str(gs(j, "joint_id").unwrap_or("").to_string()));
            o.set("type", Json::Str(jt));
            o.set("a", Json::Str(a));
            o.set("b", Json::Str(b));
            o.set("anchor_a", arr3_json(anchor_a));
            o.set("anchor_b", arr3_json(anchor_b));
            o.set("axis", arr3_json(arr3(j, "axis", [0.0, 0.0, 1.0])));
            joints.push(o);
        }
    }
    let mut mech = Json::obj();
    mech.set("schema", Json::Str("yuheng.multibody.mechanism@1".into()));
    mech.set("units", Json::Str("m".into()));
    mech.set("bodies", Json::Arr(bodies));
    mech.set("joints", Json::Arr(joints));
    let _ = mass_by_id;
    mech
}

/// `lab.multibody`：多刚体运动学/动力学工具入口。
///
/// 参数：
///   asset      资产名（从 assembly/graph.json 取 kinematic 关节组装机构）
///   mechanism  可选，直接给机构 JSON 路径（SI）
///   loadcase   可选，载荷/初速/力矩 JSON 路径（默认 assembly/motion_case.json）
///   duration_s / dt_s / iterations 可选覆盖
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset").map(|s| s.to_string());
    let mech_json: Json = if let Some(m) = lab::arg(args, "mechanism") {
        let p = Path::new(m);
        let txt = fs::read_to_string(p)
            .map_err(|e| lab::err("io", format!("读 mechanism 失败 {}: {}", m, e)))?;
        json::parse(txt.trim_start_matches('\u{feff}')).map_err(|e| lab::err("json", e))?
    } else if let Some(a) = &asset {
        let dir = lab::asset_dir(root, a)?;
        let gp = if dir.join("assembly").join("graph.json").is_file() {
            dir.join("assembly").join("graph.json")
        } else if dir.join("model.graph.json").is_file() {
            dir.join("model.graph.json")
        } else {
            return Err(lab::err(
                "missing",
                "没有 assembly/graph.json 或 model.graph.json；可用 mechanism 参数直接给机构 JSON",
            ));
        };
        let txt = fs::read_to_string(&gp).map_err(|e| lab::err("io", e.to_string()))?;
        let graph = json::parse(txt.trim_start_matches('\u{feff}')).map_err(|e| lab::err("json", e))?;
        mechanism_from_assembly_graph(&graph)
    } else {
        return Err(lab::err("usage", "需要 asset 或 mechanism 参数"));
    };

    let loadcase: Json = if let Some(lc) = lab::arg(args, "loadcase") {
        let p = Path::new(lc);
        let txt = fs::read_to_string(p)
            .map_err(|e| lab::err("io", format!("读 loadcase 失败 {}: {}", lc, e)))?;
        json::parse(txt.trim_start_matches('\u{feff}')).map_err(|e| lab::err("json", e))?
    } else if let Some(a) = &asset {
        let dir = lab::asset_dir(root, a)?;
        let lc_path = dir.join("assembly").join("motion_case.json");
        if lc_path.is_file() {
            let txt = fs::read_to_string(&lc_path).map_err(|e| lab::err("io", e.to_string()))?;
            json::parse(txt.trim_start_matches('\u{feff}')).unwrap_or_else(|_| Json::obj())
        } else {
            Json::obj()
        }
    } else {
        Json::obj()
    };

    let mut opts = SimOpts::default();
    if let Some(v) = lab::arg(args, "duration_s").and_then(|s| s.parse::<f64>().ok()) {
        opts.duration = v;
    }
    if let Some(v) = lab::arg(args, "dt_s").and_then(|s| s.parse::<f64>().ok()) {
        opts.dt = v;
    }
    if let Some(v) = lab::arg(args, "iterations").and_then(|s| s.parse::<f64>().ok()) {
        opts.iters = v as usize;
    }
    let mut res = simulate_with(&mech_json, &loadcase, &opts)?;
    res.set("mechanism_bodies", Json::Num(
        mech_json.get("bodies").and_then(|x| x.as_arr()).map(|a| a.len() as f64).unwrap_or(0.0),
    ));
    res.set("mechanism_joints", Json::Num(
        mech_json.get("joints").and_then(|x| x.as_arr()).map(|a| a.len() as f64).unwrap_or(0.0),
    ));
    if let Some(a) = asset {
        let ldir = lab::lab_dir(root, &a)?;
        fs::write(ldir.join("multibody.json"), res.to_pretty())
            .map_err(|e| lab::err("io", format!("写 lab/multibody.json 失败: {}", e)))?;
        res.set("asset", Json::Str(a.clone()));
        res.set("file", Json::Str(format!("deliverables/{}/lab/multibody.json", a)));
    }
    Ok(res)
}

/* ------------------------------ 基准 / 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;

    fn double_pendulum_mech(m1: f64, m2: f64, l1: f64, l2: f64, th1: f64, th2: f64) -> Json {
        // 杆：均匀细杆，COM 在中点；初始角度从竖直向下量起，绕 z 轴转
        let q1 = q_from_axis_angle([0.0, 0.0, 1.0], th1);
        let q2 = q_from_axis_angle([0.0, 0.0, 1.0], th2);
        // 杆 1 COM：R1*(0,-l1/2,0)
        let r1_down = mat_vec(&q_mat(q1), [0.0, -l1 * 0.5, 0.0]);
        let joint_pos = mat_vec(&q_mat(q1), [0.0, -l1, 0.0]);
        let r2_down = mat_vec(&q_mat(q2), [0.0, -l2 * 0.5, 0.0]);
        let com2 = add3(joint_pos, r2_down);
        let i1 = m1 * l1 * l1 / 12.0;
        let i2 = m2 * l2 * l2 / 12.0;
        let j = format!(
            r#"{{
          "bodies":[
            {{"body_id":"ground","fixed":true,"mass_kg":1.0}},
            {{"body_id":"rod1","mass_kg":{},"inertia":[{} ,{},{}],"initial":{{"pos":[{},{},0.0],"quat":[{},{},{},{}]}}}},
            {{"body_id":"rod2","mass_kg":{},"inertia":[{},{},{}],"initial":{{"pos":[{},{},0.0],"quat":[{},{},{},{}]}}}}
          ],
          "joints":[
            {{"joint_id":"J1","type":"revolute","a":"ground","b":"rod1","anchor_a":[0,0,0],"anchor_b":[0,{},0],"axis":[0,0,1]}},
            {{"joint_id":"J2","type":"revolute","a":"rod1","b":"rod2","anchor_a":[0,{},0],"anchor_b":[0,{},0],"axis":[0,0,1]}}
          ]
        }}"#,
            m1, i1, i1, i1, r1_down[0], r1_down[1], q1[0], q1[1], q1[2], q1[3],
            m2, i2, i2, i2, com2[0], com2[1], q2[0], q2[1], q2[2], q2[3],
            l1 * 0.5, -l1 * 0.5, l2 * 0.5
        );
        json::parse(&j).unwrap()
    }

    /// 独立 RK4 参考解：均匀细杆双摆（θ 从竖直向下量起）。
    fn double_pendulum_ref(
        m1: f64, m2: f64, l1: f64, l2: f64, th1: f64, th2: f64, dt: f64, t_end: f64, every: usize,
    ) -> Vec<(f64, f64, f64)> {
        let g = 9.80665f64;
        let acc = |y: &[f64; 4]| -> [f64; 4] {
            let (t1, t2, w1, w2) = (y[0], y[1], y[2], y[3]);
            let d = t1 - t2;
            let m11 = (m1 / 3.0 + m2) * l1 * l1;
            let m12 = 0.5 * m2 * l1 * l2 * d.cos();
            let m22 = m2 / 3.0 * l2 * l2;
            let c1 = 0.5 * m2 * l1 * l2 * d.sin() * w2 * w2 + (0.5 * m1 + m2) * g * l1 * t1.sin();
            let c2 = -0.5 * m2 * l1 * l2 * d.sin() * w1 * w1 + 0.5 * m2 * g * l2 * t2.sin();
            let det = m11 * m22 - m12 * m12;
            let a1 = (-c1 * m22 + m12 * c2) / det;
            let a2 = (-m11 * c2 + m12 * c1) / det;
            [w1, w2, a1, a2]
        };
        let mut y = [th1, th2, 0.0, 0.0];
        let steps = (t_end / dt).round() as usize;
        let mut out = Vec::new();
        let rec = |step: usize, y: &[f64; 4], out: &mut Vec<(f64, f64, f64)>| {
            if step % every == 0 {
                out.push((step as f64 * dt, y[0], y[1]));
            }
        };
        rec(0, &y, &mut out);
        for s in 1..=steps {
            let k1 = acc(&y);
            let mut y2 = [0.0; 4];
            for i in 0..4 {
                y2[i] = y[i] + 0.5 * dt * k1[i];
            }
            let k2 = acc(&y2);
            let mut y3 = [0.0; 4];
            for i in 0..4 {
                y3[i] = y[i] + 0.5 * dt * k2[i];
            }
            let k3 = acc(&y3);
            let mut y4 = [0.0; 4];
            for i in 0..4 {
                y4[i] = y[i] + dt * k3[i];
            }
            let k4 = acc(&y4);
            for i in 0..4 {
                y[i] += dt / 6.0 * (k1[i] + 2.0 * k2[i] + 2.0 * k3[i] + k4[i]);
            }
            rec(s, &y, &mut out);
        }
        out
    }

    fn angle_of(q: Q4) -> f64 {
        let r = q_mat(q);
        r[1][0].atan2(r[0][0])
    }

    #[test]
    fn double_pendulum_matches_rk4_reference() {
        let (m1, m2, l1, l2) = (1.0, 1.0, 1.0, 1.0);
        let (th1, th2) = (1.2, 0.4);
        let mech = double_pendulum_mech(m1, m2, l1, l2, th1, th2);
        let lc = json::parse(r#"{"gravity":[0,-9.80665,0],"duration_s":1.5,"dt_s":0.0002}"#).unwrap();
        let res = simulate(&mech, &lc).unwrap();
        let series = res.get("series").and_then(|x| x.as_arr()).unwrap();
        let dt_sim = 0.0002f64;
        let steps = (1.5 / dt_sim).round() as usize;
        let _every = (steps / 60).max(1);
        let reference = double_pendulum_ref(m1, m2, l1, l2, th1, th2, 1e-4, 1.5, 1);
        // 逐采样点比较：按时间四舍五入匹配参考解（每 1e-4 s 一点）
        let mut max_err = 0.0f64;
        for (idx, s) in series.iter().enumerate() {
            let t = s.get("t").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let ridx = ((t / 1e-4).round() as usize).min(reference.len().saturating_sub(1));
            let (_, ref1, ref2) = reference[ridx];
            let bodies = s.get("bodies").unwrap();
            let q1 = bodies.get("rod1").and_then(|b| b.get("quat")).and_then(|q| q.as_arr()).unwrap();
            let q2 = bodies.get("rod2").and_then(|b| b.get("quat")).and_then(|q| q.as_arr()).unwrap();
            let a1 = angle_of([
                q1[0].as_f64().unwrap(),
                q1[1].as_f64().unwrap(),
                q1[2].as_f64().unwrap(),
                q1[3].as_f64().unwrap(),
            ]);
            let a2 = angle_of([
                q2[0].as_f64().unwrap(),
                q2[1].as_f64().unwrap(),
                q2[2].as_f64().unwrap(),
                q2[3].as_f64().unwrap(),
            ]);
            let wrap = |mut d: f64| {
                while d > std::f64::consts::PI {
                    d -= 2.0 * std::f64::consts::PI;
                }
                while d < -std::f64::consts::PI {
                    d += 2.0 * std::f64::consts::PI;
                }
                d
            };
            max_err = max_err.max(wrap(a1 - ref1).abs()).max(wrap(a2 - ref2).abs());
            let _ = idx;
        }
        let drift = res
            .get("summary")
            .and_then(|s| s.get("energy_drift_pct"))
            .and_then(|x| x.as_f64())
            .unwrap();
        assert!(max_err < 0.05, "双摆角度最大误差 {:.4} rad 超过 0.05（参考 RK4）", max_err);
        assert!(drift.abs() < 2.0, "双摆能量漂移 {:.2}% 超过 2%", drift);
    }

    fn slider_crank_mech(r: f64, l: f64, th0: f64, omega: f64) -> (Json, f64) {
        // 曲柄：长 r，从原点沿 θ0；连杆：长 l 连接曲柄销到滑块；滑块在 x 轴上滑动
        let pin = [r * th0.cos(), r * th0.sin(), 0.0];
        let sin_phi = -pin[1] / l;
        let cos_phi = (1.0 - sin_phi * sin_phi).max(0.0).sqrt();
        let x_slider = pin[0] + l * cos_phi;
        let phi = sin_phi.atan2(cos_phi);
        let q_crank = q_from_axis_angle([0.0, 0.0, 1.0], th0);
        let q_rod = q_from_axis_angle([0.0, 0.0, 1.0], phi);
        let crank_com = [0.5 * r * th0.cos(), 0.5 * r * th0.sin(), 0.0];
        let rod_com = [pin[0] + 0.5 * l * cos_phi, pin[1] + 0.5 * l * sin_phi, 0.0];
        // 一致初速：crank 绕原点以 omega 转动；pin/滑块速度由解析式求导；连杆角速度由两端速度定
        let v_crank_com = [-omega * crank_com[1], omega * crank_com[0], 0.0];
        let v_pin = [-omega * pin[1], omega * pin[0], 0.0];
        let dxdth = -r * th0.sin()
            - (r * r * th0.sin() * th0.cos()) / (l * l - r * r * th0.sin() * th0.sin()).max(1e-9).sqrt();
        let v_slider = dxdth * omega;
        let v_rod_com = [0.5 * (v_pin[0] + v_slider), 0.5 * v_pin[1], 0.0];
        let d_end = [l * cos_phi, l * sin_phi, 0.0];
        let v_rel = [v_slider - v_pin[0], -v_pin[1], 0.0];
        let omega_rod = (d_end[0] * v_rel[1] - d_end[1] * v_rel[0]) / (l * l);
        let m_crank = 0.5;
        let m_rod = 0.3;
        let m_slider = 0.4;
        let i_crank = m_crank * r * r / 12.0;
        let i_rod = m_rod * l * l / 12.0;
        let i_slider = m_slider * 0.01 * 0.01 / 6.0;
        let j = format!(
            r#"{{
          "bodies":[
            {{"body_id":"ground","fixed":true,"mass_kg":1.0}},
            {{"body_id":"crank","mass_kg":{},"inertia":[{},{},{}],"initial":{{"pos":[{},{},0.0],"quat":[{},{},{},{}],"vel":[{},{},0.0],"omega":[0,0,{}]}}}},
            {{"body_id":"rod","mass_kg":{},"inertia":[{},{},{}],"initial":{{"pos":[{},{},0.0],"quat":[{},{},{},{}],"vel":[{},{},0.0],"omega":[0,0,{}]}}}},
            {{"body_id":"slider","mass_kg":{},"inertia":[{},{},{}],"initial":{{"pos":[{},0.0,0.0],"quat":[1,0,0,0],"vel":[{},0.0,0.0]}}}}
          ],
          "joints":[
            {{"joint_id":"J_gr","type":"revolute","a":"ground","b":"crank","anchor_a":[0,0,0],"anchor_b":[{},0,0],"axis":[0,0,1]}},
            {{"joint_id":"J_cr","type":"revolute","a":"crank","b":"rod","anchor_a":[{},0,0],"anchor_b":[{},0,0],"axis":[0,0,1]}},
            {{"joint_id":"J_rs","type":"revolute","a":"rod","b":"slider","anchor_a":[{},0,0],"anchor_b":[0,0,0],"axis":[0,0,1]}},
            {{"joint_id":"J_sg","type":"prismatic","a":"ground","b":"slider","anchor_a":[{},0,0],"anchor_b":[0,0,0],"axis":[1,0,0]}}
          ]
        }}"#,
            m_crank, i_crank, i_crank, i_crank, crank_com[0], crank_com[1],
            q_crank[0], q_crank[1], q_crank[2], q_crank[3],
            v_crank_com[0], v_crank_com[1], omega,
            m_rod, i_rod, i_rod, i_rod, rod_com[0], rod_com[1],
            q_rod[0], q_rod[1], q_rod[2], q_rod[3],
            v_rod_com[0], v_rod_com[1], omega_rod,
            m_slider, i_slider, i_slider, i_slider, x_slider, v_slider,
            -0.5 * r, 0.5 * r, -0.5 * l, 0.5 * l, x_slider
        );
        (json::parse(&j).unwrap(), x_slider)
    }

    #[test]
    fn slider_crank_matches_analytic_kinematics() {
        let (r, l, th0, omega) = (0.1f64, 0.3f64, 1.0471975512f64, 2.0f64);
        let (mech, _x0) = slider_crank_mech(r, l, th0, omega);
        let lc = json::parse(r#"{"gravity":[0,0,0],"duration_s":1.2,"dt_s":0.0002}"#).unwrap();
        let res = simulate(&mech, &lc).unwrap();
        let series = res.get("series").and_then(|x| x.as_arr()).unwrap();
        let mut max_err = 0.0f64;
        let mut seen_motion = false;
        for s in series {
            let bodies = s.get("bodies").unwrap();
            let crank_q = bodies.get("crank").and_then(|b| b.get("quat")).and_then(|q| q.as_arr()).unwrap();
            let cq = [
                crank_q[0].as_f64().unwrap(),
                crank_q[1].as_f64().unwrap(),
                crank_q[2].as_f64().unwrap(),
                crank_q[3].as_f64().unwrap(),
            ];
            let th = angle_of(cq);
            let x_analytic = r * th.cos() + (l * l - r * r * th.sin() * th.sin()).max(0.0).sqrt();
            let x_sim = bodies.get("slider").and_then(|b| b.get("pos")).and_then(|p| p.as_arr()).unwrap()[0]
                .as_f64()
                .unwrap();
            let y_sim = bodies.get("slider").and_then(|b| b.get("pos")).and_then(|p| p.as_arr()).unwrap()[1]
                .as_f64()
                .unwrap();
            max_err = max_err.max((x_sim - x_analytic).abs());
            assert!(y_sim.abs() < 1e-3, "滑块横向漂移 {} m", y_sim);
            if (x_sim - x_analytic).abs() > 1e-6 {
                seen_motion = true;
            }
        }
        let drift = res
            .get("summary")
            .and_then(|s| s.get("energy_drift_pct"))
            .and_then(|x| x.as_f64())
            .unwrap();
        assert!(max_err < 2e-3, "滑块位置与解析式最大偏差 {:.4} m 超过 2 mm", max_err);
        assert!(drift.abs() < 2.0, "滑块曲柄能量漂移 {:.2}% 超过 2%", drift);
        let _ = seen_motion;
    }

    #[test]
    fn hinge_lid_open_case_runs() {
        // 装配件开合：底座固定 + 盖板绕铰链（z 轴）翻转，初角速度 4 rad/s → 0.3 s 约 68°
        let mech = json::parse(
            r#"{
          "bodies":[
            {"body_id":"base","fixed":true,"mass_kg":1.0},
            {"body_id":"lid","mass_kg":0.5,"inertia":[0.002,0.002,0.004],
             "initial":{"pos":[0.15,0.0,0.0],"quat":[1,0,0,0],"vel":[0,0.6,0],"omega":[0,0,4.0]}}
          ],
          "joints":[
            {"joint_id":"hinge","type":"revolute","a":"base","b":"lid","anchor_a":[0,0,0],"anchor_b":[-0.15,0,0],"axis":[0,0,1]}
          ]
        }"#,
        )
        .unwrap();
        let lc = json::parse(r#"{"gravity":[0,0,-9.80665],"duration_s":0.3,"dt_s":0.0002}"#).unwrap();
        let res = simulate(&mech, &lc).unwrap();
        let bodies = res.get("bodies").and_then(|x| x.as_arr()).unwrap();
        let lid = bodies.iter().find(|b| b.get("body_id").and_then(|x| x.as_str()) == Some("lid")).unwrap();
        let q = lid.get("quat").and_then(|x| x.as_arr()).unwrap();
        let angle = angle_of([
            q[0].as_f64().unwrap(),
            q[1].as_f64().unwrap(),
            q[2].as_f64().unwrap(),
            q[3].as_f64().unwrap(),
        ]);
        assert!(angle.to_degrees() > 55.0, "盖板 0.3 s 应翻转 >55°，实际 {:.1}°", angle.to_degrees());
        let j = &res.get("joints").and_then(|x| x.as_arr()).unwrap()[0];
        let peak = j.get("peak_force_n").and_then(|x| x.as_f64()).unwrap();
        assert!(peak > 0.5, "铰链反力应非零（向心/重力），实际 {}", peak);
    }

    #[test]
    fn fixed_prismatic_cylindrical_constraints_hold() {
        // 固定副：自由体受重力仍不动；移动副：只能沿 x 滑；圆柱副：径向被约束
        let mech = json::parse(
            r#"{
          "bodies":[
            {"body_id":"ground","fixed":true,"mass_kg":1.0},
            {"body_id":"fixed_box","mass_kg":1.0,"size_m":[0.1,0.1,0.1],"initial":{"pos":[0,0,1],"quat":[1,0,0,0]}},
            {"body_id":"slider","mass_kg":1.0,"size_m":[0.1,0.1,0.1],"initial":{"pos":[0,0,1],"quat":[1,0,0,0],"vel":[0.5,0.3,0.2]}},
            {"body_id":"cyl","mass_kg":1.0,"size_m":[0.1,0.1,0.1],"initial":{"pos":[0,0,0],"quat":[1,0,0,0],"omega":[0,0,2.0],"vel":[0,1,0]}}
          ],
          "joints":[
            {"joint_id":"JF","type":"fixed","a":"ground","b":"fixed_box","anchor_a":[0,0,1],"anchor_b":[0,0,0],"axis":[0,0,1]},
            {"joint_id":"JP","type":"prismatic","a":"ground","b":"slider","anchor_a":[0,0,1],"anchor_b":[0,0,0],"axis":[1,0,0]},
            {"joint_id":"JC","type":"cylindrical","a":"ground","b":"cyl","anchor_a":[0,0,0],"anchor_b":[0,0,0],"axis":[0,0,1]}
          ]
        }"#,
        )
        .unwrap();
        let lc = json::parse(r#"{"gravity":[0,0,-9.80665],"duration_s":0.5,"dt_s":0.0005}"#).unwrap();
        let res = simulate(&mech, &lc).unwrap();
        let bodies = res.get("bodies").and_then(|x| x.as_arr()).unwrap();
        let get = |id: &str| bodies.iter().find(|b| b.get("body_id").and_then(|x| x.as_str()) == Some(id)).unwrap();
        let p = |b: &Json| -> V3 {
            let a = b.get("pos").and_then(|x| x.as_arr()).unwrap();
            [a[0].as_f64().unwrap(), a[1].as_f64().unwrap(), a[2].as_f64().unwrap()]
        };
        let pf = p(get("fixed_box"));
        assert!((pf[0]).abs() < 1e-6 && (pf[1]).abs() < 1e-6 && (pf[2] - 1.0).abs() < 1e-6, "固定副应不动 {:?}", pf);
        let ps = p(get("slider"));
        // 移动副：y,z 保持初始（0, 1.0），x 应滑动约 0.5 m/s × 0.5 s = 0.25 m
        assert!(ps[1].abs() < 1e-3 && (ps[2] - 1.0).abs() < 1e-3, "移动副横向漂移 {:?}", ps);
        assert!((ps[0] - 0.25).abs() < 0.03, "移动副 x 位移应约 0.25 m，实际 {}", ps[0]);
        // 圆柱副：径向位移被约束（x 方向保持在 0）
        let pc = p(get("cyl"));
        assert!(pc[0].abs() < 1e-3, "圆柱副径向应保持 x≈0，实际 {:?}", pc);
    }
}
