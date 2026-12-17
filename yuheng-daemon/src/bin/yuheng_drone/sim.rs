//! 仿真报告与实测台架：只读 docs/sim/*.json，把原始报告整形给前端。
//! 这里不做任何物理重算，只做「取字段 + 汇总 + 换算」，保证每个数字都能回到原报告。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::json::{self, Json};
use crate::tools::ToolError;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError { code, message: msg.into(), details: None }
}

fn read_json(path: &Path) -> Result<Json, ToolError> {
    let text = fs::read_to_string(path)
        .map_err(|e| terr("io", format!("读取失败 {}: {}", path.display(), e)))?;
    json::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|e| terr("json", format!("{}: {}", path.display(), e)))
}

fn arg_or<'a>(args: &'a HashMap<String, String>, key: &str, default: &'a str) -> &'a str {
    args.get(key).map(|s| s.as_str()).unwrap_or(default)
}

fn jn(x: f64) -> Json {
    Json::Num((x * 10000.0).round() / 10000.0)
}

fn js(s: &str) -> Json {
    Json::Str(s.to_string())
}

fn dig<'a>(v: &'a Json, path: &[&str]) -> Option<&'a Json> {
    let mut cur = v;
    for k in path {
        cur = cur.get(k)?;
    }
    Some(cur)
}

fn fnum(v: &Json, path: &[&str]) -> Option<f64> {
    dig(v, path).and_then(|x| x.as_f64())
}

/// 报告目录：遍历当前工作区 `output/*/docs/sim`，按报告最新修改时间倒序（时间相同按目录名），
/// 不再对 drone-full 做直连特判，也不回退已清理的 fixtures/demo。
fn sim_dir(root: &Path) -> Option<PathBuf> {
    let base = root.join("output");
    let mut cands: Vec<(f64, String, PathBuf)> = Vec::new();
    let rd = fs::read_dir(&base).ok()?;
    for ent in rd.flatten() {
        let p = ent.path().join("docs").join("sim");
        if !p.is_dir() {
            continue;
        }
        let mut newest = 0.0f64;
        let mut has_json = false;
        if let Ok(inner) = fs::read_dir(&p) {
            for f in inner.flatten() {
                let fp = f.path();
                if fp.extension().and_then(|x| x.to_str()) != Some("json") {
                    continue;
                }
                has_json = true;
                if let Ok(meta) = fs::metadata(&fp) {
                    newest = newest.max(mtime_secs(&meta));
                }
            }
        }
        if has_json {
            cands.push((newest, ent.file_name().to_string_lossy().to_string(), p));
        }
    }
    cands.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.cmp(&b.1))
    });
    cands.into_iter().next().map(|x| x.2)
}

fn sim_source(_root: &Path, _dir: &Path) -> &'static str {
    "workspace"
}

/// 15 份报告的展示名。手写一张表，避免把文件名直接丢给用户。
const TITLES: &[(&str, &str)] = &[
    ("rig_report", "风洞台架实测与标定"),
    ("cfd_report", "悬停气动（BEMT + 涡管）"),
    ("aero_levels", "气动保真度分级 L1/L2/L3"),
    ("fea_report", "闭式解强度与模态"),
    ("fem_report", "二维有限元对照"),
    ("solid_report", "实体与壁厚自检"),
    ("dfm_report", "DFM 与报价"),
    ("mold_report", "注塑模与脱模"),
    ("emc_report", "EMC 屏蔽与腔模"),
    ("kicad_report", "KiCad 板级"),
    ("netcheck_report", "网表连通性"),
    ("timing_report", "时序预算"),
    ("loop_spice_report", "buck 环路"),
    ("bench_report", "公开案例试验台"),
];

fn title_of(name: &str) -> &str {
    TITLES
        .iter()
        .find(|(k, _)| *k == name)
        .map(|(_, v)| *v)
        .unwrap_or("仿真报告")
}

fn check_counts(checks: Option<&Vec<Json>>) -> (usize, usize, usize) {
    let mut pass = 0;
    let mut fail = 0;
    let mut total = 0;
    if let Some(list) = checks {
        for c in list {
            total += 1;
            if c.get("status").and_then(|x| x.as_str()) == Some("pass") {
                pass += 1;
            } else {
                fail += 1;
            }
        }
    }
    (total, pass, fail)
}

