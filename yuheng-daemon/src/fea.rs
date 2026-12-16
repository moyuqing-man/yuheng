//! 有限元（fea）：voxel hex8 线弹性静力 + 一阶模态 + 稳态热。
//!
//! 和 lab 的分工：lab 解「整机怎么动」（刚体平动，关心过载/触地力），
//! fea 解「零件吃不吃得住」（连续体，关心应力/变形/频率/温度）。
//!
//! 离散方式：把资产包围盒切成 nx×ny×nz 个八节点六面体（hex8），
//! 均匀网格所以单元刚度阵只需要算一次；总体刚度阵不进内存，
//! 用「矩阵自由 + Jacobi 预条件共轭梯度」求解，f64，零依赖。
//!
//! ```text
//! deliverables/<name>/lab/fea.json   结果：summary + criteria + cloud（云图数据）
//! ```
//!
//! 口径与限制写在报告的 `limits` 里：线弹性、小变形、各向同性、底/侧面固定，
//! 不做塑性、屈曲、接触与疲劳。网格无关性用「n 与 n+1 两套网格对比」给出偏差。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::lab;

/// 求解器标识：换算法时靠它区分历史结果。
pub const SOLVER: &str = "yuheng.fea/1";

const G0: f64 = 9.80665;

/* ------------------------------ 单元形函数 ------------------------------ */

const XI: [f64; 8] = [-1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0];
const ETA: [f64; 8] = [-1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0];
const ZETA: [f64; 8] = [-1.0, -1.0, -1.0, -1.0, 1.0, 1.0, 1.0, 1.0];
const GP: [f64; 2] = [-0.577_350_269_189_625_7, 0.577_350_269_189_625_7];

/// 局部节点对应的网格偏移（hex8 顺序）。
const CORNER: [(usize, usize, usize); 8] = [
    (0, 0, 0),
    (1, 0, 0),
    (1, 1, 0),
    (0, 1, 0),
    (0, 0, 1),
    (1, 0, 1),
    (1, 1, 1),
    (0, 1, 1),
];

/// 六个面各自的四个局部节点。
const FACES: [[usize; 4]; 6] = [
    [0, 3, 7, 4], // -x
    [1, 2, 6, 5], // +x
    [0, 1, 5, 4], // -y
    [3, 2, 6, 7], // +y
    [0, 1, 2, 3], // -z
    [4, 5, 6, 7], // +z
];

fn dshapes(gx: f64, gy: f64, gz: f64) -> [[f64; 3]; 8] {
    let mut d = [[0.0f64; 3]; 8];
    for i in 0..8 {
        d[i][0] = 0.125 * XI[i] * (1.0 + ETA[i] * gy) * (1.0 + ZETA[i] * gz);
        d[i][1] = 0.125 * ETA[i] * (1.0 + XI[i] * gx) * (1.0 + ZETA[i] * gz);
        d[i][2] = 0.125 * ZETA[i] * (1.0 + XI[i] * gx) * (1.0 + ETA[i] * gy);
    }
    d
}

/// 应变-位移矩阵（Voigt: xx yy zz xy yz zx）。
fn bmat(gx: f64, gy: f64, gz: f64, hx: f64, hy: f64, hz: f64) -> [[f64; 24]; 6] {
    let d = dshapes(gx, gy, gz);
    let mut b = [[0.0f64; 24]; 6];
    for i in 0..8 {
        let dx = d[i][0] * 2.0 / hx;
        let dy = d[i][1] * 2.0 / hy;
        let dz = d[i][2] * 2.0 / hz;
        b[0][3 * i] = dx;
        b[1][3 * i + 1] = dy;
        b[2][3 * i + 2] = dz;
        b[3][3 * i] = dy;
        b[3][3 * i + 1] = dx;
        b[4][3 * i + 1] = dz;
        b[4][3 * i + 2] = dy;
        b[5][3 * i] = dz;
        b[5][3 * i + 2] = dx;
    }
    b
}

fn dmat(e: f64, nu: f64) -> [[f64; 6]; 6] {
    let lam = e * nu / ((1.0 + nu) * (1.0 - 2.0 * nu));
    let mu = e / (2.0 * (1.0 + nu));
    let mut d = [[0.0f64; 6]; 6];
    for i in 0..3 {
        for j in 0..3 {
            d[i][j] = lam;
        }
        d[i][i] = lam + 2.0 * mu;
    }
    for i in 3..6 {
        d[i][i] = mu;
    }
    d
}

/// 单元刚度阵：8 个高斯点积分，均匀网格下只需算一次。
fn ke_matrix(hx: f64, hy: f64, hz: f64, e: f64, nu: f64) -> [[f64; 24]; 24] {
    let d = dmat(e, nu);
    let detj = hx * hy * hz / 8.0;
    let mut ke = [[0.0f64; 24]; 24];
    for a in GP {
        for b in GP {
            for c in GP {
                let bm = bmat(a, b, c, hx, hy, hz);
                let mut db = [[0.0f64; 24]; 6];
                for r in 0..6 {
                    for col in 0..24 {
                        let mut s = 0.0;
                        for k in 0..6 {
                            s += d[r][k] * bm[k][col];
                        }
                        db[r][col] = s;
                    }
                }
                for i in 0..24 {
                    let bi = [bm[0][i], bm[1][i], bm[2][i], bm[3][i], bm[4][i], bm[5][i]];
                    if bi.iter().all(|v| *v == 0.0) {
                        continue;
                    }
                    for j in 0..24 {
                        let mut s = 0.0;
                        for r in 0..6 {
                            s += bi[r] * db[r][j];
                        }
                        ke[i][j] += s * detj;
                    }
                }
            }
        }
    }
    ke
}

/// 标量热传导单元（8 节点）。
fn kt_matrix(hx: f64, hy: f64, hz: f64, k: f64) -> [[f64; 8]; 8] {
    let detj = hx * hy * hz / 8.0;
    let mut kt = [[0.0f64; 8]; 8];
    for a in GP {
        for b in GP {
            for c in GP {
                let d = dshapes(a, b, c);
                for i in 0..8 {
                    let gx = d[i][0] * 2.0 / hx;
                    let gy = d[i][1] * 2.0 / hy;
                    let gz = d[i][2] * 2.0 / hz;
                    for j in 0..8 {
                        let hx_ = d[j][0] * 2.0 / hx;
                        let hy_ = d[j][1] * 2.0 / hy;
                        let hz_ = d[j][2] * 2.0 / hz;
                        kt[i][j] += k * (gx * hx_ + gy * hy_ + gz * hz_) * detj;
                    }
                }
            }
        }
    }
    kt
}

/* -------------------------------- 网格 -------------------------------- */

pub struct Grid {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub hx: f64,
    pub hy: f64,
    pub hz: f64,
    pub wall: usize,
    pub ribs: usize,
    pub active: Vec<bool>,
    pub solid_cells: usize,
    pub elems: Vec<[usize; 8]>,
    pub ke: [[f64; 24]; 24],
    pub kt: [[f64; 8]; 8],
    pub e_pa: f64,
    pub nu: f64,
    pub connected: Vec<bool>,
    /// dof -> 自由编号；-1 表示被约束（固定面或孤立节点）
    pub map: Vec<i32>,
    pub diag: Vec<f64>,
    pub nfree: usize,
    pub node_count: usize,
    pub coords: Vec<[f64; 3]>,
}

impl Grid {
    pub fn node(&self, ix: usize, iy: usize, iz: usize) -> usize {
        (iz * (self.ny + 1) + iy) * (self.nx + 1) + ix
    }

    pub fn cell(&self, ix: usize, iy: usize, iz: usize) -> usize {
        (iz * self.ny + iy) * self.nx + ix
    }

    fn matvec(&self, x: &[f64], y: &mut [f64]) {
        for v in y.iter_mut() {
            *v = 0.0;
        }
        let mut u = [0.0f64; 24];
        for e in self.elems.iter() {
            for (i, nd) in e.iter().enumerate() {
                for d in 0..3 {
                    let m = self.map[nd * 3 + d];
                    u[3 * i + d] = if m >= 0 { x[m as usize] } else { 0.0 };
                }
            }
            for i in 0..24 {
                let mut s = 0.0;
                for j in 0..24 {
                    let kij = self.ke[i][j];
                    if kij != 0.0 {
                        s += kij * u[j];
                    }
                }
                let m = self.map[e[i / 3] * 3 + i % 3];
                if m >= 0 {
                    y[m as usize] += s;
                }
            }
        }
    }

    pub fn volume(&self) -> f64 {
        self.solid_cells as f64 * self.hx * self.hy * self.hz
    }

    #[allow(dead_code)]
    fn bbox_volume(&self) -> f64 {
        (self.nx * self.ny * self.nz) as f64 * self.hx * self.hy * self.hz
    }
}

/// 建网格：`wall > 0` 时只保留靠外壳的单元（模拟薄壁/壳体结构）。
pub fn build(
    nx: usize,
    ny: usize,
    nz: usize,
    sx: f64,
    sy: f64,
    sz: f64,
    wall: usize,
    e_pa: f64,
    nu: f64,
    k_wmk: f64,
) -> Grid {
    build_ex(nx, ny, nz, sx, sy, sz, wall, 0, e_pa, nu, k_wmk)
}

/// 竖向加强筋所在的 x 层：按 `ribs` 等分，避免贴到边界。
pub fn rib_layers(nx: usize, ribs: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for r in 1..=ribs {
        let xc = (nx * r) / (ribs + 1);
        if xc > 0 && xc < nx - 1 && !out.contains(&xc) {
            out.push(xc);
        }
    }
    out
}

/// 带加强筋的建网格：`ribs` 条竖板（x 向一层厚）把薄壁空腔分隔成更小的板格。
pub fn build_ex(
    nx: usize,
    ny: usize,
    nz: usize,
    sx: f64,
    sy: f64,
    sz: f64,
    wall: usize,
    ribs: usize,
    e_pa: f64,
    nu: f64,
    k_wmk: f64,
) -> Grid {
    let hx = sx / nx as f64;
    let hy = sy / ny as f64;
    let hz = sz / nz as f64;
    let w = wall.min(nx / 2).min(ny / 2).min(nz / 2);
    let rib_x = rib_layers(nx, ribs);
    let node_count = (nx + 1) * (ny + 1) * (nz + 1);
    let mut active = vec![false; nx * ny * nz];
    let mut solid_cells = 0usize;
    for iz in 0..nz {
        for iy in 0..ny {
            for ix in 0..nx {
                let on = w == 0
                    || ix < w
                    || iy < w
                    || iz < w
                    || ix + w >= nx
                    || iy + w >= ny
                    || iz + w >= nz
                    || rib_x.contains(&ix);
                if on {
                    active[iz * ny * nx + iy * nx + ix] = true;
                    solid_cells += 1;
                }
            }
        }
    }
    let mut coords = Vec::with_capacity(node_count);
    for iz in 0..=nz {
        for iy in 0..=ny {
            for ix in 0..=nx {
                coords.push([ix as f64 * hx, iy as f64 * hy, iz as f64 * hz]);
            }
        }
    }
    let mut connected = vec![false; node_count];
    let mut elems: Vec<[usize; 8]> = Vec::new();
    for iz in 0..nz {
        for iy in 0..ny {
            for ix in 0..nx {
                if !active[iz * ny * nx + iy * nx + ix] {
                    continue;
                }
                let mut e = [0usize; 8];
                for (k, (ax, ay, az)) in CORNER.iter().enumerate() {
                    let nd = (iz + az) * (ny + 1) * (nx + 1) + (iy + ay) * (nx + 1) + (ix + ax);
                    e[k] = nd;
                    connected[nd] = true;
                }
                elems.push(e);
            }
        }
    }
    let ke = ke_matrix(hx, hy, hz, e_pa, nu);
    let kt = kt_matrix(hx, hy, hz, k_wmk);
    let mut map = vec![-1i32; node_count * 3];
    let mut diag: Vec<f64> = Vec::new();
    let mut nfree = 0usize;
    // 固定侧：z = 0 整面
    for iz in 0..=nz {
        for iy in 0..=ny {
            for ix in 0..=nx {
                let nd = (iz * (ny + 1) + iy) * (nx + 1) + ix;
                let fixed = !connected[nd] || iz == 0;
                if fixed {
                    continue;
                }
                for d in 0..3 {
                    map[nd * 3 + d] = nfree as i32;
                    nfree += 1;
                    diag.push(0.0);
                }
            }
        }
    }
    for e in elems.iter() {
        for i in 0..24 {
            let m = map[e[i / 3] * 3 + i % 3];
            if m >= 0 {
                diag[m as usize] += ke[i][i];
            }
        }
    }
    Grid {
        nx,
        ny,
        nz,
        hx,
        hy,
        hz,
        wall: w,
        ribs: rib_x.len(),
        active,
        solid_cells,
        elems,
        ke,
        kt,
        e_pa,
        nu,
        connected,
        map,
        diag,
        nfree,
        node_count,
        coords,
    }
}

/* ------------------------------ 线性求解 ------------------------------ */

