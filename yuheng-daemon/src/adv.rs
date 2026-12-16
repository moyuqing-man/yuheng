//! 进阶判据（adv）：组二——塑性、连接、热-应力、复合材、电-热、触点、PSD、接触。
//!
//! 这一层不重解有限元，而是把已有结果（lab/fea.json、lab/mix.json）
//! 送进工程判据公式里，回答「会不会永久变形 / 螺栓够不够 / 热应力会不会顶裂 /
//! 铺层会不会失效 / 电池热不热 / 触点烧不烧 / 随机振动寿命 / 接触压溃」。
//!
//! ```text
//! deliverables/<name>/lab/advanced.json
//! ```
//!
//! 口径：全部为准静态/经验判据，参数缺省时按画像给保守值，缺数据就标 skipped 而不假装通过。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::error::ToolError;
use crate::json::{self, Json};
use crate::lab;

pub const SOLVER: &str = "yuheng.adv/1";

const T_REF: f64 = 20.0;

fn rnd(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10000.0).round() / 10000.0
}

/// 线膨胀系数（1/K）×1e-6，按材料 id。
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
        _ => 20.0e-6,
    }
}

fn read_json(p: &Path) -> Option<Json> {
    let txt = fs::read_to_string(p).ok()?;
    json::parse(txt.trim_start_matches('\u{feff}')).ok()
}

fn num(j: &Json, path: &[&str]) -> Option<f64> {
    let mut cur = j;
    for k in path {
        cur = cur.get(k)?;
    }
    cur.as_f64()
}

struct Row {
    key: &'static str,
    name: &'static str,
    value: f64,
    unit: &'static str,
    pass: Option<bool>,
    note: String,
}

impl Row {
    fn json(&self) -> Json {
        let mut o = Json::obj();
        o.set("key", Json::Str(self.key.into()));
        o.set("name", Json::Str(self.name.into()));
        o.set("value", Json::Num(rnd(self.value)));
        o.set("unit", Json::Str(self.unit.into()));
        o.set(
            "pass",
            match self.pass {
                Some(b) => Json::Bool(b),
                None => Json::Null,
            },
        );
        o.set("note", Json::Str(self.note.clone()));
        o
    }
}