fn mtime_secs(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn sim_list(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let dir = sim_dir(root).ok_or_else(|| terr("not_found", "未找到 docs/sim 目录"))?;
    let mut rows: Vec<Json> = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                continue;
            }
            let name = p.file_stem().and_then(|x| x.to_str()).unwrap_or("").to_string();
            let v = match read_json(&p) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let meta = match fs::metadata(&p) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let summary = v.get("summary").cloned().unwrap_or_else(Json::obj);
            let (total, pass, fail) = check_counts(v.get("checks").and_then(|c| c.as_arr()));
            let mut o = Json::obj();
            o.set("name", js(&name));
            o.set("title", js(title_of(&name)));
            o.set("schema", js(v.get("schema").and_then(|x| x.as_str()).unwrap_or("")));
            o.set("size", Json::Num(meta.len() as f64));
            o.set("mtime", Json::Num(mtime_secs(&meta)));
            o.set("pass", Json::Bool(summary.get("pass").and_then(|x| x.as_bool()).unwrap_or(false)));
            o.set("measured", Json::Bool(summary.get("measured").and_then(|x| x.as_bool()).unwrap_or(false)));
            for k in ["hard_pass", "hard_total", "soft_pass", "soft_total", "info_total"] {
                if let Some(x) = summary.get(k) {
                    o.set(k, x.clone());
                }
            }
            if let Some(n) = summary.get("note") {
                o.set("note", n.clone());
            }
            let mut ck = Json::obj();
            ck.set("total", Json::Num(total as f64));
            ck.set("pass", Json::Num(pass as f64));
            ck.set("fail", Json::Num(fail as f64));
            o.set("checks", ck);
            rows.push(o);
        }
    }
    let mut out = Json::obj();
    out.set("dir", js(&dir.display().to_string()));
    out.set("source", js(sim_source(root, &dir)));
    out.set("count", Json::Num(rows.len() as f64));
    out.set("reports", Json::Arr(rows));
    Ok(out)
}

pub fn sim_report(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let name = arg_or(args, "name", "");
    if name.is_empty() {
        return Err(terr("path", "缺少 name（例如 rig_report）"));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(terr("path", "name 只允许字母数字与 _-"));
    }
    let dir = sim_dir(root).ok_or_else(|| terr("not_found", "未找到 docs/sim 目录"))?;
    let path = dir.join(format!("{}.json", name));
    if !path.is_file() {
        return Err(terr("not_found", format!("没有报告 {}", name)));
    }
    let raw = fs::read_to_string(&path).map_err(|e| terr("io", e.to_string()))?;
    let v = json::parse(raw.trim_start_matches('\u{feff}'))
        .map_err(|e| terr("json", format!("{}: {}", path.display(), e)))?;

    let mut out = Json::obj();
    out.set("name", js(name));
    out.set("path", js(&path.display().to_string()));
    out.set("size", Json::Num(raw.len() as f64));
    out.set("title", js(title_of(name)));

    // 大文件（kicad / netcheck 上百 KB）只回判据与汇总，避免把整份网表塞进浏览器
    if raw.len() > 200_000 {
        let mut omitted: Vec<Json> = Vec::new();
        if let Json::Obj(items) = &v {
            for (k, val) in items {
                if ["schema", "generated_at", "summary", "checks"].contains(&k.as_str()) {
                    continue;
                }
                if val.to_compact().len() > 20_000 {
                    omitted.push(js(k));
                }
            }
        }
        out.set("truncated", Json::Bool(true));
        for k in ["schema", "generated_at", "summary", "checks"] {
            if let Some(x) = v.get(k) {
                out.set(k, x.clone());
            }
        }
        out.set("omitted", Json::Arr(omitted));
        out.set("note", js("原文超过 200KB，只回判据与汇总；完整内容用 fs.read 打开"));
        return Ok(out);
    }

    out.set("truncated", Json::Bool(false));
    out.set("document", v);
    Ok(out)
}

fn filter_keys(v: &Json, keep: &[&str]) -> Json {
    let mut o = Json::obj();
    if let Json::Obj(items) = v {
        for (k, val) in items {
            if keep.contains(&k.as_str()) {
                o.set(k, val.clone());
            }
        }
    }
    o
}