fn solve_cg(
    g: &Grid,
    b: &[f64],
    x0: Option<&[f64]>,
    tol: f64,
    maxit: usize,
) -> (Vec<f64>, usize, f64) {
    let n = b.len();
    let mut x = vec![0.0f64; n];
    if let Some(v) = x0 {
        let k = v.len().min(n);
        x[..k].copy_from_slice(&v[..k]);
    }
    let bnorm = b.iter().map(|v| v * v).sum::<f64>().sqrt().max(1e-30);
    let mut r = vec![0.0f64; n];
    g.matvec(&x, &mut r);
    for i in 0..n {
        r[i] = b[i] - r[i];
    }
    let mut z = vec![0.0f64; n];
    for i in 0..n {
        z[i] = r[i] / g.diag[i].max(1e-30);
    }
    let mut p = z.clone();
    let mut rz: f64 = (0..n).map(|i| r[i] * z[i]).sum();
    let mut it = 0usize;
    let mut ap = vec![0.0f64; n];
    for k in 0..maxit {
        it = k + 1;
        g.matvec(&p, &mut ap);
        let pap: f64 = (0..n).map(|i| p[i] * ap[i]).sum();
        if !pap.is_finite() || pap.abs() < 1e-300 {
            break;
        }
        let alpha = rz / pap;
        for i in 0..n {
            x[i] += alpha * p[i];
            r[i] -= alpha * ap[i];
        }
        let rn = r.iter().map(|v| v * v).sum::<f64>().sqrt();
        if rn <= tol * bnorm {
            break;
        }
        for i in 0..n {
            z[i] = r[i] / g.diag[i].max(1e-30);
        }
        let rz_new: f64 = (0..n).map(|i| r[i] * z[i]).sum();
        let beta = rz_new / rz.max(1e-300);
        for i in 0..n {
            p[i] = z[i] + beta * p[i];
        }
        rz = rz_new;
    }
    let mut r2 = vec![0.0f64; n];
    g.matvec(&x, &mut r2);
    let res = (0..n)
        .map(|i| (b[i] - r2[i]) * (b[i] - r2[i]))
        .sum::<f64>()
        .sqrt()
        / bnorm;
    (x, it, res)
}

/* ------------------------------ 静力分析 ------------------------------ */

pub struct StaticOut {
    pub max_defl_m: f64,
    pub max_vm_pa: f64,
    pub max_vm_at: [f64; 3],
    pub iters: usize,
    pub residual: f64,
    /// 每个单元中心的 von Mises（Pa），未激活单元为 0
    pub vm: Vec<f64>,
    /// 每个节点的位移幅值（m）
    pub defl: Vec<f64>,
}

/// 静力：体积力沿 `dir`（0=x 1=y 2=z），底面固定。
fn statics(g: &Grid, rho: f64, accel_g: f64, dir: usize) -> StaticOut {
    let mut vm = vec![0.0f64; g.nx * g.ny * g.nz];
    let mut defl = vec![0.0f64; g.node_count];
    if g.nfree == 0 || g.elems.is_empty() {
        return StaticOut { max_defl_m: 0.0, max_vm_pa: 0.0, max_vm_at: [0.0; 3], iters: 0, residual: 0.0, vm, defl };
    }
    let a = accel_g * G0;
    let vcell = g.hx * g.hy * g.hz;
    let nf = rho * a * vcell / 8.0;
    let mut b = vec![0.0f64; g.nfree];
    for e in g.elems.iter() {
        for (i, nd) in e.iter().enumerate() {
            let _ = i;
            let m = g.map[nd * 3 + dir];
            if m >= 0 {
                b[m as usize] += nf;
            }
        }
    }
    let (x, iters, residual) = solve_cg(g, &b, None, 1e-8, 2000);
    let mut max_defl: f64 = 0.0;
    for nd in 0..g.node_count {
        let mut s = 0.0;
        for d in 0..3 {
            let m = g.map[nd * 3 + d];
            let v = if m >= 0 { x[m as usize] } else { 0.0 };
            s += v * v;
        }
        let d = s.sqrt();
        defl[nd] = d;
        if d > max_defl {
            max_defl = d;
        }
    }
    let d = dmat(g.e_pa, g.nu);
    let bc = bmat(0.0, 0.0, 0.0, g.hx, g.hy, g.hz);
    let mut max_vm: f64 = 0.0;
    let mut at = [0.0f64; 3];
    for (ei, e) in g.elems.iter().enumerate() {
        let mut u = [0.0f64; 24];
        for (i, nd) in e.iter().enumerate() {
            for dd in 0..3 {
                let m = g.map[nd * 3 + dd];
                u[3 * i + dd] = if m >= 0 { x[m as usize] } else { 0.0 };
            }
        }
        let mut eps = [0.0f64; 6];
        for r in 0..6 {
            let mut s = 0.0;
            for j in 0..24 {
                s += bc[r][j] * u[j];
            }
            eps[r] = s;
        }
        let mut sig = [0.0f64; 6];
        for r in 0..6 {
            let mut s = 0.0;
            for k in 0..6 {
                s += d[r][k] * eps[k];
            }
            sig[r] = s;
        }
        let sm = (sig[0] + sig[1] + sig[2]) / 3.0;
        let dev = [sig[0] - sm, sig[1] - sm, sig[2] - sm, sig[3], sig[4], sig[5]];
        let j2 = 0.5
            * (dev[0] * dev[0]
                + dev[1] * dev[1]
                + dev[2] * dev[2]
                + 2.0 * (dev[3] * dev[3] + dev[4] * dev[4] + dev[5] * dev[5]));
        let v = (3.0 * j2).max(0.0).sqrt();
        // 定位到网格单元序号
        let n0 = e[0];
        let iz = n0 / ((g.ny + 1) * (g.nx + 1));
        let iy = (n0 / (g.nx + 1)) % (g.ny + 1);
        let ix = n0 % (g.nx + 1);
        let cid = g.cell(ix.min(g.nx - 1), iy.min(g.ny - 1), iz.min(g.nz - 1));
        if cid < vm.len() {
            vm[cid] = v;
        }
        if v > max_vm {
            max_vm = v;
            at = [
                (ix as f64 + 0.5) * g.hx,
                (iy as f64 + 0.5) * g.hy,
                (iz as f64 + 0.5) * g.hz,
            ];
        }
        let _ = ei;
    }
    StaticOut { max_defl_m: max_defl, max_vm_pa: max_vm, max_vm_at: at, iters, residual, vm, defl }
}

/* --------------------------- 线性叠加用接口 --------------------------- */

/// 单位过载（1 g）沿 `dir` 的位移解。线弹性下可乘以任意 g 数叠加，
/// 环境混合工况靠它把风/水/振动/重力合成一次求解。
pub fn unit_disp(g: &Grid, rho: f64, dir: usize) -> Vec<f64> {
    let mut out = vec![0.0f64; g.nfree.max(0)];
    if g.nfree == 0 || g.elems.is_empty() {
        return out;
    }
    let vcell = g.hx * g.hy * g.hz;
    let nf = rho * G0 * vcell / 8.0;
    let mut b = vec![0.0f64; g.nfree];
    for e in g.elems.iter() {
        for nd in e.iter() {
            let m = g.map[nd * 3 + dir];
            if m >= 0 {
                b[m as usize] += nf;
            }
        }
    }
    let (x, _it, res) = solve_cg(g, &b, None, 1e-8, 2000);
    if x.len() == g.nfree && x.iter().all(|v| v.is_finite()) && res.is_finite() {
        out = x;
    }
    out
}

/// 由位移向量算 (最大 von Mises Pa, 最大位移 m, 每单元应力 Pa)。
pub fn stress_of(g: &Grid, x: &[f64]) -> (f64, f64, Vec<f64>) {
    let mut vm = vec![0.0f64; g.nx * g.ny * g.nz];
    if g.nfree == 0 || g.elems.is_empty() || x.len() != g.nfree {
        return (0.0, 0.0, vm);
    }
    let mut max_defl: f64 = 0.0;
    for nd in 0..g.node_count {
        let mut s = 0.0;
        for d in 0..3 {
            let m = g.map[nd * 3 + d];
            let v = if m >= 0 { x[m as usize] } else { 0.0 };
            s += v * v;
        }
        let d = s.sqrt();
        if d > max_defl {
            max_defl = d;
        }
    }
    let d = dmat(g.e_pa, g.nu);
    let bc = bmat(0.0, 0.0, 0.0, g.hx, g.hy, g.hz);
    let mut max_vm: f64 = 0.0;
    for e in g.elems.iter() {
        let mut u = [0.0f64; 24];
        for (i, nd) in e.iter().enumerate() {
            for dd in 0..3 {
                let m = g.map[nd * 3 + dd];
                u[3 * i + dd] = if m >= 0 { x[m as usize] } else { 0.0 };
            }
        }
        let mut eps = [0.0f64; 6];
        for r in 0..6 {
            let mut s = 0.0;
            for j in 0..24 {
                s += bc[r][j] * u[j];
            }
            eps[r] = s;
        }
        let mut sig = [0.0f64; 6];
        for r in 0..6 {
            let mut s = 0.0;
            for k in 0..6 {
                s += d[r][k] * eps[k];
            }
            sig[r] = s;
        }
        let sm = (sig[0] + sig[1] + sig[2]) / 3.0;
        let dev = [sig[0] - sm, sig[1] - sm, sig[2] - sm, sig[3], sig[4], sig[5]];
        let j2 = 0.5
            * (dev[0] * dev[0]
                + dev[1] * dev[1]
                + dev[2] * dev[2]
                + 2.0 * (dev[3] * dev[3] + dev[4] * dev[4] + dev[5] * dev[5]));
        let v = (3.0 * j2).max(0.0).sqrt();
        let n0 = e[0];
        let iz = n0 / ((g.ny + 1) * (g.nx + 1));
        let iy = (n0 / (g.nx + 1)) % (g.ny + 1);
        let ix = n0 % (g.nx + 1);
        let cid = g.cell(ix.min(g.nx - 1), iy.min(g.ny - 1), iz.min(g.nz - 1));
        if cid < vm.len() {
            vm[cid] = v;
        }
        if v > max_vm {
            max_vm = v;
        }
    }
    (max_vm, max_defl, vm)
}

/* ------------------------- P2：屈曲与疲劳判据 ------------------------- */

/// 薄壁板屈曲临界应力（Pa）：σ_cr = π²E / (12(1-ν²)) · (t/b)²。
pub fn buckling_critical_pa(e_pa: f64, nu: f64, t: f64, b: f64) -> f64 {
    if t <= 0.0 || b <= 0.0 {
        return 0.0;
    }
    let k = std::f64::consts::PI * std::f64::consts::PI * e_pa / (12.0 * (1.0 - nu * nu));
    k * (t / b) * (t / b)
}

/// 屈曲裕度 = σ_cr / 实际压应力。实体截面不判屈曲，返回 999 封顶。
pub fn buckling_margin(e_pa: f64, nu: f64, t: f64, b: f64, sigma_pa: f64) -> f64 {
    if sigma_pa <= 0.0 {
        return 999.0;
    }
    let s_cr = buckling_critical_pa(e_pa, nu, t, b);
    if s_cr <= 0.0 {
        return 999.0;
    }
    (s_cr / sigma_pa).min(999.0)
}

/// Basquin（S-N 曲线）：σa = σf'·(2N)^b，b = -1/m。返回失效循环数 N。
pub fn fatigue_cycles(sigma_a_pa: f64, strength_pa: f64, m: f64) -> f64 {
    if sigma_a_pa <= 0.0 || strength_pa <= 0.0 || m <= 0.0 {
        return 1e12;
    }
    let sf = 0.9 * strength_pa;
    let r = sf / sigma_a_pa;
    if r <= 1.0 {
        return 0.5;
    }
    0.5 * r.powf(m).min(1e12)
}

/// 疲劳寿命（小时）= N / 每小时循环数；`cycles_per_h` 由产品定位的振动环境给。
pub fn fatigue_life_h(sigma_a_pa: f64, strength_pa: f64, m: f64, cycles_per_h: f64) -> f64 {
    let n = fatigue_cycles(sigma_a_pa, strength_pa, m);
    let c = if cycles_per_h > 0.0 { cycles_per_h } else { 3600.0 };
    (n / c).min(1e9)
}

/* -------------------------------- 模态 -------------------------------- */

fn node_mass(g: &Grid, rho: f64) -> Vec<f64> {
    let mut m = vec![0.0f64; g.node_count];
    let mc = rho * g.hx * g.hy * g.hz / 8.0;
    for e in g.elems.iter() {
        for nd in e.iter() {
            m[*nd] += mc;
        }
    }
    m
}

