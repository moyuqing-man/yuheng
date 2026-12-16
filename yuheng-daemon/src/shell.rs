//! 薄壁板壳（shell）：Kirchhoff 薄板 13 点双调和差分 + 解析屈曲。
//!
//! 为什么不用体素：fea 的 hex8 把壁厚量化到网格尺度（8 格时壳厚≈12 mm），
//! 薄壁件被系统性算硬，安全系数顶到 999。这里显式给真实壁厚 t。
//!
//! 为什么不用 Mindlin 壳单元：先求「可信」再求「通用」。四节点 Mindlin 板
//! 在 1 点减缩积分下有沙漏，实测方板挠度偏差 500 倍，不如退一步用
//! Kirchhoff 薄板差分——它对薄板（t/b < 1/20）本来就是正确理论，且能直接对标解析解。
//!
//! ```text
//! D∇⁴w = q,  D = E t³ / (12(1-ν²))
//! 固支: w=0, ∂w/∂n=0 ; 简支: w=0, M_n=0
//! σ = 6M/t²,  M = -D(w_xx + ν w_yy)
//! ```
//!
//! 限制写在返回值的 limits 里：薄板理论，不含横向剪切、膜-弯耦合、开孔与加筋。

use std::collections::HashMap;
use std::f64::consts::PI;
use std::fs;
use std::path::Path;

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::lab;

pub const SOLVER: &str = "yuheng.shell/2";

fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10000.0).round() / 10000.0
}

pub struct Panel {
    pub a: f64,
    pub b: f64,
    pub t: f64,
    pub nx: usize,
    pub ny: usize,
    pub e: f64,
    pub nu: f64,
}

pub struct PanelOut {
    pub w_max: f64,
    pub sigma_max: f64,
    pub n_cr: f64,
    pub dof: usize,
    pub d: f64,
}

/// 双调和算子 13 点差分系数（相对中心，单位 h⁴）。
/// (dx, dy, coeff)
const STENCIL: [(i32, i32, f64); 13] = [
    (0, 0, 20.0),
    (1, 0, -8.0),
    (-1, 0, -8.0),
    (0, 1, -8.0),
    (0, -1, -8.0),
    (2, 0, 1.0),
    (-2, 0, 1.0),
    (0, 2, 1.0),
    (0, -2, 1.0),
    (1, 1, 2.0),
    (1, -1, 2.0),
    (-1, 1, 2.0),
    (-1, -1, 2.0),
];

