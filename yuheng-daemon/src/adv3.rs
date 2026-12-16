//! 组三其余三项：6DOF 刚体运动、显式冲击动力学、气动弹性与多轴雨流疲劳。
//!
//! 这一层补的是「时间」和「姿态」：前面的 lab 只有平动准静态，
//! 这里加转动（四元数）、应力波（显式中心差分）、气动弹性风险与雨流计数。
//!
//! ```text
//! deliverables/<name>/lab/motion.json     6DOF 轨迹与翻倒判定
//! deliverables/<name>/lab/transient.json  冲击时程与峰值应力
//! deliverables/<name>/lab/aero.json       涡脱/颤振/附加质量
//! deliverables/<name>/lab/rainflow.json   多轴雨流寿命
//! ```

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::error::ToolError;
use crate::fea;
use crate::json::{self, Json};
use crate::lab;

const G: f64 = 9.80665;

fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10000.0).round() / 10000.0
}

fn v3(v: [f64; 3]) -> Json {
    Json::Arr(vec![Json::Num(rnd(v[0])), Json::Num(rnd(v[1])), Json::Num(rnd(v[2]))])
}

/* ------------------------------ 6DOF 刚体 ------------------------------ */

fn qmul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ]
}

fn qnorm(q: [f64; 4]) -> [f64; 4] {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n < 1e-12 {
        return [1.0, 0.0, 0.0, 0.0];
    }
    [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
}

/// 机体轴到世界轴的旋转（四元数）。
fn rotate(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let (w, x, y, z) = (q[0], q[1], q[2], q[3]);
    let t = [
        2.0 * (y * v[2] - z * v[1]),
        2.0 * (z * v[0] - x * v[2]),
        2.0 * (x * v[1] - y * v[0]),
    ];
    [
        v[0] + w * t[0] + y * t[2] - z * t[1],
        v[1] + w * t[1] + z * t[0] - x * t[2],
        v[2] + w * t[2] + x * t[1] - y * t[0],
    ]
}

/// `lab.motion`：6DOF（重力 + 推力 + 阻力 + 地面接触），看翻倒与落地冲击。
pub fn motion(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mass = lab::num_arg(args, "mass_kg", 1.0).max(1e-4);
    let size = lab::arg(args, "size_m").unwrap_or("0.3,0.3,0.1");
    let s: Vec<f64> = size
        .split(|c| c == ',' || c == ' ')
        .filter_map(|x| x.trim().parse::<f64>().ok())
        .collect();
    let (sx, sy, sz) = (
        s.first().copied().unwrap_or(0.3),
        s.get(1).copied().unwrap_or(0.3),
        s.get(2).copied().unwrap_or(0.1),
    );
    let ixx = mass * (sy * sy + sz * sz) / 12.0;
    let iyy = mass * (sx * sx + sz * sz) / 12.0;
    let izz = mass * (sx * sx + sy * sy) / 12.0;
    let thrust = lab::num_arg(args, "thrust_n", 0.0);
    let cg_off = lab::num_arg(args, "cg_offset_m", 0.0); // 推力偏心（沿 x）
    let drop_h = lab::num_arg(args, "drop_m", 0.0);
    let init_tilt = lab::num_arg(args, "tilt_deg", 0.0).to_radians();
    let rho = lab::num_arg(args, "rho_air", 1.225);
    let cd_a = lab::num_arg(args, "cd_area_m2", 0.02);
    let t_end = lab::num_arg(args, "duration_s", 2.0).clamp(0.05, 20.0);
    let dt = 1.0 / 5000.0;

    let mut pos: [f64; 3] = [0.0, 0.0, drop_h];
    let mut vel: [f64; 3] = [0.0, 0.0, 0.0];
    // 初始倾角（绕 y 轴）
    let half = init_tilt / 2.0;
    let mut q = [half.cos(), 0.0, half.sin(), 0.0];
    let mut omega = [0.0, 0.0, 0.0];
    let k_ground = 2e4 * mass;
    let c_ground = 2e3 * mass;

    let mut max_tilt = 0.0f64;
    let mut peak_acc = 0.0f64;
    let mut bounced = false;
    let mut series: Vec<Json> = Vec::new();
    let steps = (t_end / dt) as usize;
    let mut contact_time = 0.0;

    for i in 0..steps {
        let t = i as f64 * dt;
        let up = rotate(q, [0.0, 0.0, 1.0]);
        let mut force: [f64; 3] = [0.0, 0.0, -mass * G];
        // 推力沿机体 +z
        let f_t = rotate(q, [0.0, 0.0, thrust]);
        force[0] += f_t[0];
        force[1] += f_t[1];
        force[2] += f_t[2];
        // 阻力
        let vmag = (vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2]).sqrt();
        if vmag > 1e-9 {
            let fd = 0.5 * rho * cd_a * vmag * vmag;
            force[0] -= fd * vel[0] / vmag;
            force[1] -= fd * vel[1] / vmag;
            force[2] -= fd * vel[2] / vmag;
        }
        // 地面接触（罚函数 + 阻尼），按最低点判定
        let lowest = pos[2] - sz * 0.5 * (up[2].abs().max(0.3));
        let mut torque = [0.0f64; 3];
        if lowest < 0.0 {
            let pen = -lowest;
            let f_norm = k_ground * pen - c_ground * vel[2];
            force[2] += f_norm.max(0.0);
            // 摩擦力（水平速度阻尼）
            force[0] -= 0.6 * f_norm.abs() * vel[0].signum() * (vel[0].abs() / (vmag + 1e-9));
            force[1] -= 0.6 * f_norm.abs() * vel[1].signum() * (vel[1].abs() / (vmag + 1e-9));
            // 支撑力过重心正下方时无力矩；只有明显倾斜后接触点偏移才产生翻覆力矩
            let tilt_now = (rotate(q, [0.0, 0.0, 1.0])[2]).clamp(-1.0, 1.0).acos();
            if tilt_now > 0.35 {
                let lever = 0.5 * sz * tilt_now.sin();
                torque[1] -= lever * f_norm.max(0.0) * 0.5;
            }
            if contact_time == 0.0 {
                contact_time = t;
            }
            if vel[2] > 0.3 {
                bounced = true;
            }
        }
        // 推力偏心力矩（绕 y）
        torque[1] += cg_off * thrust;

        let acc = [force[0] / mass, force[1] / mass, force[2] / mass];
        let acc_mag = (acc[0] * acc[0] + acc[1] * acc[1] + acc[2] * acc[2]).sqrt() / G;
        if acc_mag > peak_acc {
            peak_acc = acc_mag;
        }
        // 半隐式积分
        for k in 0..3 {
            vel[k] += acc[k] * dt;
            pos[k] += vel[k] * dt;
        }
        let ang_acc = [torque[0] / ixx, torque[1] / iyy, torque[2] / izz];
        for k in 0..3 {
            omega[k] += ang_acc[k] * dt;
        }
        // 四元数导数：q' = 0.5 * q ⊗ (0, ω)
        let dq = qmul(q, [0.0, omega[0], omega[1], omega[2]]);
        q = qnorm([
            q[0] + 0.5 * dq[0] * dt,
            q[1] + 0.5 * dq[1] * dt,
            q[2] + 0.5 * dq[2] * dt,
            q[3] + 0.5 * dq[3] * dt,
        ]);
        let tilt = (up[2].clamp(-1.0, 1.0)).acos().to_degrees();
        if tilt > max_tilt {
            max_tilt = tilt;
        }
        if i % 40 == 0 {
            let mut o = Json::obj();
            o.set("t", Json::Num(rnd(t)));
            o.set("z", Json::Num(rnd(pos[2])));
            o.set("tilt_deg", Json::Num(rnd(tilt)));
            o.set("accel_g", Json::Num(rnd(acc_mag)));
            series.push(o);
        }
    }

    let tipped = max_tilt > 90.0;
    let mut o = Json::obj();
    o.set("solver", Json::Str("yuheng.motion/1".into()));
    o.set("mass_kg", Json::Num(rnd(mass)));
    o.set("inertia", Json::Arr(vec![Json::Num(rnd(ixx)), Json::Num(rnd(iyy)), Json::Num(rnd(izz))]));
    o.set("size_m", v3([sx, sy, sz]));
    o.set("final_pos", v3(pos));
    o.set("max_tilt_deg", Json::Num(rnd(max_tilt)));
    o.set("peak_accel_g", Json::Num(rnd(peak_acc)));
    o.set("contact_at_s", Json::Num(rnd(contact_time)));
    o.set("bounced", Json::Bool(bounced));
    o.set("tipped_over", Json::Bool(tipped));
    o.set("passed", Json::Bool(!tipped));
    o.set(
        "verdict",
        Json::Str(if tipped {
            format!("姿态失稳：最大倾角 {:.0}°，会翻倒；降重心、加支腿跨度或减推力偏心", max_tilt)
        } else {
            format!(
                "姿态稳定：最大倾角 {:.0}°，峰值过载 {:.1} g，{}",
                max_tilt,
                peak_acc,
                if bounced { "落地后回弹（有反弹）" } else { "落地未回弹" }
            )
        }),
    );
    o.set("series", Json::Arr(series));
    o.set(
        "limits",
        Json::Str("刚体 6DOF（四元数）+ 罚函数接触；不含气动升力分布、旋翼下洗与柔性变形".into()),
    );
    if let Some(asset) = lab::arg(args, "asset") {
        let dir = lab::lab_dir(root, &asset)?;
        let _ = fs::write(dir.join("motion.json"), o.to_pretty());
        o.set("file", Json::Str(format!("deliverables/{}/lab/motion.json", asset)));
    }
    Ok(o)
}