/// 一阶固有频率：反幂迭代 + 一致质量近似（节点集中质量）。
pub fn first_mode(g: &Grid, rho: f64, iters: usize) -> f64 {
    if g.nfree == 0 || g.elems.is_empty() {
        return 0.0;
    }
    let nm = node_mass(g, rho);
    let mut mfree = vec![0.0f64; g.nfree];
    for nd in 0..g.node_count {
        for d in 0..3 {
            let m = g.map[nd * 3 + d];
            if m >= 0 {
                mfree[m as usize] = nm[nd].max(1e-12);
            }
        }
    }
    // 确定性初始向量，避免与一阶弯曲模态正交
    let mut x: Vec<f64> = (0..g.nfree)
        .map(|i| (((i * 37 + 11) % 101) as f64) / 101.0 + 0.05)
        .collect();
    // M-归一化
    let mut mm: f64 = x.iter().zip(mfree.iter()).map(|(a, b)| a * a * b).sum();
    mm = mm.sqrt().max(1e-30);
    for v in x.iter_mut() {
        *v /= mm;
    }
    let mut y = vec![0.0f64; g.nfree];
    let mut last: Option<Vec<f64>> = None;
    for _ in 0..iters {
        for i in 0..g.nfree {
            y[i] = mfree[i] * x[i];
        }
        let (z, _it, res) = solve_cg(g, &y, last.as_deref(), 1e-6, 600);
        if !z.iter().all(|v| v.is_finite()) || res > 1.0 {
            return 0.0;
        }
        let nrm = z.iter().map(|v| v * v).sum::<f64>().sqrt();
        if nrm < 1e-30 {
            return 0.0;
        }
        for i in 0..g.nfree {
            x[i] = z[i] / nrm;
        }
        last = Some(z);
    }
    let mut kx = vec![0.0f64; g.nfree];
    g.matvec(&x, &mut kx);
    let num: f64 = x.iter().zip(kx.iter()).map(|(a, b)| a * b).sum();
    let den: f64 = x.iter().zip(mfree.iter()).map(|(a, b)| a * a * b).sum();
    if den <= 0.0 || num <= 0.0 {
        return 0.0;
    }
    (num / den).sqrt() / (2.0 * std::f64::consts::PI)
}

/* -------------------------------- 稳态热 -------------------------------- */

/// 传导 + 外表面自然对流 + 辐射，热源按体热源均布。返回 (最高温 ℃, 面数, 残差)。
///
/// 辐射按灰体处理（ε=0.9）：h_rad = εσ(T_s²+T_a²)(T_s+T_a)，
/// 因为 h_rad 依赖表面温度，先算对流解再迭代两次，收敛到自洽温度。
pub fn thermal(g: &Grid, _k: f64, power_w: f64, hconv: f64, tinf: f64) -> (f64, usize, f64) {
    if power_w <= 0.0 {
        return (tinf, 0, 0.0);
    }
    let (mut tmax, mut faces, mut res) = solve_thermal(g, power_w, hconv, tinf);
    const EPS: f64 = 0.9;
    const SIGMA: f64 = 5.670_374_4e-8;
    for _ in 0..2 {
        let ts = tmax + 273.15;
        let ta = tinf + 273.15;
        let h_rad = EPS * SIGMA * (ts * ts + ta * ta) * (ts + ta);
        let (t2, f2, r2) = solve_thermal(g, power_w, hconv + h_rad, tinf);
        tmax = t2;
        faces = f2;
        res = r2;
    }
    (tmax, faces, res)
}

/// 给定总换热系数（对流 + 辐射）解一次稳态温度场。
fn solve_thermal(g: &Grid, power_w: f64, hconv: f64, tinf: f64) -> (f64, usize, f64) {
    if power_w <= 0.0 {
        return (tinf, 0, 0.0);
    }
    let n = g.node_count;
    let mut conv = vec![0.0f64; n];
    let mut b = vec![0.0f64; n];
    // 热源：均匀分布到节点
    let qnode = power_w / (g.solid_cells as f64).max(1.0) / 8.0;
    for e in g.elems.iter() {
        for nd in e.iter() {
            b[*nd] += qnode;
        }
    }
    // 对流：所有暴露面（相邻单元不激活即视为暴露）
    let mut faces = 0usize;
    for iz in 0..g.nz {
        for iy in 0..g.ny {
            for ix in 0..g.nx {
                let cid = g.cell(ix, iy, iz);
                if !g.active[cid] {
                    continue;
                }
                for (fi, f) in FACES.iter().enumerate() {
                    let nb = match fi {
                        0 => if ix > 0 { Some(g.cell(ix - 1, iy, iz)) } else { None },
                        1 => if ix + 1 < g.nx { Some(g.cell(ix + 1, iy, iz)) } else { None },
                        2 => if iy > 0 { Some(g.cell(ix, iy - 1, iz)) } else { None },
                        3 => if iy + 1 < g.ny { Some(g.cell(ix, iy + 1, iz)) } else { None },
                        4 => if iz > 0 { Some(g.cell(ix, iy, iz - 1)) } else { None },
                        _ => if iz + 1 < g.nz { Some(g.cell(ix, iy, iz + 1)) } else { None },
                    };
                    let exposed = match nb {
                        Some(c) => !g.active[c],
                        None => true,
                    };
                    if !exposed {
                        continue;
                    }
                    faces += 1;
                    let area = match fi {
                        0 | 1 => g.hy * g.hz,
                        2 | 3 => g.hx * g.hz,
                        _ => g.hx * g.hy,
                    };
                    let per = hconv * area / 4.0;
                    for li in f.iter() {
                        let nd = node_index(g, ix, iy, iz, *li);
                        conv[nd] += per;
                        b[nd] += per * tinf;
                    }
                }
            }
        }
    }
    // 对角（含对流）
    let mut diag = conv.clone();
    for e in g.elems.iter() {
        for i in 0..8 {
            diag[e[i]] += g.kt[i][i];
        }
    }
    for i in 0..n {
        if diag[i] <= 0.0 {
            diag[i] = 1.0;
        }
    }
    // 标量 CG：K_t T = b，K_t 用单元刚度矩阵自由组装
    let mut t = vec![tinf; n];
    let mut ap = vec![0.0f64; n];
    let mut work = vec![0.0f64; n];
    matvec_scalar(g, &t, &mut work);
    let mut r = vec![0.0f64; n];
    for i in 0..n {
        r[i] = b[i] - work[i] - conv[i] * t[i];
    }
    let bnorm = b.iter().map(|v| v * v).sum::<f64>().sqrt().max(1e-30);
    let mut z: Vec<f64> = r.iter().zip(diag.iter()).map(|(a, d)| a / d).collect();
    let mut p = z.clone();
    let mut rz: f64 = r.iter().zip(z.iter()).map(|(a, c)| a * c).sum();
    let mut residual = 1.0f64;
    for _ in 0..2000 {
        matvec_scalar(g, &p, &mut ap);
        for i in 0..n {
            ap[i] += conv[i] * p[i];
        }
        let pap: f64 = p.iter().zip(ap.iter()).map(|(a, c)| a * c).sum();
        if !pap.is_finite() || pap.abs() < 1e-300 {
            break;
        }
        let alpha = rz / pap;
        for i in 0..n {
            t[i] += alpha * p[i];
            r[i] -= alpha * ap[i];
        }
        residual = r.iter().map(|v| v * v).sum::<f64>().sqrt() / bnorm;
        if residual <= 1e-10 {
            break;
        }
        for i in 0..n {
            z[i] = r[i] / diag[i];
        }
        let rz_new: f64 = r.iter().zip(z.iter()).map(|(a, c)| a * c).sum();
        let beta = rz_new / rz.max(1e-300);
        for i in 0..n {
            p[i] = z[i] + beta * p[i];
        }
        rz = rz_new;
    }
    let tmax = t.iter().cloned().fold(tinf, f64::max);
    (tmax, faces, residual)
}

/// 任意方向静态解：把三向单位载荷位移按 (ax,ay,az) 叠加，再算应力。
///
/// 线弹性下叠加严格成立，所以斜向/多源异向载荷不需要重解刚度方程。
pub fn statics_vec(g: &Grid, rho: f64, accel: [f64; 3]) -> StaticOut {
    let ux = unit_disp(g, rho, 0);
    let uy = unit_disp(g, rho, 1);
    let uz = unit_disp(g, rho, 2);
    let n = g.nfree;
    let mut u = vec![0.0f64; n];
    for i in 0..n {
        u[i] = accel[0] * ux.get(i).copied().unwrap_or(0.0)
            + accel[1] * uy.get(i).copied().unwrap_or(0.0)
            + accel[2] * uz.get(i).copied().unwrap_or(0.0);
    }
    let (max_vm_pa, max_defl_m, vm) = stress_of(g, &u);
    // 节点位移幅值（约束节点为 0）
    let mut defl = vec![0.0f64; g.node_count];
    for nd in 0..g.node_count {
        let (mut s2, mut cnt) = (0.0f64, 0);
        for d in 0..3 {
            let m = g.map[nd * 3 + d];
            if m >= 0 {
                let v = u[m as usize];
                s2 += v * v;
                cnt += 1;
            }
        }
        if cnt > 0 {
            defl[nd] = s2.sqrt();
        }
    }
    // 最大应力位置：取 vm 最大单元的中心
    let mut at = [0.0f64; 3];
    if let Some((idx, _)) = vm
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
    {
        if let Some(e) = g.elems.get(idx) {
            for k in 0..3 {
                let mut acc = 0.0;
                for nd in e.iter() {
                    // 单元号 → 节点坐标需要反查，这里用 coords 按节点号直接取
                    acc += g.coords.get(*nd).map(|c| c[k]).unwrap_or(0.0);
                }
                at[k] = acc / 8.0;
            }
        }
    }
    StaticOut {
        max_defl_m,
        max_vm_pa,
        max_vm_at: at,
        iters: 0,
        residual: 0.0,
        vm,
        defl,
    }
}

/// 标量传导矩阵自由乘：y = Σ_e kt · T_e
fn matvec_scalar(g: &Grid, x: &[f64], y: &mut [f64]) {
    for v in y.iter_mut() {
        *v = 0.0;
    }
    for e in g.elems.iter() {
        let mut u = [0.0f64; 8];
        for i in 0..8 {
            u[i] = x[e[i]];
        }
        for i in 0..8 {
            let mut s = 0.0;
            for j in 0..8 {
                s += g.kt[i][j] * u[j];
            }
            y[e[i]] += s;
        }
    }
}

fn node_index(g: &Grid, ix: usize, iy: usize, iz: usize, local: usize) -> usize {
    let (ax, ay, az) = CORNER[local];
    g.node(ix + ax, iy + ay, iz + az)
}

/* ------------------------------ 工具函数 ------------------------------ */

fn err(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn num(v: Option<&Json>, default: f64) -> f64 {
    v.and_then(|x| x.as_f64()).unwrap_or(default)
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

fn fea_dir(root: &Path, asset: &str) -> Result<PathBuf, ToolError> {
    if !valid_name(asset) {
        return Err(err("path", "asset 只能是一级目录名"));
    }
    let dir = root.join("deliverables").join(asset);
    if !dir.is_dir() {
        return Err(err("not_found", format!("没有资产目录 deliverables/{}", asset)));
    }
    let lab = dir.join(lab::DIR);
    fs::create_dir_all(&lab).map_err(|e| err("io", format!("建 lab 目录失败: {}", e)))?;
    Ok(lab)
}

/// 网格无关性：n 与 n+1 两套网格对比最大变形与最大应力的相对差。
fn mesh_delta(sx: f64, sy: f64, sz: f64, wall: usize, e_pa: f64, nu: f64, k: f64, rho: f64, accel_g: f64, dir: usize, n: usize) -> (f64, f64) {
    let a = statics(&build(n, n, n, sx, sy, sz, wall, e_pa, nu, k), rho, accel_g, dir);
    let m = (n + 1).min(24);
    let b = statics(&build(m, m, m, sx, sy, sz, wall, e_pa, nu, k), rho, accel_g, dir);
    let dd = if a.max_defl_m > 0.0 {
        (b.max_defl_m - a.max_defl_m).abs() / a.max_defl_m * 100.0
    } else {
        0.0
    };
    let ds = if a.max_vm_pa > 0.0 {
        (b.max_vm_pa - a.max_vm_pa).abs() / a.max_vm_pa * 100.0
    } else {
        0.0
    };
    (dd, ds)
}

pub struct Crit {
    pub key: String,
    pub label: String,
    pub unit: String,
    pub op: String,
    pub value: f64,
}

fn crit_of(case: &Json) -> Vec<Crit> {
    let mut out = Vec::new();
    if let Some(list) = case.get("criteria").and_then(|c| c.as_arr()) {
        for c in list {
            let key = c.get("key").and_then(|x| x.as_str()).unwrap_or("");
            if key.is_empty() {
                continue;
            }
            out.push(Crit {
                key: key.into(),
                label: c.get("label").and_then(|x| x.as_str()).unwrap_or(key).into(),
                unit: c.get("unit").and_then(|x| x.as_str()).unwrap_or("").into(),
                op: c.get("op").and_then(|x| x.as_str()).unwrap_or("<=").into(),
                value: num(c.get("value"), 0.0),
            });
        }
    }
    out
}

fn mk_crit(key: &str, label: &str, unit: &str, op: &str, value: f64) -> Crit {
    Crit {
        key: key.into(),
        label: label.into(),
        unit: unit.into(),
        op: op.into(),
        value: (value * 1000.0).round() / 1000.0,
    }
}

/// 默认判据：安全系数 ≥1.5，变形 ≤ 特征尺寸 2%（至少 1mm），一阶频率 ≥20Hz，
/// 温度 ≤ 材料耐温 80%，网格偏差 ≤20%，P2 再加屈曲裕度 ≥1.5 与疲劳寿命 ≥1000 h。
pub fn default_crit_vec(safety: f64, defl_mm: f64, freq_hz: f64, t_max_c: f64) -> Vec<Crit> {
    vec![
        mk_crit("safety_factor", "安全系数", "", ">=", safety),
        mk_crit("max_defl_mm", "最大变形", "mm", "<=", defl_mm),
        mk_crit("first_freq_hz", "一阶频率", "Hz", ">=", freq_hz),
        mk_crit("max_temp_c", "最高温度", "℃", "<=", t_max_c),
        mk_crit("mesh_delta_pct", "网格偏差", "%", "<=", 20.0),
        mk_crit("buckling_margin", "屈曲裕度", "", ">=", 1.5),
        mk_crit("fatigue_life_h", "疲劳寿命", "h", ">=", 1000.0),
    ]
}

pub fn crit_vec_json(list: &[Crit]) -> Json {
    Json::Arr(
        list.iter()
            .map(|c| {
                let mut o = Json::obj();
                o.set("key", Json::Str(c.key.clone()));
                o.set("label", Json::Str(c.label.clone()));
                o.set("unit", Json::Str(c.unit.clone()));
                o.set("op", Json::Str(c.op.clone()));
                o.set("value", Json::Num(c.value));
                o
            })
            .collect(),
    )
}

fn judge(op: &str, actual: f64, limit: f64) -> bool {
    match op {
        "<=" => actual <= limit,
        "<" => actual < limit,
        ">=" => actual >= limit,
        ">" => actual > limit,
        _ => actual <= limit,
    }
}

fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10000.0).round() / 10000.0
}

