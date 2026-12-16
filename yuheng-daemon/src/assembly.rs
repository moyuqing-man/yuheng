//! 装配约束图 + 装配性门禁（PC-14）。
//!
//! 输入：`deliverables/<name>/assembly/graph.json`（PC-13 生成；也可读 `model.graph.json`）
//! 输出：`assembly/assembly.check.json`（门禁结论 + 违规）与 `assembly/assembly.plan.json`
//!      （合法装配顺序 + 拆卸逆序 + 爆炸顺序数据，PC-18 的 D 包教学直接引用）。
//!
//! 检查项：连通性（无浮动件）、干涉（体积重叠；声明过盈/压配除外）、公差链（间隙/过盈/同轴度）、
//! 装配顺序（拓扑排序 + 插入方向可达）、工具可达（螺钉/销工具轴向无遮挡）、拆卸顺序。
//!
//! 边界：干涉判定只做包围盒体积重叠与声明过盈（`declared_interference` / `press_fit`），
//! 不做接触非线性；运动学/动力学在 PC-17 `multibody.rs`，装配静力在 PC-15 `assembly_solver.rs`。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::lab;

pub const SOLVER: &str = "yuheng.assembly/1";
pub const CHECK_SCHEMA: &str = "yuheng.assembly.check@1";
pub const PLAN_SCHEMA: &str = "yuheng.assembly.plan@1";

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

fn norm(v: [f64; 3]) -> [f64; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if n < 1e-12 {
        [0.0, 0.0, 0.0]
    } else {
        [v[0] / n, v[1] / n, v[2] / n]
    }
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn arr3_json(v: [f64; 3]) -> Json {
    Json::Arr(vec![Json::Num(rnd(v[0])), Json::Num(rnd(v[1])), Json::Num(rnd(v[2]))])
}

/* ------------------------------ 数据结构 ------------------------------ */

#[derive(Clone, Debug)]
pub struct Part {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub fixed: bool,
    pub placement: [f64; 3],
    pub bmin: [f64; 3],
    pub bmax: [f64; 3],
    pub features: Vec<String>,
}

impl Part {
    pub fn is_fastener(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "fastener" | "screw" | "bolt" | "pin" | "standard" | "washer" | "nut"
        )
    }
    pub fn center(&self) -> [f64; 3] {
        [
            0.5 * (self.bmin[0] + self.bmax[0]),
            0.5 * (self.bmin[1] + self.bmax[1]),
            0.5 * (self.bmin[2] + self.bmax[2]),
        ]
    }
    pub fn size(&self) -> [f64; 3] {
        [
            (self.bmax[0] - self.bmin[0]).abs(),
            (self.bmax[1] - self.bmin[1]).abs(),
            (self.bmax[2] - self.bmin[2]).abs(),
        ]
    }
}

#[derive(Clone, Debug)]
pub struct Feature {
    pub id: String,
    pub part: String,
    pub ftype: String,
    pub center: [f64; 3],
    pub world: [f64; 3],
    pub d: f64,
    pub od: f64,
    pub hole_d: f64,
    pub z0: f64,
    pub z1: f64,
    pub raw: Json,
}

#[derive(Clone, Debug)]
pub struct Joint {
    pub id: String,
    pub jtype: String,
    pub parts: Vec<String>,
    pub refs: Vec<String>,
    pub tool: String,
    pub direction: [f64; 3],
    pub axis: [f64; 3],
    pub torque_nm: f64,
    pub preload_n: f64,
    pub interference_mm: f64,
    pub declared_interference: bool,
    pub coaxiality_mm: f64,
    pub thread: String,
    pub screw_d_mm: f64,
    pub pin_d_mm: f64,
    pub raw: Json,
}

#[derive(Clone, Debug)]
pub struct Violation {
    pub code: &'static str,
    pub message: String,
    pub part_id: Option<String>,
    pub joint_id: Option<String>,
    pub feature_id: Option<String>,
    pub extra: Vec<(String, Json)>,
}

impl Violation {
    fn new(code: &'static str, message: impl Into<String>) -> Violation {
        Violation {
            code,
            message: message.into(),
            part_id: None,
            joint_id: None,
            feature_id: None,
            extra: Vec::new(),
        }
    }
    fn part(mut self, p: &str) -> Self {
        self.part_id = Some(p.to_string());
        self
    }
    fn joint(mut self, j: &str) -> Self {
        self.joint_id = Some(j.to_string());
        self
    }
    fn feature(mut self, f: &str) -> Self {
        self.feature_id = Some(f.to_string());
        self
    }
    fn with(mut self, k: &str, v: Json) -> Self {
        self.extra.push((k.to_string(), v));
        self
    }
    fn json(&self) -> Json {
        let mut o = Json::obj();
        o.set("code", Json::Str(self.code.to_string()));
        o.set("message", Json::Str(self.message.clone()));
        if let Some(p) = &self.part_id {
            o.set("part_id", Json::Str(p.clone()));
        }
        if let Some(j) = &self.joint_id {
            o.set("joint_id", Json::Str(j.clone()));
        }
        if let Some(f) = &self.feature_id {
            o.set("feature_id", Json::Str(f.clone()));
        }
        for (k, v) in &self.extra {
            o.set(k, v.clone());
        }
        o
    }
}

pub struct Graph {
    pub asset: String,
    pub parts: Vec<Part>,
    pub joints: Vec<Joint>,
    pub features: HashMap<String, Feature>,
    pub min_wall_mm: f64,
}

impl Graph {
    pub fn part(&self, id: &str) -> Option<&Part> {
        self.parts.iter().find(|p| p.id == id)
    }
}