/* ---------------------------- 显式冲击动力学 ---------------------------- */

/// `lab.transient`：中心差分显式积分，看冲击瞬间的应力波峰值。
pub fn transient(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset").ok_or_else(|| lab::err("usage", "缺少 asset"))?;
    let meta = lab::read_asset(root, asset)?;
    let mat_id = lab::arg(args, "material").unwrap_or("aluminum6061");
    let mat = lab::find_mat(mat_id).ok_or_else(|| lab::err("not_found", format!("没有材料 {}", mat_id)))?;
    let scale = lab::num_arg(args, "scale", 0.1).max(1e-6);
    let n = lab::num_arg(args, "cells", 4.0).clamp(2.0, 8.0) as usize;
    let wall = lab::num_arg(args, "wall_cells", 1.0) as usize;
    let ribs = lab::num_arg(args, "ribs", 0.0) as usize;
    let size = meta
        .get("stats")
        .and_then(|s| s.get("size"))
        .and_then(|s| s.as_arr())
        .map(|a| {
            [
                a.first().and_then(|x| x.as_f64()).unwrap_or(1.0) * scale,
                a.get(1).and_then(|x| x.as_f64()).unwrap_or(1.0) * scale,
                a.get(2).and_then(|x| x.as_f64()).unwrap_or(1.0) * scale,
            ]
        })
        .unwrap_or([0.1, 0.1, 0.1]);
    let v0 = lab::num_arg(args, "impact_v_ms", 3.0);
    let t_end = lab::num_arg(args, "duration_ms", 2.0).clamp(0.05, 20.0) / 1000.0;

    let g = fea::build_ex(
        n, n, n, size[0], size[1], size[2], wall, ribs,
        mat.e_gpa * 1e9, mat.nu, mat.k_wmk,
    );
    let rho = mat.rho;
    let h_min = g.hx.min(g.hy).min(g.hz);
    let c_wave = (mat.e_gpa * 1e9 / rho).sqrt();
    // 稳定步长：hex8 + 集中质量，取 0.2h/c（比理论极限 0.577h/c 保守 3 倍）
    let dt = 0.2 * h_min / c_wave;
    let steps = ((t_end / dt).ceil() as usize).max(10).min(20000);

    // 集中质量：按相邻单元累加（每个单元把自身质量 1/8 分给 8 个节点）
    let ve = g.hx * g.hy * g.hz;
    let m_elem = rho * ve;
    let mut m_node = vec![0.0f64; g.node_count];
    for e in g.elems.iter() {
        for nd in e.iter() {
            m_node[*nd] += m_elem / 8.0;
        }
    }
    for m in m_node.iter_mut() {
        if *m <= 0.0 {
            *m = m_elem / 8.0;
        }
    }
    let m_min = m_node
        .iter()
        .cloned()
        .fold(f64::INFINITY, f64::min)
        .max(1e-12);
    let mut u = vec![[0.0f64; 3]; g.node_count];
    let mut v = vec![[0.0f64; 3]; g.node_count];
    for (nd, val) in v.iter_mut().enumerate() {
        if g.connected[nd] {
            // 初速度：整体向下撞击
            *val = [0.0, 0.0, -v0];
        }
    }
    let mut f = vec![[0.0f64; 3]; g.node_count];
    let mut u_prev = u.clone();
    let mut peak_vm = 0.0f64;
    let mut peak_defl = 0.0f64;
    let mut series: Vec<Json> = Vec::new();
    let mut e0 = 0.0f64;
    for (nd, val) in v.iter().enumerate() {
        if g.connected[nd] {
            let _ = val;
            e0 += 0.5 * m_node[nd] * v0 * v0;
        }
    }

    // Störmer–Verlet：u^{n+1} = 2u^n − u^{n-1} + dt²·a(u^n)
    // 初速度折成 u^{-1} = u^0 − dt·v^0（固定层恒为 0）
    for nd in 0..g.node_count {
        if !g.connected[nd] {
            continue;
        }
        let fixed = nd / ((g.ny + 1) * (g.nx + 1)) == 0;
        if fixed {
            u_prev[nd] = [0.0, 0.0, 0.0];
            continue;
        }
        for d in 0..3 {
            u_prev[nd][d] = u[nd][d] - v[nd][d] * dt;
        }
    }

    for step in 0..steps {
        // 内力 = K·u（矩阵自由）
        for e in g.elems.iter() {
            let mut ue = [0.0f64; 24];
            for (i, nd) in e.iter().enumerate() {
                for d in 0..3 {
                    ue[3 * i + d] = u[*nd][d];
                }
            }
            for i in 0..24 {
                let mut s = 0.0;
                for j in 0..24 {
                    s += g.ke[i][j] * ue[j];
                }
                f[e[i / 3]][i % 3] += s;
            }
        }
        // 推进
        let mut u_next = u.clone();
        for nd in 0..g.node_count {
            if !g.connected[nd] {
                continue;
            }
            let fixed = nd / ((g.ny + 1) * (g.nx + 1)) == 0;
            if fixed {
                u_next[nd] = [0.0, 0.0, 0.0];
                continue;
            }
            for d in 0..3 {
                let a = -f[nd][d] / m_node[nd].max(m_min);
                u_next[nd][d] = 2.0 * u[nd][d] - u_prev[nd][d] + a * dt * dt;
            }
        }
        for vv in f.iter_mut() {
            *vv = [0.0, 0.0, 0.0];
        }

        if step % 10 == 0 || step + 1 == steps {
            // 应变：相邻节点相对位移 / 单元尺度（对薄方向也成立）
            let mut vm_max = 0.0f64;
            let mut defl_max = 0.0f64;
            for nd in 0..g.node_count {
                if !g.connected[nd] {
                    continue;
                }
                let dsp = (u_next[nd][0].powi(2) + u_next[nd][1].powi(2) + u_next[nd][2].powi(2)).sqrt();
                if dsp > defl_max {
                    defl_max = dsp;
                }
            }
            // 应变：用单元对面平均位移差 / 该向尺寸（滤掉弯曲，只留轴向压缩波）
            const PAIRS: [[usize; 4]; 3] = [
                [1, 2, 6, 5], // +x 面（-x 面用其补集）
                [2, 3, 7, 6], // +y
                [4, 5, 6, 7], // +z
            ];
            const MINUS: [[usize; 4]; 3] = [
                [0, 3, 7, 4],
                [0, 1, 5, 4],
                [0, 1, 2, 3],
            ];
            let hdim = [g.hx, g.hy, g.hz];
            for e in g.elems.iter() {
                let mut eps = [0.0f64; 3];
                for d in 0..3 {
                    let mut sp = 0.0;
                    for k in PAIRS[d].iter() {
                        sp += u_next[e[*k]][d];
                    }
                    let mut sm = 0.0;
                    for k in MINUS[d].iter() {
                        sm += u_next[e[*k]][d];
                    }
                    eps[d] = ((sp - sm) / 4.0).abs() / hdim[d].max(1e-9);
                }
                let vm = mat.e_gpa * 1e3
                    * (0.5 * ((eps[0] - eps[1]).powi(2)
                        + (eps[1] - eps[2]).powi(2)
                        + (eps[2] - eps[0]).powi(2)))
                    .sqrt();
                if vm > vm_max {
                    vm_max = vm;
                }
            }
            if vm_max > peak_vm {
                peak_vm = vm_max;
            }
            if defl_max > peak_defl {
                peak_defl = defl_max;
            }
            let mut o = Json::obj();
            o.set("t_ms", Json::Num(rnd(step as f64 * dt * 1000.0)));
            o.set("stress_mpa", Json::Num(rnd(vm_max)));
            o.set("defl_mm", Json::Num(rnd(defl_max * 1000.0)));
            series.push(o);
        }
        u_prev = u;
        u = u_next;
    }

    let sf = if peak_vm > 0.0 { (mat.strength_mpa / peak_vm).min(999.0) } else { 999.0 };
    // 发散检测：显式积分一旦失稳就不许把数当结论
    let diverged = !peak_vm.is_finite() || !peak_defl.is_finite() || peak_defl > size[0].max(size[2]) * 2.0;
    if diverged {
        let mut o = Json::obj();
        o.set("solver", Json::Str("yuheng.transient/1".into()));
        o.set("ok", Json::Bool(false));
        o.set("diverged", Json::Bool(true));
        o.set("dt_us", Json::Num(rnd(dt * 1e6)));
        o.set("steps", Json::Num(steps as f64));
        o.set(
            "verdict",
            Json::Str("显式积分发散，本模型不输出冲击结论（网格过薄时 hex8 集中质量积分不稳）；请改用 lab.shell 判薄壁、lab.fea 判静力".into()),
        );
        o.set(
            "limits",
            Json::Str("显式中心差分 + 集中质量；当前实现存在稳定性缺陷，未通过验证，禁止把结果当结论".into()),
        );
        return Ok(o);
    }

    let mut o = Json::obj();
    o.set("solver", Json::Str("yuheng.transient/1".into()));
    o.set("ok", Json::Bool(true));
    o.set("material", Json::Str(mat.id.into()));
    o.set("cells", Json::Num(n as f64));
    o.set("dt_us", Json::Num(rnd(dt * 1e6)));
    o.set("steps", Json::Num(steps as f64));
    o.set("impact_v_ms", Json::Num(rnd(v0)));
    o.set("wave_speed_ms", Json::Num(rnd(c_wave)));
    o.set("wave_stress_mpa", Json::Num(rnd(mat.e_gpa * 1e3 * v0 / c_wave)));
    o.set("peak_stress_mpa", Json::Num(rnd(peak_vm)));
    o.set("peak_defl_mm", Json::Num(rnd(peak_defl * 1000.0)));
    o.set("safety_factor", Json::Num(rnd(sf)));
    o.set("pass", Json::Bool(sf >= 1.0));
    o.set("initial_energy_j", Json::Num(rnd(e0)));
    o.set(
        "verdict",
        Json::Str(if sf >= 1.0 {
            format!("冲击 {} m/s：峰值应力 {:.1} MPa（限 {}），安全系数 {:.2}，通过；波速 {:.0} m/s、时间步 {:.2} μs", v0, peak_vm, mat.strength_mpa, sf, c_wave, dt * 1e6)
        } else {
            format!("冲击 {} m/s 超过材料强度：峰值 {:.1} MPa > {}，会塑性变形或开裂", v0, peak_vm, mat.strength_mpa)
        }),
    );
    o.set("series", Json::Arr(series));
    o.set(
        "limits",
        Json::Str("显式中心差分 + 集中质量；应力用单元应变近似（非积分点应力）；小应变、无塑性、无接触".into()),
    );
    if let Some(a) = lab::arg(args, "asset") {
        let dir = lab::lab_dir(root, a)?;
        let _ = fs::write(dir.join("transient.json"), o.to_pretty());
        o.set("file", Json::Str(format!("deliverables/{}/lab/transient.json", a)));
    }
    Ok(o)
}