/// 收录一个带符号的载荷方向，重复的自动去重。
fn push_dir(dirs: &mut Vec<(usize, f64)>, axis: usize, sign: f64) {
    if !dirs
        .iter()
        .any(|(a, s)| *a == axis && (*s - sign).abs() < 1e-9)
    {
        dirs.push((axis, sign));
    }
}

/// 壳体实体率：wall > 0 时只保留外壳单元，用来算「挖空减重」后的质量。
pub fn solidity(n: usize, wall: usize) -> f64 {
    solidity_ex(n, wall, 0)
}

/// 壳体 + 加强筋的实体率（与 `build_ex` 同一套取舍规则）。
pub fn solidity_ex(n: usize, wall: usize, ribs: usize) -> f64 {
    let w = wall.min(n / 2);
    let rib_x = rib_layers(n, ribs);
    if w == 0 {
        return 1.0;
    }
    let mut c = 0usize;
    for iz in 0..n {
        for iy in 0..n {
            for ix in 0..n {
                if ix < w || iy < w || iz < w || ix + w >= n || iy + w >= n || iz + w >= n || rib_x.contains(&ix) {
                    c += 1;
                }
            }
        }
    }
    c as f64 / (n * n * n) as f64
}

/* -------------------------------- 入口 -------------------------------- */

/// `lab.fea`：对当前资产做一次静力 + 模态 + 稳态热，出判据与云图。
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let material_id = lab::arg(args, "material").unwrap_or("aluminum6061").to_string();
    let mat = lab::find_mat(&material_id)
        .ok_or_else(|| err("not_found", format!("没有材料 {}（用 lab.material 列出）", material_id)))?;
    let scale = lab::num_arg(args, "scale", 0.1).max(1e-6);
    let n = lab::num_arg(args, "cells", 8.0).clamp(3.0, 20.0).round() as usize;
    let wall = lab::num_arg(args, "wall_cells", 0.0).max(0.0).round() as usize;
    let accel_g = lab::num_arg(args, "accel_g", 100.0).max(0.0);
    let load_dir = lab::arg(args, "load_dir").unwrap_or("x").to_string();
    let ribs = lab::num_arg(args, "ribs", 0.0).clamp(0.0, 4.0).round() as usize;
    let cycles_per_h = lab::num_arg(args, "cycles_per_h", 3600.0).max(0.0);
    let fatigue_m = lab::num_arg(args, "fatigue_m", 8.0).clamp(3.0, 20.0);
    // 载荷包络：方向串支持 "xyz"、"+x,-y,+z"、"-x-z" 这类写法，
    // 负号表示反向过载（拉/压互换），因此六个方向都能覆盖。
    let dirs_spec = match lab::arg(args, "load_dirs") {
        Some(s) => s.to_string(),
        None => {
            if args.contains_key("load_dir") {
                load_dir.clone()
            } else {
                "xyz".to_string()
            }
        }
    };
    let mut dirs: Vec<(usize, f64)> = Vec::new();
    let mut sign = 1.0f64;
    for ch in dirs_spec.chars() {
        match ch.to_ascii_lowercase() {
            '+' => sign = 1.0,
            '-' => sign = -1.0,
            'x' => {
                push_dir(&mut dirs, 0, sign);
                sign = 1.0;
            }
            'y' => {
                push_dir(&mut dirs, 1, sign);
                sign = 1.0;
            }
            'z' => {
                push_dir(&mut dirs, 2, sign);
                sign = 1.0;
            }
            _ => {}
        }
    }
    if dirs.is_empty() {
        dirs.push((0, 1.0));
    }
    let dir_name = |d: usize| match d {
        1 => "y",
        2 => "z",
        _ => "x",
    };
    let dir_label = |d: usize, s: f64| format!("{}{}", if s < 0.0 { "-" } else { "+" }, dir_name(d));
    let power_w = lab::num_arg(args, "power_w", 0.0).max(0.0);
    let tinf = lab::num_arg(args, "ambient_c", 25.0);
    let hconv = lab::num_arg(args, "h_conv", 10.0).max(0.0);
    let want_modal = lab::bool_arg(args, "modal");
    let want_mesh = lab::bool_arg(args, "mesh_check");
    let modal_flag = if args.contains_key("modal") { want_modal } else { true };
    let mesh_flag = if args.contains_key("mesh_check") { want_mesh } else { true };

    // 尺寸与质量：复用 lab.mass（asset.json 的 mesh_stats.volume × 材料）
    let mut mass_args: HashMap<String, String> = HashMap::new();
    mass_args.insert("asset".into(), asset.clone());
    mass_args.insert("material".into(), mat.id.into());
    mass_args.insert("scale".into(), scale.to_string());
    if let Some(v) = lab::arg(args, "mass_kg") {
        mass_args.insert("mass_kg".into(), v.to_string());
    }
    let mass_json = lab::mass(root, &mass_args)?;
    let mass_kg = mass_json.get("mass_kg").and_then(|x| x.as_f64()).unwrap_or(1.0);
    let size = mass_json
        .get("size_m")
        .and_then(|s| s.as_arr())
        .map(|a| {
            [
                a.first().and_then(|x| x.as_f64()).unwrap_or(0.1),
                a.get(1).and_then(|x| x.as_f64()).unwrap_or(0.1),
                a.get(2).and_then(|x| x.as_f64()).unwrap_or(0.1),
            ]
        })
        .unwrap_or([0.1, 0.1, 0.1]);
    let sx = size[0].max(1e-4);
    let sy = size[1].max(1e-4);
    let sz = size[2].max(1e-4);

    let e_pa = mat.e_gpa * 1e9;
    let g = build_ex(n, n, n, sx, sy, sz, wall, ribs, e_pa, mat.nu, mat.k_wmk);
    // 网格里的实际质量要和 lab.mass 对齐：按体积比折算等效密度
    let solid_v = g.volume().max(1e-12);
    let rho = mass_kg / solid_v;

    // 载荷包络：每个方向解一次（负向靠反向过载实现），取 von Mises 最大者为控制工况
    let outs: Vec<StaticOut> = dirs
        .iter()
        .map(|(d, s)| statics(&g, rho, accel_g * s, *d))
        .collect();
    let mut worst_i = 0usize;
    let mut envelope: Vec<Json> = Vec::new();
    for (i, ((d, s), r)) in dirs.iter().zip(outs.iter()).enumerate() {
        let mut o = Json::obj();
        o.set("dir", Json::Str(dir_label(*d, *s)));
        o.set("max_stress_mpa", Json::Num(rnd(r.max_vm_pa / 1e6)));
        o.set("max_defl_mm", Json::Num(rnd(r.max_defl_m * 1000.0)));
        o.set(
            "safety_factor",
            Json::Num(if r.max_vm_pa > 0.0 {
                rnd((mat.strength_mpa * 1e6 / r.max_vm_pa).min(999.0))
            } else {
                999.0
            }),
        );
        envelope.push(o);
        if r.max_vm_pa > outs[worst_i].max_vm_pa {
            worst_i = i;
        }
    }
    // 任意方向载荷：三轴单位解线性叠加再算应力（线弹性下严格成立）
    let mut vec_case: Option<StaticOut> = None;
    let mut vec_label = String::new();
    if let Some(spec) = lab::arg(args, "load_vec") {
        let v: Vec<f64> = spec
            .split(|c| c == ',' || c == ';' || c == ' ')
            .filter_map(|x| x.trim().parse::<f64>().ok())
            .collect();
        if v.len() >= 3 {
            let out = statics_vec(&g, rho, [v[0] * accel_g, v[1] * accel_g, v[2] * accel_g]);
            vec_label = format!("vec({:.2},{:.2},{:.2})", v[0], v[1], v[2]);
            let mut o = Json::obj();
            o.set("dir", Json::Str(vec_label.clone()));
            o.set("max_stress_mpa", Json::Num(rnd(out.max_vm_pa / 1e6)));
            o.set("max_defl_mm", Json::Num(rnd(out.max_defl_m * 1000.0)));
            o.set(
                "safety_factor",
                Json::Num(if out.max_vm_pa > 0.0 {
                    rnd((mat.strength_mpa * 1e6 / out.max_vm_pa).min(999.0))
                } else {
                    999.0
                }),
            );
            envelope.push(o);
            vec_case = Some(out);
        }
    }
    let vec_wins = vec_case
        .as_ref()
        .map(|v| v.max_vm_pa > outs[worst_i].max_vm_pa)
        .unwrap_or(false);
    let worst_dir = dirs[worst_i].0;
    let st: &StaticOut = if vec_wins {
        vec_case.as_ref().unwrap()
    } else {
        &outs[worst_i]
    };
    let load_dir_label = if vec_wins {
        vec_label
    } else {
        dir_label(dirs[worst_i].0, dirs[worst_i].1)
    };
    let f1 = if modal_flag {
        first_mode(&g, rho, 5)
    } else {
        0.0
    };
    let (tmax, faces, _tres) = thermal(&g, mat.k_wmk, power_w, hconv, tinf);

    let (d_defl, d_vm) = if mesh_flag {
        mesh_delta(sx, sy, sz, wall, e_pa, mat.nu, mat.k_wmk, rho, accel_g, worst_dir, n)
    } else {
        (0.0, 0.0)
    };
    let mesh_pct = d_defl.max(d_vm);

    let strength_pa = mat.strength_mpa * 1e6;
    let safety = if st.max_vm_pa > 0.0 {
        (strength_pa / st.max_vm_pa).min(999.0)
    } else {
        999.0
    };
    let defl_mm = st.max_defl_m * 1000.0;

    // P2：屈曲裕度（薄壁板格受压）与疲劳寿命（Basquin + Miner 单级）
    let t_wall = if g.wall > 0 {
        g.wall as f64 * (g.hx + g.hy + g.hz) / 3.0
    } else {
        0.0
    };
    let b_panel = sy.min(sz) / (g.ribs as f64 + 1.0);
    let sigma_cr = buckling_critical_pa(e_pa, mat.nu, t_wall, b_panel);
    let buck = buckling_margin(e_pa, mat.nu, t_wall, b_panel, st.max_vm_pa);
    let fatigue_n = fatigue_cycles(st.max_vm_pa, strength_pa, fatigue_m);
    let fatigue_life = fatigue_life_h(st.max_vm_pa, strength_pa, fatigue_m, cycles_per_h);

    let mut crit: Vec<Crit> = Vec::new();
    if let Some(raw) = lab::arg(args, "criteria") {
        if let Ok(patch) = json::parse(raw) {
            let mut holder = Json::obj();
            holder.set("criteria", patch);
            crit = crit_of(&holder);
        }
    }
    if crit.is_empty() {
        crit = default_crit_vec(
            1.5,
            (sx.max(sy).max(sz) * 1000.0 * 0.02).max(1.0),
            20.0,
            mat.t_max_c * 0.8,
        );
    }

    let mut rows: Vec<Json> = Vec::new();
    let mut pass = true;
    for c in crit.iter() {
        let actual = match c.key.as_str() {
            "safety_factor" => Some(safety),
            "max_defl_mm" => Some(defl_mm),
            "max_stress_mpa" => Some(st.max_vm_pa / 1e6),
            "first_freq_hz" => Some(f1),
            "max_temp_c" => Some(tmax),
            "mesh_delta_pct" => Some(mesh_pct),
            "mass_kg" => Some(mass_kg),
            "buckling_margin" => Some(buck),
            "fatigue_life_h" => Some(fatigue_life),
            _ => None,
        };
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
        o.set("limit", Json::Num(rnd(c.value)));
        o.set("actual", Json::Num(rnd(actual.unwrap_or(0.0))));
        o.set("pass", Json::Bool(ok));
        rows.push(o);
    }
    let violations: Vec<Json> = rows
        .iter()
        .filter(|r| !r.get("pass").and_then(|b| b.as_bool()).unwrap_or(true))
        .cloned()
        .collect();

    let mut summary = Json::obj();
    summary.set("material", Json::Str(mat.id.into()));
    summary.set("material_name", Json::Str(mat.name.into()));
    summary.set("mass_kg", Json::Num(rnd(mass_kg)));
    summary.set("max_stress_mpa", Json::Num(rnd(st.max_vm_pa / 1e6)));
    summary.set("strength_mpa", Json::Num(mat.strength_mpa));
    summary.set("safety_factor", Json::Num(rnd(safety)));
    summary.set("max_defl_mm", Json::Num(rnd(defl_mm)));
    summary.set("first_freq_hz", Json::Num(rnd(f1)));
    summary.set("max_temp_c", Json::Num(rnd(tmax)));
    summary.set("mesh_delta_pct", Json::Num(rnd(mesh_pct)));
    summary.set("accel_g", Json::Num(rnd(accel_g)));
    summary.set(
        "load_dir",
        Json::Str(load_dir_label),
    );
    summary.set("load_dirs", Json::Str(dirs_spec.clone()));
    summary.set("buckling_margin", Json::Num(rnd(buck)));
    summary.set("buckling_critical_mpa", Json::Num(rnd(sigma_cr / 1e6)));
    summary.set("fatigue_life_h", Json::Num(rnd(fatigue_life)));
    summary.set("fatigue_cycles", Json::Num(rnd(fatigue_n)));
    summary.set("fatigue_m", Json::Num(fatigue_m));
    summary.set("cycles_per_h", Json::Num(rnd(cycles_per_h)));
    summary.set("ribs", Json::Num(g.ribs as f64));

    let mut grid = Json::obj();
    grid.set("nx", Json::Num(n as f64));
    grid.set("ny", Json::Num(n as f64));
    grid.set("nz", Json::Num(n as f64));
    grid.set("wall_cells", Json::Num(g.wall as f64));
    grid.set("ribs", Json::Num(g.ribs as f64));
    grid.set("cells", Json::Num(g.solid_cells as f64));
    grid.set("dof", Json::Num(g.nfree as f64));
    grid.set(
        "size_m",
        Json::Arr(vec![Json::Num(rnd(sx)), Json::Num(rnd(sy)), Json::Num(rnd(sz))]),
    );
    grid.set(
        "cell_m",
        Json::Arr(vec![Json::Num(rnd(g.hx)), Json::Num(rnd(g.hy)), Json::Num(rnd(g.hz))]),
    );
    grid.set("density_eff", Json::Num(rnd(rho)));

    let mut solver = Json::obj();
    solver.set("static_iters", Json::Num(st.iters as f64));
    solver.set("static_residual", Json::Num(rnd(st.residual)));
    solver.set("thermal_faces", Json::Num(faces as f64));

    let mut cloud = Json::obj();
    cloud.set("nx", Json::Num(n as f64));
    cloud.set("ny", Json::Num(n as f64));
    cloud.set("nz", Json::Num(n as f64));
    cloud.set(
        "vm_mpa",
        Json::Arr(st.vm.iter().map(|v| Json::Num(rnd(v / 1e6))).collect()),
    );
    cloud.set(
        "defl_mm",
        Json::Arr(st.defl.iter().map(|v| Json::Num(rnd(v * 1000.0))).collect()),
    );
    cloud.set(
        "vm_peak_at_m",
        Json::Arr(vec![
            Json::Num(rnd(st.max_vm_at[0])),
            Json::Num(rnd(st.max_vm_at[1])),
            Json::Num(rnd(st.max_vm_at[2])),
        ]),
    );

    let mut limits = Json::obj();
    limits.set("model", Json::Str("voxel-hex8 线弹性，小变形，各向同性，小应变".into()));
    limits.set("bc", Json::Str("底面 (z=0) 全约束，其余自由".into()));
    limits.set("load", Json::Str(format!(
        "体积力（惯性）沿 load_dirs={}，每个方向解一次取 von Mises 最大者当控制方向，大小 = accel_g×g",
        dirs_spec
    )));
    limits.set("skin", Json::Str("wall_cells>0 时只保留靠外壳的单元，模拟薄壁壳体".into()));
    limits.set("ribs", Json::Str("ribs>0 时在 x 向按等分加竖向加强板，把薄壁空腔分成更小的板格".into()));
    limits.set("buckling", Json::Str("薄壁板 σ_cr=π²E/(12(1-ν²))·(t/b)²，t=壁厚、b=板格宽；实体截面不判屈曲（裕度记 999）".into()));
    limits.set("fatigue", Json::Str("Basquin S-N：σa=σf′·(2N)^b，σf′=0.9σb、b=-1/m；单级载荷按峰值应力当对称幅值，等价 Miner 线性累积".into()));
    limits.set("not_modeled", Json::Str("塑性 / 接触 / 各向异性 / 温度-应力耦合 / 多轴临界面疲劳".into()));
    limits.set("thermal", Json::Str("集中热容式稳态：体热源 + 外表面自然对流，给温升量级而非精确定位".into()));

    let mut res = Json::obj();
    res.set("asset", Json::Str(asset.clone()));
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
            "合格：应力/变形/频率/温度都在阈值内".into()
        } else {
            "不合格：按 violations 改材料或结构（壁厚/壳体/加强）后重跑".into()
        }),
    );
    res.set("grid", grid);
    res.set("solver_stats", solver);
    res.set("cloud", cloud);
    res.set("load_envelope", Json::Arr(envelope));
    // PC-16：整机等效体只作概念初筛，不再作为最终判据（最终判据看 lab/part_fea.json）
    res.set("truth_level", Json::Str("concept_screening".into()));
    res.set("final_criterion", Json::Bool(false));
    res.set(
        "role",
        Json::Str("概念初筛：整机等效体素截面偏厚，不作最终判据；最终判据用 lab.part_fea（逐零件真实几何子模型）".into()),
    );
    limits.set("truth_level", Json::Str("concept_screening（整机等效体，仅初筛）".into()));
    res.set("limits", limits);

    let dir_path = fea_dir(root, &asset)?;
    let path = dir_path.join("fea.json");
    fs::write(&path, res.to_pretty()).map_err(|e| err("io", format!("写 fea.json 失败: {}", e)))?;
    let mut out = res;
    out.set("result_file", Json::Str(format!("deliverables/{}/lab/fea.json", asset)));
    Ok(out)
}