/// 求解薄板弯曲：均布压力 q（Pa）。
///
/// 网格用正方格（h 相同），`ny` 由长宽比自动确定，保证差分算子各向同性。
pub fn analyze(p: &Panel, q: f64, bc: &str) -> PanelOut {
    let h = p.a / p.nx as f64;
    let ny = ((p.b / h).round() as usize).max(2);
    let nx = p.nx;
    let npx = nx + 1;
    let npy = ny + 1;
    let n = npx * npy;
    let d_rig = p.e * p.t.powi(3) / (12.0 * (1.0 - p.nu * p.nu));

    // 边界值：固支按偶延拓（镜像），简支按奇延拓（反号）
    let mirror = bc != "simply";
    let sign = if mirror { 1.0 } else { -1.0 };
    // 把越界索引反射回内部并返回符号：固支 w(-k)=+w(k)，简支 w(-k)=-w(k)
    let reflect = |i: i32, n: i32| -> (i32, f64) {
        if i < 0 {
            (-i, sign)
        } else if i > n {
            (2 * n - i, sign)
        } else {
            (i, 1.0)
        }
    };

    // 未知量：全部节点（边界点 w=0，作为固定行）
    let mut k = vec![0.0f64; n * n];
    let mut f = vec![0.0f64; n];
    let h4 = h.powi(4);
    for iy in 0..npy as i32 {
        for ix in 0..npx as i32 {
            let row = iy as usize * npx + ix as usize;
            let edge = ix == 0 || iy == 0 || ix == nx as i32 || iy == ny as i32;
            if edge {
                k[row * n + row] = 1.0;
                f[row] = 0.0;
                continue;
            }
            let mut diag_extra = 0.0f64;
            for (dx, dy, c) in STENCIL.iter().skip(1) {
                let (jx, sx) = reflect(ix + dx, nx as i32);
                let (jy, sy) = reflect(iy + dy, ny as i32);
                let col = jy as usize * npx + jx as usize;
                let v = c * sx * sy * d_rig / h4;
                if col == row {
                    diag_extra += v;
                } else {
                    k[row * n + col] += v;
                }
            }
            // 中心系数一次写（避免重复累加）
            k[row * n + row] += 20.0 * d_rig / h4 + diag_extra;
            f[row] = q;
        }
    }

    let w = solve_dense(k, f, n);

    let mut w_max: f64 = 0.0;
    for v in w.iter() {
        if v.abs() > w_max {
            w_max = v.abs();
        }
    }

    // 弯矩与应力（二阶中心差分）
    let mut sigma_max: f64 = 0.0;
    let mut w_xx_max: f64 = 0.0;
    for iy in 1..npy - 1 {
        for ix in 1..npx - 1 {
            let g = |x: i32, y: i32| {
                let (jx, sx) = reflect(x, nx as i32);
                let (jy, sy) = reflect(y, ny as i32);
                sx * sy * w[jy as usize * npx + jx as usize]
            };
            let (x, y) = (ix as i32, iy as i32);
            let wxx = (g(x + 1, y) - 2.0 * g(x, y) + g(x - 1, y)) / (h * h);
            let wyy = (g(x, y + 1) - 2.0 * g(x, y) + g(x, y - 1)) / (h * h);
            let mx = -d_rig * (wxx + p.nu * wyy);
            let my = -d_rig * (wyy + p.nu * wxx);
            let s = 6.0 * mx.abs().max(my.abs()) / (p.t * p.t);
            if s.is_finite() && s > sigma_max {
                sigma_max = s;
            }
            if wxx.abs() > w_xx_max {
                w_xx_max = wxx.abs();
            }
        }
    }
    let _ = w_xx_max;

    // 屈曲临界线载荷：四边受压 N_cr = k π²D / b²
    let d = d_rig;
    let ar = p.a.max(p.b) / p.a.min(p.b).max(1e-9);
    let m: f64 = (1.0 / ar).max(1.0).ceil();
    let k_coef = if bc == "simply" {
        4.0f64.max((m + 1.0 / m).powi(2))
    } else {
        6.97 * (1.0 + 0.05 * (ar - 1.0).max(0.0))
    };
    let bb = p.a.min(p.b);
    let n_cr = k_coef * PI * PI * d / (bb * bb);

    PanelOut { w_max, sigma_max, n_cr, dof: n, d }
}