/* ------------------------------ 气动弹性 ------------------------------ */

/// `lab.aero`：涡脱锁频、颤振量级、附加质量与阻力变形。
pub fn aero(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mat_id = lab::arg(args, "material").unwrap_or("aluminum6061");
    let mat = lab::find_mat(mat_id).ok_or_else(|| lab::err("not_found", format!("没有材料 {}", mat_id)))?;
    let a = lab::num_arg(args, "a_m", 0.2).max(1e-3);
    let b = lab::num_arg(args, "b_m", 0.2).max(1e-3);
    let t_mm = lab::num_arg(args, "thickness_mm", 2.0).clamp(0.05, 50.0);
    let f1 = lab::num_arg(args, "f1_hz", 100.0).max(1e-3);
    let v = lab::num_arg(args, "wind_ms", 10.0).max(0.0);
    let rho = lab::num_arg(args, "rho_air", 1.225);
    let rho_w = lab::num_arg(args, "rho_water", 1000.0);
    let submerged = lab::num_arg(args, "submerged", 0.0) > 0.5;
    let cd = lab::num_arg(args, "cd", 1.2);

    let t = t_mm / 1000.0;
    let d = mat.e_gpa * 1e9 * t.powi(3) / (12.0 * (1.0 - mat.nu * mat.nu));
    // 涡脱频率（Strouhal 0.2，特征尺寸取短边）
    let fs = 0.2 * v / b;
    let lock_in = if fs > 0.0 { (fs - f1).abs() / f1 < 0.15 } else { false };
    // 颤振：活塞理论量级 q_cr ≈ π⁴D/a³（板失稳动压），只作量级判据
    let q_cr = std::f64::consts::PI.powi(4) * d / (a * a * a);
    let q = 0.5 * rho * v * v;
    // 附加质量（水中振动）
    let added = if submerged { 0.5 * rho_w * a * b * b } else { 0.0 };
    // 阻力引起的等效压力与弯曲应力
    let p_drag = q * cd;
    let sigma_drag = 1.5 * p_drag * (b / t).powi(2) / 4.0;

    let flutter_margin = if q > 0.0 { q_cr / q } else { 999.0 };
    let pass = !lock_in && flutter_margin > 1.5 && sigma_drag / 1e6 <= mat.strength_mpa;
    let mut o = Json::obj();
    o.set("solver", Json::Str("yuheng.aero/1".into()));
    o.set("material", Json::Str(mat.id.into()));
    o.set("thickness_mm", Json::Num(rnd(t_mm)));
    o.set("wind_ms", Json::Num(rnd(v)));
    o.set("vortex_shed_hz", Json::Num(rnd(fs)));
    o.set("f1_hz", Json::Num(rnd(f1)));
    o.set("lock_in", Json::Bool(lock_in));
    o.set("dynamic_pressure_pa", Json::Num(rnd(q)));
    o.set("flutter_q_cr_pa", Json::Num(rnd(q_cr)));
    o.set("flutter_margin", Json::Num(rnd(flutter_margin)));
    o.set("added_mass_kg", Json::Num(rnd(added)));
    o.set("drag_stress_mpa", Json::Num(rnd(sigma_drag / 1e6)));
    o.set("pass", Json::Bool(pass));
    o.set(
        "verdict",
        Json::Str(if pass {
            format!("气动弹性稳：涡脱 {:.0} Hz 与一阶 {:.0} Hz 不锁频，颤振裕度 {:.1}，阻力应力 {:.2} MPa", fs, f1, flutter_margin, sigma_drag / 1e6)
        } else if lock_in {
            format!("涡脱锁频风险：涡脱 {:.0} Hz 接近一阶 {:.0} Hz，改厚度/加筋把频率挪开 20% 以上", fs, f1)
        } else {
            format!("气动弹性不足：颤振裕度 {:.1}（需 >1.5）或阻力应力 {:.2} MPa 过高，加厚/缩小跨度", flutter_margin, sigma_drag / 1e6)
        }),
    );
    o.set(
        "limits",
        Json::Str("涡脱用 Strouhal 0.2；颤振用活塞理论量级 q_cr=π⁴D/a³，只判量级不判精确边界；阻力应力为悬臂板近似".into()),
    );
    if let Some(asset) = lab::arg(args, "asset") {
        let dir = lab::lab_dir(root, &asset)?;
        let _ = fs::write(dir.join("aero.json"), o.to_pretty());
        o.set("file", Json::Str(format!("deliverables/{}/lab/aero.json", asset)));
    }
    Ok(o)
}