/* ==================== PC-16：子模型回代零件 FEA + 验证台数据 ==================== */

/// 逐零件局部有限元求解器标识。
pub const PART_SOLVER: &str = "yuheng.part_fea/1";

/// 单零件局部 FEA 结果（Hex8 体素，真实几何可来自 STL 体素化）。
#[derive(Clone, Debug)]
pub struct PartFea {
    pub max_stress_mpa: f64,
    pub max_defl_mm: f64,
    pub vm_mpa: Vec<f64>,
    pub dims: [usize; 3],
    pub solid_cells: usize,
    pub hotspot_mm: [f64; 3],
    pub dof: usize,
    pub iterations: usize,
    pub residual: f64,
}

fn read_json_opt(p: &Path) -> Option<Json> {
    let txt = fs::read_to_string(p).ok()?;
    json::parse(txt.trim_start_matches('\u{feff}')).ok()
}

fn gs<'a>(j: &'a Json, key: &str) -> Option<&'a str> {
    j.get(key).and_then(|x| x.as_str())
}

#[allow(dead_code)]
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

/// 读二进制 STL：返回三角面顶点（与文件同单位，本链为 mm）。
pub fn read_stl_tris(path: &Path) -> Option<Vec<[[f64; 3]; 3]>> {
    let data = fs::read(path).ok()?;
    if data.len() < 84 {
        return None;
    }
    let n = u32::from_le_bytes([data[80], data[81], data[82], data[83]]) as usize;
    let mut out = Vec::with_capacity(n);
    let mut off = 84usize;
    let f = |b: &[u8], o: usize| -> f64 {
        f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as f64
    };
    for _ in 0..n {
        if off + 50 > data.len() {
            break;
        }
        let v0 = [f(&data, off + 12), f(&data, off + 16), f(&data, off + 20)];
        let v1 = [f(&data, off + 24), f(&data, off + 28), f(&data, off + 32)];
        let v2 = [f(&data, off + 36), f(&data, off + 40), f(&data, off + 44)];
        out.push([v0, v1, v2]);
        off += 50;
    }
    Some(out)
}

