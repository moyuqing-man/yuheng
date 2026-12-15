//! 交付包（pack）：把资产目录整理成一个可下发的 ZIP。
//!
//! 和品类的分工：这里只认「工艺」——增材 / 板材 / 机加 / 采购 / 电子，
//! 判定依据是几何特征（体积、包围盒、等效厚度、实体率）、材料可加工性，
//! 以及一张可配置的工艺能力表。**代码里不出现任何产品名**，
//! 换品类只影响 `06_参数/` 里的画像，不影响包结构。
//!
//! ```text
//! deliverables/<name>/<name>-交付包.zip
//! ```

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::error::ToolError;
use crate::glb;
use crate::json::{self, Json};
use crate::lab;

/// 求解器标识：换生成规则时靠它区分历史包。
pub const SOLVER: &str = "tuzhu.pack/1";

/// 默认工艺能力表（可被 `config/process.json` 覆盖）。
///
/// 字段含义：能否增材打印、可用的板材厚度系列（mm）、最小可打印壁厚（mm）、
/// 单件最大打印尺寸（mm，超了就要拆件）。
struct Ability {
    min_wall_mm: f64,
    max_print_mm: f64,
    plate_thickness_mm: [f64; 6],
}

fn ability(root: &Path) -> Ability {
    let mut a = Ability { min_wall_mm: 1.2, max_print_mm: 300.0, plate_thickness_mm: [1.5, 2.0, 3.0, 4.0, 5.0, 6.0] };
    if let Ok(txt) = fs::read_to_string(root.join("config").join("process.json")) {
        if let Ok(v) = json::parse(txt.trim_start_matches('\u{feff}')) {
            if let Some(x) = v.get("min_wall_mm").and_then(|x| x.as_f64()) {
                a.min_wall_mm = x;
            }
            if let Some(x) = v.get("max_print_mm").and_then(|x| x.as_f64()) {
                a.max_print_mm = x;
            }
        }
    }
    a
}

/// 电子 / 标准件词表：这些是「部件类型词」，与产品品类无关。
/// 命中即归采购，因为几何上看不出来，只能靠语义。
const PURCHASE_WORDS: &[&str] = &[
    "pcb", "board", "chip", "ic", "connector", "cable", "wire", "sensor", "lens", "module",
    "motor", "servo", "bearing", "screw", "bolt", "nut", "washer", "spring", "o-ring", "seal",
    "battery", "cell", "fan", "led", "display", "adhesive", "tape", "foam", "pad", "rubber",
    "propeller", "prop", "rotor", "blade",
    "电路", "芯片", "连接器", "排线", "线缆", "传感器", "镜头", "模块", "电机", "舵机", "轴承",
    "螺钉", "螺栓", "螺母", "垫圈", "弹簧", "密封", "电池", "电芯", "风扇", "显示", "胶", "胶带",
    "泡棉", "海绵", "橡胶", "垫片", "标准件", "成品件", "采购件", "桨叶", "螺旋桨", "桨",
];

/// 材料 id 关键字 → 可加工工艺（与品类无关，只看材料本身）。
fn process_of_material(mid: &str) -> Option<&'static str> {
    match mid {
        "pa12" | "abs" | "tpu95" => Some("增材"),
        "aluminum6061" | "steel304" | "titanium_tc4" => Some("机加"),
        "fr4" => Some("板材"),
        "cfrp" => Some("板材"),
        "epp_foam" => Some("采购"),
        _ => None,
    }
}

fn has_word(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

struct Part {
    id: String,
    label: String,
    level: i64,
    parent: String,
    size_units: [f64; 3],
    volume_units3: f64,
    surface_area: f64,
    triangles: f64,
}

fn read_parts(meta: &Json) -> Vec<Part> {
    let mut out = Vec::new();
    if let Some(list) = meta.get("parts").and_then(|p| p.as_arr()) {
        for p in list {
            let id = p.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if id.is_empty() {
                continue;
            }
            let label = p.get("label").and_then(|x| x.as_str()).unwrap_or(&id).to_string();
            let level = p.get("level").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
            let parent = p.get("parent").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let ms = p.get("mesh_stats");
            let size = ms
                .and_then(|m| m.get("size"))
                .and_then(|s| s.as_arr())
                .map(|a| {
                    [
                        a.first().and_then(|x| x.as_f64()).unwrap_or(0.0),
                        a.get(1).and_then(|x| x.as_f64()).unwrap_or(0.0),
                        a.get(2).and_then(|x| x.as_f64()).unwrap_or(0.0),
                    ]
                })
                .unwrap_or([0.0, 0.0, 0.0]);
            out.push(Part {
                id,
                label,
                level,
                parent,
                size_units: size,
                volume_units3: ms.and_then(|m| m.get("volume")).and_then(|x| x.as_f64()).unwrap_or(0.0),
                surface_area: ms
                    .and_then(|m| m.get("surface_area"))
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0),
                triangles: ms
                    .and_then(|m| m.get("triangles"))
                    .and_then(|x| x.as_f64())
                    .unwrap_or(0.0),
            });
        }
    }
    out
}