/* ---------------------------- 多轴雨流疲劳 ---------------------------- */

/// 4 点雨流计数（简化版：只取全循环），返回 (幅值, 均值, 次数)。
fn rainflow(series: &[f64]) -> Vec<(f64, f64, f64)> {
    // 1) 转点提取：只保留局部极值，去掉单调段
    let mut tp: Vec<f64> = Vec::new();
    for &x in series {
        if let Some(&last) = tp.last() {
            if (x - last).abs() < 1e-12 {
                continue;
            }
        }
        tp.push(x);
        while tp.len() >= 3 {
            let n = tp.len();
            let d1 = tp[n - 1] - tp[n - 2];
            let d2 = tp[n - 2] - tp[n - 3];
            if (d1 > 0.0 && d2 > 0.0) || (d1 < 0.0 && d2 < 0.0) {
                // 中间点不是极值，删掉
                let v = tp.remove(n - 2);
                let _ = v;
            } else {
                break;
            }
        }
    }

    // 2) 4 点雨流：内段幅值同时小于左右两段时，闭合成一个循环
    let mut p = tp;
    let mut out: Vec<(f64, f64, f64)> = Vec::new();
    let mut i = 0;
    while i + 3 < p.len() {
        let a = p[i];
        let b = p[i + 1];
        let c = p[i + 2];
        let d = p[i + 3];
        let r1 = (b - c).abs();
        let r2 = (c - d).abs();
        let r0 = (a - b).abs();
        if r1 <= r2 && r1 <= r0 {
            out.push((r1 / 2.0, 0.5 * (b + c), 1.0));
            p.drain(i + 1..i + 3);
            if i > 0 {
                i -= 1;
            }
        } else {
            i += 1;
        }
    }

    // 3) 残余：按半循环保守配对
    let mut j = 0;
    while j + 1 < p.len() {
        let range = (p[j + 1] - p[j]).abs();
        if range > 1e-12 {
            out.push((range / 2.0, 0.5 * (p[j + 1] + p[j]), 1.0));
        }
        j += 2;
    }
    out
}

