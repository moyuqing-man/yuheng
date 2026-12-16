//! 结果标注（annotate）：把有限元的应力场折算回部位，生成热点与改法。
//!
//! 分工：fea 只算「网格单元上的应力」，不知道哪个单元属于哪个零件；
//! 这里靠 asset.json 的部位包围盒把单元归属回部位，于是「影响」才能挂到模型上：
//! 每个部位一个危险度、一句改法、一个建议壁厚。
//!
//! ```text
//! deliverables/<name>/analysis/hotspots.json   部位级热点（前端 3D 视口直接读）
//! ```

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::lab;

pub const SOLVER: &str = "yuheng.annotate/1";

fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10000.0).round() / 10000.0
}

fn read_json_opt(p: &Path) -> Option<Json> {
    let txt = fs::read_to_string(p).ok()?;
    json::parse(txt.trim_start_matches('\u{feff}')).ok()
}

#[allow(dead_code)]
fn arr3_json(v: [f64; 3]) -> Json {
    Json::Arr(vec![Json::Num(rnd(v[0])), Json::Num(rnd(v[1])), Json::Num(rnd(v[2]))])
}

/// PC-16：从 `lab/part_fea.json`（逐零件真实几何子模型）生成按 Part id 映射的热点与云图。
fn annotate_from_part_fea(
    root: &Path,
    asset: &str,
    dir: &Path,
    pf: &Json,
    safety_req: f64,
) -> Result<Json, ToolError> {
    let req = pf
        .get("required_safety")
        .and_then(|x| x.as_f64())
        .unwrap_or(safety_req);
    let mut spots: Vec<Json> = Vec::new();
    let mut parts_out: Vec<Json> = Vec::new();
    let mut total = 0usize;
    if let Some(parts) = pf.get("parts").and_then(|x| x.as_arr()) {
        total = parts.len();
        for p in parts {
            let pid = p.get("part_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let label = p.get("label").and_then(|x| x.as_str()).unwrap_or(&pid).to_string();
            let sigma = p.get("max_stress_mpa").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let sf = p.get("safety_factor").and_then(|x| x.as_f64()).unwrap_or(999.0);
            let danger = p.get("danger").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let color = p.get("color").and_then(|x| x.as_str()).unwrap_or("green").to_string();
            let action = p.get("action").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let mut o = Json::obj();
            o.set("part_id", Json::Str(pid.clone()));
            o.set("label", Json::Str(label));
            o.set("max_stress_mpa", Json::Num(rnd(sigma)));
            o.set("safety_factor", Json::Num(rnd(sf)));
            o.set("required_safety", Json::Num(rnd(req)));
            o.set("danger", Json::Num(rnd(danger)));
            o.set("color", Json::Str(color));
            o.set("action", Json::Str(action));
            o.set("source", Json::Str("per_part_fea".into()));
            o.set("truth_level", Json::Str("per_part_fea".into()));
            o.set("final_criterion", Json::Bool(true));
            for key in ["geometry_source", "material", "pass", "hotspot_mm", "grid", "loads", "assumptions"] {
                if let Some(v) = p.get(key) {
                    o.set(key, v.clone());
                }
            }
            // 云图数据给验证台直接画零件云图
            if let Some(cl) = p.get("cloud") {
                o.set("cloud", cl.clone());
            }
            spots.push(o.clone());
            parts_out.push(o);
        }
    }
    spots.sort_by(|a, b| {
        let x = b.get("danger").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let y = a.get("danger").and_then(|v| v.as_f64()).unwrap_or(0.0);
        x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
    });
    let flagged = spots
        .iter()
        .filter(|s| s.get("danger").and_then(|v| v.as_f64()).unwrap_or(0.0) >= 0.7)
        .count();
    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng.hotspots@1".into()));
    out.set("asset", Json::Str(asset.to_string()));
    out.set("solver", Json::Str(SOLVER.into()));
    out.set("source", Json::Str("per_part_fea".into()));
    out.set("final_criterion", Json::Bool(true));
    out.set("parts_mapped", Json::Num(spots.len() as f64));
    out.set("parts_total", Json::Num(total as f64));
    out.set("flagged", Json::Num(flagged as f64));
    out.set("hotspots", Json::Arr(spots));
    out.set("parts", Json::Arr(parts_out));
    out.set(
        "note",
        Json::Str("按 Part id 映射（PC-16 子模型回代）：每件用真实几何局部 Hex8 FEA 结果，危险度=(要求SF×σ)/强度；整机等效体仅概念初筛，不作最终判据".into()),
    );
    let adir = dir.join("analysis");
    let _ = fs::create_dir_all(&adir);
    let _ = fs::write(adir.join("hotspots.json"), out.to_pretty());
    out.set(
        "file",
        Json::Str(format!("deliverables/{}/analysis/hotspots.json", asset)),
    );
    let _ = root;
    Ok(out)
}

/// `assembly.view`（PC-16）：验证台只读视图——零件云图/SF + 接头反力/预紧 + 装配 check/plan。
pub fn view(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| lab::err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let dir = lab::asset_dir(root, &asset)?;
    let pf = read_json_opt(&dir.join("lab").join("part_fea.json"));
    let asm = read_json_opt(&dir.join("lab").join("assembly.json"));
    let hot = read_json_opt(&dir.join("analysis").join("hotspots.json"));
    let check = read_json_opt(&dir.join("assembly").join("assembly.check.json"));
    let plan = read_json_opt(&dir.join("assembly").join("assembly.plan.json"));

    let mut parts_out: Vec<Json> = Vec::new();
    if let Some(pf) = &pf {
        if let Some(parts) = pf.get("parts").and_then(|x| x.as_arr()) {
            for p in parts {
                let mut o = Json::obj();
                for key in [
                    "part_id", "label", "material", "geometry_source", "truth_level",
                    "fixed_face", "loads", "grid", "max_stress_mpa", "max_defl_mm",
                    "strength_mpa", "safety_factor", "required_safety", "danger", "color",
                    "action", "hotspot_mm", "pass", "assumptions", "cloud",
                ] {
                    if let Some(v) = p.get(key) {
                        o.set(key, v.clone());
                    }
                }
                let pid = p.get("part_id").and_then(|x| x.as_str()).unwrap_or("");
                o.set("part_id", Json::Str(pid.to_string()));
                parts_out.push(o);
            }
        }
    } else if let Some(h) = &hot {
        // 只有整机初筛热点时也返回（并标明 truth_level）
        if let Some(list) = h.get("hotspots").and_then(|x| x.as_arr()) {
            for hp in list {
                let mut o = hp.clone();
                o.set("truth_level", Json::Str("concept_screening".into()));
                parts_out.push(o);
            }
        }
    }

    let mut joints_out: Vec<Json> = Vec::new();
    if let Some(a) = &asm {
        if let Some(js) = a.get("joints").and_then(|x| x.as_arr()) {
            for j in js {
                let mut o = Json::obj();
                for key in [
                    "joint_id", "type", "parts", "reaction_n", "reaction_vector_n", "preload_n",
                    "normal_clamp_n", "shear_n", "contact_pressure_mpa", "contact_area_mm2",
                    "slip_margin", "friction_capacity_n", "thermal_mismatch_mm", "interference_mm",
                    "bolt_stress_mpa", "bolt_allowable_mpa", "bolt_utilization", "separation",
                    "relative_deflection_mm",
                ] {
                    if let Some(v) = j.get(key) {
                        o.set(key, v.clone());
                    }
                }
                joints_out.push(o);
            }
        }
    }

    let mut out = Json::obj();
    out.set("asset", Json::Str(asset.clone()));
    out.set("has_part_fea", Json::Bool(pf.is_some()));
    out.set("has_assembly", Json::Bool(asm.is_some()));
    out.set("has_check", Json::Bool(check.is_some()));
    out.set("has_plan", Json::Bool(plan.is_some()));
    if let Some(p) = &pf {
        out.set("pass", p.get("pass").cloned().unwrap_or(Json::Null));
        out.set("conclusion", p.get("conclusion").cloned().unwrap_or(Json::Null));
        out.set("required_safety", p.get("required_safety").cloned().unwrap_or(Json::Num(1.6)));
        out.set("whole_machine_note", p.get("whole_machine_note").cloned().unwrap_or(Json::Null));
    }
    out.set("parts", Json::Arr(parts_out));
    out.set("joints", Json::Arr(joints_out));
    if let Some(c) = &check {
        let mut cc = Json::obj();
        for key in ["pass", "conclusion", "checks", "violations", "plan_step_count"] {
            if let Some(v) = c.get(key) {
                cc.set(key, v.clone());
            }
        }
        out.set("check", cc);
    } else {
        out.set("check", Json::Null);
    }
    if let Some(p) = &plan {
        let mut pp = Json::obj();
        for key in ["schema", "step_count", "assembly", "disassembly", "exploded_order"] {
            if let Some(v) = p.get(key) {
                pp.set(key, v.clone());
            }
        }
        out.set("plan", pp);
    } else {
        out.set("plan", Json::Null);
    }
    if let Some(h) = &hot {
        let mut ho = Json::obj();
        for key in ["source", "final_criterion", "parts_mapped", "parts_total", "flagged", "note"] {
            if let Some(v) = h.get(key) {
                ho.set(key, v.clone());
            }
        }
        out.set("hotspots_meta", ho);
    }
    out.set(
        "note",
        Json::Str("只读视图：零件云图/SF 来自 lab/part_fea.json（逐件真实几何子模型），接头反力/预紧来自 lab/assembly.json；整机等效体（lab/fea.json）仅为概念初筛".into()),
    );
    Ok(out)
}

struct Box3 {
    min: [f64; 3],
    max: [f64; 3],
}

fn bbox_of(p: &Json) -> Option<Box3> {
    let ms = p.get("mesh_stats")?;
    let a = ms.get("bounds_min")?.as_arr()?;
    let b = ms.get("bounds_max")?.as_arr()?;
    let g = |v: &[Json], i: usize| v.get(i).and_then(|x| x.as_f64());
    Some(Box3 {
        min: [g(a, 0)?, g(a, 1)?, g(a, 2)?],
        max: [g(b, 0)?, g(b, 1)?, g(b, 2)?],
    })
}

/// `asset.annotate`：把 lab/fea.json 的应力云图折算到部位上。
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| lab::err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let dir = lab::asset_dir(root, &asset)?;
    let meta = lab::read_asset(root, &asset).unwrap_or_else(|_| Json::obj());
    let scale = lab::num_arg(args, "scale", 0.1).max(1e-6);
    let material = lab::arg(args, "material").unwrap_or("aluminum6061");
    let strength = lab::find_mat(material).map(|m| m.strength_mpa).unwrap_or(200.0);
    let safety_req = lab::num_arg(args, "safety", 1.6).max(1.0);

    // PC-16：有逐零件子模型结果时，优先按 Part id 映射（真实几何 FEA）
    if let Some(pf) = read_json_opt(&dir.join("lab").join("part_fea.json")) {
        return annotate_from_part_fea(root, &asset, &dir, &pf, safety_req);
    }

    let fea_txt = fs::read_to_string(dir.join("lab").join("fea.json"))
        .map_err(|_| lab::err("missing", "还没有 lab/fea.json，先跑 lab.fea 或 lab.experiment"))?;
    let fea = json::parse(fea_txt.trim_start_matches('\u{feff}')).map_err(|e| lab::err("json", e))?;

    let cloud = fea
        .get("cloud")
        .ok_or_else(|| lab::err("bad", "fea.json 里没有 cloud（云图数据）"))?;
    let nx = cloud.get("nx").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
    let ny = cloud.get("ny").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
    let nz = cloud.get("nz").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
    let vm: Vec<f64> = cloud
        .get("vm_mpa")
        .and_then(|x| x.as_arr())
        .map(|a| a.iter().filter_map(|v| v.as_f64()).collect())
        .unwrap_or_default();
    if nx == 0 || ny == 0 || nz == 0 || vm.len() < nx * ny * nz {
        return Err(lab::err("bad", "云图维度与数据不一致"));
    }

    // 物理尺寸：优先用 fea.json 的网格信息，退化为资产包围盒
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
        .unwrap_or([1.0, 1.0, 1.0]);
    let bmin = meta
        .get("stats")
        .and_then(|s| s.get("bounds_min"))
        .and_then(|s| s.as_arr())
        .map(|a| {
            [
                a.first().and_then(|x| x.as_f64()).unwrap_or(0.0),
                a.get(1).and_then(|x| x.as_f64()).unwrap_or(0.0),
                a.get(2).and_then(|x| x.as_f64()).unwrap_or(0.0),
            ]
        })
        .unwrap_or([0.0, 0.0, 0.0]);
    let hx = size[0] / nx as f64;
    let hy = size[1] / ny as f64;
    let hz = size[2] / nz as f64;

    // 部位包围盒（资产单位 → 米，并平移到网格坐标系）
    let parts: Vec<(String, String, Box3)> = meta
        .get("parts")
        .and_then(|p| p.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let id = p.get("id").and_then(|x| x.as_str())?.to_string();
                    let label = p
                        .get("label")
                        .and_then(|x| x.as_str())
                        .unwrap_or(&id)
                        .to_string();
                    let b = bbox_of(p)?;
                    Some((
                        id,
                        label,
                        Box3 {
                            min: [
                                (b.min[0] - bmin[0]) * scale,
                                (b.min[1] - bmin[1]) * scale,
                                (b.min[2] - bmin[2]) * scale,
                            ],
                            max: [
                                (b.max[0] - bmin[0]) * scale,
                                (b.max[1] - bmin[1]) * scale,
                                (b.max[2] - bmin[2]) * scale,
                            ],
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default();

    let inside = |b: &Box3, c: [f64; 3]| {
        c[0] >= b.min[0] - hx && c[0] <= b.max[0] + hx
            && c[1] >= b.min[1] - hy && c[1] <= b.max[1] + hy
            && c[2] >= b.min[2] - hz && c[2] <= b.max[2] + hz
    };

    // 每个单元按中心点归属到部位（多个盒重叠时取更小的盒，即更具体的部位）
    let mut per: Vec<(f64, f64, usize)> = vec![(0.0, 0.0, 0); parts.len()];
    for iz in 0..nz {
        for iy in 0..ny {
            for ix in 0..nx {
                let v = vm[iz * ny * nx + iy * nx + ix];
                if v <= 0.0 {
                    continue;
                }
                let c = [
                    (ix as f64 + 0.5) * hx,
                    (iy as f64 + 0.5) * hy,
                    (iz as f64 + 0.5) * hz,
                ];
                let mut best: Option<(usize, f64)> = None;
                for (pi, (_, _, b)) in parts.iter().enumerate() {
                    if !inside(b, c) {
                        continue;
                    }
                    let vol = (b.max[0] - b.min[0]) * (b.max[1] - b.min[1]) * (b.max[2] - b.min[2]);
                    if best.map(|(_, v0)| vol < v0).unwrap_or(true) {
                        best = Some((pi, vol));
                    }
                }
                if let Some((pi, _)) = best {
                    let e = &mut per[pi];
                    e.0 = e.0.max(v);
                    e.1 += v;
                    e.2 += 1;
                }
            }
        }
    }

    let mut spots: Vec<Json> = Vec::new();
    for (pi, (mx, sum, cnt)) in per.iter().enumerate() {
        if *cnt == 0 {
            continue;
        }
        let (id, label, b) = &parts[pi];
        let safety = if *mx > 0.0 { (strength / *mx).min(999.0) } else { 999.0 };
        // 危险度：占「允许应力」的比例，1.0 表示刚好用到判据上限
        let danger = if strength > 0.0 {
            ((safety_req * mx) / strength).clamp(0.0, 1.5)
        } else {
            0.0
        };
        // 建议壁厚：弯曲刚度按 t² 涨，厚度按 √(需求/实际) 提
        let ratio = if safety > 1e-9 { (safety_req / safety).max(1.0) } else { 1.0 };
        let t_now_mm = (b.max[2] - b.min[2]) * 1000.0;
        let t_new_mm = t_now_mm * ratio.sqrt();
        let action = if safety < 1.0 {
            "超强度：换更高强度材料，或把壁厚加厚到建议值".to_string()
        } else if safety < safety_req {
            format!("裕度不足：加厚到 {:.1} mm 或加加强筋", t_new_mm)
        } else {
            "保持现状：裕度够，可尝试减薄".to_string()
        };
        let mut o = Json::obj();
        o.set("part_id", Json::Str(id.clone()));
        o.set("label", Json::Str(label.clone()));
        o.set("max_stress_mpa", Json::Num(rnd(*mx)));
        o.set("mean_stress_mpa", Json::Num(rnd(sum / *cnt as f64)));
        o.set("cells", Json::Num(*cnt as f64));
        o.set("safety_factor", Json::Num(rnd(safety)));
        o.set("danger", Json::Num(rnd(danger)));
        o.set("thickness_mm", Json::Num(rnd(t_now_mm)));
        o.set("thickness_suggest_mm", Json::Num(rnd(t_new_mm)));
        o.set("action", Json::Str(action));
        o.set(
            "color",
            Json::Str(match danger {
                d if d >= 0.95 => "red",
                d if d >= 0.7 => "amber",
                d if d >= 0.4 => "yellow",
                _ => "green",
            }
            .into()),
        );
        spots.push(o);
    }
    spots.sort_by(|a, b| {
        let x = b.get("danger").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let y = a.get("danger").and_then(|v| v.as_f64()).unwrap_or(0.0);
        x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
    });

    let flagged_n = spots
        .iter()
        .filter(|s| s.get("danger").and_then(|v| v.as_f64()).unwrap_or(0.0) >= 0.7)
        .count();

    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng.hotspots@1".into()));
    out.set("asset", Json::Str(asset.clone()));
    out.set("solver", Json::Str(SOLVER.into()));
    // PC-16：没有逐零件子模型时，整机等效体映射只算概念初筛，不作最终判据
    out.set("source", Json::Str("whole_machine_screening".into()));
    out.set("truth_level", Json::Str("concept_screening".into()));
    out.set("final_criterion", Json::Bool(false));
    for s in spots.iter_mut() {
        if let Json::Obj(_) = s {
            s.set("source", Json::Str("whole_machine_screening".into()));
            s.set("truth_level", Json::Str("concept_screening".into()));
        }
    }
    out.set("grid", Json::Arr(vec![
        Json::Num(nx as f64),
        Json::Num(ny as f64),
        Json::Num(nz as f64),
    ]));
    out.set("parts_mapped", Json::Num(spots.len() as f64));
    out.set("parts_total", Json::Num(parts.len() as f64));
    out.set("flagged", Json::Num(flagged_n as f64));
    out.set("hotspots", Json::Arr(spots.clone()));
    out.set(
        "note",
        Json::Str("概念初筛（整机等效体，不作最终判据）：危险度 = (要求安全系数 × 实际应力) / 材料强度，≥1 表示已到判据上限；要最终判据请先跑 lab.part_fea 逐零件子模型 FEA。thickness_mm 是包围盒厚度非实测壁厚".into()),
    );

    let adir = dir.join("analysis");
    let _ = fs::create_dir_all(&adir);
    let _ = fs::write(adir.join("hotspots.json"), out.to_pretty());
    out.set(
        "file",
        Json::Str(format!("deliverables/{}/analysis/hotspots.json", asset)),
    );
    Ok(out)
}