/// 单件工艺判定：返回（工艺，依据）。
///
/// 顺序很重要：语义（电子/标准件）→ 材料 → 几何（板 → 薄壁壳体 → 回转 → 块体）。
fn classify(p: &Part, text: &str, mat_id: &str, scale: f64, ab: &Ability) -> (&'static str, String) {
    if has_word(text, PURCHASE_WORDS) {
        return ("采购", "语义命中标准件/电子件词表，几何上无法自制的件".to_string());
    }
    if let Some(proc) = process_of_material(mat_id) {
        if proc == "采购" {
            return ("采购", format!("材料 {} 通常以成品形式采购", mat_id));
        }
    }
    let s: [f64; 3] = [
        p.size_units[0].abs() * scale,
        p.size_units[1].abs() * scale,
        p.size_units[2].abs() * scale,
    ];
    let mut dims = s;
    dims.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let (dmin, dmid, dmax) = (dims[0], dims[1], dims[2]);
    let bbox_vol = (dmin * dmid * dmax).max(1e-12);
    let vol = p.volume_units3 * scale * scale * scale;
    let solidity = (vol / bbox_vol).clamp(0.0, 2.0);
    // 等效壁厚：薄壁件的体积/表面积就是壁厚量级
    let t_eff = if p.surface_area > 1e-9 {
        p.volume_units3 / p.surface_area * scale
    } else {
        0.0
    };
    let min_print = ab.min_wall_mm / 1000.0;

    // 板材：一维远小于另两维，且实体率高（等厚实心板）；9 mm 以内都算板（留浮点余量）
    if dmin <= 0.0095 && dmin / dmax.max(1e-9) < 0.08 && solidity > 0.55 {
        let t = dmin * 1000.0;
        let std = ab
            .plate_thickness_mm
            .iter()
            .cloned()
            .min_by(|a, b| (a - t).abs().partial_cmp(&(b - t).abs()).unwrap_or(std::cmp::Ordering::Equal))
            .unwrap_or(t);
        return ("板材", format!("等厚板：厚度 {:.1} mm（就近标准板厚 {:.1} mm）、面内 {:.0}×{:.0} mm、实体率 {:.2}", t, std, dmid * 1000.0, dmax * 1000.0, solidity));
    }
    // 打印幅面只管增材件：板材/机加件不受幅面限制
    if dmax > ab.max_print_mm / 1000.0 + 1e-9 {
        return ("机加", format!("最长边 {:.0} mm 超过打印幅面 {:.0} mm，只能机加或拆件后打印", dmax * 1000.0, ab.max_print_mm));
    }
    // 回转体：两维接近、一维明显不同（放在薄壁前面，否则细长圆柱会被误判成壳体）
    let near = (dmin / dmid.max(1e-9) - 1.0).abs() < 0.15;
    if near && dmax / dmid > 1.2 {
        if dmax <= 0.12 && dmin <= 0.03 {
            return ("采购", format!("小回转体：Ø{:.0}×{:.0} mm，按标准型材/标准件采购更省", dmin * 1000.0, dmax * 1000.0));
        }
        return ("机加", format!("回转体：Ø{:.0}×{:.0} mm，车削/铣削", dmin * 1000.0, dmax * 1000.0));
    }
    // 薄壁壳体：等效壁厚远小于最小外形，实体率低
    if solidity < 0.45 || (t_eff > 0.0 && t_eff < 0.35 * dmin) {
        let ok = t_eff >= min_print * 0.6;
        let mut why = format!(
            "薄壁壳体：实体率 {:.2}，等效壁厚 {:.1} mm",
            solidity,
            t_eff * 1000.0
        );
        if !ok {
            why.push_str(&format!("（低于可打印壁厚 {:.1} mm，需加厚或改机加）", ab.min_wall_mm));
        }
        return (if ok { "增材" } else { "机加" }, why);
    }
    ("增材", format!("块体/复杂曲面：实体率 {:.2}，增材最通用", solidity))
}

/// 打印参数：只给与工艺相关的保守默认值，材料随分类走。
fn print_params(p: &Part, scale: f64, mat_label: &str) -> (f64, f64, f64, String) {
    let s = [
        p.size_units[0].abs() * scale,
        p.size_units[1].abs() * scale,
        p.size_units[2].abs() * scale,
    ];
    let dmax = s.iter().cloned().fold(0.0f64, f64::max);
    let layer = if dmax > 0.2 { 0.28 } else { 0.2 };
    let infill = if dmax > 0.2 { 15.0 } else { 25.0 };
    let wall_count = 3.0;
    let support = if s[2] < s[0].min(s[1]) * 0.3 { "无需" } else { "自动" };
    (layer, infill, wall_count, format!("{} / 支撑 {}", mat_label, support))
}