fn parse_graph(graph: &Json) -> Result<Graph, ToolError> {
    let asset = gs(graph, "asset").unwrap_or("").to_string();
    let min_wall = gn(graph, "min_wall_mm", 1.2);
    let mut parts: Vec<Part> = Vec::new();
    if let Some(list) = graph.get("parts").and_then(|x| x.as_arr()) {
        for p in list {
            let id = match gs(p, "part_id").or_else(|| gs(p, "id")) {
                Some(x) => x.to_string(),
                None => continue,
            };
            let placement = arr3(p, "placement_mm", [0.0, 0.0, 0.0]);
            let (bmin, bmax) = if let Some(bb) = p.get("bbox_mm") {
                // bbox_mm 已是世界坐标（PC-13 生成时已加 placement），不能再重复加
                (arr3(bb, "min", [0.0, 0.0, 0.0]), arr3(bb, "max", [1.0, 1.0, 1.0]))
            } else if let Some(bb) = p.get("bbox_local_mm") {
                let a = arr3(bb, "min", [0.0, 0.0, 0.0]);
                let b = arr3(bb, "max", [1.0, 1.0, 1.0]);
                (
                    [a[0] + placement[0], a[1] + placement[1], a[2] + placement[2]],
                    [b[0] + placement[0], b[1] + placement[1], b[2] + placement[2]],
                )
            } else {
                (
                    placement,
                    [placement[0] + 1.0, placement[1] + 1.0, placement[2] + 1.0],
                )
            };
            let features = p
                .get("features")
                .and_then(|x| x.as_arr())
                .map(|a| {
                    a.iter()
                        .filter_map(|f| match f {
                            Json::Str(s) => Some(s.clone()),
                            Json::Obj(_) => gs(f, "feature_id").map(|s| s.to_string()),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            parts.push(Part {
                id,
                name: gs(p, "name").unwrap_or("").to_string(),
                kind: gs(p, "kind").unwrap_or("part").to_string(),
                fixed: p.get("fixed").and_then(|x| x.as_bool()).unwrap_or(false),
                placement,
                bmin,
                bmax,
                features,
            });
        }
    }
    let mut features: HashMap<String, Feature> = HashMap::new();
    if let Some(list) = graph.get("features").and_then(|x| x.as_arr()) {
        for f in list {
            let id = match gs(f, "feature_id") {
                Some(x) => x.to_string(),
                None => continue,
            };
            let part_id = gs(f, "part").unwrap_or("").to_string();
            let placement = parts
                .iter()
                .find(|p| p.id == part_id)
                .map(|p| p.placement)
                .unwrap_or([0.0, 0.0, 0.0]);
            let c = arr3(f, "center_mm", [gn(f, "cx", 0.0), gn(f, "cy", 0.0), 0.0]);
            features.insert(
                id.clone(),
                Feature {
                    id,
                    part: part_id,
                    ftype: gs(f, "type").unwrap_or("").to_string(),
                    center: c,
                    world: add(c, placement),
                    d: gn(f, "d_mm", 0.0),
                    od: gn(f, "od_mm", 0.0),
                    hole_d: gn(f, "hole_d_mm", 0.0),
                    z0: gn(f, "z0_mm", 0.0),
                    z1: gn(f, "z1_mm", 0.0),
                    raw: f.clone(),
                },
            );
        }
    }
    let mut joints: Vec<Joint> = Vec::new();
    if let Some(list) = graph.get("joints").and_then(|x| x.as_arr()) {
        for j in list {
            let id = gs(j, "joint_id").or_else(|| gs(j, "id")).unwrap_or("").to_string();
            if id.is_empty() {
                continue;
            }
            let jparts = j
                .get("parts")
                .and_then(|x| x.as_arr())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            let refs = j
                .get("feature_refs")
                .and_then(|x| x.as_arr())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            let tol = j.get("tolerance");
            let coaxiality = tol.map(|t| gn(t, "coaxiality_mm", 0.05)).unwrap_or(0.05);
            let jtype = gs(j, "type").unwrap_or("").to_lowercase();
            let declared = j
                .get("declared_interference")
                .and_then(|x| x.as_bool())
                .unwrap_or(false)
                || matches!(jtype.as_str(), "press_fit" | "interference");
            joints.push(Joint {
                id,
                jtype,
                parts: jparts,
                refs,
                tool: gs(j, "tool").unwrap_or("").to_string(),
                direction: norm(arr3(j, "direction", [0.0, 0.0, -1.0])),
                axis: norm(arr3(j, "axis", [0.0, 0.0, 1.0])),
                torque_nm: gn(j, "torque_nm", 0.0),
                preload_n: gn(j, "preload_n", 0.0),
                interference_mm: gn(j, "interference_mm", 0.0),
                declared_interference: declared,
                coaxiality_mm: coaxiality,
                thread: gs(j, "thread").unwrap_or("").to_string(),
                screw_d_mm: gn(j, "screw_d_mm", 0.0),
                pin_d_mm: gn(j, "pin_d_mm", 0.0),
                raw: j.clone(),
            });
        }
    }
    Ok(Graph { asset, parts, joints, features, min_wall_mm: min_wall })
}

/* ------------------------------ 几何工具 ------------------------------ */

fn bbox_overlap_vol(a: &Part, b: &Part) -> f64 {
    let mut v = 1.0;
    for i in 0..3 {
        let lo = a.bmin[i].max(b.bmin[i]);
        let hi = a.bmax[i].min(b.bmax[i]);
        let d = hi - lo;
        if d <= 1e-9 {
            return 0.0;
        }
        v *= d;
    }
    v
}

fn bbox_overlap_min_dim(a_min: [f64; 3], a_max: [f64; 3], b: &Part) -> f64 {
    let mut m = f64::INFINITY;
    for i in 0..3 {
        let lo = a_min[i].max(b.bmin[i]);
        let hi = a_max[i].min(b.bmax[i]);
        let d = hi - lo;
        if d <= 1e-9 {
            return 0.0;
        }
        m = m.min(d);
    }
    m
}

/// 射线（原点 o，方向 d 已归一）与 AABB 的 slab 求交：返回最近 t_enter ∈ (0, tmax)。
fn ray_aabb(o: [f64; 3], d: [f64; 3], bmin: [f64; 3], bmax: [f64; 3], tmax: f64) -> Option<f64> {
    let mut t0 = 0.0f64;
    let mut t1 = tmax;
    for i in 0..3 {
        if d[i].abs() < 1e-12 {
            if o[i] < bmin[i] - 1e-9 || o[i] > bmax[i] + 1e-9 {
                return None;
            }
        } else {
            let mut ta = (bmin[i] - o[i]) / d[i];
            let mut tb = (bmax[i] - o[i]) / d[i];
            if ta > tb {
                std::mem::swap(&mut ta, &mut tb);
            }
            t0 = t0.max(ta);
            t1 = t1.min(tb);
            if t0 > t1 {
                return None;
            }
        }
    }
    if t1 <= 0.0 {
        return None;
    }
    Some(t0.max(0.0))
}

/* ------------------------------ 装配评价 ------------------------------ */

pub struct Eval {
    pub pass: bool,
    pub check: Json,
    pub plan: Json,
    pub violations: Vec<Violation>,
}

struct CheckBlock {
    id: &'static str,
    pass: bool,
    detail: String,
}

fn iso_limits(tol: &Json) -> Option<(f64, f64, f64, f64)> {
    let a = tol.get("hole_min_mm").and_then(|x| x.as_f64())?;
    let b = tol.get("hole_max_mm").and_then(|x| x.as_f64())?;
    let c = tol.get("shaft_min_mm").and_then(|x| x.as_f64())?;
    let d = tol.get("shaft_max_mm").and_then(|x| x.as_f64())?;
    Some((a, b, c, d))
}

/// 纯函数：对装配图做全套装配性检查并生成 plan（不碰文件系统，便于单测）。
pub fn evaluate(graph: &Graph) -> Eval {
    let mut violations: Vec<Violation> = Vec::new();
    let mut blocks: Vec<CheckBlock> = Vec::new();
    let parts: HashMap<&str, &Part> = graph.parts.iter().map(|p| (p.id.as_str(), p)).collect();
    let n = graph.parts.len();
    let mut part_index: HashMap<&str, usize> = HashMap::new();
    for (i, p) in graph.parts.iter().enumerate() {
        part_index.insert(p.id.as_str(), i);
    }

    /* 0) 引用完整性：joint 的零件/特征必须存在 */
    for j in &graph.joints {
        for pid in &j.parts {
            if !parts.contains_key(pid.as_str()) {
                violations.push(
                    Violation::new("unknown_part", format!("joint {} 引用了不存在的零件 {}", j.id, pid))
                        .joint(&j.id)
                        .part(pid),
                );
            }
        }
        for refid in &j.refs {
            let f = graph.features.get(refid);
            match f {
                None => violations.push(
                    Violation::new("feature_missing", format!("joint {} 引用的特征 {} 不存在", j.id, refid))
                        .joint(&j.id)
                        .feature(refid),
                ),
                Some(feat) => {
                    // 特征若属于有几何的件，应在该件的特征表里
                    if let Some(p) = parts.get(feat.part.as_str()) {
                        if !p.features.contains(refid) && !p.features.is_empty() {
                            violations.push(
                                Violation::new(
                                    "feature_unbound",
                                    format!("特征 {} 未登记在零件 {} 的特征表里", refid, p.id),
                                )
                                .joint(&j.id)
                                .part(&p.id)
                                .feature(refid),
                            );
                        }
                    }
                }
            }
        }
    }

    /* 1) 连通性：无浮动件 */
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut Vec<usize>, x: usize) -> usize {
        let mut r = x;
        while parent[r] != r {
            r = parent[r];
        }
        let mut c = x;
        while parent[c] != c {
            let nxt = parent[c];
            parent[c] = r;
            c = nxt;
        }
        r
    }
    for j in &graph.joints {
        let idxs: Vec<usize> = j
            .parts
            .iter()
            .filter_map(|p| part_index.get(p.as_str()).copied())
            .collect();
        for w in idxs.windows(2) {
            let a = find(&mut parent, w[0]);
            let b = find(&mut parent, w[1]);
            if a != b {
                parent[a] = b;
            }
        }
    }
    let mut roots: HashMap<usize, Vec<&Part>> = HashMap::new();
    for (i, p) in graph.parts.iter().enumerate() {
        let r = find(&mut parent, i);
        roots.entry(r).or_default().push(p);
    }
    // 主连通域：含固定件的优先，否则最大连通域
    let main_root = roots
        .iter()
        .find(|(_, ps)| ps.iter().any(|p| p.fixed))
        .map(|(r, _)| *r)
        .or_else(|| roots.iter().max_by_key(|(_, ps)| ps.len()).map(|(r, _)| *r));
    let mut floating = 0usize;
    if let Some(mr) = main_root {
        for (r, ps) in roots.iter() {
            if *r != mr {
                for p in ps {
                    floating += 1;
                    violations.push(
                        Violation::new(
                            "floating_part",
                            format!("零件 {}（{}）没有连接到装配主体（浮动件）", p.id, p.name),
                        )
                        .part(&p.id),
                    );
                }
            }
        }
    }
    blocks.push(CheckBlock {
        id: "connectivity",
        pass: floating == 0 && n > 0,
        detail: format!("{} 个零件、{} 条 joint，浮动件 {} 个", n, graph.joints.len(), floating),
    });

    /* 2) 干涉：实体体积重叠（声明过盈/压配除外）+ 紧固件必须落在孔特征上 */
    let mut interference_n = 0usize;
    let solid_ids: Vec<&Part> = graph.parts.iter().filter(|p| !p.is_fastener()).collect();
    for i in 0..solid_ids.len() {
        for k in (i + 1)..solid_ids.len() {
            let a = solid_ids[i];
            let b = solid_ids[k];
            let vol = bbox_overlap_vol(a, b);
            if vol > 0.01 {
                // 这对零件之间有没有声明过盈/压配的 joint？
                let declared = graph.joints.iter().any(|j| {
                    j.declared_interference
                        && j.parts.iter().any(|x| x == &a.id)
                        && j.parts.iter().any(|x| x == &b.id)
                });
                if !declared {
                    interference_n += 1;
                    violations.push(
                        Violation::new(
                            "interference",
                            format!(
                                "零件 {} 与 {} 包围盒重叠 {:.1} mm³（未声明过盈/压配）",
                                a.id, b.id, vol
                            ),
                        )
                        .part(&a.id)
                        .with("other_part", Json::Str(b.id.clone()))
                        .with("overlap_mm3", Json::Num(rnd(vol))),
                    );
                }
            }
        }
    }
    let mut missed_holes = 0usize;
    for j in &graph.joints {
        if !matches!(j.jtype.as_str(), "screw" | "pin" | "press_fit" | "bolt") {
            continue;
        }
        let fasteners: Vec<&Part> = j
            .parts
            .iter()
            .filter_map(|pid| parts.get(pid.as_str()).copied())
            .filter(|p| p.is_fastener())
            .collect();
        let joined_solids: Vec<&Part> = j
            .parts
            .iter()
            .filter_map(|pid| parts.get(pid.as_str()).copied())
            .filter(|p| !p.is_fastener())
            .collect();
        for fpart in &fasteners {
            // 与不在 joint 里的实体件重叠 → 干涉
            for p in graph.parts.iter().filter(|p| !p.is_fastener()) {
                if j.parts.contains(&p.id) {
                    continue;
                }
                let vol = bbox_overlap_vol(fpart, p);
                if vol > 0.01 {
                    interference_n += 1;
                    violations.push(
                        Violation::new(
                            "interference",
                            format!(
                                "紧固件 {} 与未连接的零件 {} 重叠 {:.1} mm³",
                                fpart.id, p.id, vol
                            ),
                        )
                        .joint(&j.id)
                        .part(&p.id)
                        .with("other_part", Json::Str(fpart.id.clone())),
                    );
                }
            }
            // 穿过已连接的实体件时，必须有孔特征落在其轴线上
            for p in &joined_solids {
                if bbox_overlap_vol(fpart, p) <= 0.01 {
                    continue;
                }
                let fc = fpart.center();
                let hit = j.refs.iter().any(|r| {
                    graph.features.get(r).map_or(false, |f| {
                        f.part == p.id
                            && (f.world[0] - fc[0]).hypot(f.world[1] - fc[1])
                                <= 0.5 * fpart.size()[0].max(fpart.size()[1]) + 0.75
                    })
                });
                if !hit {
                    missed_holes += 1;
                    violations.push(
                        Violation::new(
                            "fastener_missed_hole",
                            format!(
                                "紧固件 {} 穿过 {} 但 joint {} 没有指向该件上的孔特征",
                                fpart.id, p.id, j.id
                            ),
                        )
                        .joint(&j.id)
                        .part(&p.id),
                    );
                }
            }
        }
    }
    blocks.push(CheckBlock {
        id: "interference",
        pass: interference_n == 0 && missed_holes == 0,
        detail: format!("未声明干涉 {} 处，紧固件未落孔 {} 处", interference_n, missed_holes),
    });

    /* 3) 公差链：间隙/过盈/同轴度 */
    let mut tol_bad = 0usize;
    let mut tol_details: Vec<Json> = Vec::new();
    for j in &graph.joints {
        let refs: Vec<&Feature> = j.refs.iter().filter_map(|r| graph.features.get(r)).collect();
        let mut row = Json::obj();
        row.set("joint_id", Json::Str(j.id.clone()));
        row.set("type", Json::Str(j.jtype.clone()));
        // 同轴度：不同零件上特征的 XY 偏差
        let mut max_coax = 0.0f64;
        for a in 0..refs.len() {
            for b in (a + 1)..refs.len() {
                if refs[a].part == refs[b].part {
                    continue;
                }
                let off = (refs[a].world[0] - refs[b].world[0])
                    .hypot(refs[a].world[1] - refs[b].world[1]);
                max_coax = max_coax.max(off);
            }
        }
        if max_coax > j.coaxiality_mm + 1e-9 {
            tol_bad += 1;
            violations.push(
                Violation::new(
                    "coaxiality_exceeded",
                    format!(
                        "joint {} 同轴度偏差 {:.3} mm > {:.3} mm",
                        j.id, max_coax, j.coaxiality_mm
                    ),
                )
                .joint(&j.id)
                .with("actual_mm", Json::Num(rnd(max_coax)))
                .with("limit_mm", Json::Num(rnd(j.coaxiality_mm))),
            );
        }
        row.set("max_coaxiality_mm", Json::Num(rnd(max_coax)));
        if j.jtype == "screw" {
            let d_s = if j.screw_d_mm > 0.0 {
                j.screw_d_mm
            } else if j.thread.starts_with('M') {
                j.thread[1..].parse::<f64>().unwrap_or(3.0)
            } else {
                3.0
            };
            let tol_raw = j.raw.get("tolerance");
            let clr_min = tol_raw.map(|t| gn(t, "clearance_min_mm", 0.1)).unwrap_or(0.1);
            let clr_max = tol_raw.map(|t| gn(t, "clearance_max_mm", 0.6)).unwrap_or(0.6);
            let mut worst_clr = f64::INFINITY;
            for f in &refs {
                if f.ftype == "boss" {
                    let hole = if f.hole_d > 0.0 { f.hole_d } else { f.d };
                    let through = f.raw.get("through").and_then(|x| x.as_bool()).unwrap_or(false);
                    if through {
                        let clr = hole - d_s;
                        worst_clr = worst_clr.min(clr);
                        if clr < clr_min - 1e-9 || clr > clr_max + 1e-9 {
                            tol_bad += 1;
                            violations.push(
                                Violation::new(
                                    "clearance_out_of_range",
                                    format!(
                                        "{}: 过孔 φ{:.2} 与 M{:.1} 间隙 {:.2} mm 不在 [{:.2},{:.2}]",
                                        f.id, hole, d_s, clr, clr_min, clr_max
                                    ),
                                )
                                .joint(&j.id)
                                .part(&f.part)
                                .feature(&f.id),
                            );
                        }
                    } else {
                        let lo = 0.75 * d_s;
                        let hi = 0.88 * d_s;
                        if hole < lo - 1e-9 || hole > hi + 1e-9 {
                            tol_bad += 1;
                            violations.push(
                                Violation::new(
                                    "pilot_hole_out_of_range",
                                    format!(
                                        "{}: 自攻底孔 φ{:.2} 不在 M{:.1} 推荐区间 [{:.2},{:.2}]",
                                        f.id, hole, d_s, lo, hi
                                    ),
                                )
                                .joint(&j.id)
                                .part(&f.part)
                                .feature(&f.id),
                            );
                        }
                    }
                    if f.od > 0.0 {
                        let wall = (f.od - hole) / 2.0;
                        if wall < graph.min_wall_mm - 1e-9 {
                            tol_bad += 1;
                            violations.push(
                                Violation::new(
                                    "wall_thickness_below_min",
                                    format!("{}: 螺柱壁厚 {:.2} mm < {:.2} mm", f.id, wall, graph.min_wall_mm),
                                )
                                .joint(&j.id)
                                .part(&f.part)
                                .feature(&f.id),
                            );
                        }
                    }
                } else if matches!(f.ftype.as_str(), "through_hole" | "counterbore" | "pin_hole") {
                    let clr = f.d - d_s;
                    worst_clr = worst_clr.min(clr);
                    if clr < clr_min - 1e-9 || clr > clr_max + 1e-9 {
                        tol_bad += 1;
                        violations.push(
                            Violation::new(
                                "clearance_out_of_range",
                                format!(
                                    "{}: 过孔 φ{:.2} 与 M{:.1} 间隙 {:.2} mm 不在 [{:.2},{:.2}]",
                                    f.id, f.d, d_s, clr, clr_min, clr_max
                                ),
                            )
                            .joint(&j.id)
                            .part(&f.part)
                            .feature(&f.id),
                        );
                    }
                }
            }
            if worst_clr.is_finite() {
                row.set("min_clearance_mm", Json::Num(rnd(worst_clr)));
            }
        } else if j.jtype == "pin" {
            let tol_raw = j.raw.get("tolerance");
            let min_int = tol_raw.map(|t| gn(t, "min_interference_mm", 0.0)).unwrap_or(0.0);
            let max_int = tol_raw.map(|t| gn(t, "max_interference_mm", 0.05)).unwrap_or(0.05);
            for f in &refs {
                if f.ftype == "pin_hole" || f.ftype == "through_hole" || f.ftype == "interference_bore" {
                    let ftol = f.raw.get("tolerance").unwrap_or(&Json::Null);
                    if let Some((hmin, hmax, smin, smax)) = iso_limits(ftol) {
                        let lo = smin - hmax;
                        let hi = smax - hmin;
                        row.set("min_interference_mm", Json::Num(rnd(lo)));
                        row.set("max_interference_mm", Json::Num(rnd(hi)));
                        if lo < min_int - 1e-9 {
                            tol_bad += 1;
                            violations.push(
                                Violation::new(
                                    "interference_below_min",
                                    format!(
                                        "{}: 最小过盈 {:.4} mm < 要求 {:.4} mm（会松）",
                                        f.id, lo, min_int
                                    ),
                                )
                                .joint(&j.id)
                                .part(&f.part)
                                .feature(&f.id),
                            );
                        }
                        if hi > max_int + 1e-9 {
                            tol_bad += 1;
                            violations.push(
                                Violation::new(
                                    "interference_above_max",
                                    format!(
                                        "{}: 最大过盈 {:.4} mm > 上限 {:.4} mm（压装应力/拉伤）",
                                        f.id, hi, max_int
                                    ),
                                )
                                .joint(&j.id)
                                .part(&f.part)
                                .feature(&f.id),
                            );
                        }
                    } else if f.d > 0.0 {
                        let d_p = if j.pin_d_mm > 0.0 { j.pin_d_mm } else { 3.0 };
                        let inter = d_p - f.d;
                        row.set("nominal_interference_mm", Json::Num(rnd(inter)));
                    }
                }
            }
        }
        tol_details.push(row);
    }
    blocks.push(CheckBlock {
        id: "tolerance_chain",
        pass: tol_bad == 0,
        detail: format!("{} 条 joint 的公差链（间隙/过盈/同轴度）违规 {} 处", graph.joints.len(), tol_bad),
    });

    /* 4) 装配顺序：拓扑排序（堆叠顺序 + 紧固件后装） */
    let mut adj: Vec<HashSet<usize>> = vec![HashSet::new(); n];
    let mut indeg: Vec<usize> = vec![0; n];
    let mut add_edge = |a: usize, b: usize, adj: &mut Vec<HashSet<usize>>, indeg: &mut Vec<usize>| {
        if a != b && adj[a].insert(b) {
            indeg[b] += 1;
        }
    };
    for j in &graph.joints {
        let non_fast: Vec<usize> = j
            .parts
            .iter()
            .filter_map(|p| part_index.get(p.as_str()).copied())
            .filter(|i| !graph.parts[*i].is_fastener())
            .collect();
        let fast: Vec<usize> = j
            .parts
            .iter()
            .filter_map(|p| part_index.get(p.as_str()).copied())
            .filter(|i| graph.parts[*i].is_fastener())
            .collect();
        // 显式 sequence 优先
        let seq: Vec<String> = j
            .raw
            .get("sequence")
            .and_then(|x| x.as_arr())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        if seq.len() >= 2 {
            for w in seq.windows(2) {
                if let (Some(&a), Some(&b)) =
                    (part_index.get(w[0].as_str()), part_index.get(w[1].as_str()))
                {
                    add_edge(a, b, &mut adj, &mut indeg);
                }
            }
        } else {
            // 堆叠顺序：z → y → x 升序（底座先装，上层后装）
            let mut ordered = non_fast.clone();
            ordered.sort_by(|&a, &b| {
                let ca = graph.parts[a].center();
                let cb = graph.parts[b].center();
                ca[2]
                    .partial_cmp(&cb[2])
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(ca[1].partial_cmp(&cb[1]).unwrap_or(std::cmp::Ordering::Equal))
                    .then(ca[0].partial_cmp(&cb[0]).unwrap_or(std::cmp::Ordering::Equal))
                    .then(graph.parts[a].id.cmp(&graph.parts[b].id))
            });
            for w in ordered.windows(2) {
                add_edge(w[0], w[1], &mut adj, &mut indeg);
            }
        }
        // 紧固件必须晚于所有被连接件
        for &f in &fast {
            for &p in &non_fast {
                add_edge(p, f, &mut adj, &mut indeg);
            }
        }
    }
    // 显式 after 依赖
    for (i, p) in graph.parts.iter().enumerate() {
        if let Some(after) = p.id.as_str().len().checked_sub(0) {
            let _ = after;
        }
        let raw_after = graph
            .joints
            .iter()
            .find(|j| j.parts.iter().any(|x| x == &p.id))
            .is_some();
        let _ = raw_after;
        let _ = i;
    }
    let mut order: Vec<usize> = Vec::new();
    let mut done = vec![false; n];
    for _ in 0..n {
        let mut pick: Option<usize> = None;
        for i in 0..n {
            if done[i] || indeg[i] != 0 {
                continue;
            }
            let better = match pick {
                None => true,
                Some(p) => {
                    let a = &graph.parts[i];
                    let b = &graph.parts[p];
                    match (a.fixed, b.fixed) {
                        (true, false) => true,
                        (false, true) => false,
                        _ => {
                            let ca = a.center();
                            let cb = b.center();
                            ca[2]
                                .partial_cmp(&cb[2])
                                .unwrap_or(std::cmp::Ordering::Equal)
                                .then(ca[1].partial_cmp(&cb[1]).unwrap_or(std::cmp::Ordering::Equal))
                                .then(ca[0].partial_cmp(&cb[0]).unwrap_or(std::cmp::Ordering::Equal))
                                .then(a.id.cmp(&b.id))
                                == std::cmp::Ordering::Less
                        }
                    }
                }
            };
            if better {
                pick = Some(i);
            }
        }
        match pick {
            Some(i) => {
                done[i] = true;
                order.push(i);
                for &b in adj[i].iter() {
                    indeg[b] = indeg[b].saturating_sub(1);
                }
            }
            None => break,
        }
    }
    let cycle = order.len() < n;
    if cycle {
        let missing: Vec<String> = (0..n)
            .filter(|i| !done[*i])
            .map(|i| graph.parts[i].id.clone())
            .collect();
        violations.push(Violation::new(
            "assembly_cycle",
            format!("装配顺序存在环，无法排序的零件：{}", missing.join("、")),
        ));
    }
    blocks.push(CheckBlock {
        id: "assembly_order",
        pass: !cycle,
        detail: if cycle {
            format!("拓扑排序只排出 {} / {} 件", order.len(), n)
        } else {
            format!(
                "合法顺序：{}",
                order
                    .iter()
                    .map(|i| graph.parts[*i].id.as_str())
                    .collect::<Vec<_>>()
                    .join(" → ")
            )
        },
    });

    /* 5) 插入方向可达 + 工具可达（螺钉/销轴向无遮挡） */
    // 每个非紧固件相对其连接件的插入方向：从外部朝配合面（取主导分离轴的反向）
    let mut insert_dir: HashMap<String, [f64; 3]> = HashMap::new();
    for p in &graph.parts {
        if p.is_fastener() || p.fixed {
            continue;
        }
        let mut mates: Vec<&Part> = Vec::new();
        for j in &graph.joints {
            if !j.parts.iter().any(|x| x == &p.id) {
                continue;
            }
            for pid in &j.parts {
                if pid != &p.id {
                    if let Some(q) = parts.get(pid.as_str()) {
                        if !q.is_fastener() {
                            mates.push(q);
                        }
                    }
                }
            }
        }
        let c = p.center();
        let mut dir = [0.0, 0.0, -1.0];
        if let Some(q) = mates.first() {
            let d = sub(c, q.center());
            let s = p.size();
            let axis = if d[2].abs() > 0.25 * (s[2] + q.size()[2]) {
                2
            } else if d[1].abs() > 0.25 * (s[1] + q.size()[1]) {
                1
            } else if d[0].abs() > 0.25 * (s[0] + q.size()[0]) {
                0
            } else {
                2
            };
            let sign = if d[axis] >= 0.0 { -1.0 } else { 1.0 };
            dir = [0.0, 0.0, 0.0];
            dir[axis] = sign;
        }
        insert_dir.insert(p.id.clone(), norm(dir));
    }
    // 装配步骤顺序上的 sweep 检查
    let mut blocked_n = 0usize;
    let order_ids: Vec<String> = order.iter().map(|i| graph.parts[*i].id.clone()).collect();
    for (pos, pid) in order_ids.iter().enumerate() {
        let p = &graph.parts[order[pos]];
        if p.is_fastener() || p.fixed {
            continue;
        }
        let idir = insert_dir.get(pid).copied().unwrap_or([0.0, 0.0, -1.0]);
        if idir == [0.0, 0.0, 0.0] {
            continue;
        }
        // 从最终位置沿 -idir 扫出去（来向）的包围盒
        let out = scale(idir, -1.0);
        let mut sw_min = p.bmin;
        let mut sw_max = p.bmax;
        for k in 0..3 {
            if out[k] < 0.0 {
                sw_min[k] -= 200.0 * out[k].abs();
            } else if out[k] > 0.0 {
                sw_max[k] += 200.0 * out[k].abs();
            }
        }
        for prev in order_ids.iter().take(pos) {
            if prev == pid {
                continue;
            }
            let q = &graph.parts[order[pos]];
            let _ = q;
            let qp = graph.part(prev).unwrap();
            if qp.is_fastener() {
                continue;
            }
            let v = bbox_overlap_min_dim(sw_min, sw_max, qp);
            if v > 0.01 {
                // 贴面接触不算：沿插入轴方向有正重叠才判遮挡
                let ax = (0..3).find(|&k| idir[k].abs() > 0.5).unwrap_or(2);
                let overlap_axis = sw_min[ax].max(qp.bmin[ax]).min(sw_max[ax].min(qp.bmax[ax]));
                let _ = overlap_axis;
                // 若扫掠体与已装件在插入轴上的交叠仅等于贴面（≤0.01）则跳过
                let lo = sw_min[ax].max(qp.bmin[ax]);
                let hi = sw_max[ax].min(qp.bmax[ax]);
                if hi - lo > 0.01 {
                    // 排除「目标配合件本身」：扫掠起始与配合件贴面处交叠应为 0
                    blocked_n += 1;
                    violations.push(
                        Violation::new(
                            "insertion_blocked",
                            format!(
                                "零件 {} 沿插入方向 {:?} 装入时被已装零件 {} 挡住（扫掠重叠 {:.2} mm）",
                                pid,
                                idir.map(|v| v.round() as i32),
                                qp.id,
                                hi - lo
                            ),
                        )
                        .part(pid)
                        .with("blocker", Json::Str(qp.id.clone())),
                    );
                }
            }
        }
    }
    // 工具可达：工具沿 -direction 从紧固点退刀，不得撞上任何实体件
    let tool_len = 60.0f64;
    let mut tool_blocked = 0usize;
    let mut tool_rows: Vec<Json> = Vec::new();
    for j in &graph.joints {
        if j.tool.is_empty() || j.direction == [0.0, 0.0, 0.0] {
            continue;
        }
        // 起点：有紧固件零件 → 取紧固件沿 -direction 的最外端面中心；否则取最外侧被连接特征中心
        let fast = j
            .parts
            .iter()
            .filter_map(|pid| parts.get(pid.as_str()).copied())
            .find(|p| p.is_fastener());
        let origin = if let Some(fp) = fast {
            let c = fp.center();
            let mut o = c;
            for k in 0..3 {
                if j.direction[k] > 0.5 {
                    o[k] = fp.bmin[k];
                } else if j.direction[k] < -0.5 {
                    o[k] = fp.bmax[k];
                }
            }
            o
        } else {
            // 最外侧特征：沿 -direction 投影最大
            let mut best: Option<([f64; 3], f64)> = None;
            for r in &j.refs {
                if let Some(f) = graph.features.get(r) {
                    let proj = dot(f.world, scale(j.direction, -1.0));
                    if best.map(|(_, p)| proj > p).unwrap_or(true) {
                        best = Some((f.world, proj));
                    }
                }
            }
            best.map(|(p, _)| p).unwrap_or([0.0, 0.0, 0.0])
        };
        let ray_dir = scale(j.direction, -1.0);
        let mut hit: Option<(String, f64)> = None;
        for p in graph.parts.iter().filter(|p| !p.is_fastener()) {
            if let Some(t) = ray_aabb(origin, ray_dir, p.bmin, p.bmax, tool_len) {
                if t > 0.5 && (hit.is_none() || t < hit.as_ref().unwrap().1) {
                    hit = Some((p.id.clone(), t));
                }
            }
        }
        let mut row = Json::obj();
        row.set("joint_id", Json::Str(j.id.clone()));
        row.set("tool", Json::Str(j.tool.clone()));
        row.set("origin_mm", arr3_json(origin));
        row.set("approach", arr3_json(ray_dir));
        match &hit {
            Some((pid, t)) => {
                tool_blocked += 1;
                row.set("blocked", Json::Bool(true));
                row.set("blocker", Json::Str(pid.clone()));
                row.set("distance_mm", Json::Num(rnd(*t)));
                violations.push(
                    Violation::new(
                        "tool_blocked",
                        format!(
                            "joint {} 的工具 {} 沿轴向退刀被 {} 挡住（{:.1} mm 处）",
                            j.id, j.tool, pid, t
                        ),
                    )
                    .joint(&j.id)
                    .part(pid)
                    .with("distance_mm", Json::Num(rnd(*t))),
                );
            }
            None => {
                row.set("blocked", Json::Bool(false));
            }
        }
        tool_rows.push(row);
    }
    blocks.push(CheckBlock {
        id: "tool_access",
        pass: tool_blocked == 0,
        detail: format!("检查 {} 条带工具 joint，轴向被遮挡 {} 处", tool_rows.len(), tool_blocked),
    });
    blocks.push(CheckBlock {
        id: "insertion_clearance",
        pass: blocked_n == 0,
        detail: format!("插入方向扫掠检查：被已装件挡住 {} 处", blocked_n),
    });

    /* 6) 拆卸顺序：装配逆序，且沿出向无遮挡 */
    let mut dis_blocked = 0usize;
    let mut removed: HashSet<String> = HashSet::new();
    for pid in order_ids.iter().rev() {
        let p = graph.part(pid).unwrap();
        if p.is_fastener() || p.fixed {
            removed.insert(pid.clone());
            continue;
        }
        let idir = insert_dir.get(pid).copied().unwrap_or([0.0, 0.0, -1.0]);
        if idir != [0.0, 0.0, 0.0] {
            // 拆卸沿装配反方向（出向 = −idir）退出
            let mut sw_min = p.bmin;
            let mut sw_max = p.bmax;
            for k in 0..3 {
                if idir[k] < 0.0 {
                    sw_max[k] += 200.0 * idir[k].abs();
                } else if idir[k] > 0.0 {
                    sw_min[k] -= 200.0 * idir[k].abs();
                }
            }
            for q in graph.parts.iter() {
                if q.id == p.id || q.is_fastener() || removed.contains(&q.id) {
                    continue;
                }
                let ax = (0..3).find(|&k| idir[k].abs() > 0.5).unwrap_or(2);
                let lo = sw_min[ax].max(q.bmin[ax]);
                let hi = sw_max[ax].min(q.bmax[ax]);
                if hi - lo > 0.01 && bbox_overlap_min_dim(sw_min, sw_max, q) > 0.01 {
                    dis_blocked += 1;
                    violations.push(
                        Violation::new(
                            "disassembly_blocked",
                            format!("零件 {} 沿出向拆卸时被 {} 挡住", p.id, q.id),
                        )
                        .part(&p.id)
                        .with("blocker", Json::Str(q.id.clone())),
                    );
                }
            }
        }
        removed.insert(pid.clone());
    }
    blocks.push(CheckBlock {
        id: "disassembly",
        pass: dis_blocked == 0,
        detail: format!(
            "拆卸逆序（{} 件）被阻挡 {} 处",
            order_ids.len(),
            dis_blocked
        ),
    });

    /* 7) 生成 plan（顺序合法时才生成步骤） */
    let plan = build_plan(graph, &order_ids, &insert_dir);
    let pass = violations.is_empty();
    let mut check = Json::obj();
    check.set("schema", Json::Str(CHECK_SCHEMA.into()));
    check.set("solver", Json::Str(SOLVER.into()));
    check.set("asset", Json::Str(graph.asset.clone()));
    check.set("asset_path", Json::Str(graph.asset.clone()));
    check.set("pass", Json::Bool(pass));
    check.set("parts", Json::Num(n as f64));
    check.set("joints", Json::Num(graph.joints.len() as f64));
    check.set(
        "checks",
        Json::Arr(
            blocks
                .iter()
                .map(|b| {
                    let mut o = Json::obj();
                    o.set("id", Json::Str(b.id.into()));
                    o.set("pass", Json::Bool(b.pass));
                    o.set("detail", Json::Str(b.detail.clone()));
                    o
                })
                .collect(),
        ),
    );
    check.set(
        "violations",
        Json::Arr(violations.iter().map(|v| v.json()).collect()),
    );
    check.set("tolerance_chain", Json::Arr(tol_details));
    check.set("tool_access", Json::Arr(tool_rows));
    let codes: Vec<String> = {
        let mut c: Vec<String> = violations.iter().map(|v| v.code.to_string()).collect();
        c.sort();
        c.dedup();
        c
    };
    check.set(
        "conclusion",
        Json::Str(if pass {
            format!(
                "装配性通过：{} 件连通无浮动、无未声明干涉、公差链合格、装配顺序 {} 步合法、工具可达、拆卸可行",
                n,
                order_ids.len()
            )
        } else {
            format!("装配性失败：{} 条违规（{}）", violations.len(), codes.join(" / "))
        }),
    );

    Eval { pass, check, plan, violations }
}

fn dir_text(v: [f64; 3]) -> String {
    let name = |x: f64, p: &str, n: &str| {
        if x > 0.5 {
            p.to_string()
        } else if x < -0.5 {
            n.to_string()
        } else {
            String::new()
        }
    };
    let parts: Vec<String> = [
        name(v[0], "+X", "-X"),
        name(v[1], "+Y", "-Y"),
        name(v[2], "+Z", "-Z"),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect();
    if parts.is_empty() {
        "—".into()
    } else {
        parts.join(" ")
    }
}

fn steps_json(steps: &[Json]) -> Json {
    Json::Arr(steps.to_vec())
}

fn build_plan(graph: &Graph, order: &[String], insert_dir: &HashMap<String, [f64; 3]>) -> Json {
    let parts: HashMap<&str, &Part> = graph.parts.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut assembly: Vec<Json> = Vec::new();
    let mut step_no = 0i32;
    let mut placed: HashSet<String> = HashSet::new();
    let mut emitted_joints: HashSet<String> = HashSet::new();

    let joint_step_json = |j: &Joint, step_no: i32| -> Json {
        let mut o = Json::obj();
        o.set("step", Json::Num(step_no as f64));
        o.set("action", Json::Str("install_joint".into()));
        o.set("joint_id", Json::Str(j.id.clone()));
        o.set("joint_type", Json::Str(j.jtype.clone()));
        o.set("tool", Json::Str(j.tool.clone()));
        o.set("direction", arr3_json(j.direction));
        o.set("direction_text", Json::Str(dir_text(j.direction)));
        if j.torque_nm > 0.0 {
            o.set("torque_nm", Json::Num(rnd(j.torque_nm)));
        }
        if j.preload_n > 0.0 {
            o.set("preload_n", Json::Num(rnd(j.preload_n)));
        }
        if j.interference_mm > 0.0 {
            o.set("interference_mm", Json::Num(rnd(j.interference_mm)));
        }
        o.set(
            "feature_ids",
            Json::Arr(j.refs.iter().map(|r| Json::Str(r.clone())).collect()),
        );
        let mut criteria: Vec<Json> = Vec::new();
        let mut fails: Vec<Json> = Vec::new();
        match j.jtype.as_str() {
            "screw" => {
                criteria.push(Json::Str(format!(
                    "用 {} 沿 {} 拧入，扭矩扳手读数 {:.2} N·m ±10%（预紧力约 {:.0} N）",
                    if j.tool.is_empty() { "螺丝刀" } else { &j.tool },
                    dir_text(j.direction),
                    j.torque_nm,
                    j.preload_n
                )));
                criteria.push(Json::Str(
                    "螺钉头与沉孔/压紧面贴合，目视无歪斜；用扭矩扳手复拧 10% 扭矩不复转（划防松线）".into(),
                ));
                fails.push(Json::Str(
                    "滑牙→换大一级自攻螺钉或加螺套后复检扭矩；扭矩不足→检查底孔/加长啮合".into(),
                ));
                fails.push(Json::Str("螺钉歪斜/浮高→退回 2 圈重新对中，必要时铰孔修正".into()));
            }
            "pin" => {
                criteria.push(Json::Str(format!(
                    "销沿 {} 压入到位，销端面与基准面齐平（深度尺偏差 ≤ 0.5 mm）",
                    dir_text(j.direction)
                )));
                criteria.push(Json::Str(
                    "压装后手扳无间隙（0.05 mm 塞尺不入）、无转动；压装过程无铜屑/拉伤".into(),
                ));
                fails.push(Json::Str(
                    "压入力过大/拉伤→铰孔至 H7 或选小一档 p6 销；压入松动→换 p6 销并复测孔径".into(),
                ));
            }
            "press_fit" | "interference" => {
                criteria.push(Json::Str(format!(
                    "过盈配合面清洁后沿 {} 压装，压装力峰值在核算区间内，到位后无轴向窜动",
                    dir_text(j.direction)
                )));
                fails.push(Json::Str("压装力异常/拉伤→复测孔径与轴径，修配后重压".into()));
            }
            "snap" => {
                criteria.push(Json::Str("卡扣完全扣入卡扣座：听/感锁止复位，拉拔 20 N 不脱扣".into()));
                fails.push(Json::Str("卡扣未锁止→检查卡舌变形/槽宽，修整后重扣".into()));
            }
            "dovetail" | "mortise" => {
                criteria.push(Json::Str("榫头完全滑入榫槽，端面齐平（深度尺 ≤ 0.2 mm），手推无旷量".into()));
                fails.push(Json::Str("卡滞→检查榫槽宽度与毛刺，修锉后重装".into()));
            }
            _ => {
                criteria.push(Json::Str(format!(
                    "按 joint {} 装配到位，连接面贴合（0.05 mm 塞尺不入）",
                    j.id
                )));
                fails.push(Json::Str("不合位→复检孔位/同轴度后重新装配".into()));
            }
        }
        o.set("criteria", Json::Arr(criteria));
        o.set("failure_handling", Json::Arr(fails));
        o
    };

    for pid in order {
        let p = parts.get(pid.as_str()).unwrap();
        if p.is_fastener() {
            // 紧固件零件：找到它的 joint，生成 install_joint 步骤
            if let Some(j) = graph
                .joints
                .iter()
                .find(|j| j.parts.iter().any(|x| x == pid))
            {
                if emitted_joints.insert(j.id.clone()) {
                    step_no += 1;
                    let mut sj = joint_step_json(j, step_no);
                    sj.set("part_id", Json::Str(p.id.clone()));
                    sj.set("part_name", Json::Str(p.name.clone()));
                    sj.set(
                        "depends_on",
                        Json::Arr(
                            j.parts
                                .iter()
                                .filter(|x| *x != pid)
                                .map(|x| Json::Str(x.clone()))
                                .collect(),
                        ),
                    );
                    assembly.push(sj);
                }
            }
            placed.insert(pid.clone());
            continue;
        }
        // 非紧固件：place_part 步骤
        step_no += 1;
        let mating = graph.joints.iter().find(|j| {
            j.parts.iter().any(|x| x == pid)
                && j.parts.iter().any(|x| placed.contains(x.as_str()))
        });
        let idir = insert_dir.get(pid).copied().unwrap_or([0.0, 0.0, 0.0]);
        let mut o = Json::obj();
        o.set("step", Json::Num(step_no as f64));
        o.set("action", Json::Str("place_part".into()));
        o.set("part_id", Json::Str(p.id.clone()));
        o.set("part_name", Json::Str(p.name.clone()));
        if let Some(j) = mating {
            o.set("joint_id", Json::Str(j.id.clone()));
            o.set("joint_type", Json::Str(j.jtype.clone()));
        }
        o.set("direction", arr3_json(idir));
        o.set("direction_text", Json::Str(dir_text(idir)));
        let mut criteria: Vec<Json> = Vec::new();
        if let Some(j) = mating {
            let tol = j.raw.get("tolerance");
            let coax = tol.map(|t| gn(t, "coaxiality_mm", 0.05)).unwrap_or(0.05);
            criteria.push(Json::Str(format!(
                "沿 {} 落位，{} 基准面与配合面贴合，0.05 mm 塞尺不入",
                dir_text(idir),
                p.name
            )));
            if !j.refs.is_empty() {
                criteria.push(Json::Str(format!(
                    "孔位对齐 joint {} 的特征（{}），同轴度 ≤ {:.2} mm（目视+定位销可自由落入）",
                    j.id,
                    j.refs.join(" / "),
                    coax
                )));
            }
        } else {
            criteria.push(Json::Str(format!(
                "将 {} 放置到基准位置，与基准面贴合（0.05 mm 塞尺不入）",
                p.name
            )));
        }
        o.set("criteria", Json::Arr(criteria.clone()));
        o.set(
            "failure_handling",
            Json::Arr(vec![Json::Str(
                "落位不正/卡滞→检查配合面毛刺与孔位，修整后重新落位".into(),
            )]),
        );
        assembly.push(o);
        placed.insert(pid.clone());

        // 零件放完：把「没有独立紧固件零件、所有零件已就位」的 joint 立即安装
        for j in &graph.joints {
            if emitted_joints.contains(&j.id) {
                continue;
            }
            let has_fastener = j
                .parts
                .iter()
                .any(|x| parts.get(x.as_str()).map_or(false, |p| p.is_fastener()));
            if has_fastener {
                continue;
            }
            if j.parts.iter().all(|x| placed.contains(x.as_str())) {
                emitted_joints.insert(j.id.clone());
                step_no += 1;
                assembly.push(joint_step_json(j, step_no));
            }
        }
    }
    // 收尾：仍未发出的 joint（理论上不应有；固定连接等）
    for j in &graph.joints {
        if emitted_joints.contains(&j.id) {
            continue;
        }
        // 有紧固件却没在 order 里的情况按最后安装
        step_no += 1;
        assembly.push(joint_step_json(j, step_no));
        emitted_joints.insert(j.id.clone());
    }

    // 拆卸 = 装配逆序
    let mut disassembly: Vec<Json> = Vec::new();
    for (idx, st) in assembly.iter().rev().enumerate() {
        let action = st.get("action").and_then(|x| x.as_str()).unwrap_or("");
        let mut o = Json::obj();
        o.set("step", Json::Num((idx + 1) as f64));
        if action == "install_joint" {
            o.set("action", Json::Str("remove_joint".into()));
            if let Some(v) = st.get("joint_id") {
                o.set("joint_id", v.clone());
            }
            if let Some(v) = st.get("joint_type") {
                o.set("joint_type", v.clone());
            }
            if let Some(v) = st.get("part_id") {
                o.set("part_id", v.clone());
            }
            if let Some(v) = st.get("tool") {
                o.set("tool", v.clone());
            }
            let jtype = st.get("joint_type").and_then(|x| x.as_str()).unwrap_or("");
            let torque = st.get("torque_nm").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let (crit, fail) = match jtype {
                "screw" => (
                    format!(
                        "用 {} 松开（松脱扭矩 {:.2} N·m），螺钉可自由旋出 ≥ 3 圈并取下",
                        st.get("tool").and_then(|x| x.as_str()).unwrap_or("螺丝刀"),
                        torque
                    ),
                    "锈死→渗透油/加热后松开，勿强行拧断；滑牙→钻除螺钉头后取残牙",
                ),
                "pin" => (
                    "用顶针/压机沿出向顶出销钉，销钉完整取出；孔口无拉伤（0.05 mm 塞尺检查无毛刺）"
                        .to_string(),
                    "销锈死→喷渗透油或加热壳体；拉伤→铰孔后换新销",
                ),
                _ => (
                    "解除该连接（松开/退出），零件可自由分离（0.05 mm 塞尺可插入配合面）".to_string(),
                    "卡死→检查变形与毛刺，修整后再拆",
                ),
            };
            o.set("criteria", Json::Arr(vec![Json::Str(crit)]));
            o.set("failure_handling", Json::Arr(vec![Json::Str(fail.into())]));
        } else {
            o.set("action", Json::Str("remove_part".into()));
            if let Some(v) = st.get("part_id") {
                o.set("part_id", v.clone());
            }
            if let Some(v) = st.get("part_name") {
                o.set("part_name", v.clone());
            }
            o.set(
                "criteria",
                Json::Arr(vec![Json::Str(
                    "沿装配反方向取出零件；取出后关键尺寸复测偏差 ≤ 0.1 mm，目视无变形/干涉卡滞".into(),
                )]),
            );
            o.set(
                "failure_handling",
                Json::Arr(vec![Json::Str("卡滞→检查是否漏拆连接件或存在过盈，先解除再取".into())]),
            );
        }
        disassembly.push(o);
    }

    // 爆炸图顺序数据：沿安装方向的反向逐级偏移
    let spacing = 25.0f64;
    let mut exploded: Vec<Json> = Vec::new();
    for (i, pid) in order.iter().enumerate() {
        let p = parts.get(pid.as_str()).unwrap();
        let idir = insert_dir.get(pid).copied().unwrap_or([0.0, 0.0, -1.0]);
        let off = if p.fixed || p.is_fastener() {
            if p.is_fastener() {
                // 紧固件：沿工具方向（-direction）弹出
                let j = graph.joints.iter().find(|j| j.parts.iter().any(|x| x == pid));
                j.map(|j| scale(j.direction, -1.0).map(|v| v * spacing * 1.5))
                    .unwrap_or([0.0, 0.0, 0.0])
            } else {
                [0.0, 0.0, 0.0]
            }
        } else {
            scale(idir, -1.0).map(|v| v * spacing * (i as f64 + 1.0).min(4.0))
        };
        let mut o = Json::obj();
        o.set("order", Json::Num((i + 1) as f64));
        o.set("part_id", Json::Str(p.id.clone()));
        o.set("part_name", Json::Str(p.name.clone()));
        o.set("offset_mm", arr3_json(off));
        exploded.push(o);
    }

    let mut plan = Json::obj();
    plan.set("schema", Json::Str(PLAN_SCHEMA.into()));
    plan.set("solver", Json::Str(SOLVER.into()));
    plan.set("asset", Json::Str(graph.asset.clone()));
    plan.set("units", Json::Str("mm".into()));
    plan.set("step_count", Json::Num(assembly.len() as f64));
    plan.set("assembly", steps_json(&assembly));
    plan.set("disassembly", steps_json(&disassembly));
    plan.set("exploded_order", Json::Arr(exploded));
    plan.set(
        "note",
        Json::Str("装配顺序由拓扑排序给出（堆叠 z→y→x、紧固件晚于被连接件）；拆卸为其严格逆序；D 包教学直接引用本文件".into()),
    );
    plan
}

/* ------------------------------ 文件入口 ------------------------------ */

fn load_graph_file(path: &Path) -> Result<Json, ToolError> {
    let txt = fs::read_to_string(path)
        .map_err(|e| lab::err("io", format!("读装配图失败 {}: {}", path.display(), e)))?;
    json::parse(txt.trim_start_matches('\u{feff}')).map_err(|e| lab::err("json", e))
}

pub fn evaluate_json_file(path: &Path) -> Result<Eval, ToolError> {
    let j = load_graph_file(path)?;
    let g = parse_graph(&j)?;
    Ok(evaluate(&g))
}

/// `assembly.check`：读资产目录下装配图，跑装配性门禁，写 check + plan。
pub fn check_tool(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| lab::err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let dir = lab::asset_dir(root, &asset)?;
    let adir = dir.join("assembly");
    let graph_path = if let Some(g) = lab::arg(args, "graph") {
        let p = Path::new(g);
        if p.is_absolute() {
            p.to_path_buf()
        } else if dir.join(g).is_file() {
            dir.join(g)
        } else {
            p.to_path_buf()
        }
    } else if adir.join("graph.json").is_file() {
        adir.join("graph.json")
    } else if dir.join("model.graph.json").is_file() {
        dir.join("model.graph.json")
    } else {
        return Err(lab::err(
            "missing",
            "没有 assembly/graph.json 或 model.graph.json：先运行 PC-13 assembly_features.py build 生成装配图",
        ));
    };
    let mut ev = evaluate_json_file(&graph_path)?;
    ev.check.set("asset", Json::Str(asset.clone()));
    ev.plan.set("asset", Json::Str(asset.clone()));
    let _ = fs::create_dir_all(&adir);
    let _ = fs::write(adir.join("assembly.check.json"), ev.check.to_pretty());
    let _ = fs::write(adir.join("assembly.plan.json"), ev.plan.to_pretty());
    ev.check.set(
        "file",
        Json::Str(format!("deliverables/{}/assembly/assembly.check.json", asset)),
    );
    ev.check.set(
        "plan_file",
        Json::Str(format!("deliverables/{}/assembly/assembly.plan.json", asset)),
    );
    ev.check.set("plan_step_count", Json::Num(ev.plan.get("step_count").and_then(|x| x.as_f64()).unwrap_or(0.0)));
    Ok(ev.check)
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;

    fn two_plates_json(move_top_dz: f64, drop_joint: Option<&str>, blocker: bool) -> Json {
        // 与 Python 侧 two_plates_spec 同构：2 板 + 4 螺钉 + 2 销
        let mut parts = vec![
            json::parse(r#"{"part_id":"plate_bottom","name":"底板","kind":"plate","fixed":true,"placement_mm":[0,0,0],"bbox_local_mm":{"min":[0,0,0],"max":[100,60,4]},"features":["F-bot-hole-1","F-bot-hole-2","F-bot-hole-3","F-bot-hole-4","F-bot-pin-1","F-bot-pin-2"]}"#).unwrap(),
            {
                let z = 4.0 + move_top_dz;
                json::parse(&format!(r#"{{"part_id":"plate_top","name":"上板","kind":"plate","placement_mm":[0,0,{}],"bbox_local_mm":{{"min":[0,0,0],"max":[100,60,4]}},"features":["F-top-hole-1","F-top-hole-2","F-top-hole-3","F-top-hole-4","F-top-pin-1","F-top-pin-2"]}}"#, z)).unwrap()
            },
        ];
        let mut joints = Vec::new();
        let mut feats = Vec::new();
        let screw_xy = [(12.0, 12.0), (88.0, 12.0), (12.0, 48.0), (88.0, 48.0)];
        for (i, (x, y)) in screw_xy.iter().enumerate() {
            let n = i + 1;
            parts.push(json::parse(&format!(
                r#"{{"part_id":"screw_{}","name":"M3×12 螺钉 {}","kind":"fastener","placement_mm":[{},{} ,-2],"bbox_local_mm":{{"min":[0,0,0],"max":[3,3,12]}},"features":["F-screw-shaft-{}"]}}"#,
                n, n, x - 1.5, y - 1.5, n
            )).unwrap());
            joints.push(json::parse(&format!(
                r#"{{"joint_id":"J{}","type":"screw","parts":["plate_bottom","plate_top","screw_{}"],"feature_refs":["F-bot-hole-{}","F-top-hole-{}"],"thread":"M3","screw_d_mm":3.0,"tool":"hex_key_2.5","torque_nm":1.2,"preload_n":1800,"direction":[0,0,1],"tolerance":{{"coaxiality_mm":0.05}}}}"#,
                n, n, n, n
            )).unwrap());
            feats.push(format!(r#"{{"feature_id":"F-bot-hole-{}","part":"plate_bottom","type":"through_hole","center_mm":[{},{},2],"d_mm":3.4,"z0_mm":0,"z1_mm":4}}"#, n, x, y));
            feats.push(format!(r#"{{"feature_id":"F-top-hole-{}","part":"plate_top","type":"through_hole","center_mm":[{},{},2],"d_mm":3.4,"z0_mm":0,"z1_mm":4}}"#, n, x, y));
        }
        let pin_xy = [(36.0, 30.0), (64.0, 30.0)];
        for (i, (x, y)) in pin_xy.iter().enumerate() {
            let n = i + 1;
            parts.push(json::parse(&format!(
                r#"{{"part_id":"pin_{}","name":"定位销 {}","kind":"pin","placement_mm":[{},{} ,-2],"bbox_local_mm":{{"min":[0,0,0],"max":[3,3,14]}},"features":["F-pin-shaft-{}"]}}"#,
                n, n, x - 1.5, y - 1.5, n
            )).unwrap());
            if drop_joint != Some(if n == 1 { "J5" } else { "J6" }) {
                joints.push(json::parse(&format!(
                    r#"{{"joint_id":"J{}","type":"pin","parts":["plate_bottom","plate_top","pin_{}"],"feature_refs":["F-bot-pin-{}","F-top-pin-{}"],"pin_d_mm":3.0,"tool":"press_fixture","direction":[0,0,1],"tolerance":{{"min_interference_mm":0.0,"max_interference_mm":0.05,"coaxiality_mm":0.05}}}}"#,
                    4 + n, n, n, n
                )).unwrap());
            }
            let fit = r#"{"hole_min_mm":3.0,"hole_max_mm":3.01,"shaft_min_mm":3.012,"shaft_max_mm":3.018}"#;
            feats.push(format!(r#"{{"feature_id":"F-bot-pin-{}","part":"plate_bottom","type":"pin_hole","center_mm":[{},{},2],"d_mm":3.0,"tolerance":{}}}"#, n, x, y, fit));
            feats.push(format!(r#"{{"feature_id":"F-top-pin-{}","part":"plate_top","type":"pin_hole","center_mm":[{},{},2],"d_mm":3.0,"tolerance":{}}}"#, n, x, y, fit));
        }
        if blocker {
            parts.push(json::parse(r#"{"part_id":"blocker","name":"遮挡板","kind":"plate","fixed":true,"placement_mm":[0,0,10],"bbox_local_mm":{"min":[0,0,0],"max":[100,60,3]},"features":[]}"#).unwrap());
        }
        let mut g = Json::obj();
        g.set("asset", Json::Str("two-plates".into()));
        g.set("parts", Json::Arr(parts));
        g.set("joints", Json::Arr(joints));
        g.set(
            "features",
            Json::Arr(feats.iter().map(|s| json::parse(s).unwrap()).collect()),
        );
        g
    }

    #[test]
    fn two_plates_4_screws_2_pins_pass_with_legal_order() {
        let j = two_plates_json(0.0, None, false);
        let g = parse_graph(&j).unwrap();
        let ev = evaluate(&g);
        assert!(ev.pass, "应通过：{:?}", ev.violations.iter().map(|v| v.code).collect::<Vec<_>>());
        let order: Vec<String> = (0..g.parts.len())
            .map(|_| String::new())
            .collect();
        let _ = order;
        // 合法顺序：底板在上板前，板在紧固件前
        let steps = ev.plan.get("assembly").and_then(|x| x.as_arr()).unwrap();
        let pos_of = |pid: &str| -> usize {
            steps
                .iter()
                .position(|s| {
                    s.get("part_id").and_then(|x| x.as_str()) == Some(pid)
                        || s.get("depends_on")
                            .and_then(|d| d.as_arr())
                            .map_or(false, |a| a.iter().any(|x| x.as_str() == Some(pid)))
                })
                .unwrap_or(999)
        };
        assert!(pos_of("plate_bottom") < pos_of("plate_top"));
        // 8 件：底板/上板 2 步 + 4 螺钉 + 2 销 = 8 步
        assert_eq!(steps.len(), 8);
        assert_eq!(ev.plan.get("disassembly").and_then(|x| x.as_arr()).unwrap().len(), 8);
    }

    #[test]
    fn interference_fails() {
        let j = two_plates_json(-1.0, None, false); // 上板下沉 1 mm → 与底板重叠
        let g = parse_graph(&j).unwrap();
        let ev = evaluate(&g);
        assert!(!ev.pass);
        assert!(ev.violations.iter().any(|v| v.code == "interference"));
    }

    #[test]
    fn missing_connection_marks_floating_part() {
        let j = two_plates_json(0.0, Some("J6"), false); // 去掉 2 号销的连接
        let g = parse_graph(&j).unwrap();
        let ev = evaluate(&g);
        assert!(!ev.pass);
        let v = ev.violations.iter().find(|v| v.code == "floating_part").expect("应有浮动件违规");
        assert_eq!(v.part_id.as_deref(), Some("pin_2"));
    }

    #[test]
    fn tool_blocked_detected() {
        let j = two_plates_json(0.0, None, false);
        // 螺钉从下往上装（tool 退刀向 -Z），在下方加一块遮挡板
        let mut g = parse_graph(&j).unwrap();
        g.parts.push(Part {
            id: "blocker".into(),
            name: "遮挡板".into(),
            kind: "plate".into(),
            fixed: true,
            placement: [0.0, 0.0, -20.0],
            bmin: [0.0, 0.0, -20.0],
            bmax: [100.0, 60.0, -17.0],
            features: vec![],
        });
        // 连上遮挡板避免浮动件干扰断言
        g.joints.push(Joint {
            id: "J99".into(),
            jtype: "fixed".into(),
            parts: vec!["plate_bottom".into(), "blocker".into()],
            refs: vec![],
            tool: "".into(),
            direction: [0.0, 0.0, 1.0],
            axis: [0.0, 0.0, 1.0],
            torque_nm: 0.0,
            preload_n: 0.0,
            interference_mm: 0.0,
            declared_interference: false,
            coaxiality_mm: 0.05,
            thread: "".into(),
            screw_d_mm: 0.0,
            pin_d_mm: 0.0,
            raw: Json::obj(),
        });
        let ev = evaluate(&g);
        assert!(ev.violations.iter().any(|v| v.code == "tool_blocked"), "应报工具被遮挡");
    }

    #[test]
    fn disassembly_is_reverse_of_assembly() {
        let j = two_plates_json(0.0, None, false);
        let g = parse_graph(&j).unwrap();
        let ev = evaluate(&g);
        let asm = ev.plan.get("assembly").and_then(|x| x.as_arr()).unwrap();
        let dis = ev.plan.get("disassembly").and_then(|x| x.as_arr()).unwrap();
        assert_eq!(asm.len(), dis.len());
        let map = |a: &str| match a {
            "install_joint" => "remove_joint",
            "place_part" => "remove_part",
            _ => "",
        };
        for (i, st) in asm.iter().enumerate() {
            let rev = &dis[dis.len() - 1 - i];
            assert_eq!(
                st.get("action").and_then(|x| x.as_str()).map(map),
                rev.get("action").and_then(|x| x.as_str())
            );
            assert_eq!(
                st.get("part_id").and_then(|x| x.as_str()),
                rev.get("part_id").and_then(|x| x.as_str())
            );
            if st.get("action").and_then(|x| x.as_str()) == Some("install_joint") {
                assert_eq!(
                    st.get("joint_id").and_then(|x| x.as_str()),
                    rev.get("joint_id").and_then(|x| x.as_str())
                );
            }
        }
    }
}