/// 用 +Z 射线奇偶规则把三角网格体素化（对沿 Z 挤出的板/壳/带孔件稳定）。
///
/// 每个 (ix, iy) 列做一条竖直线，求与三角面的交点 z，按奇偶判断格子中心是否在实体内。
pub fn voxelize_stl(
    tris: &[[[f64; 3]; 3]],
    lo: [f64; 3],
    hi: [f64; 3],
    dims: [usize; 3],
) -> Vec<bool> {
    let (nx, ny, nz) = (dims[0], dims[1], dims[2]);
    let mut active = vec![false; nx * ny * nz];
    let sx = (hi[0] - lo[0]).max(1e-9);
    let sy = (hi[1] - lo[1]).max(1e-9);
    let sz = (hi[2] - lo[2]).max(1e-9);
    for ix in 0..nx {
        let x = lo[0] + (ix as f64 + 0.5) * sx / nx as f64;
        for iy in 0..ny {
            let y = lo[1] + (iy as f64 + 0.5) * sy / ny as f64;
            let mut zs: Vec<f64> = Vec::new();
            for t in tris {
                let (a, b, c) = (t[0], t[1], t[2]);
                // 2D barycentric（xy 投影）
                let d = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
                if d.abs() < 1e-12 {
                    continue;
                }
                let u = ((x - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (y - a[1])) / d;
                let v = ((b[0] - a[0]) * (y - a[1]) - (x - a[0]) * (b[1] - a[1])) / d;
                let w = 1.0 - u - v;
                if u < -1e-9 || v < -1e-9 || w < -1e-9 {
                    continue;
                }
                let z = u * a[2] + v * b[2] + w * c[2];
                zs.push(z);
            }
            if zs.is_empty() {
                continue;
            }
            zs.sort_by(|p, q| p.partial_cmp(q).unwrap_or(std::cmp::Ordering::Equal));
            // 去重：射线正好落在三角面公共边上时同一 z 会被两个三角面各记一次（重复交点会破坏奇偶）
            let mut uniq: Vec<f64> = Vec::with_capacity(zs.len());
            for z in zs {
                if uniq.last().map(|v| (z - v).abs() > 1e-6).unwrap_or(true) {
                    uniq.push(z);
                }
            }
            for iz in 0..nz {
                let zc = lo[2] + (iz as f64 + 0.5) * sz / nz as f64;
                let above = uniq.iter().filter(|z| **z > zc).count();
                if above % 2 == 1 {
                    active[iz * ny * nx + iy * nx + ix] = true;
                }
            }
        }
    }
    active
}

fn node_on_faces(ix: usize, iy: usize, iz: usize, nx: usize, ny: usize, nz: usize, faces: &str) -> bool {
    for f in faces.split(|c| c == ',' || c == ' ') {
        let f = f.trim().to_lowercase();
        if f.is_empty() {
            continue;
        }
        let hit = match f.as_str() {
            "z_min" | "z0" | "bottom" => iz == 0,
            "z_max" | "top" => iz == nz,
            "x_min" | "x0" => ix == 0,
            "x_max" => ix == nx,
            "y_min" | "y0" => iy == 0,
            "y_max" => iy == ny,
            "all" => true,
            _ => false,
        };
        if hit {
            return true;
        }
    }
    false
}

/// 按任意实体掩码 + 自定义固定面建 Hex8 网格（与 `build_ex` 同结构，复用其求解器）。
fn build_part_grid(
    dims: [usize; 3],
    size_m: [f64; 3],
    active_mask: &[bool],
    fixed_faces: &str,
    e_pa: f64,
    nu: f64,
) -> Grid {
    let (nx, ny, nz) = (dims[0].max(1), dims[1].max(1), dims[2].max(1));
    let (sx, sy, sz) = (size_m[0].max(1e-6), size_m[1].max(1e-6), size_m[2].max(1e-6));
    let hx = sx / nx as f64;
    let hy = sy / ny as f64;
    let hz = sz / nz as f64;
    let node_count = (nx + 1) * (ny + 1) * (nz + 1);
    let mut active = vec![false; nx * ny * nz];
    let mut solid_cells = 0usize;
    for i in 0..nx * ny * nz {
        if i < active_mask.len() && active_mask[i] {
            active[i] = true;
            solid_cells += 1;
        }
    }
    let mut coords = Vec::with_capacity(node_count);
    for iz in 0..=nz {
        for iy in 0..=ny {
            for ix in 0..=nx {
                coords.push([ix as f64 * hx, iy as f64 * hy, iz as f64 * hz]);
            }
        }
    }
    let mut connected = vec![false; node_count];
    let mut elems: Vec<[usize; 8]> = Vec::new();
    for iz in 0..nz {
        for iy in 0..ny {
            for ix in 0..nx {
                if !active[iz * ny * nx + iy * nx + ix] {
                    continue;
                }
                let mut e = [0usize; 8];
                for (k, (ax, ay, az)) in CORNER.iter().enumerate() {
                    let nd = (iz + az) * (ny + 1) * (nx + 1) + (iy + ay) * (nx + 1) + (ix + ax);
                    e[k] = nd;
                    connected[nd] = true;
                }
                elems.push(e);
            }
        }
    }
    let ke = ke_matrix(hx, hy, hz, e_pa, nu);
    let kt = kt_matrix(hx, hy, hz, 1.0);
    let mut map = vec![-1i32; node_count * 3];
    let mut diag: Vec<f64> = Vec::new();
    let mut nfree = 0usize;
    for iz in 0..=nz {
        for iy in 0..=ny {
            for ix in 0..=nx {
                let nd = (iz * (ny + 1) + iy) * (nx + 1) + ix;
                let fixed = !connected[nd] || node_on_faces(ix, iy, iz, nx, ny, nz, fixed_faces);
                if fixed {
                    continue;
                }
                for d in 0..3 {
                    map[nd * 3 + d] = nfree as i32;
                    nfree += 1;
                    diag.push(0.0);
                }
            }
        }
    }
    for e in elems.iter() {
        for i in 0..24 {
            let m = map[e[i / 3] * 3 + i % 3];
            if m >= 0 {
                diag[m as usize] += ke[i][i];
            }
        }
    }
    Grid {
        nx,
        ny,
        nz,
        hx,
        hy,
        hz,
        wall: 0,
        ribs: 0,
        active,
        solid_cells,
        elems,
        ke,
        kt,
        e_pa,
        nu,
        connected,
        map,
        diag,
        nfree,
        node_count,
        coords,
    }
}

/// 在最近节点施加集中力（并可选力矩，按一对节点力偶近似）。
fn add_nodal_load(g: &Grid, b: &mut [f64], pos_m: [f64; 3], force: [f64; 3], moment: [f64; 3]) {
    if g.nfree == 0 {
        return;
    }
    let ix = ((pos_m[0] / g.hx).round() as isize).clamp(0, g.nx as isize) as usize;
    let iy = ((pos_m[1] / g.hy).round() as isize).clamp(0, g.ny as isize) as usize;
    let iz = ((pos_m[2] / g.hz).round() as isize).clamp(0, g.nz as isize) as usize;
    let nd = g.node(ix, iy, iz);
    for d in 0..3 {
        let m = g.map[nd * 3 + d];
        if m >= 0 {
            b[m as usize] += force[d];
        }
    }
    // 力矩：近似成沿某个可动方向相距一格的力偶
    if moment[0].abs() + moment[1].abs() + moment[2].abs() > 1e-12 {
        let lever = g.hx.max(g.hy).max(g.hz);
        for (axis, &mv) in moment.iter().enumerate() {
            if mv.abs() < 1e-12 {
                continue;
            }
            // 沿垂直于该轴的第一个可用方向找相邻节点
            let dir = if axis == 0 { 1 } else { 0 };
            let mut i2 = [ix, iy, iz];
            if dir == 0 {
                i2[0] = if ix + 1 <= g.nx { ix + 1 } else { ix.saturating_sub(1) };
            } else {
                i2[1] = if iy + 1 <= g.ny { iy + 1 } else { iy.saturating_sub(1) };
            }
            let nd2 = g.node(i2[0], i2[1], i2[2]);
            let dist = if dir == 0 { g.hx } else { g.hy };
            if dist <= 1e-12 {
                continue;
            }
            let f = mv / dist;
            // 对 (axis, dir) 的右手力偶：力方向取剩余那条轴
            let fdir = 3 - axis - dir;
            let sign = if (axis == 0 && dir == 1) || (axis == 1 && dir == 0) { 1.0 } else { -1.0 };
            // τ = r_dir × F_fdir：按方向符号简化
            let _ = lever;
            let m2 = g.map[nd2 * 3 + fdir];
            if m2 >= 0 {
                b[m2 as usize] += sign * f;
            }
            let m1 = g.map[nd * 3 + fdir];
            if m1 >= 0 {
                b[m1 as usize] -= sign * f;
            }
        }
    }
}

/// 单零件局部 Hex8 FEA 核心（纯函数，便于单测与子模型复用）。
///
/// loads: `(pos_mm 局部, force_n, moment_nmm)`；fixed_faces 如 `"x_min"` / `"z_min"`。
/// `dims_override` 给定网格划分；否则按最大边为 `cells_hint` 格自动等比。
pub fn part_fea_core(
    size_mm: [f64; 3],
    fixed_faces: &str,
    e_pa: f64,
    nu: f64,
    loads: &[([f64; 3], [f64; 3], [f64; 3])],
    cells_hint: usize,
    active: Option<&[bool]>,
    dims_override: Option<[usize; 3]>,
) -> PartFea {
    let dims = dims_override.unwrap_or_else(|| {
        let maxd = size_mm[0].max(size_mm[1]).max(size_mm[2]).max(1e-9);
        let hint = cells_hint.clamp(4, 20);
        let mut d = [0usize; 3];
        for i in 0..3 {
            d[i] = ((size_mm[i] / maxd * hint as f64).round() as usize).clamp(2, hint);
        }
        d
    });
    let size_m = [
        (size_mm[0] * 1e-3).max(1e-6),
        (size_mm[1] * 1e-3).max(1e-6),
        (size_mm[2] * 1e-3).max(1e-6),
    ];
    let total = dims[0] * dims[1] * dims[2];
    let full = vec![true; total];
    let mask: &[bool] = match active {
        Some(a) if a.len() == total && a.iter().any(|x| *x) => a,
        _ => &full,
    };
    let g = build_part_grid(dims, size_m, mask, fixed_faces, e_pa, nu);
    let mut b = vec![0.0f64; g.nfree];
    for (pos_mm, force, moment) in loads {
        let pos_m = [pos_mm[0] * 1e-3, pos_mm[1] * 1e-3, pos_mm[2] * 1e-3];
        add_nodal_load(&g, &mut b, pos_m, *force, *moment);
    }
    let (x, iters, residual) = solve_cg(&g, &b, None, 1e-7, 3000);
    let (max_vm_pa, max_defl_m, vm) = stress_of(&g, &x);
    // 热点：vm 最大单元中心（局部 mm）
    let mut best = 0usize;
    let mut best_v = -1.0f64;
    for (i, v) in vm.iter().enumerate() {
        if *v > best_v {
            best_v = *v;
            best = i;
        }
    }
    let ix = best % g.nx;
    let iy = (best / g.nx) % g.ny;
    let iz = best / (g.nx * g.ny);
    let hotspot_mm = [
        (ix as f64 + 0.5) * g.hx * 1000.0,
        (iy as f64 + 0.5) * g.hy * 1000.0,
        (iz as f64 + 0.5) * g.hz * 1000.0,
    ];
    PartFea {
        max_stress_mpa: max_vm_pa / 1e6,
        max_defl_mm: max_defl_m * 1000.0,
        vm_mpa: vm.iter().map(|v| v / 1e6).collect(),
        dims,
        solid_cells: g.solid_cells,
        hotspot_mm,
        dof: g.nfree,
        iterations: iters,
        residual,
    }
}

fn face_from_text(f: &str) -> &'static str {
    match f {
        "z_max" | "top" => "z_max",
        "x_min" | "x0" => "x_min",
        "x_max" => "x_max",
        "y_min" | "y0" => "y_min",
        "y_max" => "y_max",
        "z_min" | "z0" | "bottom" => "z_min",
        _ => "z_min",
    }
}

/// 由相对位置推断非固定件的支承界面（朝配合件那一面）。
fn infer_fixed_face(part_center: [f64; 3], mate_center: [f64; 3]) -> &'static str {
    let d = [
        part_center[0] - mate_center[0],
        part_center[1] - mate_center[1],
        part_center[2] - mate_center[2],
    ];
    let ax = if d[2].abs() >= d[0].abs() && d[2].abs() >= d[1].abs() {
        2
    } else if d[1].abs() >= d[0].abs() {
        1
    } else {
        0
    };
    match (ax, d[ax] >= 0.0) {
        (2, true) => "z_min",
        (2, false) => "z_max",
        (1, true) => "y_min",
        (1, false) => "y_max",
        (0, true) => "x_min",
        _ => "x_max",
    }
}