/* --------------------------------- ZIP --------------------------------- */

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for i in 0..256u32 {
        let mut c = i;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        table[i as usize] = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for b in data {
        crc = table[((crc ^ *b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// 只用 store（不压缩）的 ZIP 写出器：零依赖，够用且可被系统解压。
struct Zip {
    body: Vec<u8>,
    cd: Vec<u8>,
    n: u16,
    names: Vec<String>,
}

impl Zip {
    fn new() -> Zip {
        Zip { body: Vec::new(), cd: Vec::new(), n: 0, names: Vec::new() }
    }

    fn add(&mut self, name: &str, data: &[u8]) {
        let nb = name.as_bytes();
        let crc = crc32(data);
        let off = self.body.len() as u32;
        let size = data.len() as u32;
        // local header（UTF-8 名字，flag bit 11）
        self.body.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        self.body.extend_from_slice(&20u16.to_le_bytes());
        self.body.extend_from_slice(&0x0800u16.to_le_bytes());
        self.body.extend_from_slice(&0u16.to_le_bytes()); // store
        self.body.extend_from_slice(&0u16.to_le_bytes()); // time
        self.body.extend_from_slice(&0x21u16.to_le_bytes()); // date 1980-01-01
        self.body.extend_from_slice(&crc.to_le_bytes());
        self.body.extend_from_slice(&size.to_le_bytes());
        self.body.extend_from_slice(&size.to_le_bytes());
        self.body.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        self.body.extend_from_slice(&0u16.to_le_bytes());
        self.body.extend_from_slice(nb);
        self.body.extend_from_slice(data);
        // central directory
        self.cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        self.cd.extend_from_slice(&20u16.to_le_bytes());
        self.cd.extend_from_slice(&20u16.to_le_bytes());
        self.cd.extend_from_slice(&0x0800u16.to_le_bytes());
        self.cd.extend_from_slice(&0u16.to_le_bytes());
        self.cd.extend_from_slice(&0u16.to_le_bytes());
        self.cd.extend_from_slice(&0x21u16.to_le_bytes());
        self.cd.extend_from_slice(&crc.to_le_bytes());
        self.cd.extend_from_slice(&size.to_le_bytes());
        self.cd.extend_from_slice(&size.to_le_bytes());
        self.cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        self.cd.extend_from_slice(&0u16.to_le_bytes());
        self.cd.extend_from_slice(&0u16.to_le_bytes());
        self.cd.extend_from_slice(&0u16.to_le_bytes());
        self.cd.extend_from_slice(&0u16.to_le_bytes());
        self.cd.extend_from_slice(&0u32.to_le_bytes());
        self.cd.extend_from_slice(&off.to_le_bytes());
        self.cd.extend_from_slice(nb);
        self.n += 1;
        self.names.push(name.to_string());
    }

    fn finish(self) -> Vec<u8> {
        let cd_off = self.body.len() as u32;
        let cd_size = self.cd.len() as u32;
        let mut out = self.body;
        out.extend_from_slice(&self.cd);
        out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&self.n.to_le_bytes());
        out.extend_from_slice(&self.n.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }
}

/* ------------------------------- 生成包 ------------------------------- */

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn now_ts() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// `asset.pack`：按工艺分目录，生成 markdown / csv / manifest，最后打成 ZIP。
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| lab::err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let dir = lab::asset_dir(root, &asset)?;
    let meta = lab::read_asset(root, &asset)?;
    let scale = lab::num_arg(args, "scale", 0.1).max(1e-6);
    let material = lab::arg(args, "material").unwrap_or("pa12").to_string();
    let mat = lab::find_mat(&material);
    let mat_label = mat.map(|m| m.name).unwrap_or("未指定材料");
    let density = mat.map(|m| m.rho).unwrap_or(1200.0);
    let ab = ability(root);

    let name = meta
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or(&asset)
        .to_string();
    let parts = read_parts(&meta);
    if parts.is_empty() {
        return Err(lab::err("empty", "asset.json 里没有 parts，无法生成交付包"));
    }

    // 每件材料映射：deliverables/<name>/materials.json = {"default":"pa12","parts":{"W1":"steel304"}}
    let mut mat_map: HashMap<String, &'static lab::Mat> = HashMap::new();
    let mut mat_default: Option<&'static lab::Mat> = None;
    if let Ok(txt) = fs::read_to_string(dir.join("materials.json")) {
        if let Ok(v) = json::parse(txt.trim_start_matches('\u{feff}')) {
            if let Some(d) = v.get("default").and_then(|x| x.as_str()) {
                mat_default = lab::find_mat(d);
            }
            if let Some(ps) = v.get("parts") {
                if let Some(list) = ps.as_obj() {
                    for (k, val) in list.iter() {
                        if let Some(m) = val.as_str().and_then(lab::find_mat) {
                            mat_map.insert(k.clone(), m);
                        }
                    }
                }
            }
        }
    }

    // 工艺分类
    struct Row {
        p: Part,
        proc: &'static str,
        why: String,
        text: String,
        mat: Option<&'static lab::Mat>,
    }
    let mut rows: Vec<Row> = Vec::new();
    for p in parts {
        let mut text = format!("{} {}", p.id, p.label).to_lowercase();
        // 部件自身的材料名里也常带类型线索（如 mat_pcb）
        if let Some(pl) = meta
            .get("parts")
            .and_then(|x| x.as_arr())
            .and_then(|a| a.iter().find(|q| q.get("id").and_then(|i| i.as_str()) == Some(p.id.as_str())))
            .and_then(|q| q.get("material"))
            .and_then(|m| m.get("name"))
            .and_then(|x| x.as_str())
        {
            text.push(' ');
            text.push_str(&pl.to_lowercase());
        }
        let pm = mat_map
            .get(&p.id)
            .or_else(|| mat_map.get(&p.label))
            .copied()
            .or(mat_default);
        let (proc, why) = classify(&p, &text, &material, scale, &ab);
        rows.push(Row { p, proc, why, text, mat: pm });
    }

    // 生成目录内容
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut warn: Vec<String> = Vec::new();

    // 01 增材
    let mut add_csv = String::from("部位,编号,层级,数量,材料,材料来源,尺寸mm,层高mm,填充%,壁数,支撑,耗材g,线长m,打印时长h,依据\n");
    let mut filament_by_mat: HashMap<String, f64> = HashMap::new();
    let mut unmapped: Vec<String> = Vec::new();
    for r in rows.iter().filter(|r| r.proc == "增材") {
        *counts.entry("增材").or_insert(0) += 1;
        let rm = r.mat.or(mat);
        let rlabel = rm.map(|m| m.name).unwrap_or("未指定材料");
        let rdensity = rm.map(|m| m.rho).unwrap_or(density);
        if r.mat.is_none() {
            unmapped.push(format!("{}/{}", r.p.id, r.p.label));
        }
        let (layer, infill, walls, hint) = print_params(&r.p, scale, rlabel);
        let v = r.p.volume_units3 * scale * scale * scale;
        // 有效用料：壁/填充折算，g 为单位「克」
        let g = v * rdensity * (infill / 100.0 * 0.7 + 0.3) * 1000.0;
        // 1.75 mm 线材：截面积 2.405 mm²，线材密度按 1240 kg/m³
        let len = g / 1000.0 / 1240.0 / (std::f64::consts::PI * 0.875 * 0.875 * 1e-6);
        let hours = v * 1e9 / 8.0 / 3600.0;
        *filament_by_mat.entry(rlabel.to_string()).or_insert(0.0) += g;
        let size = format!(
            "{:.0}×{:.0}×{:.0}",
            r.p.size_units[0].abs() * scale * 1000.0,
            r.p.size_units[1].abs() * scale * 1000.0,
            r.p.size_units[2].abs() * scale * 1000.0
        );
        add_csv.push_str(&format!(
            "{},{},{},{},{},{},{},{:.2},{:.0},{:.0},{},{:.1},{:.1},{:.2},{}\n",
            csv_escape(&r.p.label),
            r.p.id,
            r.p.level,
            1,
            csv_escape(rlabel),
            if r.mat.is_some() { "逐件映射" } else { "全局默认" },
            csv_escape(&size),
            layer,
            infill,
            walls,
            csv_escape(&hint),
            g,
            len,
            hours,
            csv_escape(&r.why)
        ));
    }
    if counts.get("增材").copied().unwrap_or(0) > 0 {
        files.push(("01_增材/零件与打印参数.csv".into(), add_csv.into_bytes()));
    }

    // 01 增材：从装配体 GLB 拆出每个打印件的独立 STL（没有就明确告警，不造几何）
    let mut stl_made = 0usize;
    let mut stl_missing: Vec<String> = Vec::new();
    let mut glb_path: Option<std::path::PathBuf> = None;
    for cand in [format!("{}_assembled.glb", asset), "assembled.glb".to_string()] {
        let p = dir.join(&cand);
        if p.is_file() {
            glb_path = Some(p);
            break;
        }
    }
    if glb_path.is_none() {
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let pth = e.path();
                let nm = pth.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
                if nm.ends_with(".glb") && !nm.contains("exploded") {
                    glb_path = Some(pth);
                    break;
                }
            }
        }
    }
    let printed: Vec<&Row> = rows.iter().filter(|r| r.proc == "增材").collect();
    if let Some(gp) = &glb_path {
        match glb::read_pieces(gp) {
            Ok(pieces) => {
                for r in printed.iter() {
                    let hit = pieces.iter().find(|pc| {
                        let n = &pc.name;
                        n == &r.p.id || n == &r.p.label || n.contains(&r.p.label) || n.contains(&r.p.id)
                    });
                    match hit {
                        Some(pc) => {
                            let fname = format!("{}_{}.stl", glb::safe_name(&r.p.label), r.p.id);
                            files.push((format!("01_增材/分件STL/{}", fname), glb::stl_bytes(pc)));
                            stl_made += 1;
                        }
                        None => stl_missing.push(format!("{}/{}", r.p.id, r.p.label)),
                    }
                }
            }
            Err(e) => {
                warn.push(format!("装配体 GLB 解析失败：{}", e));
            }
        }
    } else {
        for r in printed.iter() {
            stl_missing.push(format!("{}/{}", r.p.id, r.p.label));
        }
    }
    if stl_made > 0 {
        let mut idx = String::from("部位,编号,分件STL\n");
        for r in printed.iter() {
            if !stl_missing.iter().any(|m| m.starts_with(&r.p.id)) {
                idx.push_str(&format!(
                    "{},{},{}_{}.stl\n",
                    csv_escape(&r.p.label),
                    r.p.id,
                    glb::safe_name(&r.p.label),
                    r.p.id
                ));
            }
        }
        files.push(("01_增材/分件STL/index.csv".into(), idx.into_bytes()));
    }
    if !stl_missing.is_empty() {
        warn.push(format!(
            "{} 个打印件没有独立 STL（装配体里找不到对应节点）：{}",
            stl_missing.len(),
            stl_missing.iter().take(6).cloned().collect::<Vec<_>>().join("、")
        ));
    }

    // 02 板材
    let mut plate_csv = String::from("部位,编号,层级,数量,厚度mm,面内尺寸mm,材料,依据\n");
    let mut plate_n = 0usize;
    for r in rows.iter().filter(|r| r.proc == "板材") {
        *counts.entry("板材").or_insert(0) += 1;
        plate_n += 1;
        let s = r.p.size_units;
        let mut d = [s[0].abs() * scale, s[1].abs() * scale, s[2].abs() * scale];
        d.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        plate_csv.push_str(&format!(
            "{},{},{},{},{:.1},{:.0}×{:.0},{},{}\n",
            csv_escape(&r.p.label),
            r.p.id,
            r.p.level,
            1,
            d[0] * 1000.0,
            d[1] * 1000.0,
            d[2] * 1000.0,
            csv_escape(mat_label),
            csv_escape(&r.why)
        ));
    }
    if plate_n > 0 {
        files.push(("02_板材/板材清单.csv".into(), plate_csv.into_bytes()));
    }

    // 03 机加
    let mut mach_csv = String::from("部位,编号,层级,数量,材料,尺寸mm,依据\n");
    let mut mach_n = 0usize;
    for r in rows.iter().filter(|r| r.proc == "机加") {
        *counts.entry("机加").or_insert(0) += 1;
        mach_n += 1;
        mach_csv.push_str(&format!(
            "{},{},{},{},{},{:.0}×{:.0}×{:.0},{}\n",
            csv_escape(&r.p.label),
            r.p.id,
            r.p.level,
            1,
            csv_escape(mat_label),
            r.p.size_units[0].abs() * scale * 1000.0,
            r.p.size_units[1].abs() * scale * 1000.0,
            r.p.size_units[2].abs() * scale * 1000.0,
            csv_escape(&r.why)
        ));
    }
    if mach_n > 0 {
        files.push(("03_机加/机加件清单.csv".into(), mach_csv.into_bytes()));
    }

    // 直接带走全部分件 STEP（CAD 明细，不猜哪个件对应哪个文件）
    let step_dir = dir.join("step_parts");
    let mut step_n = 0usize;
    if let Ok(rd) = fs::read_dir(&step_dir) {
        for e in rd.flatten() {
            let pth = e.path();
            if pth.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("step")).unwrap_or(false) {
                if let Ok(b) = fs::read(&pth) {
                    let fname = pth.file_name().unwrap_or_default().to_string_lossy().to_string();
                    files.push((format!("03_机加/分件STEP/{}", fname), b));
                    step_n += 1;
                }
            }
        }
    }

    // 04 采购
    let mut buy_csv = String::from("部位,编号,层级,数量,类型,型号或材料,依据\n");
    let mut buy_n = 0usize;
    for r in rows.iter().filter(|r| r.proc == "采购") {
        *counts.entry("采购").or_insert(0) += 1;
        buy_n += 1;
        let kind = if has_word(&r.text, &["pcb", "board", "chip", "ic", "connector", "电路", "芯片", "连接器"]) {
            "电子件"
        } else {
            "标准件"
        };
        buy_csv.push_str(&format!(
            "{},{},{},{},{},{},{}\n",
            csv_escape(&r.p.label),
            r.p.id,
            r.p.level,
            1,
            kind,
            csv_escape("待定规格（按图纸/装配要求确认）"),
            csv_escape(&r.why)
        ));
    }
    if buy_n > 0 {
        files.push(("04_采购/采购清单.csv".into(), buy_csv.into_bytes()));
    }
    let mut consum = String::from("材料,耗材g,线长m,说明\n");
    let mut mats_sorted: Vec<(String, f64)> = filament_by_mat.iter().map(|(k, v)| (k.clone(), *v)).collect();
    mats_sorted.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    for (mlabel, g) in mats_sorted.iter() {
        consum.push_str(&format!(
            "{},{:.1},{:.1},{}\n",
            csv_escape(mlabel),
            g,
            g / 1000.0 / 1240.0 / (std::f64::consts::PI * 0.875 * 0.875 * 1e-6),
            "按增材件体积×密度×有效填充率估算，1.75 mm 线材"
        ));
    }
    if mats_sorted.is_empty() {
        consum.push_str(",,,没有增材件，无需耗材\n");
    }
    files.push(("04_采购/耗材清单.csv".into(), consum.into_bytes()));

    // 05 PCB
    let mut pcb_md = String::from("# PCB 打样\n\n");
    let gerber_dir = dir.join("pcb");
    let mut gerber_n = 0usize;
    if let Ok(rd) = fs::read_dir(&gerber_dir) {
        for e in rd.flatten() {
            let pth = e.path();
            if pth.is_file() {
                if let Ok(b) = fs::read(&pth) {
                    let fname = pth.file_name().unwrap_or_default().to_string_lossy().to_string();
                    files.push((format!("05_PCB/{}", fname), b));
                    gerber_n += 1;
                }
            }
        }
    }
    if gerber_n > 0 {
        pcb_md.push_str(&format!("本资产目录下 `pcb/` 有 {} 个打样文件，已一并打入 `05_PCB/`。\n", gerber_n));
    } else {
        pcb_md.push_str("**未做 PCB 打样**：本资产目录下没有 `pcb/` 打样文件。\n\n");
        pcb_md.push_str("要打样需要先出：Gerber（各层）、钻孔文件、贴片坐标（Pick&Place）、贴片 BOM。\n");
        pcb_md.push_str("当前交付包只包含结构件与清单，不含可下单的电路制造文件。\n");
        warn.push("PCB 打样文件缺失（05_PCB 只有说明）".into());
    }
    files.push(("05_PCB/PCB打样说明.md".into(), pcb_md.into_bytes()));

    // 06 参数
    let mut design = String::from("# 设计参数\n\n");
    design.push_str(&format!("| 项 | 值 |\n|---|---|\n| 资产 | {} |\n| 部位数 | {} |\n", name, rows.len()));
    if let Some(st) = meta.get("stats") {
        if let Some(a) = st.get("size").and_then(|x| x.as_arr()) {
            let v: Vec<String> = a
                .iter()
                .filter_map(|x| x.as_f64())
                .map(|x| format!("{:.1}", x * scale * 1000.0))
                .collect();
            design.push_str(&format!("| 包围盒 | {} mm |\n", v.join(" × ")));
        }
        if let Some(t) = st.get("triangles").and_then(|x| x.as_f64()) {
            design.push_str(&format!("| 三角面 | {:.0} |\n", t));
        }
    }
    design.push_str(&format!("| 默认材料 | {}（ρ={:.0} kg/m³） |\n", mat_label, density));
    design.push_str(&format!("| 模型单位换算 | 1 资产单位 = {} m |\n", scale));
    design.push_str(&format!(
        "| 可打印幅面 | {:.0} mm |\n| 最小可打印壁厚 | {:.1} mm |\n",
        ab.max_print_mm, ab.min_wall_mm
    ));
    design.push_str("\n> 参数来自 asset.json 的实测统计与工艺能力表（`config/process.json` 可覆盖），不是手填。\n");
    files.push(("06_参数/设计参数.md".into(), design.into_bytes()));

    let mut pred = String::from("# 预计参数与实验结论\n\n");
    let lab_dir = dir.join("lab");
    let read_j = |f: &str| -> Option<Json> {
        fs::read_to_string(lab_dir.join(f))
            .ok()
            .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
    };
    let conclusion = read_j("conclusion.json");
    let mix = read_j("mix.json");
    let fea = read_j("fea.json");
    let mut have_pred = false;
    if let Some(c) = &conclusion {
        have_pred = true;
        pred.push_str(&format!(
            "## 结论\n\n{}\n\n- 是否通过：{}\n- 画像：{}\n\n",
            c.get("verdict").and_then(|x| x.as_str()).unwrap_or(""),
            if c.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) { "通过" } else { "未通过" },
            c.get("profile_name").and_then(|x| x.as_str()).unwrap_or("-")
        ));
        if let Some(arr) = c.get("advice").and_then(|x| x.as_arr()) {
            if !arr.is_empty() {
                pred.push_str("## 超限与改法\n\n");
                for a in arr {
                    pred.push_str(&format!(
                        "- {} → {}\n",
                        a.get("what").and_then(|x| x.as_str()).unwrap_or(""),
                        a.get("action").and_then(|x| x.as_str()).unwrap_or("")
                    ));
                }
                pred.push('\n');
            }
        }
    }
    if let Some(m) = &mix {
        have_pred = true;
        pred.push_str("## 混合环境\n\n| 项 | 值 |\n|---|---|\n");
        if let Some(s) = m.get("summary") {
            for (k, label) in [
                ("accel_down_g", "合成竖向过载 (g)"),
                ("max_temp_c", "最高温度 (℃)"),
                ("vib_ampl_g", "振动放大 (g)"),
                ("resonance_ratio", "共振比 (f/f1)"),
                ("buoyancy_ratio", "浮力比"),
                ("safety_factor", "安全系数"),
            ] {
                if let Some(v) = s.get(k).and_then(|x| x.as_f64()) {
                    pred.push_str(&format!("| {} | {:.3} |\n", label, v));
                }
            }
        }
        pred.push('\n');
    }
    if let Some(f) = &fea {
        have_pred = true;
        pred.push_str("## 有限元\n\n| 项 | 值 |\n|---|---|\n");
        if let Some(s) = f.get("summary") {
            for (k, label) in [
                ("max_stress_mpa", "最大 von Mises (MPa)"),
                ("safety_factor", "安全系数"),
                ("first_freq_hz", "一阶频率 (Hz)"),
                ("buckling_margin", "屈曲裕度"),
                ("fatigue_life_h", "疲劳寿命 (h)"),
                ("mesh_delta_pct", "网格偏差 (%)"),
            ] {
                if let Some(v) = s.get(k).and_then(|x| x.as_f64()) {
                    pred.push_str(&format!("| {} | {:.3} |\n", label, v));
                }
            }
        }
        pred.push('\n');
    }
    if !have_pred {
        pred.push_str("**尚未跑过物理实验**：本包里没有 lab/conclusion.json、mix.json、fea.json。\n\n");
        pred.push_str("说明：结构尺寸与清单是有的，但「扛不扛得住、热不热、振不振」还没有数，不能当已验证交付。\n");
        warn.push("缺实验结论：06_参数 只有设计参数".into());
    }
    files.push(("06_参数/预计参数与实验结论.md".into(), pred.into_bytes()));

    // 07 装配步骤
    let mut asm = String::from("# 装配步骤\n\n> 按层级顺序生成：先装低层级基础件，再逐层加装。紧固件数量为估算，按 `04_采购/采购清单.csv` 核对实物。\n\n");
    let mut levels: Vec<i64> = rows.iter().map(|r| r.p.level).collect();
    levels.sort_unstable();
    levels.dedup();
    let mut step_no = 1;
    for lv in levels {
        let group: Vec<&Row> = rows.iter().filter(|r| r.p.level == lv).collect();
        asm.push_str(&format!("## 步骤 {}：第 {} 层（{} 件）\n\n", step_no, lv, group.len()));
        for (i, r) in group.iter().enumerate() {
            let proc_note = match r.proc {
                "增材" => "3D 打印件，去支撑、修边",
                "板材" => "板材切割件，去毛刺",
                "机加" => "机加件，检查配合面",
                _ => "采购件，核对其规格",
            };
            asm.push_str(&format!(
                "{}. 装上 **{}**（{}，{}，工艺：{}）\n",
                i + 1,
                r.p.label,
                r.p.id,
                proc_note,
                r.proc
            ));
            if !r.p.parent.is_empty() {
                asm.push_str(&format!("   - 安装基准：`{}`\n", r.p.parent));
            }
        }
        asm.push_str("\n- 每层装完检查：面贴合无缝隙、紧固件无漏装、活动件能自由转动。\n\n");
        step_no += 1;
    }
    asm.push_str("## 收尾检查\n\n1. 对照 `04_采购/采购清单.csv` 与 `01_增材/零件与打印参数.csv` 清点。\n2. 复测总质量、外形关键尺寸。\n3. 若与 `06_参数` 里的设计值偏差超过 5%，回写资产后重跑实验。\n");
    files.push(("07_装配/装配步骤.md".into(), asm.into_bytes()));

    // 08 说明（白话）
    let mut doc = String::from("# 说明书（白话版）\n\n");
    doc.push_str(&format!("## 这是什么\n\n{}。整机由 {} 个部位组成，按工艺分成：", name, rows.len()));
    let mut seg: Vec<String> = Vec::new();
    for k in ["增材", "板材", "机加", "采购"] {
        if let Some(n) = counts.get(k) {
            seg.push(format!("{} {} 件", k, n));
        }
    }
    doc.push_str(&format!("{}。\n\n", seg.join("、")));
    let pass = conclusion
        .as_ref()
        .and_then(|c| c.get("pass"))
        .and_then(|x| x.as_bool());
    match pass {
        Some(true) => doc.push_str("## 能不能用\n\n跑过物理实验，在你选的产品定位下各项判据都过了。这不是「永远不会坏」的承诺，是按当前模型算的结果。\n\n"),
        Some(false) => doc.push_str("## 能不能用\n\n跑过物理实验，但有判据没过，看 `06_参数/预计参数与实验结论.md` 里的「超限与改法」，改完要重跑。\n\n"),
        None => doc.push_str("## 能不能用\n\n还没跑物理实验，所以「扛不扛得住」现在没有数，只能当外形/尺寸确认用。\n\n"),
    }
    doc.push_str("## 里面有什么\n\n| 目录 | 内容 |\n|---|---|\n");
    doc.push_str("| 01_增材 | 需要 3D 打印的件 + 每件打印参数、耗材估算 |\n");
    doc.push_str("| 02_板材 | 等厚板件，按厚度下单 |\n");
    doc.push_str("| 03_机加 | 车/铣件清单 + 分件 STEP |\n");
    doc.push_str("| 04_采购 | 标准件与电子件、耗材 |\n");
    doc.push_str("| 05_PCB | PCB 打样文件（没有就写明未打样） |\n");
    doc.push_str("| 06_参数 | 设计参数、预计参数、实验结论 |\n");
    doc.push_str("| 07_装配 | 分步装配说明 |\n");
    doc.push_str("| 08_说明 | 本说明 + 边界声明 |\n");
    doc.push_str("\n## 边界（必须看）\n\n");
    doc.push_str("- 本包由资产数据自动生成，几何来自模型反求/生成，**不是可直接投产的工程图**：没有配合公差、没有螺纹孔、没有表面处理要求。\n");
    doc.push_str("- 打印时长与耗材为体积估算，实际受摆放、支撑、机器影响。\n");
    doc.push_str("- 采购清单不含价格与供应商，需自行询价。\n");
    doc.push_str("- PCB 若标「未打样」，说明包里没有可下单的制造文件。\n");
    files.push(("08_说明/说明书.md".into(), doc.into_bytes()));

    // 00 完整性校验：把「这包能不能真的拿去造」逐条落成可核对的结论
    let mut checks: Vec<(String, bool, String)> = Vec::new();
    let bad_geo: Vec<String> = rows
        .iter()
        .filter(|r| r.p.volume_units3 <= 0.0 || r.p.size_units.iter().any(|v| *v <= 0.0))
        .map(|r| format!("{}/{}", r.p.id, r.p.label))
        .collect();
    checks.push((
        "每个部位都有几何体积与包围盒".into(),
        bad_geo.is_empty(),
        if bad_geo.is_empty() {
            format!("{} 个部位全部有 volume/size", rows.len())
        } else {
            format!("缺几何数据的部位：{}", bad_geo.join("、"))
        },
    ));
    checks.push((
        "每个打印件都有独立模型文件".into(),
        stl_made == printed.len() && !printed.is_empty(),
        if printed.is_empty() {
            "没有增材件".into()
        } else if stl_missing.is_empty() {
            format!("{} 个打印件已从装配体拆出 STL", stl_made)
        } else {
            format!(
                "{}/{} 已拆出，缺：{}",
                stl_made,
                printed.len(),
                stl_missing.join("、")
            )
        },
    ));
    checks.push((
        "每个打印件都有明确材料".into(),
        unmapped.is_empty(),
        if unmapped.is_empty() {
            "打印件材料全部有映射".into()
        } else {
            format!(
                "以下件材料未映射（用 materials.json 指定）：{}",
                unmapped.join("、")
            )
        },
    ));
    let buy_rows: Vec<&Row> = rows.iter().filter(|r| r.proc == "采购").collect();
    let buy_unspec = buy_rows.iter().filter(|r| r.mat.is_none()).count();
    checks.push((
        "采购件都有型号或材料".into(),
        buy_unspec == 0,
        if buy_rows.is_empty() {
            "没有采购件".into()
        } else if buy_unspec == 0 {
            format!("{} 个采购件都有材料/型号", buy_rows.len())
        } else {
            format!("{}/{} 采购件规格待定，需人工补", buy_unspec, buy_rows.len())
        },
    ));
    checks.push((
        "有物理实验结论".into(),
        conclusion.is_some(),
        if conclusion.is_some() {
            "lab/conclusion.json 存在".into()
        } else {
            "没跑过 lab.experiment，结论只能是外形/尺寸确认".into()
        },
    ));
    checks.push((
        "PCB 有打样文件或已声明未打样".into(),
        true,
        if gerber_n > 0 {
            format!("已打入 {} 个 PCB 文件", gerber_n)
        } else {
            "未打样，已在 05_PCB 明确声明".into()
        },
    ));
    let failed = checks.iter().filter(|c| !c.1).count();
    for c in checks.iter().filter(|c| !c.1) {
        warn.push(format!("校验未通过：{}（{}）", c.0, c.2));
    }
    let mut pf_md = String::from("# 校验报告\n\n");
    pf_md.push_str(&format!(
        "{} 项检查，{} 项通过，{} 项未通过。\n\n| 检查项 | 结果 | 说明 |\n|---|---|---|\n",
        checks.len(),
        checks.len() - failed,
        failed
    ));
    for (item, ok, detail) in checks.iter() {
        pf_md.push_str(&format!("| {} | {} | {} |\n", item, if *ok { "通过" } else { "未通过" }, detail));
    }
    pf_md.push_str("\n> 未通过的项不会阻塞打包，但会在 manifest 的 warnings 里保留；交付前应逐条消掉。\n");
    files.push(("00_校验/校验报告.md".into(), pf_md.into_bytes()));

    // 整机 STL 参考件（存在就带上）
    for cand in ["drone_assembled.stl", "assembled.stl"] {
        let p = dir.join(cand);
        if let Ok(b) = fs::read(&p) {
            files.push(("01_增材/整机参考.stl".into(), b));
            break;
        }
    }
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let pth = e.path();
            if pth.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("stl")).unwrap_or(false) {
                let fname = pth.file_name().unwrap_or_default().to_string_lossy().to_string();
                if fname != "整机参考.stl" && !files.iter().any(|(n, _)| n.ends_with(&fname)) {
                    if let Ok(b) = fs::read(&pth) {
                        files.push((format!("01_增材/{}", fname), b));
                    }
                }
            }
        }
    }

    // manifest
    let mut mf = Json::obj();
    mf.set("asset", Json::Str(asset.clone()));
    mf.set("name", Json::Str(name.clone()));
    mf.set("solver", Json::Str(SOLVER.into()));
    mf.set("generated_at", Json::Num(now_ts()));
    mf.set("scale", Json::Num(scale));
    mf.set("material", Json::Str(mat_label.into()));
    mf.set("part_count", Json::Num(rows.len() as f64));
    let mut cat = Json::obj();
    for (k, v) in counts.iter() {
        cat.set(*k, Json::Num(*v as f64));
    }
    cat.set("分件STEP", Json::Num(step_n as f64));
    mf.set("categories", cat.clone());
    mf.set(
        "warnings",
        Json::Arr(warn.iter().map(|w| Json::Str(w.clone())).collect()),
    );
    let mut fl = Vec::new();
    for (n, b) in files.iter() {
        let mut o = Json::obj();
        o.set("path", Json::Str(n.clone()));
        o.set("bytes", Json::Num(b.len() as f64));
        o.set("crc32", Json::Str(format!("{:08x}", crc32(b))));
        fl.push(o);
    }
    mf.set("files", Json::Arr(fl));
    let mut pfa: Vec<Json> = Vec::new();
    for (item, ok, detail) in checks.iter() {
        let mut o = Json::obj();
        o.set("item", Json::Str(item.clone()));
        o.set("ok", Json::Bool(*ok));
        o.set("detail", Json::Str(detail.clone()));
        pfa.push(o);
    }
    mf.set("preflight", Json::Arr(pfa.clone()));
    mf.set("preflight_failed", Json::Num(failed as f64));
    mf.set("per_part_stl", Json::Num(stl_made as f64));
    files.push(("manifest.json".into(), mf.to_pretty().into_bytes()));

    // 打 ZIP
    let mut z = Zip::new();
    for (n, b) in files.iter() {
        z.add(n, b);
    }
    let names = z.names.clone();
    let bytes = z.finish();
    let zip_name = format!("{}-交付包.zip", name);
    let zip_path = dir.join(&zip_name);
    fs::write(&zip_path, &bytes).map_err(|e| lab::err("io", format!("写 ZIP 失败: {}", e)))?;

    let mut out = Json::obj();
    out.set("asset", Json::Str(asset.clone()));
    out.set("zip", Json::Str(format!("deliverables/{}/{}", asset, zip_name)));
    out.set("zip_bytes", Json::Num(bytes.len() as f64));
    out.set("entries", Json::Num(names.len() as f64));
    out.set("categories", cat);
    let dirs = vec![
        Json::Str("00_校验".into()),
        Json::Str("01_增材".into()),
        Json::Str("02_板材".into()),
        Json::Str("03_机加".into()),
        Json::Str("04_采购".into()),
        Json::Str("05_PCB".into()),
        Json::Str("06_参数".into()),
        Json::Str("07_装配".into()),
        Json::Str("08_说明".into()),
    ];
    out.set("sections", Json::Arr(dirs));
    out.set(
        "warnings",
        Json::Arr(warn.iter().map(|w| Json::Str(w.clone())).collect()),
    );
    out.set("per_part_stl", Json::Num(stl_made as f64));
    out.set("preflight", Json::Arr(pfa));
    out.set("preflight_failed", Json::Num(failed as f64));
    out.set("solver", Json::Str(SOLVER.into()));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(size: [f64; 3], vol: f64, area: f64) -> Part {
        Part {
            id: "X".into(),
            label: "件".into(),
            level: 0,
            parent: String::new(),
            size_units: size,
            volume_units3: vol,
            surface_area: area,
            triangles: 0.0,
        }
    }

    fn ab() -> Ability {
        Ability { min_wall_mm: 1.2, max_print_mm: 300.0, plate_thickness_mm: [1.5, 2.0, 3.0, 4.0, 5.0, 6.0] }
    }

    #[test]
    fn crc32_matches_reference() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn classify_is_process_based_not_product_based() {
        let a = ab();
        // 300×200×8 mm 等厚板（浮点边界也要判成板材）
        let plate = part([3.0, 2.0, 0.08], 0.48, 13.04);
        assert_eq!(classify(&plate, "x", "pa12", 0.1, &a).0, "板材");
        // 薄壁壳体：在打印幅面内 → 增材
        let shell_ok = part([2.0, 0.5, 0.4], 0.05, 0.6);
        assert_eq!(classify(&shell_ok, "x", "pa12", 0.1, &a).0, "增材");
        // 同一个薄壁件超出幅面 → 机加/拆件（判据是工艺能力，不是品类）
        let shell_big = part([4.5, 0.9, 0.7], 0.22, 3.02);
        assert_eq!(classify(&shell_big, "x", "pa12", 0.1, &a).0, "机加");
        // 细长回转体：先判回转，不会被薄壁规则抢走
        let pin = part([0.2, 0.2, 1.4], 0.02, 0.075);
        assert_eq!(classify(&pin, "x", "pa12", 0.1, &a).0, "机加");
        // 语义命中标准件
        let bolt = part([0.12, 0.12, 0.8], 0.006, 0.061);
        assert_eq!(classify(&bolt, "膨胀螺栓 m8", "pa12", 0.1, &a).0, "采购");
        // 超幅面
        let big = part([5.0, 1.0, 0.6], 0.3, 4.0);
        assert_eq!(classify(&big, "x", "pa12", 0.1, &a).0, "机加");
    }

    #[test]
    fn zip_writer_produces_readable_structure() {
        let mut z = Zip::new();
        z.add("a/b.txt", b"hello");
        let bytes = z.finish();
        assert_eq!(&bytes[0..4], &[0x50, 0x4b, 0x03, 0x04]);
        // 末尾 EOCD 记录的条目数应为 1
        let n = bytes.len();
        assert_eq!(&bytes[n - 22..n - 18], &[0x50, 0x4b, 0x05, 0x06]);
        assert_eq!(u16::from_le_bytes([bytes[n - 14], bytes[n - 13]]), 1);
    }
}