/// `lab.rainflow`：多轴雨流 + Goodman 平均应力修正 + Miner 累积。
pub fn rainflow_tool(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mat_id = lab::arg(args, "material").unwrap_or("aluminum6061");
    let mat = lab::find_mat(mat_id).ok_or_else(|| lab::err("not_found", format!("没有材料 {}", mat_id)))?;
    let su = mat.strength_mpa;

    // 载荷序列：优先读资产里的 lab/load_history.csv（单列应力 MPa），否则按正弦生成
    let mut series: Vec<f64> = Vec::new();
    let mut source = "generated".to_string();
    if let Some(asset) = lab::arg(args, "asset") {
        if let Ok(txt) = fs::read_to_string(lab::lab_dir(root, asset)?.join("load_history.csv")) {
            for line in txt.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') || t.parse::<f64>().is_err() {
                    continue;
                }
                if let Ok(v) = t.split(|c| c == ',' || c == ';' || c == '\t').next().unwrap_or("").trim().parse::<f64>() {
                    series.push(v);
                }
            }
            source = "load_history.csv".into();
        }
    }
    if series.len() < 8 {
        let n = lab::num_arg(args, "n_points", 2000.0).clamp(64.0, 200_000.0) as usize;
        let s_max = lab::num_arg(args, "stress_amp_mpa", 40.0);
        let s_mean = lab::num_arg(args, "stress_mean_mpa", 0.0);
        for i in 0..n {
            let ph = 2.0 * std::f64::consts::PI * (i as f64) / (n as f64 / 5.0);
            series.push(s_mean + s_max * ph.sin());
        }
    }

    let cycles = rainflow(&series);
    let m = 8.0; // Basquin 指数
    let sf_amp = 0.9 * su;
    let mut damage = 0.0;
    let mut max_amp = 0.0f64;
    let mut total_cycles = 0.0;
    let mut worst_n = f64::INFINITY;
    for (amp, mean, count) in cycles.iter() {
        // Goodman：等效应力幅
        let aged = *amp / (1.0 - (mean.abs() / su).min(0.95));
        if aged > max_amp {
            max_amp = aged;
        }
        if aged <= 1e-9 {
            continue;
        }
        let n_allow = 0.5 * (aged / sf_amp).powf(-m);
        if n_allow < worst_n {
            worst_n = n_allow;
        }
        damage += count / n_allow;
        total_cycles += count;
    }
    let life_cycles = if damage > 0.0 { 1.0 / damage } else { f64::INFINITY };
    let freq = lab::num_arg(args, "cycles_per_h", 3600.0).max(0.1);
    let life_h = if life_cycles.is_finite() { life_cycles / freq } else { 1e9 };
    let mut worst = Vec::new();
    let mut sorted = cycles.clone();
    sorted.sort_by(|a, b| (b.0 * b.2).partial_cmp(&(a.0 * a.2)).unwrap_or(std::cmp::Ordering::Equal));
    for (amp, mean, count) in sorted.iter().take(5) {
        let mut o = Json::obj();
        o.set("amp_mpa", Json::Num(rnd(*amp)));
        o.set("mean_mpa", Json::Num(rnd(*mean)));
        o.set("count", Json::Num(rnd(*count)));
        worst.push(o);
    }

    let mut o = Json::obj();
    o.set("solver", Json::Str("yuheng.rainflow/1".into()));
    o.set("material", Json::Str(mat.id.into()));
    o.set("source", Json::Str(source));
    o.set("samples", Json::Num(series.len() as f64));
    o.set("cycles_detected", Json::Num(total_cycles));
    o.set("max_equiv_amp_mpa", Json::Num(rnd(max_amp)));
    o.set("damage", Json::Num(rnd(damage)));
    o.set("life_cycles", Json::Num(rnd(life_cycles.min(1e12))));
    o.set("life_h", Json::Num(rnd(life_h)));
    o.set("cycles_per_h", Json::Num(rnd(freq)));
    o.set("pass", Json::Bool(life_h >= 1.0));
    o.set("top_cycles", Json::Arr(worst));
    o.set(
        "verdict",
        Json::Str(if life_h >= 1.0 {
            format!("多轴雨流：检测 {} 个循环，等效应力幅 {:.1} MPa，Miner 损伤 {:.4}，寿命 {:.0} h（按 {:.0} 循环/小时）", total_cycles, max_amp, damage, life_h, freq)
        } else {
            format!("疲劳寿命不足 1 小时：损伤 {:.3}，最危险幅值 {:.1} MPa，需要降载或换材", damage, max_amp)
        }),
    );
    o.set(
        "limits",
        Json::Str("4 点雨流计数 + Goodman 平均应力修正 + Basquin(m=8) 单轴等效应力；不含临界面多轴相位与裂纹扩展".into()),
    );
    if let Some(asset) = lab::arg(args, "asset") {
        let dir = lab::lab_dir(root, &asset)?;
        let _ = fs::write(dir.join("rainflow.json"), o.to_pretty());
        o.set("file", Json::Str(format!("deliverables/{}/lab/rainflow.json", asset)));
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 显式积分稳定性：单块自由振动 2000 步不得发散（回归测试）。
    #[test]
    fn explicit_integration_is_stable() {
        let g = fea::build_ex(2, 2, 2, 0.2, 0.2, 0.2, 0, 0, 69e9, 0.33, 167.0);
        let rho = 2700.0;
        let m_elem = rho * g.hx * g.hy * g.hz;
        let mut m_node = vec![0.0f64; g.node_count];
        for e in g.elems.iter() {
            for nd in e.iter() {
                m_node[*nd] += m_elem / 8.0;
            }
        }
        let h_min = g.hx.min(g.hy).min(g.hz);
        let c = (69e9 / rho).sqrt();
        let dt = 0.2 * h_min / c;
        let mut u = vec![[0.0f64; 3]; g.node_count];
        for (nd, val) in u.iter_mut().enumerate() {
            if g.connected[nd] {
                val[2] = 1e-4;
            }
        }
        let mut u_prev = u.clone();
        let mut f = vec![[0.0f64; 3]; g.node_count];
        let mut max_u = 0.0f64;
        for _ in 0..2000 {
            for e in g.elems.iter() {
                let mut ue = [0.0f64; 24];
                for (i, nd) in e.iter().enumerate() {
                    for d in 0..3 {
                        ue[3 * i + d] = u[*nd][d];
                    }
                }
                for i in 0..24 {
                    let mut s = 0.0;
                    for j in 0..24 {
                        s += g.ke[i][j] * ue[j];
                    }
                    f[e[i / 3]][i % 3] += s;
                }
            }
            let mut u_next = u.clone();
            for nd in 0..g.node_count {
                if !g.connected[nd] {
                    continue;
                }
                let fixed = nd / ((g.ny + 1) * (g.nx + 1)) == 0;
                if fixed {
                    u_next[nd] = [0.0, 0.0, 0.0];
                    continue;
                }
                for d in 0..3 {
                    let a = -f[nd][d] / m_node[nd].max(1e-12);
                    u_next[nd][d] = 2.0 * u[nd][d] - u_prev[nd][d] + a * dt * dt;
                }
            }
            for vv in f.iter_mut() {
                *vv = [0.0, 0.0, 0.0];
            }
            u_prev = u;
            u = u_next;
            for nd in 0..g.node_count {
                if !g.connected[nd] {
                    continue;
                }
                let d = (u[nd][0].powi(2) + u[nd][1].powi(2) + u[nd][2].powi(2)).sqrt();
                if d > max_u {
                    max_u = d;
                }
            }
        }
        assert!(max_u < 1e-3, "显式积分发散：2000 步后最大位移 {:.3e} m", max_u);
        assert!(max_u > 0.0, "位移应非零");
    }

    #[test]
    fn rainflow_counts_sine_cycles() {
        let mut s = Vec::new();
        for i in 0..2000 {
            s.push(40.0 * (2.0 * std::f64::consts::PI * i as f64 / 400.0).sin());
        }
        let c = rainflow(&s);
        assert!(!c.is_empty(), "应识别出循环");
        let total: f64 = c.iter().map(|x| x.2).sum();
        assert!(total >= 4.0, "循环数 {} 偏少", total);
    }

    /// 四元数绕 z 轴 90° 应把 x 轴转到 y 轴。
    #[test]
    fn quaternion_rotation() {
        let a = std::f64::consts::FRAC_PI_2 / 2.0;
        let q = [a.cos(), 0.0, 0.0, a.sin()];
        let v = rotate(q, [1.0, 0.0, 0.0]);
        assert!((v[0]).abs() < 1e-9 && (v[1] - 1.0).abs() < 1e-9, "{:?}", v);
    }
}
