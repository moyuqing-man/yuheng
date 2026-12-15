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

pub const SOLVER: &str = "tuzhu.annotate/1";

fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10000.0).round() / 10000.0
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
    let meta = lab::read_asset(root, &asset)?;
    let scale = lab::num_arg(args, "scale", 0.1).max(1e-6);
    let material = lab::arg(args, "material").unwrap_or("aluminum6061");
    let strength = lab::find_mat(material).map(|m| m.strength_mpa).unwrap_or(200.0);
    let safety_req = lab::num_arg(args, "safety", 1.6).max(1.0);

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

    let flagged: Vec<&Json> = spots
        .iter()
        .filter(|s| s.get("danger").and_then(|v| v.as_f64()).unwrap_or(0.0) >= 0.7)
        .collect();

    let mut out = Json::obj();
    out.set("asset", Json::Str(asset.clone()));
    out.set("solver", Json::Str(SOLVER.into()));
    out.set("grid", Json::Arr(vec![
        Json::Num(nx as f64),
        Json::Num(ny as f64),
        Json::Num(nz as f64),
    ]));
    out.set("parts_mapped", Json::Num(spots.len() as f64));
    out.set("parts_total", Json::Num(parts.len() as f64));
    out.set("flagged", Json::Num(flagged.len() as f64));
    out.set("hotspots", Json::Arr(spots.clone()));
    out.set(
        "note",
        Json::Str("危险度 = (要求安全系数 × 实际应力) / 材料强度，≥1 表示已到判据上限；thickness_mm 是部位包围盒厚度（不是实测壁厚），建议值按 √(需求/实际) 折算；颜色供 3D 视口着色".into()),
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