pub fn rig_report(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let dir = sim_dir(root).ok_or_else(|| terr("not_found", "未找到 docs/sim 目录"))?;
    let path = dir.join("rig_report.json");
    let v = read_json(&path)?;
    let mut out = filter_keys(
        &v,
        &[
            "schema", "generated_at", "scope", "atmo", "rho0", "baseline_items", "rigs",
            "uncertainty", "calibration", "holdout", "tol", "project", "summary",
        ],
    );
    // 案例只保留绘图与判读需要的字段，points 全留（RG-01…03 共 3 组极曲线）
    let mut cases = Vec::new();
    if let Some(list) = v.get("cases").and_then(|x| x.as_arr()) {
        for c in list {
            let mut o = filter_keys(
                c,
                &[
                    "id", "object", "rig", "role", "ct_max_pct", "cp_max_pct", "ct_before_pct",
                    "cp_before_pct", "fm_max_pct", "fm_before_pct", "ct_mean_pct", "cp_mean_pct",
                    "points",
                ],
            );
            if let Some(pts) = c.get("points").and_then(|x| x.as_arr()) {
                let mut prow = Vec::new();
                for p in pts {
                    prow.push(filter_keys(
                        p,
                        &["rpm", "ct_meas", "ct_model", "cp_meas", "cp_model", "res_ct_pct", "res_cp_pct", "re"],
                    ));
                }
                o.set("points", Json::Arr(prow));
            }
            cases.push(o);
        }
    }
    out.set("case_count", Json::Num(cases.len() as f64));
    out.set("cases", Json::Arr(cases));
    let mut checks = Vec::new();
    if let Some(list) = v.get("checks").and_then(|x| x.as_arr()) {
        for c in list {
            checks.push(filter_keys(
                c,
                &["id", "group", "name", "formula", "substitution", "value", "unit", "limit", "status", "severity", "source"],
            ));
        }
    }
    out.set("checks", Json::Arr(checks));
    out.set("path", js(&path.display().to_string()));
    Ok(out)
}

pub fn aero_levels(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let dir = sim_dir(root).ok_or_else(|| terr("not_found", "未找到 docs/sim 目录"))?;
    let path = dir.join("aero_levels.json");
    let v = read_json(&path)?;
    let mut out = filter_keys(&v, &["schema", "generated_at", "ref", "summary"]);
    let mut levels = Vec::new();
    if let Some(list) = v.get("levels").and_then(|x| x.as_arr()) {
        for l in list {
            levels.push(filter_keys(
                l,
                &[
                    "id", "name", "solved", "tolerance", "evidence", "outputs", "gives", "lacks",
                    "cost", "cost_coreh", "setup",
                ],
            ));
        }
    }
    out.set("levels", Json::Arr(levels));
    out.set("cases", v.get("cases").cloned().unwrap_or_else(Json::obj));
    let mut checks = Vec::new();
    if let Some(list) = v.get("checks").and_then(|x| x.as_arr()) {
        for c in list {
            checks.push(filter_keys(
                c,
                &["id", "group", "name", "formula", "substitution", "value", "unit", "limit", "status", "severity", "source"],
            ));
        }
    }
    out.set("checks", Json::Arr(checks));
    out.set("path", js(&path.display().to_string()));
    Ok(out)
}