fn solve_dense(mut k: Vec<f64>, mut f: Vec<f64>, n: usize) -> Vec<f64> {
    for c in 0..n {
        let mut piv = c;
        for r in c + 1..n {
            if k[r * n + c].abs() > k[piv * n + c].abs() {
                piv = r;
            }
        }
        if piv != c {
            for j in 0..n {
                k.swap(c * n + j, piv * n + j);
            }
            f.swap(c, piv);
        }
        let d = k[c * n + c];
        if d.abs() < 1e-30 {
            continue;
        }
        for r in c + 1..n {
            let fac = k[r * n + c] / d;
            if fac == 0.0 {
                continue;
            }
            for j in c..n {
                k[r * n + j] -= fac * k[c * n + j];
            }
            f[r] -= fac * f[c];
        }
    }
    let mut x = vec![0.0f64; n];
    for i in (0..n).rev() {
        let mut s = f[i];
        for j in i + 1..n {
            s -= k[i * n + j] * x[j];
        }
        let d = k[i * n + i];
        x[i] = if d.abs() < 1e-30 { 0.0 } else { s / d };
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 四边固支方板：w_max = 0.00126 q a⁴ / D（Timoshenko 经典解）。
    #[test]
    fn clamped_square_plate_matches_textbook() {
        let p = Panel { a: 0.2, b: 0.2, t: 0.001, nx: 12, ny: 12, e: 69e9, nu: 0.33 };
        let q = 1000.0;
        let out = analyze(&p, q, "clamp");
        let d = 69e9 * 0.001f64.powi(3) / (12.0 * (1.0 - 0.33 * 0.33));
        let w_ref = 0.00126 * q * 0.2f64.powi(4) / d;
        let err = (out.w_max - w_ref).abs() / w_ref;
        assert!(err < 0.10, "w={:.6e} ref={:.6e} err={:.3}", out.w_max, w_ref, err);
    }

    /// 简支方板：w_max = 0.00406 q a⁴ / D。
    #[test]
    fn simply_supported_matches_textbook() {
        let p = Panel { a: 0.2, b: 0.2, t: 0.001, nx: 12, ny: 12, e: 69e9, nu: 0.3 };
        let out = analyze(&p, 1000.0, "simply");
        let d = 69e9 * 0.001f64.powi(3) / (12.0 * (1.0 - 0.3 * 0.3));
        let w_ref = 0.00406 * 1000.0 * 0.2f64.powi(4) / d;
        let err = (out.w_max - w_ref).abs() / w_ref;
        assert!(err < 0.12, "w={:.6e} ref={:.6e} err={:.3}", out.w_max, w_ref, err);
        assert!(out.w_max > 2.0 * 0.00126 * 1000.0 * 0.2f64.powi(4) / d);
    }

    /// 厚度加倍 → 挠度约 1/8（弯曲主导）。
    #[test]
    fn thickness_cubed_scaling() {
        let t1 = Panel { a: 0.2, b: 0.2, t: 0.001, nx: 10, ny: 10, e: 69e9, nu: 0.33 };
        let t2 = Panel { a: 0.2, b: 0.2, t: 0.002, nx: 10, ny: 10, e: 69e9, nu: 0.33 };
        let w1 = analyze(&t1, 1000.0, "clamp").w_max;
        let w2 = analyze(&t2, 1000.0, "clamp").w_max;
        let ratio = w1 / w2;
        assert!(ratio > 7.0 && ratio < 9.0, "ratio={:.2}（理论 8）", ratio);
    }

    /// 网格无关性：8 格与 12 格偏差应小于 10%。
    #[test]
    fn mesh_independence() {
        let p8 = Panel { a: 0.2, b: 0.2, t: 0.001, nx: 8, ny: 8, e: 69e9, nu: 0.33 };
        let p12 = Panel { a: 0.2, b: 0.2, t: 0.001, nx: 12, ny: 12, e: 69e9, nu: 0.33 };
        let w8 = analyze(&p8, 1000.0, "clamp").w_max;
        let w12 = analyze(&p12, 1000.0, "clamp").w_max;
        let dev = (w8 - w12).abs() / w12;
        assert!(dev < 0.10, "8格={:.4e} 12格={:.4e} 偏差={:.3}", w8, w12, dev);
    }
}

/// `lab.shell`：薄壁板格校核（真实壁厚）。
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let mat_id = lab::arg(args, "material").unwrap_or("aluminum6061");
    let mat = lab::find_mat(mat_id)
        .ok_or_else(|| lab::err("not_found", format!("没有材料 {}", mat_id)))?;
    let t_mm = lab::num_arg(args, "thickness_mm", 2.0).clamp(0.05, 50.0);
    let a = lab::num_arg(args, "a_m", 0.15).clamp(0.005, 5.0);
    let b = lab::num_arg(args, "b_m", 0.15).clamp(0.005, 5.0);
    let nx = lab::num_arg(args, "nx", 12.0).clamp(4.0, 24.0) as usize;
    let bc = lab::arg(args, "bc").unwrap_or("clamp");
    let pressure = lab::num_arg(args, "pressure_pa", 0.0);
    let accel_g = lab::num_arg(args, "accel_g", 0.0);
    let mass_kg = lab::num_arg(args, "mass_kg", 0.0);
    let n_edge = lab::num_arg(args, "edge_load_n_m", 0.0);
    let safety = lab::num_arg(args, "safety", 1.6).max(1.0);

    let q = if pressure > 0.0 {
        pressure
    } else if accel_g > 0.0 && mass_kg > 0.0 {
        mass_kg * 9.80665 * accel_g / (a * b)
    } else {
        0.0
    };

    let panel = Panel { a, b, t: t_mm / 1000.0, nx, ny: nx, e: mat.e_gpa * 1e9, nu: mat.nu };
    let out = analyze(&panel, q, bc);

    let sigma_allow = mat.strength_mpa / safety;
    let sf = if out.sigma_max > 0.0 {
        (mat.strength_mpa * 1e6 / out.sigma_max).min(999.0)
    } else {
        999.0
    };
    // 面内压应力：线载荷 / 厚度
    let sigma_mem = if n_edge > 0.0 { n_edge / (t_mm / 1000.0) } else { 0.0 };
    let buckling_margin = if n_edge > 0.0 { out.n_cr / n_edge } else { 999.0 };
    let total_mpa = (out.sigma_max + sigma_mem) / 1e6;
    let pass = total_mpa <= sigma_allow && buckling_margin >= 1.0;

    let mut o = Json::obj();
    o.set("solver", Json::Str(SOLVER.into()));
    o.set("material", Json::Str(mat.id.into()));
    o.set("thickness_mm", Json::Num(rnd(t_mm)));
    o.set("panel_m", Json::Arr(vec![Json::Num(rnd(a)), Json::Num(rnd(b))]));
    o.set("mesh", Json::Num(out.dof as f64));
    o.set("bc", Json::Str(bc.into()));
    let mut s = Json::obj();
    s.set("pressure_pa", Json::Num(rnd(q)));
    s.set("max_defl_mm", Json::Num(rnd(out.w_max * 1000.0)));
    s.set("defl_span_ratio", Json::Num(rnd(if out.w_max > 0.0 { a / out.w_max } else { 9999.0 })));
    s.set("max_stress_mpa", Json::Num(rnd(out.sigma_max / 1e6)));
    s.set("membrane_stress_mpa", Json::Num(rnd(sigma_mem / 1e6)));
    s.set("allow_stress_mpa", Json::Num(rnd(sigma_allow)));
    s.set("safety_factor", Json::Num(rnd(sf)));
    s.set("buckling_n_cr", Json::Num(rnd(out.n_cr)));
    s.set("buckling_margin", Json::Num(rnd(buckling_margin)));
    s.set("plate_rigidity_d", Json::Num(rnd(out.d)));
    o.set("summary", s);

    let mut crit = Vec::new();
    let mut c1 = Json::obj();
    c1.set("key", Json::Str("stress_mpa".into()));
    c1.set("limit", Json::Num(rnd(sigma_allow)));
    c1.set("actual", Json::Num(rnd(total_mpa)));
    c1.set("pass", Json::Bool(total_mpa <= sigma_allow));
    crit.push(c1);
    let mut c2 = Json::obj();
    c2.set("key", Json::Str("buckling_margin".into()));
    c2.set("limit", Json::Num(1.0));
    c2.set("actual", Json::Num(rnd(buckling_margin)));
    c2.set("pass", Json::Bool(buckling_margin >= 1.0));
    crit.push(c2);
    o.set("criteria", Json::Arr(crit));
    o.set("pass", Json::Bool(pass));
    o.set(
        "verdict",
        Json::Str(if pass {
            format!(
                "{:.1} mm {} 板格（{:.0}×{:.0} mm，{}）：应力 {:.2} MPa（限 {:.0}），挠度 {:.3} mm（跨厚比 {:.0}），屈曲裕度 {:.1}，通过",
                t_mm, mat.name, a * 1000.0, b * 1000.0, bc, total_mpa, sigma_allow,
                out.w_max * 1000.0,
                if out.w_max > 0.0 { a / out.w_max } else { 9999.0 },
                buckling_margin
            )
        } else {
            format!(
                "{:.1} mm 板格不通过：应力 {:.2} MPa（限 {:.0}）或屈曲裕度 {:.1}；建议加厚或缩小板格（加筋分格）",
                t_mm, total_mpa, sigma_allow, buckling_margin
            )
        }),
    );
    o.set(
        "limits",
        Json::Str("Kirchhoff 薄板（13 点双调和差分）+ 解析屈曲；适合 t/b<1/20；不含横向剪切、膜-弯耦合、开孔、加筋与连接柔度；固支/简支按延拓边界".into()),
    );

    if let Some(asset) = lab::arg(args, "asset") {
        let dir = lab::lab_dir(root, &asset)?;
        let _ = fs::write(dir.join("shell.json"), o.to_pretty());
        o.set("file", Json::Str(format!("deliverables/{}/lab/shell.json", asset)));
    }
    Ok(o)
}