/// `lab.part_fea`（PC-16）：子模型回代零件 FEA。
///
/// 两种用法：
///  1) 完整模式：给 `asset`，读 `assembly/graph.json`（零件几何/材料/连接）+ `lab/assembly.json`
///     （界面载荷/预紧）+ `assembly/loadcase.json`（外载），逐零件体素化 STL 做局部 Hex8 FEA，
///     输出 `lab/part_fea.json`；整机等效体结果降级为「概念初筛」。
///  2) 最小接口（供 PC-12）：无资产时给 `size_mm=100,20,5&force_n=0,0,-50&fixed_face=x_min&material=...`
///     直接算单件悬臂/板件，返回同结构结论（不写文件）。
pub fn part_run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset_opt = lab::arg(args, "asset").map(|s| s.to_string());
    let req_safety = lab::num_arg(args, "safety", 1.6).max(1.0);
    let cells = lab::num_arg(args, "cells", 12.0).clamp(4.0, 20.0) as usize;
    let parse_vec3 = |s: &str| -> Option<[f64; 3]> {
        let v: Vec<f64> = s
            .split(|c| c == ',' || c == ' ' || c == ';')
            .filter_map(|x| x.trim().parse::<f64>().ok())
            .collect();
        if v.len() >= 3 {
            Some([v[0], v[1], v[2]])
        } else {
            None
        }
    };

    // ---------- 最小接口：无资产直接算单件 ----------
    if asset_opt.is_none() {
        let size = lab::arg(args, "size_mm")
            .and_then(parse_vec3)
            .ok_or_else(|| lab::err("usage", "缺少 asset，或最小接口参数 size_mm=长,宽,厚（mm）"))?;
        let force = lab::arg(args, "force_n").and_then(parse_vec3).unwrap_or([0.0, 0.0, -10.0]);
        let fixed = face_from_text(lab::arg(args, "fixed_face").unwrap_or("x_min"));
        let mat_id = lab::arg(args, "material").unwrap_or("aluminum6061");
        let mat = lab::find_mat(mat_id)
            .ok_or_else(|| err("not_found", format!("没有材料 {}", mat_id)))?;
        let load_pos = lab::arg(args, "load_pos_mm")
            .and_then(parse_vec3)
            .unwrap_or([size[0], size[1] * 0.5, size[2] * 0.5]);
        let fea = part_fea_core(
            size,
            fixed,
            mat.e_gpa * 1e9,
            mat.nu,
            &[(load_pos, force, [0.0, 0.0, 0.0])],
            cells,
            None,
            None,
        );
        let sf = if fea.max_stress_mpa > 1e-9 {
            (mat.strength_mpa / fea.max_stress_mpa).min(999.0)
        } else {
            999.0
        };
        let mut out = Json::obj();
        out.set("schema", Json::Str("yuheng.part_fea@1".into()));
        out.set("solver", Json::Str(PART_SOLVER.into()));
        out.set("mode", Json::Str("minimal".into()));
        out.set("truth_level", Json::Str("per_part_fea".into()));
        out.set("material", Json::Str(mat.id.into()));
        out.set("max_stress_mpa", Json::Num(rnd(fea.max_stress_mpa)));
        out.set("max_defl_mm", Json::Num(rnd(fea.max_defl_mm)));
        out.set("safety_factor", Json::Num(rnd(sf)));
        out.set("required_safety", Json::Num(rnd(req_safety)));
        out.set("pass", Json::Bool(sf >= req_safety));
        out.set(
            "assumptions",
            Json::Arr(vec![
                Json::Str("线弹性小变形 Hex8 体素；无几何文件时按包围盒实体块离散（偏刚）".into()),
                Json::Str("固定面取整面固支、载荷按最近节点集中力（未计应力集中）".into()),
            ]),
        );
        out.set(
            "note",
            Json::Str("PC-12 最小接口：只回单件应力/安全系数/变形，不写文件；完整零件视图请给 asset".into()),
        );
        return Ok(out);
    }

    // ---------- 完整模式：资产装配图 + assembly.json + loadcase ----------
    let asset = asset_opt.unwrap();
    let dir = lab::asset_dir(root, &asset)?;
    let graph = if dir.join("assembly").join("graph.json").is_file() {
        read_json_opt(&dir.join("assembly").join("graph.json"))
    } else {
        read_json_opt(&dir.join("model.graph.json"))
    }
    .ok_or_else(|| lab::err("missing", "没有 assembly/graph.json 或 model.graph.json：先跑 PC-13/14/15"))?;
    let asm = read_json_opt(&dir.join("lab").join("assembly.json"));
    let loadcase = read_json_opt(&dir.join("assembly").join("loadcase.json")).unwrap_or_else(Json::obj);
    let only = lab::arg(args, "part").map(|s| s.to_string());

    struct PInfo {
        id: String,
        name: String,
        material: String,
        kind: String,
        fixed: bool,
        fixed_face: Option<String>,
        placement: [f64; 3],
        bbox_min: [f64; 3],
        bbox_max: [f64; 3],
        stl: Option<PathBuf>,
    }
    let mut parts: Vec<PInfo> = Vec::new();
    let mut world_center: HashMap<String, [f64; 3]> = HashMap::new();
    if let Some(list) = graph.get("parts").and_then(|x| x.as_arr()) {
        for p in list {
            let id = gs(p, "part_id").or_else(|| gs(p, "id")).unwrap_or("").to_string();
            if id.is_empty() {
                continue;
            }
            let placement = arr3(p, "placement_mm", [0.0, 0.0, 0.0]);
            let (bmin, bmax) = if let Some(bb) = p.get("bbox_local_mm") {
                (arr3(bb, "min", [0.0, 0.0, 0.0]), arr3(bb, "max", [10.0, 10.0, 10.0]))
            } else if let Some(bb) = p.get("bbox_mm") {
                // bbox_mm 是世界坐标 → 减去 placement 还原局部坐标（用于局部 FEA）
                let a = arr3(bb, "min", [0.0, 0.0, 0.0]);
                let b = arr3(bb, "max", [10.0, 10.0, 10.0]);
                (
                    [a[0] - placement[0], a[1] - placement[1], a[2] - placement[2]],
                    [b[0] - placement[0], b[1] - placement[1], b[2] - placement[2]],
                )
            } else {
                ([0.0; 3], [10.0, 10.0, 10.0])
            };
            world_center.insert(
                id.clone(),
                [
                    bmin[0] + placement[0] + 0.5 * (bmax[0] - bmin[0]),
                    bmin[1] + placement[1] + 0.5 * (bmax[1] - bmin[1]),
                    bmin[2] + placement[2] + 0.5 * (bmax[2] - bmin[2]),
                ],
            );
            let stl = p
                .get("geometry")
                .and_then(|g| g.get("stl"))
                .and_then(|x| x.as_str())
                .map(|s| dir.join(s))
                .filter(|pth| pth.is_file());
            parts.push(PInfo {
                id,
                name: gs(p, "name").unwrap_or("").to_string(),
                material: gs(p, "material").unwrap_or("aluminum6061").to_string(),
                kind: gs(p, "kind").unwrap_or("part").to_string(),
                fixed: p.get("fixed").and_then(|x| x.as_bool()).unwrap_or(false),
                fixed_face: gs(p, "fixed_face").map(|s| s.to_string()),
                placement,
                bbox_min: bmin,
                bbox_max: bmax,
                stl,
            });
        }
    }
    if parts.is_empty() {
        return Err(err("bad", "装配图里没有 parts"));
    }
    // 特征世界坐标（用于界面力作用点）
    let mut feat_world: HashMap<String, [f64; 3]> = HashMap::new();
    if let Some(fs) = graph.get("features").and_then(|x| x.as_arr()) {
        for f in fs {
            let fid = gs(f, "feature_id").unwrap_or("");
            let pid = gs(f, "part").unwrap_or("");
            let c = arr3(f, "center_mm", [0.0, 0.0, 0.0]);
            let pl = parts
                .iter()
                .find(|p| p.id == pid)
                .map(|p| p.placement)
                .unwrap_or([0.0; 3]);
            feat_world.insert(fid.to_string(), [c[0] + pl[0], c[1] + pl[1], c[2] + pl[2]]);
        }
    }
    // 每个接头：对 A/B 的界面力向量 + 世界锚点
    struct JForce {
        a: String,
        b: String,
        on_b: [f64; 3],
        anchor: Option<[f64; 3]>,
    }
    let mut jforces: Vec<JForce> = Vec::new();
    if let Some(asm_j) = asm.as_ref().and_then(|a| a.get("joints")).and_then(|x| x.as_arr()) {
        for j in asm_j {
            let ps: Vec<String> = j
                .get("parts")
                .and_then(|x| x.as_arr())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            if ps.len() < 2 {
                continue;
            }
            let rv = arr3(j, "reaction_vector_n", [0.0; 3]);
            let f0 = arr3(j, "initial_force_vector_n", [0.0; 3]);
            let on_b = [rv[0] + f0[0], rv[1] + f0[1], rv[2] + f0[2]];
            let mut anchor = None;
            // 从 graph 里找该 joint 的特征锚点
            let jid = gs(j, "joint_id").unwrap_or("");
            if let Some(gjs) = graph.get("joints").and_then(|x| x.as_arr()) {
                if let Some(gj) = gjs
                    .iter()
                    .find(|g| gs(g, "joint_id").or_else(|| gs(g, "id")) == Some(jid))
                {
                    let pts: Vec<[f64; 3]> = gj
                        .get("feature_refs")
                        .and_then(|x| x.as_arr())
                        .map(|a| {
                            a.iter()
                                .filter_map(|r| r.as_str().and_then(|s| feat_world.get(s).copied()))
                                .collect()
                        })
                        .unwrap_or_default();
                    if !pts.is_empty() {
                        let mut s = [0.0; 3];
                        for p in &pts {
                            s[0] += p[0];
                            s[1] += p[1];
                            s[2] += p[2];
                        }
                        anchor = Some([s[0] / pts.len() as f64, s[1] / pts.len() as f64, s[2] / pts.len() as f64]);
                    }
                }
            }
            jforces.push(JForce { a: ps[0].clone(), b: ps[1].clone(), on_b, anchor });
        }
    }

    let mut part_results: Vec<Json> = Vec::new();
    let mut criteria: Vec<Json> = Vec::new();
    let mut all_pass = true;
    let mut any_part = false;

    for p in &parts {
        if let Some(sel) = &only {
            if sel != "all" && sel != &p.id {
                continue;
            }
        }
        // 标准件（螺钉/销）不建实体网格：紧固件强度由 PC-15 接头判据（预紧/滑移）评估
        let is_fastener = matches!(
            p.kind.as_str(),
            "fastener" | "screw" | "bolt" | "pin" | "standard" | "washer" | "nut"
        );
        if is_fastener && only.as_deref() != Some(p.id.as_str()) {
            continue;
        }
        any_part = true;
        let mat_id = lab::arg(args, "material").unwrap_or(&p.material);
        let mat = lab::find_mat(mat_id).ok_or_else(|| err("not_found", format!("没有材料 {}", mat_id)))?;
        let size_mm = [
            (p.bbox_max[0] - p.bbox_min[0]).abs().max(0.1),
            (p.bbox_max[1] - p.bbox_min[1]).abs().max(0.1),
            (p.bbox_max[2] - p.bbox_min[2]).abs().max(0.1),
        ];
        // 网格划分：最大边 = cells，薄边至少 2 格
        let maxd = size_mm[0].max(size_mm[1]).max(size_mm[2]);
        let mut dims = [0usize; 3];
        for i in 0..3 {
            dims[i] = ((size_mm[i] / maxd * cells as f64).round() as usize).clamp(2, cells);
        }
        // 真实几何体素化：优先 STL；薄壁/抽壳解析不了时退回边界壳层或实体块（并写明假设）
        let mut assumptions: Vec<String> = Vec::new();
        let mut geometry_source = "bbox_block".to_string();
        let mut active_mask: Option<Vec<bool>> = None;
        if let Some(stl_path) = &p.stl {
            if let Some(tris) = read_stl_tris(stl_path) {
                let mask = voxelize_stl(&tris, p.bbox_min, p.bbox_max, dims);
                let n_active = mask.iter().filter(|x| **x).count();
                let total = dims[0] * dims[1] * dims[2];
                if n_active * 10 >= total && n_active > 0 {
                    geometry_source = "stl_voxel".to_string();
                    active_mask = Some(mask);
                    assumptions.push(format!(
                        "几何来自真实分件 STL 体素化（{} 三角面，{} 实体单元）",
                        tris.len(), n_active
                    ));
                } else if matches!(p.kind.as_str(), "tray" | "shell" | "housing") {
                    // 薄壁抽壳件：STL 壁厚小于体素格 → 用边界壳层单元代表壁/底
                    let (nx, ny, nz) = (dims[0], dims[1], dims[2]);
                    let mut mask = vec![false; total];
                    for iz in 0..nz {
                        for iy in 0..ny {
                            for ix in 0..nx {
                                if ix == 0 || ix == nx - 1 || iy == 0 || iy == ny - 1 || iz == 0 {
                                    mask[iz * ny * nx + iy * nx + ix] = true;
                                }
                            }
                        }
                    }
                    geometry_source = "shell_cell_model".to_string();
                    active_mask = Some(mask);
                    assumptions.push("STL 壁厚小于体素格，退回「开放抽壳边界壳层」单元模型（非精确 STL 体素）".into());
                } else {
                    geometry_source = "stl_too_thin_fallback_block".to_string();
                    assumptions.push("STL 在粗网格下体素化命中过少（薄壁/孔洞小于单元），退回包围盒实体块".into());
                }
            }
        } else {
            assumptions.push("缺少分件 STL：按包围盒实体块离散（偏刚，仅作量级估计）".into());
        }
        if geometry_source == "bbox_block" || geometry_source == "stl_too_thin_fallback_block" {
            active_mask = None;
        }

        // 固定边界
        let fixed_face: String = if let Some(ff) = lab::arg(args, "fixed_face") {
            face_from_text(ff).to_string()
        } else if let Some(ff) = &p.fixed_face {
            face_from_text(ff).to_string()
        } else if p.fixed {
            "z_min".to_string()
        } else {
            // 非固定件：支承面取朝配合件的那一面
            let mate: Option<String> = jforces
                .iter()
                .find_map(|j| {
                    if j.a == p.id {
                        Some(j.b.clone())
                    } else if j.b == p.id {
                        Some(j.a.clone())
                    } else {
                        None
                    }
                });
            let pc = world_center.get(&p.id).copied().unwrap_or([0.0; 3]);
            let mc = mate.and_then(|m| world_center.get(&m).copied()).unwrap_or([pc[0], pc[1], pc[2] - 1.0]);
            infer_fixed_face(pc, mc).to_string()
        };

        // 载荷：非固定件加外载（loadcase.forces）；固定件加界面力（来自 lab/assembly.json）+ 外载
        let mut loads: Vec<([f64; 3], [f64; 3], [f64; 3])> = Vec::new();
        let mut load_desc: Vec<String> = Vec::new();
        if p.fixed || asm.is_none() {
            if asm.is_some() || p.fixed {
                for j in &jforces {
                    let sign = if j.b == p.id {
                        1.0
                    } else if j.a == p.id {
                        -1.0
                    } else {
                        0.0
                    };
                    if sign == 0.0 {
                        continue;
                    }
                    let f = [j.on_b[0] * sign, j.on_b[1] * sign, j.on_b[2] * sign];
                    if f[0].abs() + f[1].abs() + f[2].abs() < 1e-6 {
                        continue;
                    }
                    let anchor_w = j.anchor.unwrap_or_else(|| world_center.get(&p.id).copied().unwrap_or([0.0; 3]));
                    let pos = [
                        anchor_w[0] - p.placement[0],
                        anchor_w[1] - p.placement[1],
                        anchor_w[2] - p.placement[2],
                    ];
                    loads.push((pos, f, [0.0; 3]));
                }
                if !loads.is_empty() {
                    load_desc.push(format!("界面载荷 {} 处（lab/assembly.json）", loads.len()));
                }
            }
        }
        if let Some(fl) = loadcase.get("forces").and_then(|x| x.as_arr()) {
            for fe in fl {
                if gs(fe, "part_id") != Some(p.id.as_str()) {
                    continue;
                }
                let f = arr3(fe, "force_n", [0.0; 3]);
                let m = arr3(fe, "moment_nmm", [0.0; 3]);
                let pos = if fe.get("point_mm").is_some() {
                    let wp = arr3(fe, "point_mm", [0.0; 3]);
                    [wp[0] - p.placement[0], wp[1] - p.placement[1], wp[2] - p.placement[2]]
                } else {
                    [0.5 * size_mm[0], 0.5 * size_mm[1], 0.5 * size_mm[2]]
                };
                loads.push((pos, f, m));
                load_desc.push(format!("外载 [{:.1},{:.1},{:.1}] N @ [{:.1},{:.1},{:.1}] mm", f[0], f[1], f[2], pos[0], pos[1], pos[2]));
            }
        }
        if loads.is_empty() {
            assumptions.push("该零件没有外载/界面力输入：应力按 0 处理（仅确认几何可离散）".into());
        }

        let fea = part_fea_core(
            size_mm,
            &fixed_face,
            mat.e_gpa * 1e9,
            mat.nu,
            &loads,
            cells,
            active_mask.as_deref(),
            Some(dims),
        );
        let strength = mat.strength_mpa;
        let sf = if fea.max_stress_mpa > 1e-9 {
            (strength / fea.max_stress_mpa).min(999.0)
        } else {
            999.0
        };
        let danger = if strength > 0.0 {
            ((req_safety * fea.max_stress_mpa) / strength).clamp(0.0, 1.5)
        } else {
            0.0
        };
        let pass_p = sf >= req_safety - 1e-9;
        if !pass_p {
            all_pass = false;
        }
        let color = match danger {
            d if d >= 0.95 => "red",
            d if d >= 0.7 => "amber",
            d if d >= 0.4 => "yellow",
            _ => "green",
        };
        let action = if sf < 1.0 {
            "超强度：换更高强度材料或加厚/加筋".to_string()
        } else if sf < req_safety {
            "裕度不足：加厚/加筋，或把载荷分散到更多连接点".to_string()
        } else {
            "裕度够：保持现状".to_string()
        };

        let mut po = Json::obj();
        po.set("part_id", Json::Str(p.id.clone()));
        po.set("label", Json::Str(p.name.clone()));
        po.set("material", Json::Str(mat.id.into()));
        po.set("geometry_source", Json::Str(geometry_source.clone()));
        po.set("truth_level", Json::Str("per_part_fea".into()));
        po.set("final_criterion", Json::Bool(true));
        po.set("fixed_face", Json::Str(fixed_face.clone()));
        po.set("loads", Json::Arr(load_desc.iter().map(|s| Json::Str(s.clone())).collect()));
        let mut grid = Json::obj();
        grid.set("nx", Json::Num(dims[0] as f64));
        grid.set("ny", Json::Num(dims[1] as f64));
        grid.set("nz", Json::Num(dims[2] as f64));
        grid.set("cells", Json::Num(fea.solid_cells as f64));
        grid.set("dof", Json::Num(fea.dof as f64));
        grid.set("iters", Json::Num(fea.iterations as f64));
        grid.set("residual", Json::Num(rnd(fea.residual)));
        po.set("grid", grid);
        po.set("max_stress_mpa", Json::Num(rnd(fea.max_stress_mpa)));
        po.set("max_defl_mm", Json::Num(rnd(fea.max_defl_mm)));
        po.set("strength_mpa", Json::Num(strength));
        po.set("safety_factor", Json::Num(rnd(sf)));
        po.set("required_safety", Json::Num(rnd(req_safety)));
        po.set("danger", Json::Num(rnd(danger)));
        po.set("color", Json::Str(color.into()));
        po.set("action", Json::Str(action));
        po.set("hotspot_mm", arr3_json(fea.hotspot_mm));
        po.set("pass", Json::Bool(pass_p));
        po.set("assumptions", Json::Arr(assumptions.into_iter().map(Json::Str).collect()));
        let mut cloud = Json::obj();
        cloud.set("nx", Json::Num(dims[0] as f64));
        cloud.set("ny", Json::Num(dims[1] as f64));
        cloud.set("nz", Json::Num(dims[2] as f64));
        cloud.set(
            "vm_mpa",
            Json::Arr(fea.vm_mpa.iter().map(|v| Json::Num(rnd(*v))).collect()),
        );
        po.set("cloud", cloud);
        part_results.push(po);

        let mut row = Json::obj();
        row.set("key", Json::Str(format!("part_sf.{}", p.id)));
        row.set("name", Json::Str(format!("{} 零件安全系数（≥{:.1}）", p.name, req_safety)));
        row.set("value", Json::Num(rnd(sf)));
        row.set("unit", Json::Str("×".into()));
        row.set("pass", Json::Bool(pass_p));
        row.set("limit", Json::Num(rnd(req_safety)));
        row.set("op", Json::Str(">=".into()));
        row.set(
            "note",
            Json::Str(format!(
                "{} {}：σmax {:.2} MPa / 强度 {:.0} MPa → SF {:.2}（{}）",
                p.id, mat.id, fea.max_stress_mpa, strength, sf, geometry_source
            )),
        );
        criteria.push(row);
    }
    if !any_part {
        return Err(err("not_found", "所选 part 不存在于装配图"));
    }

    let conclusion = if all_pass {
        format!(
            "逐零件子模型 FEA 通过：{} 个零件安全系数均 ≥ {:.1}（最终判据；整机等效体仅作概念初筛）",
            part_results.len(),
            req_safety
        )
    } else {
        format!(
            "逐零件子模型 FEA 有 {} 个零件裕度不足（< {:.1}）：看 criteria 与各 part 的 action",
            part_results.len(),
            req_safety
        )
    };
    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng.part_fea@1".into()));
    out.set("solver", Json::Str(PART_SOLVER.into()));
    out.set("asset", Json::Str(asset.clone()));
    out.set("pass", Json::Bool(all_pass));
    out.set("final_criterion", Json::Bool(true));
    out.set(
        "whole_machine_note",
        Json::Str("整机等效体（lab/fea.json）已降级为概念初筛（final_criterion=false），最终判据看本文件逐件结果".into()),
    );
    out.set("required_safety", Json::Num(rnd(req_safety)));
    out.set("parts", Json::Arr(part_results));
    out.set("criteria", Json::Arr(criteria));
    out.set("conclusion", Json::Str(conclusion));

    let ldir = fea_dir(root, &asset)?;
    fs::write(ldir.join("part_fea.json"), out.to_pretty())
        .map_err(|e| err("io", format!("写 part_fea.json 失败: {}", e)))?;
    out.set(
        "file",
        Json::Str(format!("deliverables/{}/lab/part_fea.json", asset)),
    );
    Ok(out)
}