/// 实时物理参数：前端拿它逐帧积分，不再把常数写死在 JS 里。
pub fn sim_physics(root: &Path, _args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let dir = sim_dir(root).ok_or_else(|| terr("not_found", "未找到 docs/sim 目录"))?;
    let cfd = read_json(&dir.join("cfd_report.json"))?;
    let fea = read_json(&dir.join("fea_report.json"))?;
    let fem = read_json(&dir.join("fem_report.json"))?;
    let rig = read_json(&dir.join("rig_report.json"))?;
    let aero = read_json(&dir.join("aero_levels.json"))?;

    let mass = fnum(&cfd, &["inputs", "mass_kg", "value"]).unwrap_or(1.35);
    let rotors = fnum(&cfd, &["inputs", "rotors", "value"]).unwrap_or(4.0);
    let g0 = 9.80665;
    let r_mm = fnum(&aero, &["ref", "R_mm"]).unwrap_or(119.4);
    let d_m = 2.0 * r_mm / 1000.0;
    let blades = fnum(&cfd, &["inputs", "blades", "value"]).unwrap_or(2.0);
    let chord_mm = fnum(&aero, &["ref", "chord_mm"]).unwrap_or(14.2);
    let rho = fnum(&aero, &["ref", "rho"]).unwrap_or(1.1769);
    let rpm = fnum(&cfd, &["hover", "rpm"]).unwrap_or(0.0);
    let thrust = fnum(&cfd, &["hover", "thrust_n"]).unwrap_or(0.0);
    let torque = fnum(&cfd, &["hover", "torque_nm"]).unwrap_or(0.0);
    let p_shaft = fnum(&cfd, &["hover", "p_shaft_w"]).unwrap_or(0.0);
    let n = rpm / 60.0;
    let disk_area = std::f64::consts::PI * (r_mm / 1000.0) * (r_mm / 1000.0);
    // CT / CP 由报告读数反解，供前端从转速正算推力与功率（同一套口径）
    let ct = if n > 0.0 && rho > 0.0 {
        thrust / (rho * n * n * d_m.powi(4))
    } else {
        0.0
    };
    let cp = if n > 0.0 && rho > 0.0 {
        p_shaft / (rho * n * n * n * d_m.powi(5))
    } else {
        0.0
    };

    let mut body = Json::obj();
    body.set("mass_kg", jn(mass));
    body.set("gravity", jn(g0));
    body.set("weight_n", jn(mass * g0));
    body.set("rotors", jn(rotors));
    body.set("rotor_weight_n", jn(mass * g0 / rotors));

    let mut rotor = Json::obj();
    rotor.set("radius_mm", jn(r_mm));
    rotor.set("diameter_m", jn(d_m));
    rotor.set("blades", jn(blades));
    rotor.set("chord_mm", jn(chord_mm));
    rotor.set("solidity", jn(fnum(&cfd, &["derived", "solidity"]).unwrap_or(0.0757)));
    rotor.set("disk_area_m2", jn(disk_area));
    rotor.set("rho", jn(rho));
    rotor.set("sound_speed", jn(340.3));
    rotor.set("ct", jn(ct));
    rotor.set("cp", jn(cp));
    rotor.set("rpm_hover", jn(rpm));
    rotor.set("rpm_no_load", jn(fnum(&cfd, &["derived", "rpm_no_load"]).unwrap_or(0.0)));
    rotor.set("tip_speed_hover", jn(fnum(&cfd, &["derived", "tip_speed_ms"]).unwrap_or(0.0)));
    rotor.set("tip_mach_hover", jn(fnum(&cfd, &["derived", "tip_mach"]).unwrap_or(0.0)));
    rotor.set("utip_per_rpm", jn(2.0 * std::f64::consts::PI * (r_mm / 1000.0) / 60.0));

    let mut hover = Json::obj();
    hover.set("thrust_n", jn(thrust));
    hover.set("torque_nm", jn(torque));
    hover.set("p_shaft_w", jn(p_shaft));
    hover.set("p_elec_w", jn(fnum(&cfd, &["derived", "p_elec_w"]).unwrap_or(0.0)));
    hover.set("fm", jn(fnum(&cfd, &["hover", "fm"]).unwrap_or(0.0)));
    hover.set("v_h_mps", jn(fnum(&cfd, &["hover", "v_h_mps"]).unwrap_or(0.0)));
    hover.set("endurance_min", jn(fnum(&cfd, &["derived", "endurance_min"]).unwrap_or(0.0)));
    hover.set("thrust_to_weight", jn(rotors * thrust / (mass * g0)));

    let mut impact = Json::obj();
    impact.set("v_ms", jn(fnum(&fea, &["impact", "v_ms"]).unwrap_or(0.0)));
    impact.set("g", jn(fnum(&fea, &["impact", "g"]).unwrap_or(0.0)));
    impact.set("a_ms2", jn(fnum(&fea, &["impact", "a_ms2"]).unwrap_or(0.0)));
    impact.set("f_n", jn(fnum(&fea, &["impact", "F_n"]).unwrap_or(0.0)));
    impact.set("p_kpa", jn(fnum(&fea, &["impact", "p_kpa"]).unwrap_or(0.0)));

    let mut strength = Json::obj();
    strength.set("material", js("6061-T6"));
    strength.set("yield_mpa", jn(fnum(&fea, &["inputs", "yield_mpa", "value"]).unwrap_or(276.0)));
    strength.set("sigma_plate_mpa", jn(fnum(&fea, &["sigma_plate_mpa"]).unwrap_or(0.0)));
    strength.set("sf_plate", jn(fnum(&fea, &["sf_plate"]).unwrap_or(0.0)));
    strength.set("w_plate_mm", jn(fnum(&fea, &["w_plate_mm"]).unwrap_or(0.0)));
    strength.set("sigma_arm_mpa", jn(fnum(&fea, &["sigma_arm_mpa"]).unwrap_or(0.0)));
    strength.set("sf_arm", jn(fnum(&fea, &["sf_arm"]).unwrap_or(0.0)));
    strength.set("f_arm_hz", jn(fnum(&fea, &["f_arm_hz"]).unwrap_or(0.0)));
    strength.set("f_plate_hz", jn(fnum(&fea, &["f_plate_hz"]).unwrap_or(0.0)));
    strength.set("freq_margin", jn(fnum(&fea, &["freq_margin"]).unwrap_or(0.0)));
    strength.set("fem_w_plate_mm", jn(fnum(&fem, &["plate", "w_fe_mm"]).unwrap_or(0.0)));
    strength.set("fem_sigma_plate_mpa", jn(fnum(&fem, &["plate", "sigma_fe_mpa"]).unwrap_or(0.0)));
    strength.set("fem_f1_hz", jn(fnum(&fem, &["arm", "f1_fe_hz"]).unwrap_or(0.0)));

    let mut rigout = Json::obj();
    rigout.set("tol_ct_pct", jn(fnum(&rig, &["tol", "ct_pct"]).unwrap_or(15.0)));
    rigout.set("tol_cp_pct", jn(fnum(&rig, &["tol", "cp_pct"]).unwrap_or(20.0)));
    rigout.set("u95_ct_pct", jn(0.0));
    if let Some(u) = rig.get("uncertainty").and_then(|x| x.as_arr()).and_then(|a| a.first()) {
        if let Some(v) = u.get("u95_ct_pct") {
            rigout.set("u95_ct_pct", v.clone());
        }
        if let Some(v) = u.get("u95_cp_pct") {
            rigout.set("u95_cp_pct", v.clone());
        }
    }
    rigout.set("measured", Json::Bool(false));
    rigout.set("note", js("本项目桨未进风洞；读数来自公开桨族实测 + 标定，实测项在 rig_report 里逐条标 measured=false"));

    // 阈值：前端的黄/红预警都读这里，不在 JS 里另写一套
    let mut limits = Json::obj();
    limits.set("tip_mach_warn", jn(0.50));
    limits.set("tip_mach_max", jn(0.60));
    limits.set("sf_min", jn(1.5));
    limits.set("sf_warn", jn(2.0));
    limits.set("climb_warn_ms", jn(4.0));
    limits.set("sink_warn_ms", jn(2.0));
    limits.set("impact_g_warn", jn(400.0));
    limits.set("impact_g_max", jn(600.0));
    limits.set("freq_margin_min", jn(2.0));
    limits.set("rpm_warn", jn(fnum(&cfd, &["derived", "rpm_no_load"]).unwrap_or(11574.0) * 0.98));

    let mut src = Json::obj();
    src.set("cfd", js("cfd_report.json · hover"));
    src.set("fea", js("fea_report.json · impact/strength"));
    src.set("fem", js("fem_report.json · plate/arm"));
    src.set("rig", js("rig_report.json · tol/uncertainty"));
    src.set("aero", js("aero_levels.json · ref"));

    let mut out = Json::obj();
    out.set("schema", js("yuheng/sim-physics@1"));
    out.set("body", body);
    out.set("rotor", rotor);
    out.set("hover", hover);
    out.set("impact", impact);
    out.set("strength", strength);
    out.set("rig", rigout);
    out.set("limits", limits);
    out.set("source", src);
    Ok(out)
}