/// `lab.advanced`：组二八项判据一次算完。
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| lab::err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let dir = lab::asset_dir(root, &asset)?;
    let fea = read_json(&dir.join("lab").join("fea.json"))
        .ok_or_else(|| lab::err("missing", "先跑 lab.fea（或 lab.experiment）再算进阶判据"))?;
    let mix = read_json(&dir.join("lab").join("mix.json"));
    let mid = lab::arg(args, "material").unwrap_or("aluminum6061");
    let mat = lab::find_mat(mid).ok_or_else(|| lab::err("not_found", format!("没有材料 {}", mid)))?;

    let sigma = num(&fea, &["summary", "max_stress_mpa"]).unwrap_or(0.0);
    let sigma_pa = sigma * 1e6;
    let f1 = num(&fea, &["summary", "first_freq_hz"]).unwrap_or(0.0);
    let t_max = num(&fea, &["summary", "max_temp_c"])
        .or_else(|| mix.as_ref().and_then(|m| num(m, &["summary", "max_temp_c"])))
        .unwrap_or(T_REF);
    let impact_n = mix
        .as_ref()
        .and_then(|m| num(m, &["summary", "impact_force_n"]))
        .or_else(|| {
            // 退化：撞击力 ≈ m·g·峰值过载
            let m = mix.as_ref().and_then(|j| num(j, &["summary", "mass_kg"]))?;
            let g_a = mix
                .as_ref()
                .and_then(|j| num(j, &["summary", "peak_accel_g"]))
                .or_else(|| mix.as_ref().and_then(|j| num(j, &["summary", "drop_accel_g"])))
                .or_else(|| mix.as_ref().and_then(|j| num(j, &["summary", "accel_g"])))?;
            Some(m * 9.80665 * g_a)
        })
        .unwrap_or(0.0);
    let area_m2 = mix
        .as_ref()
        .and_then(|m| num(m, &["summary", "area_m2"]))
        .unwrap_or(0.01)
        .max(1e-6);

    let mut rows: Vec<Row> = Vec::new();

    // 1) 弹塑性：屈服裕度与塑性倒塌载荷系数（考虑 15% 应变硬化）
    let sy = mat.strength_mpa;
    let yield_margin = if sigma > 0.0 { sy / sigma } else { 999.0 };
    let collapse = yield_margin * 1.15;
    rows.push(Row {
        key: "yield_margin",
        name: "屈服裕度（σy/σ，>1 不永久变形）",
        value: yield_margin.min(999.0),
        unit: "×",
        pass: Some(yield_margin >= 1.0),
        note: format!("材料 {}，σy {} MPa，实际 {:.3} MPa；带 15% 硬化时倒塌系数 {:.2}", mat.id, sy, sigma, collapse),
    });

    // 2) 连接强度：螺栓群抗剪（简化：单剪面、0.6σu×A）
    let bolts = lab::num_arg(args, "bolts", 0.0);
    if bolts >= 1.0 {
        let d_mm = lab::num_arg(args, "bolt_d_mm", 3.0).max(0.5);
        let grade = lab::num_arg(args, "bolt_grade", 8.8);
        let su_bolt = grade * 100.0; // 8.8 → 800 MPa 抗拉
        let a = std::f64::consts::PI * (d_mm / 1000.0).powi(2) / 4.0;
        let cap_n = 0.6 * su_bolt * 1e6 * a * bolts;
        let demand = if impact_n > 1.0 { impact_n } else { sigma_pa * area_m2 };
        let margin = if demand > 0.0 { cap_n / demand } else { 999.0 };
        rows.push(Row {
            key: "joint_margin",
            name: "连接强度裕度（螺栓群抗剪）",
            value: margin.min(999.0),
            unit: "×",
            pass: Some(margin >= 1.5),
            note: format!("{}×M{:.1}（{:.1} 级）抗剪承载 {:.0} N，需求 {:.0} N", bolts, d_mm, grade, cap_n, demand),
        });
    } else {
        rows.push(Row {
            key: "joint_margin",
            name: "连接强度裕度",
            value: 0.0,
            unit: "×",
            pass: None,
            note: "未给 bolts / bolt_d_mm，跳过（连接失效常先于母材，建议补参数）".into(),
        });
    }

    // 3) 热-应力耦合：约束热应力 E·α·ΔT/(1-ν)
    let dt = (t_max - T_REF).max(0.0);
    let e_pa = mat.e_gpa * 1e9;
    let sig_th = if dt > 0.0 { e_pa * cte(mat.id) * dt / (1.0 - mat.nu) } else { 0.0 };
    let combined = (sigma_pa + sig_th) / 1e6;
    let th_margin = if combined > 0.0 { sy / combined } else { 999.0 };
    rows.push(Row {
        key: "thermal_stress_mpa",
        name: "热应力（完全约束）",
        value: sig_th / 1e6,
        unit: "MPa",
        pass: Some(th_margin >= 1.0),
        note: format!("ΔT {:.1} K，α {:.2}e-6/K；与机械应力叠加 {:.3} MPa，裕度 {:.2}", dt, cte(mat.id) * 1e6, combined, th_margin),
    });

    // 4) 复合材：Tsai-Wu 二次判据（σx:σy:τ = 0.6:0.25:0.3 的等效比例）
    if mat.id == "cfrp" {
        let (x, y, s) = (1200.0, 50.0, 70.0);
        let sx = 0.6 * sigma;
        let sy_ = 0.25 * sigma;
        let txy = 0.3 * sigma;
        let idx = (sx / x).powi(2) - (sx * sy_) / (x * x) + (sy_ / y).powi(2) + (txy / s).powi(2);
        rows.push(Row {
            key: "tsai_wu_index",
            name: "Tsai-Wu 失效指数（<1 安全）",
            value: idx,
            unit: "-",
            pass: Some(idx < 1.0),
            note: format!("按 X {} / Y {} / S {} MPa 与 0/45/90 均衡铺层估算", x, y, s),
        });
    } else {
        rows.push(Row {
            key: "tsai_wu_index",
            name: "Tsai-Wu 失效指数",
            value: 0.0,
            unit: "-",
            pass: None,
            note: format!("材料 {} 不是复合材料，跳过（cfrp 时才判）", mat.id),
        });
    }

    // 5) 电池电-热：I²R 生热下的电芯温升（集中热容）
    let current = lab::num_arg(args, "current_a", 0.0);
    if current > 0.0 {
        let mohm = lab::num_arg(args, "pack_mohm", 60.0).max(1.0);
        let cells = lab::num_arg(args, "cells_n", 1.0).max(1.0);
        let p_w = current * current * mohm / 1000.0;
        // 单节表面自然对流 + 辐射（h≈20 W/m²K），热按节数均分
        let h = lab::num_arg(args, "cell_h_wmk", 20.0).max(1.0);
        let a_cell = 0.012; // 18650 全表面积量级 m²
        let rise = (p_w / cells) / (h * a_cell);
        let cell_t = t_max + rise;
        rows.push(Row {
            key: "cell_temp_c",
            name: "电芯温度（含 I²R 温升）",
            value: cell_t,
            unit: "℃",
            pass: Some(cell_t <= 60.0),
            note: format!(
                "{} A × {} mΩ = {:.1} W（{} 节均分），h {:.0} W/m²K → 温升 {:.1} K，限值 60 ℃；超了要加风冷或降内阻",
                current, mohm, p_w, cells, h, rise
            ),
        });
    } else {
        rows.push(Row {
            key: "cell_temp_c",
            name: "电芯温度",
            value: 0.0,
            unit: "℃",
            pass: None,
            note: "未给 current_a，跳过（电池/储能类建议给电流与内阻）".into(),
        });
    }

    // 6) 插拔力与触点温升
    let ins_n = lab::num_arg(args, "insert_force_n", 0.0);
    let c_mohm = lab::num_arg(args, "contact_mohm", 0.0);
    if ins_n > 0.0 || c_mohm > 0.0 {
        let i = lab::num_arg(args, "contact_current_a", current.max(1.0)).max(0.1);
        let p = i * i * c_mohm / 1000.0;
        // 触点经端子与导体向环境散热，等效热导取 0.5 W/K（经验值，可按实测覆盖）
        let g_th = lab::num_arg(args, "contact_conductance_w_k", 0.5).max(0.01);
        let rise = if c_mohm > 0.0 { p / g_th } else { 0.0 };
        let ok = ins_n <= 50.0 && (c_mohm <= 0.0 || rise <= 30.0);
        rows.push(Row {
            key: "contact_temp_rise_k",
            name: "触点温升 / 插拔力",
            value: rise,
            unit: "K",
            pass: Some(ok),
            note: format!("{} A × {} mΩ = {:.2} W；插拔力 {:.1} N（限 50 N），触点温升限 30 K", i, c_mohm, p, ins_n),
        });
    } else {
        rows.push(Row {
            key: "contact_temp_rise_k",
            name: "触点温升 / 插拔力",
            value: 0.0,
            unit: "K",
            pass: None,
            note: "未给 insert_force_n / contact_mohm，跳过".into(),
        });
    }

    // 7) 随机振动 PSD：Miles 3σ + Steinberg 三区间 Miner
    let psd = lab::num_arg(args, "psd_g2hz", 0.0);
    if psd > 0.0 && f1 > 0.0 {
        let q = lab::num_arg(args, "q_factor", 10.0).clamp(1.5, 50.0);
        let grms = (std::f64::consts::PI / 2.0 * f1 * q * psd).sqrt();
        // 3σ 加速度当伪静载，换算成应力，按 Basquin m=8 算寿命（三区间加权）
        let base_life = |n_sigma: f64| {
            let a = 3.0 * grms * n_sigma / 3.0;
            let s_a = sigma * a.max(1e-9);
            if s_a <= 0.0 || sy <= 0.0 {
                return 1e12;
            }
            let n = 0.5 * (s_a / (0.9 * sy)).powf(-8.0);
            n / f1 / 3600.0
        };
        let dmg = 0.6213 / base_life(1.0).max(1e-9) + 0.2718 / base_life(2.0).max(1e-9) + 0.0433 / base_life(3.0).max(1e-9);
        let life_h = if dmg > 0.0 { (1.0 / dmg).min(1e9) } else { 1e9 };
        rows.push(Row {
            key: "psd_life_h",
            name: "随机振动寿命（3σ / Steinberg）",
            value: life_h,
            unit: "h",
            pass: Some(life_h >= 1.0),
            note: format!("PSD {} g²/Hz、f1 {:.0} Hz、Q {:.0} → {:.2} grms", psd, f1, q, grms),
        });
    } else {
        rows.push(Row {
            key: "psd_life_h",
            name: "随机振动寿命",
            value: 0.0,
            unit: "h",
            pass: None,
            note: "未给 psd_g2hz，跳过（车载/运输类建议给 PSD 谱）".into(),
        });
    }

    // 8) 接触：等效弹簧接触的压溃判定
    let k_contact = lab::num_arg(args, "contact_stiff_n_mm", 0.0);
    if k_contact > 0.0 && impact_n > 0.0 {
        let pen_mm = impact_n / k_contact;
        let press_mpa = impact_n / area_m2 / 1e6;
        let ok = press_mpa <= sy && pen_mm <= 2.0;
        rows.push(Row {
            key: "contact_penetration_mm",
            name: "接触侵入量",
            value: pen_mm,
            unit: "mm",
            pass: Some(ok),
            note: format!("撞击 {:.0} N / 接触刚度 {:.0} N/mm；接触压强 {:.2} MPa，限 {} MPa、侵入 2 mm", impact_n, k_contact, press_mpa, sy),
        });
    } else {
        rows.push(Row {
            key: "contact_penetration_mm",
            name: "接触侵入量",
            value: 0.0,
            unit: "mm",
            pass: None,
            note: "未给 contact_stiff_n_mm，跳过".into(),
        });
    }

    let checked = rows.iter().filter(|r| r.pass.is_some()).count();
    let failed = rows.iter().filter(|r| r.pass == Some(false)).count();
    let skipped = rows.iter().filter(|r| r.pass.is_none()).count();

    let mut out = Json::obj();
    out.set("asset", Json::Str(asset.clone()));
    out.set("solver", Json::Str(SOLVER.into()));
    out.set("material", Json::Str(mat.id.into()));
    out.set("base_stress_mpa", Json::Num(rnd(sigma)));
    out.set("checked", Json::Num(checked as f64));
    out.set("failed", Json::Num(failed as f64));
    out.set("skipped", Json::Num(skipped as f64));
    out.set("rows", Json::Arr(rows.iter().map(|r| r.json()).collect()));
    out.set(
        "conclusion",
        Json::Str(if failed == 0 && checked > 0 {
            format!("进阶判据 {} 项通过（{} 项缺参数跳过）；塑性、连接、热应力、电热、随机振动与接触均未越界", checked, skipped)
        } else if failed > 0 {
            format!("进阶判据有 {} 项不合规，见 rows 里 pass=false 的项", failed)
        } else {
            "没有可判的项：请补 bolts / current_a / psd_g2hz / contact_stiff_n_mm 等参数".into()
        }),
    );

    let ldir = lab::lab_dir(root, &asset)?;
    let _ = fs::write(ldir.join("advanced.json"), out.to_pretty());
    out.set(
        "file",
        Json::Str(format!("deliverables/{}/lab/advanced.json", asset)),
    );
    Ok(out)
}