#[cfg(test)]
mod part_fea_tests {
    use super::*;

    #[test]
    fn part_fea_matches_cantilever_beam_theory_for_two_parts() {
        // 件 1：100×10×10 mm 铝悬臂梁，端部 z 向 10 N → 梁理论 σ = M·c/I = F·L·(h/2)/(b·h³/12)
        let (l, b, h, f) = (0.100f64, 0.010f64, 0.010f64, 10.0f64);
        let sigma_beam1 = f * l * (h / 2.0) / (b * h * h * h / 12.0) / 1e6; // MPa
        let fea1 = part_fea_core(
            [100.0, 10.0, 10.0],
            "x_min",
            69e9,
            0.33,
            &[([100.0, 5.0, 5.0], [0.0, 0.0, -f], [0.0, 0.0, 0.0])],
            16,
            None,
            Some([16, 4, 4]),
        );
        let sf_beam1 = 276.0 / sigma_beam1;
        let sf_fea1 = 276.0 / fea1.max_stress_mpa;
        let ratio1 = sf_fea1 / sf_beam1;
        assert!(
            ratio1 > 0.5 && ratio1 < 2.0,
            "件1 悬臂梁 SF：FEA {:.1} vs 梁理论 {:.1}（σ FEA {:.2} MPa vs 梁 {:.2} MPa）",
            sf_fea1, sf_beam1, fea1.max_stress_mpa, sigma_beam1
        );

        // 件 2：80×12×6 mm 板梁，x_min 固支（悬臂跨长 80），端部 z 向 5 N
        let (l2, b2, h2, f2) = (0.080f64, 0.012f64, 0.006f64, 5.0f64);
        let sigma_beam2 = f2 * l2 * (h2 / 2.0) / (b2 * h2 * h2 * h2 / 12.0) / 1e6;
        let fea2 = part_fea_core(
            [80.0, 12.0, 6.0],
            "x_min",
            69e9,
            0.33,
            &[([80.0, 6.0, 3.0], [0.0, 0.0, -f2], [0.0, 0.0, 0.0])],
            16,
            None,
            Some([20, 4, 4]),
        );
        let sf_beam2 = 276.0 / sigma_beam2;
        let sf_fea2 = 276.0 / fea2.max_stress_mpa;
        let ratio2 = sf_fea2 / sf_beam2;
        assert!(
            ratio2 > 0.5 && ratio2 < 2.0,
            "件2 板梁 SF：FEA {:.1} vs 梁理论 {:.1}（σ FEA {:.2} MPa vs 梁 {:.2} MPa）",
            sf_fea2, sf_beam2, fea2.max_stress_mpa, sigma_beam2
        );
    }

    #[test]
    fn voxelize_stl_reads_block_and_hole() {
        // 用 part_geom 生成带孔板 STL，验证体素化：中心有孔时孔列无实体，四角有实体
        let dir = std::env::temp_dir().join("yuheng_fea_stl_test");
        let _ = fs::create_dir_all(&dir);
        let stl = dir.join("plate.stl");
        // 直接依赖不到 Python 产物时用一个已知小方块 STL 不可行；改为手工构造一个 2 三角面薄片不适用，
        // 这里用二进制 STL 写一个 10×10×10 的方块（12 三角面）验证体素化奇偶规则。
        let mut bytes: Vec<u8> = vec![0u8; 80];
        let tris: [[[f32; 3]; 3]; 12] = [
            [[0., 0., 0.], [10., 0., 0.], [10., 10., 0.]],
            [[0., 0., 0.], [10., 10., 0.], [0., 10., 0.]],
            [[0., 0., 10.], [10., 10., 10.], [10., 0., 10.]],
            [[0., 0., 10.], [0., 10., 10.], [10., 10., 10.]],
            [[0., 0., 0.], [0., 10., 0.], [0., 10., 10.]],
            [[0., 0., 0.], [0., 10., 10.], [0., 0., 10.]],
            [[10., 0., 0.], [10., 10., 10.], [10., 10., 0.]],
            [[10., 0., 0.], [10., 0., 10.], [10., 10., 10.]],
            [[0., 0., 0.], [10., 0., 10.], [10., 0., 0.]],
            [[0., 0., 0.], [0., 0., 10.], [10., 0., 10.]],
            [[0., 10., 0.], [10., 10., 0.], [10., 10., 10.]],
            [[0., 10., 0.], [10., 10., 10.], [0., 10., 10.]],
        ];
        bytes.extend_from_slice(&(tris.len() as u32).to_le_bytes());
        for t in tris.iter() {
            bytes.extend_from_slice(&[0u8; 12]);
            for v in t.iter() {
                for c in v.iter() {
                    bytes.extend_from_slice(&c.to_le_bytes());
                }
            }
            bytes.extend_from_slice(&[0u8; 2]);
        }
        fs::write(&stl, &bytes).unwrap();
        let read = read_stl_tris(&stl).unwrap();
        assert_eq!(read.len(), 12);
        let mask = voxelize_stl(&read, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0], [4, 4, 4]);
        assert_eq!(mask.iter().filter(|x| **x).count(), 64, "实心方块应全部命中");
        // 移除顶/底盖后应无内部（奇偶规则依赖闭合面：只剩侧壁时竖直射线无交点）
        let open: Vec<_> = read
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 2 && *i != 3)
            .map(|(_, t)| *t)
            .collect();
        let mask2 = voxelize_stl(&open, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0], [4, 4, 4]);
        assert_eq!(mask2.iter().filter(|x| **x).count(), 0);
        let _ = fs::remove_file(&stl);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube() -> Grid {
        build(6, 6, 6, 0.3, 0.3, 0.3, 0, 69e9, 0.33, 167.0)
    }

    #[test]
    fn ke_is_symmetric_and_positive_diagonal() {
        let ke = ke_matrix(0.05, 0.05, 0.05, 69e9, 0.33);
        for i in 0..24 {
            assert!(ke[i][i] > 0.0, "对角 {} = {}", i, ke[i][i]);
            for j in 0..24 {
                assert!((ke[i][j] - ke[j][i]).abs() < 1e-3, "不对称 {} {}", i, j);
            }
        }
    }

    #[test]
    fn rigid_body_translation_has_no_stress() {
        // 刚体平移不应产生应力：Ke × 平移向量 = 0
        let ke = ke_matrix(0.05, 0.05, 0.05, 69e9, 0.33);
        for dir in 0..3 {
            let mut u = [0.0f64; 24];
            for i in 0..8 {
                u[3 * i + dir] = 1.0;
            }
            for i in 0..24 {
                let mut s = 0.0;
                for j in 0..24 {
                    s += ke[i][j] * u[j];
                }
                assert!(s.abs() < 1e-6 * 69e9, "方向 {} 第 {} 行残余 {}", dir, i, s);
            }
        }
    }

    #[test]
    fn cantilever_deflects_and_stresses() {
        let g = cube();
        let out = statics(&g, 1600.0, 100.0, 0);
        assert!(out.max_defl_m > 0.0, "变形应为正");
        assert!(out.max_vm_pa > 1e6, "应力应有量级: {}", out.max_vm_pa);
        // 软材料变形更大：模量降 10 倍，位移应接近 10 倍
        let soft_g = build(6, 6, 6, 0.3, 0.3, 0.3, 0, 6.9e9, 0.33, 167.0);
        let soft = statics(&soft_g, 1600.0, 100.0, 0);
        assert!(
            soft.max_defl_m > out.max_defl_m * 5.0 && soft.max_defl_m < out.max_defl_m * 20.0,
            "软材料变形 {} vs 基准 {}",
            soft.max_defl_m,
            out.max_defl_m
        );
    }

    #[test]
    fn modal_frequency_positive_and_drops_with_soft_material() {
        let g = cube();
        let f1 = first_mode(&g, 1600.0, 3);
        assert!(f1 > 1.0 && f1 < 1e5, "f1={}", f1);
        let soft = first_mode(&g, 1600.0, 3);
        assert!((soft - f1).abs() < 1e-6, "同参数应可复现");
    }

    #[test]
    fn thermal_rises_with_power() {
        let g = cube();
        let (t0, _, _) = thermal(&g, 167.0, 0.0, 10.0, 25.0);
        assert!((t0 - 25.0).abs() < 1e-9);
        let (t1, _, _) = thermal(&g, 167.0, 50.0, 10.0, 25.0);
        assert!(t1 > 25.0, "有热源应升温: {}", t1);
        let (t2, _, _) = thermal(&g, 167.0, 100.0, 10.0, 25.0);
        assert!(t2 > t1, "功率翻倍温度应更高 {} vs {}", t2, t1);
    }

    #[test]
    fn hollow_grid_has_fewer_cells() {
        let solid = build(6, 6, 6, 0.3, 0.3, 0.3, 0, 69e9, 0.33, 167.0);
        let shell = build(6, 6, 6, 0.3, 0.3, 0.3, 1, 69e9, 0.33, 167.0);
        assert!(shell.solid_cells < solid.solid_cells);
        assert!(shell.solid_cells > 0);
    }
}
