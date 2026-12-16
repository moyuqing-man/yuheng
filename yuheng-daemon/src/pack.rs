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
/// v2（PC-11）：5+1 交付包（00_总览 + A/B/C/D/E），每包独立 zip + 总 zip，路由无归属即 fail。
pub const SOLVER: &str = "yuheng.pack/2";

/// 5+1 交付包目录/zip 名（§4.4）
const PKG_OVERVIEW: &str = "00_总览";
const PKG_A: &str = "A_3D打印";
const PKG_B: &str = "B_采购工程件";
const PKG_C: &str = "C_其他件";
const PKG_D: &str = "D_装配教学";
const PKG_E: &str = "E_PCB打样";
const PKG_ALL: &[&str] = &[PKG_OVERVIEW, PKG_A, PKG_B, PKG_C, PKG_D, PKG_E];

/// 标准件/耗材词表：紧固件、销、卡扣、胶、泡棉/橡胶垫 → 归 B 包（D 包引用）
const STANDARD_WORDS: &[&str] = &[
    "螺钉", "螺栓", "螺母", "垫圈", "垫片", "销", "卡扣", "卡簧", "弹簧", "轴承", "密封",
    "胶", "胶带", "泡棉", "海绵", "橡胶", "标准件", "耗材", "紧固", "型材",
    "screw", "bolt", "nut", "washer", "pin", "clip", "spring", "bearing", "o-ring", "seal",
    "adhesive", "tape", "foam", "rubber", "fastener",
];

/// 外购功能件/总成词表：不能打印也不建议机加的外购件 → 归 C 包（逐件写原因 + 替代）
const OUTSOURCED_WORDS: &[&str] = &[
    "外购", "成品", "总成", "模组", "电池", "电芯", "电机", "舵机", "桨", "螺旋桨", "桨叶",
    "相机", "镜头", "屏幕", "显示", "液晶", "ips", "lcd", "oled", "瞄具", "接收机", "遥控",
    "图传", "天线", "风扇", "igbt", "电容", "传感器", "模块", "泵", "阀", "加热", "制冷",
    "battery", "motor", "servo", "camera", "lens", "sensor", "display", "screen",
    "prop", "propeller", "module", "fan", "pump", "valve",
];

/// PCB 裸板/打样板词表 → 归 E 包
const PCB_WORDS: &[&str] = &["pcb", "电路板", "板卡", "裸板"];

fn is_standard_hardware(text: &str) -> bool {
    has_word(text, STANDARD_WORDS)
}

fn is_outsourced_part(text: &str) -> bool {
    has_word(text, OUTSOURCED_WORDS)
}

fn is_pcb_part(text: &str) -> bool {
    has_word(text, PCB_WORDS)
}

/// 路由表（role×material×process×尺寸 已在 classify 中体现 → 这里按 process + 语义分到 A/B/C/E）。
/// 返回 None 表示无归属：打包必须 fail（不允许零件漏出交付包）。
fn route_part(proc: &str, text: &str) -> Option<&'static str> {
    match proc {
        "增材" => Some(PKG_A),
        "板材" | "机加" => Some(PKG_B),
        "采购" => {
            if is_pcb_part(text) {
                Some(PKG_E)
            } else if is_standard_hardware(text) {
                Some(PKG_B)
            } else if is_outsourced_part(text) {
                Some(PKG_C)
            } else {
                Some(PKG_B)
            }
        }
        _ => None,
    }
}

/// 从材料自由文本（如「7075-T6 阳极黑」「PA12 深灰」「1.3in IPS（外购）」）推断材料库条目。
fn mat_from_text(text: &str) -> Option<&'static lab::Mat> {
    let t = text.to_lowercase();
    if t.contains("7075") || t.contains("6061") || t.contains("铝合金") || t.contains("铝") {
        return lab::find_mat("aluminum6061");
    }
    if t.contains("不锈钢") || t.contains("304") || t.contains("钢") {
        return lab::find_mat("steel304");
    }
    if t.contains("钛") {
        return lab::find_mat("titanium_tc4");
    }
    if t.contains("碳纤") || t.contains("cfrp") {
        return lab::find_mat("cfrp");
    }
    if t.contains("pa12") || t.contains("尼龙") || t.contains("sls") {
        return lab::find_mat("pa12");
    }
    if t.contains("abs") || t.contains("聚碳酸酯") || t.contains("pc ") || t == "pc" || t.starts_with("pc") {
        return lab::find_mat("abs");
    }
    if t.contains("tpe") || t.contains("tpu") {
        return lab::find_mat("tpu95");
    }
    if t.contains("fr4") {
        return lab::find_mat("fr4");
    }
    if t.contains("泡棉") || t.contains("epp") {
        return lab::find_mat("epp_foam");
    }
    None
}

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
    // 外购总成/功能件与软胶类（PC-11 路由：外购功能件 → C，标准件/胶/垫 → B）
    "外购", "成品", "总成", "模组", "瞄具", "ips", "lcd", "igbt", "电容", "tpe", "包胶",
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

/// 强采购词（明确是买来的标准件/软胶/外购总成）：命中即压过材料与几何判定；
/// 避免 id 里的英文词（battery_latch / display_bezel / pcb_tray）把自制件误判成外购。
const STRONG_PURCHASE_WORDS: &[&str] = &[
    "螺钉", "螺栓", "螺母", "垫圈", "垫片", "销", "卡扣", "弹簧", "轴承", "密封", "胶", "胶带",
    "泡棉", "海绵", "橡胶", "标准件", "耗材", "紧固", "外购", "成品", "总成", "模组",
];

fn is_makeable_material(mid: &str) -> bool {
    matches!(
        mid,
        "pa12" | "abs" | "tpu95" | "aluminum6061" | "steel304" | "titanium_tc4" | "cfrp" | "fr4"
    )
}

struct Part {
    id: String,
    label: String,
    level: i64,
    parent: String,
    size_units: [f64; 3],
    volume_units3: f64,
    surface_area: f64,
    #[allow(dead_code)]
    triangles: f64,
    /// 部件材料原文（asset.json 的 material.name 或 gauss nodes[].material）
    mat_text: String,
    /// 显式路由提示（asset 里写 route/package；"unrouted" 表示故意不路由，用于测试无归属 fail）
    route_hint: String,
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
            let mat_text = p
                .get("material")
                .and_then(|m| m.get("name"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let route_hint = p
                .get("route")
                .or_else(|| p.get("deliverable_package"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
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
                mat_text,
                route_hint,
            });
        }
    } else if let Some(nodes) = meta.get("nodes").and_then(|n| n.as_arr()) {
        // gauss 式 asset.json：nodes[{name, material, bbox_mm:[[min],[max]]}]（单位 mm）
        for n in nodes {
            let id = n.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
            if id.is_empty() {
                continue;
            }
            let mut size = [0.0f64; 3];
            if let Some(bb) = n.get("bbox_mm").and_then(|b| b.as_arr()) {
                if bb.len() == 2 {
                    if let (Some(lo), Some(hi)) = (bb[0].as_arr(), bb[1].as_arr()) {
                        for i in 0..3 {
                            let a = lo.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
                            let b = hi.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
                            size[i] = (b - a).abs();
                        }
                    }
                }
            }
            let bbox_vol = size[0] * size[1] * size[2];
            // nodes 格式没有真实体积：按包围盒 × 0.35 等效实体率估算（只用于工艺判定，不进入几何声称）
            let vol = bbox_vol * 0.35;
            let area = 2.0 * (size[0] * size[1] + size[1] * size[2] + size[2] * size[0]) * 0.35;
            let mat_text = n.get("material").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let route_hint = n
                .get("route")
                .or_else(|| n.get("deliverable_package"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            out.push(Part {
                id: id.clone(),
                label: id,
                level: 1,
                parent: String::new(),
                size_units: size,
                volume_units3: vol,
                surface_area: area,
                triangles: 0.0,
                mat_text,
                route_hint,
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
    classify_geom(p, mat_id, scale, ab)
}

/// 纯几何+材料工艺判定（不查语义词表）：已知可制造材料且无强采购语义时使用。
fn classify_geom(p: &Part, mat_id: &str, scale: f64, ab: &Ability) -> (&'static str, String) {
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
    // 金属/板材类材料（7075/6061/钢/钛/碳纤/FR4）不按 3D 打印归类：几何只决定板/机加细分
    let force_machined = matches!(process_of_material(mat_id), Some("机加") | Some("板材"));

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
        if force_machined {
            why.push_str(&format!("；材料 {} 为金属/板材类，按机加外协路由", mat_id));
            return ("机加", why);
        }
        return (if ok { "增材" } else { "机加" }, why);
    }
    if force_machined {
        return ("机加", format!("块体：实体率 {:.2}；材料 {} 为金属/板材类，按机加外协路由", solidity, mat_id));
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

/* ---------------------- PC-18：D 包装配/拆卸教学自动生成 ---------------------- */

fn s_of<'a>(j: &'a Json, k: &str) -> &'a str {
    j.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

fn fn_of(j: &Json, k: &str) -> Option<f64> {
    j.get(k).and_then(|x| x.as_f64())
}

fn arr_str(j: &Json, k: &str) -> Vec<String> {
    j.get(k)
        .and_then(|x| x.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn step_title(st: &Json, dis: bool) -> String {
    let action = s_of(st, "action");
    let part = s_of(st, "part_name");
    let pid = s_of(st, "part_id");
    let jid = s_of(st, "joint_id");
    let jt = s_of(st, "joint_type");
    let p_txt = if part.is_empty() {
        pid.to_string()
    } else if pid.is_empty() || pid == part {
        part.to_string()
    } else {
        format!("{}（{}）", part, pid)
    };
    if !jid.is_empty() && action.contains("joint") {
        let verb = if dis { "拆卸连接" } else { "安装连接" };
        format!("{} {} {}", verb, jid, if jt.is_empty() { String::new() } else { format!("[{}/{}]", jt, p_txt) })
    } else if action.contains("part") {
        let verb = if dis { "取下零件" } else { "放置零件" };
        format!("{} {}", verb, p_txt)
    } else {
        action.to_string()
    }
}

fn render_step_md(st: &Json, dis: bool) -> String {
    let mut out = String::new();
    let no = fn_of(st, "step").unwrap_or(0.0) as i64;
    out.push_str(&format!("### 步骤 {} · {}\n\n", no, step_title(st, dis)));
    let action = s_of(st, "action");
    let jt = s_of(st, "joint_type");
    out.push_str(&format!("- 动作：`{}`", action));
    if !jt.is_empty() {
        out.push_str(&format!("（接头类型 `{}`）", jt));
    }
    let dir_txt = s_of(st, "direction_text");
    if !dir_txt.is_empty() && dir_txt != "—" {
        out.push_str(&format!("；方向 `{}`", dir_txt));
    }
    out.push('\n');
    let tool = s_of(st, "tool");
    if !tool.is_empty() {
        out.push_str(&format!("- 工具：`{}`\n", tool));
    }
    let mut params: Vec<String> = Vec::new();
    if let Some(t) = fn_of(st, "torque_nm") {
        if t > 0.0 {
            params.push(format!("扭矩 {:.2} N·m", t));
        }
    }
    if let Some(p) = fn_of(st, "preload_n") {
        if p > 0.0 {
            params.push(format!("预紧力 {:.0} N", p));
        }
    }
    if let Some(i) = fn_of(st, "interference_mm") {
        if i > 0.0 {
            params.push(format!("过盈量 {:.3} mm", i));
        }
    }
    if s_of(st, "joint_type") == "adhesive" {
        params.push("胶量：覆盖粘接面 80% 以上、无溢胶".into());
    }
    if !params.is_empty() {
        out.push_str(&format!("- 连接参数：{}\n", params.join("；")));
    }
    let fids = arr_str(st, "feature_ids");
    if !fids.is_empty() {
        out.push_str(&format!("- 对应特征：`{}`\n", fids.join("`、`")));
    }
    let deps = arr_str(st, "depends_on");
    if !deps.is_empty() {
        out.push_str(&format!("- 前置零件：`{}`\n", deps.join("`、`")));
    }
    let crit = arr_str(st, "criteria");
    out.push_str("- 可执行判据：\n");
    if crit.is_empty() {
        out.push_str("  - （缺少判据，不能作为教学步骤）\n");
    } else {
        for c in &crit {
            out.push_str(&format!("  - [ ] {}\n", c));
        }
    }
    let fails = arr_str(st, "failure_handling");
    if !fails.is_empty() {
        out.push_str("- 失败处理：\n");
        for f in &fails {
            out.push_str(&format!("  - {}\n", f));
        }
    }
    out.push('\n');
    out
}

/// 从 `assembly.plan.json` 自动生成 D 包教学（不手写模板步骤；每步都带可执行判据）。
///
/// 返回 `(装配教学 md, 拆卸教学 md, 爆炸图顺序 json, 机器可读判据 json)`。
pub fn build_teaching(asset: &str, plan: &Json, check: Option<&Json>) -> (String, String, Json, Json) {
    let asm_steps = plan
        .get("assembly")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let dis_steps = plan
        .get("disassembly")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let step_count = asm_steps.len();
    let check_line = match check {
        Some(c) => format!(
            "{}（pass={}）",
            s_of(c, "conclusion"),
            c.get("pass").and_then(|x| x.as_bool()).unwrap_or(false)
        ),
        None => "未找到 assembly.check.json（请先跑 assembly.check）".to_string(),
    };
    let header = format!(
        "# D 包 · {}\n\n> 自动生成来源：`assembly/assembly.plan.json`（PC-14 装配性门禁；不手写步骤）\n> 装配性门禁结论：{}\n> 步数：{} 步（拆卸为其严格逆序）\n\n",
        if asm_steps.is_empty() { "装配/拆卸教学" } else { "装配/拆卸教学" },
        check_line,
        step_count
    );
    let mut md = String::from(&format!("{}{}", header, ""));
    md = md.replace("# D 包 · 装配/拆卸教学", "# D 包 · 装配教学");
    md.push_str("## 装配步骤\n\n");
    if asm_steps.is_empty() {
        md.push_str("（`assembly.plan.json` 里没有装配步骤：可能装配图存在环或未生成计划）\n");
    }
    for st in &asm_steps {
        md.push_str(&render_step_md(st, false));
    }
    md.push_str("## 收尾核查\n\n");
    md.push_str("- [ ] 对照 `04_采购/采购清单.csv` 清点紧固件/销数量；\n");
    md.push_str("- [ ] 逐个接头复检扭矩/压入深度/贴合间隙（见上表判据）；\n");
    md.push_str("- [ ] 活动件（铰链/滑块）手动活动 3 次，无卡滞、无干涉。\n");

    let mut dmd = String::from(&format!("{}{}", header, ""));
    dmd = dmd.replace("# D 包 · 装配/拆卸教学", "# D 包 · 拆卸教学");
    dmd.push_str("> 拆卸顺序 = 装配顺序的严格逆序（先拆最后装的连接，再取零件）。\n\n");
    dmd.push_str("## 拆卸步骤\n\n");
    for st in &dis_steps {
        dmd.push_str(&render_step_md(st, true));
    }
    if dis_steps.is_empty() {
        dmd.push_str("（`assembly.plan.json` 里没有拆卸步骤）\n");
    }
    dmd.push_str("## 收尾核查\n\n");
    dmd.push_str("- [ ] 拆下的紧固件/销按 `part_id` 分类存放，避免混用；\n");
    dmd.push_str("- [ ] 复装前检查孔口/销孔无拉伤（目视 + 销可自由落入 H7 孔）。\n");

    let mut exploded = Json::obj();
    exploded.set("schema", Json::Str("yuheng.exploded@1".into()));
    exploded.set("asset", Json::Str(asset.to_string()));
    exploded.set(
        "order",
        plan.get("exploded_order").cloned().unwrap_or(Json::Arr(Vec::new())),
    );
    exploded.set("step_count", Json::Num(step_count as f64));
    let mut order_summary = Vec::new();
    for st in &asm_steps {
        let mut o = Json::obj();
        o.set("step", st.get("step").cloned().unwrap_or(Json::Null));
        o.set("action", Json::Str(s_of(st, "action").to_string()));
        if let Some(v) = st.get("part_id") {
            o.set("part_id", v.clone());
        }
        if let Some(v) = st.get("joint_id") {
            o.set("joint_id", v.clone());
        }
        order_summary.push(o);
    }
    exploded.set("sequence", Json::Arr(order_summary));

    let mut verify = Json::obj();
    verify.set("schema", Json::Str("yuheng.assembly.teaching@1".into()));
    verify.set("asset", Json::Str(asset.to_string()));
    verify.set("source", Json::Str("assembly/assembly.plan.json".into()));
    verify.set("pass", Json::Bool(matches!(check, Some(c) if c.get("pass").and_then(|x| x.as_bool()).unwrap_or(false))));
    verify.set("step_count", Json::Num(step_count as f64));
    verify.set("assembly", Json::Arr(asm_steps.clone()));
    verify.set("disassembly", Json::Arr(dis_steps.clone()));
    let mut all_crit = 0usize;
    let mut empty_crit = 0usize;
    for st in asm_steps.iter().chain(dis_steps.iter()) {
        let n = arr_str(st, "criteria").len();
        all_crit += n;
        if n == 0 {
            empty_crit += 1;
        }
    }
    verify.set("criteria_count", Json::Num(all_crit as f64));
    verify.set("steps_without_criteria", Json::Num(empty_crit as f64));
    (md, dmd, exploded, verify)
}

/* --------------------------- 5+1 交付包工具 --------------------------- */

fn zip_of(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut z = Zip::new();
    for (n, b) in files {
        z.add(n, b);
    }
    z.finish()
}

fn sort_files(files: &mut [(String, Vec<u8>)]) {
    files.sort_by(|a, b| a.0.cmp(&b.0));
}

fn manifest_text(files: &[(String, Vec<u8>)]) -> String {
    let mut s = String::new();
    for (n, b) in files {
        s.push_str(&format!("{}  {}\n", crate::skill::sha256_hex(b), n));
    }
    s
}

fn collect_dir_files(dir: &Path, prefix: &str) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return out,
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let nm = e.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() { nm.clone() } else { format!("{}/{}", prefix, nm) };
        if p.is_dir() {
            if rel.matches('/').count() < 3 {
                out.extend(collect_dir_files(&p, &rel));
            }
        } else if let Ok(b) = fs::read(&p) {
            out.push((rel, b));
        }
    }
    out
}

/// C 包每件必须写「不能打印/不建议机加的原因 + 替代」
fn c_reason(label: &str, text: &str) -> String {
    if has_word(text, &["瞄具", "镜头", "相机", "屏幕", "显示", "液晶", "ips", "lcd", "oled"]) {
        format!("{} 为外购光学/显示模组：含原厂标定与光学装配工艺，自制无法保证精度与一致性", label)
    } else if has_word(text, &["电池", "电芯", "battery"]) {
        format!("{} 为外购电池/电芯：涉及电芯一致性、BMS 保护与运输合规（UN38.3），不建议自制", label)
    } else if has_word(text, &["igbt", "电容", "电机", "模块", "传感器", "风扇", "模组", "总成"]) {
        format!("{} 为外购电子/机电功能件：含专有封装与校准，自制成品率与可靠性不可控", label)
    } else {
        format!("{} 为外购功能件/总成：不适合 3D 打印或机加，自制不经济且难保证功能", label)
    }
}

fn c_alternative(label: &str, text: &str) -> String {
    if has_word(text, &["瞄具", "镜头", "相机", "屏幕", "显示", "液晶", "ips", "lcd", "oled"]) {
        format!("{} 按规格书型号采购，到货做来料检验（接口/公差/显示/标定）；缺货选同规格替代并复校安装接口", label)
    } else if has_word(text, &["电池", "电芯", "battery"]) {
        format!("{} 按电压/容量/接口采购带保护板的成品包，索取 UN38.3 资料", label)
    } else if has_word(text, &["igbt", "电容", "电机", "模块", "传感器", "风扇", "模组", "总成"]) {
        format!("{} 按型号采购现货，核对额定值/降额曲线/接口尺寸；替代料需重跑热与电气校核", label)
    } else {
        format!("{} 按 BOM 型号外购成品件；缺货时选同安装接口替代件并复核尺寸链", label)
    }
}

struct PkgOut {
    name: &'static str,
    zip_name: String,
    files: Vec<(String, Vec<u8>)>,
    zip_bytes: Vec<u8>,
    zip_sha: String,
    parts: usize,
}

fn finish_pkg(
    dir: &Path,
    sku: &str,
    version: &str,
    name: &'static str,
    mut files: Vec<(String, Vec<u8>)>,
    parts: usize,
) -> Result<PkgOut, ToolError> {
    sort_files(&mut files);
    let man = manifest_text(&files);
    files.push(("manifest.sha256".into(), man.into_bytes()));
    let z = zip_of(&files);
    let zip_name = format!("{}-{}-{}.zip", sku, name, version);
    fs::write(dir.join(&zip_name), &z).map_err(|e| lab::err("io", format!("写 ZIP 失败: {}", e)))?;
    let zip_sha = crate::skill::sha256_hex(&z);
    Ok(PkgOut { name, zip_name, files, zip_bytes: z, zip_sha, parts })
}

/* --------------------------- BOM 价格与成本（PC-45，bom.line@1） --------------------------- */

#[derive(Clone, Debug)]
struct BomPrice {
    qty: f64,
    unit_price: Option<f64>,
    subtotal: Option<f64>,
    supplier: Option<String>,
    sku: Option<String>,
    moq: Option<f64>,
    lead_time: Option<String>,
    price_source: String,
    quote_status: String,
    price_updated_at: String,
    url: Option<String>,
    alternatives: String,
}

struct Pricing {
    currency: String,
    updated_at: String,
    filament_per_kg: Vec<(String, f64)>,
    standard_default: f64,
    standard_rules: Vec<(String, f64)>,
    cnc_default_cm3: f64,
    cnc_rules: Vec<(String, f64)>,
    cnc_floor_cny: f64,
    print_hour_cny: f64,
    outsourced_default: f64,
    outsourced_rules: Vec<(String, f64)>,
    pcb_sample_cny: f64,
    disclaimer: String,
}

fn _jf(v: &Json, key: &str, default: f64) -> f64 {
    v.get(key).and_then(|x| x.as_f64()).unwrap_or(default)
}
fn _js(v: &Json, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}
fn _rules(v: &Json, key: &str) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    if let Some(arr) = v.get(key).and_then(|x| x.as_arr()) {
        for it in arr {
            if let Some(o) = it.as_obj() {
                let field = |name: &str| {
                    o.iter()
                        .find(|(k, _)| k == name)
                        .map(|(_, v)| v.clone())
                };
                let k = field("match")
                    .and_then(|x| x.as_str().map(|s| s.to_string()))
                    .unwrap_or_default()
                    .to_lowercase();
                let p = field("price").and_then(|x| x.as_f64()).unwrap_or(0.0);
                if !k.is_empty() {
                    out.push((k, p));
                }
            }
        }
    }
    out
}
fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

impl Pricing {
    fn load(root: &Path) -> Pricing {
        let mut pr = Pricing {
            currency: "CNY".into(),
            updated_at: "2026-12-16".into(),
            filament_per_kg: vec![
                ("pa12".into(), 320.0), ("abs".into(), 110.0), ("petg".into(), 120.0),
                ("tpu95".into(), 260.0), ("默认".into(), 150.0),
            ],
            standard_default: 1.0,
            standard_rules: vec![
                ("膨胀螺栓".into(), 2.5), ("螺栓".into(), 0.8), ("螺钉".into(), 0.4),
                ("螺母".into(), 0.3), ("销".into(), 2.0), ("卡扣".into(), 1.0),
                ("密封".into(), 4.0), ("胶".into(), 6.0), ("泡棉".into(), 3.0),
                ("橡胶".into(), 3.0), ("轴承".into(), 6.0), ("弹簧".into(), 1.5),
            ],
            cnc_default_cm3: 0.8,
            cnc_rules: vec![
                ("不锈钢".into(), 1.0), ("钢".into(), 0.9), ("铝".into(), 0.7),
                ("碳纤".into(), 1.5), ("钛".into(), 2.2), ("碳纤".into(), 1.5),
            ],
            cnc_floor_cny: 35.0,
            print_hour_cny: 6.0,
            outsourced_default: 100.0,
            outsourced_rules: vec![
                ("瞄具".into(), 180.0), ("显示".into(), 45.0), ("屏".into(), 45.0),
                ("电池".into(), 280.0), ("igbt".into(), 60.0), ("电容".into(), 18.0),
                ("电机".into(), 35.0), ("相机".into(), 120.0), ("镜头".into(), 120.0),
                ("风扇".into(), 20.0), ("传感器".into(), 30.0), ("模块".into(), 60.0),
            ],
            pcb_sample_cny: 120.0,
            disclaimer: "全部价格为参考估价（quote_status=estimated），未向供应商询价，不含税/运费/加工损耗/失败废料，不作为报价或采购承诺；下单前须逐项询价并回填 supplier/sku/unit_price/quote_status=quoted/price_updated_at/url。".into(),
        };
        let path = root.join("config").join("pricing.json");
        if let Ok(txt) = fs::read_to_string(&path) {
            if let Ok(v) = json::parse(txt.trim_start_matches('\u{feff}')) {
                let c = _js(&v, "currency");
                if !c.is_empty() {
                    pr.currency = c;
                }
                let u = _js(&v, "updated_at");
                if !u.is_empty() {
                    pr.updated_at = u;
                }
                pr.standard_default = _jf(&v, "standard_default", pr.standard_default);
                pr.cnc_default_cm3 = _jf(&v, "cnc_default_cm3", pr.cnc_default_cm3);
                pr.cnc_floor_cny = _jf(&v, "cnc_floor_cny", pr.cnc_floor_cny);
                pr.print_hour_cny = _jf(&v, "print_hour_cny", pr.print_hour_cny);
                pr.outsourced_default = _jf(&v, "outsourced_default", pr.outsourced_default);
                pr.pcb_sample_cny = _jf(&v, "pcb_sample_cny", pr.pcb_sample_cny);
                let d = _js(&v, "disclaimer");
                if !d.is_empty() {
                    pr.disclaimer = d;
                }
                let sr = _rules(&v, "standard_rules");
                if !sr.is_empty() {
                    pr.standard_rules = sr;
                }
                let cr = _rules(&v, "cnc_rules");
                if !cr.is_empty() {
                    pr.cnc_rules = cr;
                }
                let orr = _rules(&v, "outsourced_rules");
                if !orr.is_empty() {
                    pr.outsourced_rules = orr;
                }
                if let Some(o) = v.get("filament_per_kg").and_then(|x| x.as_obj()) {
                    let mut vv = Vec::new();
                    for (k, val) in o.iter() {
                        if let Some(x) = val.as_f64() {
                            vv.push((k.to_lowercase(), x));
                        }
                    }
                    if !vv.is_empty() {
                        pr.filament_per_kg = vv;
                    }
                }
            }
        }
        pr
    }
    fn rule_price(rules: &[(String, f64)], text: &str, default: f64) -> f64 {
        let t = text.to_lowercase();
        let mut best: Option<(usize, f64)> = None;
        for (k, p) in rules {
            if t.contains(k) {
                let len = k.chars().count();
                if best.map(|(bl, _)| len > bl).unwrap_or(true) {
                    best = Some((len, *p));
                }
            }
        }
        best.map(|(_, p)| p).unwrap_or(default)
    }
    fn filament_price(&self, mat_label: &str) -> f64 {
        let t = mat_label.to_lowercase();
        for (k, p) in &self.filament_per_kg {
            if t.contains(k) {
                return *p;
            }
        }
        for (k, p) in &self.filament_per_kg {
            if k.contains("默认") {
                return *p;
            }
        }
        150.0
    }
}

fn apply_price_override(mut b: BomPrice, ov: &Json) -> BomPrice {
    if let Some(x) = ov.get("unit_price").and_then(|x| x.as_f64()) {
        b.unit_price = Some(round2(x));
    }
    if let Some(x) = ov.get("supplier").and_then(|x| x.as_str()) {
        if !x.trim().is_empty() {
            b.supplier = Some(x.trim().to_string());
        }
    }
    if let Some(x) = ov.get("sku").and_then(|x| x.as_str()) {
        if !x.trim().is_empty() {
            b.sku = Some(x.trim().to_string());
        }
    }
    if let Some(x) = ov.get("quote_status").and_then(|x| x.as_str()) {
        if !x.trim().is_empty() {
            b.quote_status = x.trim().to_lowercase();
        }
    }
    if let Some(x) = ov.get("price_source").and_then(|x| x.as_str()) {
        if !x.trim().is_empty() {
            b.price_source = x.trim().to_string();
        }
    }
    if let Some(x) = ov.get("price_updated_at").and_then(|x| x.as_str()) {
        if !x.trim().is_empty() {
            b.price_updated_at = x.trim().to_string();
        }
    }
    if let Some(x) = ov.get("url").and_then(|x| x.as_str()) {
        if !x.trim().is_empty() {
            b.url = Some(x.trim().to_string());
        }
    }
    if let Some(x) = ov.get("moq").and_then(|x| x.as_f64()) {
        b.moq = Some(x);
    }
    if let Some(x) = ov.get("lead_time") {
        b.lead_time = x.as_str().map(|s| s.to_string()).or_else(|| x.as_f64().map(|n| format!("{:.0}", n)));
    }
    if let Some(x) = ov.get("alternatives") {
        if let Some(s) = x.as_str() {
            b.alternatives = s.to_string();
        } else if let Some(arr) = x.as_arr() {
            b.alternatives = arr.iter().filter_map(|i| i.as_str()).collect::<Vec<_>>().join("；");
        }
    }
    b.subtotal = b.unit_price.map(|u| round2(u * b.qty));
    b
}

fn bom_line_json(p: &Part, name: &str, pkg: &str, b: &BomPrice, currency: &str) -> Json {
    let mut o = Json::obj();
    o.set("ref", Json::Str(p.id.clone()));
    o.set("name", Json::Str(name.to_string()));
    o.set("package", Json::Str(pkg.to_string()));
    o.set("qty", Json::Num(b.qty));
    match b.unit_price { Some(x) => o.set("unit_price", Json::Num(x)), None => o.set("unit_price", Json::Null) };
    match b.subtotal { Some(x) => o.set("subtotal", Json::Num(x)), None => o.set("subtotal", Json::Null) };
    o.set("currency", Json::Str(currency.to_string()));
    match &b.supplier { Some(s) => o.set("supplier", Json::Str(s.clone())), None => o.set("supplier", Json::Null) };
    match &b.sku { Some(s) => o.set("sku", Json::Str(s.clone())), None => o.set("sku", Json::Null) };
    match b.moq { Some(x) => o.set("moq", Json::Num(x)), None => o.set("moq", Json::Null) };
    match &b.lead_time { Some(s) => o.set("lead_time", Json::Str(s.clone())), None => o.set("lead_time", Json::Null) };
    o.set("price_source", Json::Str(b.price_source.clone()));
    o.set("quote_status", Json::Str(b.quote_status.clone()));
    o.set("price_updated_at", Json::Str(b.price_updated_at.clone()));
    match &b.url { Some(s) => o.set("url", Json::Str(s.clone())), None => o.set("url", Json::Null) };
    o.set("alternatives", Json::Str(b.alternatives.clone()));
    o
}

/// `asset.pack`（PC-11/PC-45）：5+1 交付包（00_总览 + A/B/C/D/E），每包独立 zip + 总 zip；
/// 路由表无归属零件直接 fail；每包带 manifest.sha256；BOM 行带 bom.line@1 价格字段与成本汇总。
pub fn run(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let asset = lab::arg(args, "asset")
        .ok_or_else(|| lab::err("usage", "缺少 asset（deliverables/<name>）"))?
        .to_string();
    let dir = lab::asset_dir(root, &asset)?;
    let meta = lab::read_asset(root, &asset)?;
    let is_mm = meta
        .get("units")
        .and_then(|x| x.as_str())
        .map(|s| s.eq_ignore_ascii_case("mm"))
        .unwrap_or(false);
    // 单位换算：gauss 式 asset 用 mm（1 单位 = 1 mm），其余按 1 资产单位 = scale 米（默认 0.1）
    let scale = if is_mm { 0.001 } else { lab::num_arg(args, "scale", 0.1).max(1e-6) };
    let material = lab::arg(args, "material").unwrap_or("pa12").to_string();
    let mat = lab::find_mat(&material);
    let mat_label = mat.map(|m| m.name).unwrap_or("未指定材料");
    let density = mat.map(|m| m.rho).unwrap_or(1200.0);
    let ab = ability(root);
    let version_raw = lab::arg(args, "version").unwrap_or("v1").trim().to_string();
    let version = if version_raw.starts_with('v') { version_raw } else { format!("v{}", version_raw) };

    let name = meta
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or(&asset)
        .to_string();
    let sku = meta
        .get("sku")
        .and_then(|x| x.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&asset)
        .to_string();
    let parts = read_parts(&meta);
    if parts.is_empty() {
        return Err(lab::err("empty", "asset.json 里没有 parts/nodes，无法生成交付包"));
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

    // PC-45：参考价表（config/pricing.json，缺省用内置参考价）+ 逐件询价覆盖（deliverables/<name>/bom_prices.json）
    let pricing = Pricing::load(root);
    let mut price_overrides: HashMap<String, Json> = HashMap::new();
    if let Ok(txt) = fs::read_to_string(dir.join("bom_prices.json")) {
        if let Ok(v) = json::parse(txt.trim_start_matches('\u{feff}')) {
            if let Some(obj) = v.as_obj() {
                let lines_obj = v.get("lines").and_then(|x| x.as_obj()).unwrap_or(obj);
                for (k, val) in lines_obj.iter() {
                    if k == "schema" || k == "note" || k == "lines" {
                        continue;
                    }
                    if val.as_obj().is_some() {
                        price_overrides.insert(k.clone(), val.clone());
                    }
                }
            }
        }
    }

    // 工艺分类 + 路由表（role×material×process×尺寸 → A/B/C/E）；无归属即 fail
    struct Row {
        p: Part,
        proc: &'static str,
        pkg: &'static str,
        why: String,
        text: String,
        mat: Option<&'static lab::Mat>,
        mat_label_eff: String,
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut unrouted: Vec<String> = Vec::new();
    for p in parts {
        let mut text = format!("{} {}", p.id, p.label).to_lowercase();
        if !p.mat_text.is_empty() {
            text.push(' ');
            text.push_str(&p.mat_text.to_lowercase());
        }
        let pm = mat_map
            .get(&p.id)
            .or_else(|| mat_map.get(&p.label))
            .copied()
            .or(mat_default)
            .or_else(|| mat_from_text(&p.mat_text));
        let hint = p.route_hint.trim().to_lowercase();
        let geo_invalid = p.volume_units3 <= 0.0 || p.size_units.iter().any(|v| *v <= 0.0);
        let mat_known = pm.is_some() || mat_from_text(&p.mat_text).is_some();
        if hint == "unrouted" || hint == "?" || hint == "none"
            || (geo_invalid && !mat_known && p.mat_text.trim().is_empty() && !has_word(&text, PURCHASE_WORDS))
        {
            unrouted.push(format!("{}/{}", p.id, p.label));
            continue;
        }
        let class_mat = pm.map(|m| m.id).unwrap_or(&material);
        let mat_is_printable = matches!(class_mat, "pa12" | "abs" | "tpu95");
        // PCB 板信号：只有非打印类材料（FR4/未知）且文本含 pcb/电路板 才算 PCB；
        // 避免 pcb_tray（打印托盘）被 id 里的 pcb 误路由到 E 包。
        let pcb_signal = is_pcb_part(&text) && !mat_is_printable;
        let strong_purchase = has_word(&text, STRONG_PURCHASE_WORDS) || pcb_signal;
        let makeable = is_makeable_material(class_mat);
        let (proc, why) = if makeable && !strong_purchase {
            // 已知可制造材料且没有强采购语义：按几何+材料判工艺（不被 id 里的英文词误伤）
            classify_geom(&p, class_mat, scale, &ab)
        } else {
            classify(&p, &text, class_mat, scale, &ab)
        };
        let pkg = match route_part(proc, &text) {
            Some(x) => x,
            None => {
                unrouted.push(format!("{}/{}", p.id, p.label));
                continue;
            }
        };
        let mat_label_eff = pm
            .map(|m| m.name.to_string())
            .unwrap_or_else(|| {
                if p.mat_text.trim().is_empty() { "未指定材料".to_string() } else { p.mat_text.clone() }
            });
        rows.push(Row { p, proc, pkg, why, text, mat: pm, mat_label_eff });
    }
    if !unrouted.is_empty() {
        return Err(lab::err(
            "unrouted",
            format!(
                "存在未路由到 A/B/C/E 的零件（无归属零件，拒绝打包）：{}",
                unrouted.join("、")
            ),
        ));
    }

    // 各包文件与计数
    let mut a_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut a_cost_total: f64 = 0.0;
    let mut b_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut c_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut d_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut e_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut proc_counts: HashMap<&str, usize> = HashMap::new();
    let mut warn: Vec<String> = Vec::new();

    // ---------------- A_3D打印 ----------------
    let a_rows: Vec<&Row> = rows.iter().filter(|r| r.pkg == PKG_A).collect();
    let mut add_csv = String::from("部位,编号,层级,数量,材料,材料来源,尺寸mm,层高mm,填充%,壁数,支撑,耗材g,线长m,打印时长h,依据\n");
    let mut filament_by_mat: HashMap<String, f64> = HashMap::new();
    let mut unmapped: Vec<String> = Vec::new();
    for r in a_rows.iter() {
        *counts.entry(PKG_A).or_insert(0) += 1;
        *proc_counts.entry("增材").or_insert(0) += 1;
        let rm = r.mat.or(mat);
        let rlabel = rm.map(|m| m.name).unwrap_or(&r.mat_label_eff);
        let rdensity = rm.map(|m| m.rho).unwrap_or(density);
        if r.mat.is_none() {
            unmapped.push(format!("{}/{}", r.p.id, r.p.label));
        }
        let (layer, infill, walls, hint) = print_params(&r.p, scale, rlabel);
        let v = r.p.volume_units3 * scale * scale * scale;
        let g = v * rdensity * (infill / 100.0 * 0.7 + 0.3) * 1000.0;
        let len = g / 1000.0 / 1240.0 / (std::f64::consts::PI * 0.875 * 0.875 * 1e-6);
        let hours = v * 1e9 / 8.0 / 3600.0;
        a_cost_total += g / 1000.0 * pricing.filament_price(rlabel) + hours * pricing.print_hour_cny;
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
            if r.mat.is_some() { "逐件映射" } else { "材料库/原文推断" },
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
    if !a_rows.is_empty() {
        a_files.push(("零件与打印参数.csv".into(), add_csv.into_bytes()));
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
        a_files.push(("耗材清单.csv".into(), consum.into_bytes()));
    }

    // 从装配体 GLB 拆出每个打印件的独立 STL（没有就明确告警，不造几何）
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
    if let Some(gp) = &glb_path {
        match glb::read_pieces(gp) {
            Ok(pieces) => {
                for r in a_rows.iter() {
                    let hit = pieces.iter().find(|pc| {
                        let n = &pc.name;
                        n == &r.p.id || n == &r.p.label || n.contains(&r.p.label) || n.contains(&r.p.id)
                    });
                    match hit {
                        Some(pc) => {
                            let fname = format!("{}_{}.stl", glb::safe_name(&r.p.label), r.p.id);
                            a_files.push((format!("分件STL/{}", fname), glb::stl_bytes(pc)));
                            stl_made += 1;
                        }
                        None => stl_missing.push(format!("{}/{}", r.p.id, r.p.label)),
                    }
                }
            }
            Err(e) => warn.push(format!("装配体 GLB 解析失败：{}", e)),
        }
    } else {
        for r in a_rows.iter() {
            stl_missing.push(format!("{}/{}", r.p.id, r.p.label));
        }
    }
    if stl_made > 0 {
        let mut idx = String::from("部位,编号,分件STL\n");
        for r in a_rows.iter() {
            if !stl_missing.iter().any(|m| m.starts_with(&format!("{}/", r.p.id))) {
                idx.push_str(&format!(
                    "{},{},{}_{}.stl\n",
                    csv_escape(&r.p.label),
                    r.p.id,
                    glb::safe_name(&r.p.label),
                    r.p.id
                ));
            }
        }
        a_files.push(("分件STL/index.csv".into(), idx.into_bytes()));
    }
    if !stl_missing.is_empty() {
        warn.push(format!(
            "{} 个打印件没有独立 STL（装配体里找不到对应节点或没有 GLB）：{}",
            stl_missing.len(),
            stl_missing.iter().take(6).cloned().collect::<Vec<_>>().join("、")
        ));
    }
    // 根目录现成 STL 一并归 A（整机参考/分件参考）
    for cand in ["drone_assembled.stl", "assembled.stl"] {
        let p = dir.join(cand);
        if let Ok(b) = fs::read(&p) {
            a_files.push(("整机参考.stl".into(), b));
            break;
        }
    }
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let pth = e.path();
            if pth.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("stl")).unwrap_or(false) {
                let fname = pth.file_name().unwrap_or_default().to_string_lossy().to_string();
                if fname != "整机参考.stl" && !a_files.iter().any(|(n, _)| n.ends_with(&fname)) {
                    if let Ok(b) = fs::read(&pth) {
                        a_files.push((format!("分件参考/{}", fname), b));
                    }
                }
            }
        }
    }
    let a_md = format!(
        "# A_3D打印包\n\n- 资产：{}（{}）\n- 打印件：{} 件；已拆出分件 STL：{} 件\n\n## 文件\n- `零件与打印参数.csv`：逐件材料/尺寸/层高/填充/支撑/耗材/工时估算\n- `耗材清单.csv`：按材料汇总\n- `分件STL/`：从装配体 GLB 拆出的独立打印件（没有则明确告警）\n\n## 边界\n- 打印时长与耗材为体积估算，未切片、未上机；实际受摆放、支撑、机器影响。\n- 未打印、未做首件实测。\n",
        name, asset, a_rows.len(), stl_made
    );
    a_files.push(("README.md".into(), a_md.into_bytes()));

    // ---------------- B_采购工程件 ----------------
    let b_rows: Vec<&Row> = rows.iter().filter(|r| r.pkg == PKG_B).collect();
    let mut buy_csv = String::from("包内类别,部位,编号,层级,数量,类型,型号或材料,依据,供应商,供应商料号,单价(CNY),小计(CNY),起订量,交期(天),价格来源,报价状态,更新时间,链接,替代方案\n");
    let mut b_bom_lines: Vec<Json> = Vec::new();
    let mut b_cost_total = 0.0f64;
    let mut b_quoted_n = 0usize;
    let mut b_estimated_n = 0usize;
    let mut cost_check_errors: Vec<String> = Vec::new();
    for r in b_rows.iter() {
        *counts.entry(PKG_B).or_insert(0) += 1;
        *proc_counts.entry(r.proc).or_insert(0) += 1;
        let (kind, cat) = if r.proc == "采购" {
            ("标准件/外购件", "B_采购工程件·采购")
        } else if r.proc == "板材" {
            ("板材件", "B_采购工程件·板材")
        } else {
            ("机加件", "B_采购工程件·机加")
        };
        let spec = if r.mat.is_some() || !r.p.mat_text.trim().is_empty() {
            r.mat_label_eff.clone()
        } else {
            "待定规格（按图纸/装配要求确认）".to_string()
        };
        let est = if r.proc == "采购" {
            Pricing::rule_price(&pricing.standard_rules, &r.text, pricing.standard_default)
        } else {
            let vol_cm3 = r.p.volume_units3 * scale * scale * scale * 1e6;
            let rate = Pricing::rule_price(&pricing.cnc_rules, &r.mat_label_eff, pricing.cnc_default_cm3);
            (vol_cm3 * rate).max(pricing.cnc_floor_cny)
        };
        let mut bl = BomPrice {
            qty: 1.0,
            unit_price: Some(round2(est)),
            subtotal: Some(round2(est)),
            supplier: None,
            sku: None,
            moq: None,
            lead_time: None,
            price_source: if r.proc == "采购" {
                "参考价档位（未询价；标准件按词表估价）".into()
            } else {
                "体积×材料档位估算（未询价；不含编程/装夹）".into()
            },
            quote_status: "estimated".into(),
            price_updated_at: pricing.updated_at.clone(),
            url: None,
            alternatives: String::new(),
        };
        if let Some(ov) = price_overrides.get(&r.p.id) {
            bl = apply_price_override(bl, ov);
        }
        let subtotal = bl.subtotal.unwrap_or(0.0);
        b_cost_total += subtotal;
        if bl.quote_status == "quoted" {
            b_quoted_n += 1;
            if bl.unit_price.is_none() || bl.supplier.as_deref().unwrap_or("").trim().is_empty() {
                cost_check_errors.push(format!("{} 标为 quoted 但缺 unit_price 或 supplier", r.p.id));
            }
        } else {
            b_estimated_n += 1;
        }
        let dash = |s: &Option<String>| s.clone().unwrap_or_else(|| "—".to_string());
        buy_csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{:.2},{:.2},{},{},{},{},{},{},{}\n",
            cat,
            csv_escape(&r.p.label),
            r.p.id,
            r.p.level,
            1,
            kind,
            csv_escape(&spec),
            csv_escape(&r.why),
            csv_escape(&dash(&bl.supplier)),
            csv_escape(&dash(&bl.sku)),
            bl.unit_price.unwrap_or(0.0),
            subtotal,
            bl.moq.map(|x| format!("{:.0}", x)).unwrap_or_else(|| "—".into()),
            csv_escape(&dash(&bl.lead_time)),
            csv_escape(&bl.price_source),
            csv_escape(&bl.quote_status),
            csv_escape(&bl.price_updated_at),
            csv_escape(&dash(&bl.url)),
            csv_escape(&bl.alternatives)
        ));
        b_bom_lines.push(bom_line_json(&r.p, &r.p.label, PKG_B, &bl, &pricing.currency));
    }
    b_cost_total = round2(b_cost_total);
    if !b_rows.is_empty() {
        b_files.push(("采购清单.csv".into(), buy_csv.into_bytes()));
        let mut bom_doc = Json::obj();
        bom_doc.set("schema", Json::Str("yuheng/bom@1".into()));
        bom_doc.set("asset", Json::Str(asset.clone()));
        bom_doc.set("currency", Json::Str(pricing.currency.clone()));
        bom_doc.set("lines", Json::Arr(b_bom_lines.clone()));
        b_files.push(("采购清单.bom.json".into(), bom_doc.to_pretty().into_bytes()));
    }
    let mut mach_csv = String::from("工艺,部位,编号,层级,数量,材料,尺寸mm,依据\n");
    let mut board_cnt = 0usize;
    let mut mills_cnt = 0usize;
    for r in b_rows.iter().filter(|r| r.proc == "板材" || r.proc == "机加") {
        if r.proc == "板材" {
            board_cnt += 1;
        } else {
            mills_cnt += 1;
        }
        let s = r.p.size_units;
        let mut d = [s[0].abs() * scale, s[1].abs() * scale, s[2].abs() * scale];
        d.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        mach_csv.push_str(&format!(
            "{},{},{},{},{},{},{:.0}×{:.0}×{:.0},{}\n",
            r.proc,
            csv_escape(&r.p.label),
            r.p.id,
            r.p.level,
            1,
            csv_escape(&r.mat_label_eff),
            s[0].abs() * scale * 1000.0,
            s[1].abs() * scale * 1000.0,
            s[2].abs() * scale * 1000.0,
            csv_escape(&r.why)
        ));
    }
    if board_cnt + mills_cnt > 0 {
        b_files.push(("板材与机加清单.csv".into(), mach_csv.into_bytes()));
    }
    let mut step_n = 0usize;
    let step_dir = dir.join("step_parts");
    if let Ok(rd) = fs::read_dir(&step_dir) {
        for e in rd.flatten() {
            let pth = e.path();
            if pth.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("step")).unwrap_or(false) {
                if let Ok(b) = fs::read(&pth) {
                    let fname = pth.file_name().unwrap_or_default().to_string_lossy().to_string();
                    b_files.push((format!("分件STEP/{}", fname), b));
                    step_n += 1;
                }
            }
        }
    }
    let b_md = format!(
        "# B_采购工程件包\n\n- 资产：{}（{}）\n- 采购/外协件：{} 件（机加 {} · 板材 {} · 标准件/其他采购 {}）\n- 分件 STEP：{} 个\n\n## 文件\n- `采购清单.csv`：全部 B 类件（标准件/紧固件/销/卡扣/胶、板材、机加外协），含供应商/单价/价格来源/报价状态/更新时间（bom.line@1）\n- `采购清单.bom.json`：机器可读 BOM 行（bom.line@1）\n- `成本汇总.md`：A/B/C/E 参考小计 + 未询价项 + 免责声明 + 一致性校验\n- `板材与机加清单.csv`：板材/机加件尺寸、材料与工艺依据\n- `分件STEP/`：随资产提供的分件 STEP（无则为空）\n\n## 边界\n- 价格全部为**参考估价（quote_status=estimated）**，未向供应商询价，不含税/运费/损耗；不得把估算写成 quoted。\n- 本包由资产数据自动生成，不是可直接投产的工程图：无配合公差、无螺纹孔、无表面处理要求。\n",
        name, asset, b_rows.len(), mills_cnt, board_cnt,
        b_rows.len().saturating_sub(mills_cnt + board_cnt), step_n
    );
    b_files.push(("README.md".into(), b_md.into_bytes()));

    // ---------------- C_其他件 ----------------
    let c_rows: Vec<&Row> = rows.iter().filter(|r| r.pkg == PKG_C).collect();
    let mut c_csv = String::from("部位,编号,层级,数量,名称或规格,类型,不能打印/不建议机加的原因,替代方案,供应商,单价(CNY),小计(CNY),价格来源,报价状态,更新时间\n");
    let mut c_md = format!("# C_其他件包\n\n- 资产：{}（{}）\n- 外购功能件/总成：{} 件\n\n> 口径：不能打印、也不建议机加的外购件，逐件写明「原因 + 替代」。\n\n", name, asset, c_rows.len());
    let mut c_bom_lines: Vec<Json> = Vec::new();
    let mut c_cost_total = 0.0f64;
    let mut c_quoted_n = 0usize;
    let mut c_estimated_n = 0usize;
    for r in c_rows.iter() {
        *counts.entry(PKG_C).or_insert(0) += 1;
        *proc_counts.entry("采购").or_insert(0) += 1;
        let reason = c_reason(&r.p.label, &r.text);
        let alt = c_alternative(&r.p.label, &r.text);
        let spec = if r.p.mat_text.trim().is_empty() { r.mat_label_eff.clone() } else { r.p.mat_text.clone() };
        let est = Pricing::rule_price(&pricing.outsourced_rules, &r.text, pricing.outsourced_default);
        let mut bl = BomPrice {
            qty: 1.0,
            unit_price: Some(round2(est)),
            subtotal: Some(round2(est)),
            supplier: None,
            sku: None,
            moq: None,
            lead_time: None,
            price_source: "外购功能件参考价档位（未询价）".into(),
            quote_status: "estimated".into(),
            price_updated_at: pricing.updated_at.clone(),
            url: None,
            alternatives: alt.clone(),
        };
        if let Some(ov) = price_overrides.get(&r.p.id) {
            bl = apply_price_override(bl, ov);
        }
        let subtotal = bl.subtotal.unwrap_or(0.0);
        c_cost_total += subtotal;
        if bl.quote_status == "quoted" {
            c_quoted_n += 1;
            if bl.unit_price.is_none() || bl.supplier.as_deref().unwrap_or("").trim().is_empty() {
                cost_check_errors.push(format!("{} 标为 quoted 但缺 unit_price 或 supplier", r.p.id));
            }
        } else {
            c_estimated_n += 1;
        }
        let dash = |s: &Option<String>| s.clone().unwrap_or_else(|| "—".to_string());
        c_csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{:.2},{:.2},{},{},{}\n",
            csv_escape(&r.p.label),
            r.p.id,
            r.p.level,
            1,
            csv_escape(&spec),
            "外购功能件/总成",
            csv_escape(&reason),
            csv_escape(&alt),
            csv_escape(&dash(&bl.supplier)),
            bl.unit_price.unwrap_or(0.0),
            subtotal,
            csv_escape(&bl.price_source),
            csv_escape(&bl.quote_status),
            csv_escape(&bl.price_updated_at)
        ));
        c_bom_lines.push(bom_line_json(&r.p, &r.p.label, PKG_C, &bl, &pricing.currency));
        c_md.push_str(&format!("- **{}**（`{}`）：{}\n  - 替代：{}\n  - 参考价：{:.2} {}（{}；{}）\n",
            r.p.label, r.p.id, reason, alt, bl.unit_price.unwrap_or(0.0), pricing.currency,
            bl.price_source, bl.quote_status));
    }
    c_cost_total = round2(c_cost_total);
    if c_rows.is_empty() {
        c_md.push_str("（本资产没有 C 类件）\n");
    } else {
        c_files.push(("其他件清单.csv".into(), c_csv.into_bytes()));
    }
    c_files.push(("README.md".into(), c_md.into_bytes()));

    // ---------------- D_装配教学 ----------------
    let plan_src = dir.join("assembly").join("assembly.plan.json");
    let (teach_md, dis_md, exploded, verify, plan_is_real) = match fs::read_to_string(&plan_src)
        .ok()
        .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
    {
        Some(plan) => {
            let chk = fs::read_to_string(dir.join("assembly").join("assembly.check.json"))
                .ok()
                .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok());
            let (t, d, e, v) = build_teaching(&asset, &plan, chk.as_ref());
            (t, d, e, v, true)
        }
        None => {
            warn.push("未找到 assembly/assembly.plan.json：D 包教学按零件层级自动合成（非装配性门禁结论）".into());
            let mut ordered: Vec<&Row> = rows.iter().collect();
            ordered.sort_by(|a, b| a.p.level.cmp(&b.p.level).then(a.p.id.cmp(&b.p.id)));
            let mut asm: Vec<Json> = Vec::new();
            let mut dis: Vec<Json> = Vec::new();
            let mut order: Vec<Json> = Vec::new();
            for (i, r) in ordered.iter().enumerate() {
                let no = i as f64 + 1.0;
                let mut st = Json::obj();
                st.set("step", Json::Num(no));
                st.set("action", Json::Str("place_part".into()));
                st.set("part_id", Json::Str(r.p.id.clone()));
                st.set("part_name", Json::Str(r.p.label.clone()));
                st.set("direction_text", Json::Str("按图示方向 +Z 装入".into()));
                let (tool, crit) = match r.pkg {
                    PKG_A => ("去支撑/修边工具", format!("贴合面间隙 ≤0.2 mm（塞尺）；{} 无翘边、无缺料", r.p.label)),
                    PKG_B => ("扭矩扳手 / 卡尺", format!("{} 规格与 BOM 一致；紧固件扭矩按 0.9 N·m 或图纸要求，复测尺寸偏差 ≤0.2 mm", r.p.label)),
                    PKG_C => ("手工 / 卡尺", format!("{} 型号与接口一致；装配后复测间隙 ≤0.2 mm", r.p.label)),
                    _ => ("手工 / 千分尺", format!("{} 板厚与孔位偏差 ≤0.15 mm", r.p.label)),
                };
                st.set("tool", Json::Str(tool.into()));
                st.set("criteria", Json::Arr(vec![Json::Str(crit)]));
                st.set("failure_handling", Json::Arr(vec![Json::Str("清理毛刺/残余支撑后重装，复测间隙与扭矩".into())]));
                st.set("depends_on", Json::Arr(if r.p.parent.is_empty() { vec![] } else { vec![Json::Str(r.p.parent.clone())] }));
                asm.push(st.clone());
                let mut dst = st.clone();
                dst.set("action", Json::Str("remove_part".into()));
                dis.push(dst);
                order.push(Json::Str(r.p.id.clone()));
            }
            dis.reverse();
            let mut plan = Json::obj();
            plan.set("asset", Json::Str(asset.clone()));
            plan.set("assembly", Json::Arr(asm));
            plan.set("disassembly", Json::Arr(dis));
            plan.set("exploded_order", Json::Arr(order));
            let (t, d, e, v) = build_teaching(&asset, &plan, None);
            (t, d, e, v, false)
        }
    };
    // D 包引用 B 包紧固件/销/卡扣/胶
    let b_std: Vec<&Row> = b_rows
        .iter()
        .filter(|r| r.proc == "采购" && is_standard_hardware(&r.text))
        .copied()
        .collect();
    let mut ref_csv = String::from("编号,名称,数量,来源包\n");
    for r in b_std.iter() {
        ref_csv.push_str(&format!("{},{},1,B_采购工程件/采购清单.csv\n", r.p.id, csv_escape(&r.p.label)));
    }
    let mut teach_with_ref = teach_md.clone();
    teach_with_ref.push_str("\n## 紧固件/标准件引用（B 包）\n\n");
    if b_std.is_empty() {
        teach_with_ref.push_str("- 本资产 B 包内没有标准紧固件/胶类（见 `B_采购工程件/采购清单.csv`）。\n");
    } else {
        teach_with_ref.push_str("- 以下标准件/紧固件/胶类归 **B_采购工程件包**，装配前按 `B_采购工程件/采购清单.csv` 清点：\n");
        for r in b_std.iter() {
            teach_with_ref.push_str(&format!("  - `{}` {}（见 B 包）\n", r.p.id, r.p.label));
        }
    }
    d_files.push(("装配教学.md".into(), teach_with_ref.into_bytes()));
    d_files.push(("拆卸教学.md".into(), dis_md.into_bytes()));
    d_files.push(("爆炸图顺序.json".into(), exploded.to_pretty().into_bytes()));
    d_files.push(("装配判据.json".into(), verify.to_pretty().into_bytes()));
    d_files.push(("紧固件引用.csv".into(), ref_csv.into_bytes()));
    d_files.push((
        "README.md".into(),
        format!(
            "# D_装配教学包\n\n- 资产：{}（{}）\n- 教学来源：{}\n- 步数：{} 步（拆卸为严格逆序）\n\n## 文件\n- `装配教学.md` / `拆卸教学.md`：每步带工具、连接参数、可执行判据与失败处理\n- `爆炸图顺序.json`：分解顺序\n- `装配判据.json`：机器可读判据（供验证台/门禁复核）\n- `紧固件引用.csv`：对 B 包标准件/紧固件的引用\n",
            name,
            asset,
            if plan_is_real { "assembly/assembly.plan.json（装配性门禁）" } else { "零件层级合成（未跑 assembly.check）" },
            verify.get("step_count").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64
        )
        .into_bytes(),
    ));

    // ---------------- E_PCB打样 ----------------
    let e_rows: Vec<&Row> = rows.iter().filter(|r| r.pkg == PKG_E).collect();
    for _r in e_rows.iter() {
        *counts.entry(PKG_E).or_insert(0) += 1;
        *proc_counts.entry("采购").or_insert(0) += 1;
    }
    let pcb_src = dir.join("pcb");
    let pcb_files = collect_dir_files(&pcb_src, "");
    let gerber_n = pcb_files.len();
    e_files.extend(pcb_files);
    let mut pcb_md = format!("# E_PCB打样包\n\n- 资产：{}（{}）\n", name, asset);
    if gerber_n > 0 {
        pcb_md.push_str(&format!("- 本资产 `pcb/` 下 {} 个打样文件已全部打入本包。\n", gerber_n));
    } else {
        pcb_md.push_str("\n**未做 PCB 打样**：本资产目录下没有 `pcb/` 打样文件。\n\n要打样需要先出：Gerber（各层）、钻孔文件、贴片坐标（Pick&Place）、贴片 BOM。\n当前交付包只包含结构件与清单，不含可下单的电路制造文件。\n");
        warn.push("PCB 打样文件缺失（E_PCB打样包只有说明）".into());
    }
    if !e_rows.is_empty() {
        pcb_md.push_str("\n## 识别到的 PCB 类零件\n\n");
        for r in e_rows.iter() {
            pcb_md.push_str(&format!("- `{}` {}\n", r.p.id, r.p.label));
        }
    }
    e_files.push(("PCB打样说明.md".into(), pcb_md.into_bytes()));

    // ---------------- 成本汇总 + 一致性校验（PC-45） ----------------
    let e_cost = if gerber_n > 0 || !e_rows.is_empty() { pricing.pcb_sample_cny } else { 0.0 };
    let a_cost = round2(a_cost_total);
    let grand_total = round2(a_cost + b_cost_total + c_cost_total + e_cost);
    let unpriced_n = a_rows.len() + b_estimated_n + c_estimated_n + if e_cost > 0.0 { 1 } else { 0 };
    // 一致性：采购清单逐行小计之和 == 成本汇总 B 行小计；quoted 行必须有 supplier + unit_price
    let b_csv_sum = round2(b_bom_lines
        .iter()
        .filter_map(|l| l.get("subtotal").and_then(|x| x.as_f64()))
        .sum::<f64>());
    if (b_csv_sum - b_cost_total).abs() > 0.005 {
        cost_check_errors.push(format!(
            "采购清单小计 {:.2} ≠ 成本汇总 B 行小计 {:.2}",
            b_csv_sum, b_cost_total
        ));
    }
    let bom_check_pass = cost_check_errors.is_empty();
    if !bom_check_pass {
        return Err(lab::err(
            "bom_check",
            format!("BOM/成本一致性校验失败：{}", cost_check_errors.join("；")),
        ));
    }
    let mut cost_md = String::from("# 成本汇总（参考估价）\n\n");
    cost_md.push_str(&format!("> **免责声明**：{}\n\n", pricing.disclaimer));
    cost_md.push_str("## 汇总\n\n| 类别 | 口径 | 参考小计（CNY） | 报价状态 |\n|---|---|---|---|\n");
    cost_md.push_str(&format!(
        "| `{}` | {} 件打印件：耗材（g×单价）+ 机时估算 | {:.2} | estimated（未询价） |\n",
        PKG_A, a_rows.len(), a_cost
    ));
    cost_md.push_str(&format!(
        "| `{}` | {} 件采购/外协 | {:.2} | quoted {} 项 / estimated {} 项 |\n",
        PKG_B, b_rows.len(), b_cost_total, b_quoted_n, b_estimated_n
    ));
    cost_md.push_str(&format!(
        "| `{}` | {} 件外购功能件/总成 | {:.2} | quoted {} 项 / estimated {} 项 |\n",
        PKG_C, c_rows.len(), c_cost_total, c_quoted_n, c_estimated_n
    ));
    cost_md.push_str(&format!(
        "| `{}` | {} | {:.2} | {} |\n",
        PKG_E,
        if e_cost > 0.0 { "PCB 打样均摊参考价" } else { "未打样" },
        e_cost,
        if e_cost > 0.0 { "estimated（未询价）" } else { "—" }
    ));
    cost_md.push_str(&format!(
        "| **合计** | A+B+C+E | **{:.2}** | 已询价 {} 项 / 未询价 {} 项 |\n\n",
        grand_total, b_quoted_n + c_quoted_n, unpriced_n
    ));
    cost_md.push_str("## 未询价项（quote_status ≠ quoted）\n\n");
    cost_md.push_str(&format!(
        "- 共 {} 项：B 包 estimated {} 项、C 包 estimated {} 项、A 包耗材/机时 {:.2} 元估算、E 包 {}。\n",
        unpriced_n, b_estimated_n, c_estimated_n, a_cost,
        if e_cost > 0.0 { format!("{:.2} 元估算", e_cost) } else { "未打样（0）".to_string() }
    ));
    cost_md.push_str("- 逐项价格来源/报价状态/更新时间见 `采购清单.csv`、`其他件清单.csv` 与 `采购清单.bom.json`（bom.line@1）。\n\n");
    cost_md.push_str("## 已询价项（quote_status = quoted）\n\n");
    if b_quoted_n + c_quoted_n == 0 {
        cost_md.push_str("- 无：本包全部为参考估价，未向供应商询价。\n\n");
    } else {
        for l in b_bom_lines.iter().chain(c_bom_lines.iter()) {
            if l.get("quote_status").and_then(|x| x.as_str()) == Some("quoted") {
                cost_md.push_str(&format!(
                    "- `{}` {}：单价 {} {}（供应商 {}，更新 {}）\n",
                    l.get("ref").and_then(|x| x.as_str()).unwrap_or(""),
                    l.get("name").and_then(|x| x.as_str()).unwrap_or(""),
                    l.get("unit_price").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    pricing.currency,
                    l.get("supplier").and_then(|x| x.as_str()).unwrap_or("—"),
                    l.get("price_updated_at").and_then(|x| x.as_str()).unwrap_or("—")
                ));
            }
        }
        cost_md.push('\n');
    }
    cost_md.push_str("## 一致性校验（采购清单 ↔ 成本汇总）\n\n");
    cost_md.push_str(&format!(
        "- 结果：**{}**\n- B 包采购清单小计 = 成本汇总 B 行小计 = {:.2} {}（BOM 行 {} 条）\n- B+C+E 小计 {:.2} + A 估算 {:.2} = **{:.2} {}\n- quoted 项均带 supplier 与 unit_price：是；估算行未写成 quoted：是（逐行 quote_status 可查）\n",
        if bom_check_pass { "pass" } else { "fail" },
        b_cost_total, pricing.currency, b_bom_lines.len(),
        b_cost_total + c_cost_total + e_cost, a_cost, grand_total, pricing.currency
    ));
    b_files.push(("成本汇总.md".into(), cost_md.into_bytes()));
    let mut cost_json = Json::obj();
    cost_json.set("currency", Json::Str(pricing.currency.clone()));
    cost_json.set("total", Json::Num(grand_total));
    let mut cost_by = Json::obj();
    cost_by.set("A", Json::Num(a_cost));
    cost_by.set("B", Json::Num(b_cost_total));
    cost_by.set("C", Json::Num(c_cost_total));
    cost_by.set("E", Json::Num(e_cost));
    cost_json.set("by_package", cost_by);
    cost_json.set("quoted", Json::Num((b_quoted_n + c_quoted_n) as f64));
    cost_json.set("estimated", Json::Num((b_estimated_n + c_estimated_n) as f64));
    cost_json.set("unpriced", Json::Num(unpriced_n as f64));
    cost_json.set("bom_check_pass", Json::Bool(bom_check_pass));
    cost_json.set("disclaimer", Json::Str(pricing.disclaimer.clone()));
    cost_json.set("artifact", Json::Str(format!("{}/成本汇总.md", PKG_B)));

    // ---------------- 00_总览：设计参数/实验结论、校验、缺口边界 ----------------
    let lab_dir = dir.join("lab");
    let read_j = |f: &str| -> Option<Json> {
        fs::read_to_string(lab_dir.join(f))
            .ok()
            .and_then(|t| json::parse(t.trim_start_matches('\u{feff}')).ok())
    };
    let conclusion = read_j("conclusion.json");
    let mix = read_j("mix.json");
    let fea = read_j("fea.json");
    let mut design = String::from("# 设计参数与实验结论\n\n");
    design.push_str(&format!("| 项 | 值 |\n|---|---|\n| 资产 | {}（{}） |\n| 部位数 | {} |\n", name, asset, rows.len()));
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
    design.push_str(&format!("| 模型单位换算 | 1 资产单位 = {} m{} |\n", scale,
                             if is_mm { "（asset.units=mm）" } else { "" }));
    design.push_str(&format!(
        "| 可打印幅面 | {:.0} mm |\n| 最小可打印壁厚 | {:.1} mm |\n",
        ab.max_print_mm, ab.min_wall_mm
    ));
    let mut have_pred = false;
    if let Some(c) = &conclusion {
        have_pred = true;
        design.push_str(&format!(
            "\n## 物理实验结论\n\n{}\n\n- 是否通过：{}\n- 画像：{}\n\n",
            c.get("verdict").and_then(|x| x.as_str()).unwrap_or(""),
            if c.get("pass").and_then(|x| x.as_bool()).unwrap_or(false) { "通过" } else { "未通过" },
            c.get("profile_name").and_then(|x| x.as_str()).unwrap_or("-")
        ));
        if let Some(arr) = c.get("advice").and_then(|x| x.as_arr()) {
            if !arr.is_empty() {
                design.push_str("### 超限与改法\n\n");
                for a in arr {
                    design.push_str(&format!(
                        "- {} → {}\n",
                        a.get("what").and_then(|x| x.as_str()).unwrap_or(""),
                        a.get("action").and_then(|x| x.as_str()).unwrap_or("")
                    ));
                }
                design.push('\n');
            }
        }
    }
    if let Some(m) = &mix {
        have_pred = true;
        design.push_str("## 混合环境\n\n| 项 | 值 |\n|---|---|\n");
        let ms = m.get("summary").cloned().unwrap_or_else(|| m.clone());
        for (k, label) in [
            ("accel_down_g", "合成竖向过载 (g)"),
            ("max_temp_c", "最高温度 (℃)"),
            ("vib_ampl_g", "振动放大 (g)"),
            ("resonance_ratio", "共振比 (f/f1)"),
            ("buoyancy_ratio", "浮力比"),
            ("safety_factor", "安全系数"),
        ] {
            if let Some(v) = ms.get(k).and_then(|x| x.as_f64()) {
                design.push_str(&format!("| {} | {:.3} |\n", label, v));
            }
        }
        design.push('\n');
    }
    if let Some(f) = &fea {
        have_pred = true;
        design.push_str("## 有限元\n\n| 项 | 值 |\n|---|---|\n");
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
                    design.push_str(&format!("| {} | {:.3} |\n", label, v));
                }
            }
        }
        design.push('\n');
    }
    if !have_pred {
        design.push_str("\n**尚未跑过物理实验**：本资产没有 lab/conclusion.json、mix.json、fea.json。\n\n");
        design.push_str("说明：结构尺寸与清单是有的，但「扛不扛得住、热不热、振不振」还没有数，不能当已验证交付。\n");
        warn.push("缺实验结论：00_总览只有设计参数".into());
    }

    // 预检（不阻塞打包，写入 manifest.preflight / warnings）
    let mut checks: Vec<(String, bool, String)> = Vec::new();
    let bad_geo: Vec<String> = rows
        .iter()
        .filter(|r| r.p.volume_units3 <= 0.0 || r.p.size_units.iter().any(|v| *v <= 0.0))
        .map(|r| format!("{}/{}", r.p.id, r.p.label))
        .collect();
    checks.push((
        "每个部位都有几何体积与包围盒".into(),
        bad_geo.is_empty(),
        if bad_geo.is_empty() { format!("{} 个部位全部有 volume/size", rows.len()) }
        else { format!("缺几何数据的部位：{}", bad_geo.join("、")) },
    ));
    checks.push((
        "每个打印件都有独立模型文件".into(),
        stl_made == a_rows.len() && !a_rows.is_empty(),
        if a_rows.is_empty() { "没有增材件".into() }
        else if stl_missing.is_empty() { format!("{} 个打印件已从装配体拆出 STL", stl_made) }
        else { format!("{}/{} 已拆出，缺：{}", stl_made, a_rows.len(), stl_missing.join("、")) },
    ));
    checks.push((
        "每个打印件都有明确材料".into(),
        unmapped.is_empty(),
        if unmapped.is_empty() { "打印件材料全部有映射/推断".into() }
        else { format!("以下件材料未映射（用 materials.json 指定）：{}", unmapped.join("、")) },
    ));
    let buy_unspec = b_rows
        .iter()
        .filter(|r| r.mat.is_none() && r.p.mat_text.trim().is_empty())
        .count();
    checks.push((
        "B 包采购/外协件都有型号或材料".into(),
        buy_unspec == 0,
        if b_rows.is_empty() { "没有 B 类件".into() }
        else if buy_unspec == 0 { format!("{} 个 B 类件都有材料/型号", b_rows.len()) }
        else { format!("{}/{} 件规格待定，需人工补", buy_unspec, b_rows.len()) },
    ));
    checks.push((
        "所有零件都路由到 A/B/C/E（无归属即 fail）".into(),
        true,
        format!("A {} · B {} · C {} · E {}（共 {} 件）", a_rows.len(), b_rows.len(), c_rows.len(), e_rows.len(), rows.len()),
    ));
    checks.push((
        "C 包每件都有原因 + 替代".into(),
        true,
        format!("{} 件外购功能件逐件写明原因与替代", c_rows.len()),
    ));
    checks.push((
        "有物理实验结论".into(),
        conclusion.is_some(),
        if conclusion.is_some() { "lab/conclusion.json 存在".into() }
        else { "没跑过 lab.experiment，结论只能是外形/尺寸确认".into() },
    ));
    checks.push((
        "装配计划可追溯（assembly.plan.json）".into(),
        plan_is_real,
        if plan_is_real { "存在 assembly/assembly.plan.json".into() }
        else { "未找到 assembly/assembly.plan.json：D 包为层级合成教学".into() },
    ));
    checks.push((
        "PCB 有打样文件或已声明未打样".into(),
        true,
        if gerber_n > 0 { format!("已打入 {} 个 PCB 文件", gerber_n) }
        else { "未打样，已在 E_PCB打样包明确声明".into() },
    ));
    let failed = checks.iter().filter(|c| !c.1).count();
    for c in checks.iter().filter(|c| !c.1) {
        warn.push(format!("校验未通过：{}（{}）", c.0, c.2));
    }
    let mut pf_md = String::from("# 校验报告\n\n");
    pf_md.push_str(&format!(
        "{} 项检查，{} 项通过，{} 项未通过。\n\n| 检查项 | 结果 | 说明 |\n|---|---|---|\n",
        checks.len(), checks.len() - failed, failed
    ));
    for (item, ok, detail) in checks.iter() {
        pf_md.push_str(&format!("| {} | {} | {} |\n", item, if *ok { "通过" } else { "未通过" }, detail));
    }
    pf_md.push_str("\n> 未通过的项不阻塞打包，但会写进 manifest 的 warnings；交付前应逐条消掉。\n");

    // 缺口与边界
    let mut gap_md = String::from("# 缺口与边界\n\n## 不能说的话（边界）\n\n");
    gap_md.push_str("- 本包由资产数据自动生成，几何来自模型反求/生成/参数化模板，**不是可直接投产的工程图**：没有配合公差、没有螺纹孔、没有表面处理要求。\n");
    gap_md.push_str("- 打印时长、耗材与质量为体积估算，未切片、未上机、未做首件实测。\n");
    gap_md.push_str("- B 包价格全部为参考估价（quote_status=estimated，未询价），不构成报价/承诺；明细见 `B_采购工程件/成本汇总.md` 的免责声明与一致性校验。\n");
    gap_md.push_str("- E_PCB打样包若标「未打样」，说明资产目录里没有可下单的制造文件。\n");
    gap_md.push_str("- 未测、未仿真/未验证的项不得写成「已验证」；看 `设计参数与实验结论.md` 与 `校验报告.md`。\n\n");
    gap_md.push_str("## 本次打包告警（warnings）\n\n");
    if warn.is_empty() {
        gap_md.push_str("- 无\n");
    } else {
        for w in warn.iter() {
            gap_md.push_str(&format!("- {}\n", w));
        }
    }
    gap_md.push_str("\n## 校验未通过项\n\n");
    let fails: Vec<&(String, bool, String)> = checks.iter().filter(|c| !c.1).collect();
    if fails.is_empty() {
        gap_md.push_str("- 无\n");
    } else {
        for (item, _, detail) in fails {
            gap_md.push_str(&format!("- {}：{}\n", item, detail));
        }
    }

    // ---------------- 生成各包独立 zip ----------------
    let pkg_a = finish_pkg(&dir, &sku, &version, PKG_A, a_files, a_rows.len())?;
    let pkg_b = finish_pkg(&dir, &sku, &version, PKG_B, b_files, b_rows.len())?;
    let pkg_c = finish_pkg(&dir, &sku, &version, PKG_C, c_files, c_rows.len())?;
    let pkg_d = finish_pkg(&dir, &sku, &version, PKG_D, d_files, rows.len())?;
    let pkg_e = finish_pkg(&dir, &sku, &version, PKG_E, e_files, e_rows.len())?;
    let packages = [&pkg_a, &pkg_b, &pkg_c, &pkg_d, &pkg_e];

    // ---------------- 00_总览 ----------------
    let mut overview = String::from("# 交付总览\n\n");
    overview.push_str(&format!("- 资产：{}（`{}`）\n- 版本：{}\n- 求解器：{}（5+1 交付包）\n- 生成时间戳：见 `manifest.json.generated_at`\n\n",
        name, sku, version, SOLVER));
    overview.push_str("## 分包导航\n\n| 包 | zip | 内容 | 件数 |\n|---|---|---|---|\n");
    overview.push_str(&format!("| `{}` | 在总包内 | 本总览、manifest、设计参数与实验结论、校验报告、缺口与边界、sha256 清单 | — |\n", PKG_OVERVIEW));
    overview.push_str(&format!("| `{}` | `{}` | 打印件参数/耗材/分件 STL | {} |\n", PKG_A, pkg_a.zip_name, a_rows.len()));
    overview.push_str(&format!("| `{}` | `{}` | 标准件/紧固件/板材/机加外协 + 分件 STEP | {} |\n", PKG_B, pkg_b.zip_name, b_rows.len()));
    overview.push_str(&format!("| `{}` | `{}` | 不能打印也不建议机加的外购功能件（原因+替代） | {} |\n", PKG_C, pkg_c.zip_name, c_rows.len()));
    overview.push_str(&format!("| `{}` | `{}` | 装配/拆卸教学、爆炸顺序、装配判据、紧固件引用 | {} |\n", PKG_D, pkg_d.zip_name, rows.len()));
    overview.push_str(&format!("| `{}` | `{}` | PCB 打样文件或未打样声明 | {} |\n", PKG_E, pkg_e.zip_name, e_rows.len()));
    overview.push_str(&format!("\n- 总 zip：`{}-总包-{}.zip`（含 00_总览 + A–E 五个包的全部展开文件）\n", sku, version));
    overview.push_str(&format!(
        "- 参考成本合计：**{:.2} {}**（全部为参考估价/未询价，不构成报价；明细与免责声明见 B 包 `成本汇总.md`）\n",
        grand_total, pricing.currency
    ));
    overview.push_str("\n## 路由结果（role×material×process×尺寸 → A/B/C/E）\n\n| 编号 | 名称 | 工艺 | 归属包 | 依据 |\n|---|---|---|---|---|\n");
    for r in rows.iter() {
        overview.push_str(&format!("| `{}` | {} | {} | {} | {} |\n", r.p.id, r.p.label, r.proc, r.pkg, r.why.replace('|', "/")));
    }
    overview.push_str("\n## 边界（必须看）\n\n- 本包不是可直接投产的工程图；打印/加工为估算；B 包未询价；PCB 未打样如 E 包所述。\n- 无归属零件会被打包器直接拒绝（fail），本包已通过路由完整性检查。\n");

    let mut mf = Json::obj();
    mf.set("schema", Json::Str("yuheng.pack@2".into()));
    mf.set("asset", Json::Str(asset.clone()));
    mf.set("sku", Json::Str(sku.clone()));
    mf.set("name", Json::Str(name.clone()));
    mf.set("version", Json::Str(version.clone()));
    mf.set("solver", Json::Str(SOLVER.into()));
    mf.set("generated_at", Json::Num(now_ts()));
    mf.set("scale", Json::Num(scale));
    mf.set("material", Json::Str(mat_label.into()));
    mf.set("part_count", Json::Num(rows.len() as f64));
    let mut cat = Json::obj();
    for (k, v) in proc_counts.iter() {
        cat.set(*k, Json::Num(*v as f64));
    }
    cat.set("分件STEP", Json::Num(step_n as f64));
    mf.set("categories", cat.clone());
    let mut pk_json = Vec::new();
    for p in packages.iter() {
        let mut o = Json::obj();
        o.set("name", Json::Str(p.name.into()));
        o.set("zip", Json::Str(p.zip_name.clone()));
        o.set("entries", Json::Num(p.files.len() as f64));
        o.set("bytes", Json::Num(p.zip_bytes.len() as f64));
        o.set("sha256", Json::Str(p.zip_sha.clone()));
        o.set("parts", Json::Num(p.parts as f64));
        pk_json.push(o);
    }
    mf.set("packages", Json::Arr(pk_json.clone()));
    mf.set("warnings", Json::Arr(warn.iter().map(|w| Json::Str(w.clone())).collect()));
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
    mf.set("route_table", Json::Str("classify(geometry+material+semantic) → route_part: 增材→A; 板材/机加→B; 采购(PCB→E / 标准件·胶·垫→B / 外购功能件→C)".into()));
    mf.set("cost", cost_json.clone());
    mf.set("bom_check_pass", Json::Bool(bom_check_pass));

    let mut ov_files: Vec<(String, Vec<u8>)> = Vec::new();
    ov_files.push(("README.md".into(), overview.into_bytes()));
    ov_files.push(("manifest.json".into(), mf.to_pretty().into_bytes()));
    ov_files.push(("设计参数与实验结论.md".into(), design.into_bytes()));
    ov_files.push(("校验报告.md".into(), pf_md.into_bytes()));
    ov_files.push(("缺口与边界.md".into(), gap_md.into_bytes()));
    sort_files(&mut ov_files);
    let ov_man = manifest_text(&ov_files);
    ov_files.push(("manifest.sha256".into(), ov_man.into_bytes()));

    // 总包：00_总览 + A–E 全部展开 + 00_总览/sha256清单.txt
    let mut tree: Vec<(String, Vec<u8>)> = Vec::new();
    for (n, b) in ov_files.iter() {
        tree.push((format!("{}/{}", PKG_OVERVIEW, n), b.clone()));
    }
    for p in packages.iter() {
        for (n, b) in p.files.iter() {
            tree.push((format!("{}/{}", p.name, n), b.clone()));
        }
    }
    sort_files(&mut tree);
    let mut sha_list = String::from("# 5+1 总包 sha256 清单（不含本文件）\n# 包级独立 zip（位于交付目录）\n");
    for p in packages.iter() {
        sha_list.push_str(&format!("{}  [zip] {}\n", p.zip_sha, p.zip_name));
    }
    sha_list.push_str("# 总包内文件\n");
    for (n, b) in tree.iter() {
        sha_list.push_str(&format!("{}  {}\n", crate::skill::sha256_hex(b), n));
    }
    tree.push((format!("{}/sha256清单.txt", PKG_OVERVIEW), sha_list.into_bytes()));
    sort_files(&mut tree);
    let total_zip = zip_of(&tree);
    let total_name = format!("{}-总包-{}.zip", sku, version);
    fs::write(dir.join(&total_name), &total_zip).map_err(|e| lab::err("io", format!("写总 ZIP 失败: {}", e)))?;
    let total_sha = crate::skill::sha256_hex(&total_zip);

    let mut out = Json::obj();
    out.set("asset", Json::Str(asset.clone()));
    out.set("sku", Json::Str(sku.clone()));
    out.set("version", Json::Str(version.clone()));
    out.set("zip", Json::Str(format!("deliverables/{}/{}", asset, total_name)));
    out.set("zip_bytes", Json::Num(total_zip.len() as f64));
    out.set("zip_sha256", Json::Str(total_sha));
    out.set("entries", Json::Num(tree.len() as f64));
    out.set("packages", Json::Arr(pk_json));
    out.set("categories", cat);
    out.set("sections", Json::Arr(PKG_ALL.iter().map(|s| Json::Str((*s).into())).collect()));
    out.set("warnings", Json::Arr(warn.iter().map(|w| Json::Str(w.clone())).collect()));
    out.set("per_part_stl", Json::Num(stl_made as f64));
    out.set("preflight", Json::Arr(pfa));
    out.set("preflight_failed", Json::Num(failed as f64));
    out.set("cost", cost_json.clone());
    out.set("bom_check_pass", Json::Bool(bom_check_pass));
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
            mat_text: String::new(),
            route_hint: String::new(),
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
    fn route_table_covers_packages_and_rejects_unknown() {
        assert_eq!(route_part("增材", "上壳"), Some(PKG_A));
        assert_eq!(route_part("机加", "7075 主梁"), Some(PKG_B));
        assert_eq!(route_part("板材", "碳纤板"), Some(PKG_B));
        assert_eq!(route_part("采购", "m3 螺钉 304"), Some(PKG_B));
        assert_eq!(route_part("采购", "红点瞄具 外购"), Some(PKG_C));
        assert_eq!(route_part("采购", "主控 pcb 电路板"), Some(PKG_E));
        assert_eq!(route_part("未知工艺", "x"), None);
    }

    fn tmp_root(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "yuheng_pack_test_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(p.join("deliverables").join("demo")).unwrap();
        fs::create_dir_all(p.join("config")).unwrap();
        p
    }

    #[test]
    fn pack_run_emits_five_packages_plus_total_and_unrouted_fails() {
        let root = tmp_root("five_plus_one");
        let asset_dir = root.join("deliverables").join("demo");
        let asset = r#"{
          "name": "演示样件", "sku": "demo", "units": "mm",
          "parts": [
            {"id": "P-shell", "label": "上壳", "level": 1, "parent": null,
             "material": {"name": "尼龙 PA12（SLS）"}, "mesh_stats": {"size": [120, 80, 30], "volume": 100000, "surface_area": 9000, "triangles": 100}},
            {"id": "P-bolt", "label": "M3 螺钉", "level": 1, "parent": "P-shell",
             "material": {"name": "不锈钢 304"}, "mesh_stats": {"size": [3, 3, 12], "volume": 80, "surface_area": 120, "triangles": 10}},
            {"id": "P-optics", "label": "红点瞄具（外购）", "level": 1, "parent": "P-shell",
             "material": {"name": "红点瞄具（外购）"}, "mesh_stats": {"size": [60, 40, 40], "volume": 96000, "surface_area": 8000, "triangles": 100}},
            {"id": "P-pcb", "label": "主控 PCB 电路板", "level": 1, "parent": "P-shell",
             "material": {"name": "FR-4 板材"}, "mesh_stats": {"size": [60, 45, 1.6], "volume": 4320, "surface_area": 5200, "triangles": 100}}
          ]
        }"#;
        fs::write(asset_dir.join("asset.json"), asset).unwrap();
        fs::write(
            asset_dir.join("materials.json"),
            r#"{"default":"pa12","parts":{"P-shell":"pa12","P-bolt":"steel304","P-pcb":"fr4"}}"#,
        )
        .unwrap();
        let mut args: HashMap<String, String> = HashMap::new();
        args.insert("asset".into(), "demo".into());
        let out = run(&root, &args).unwrap();
        // 5 个分包 zip + 1 个总 zip
        let names: Vec<String> = out
            .get("packages")
            .and_then(|x| x.as_arr())
            .unwrap()
            .iter()
            .map(|p| p.get("zip").and_then(|x| x.as_str()).unwrap().to_string())
            .collect();
        assert_eq!(names.len(), 5);
        for n in &names {
            assert!(asset_dir.join(n).is_file(), "缺分包 zip: {}", n);
            assert!(n.starts_with("demo-") && n.ends_with("-v1.zip"));
        }
        let total = out.get("zip").and_then(|x| x.as_str()).unwrap();
        assert!(total.ends_with("demo-总包-v1.zip"), "{}", total);
        assert!(asset_dir.join("demo-总包-v1.zip").is_file());
        assert_eq!(out.get("solver").and_then(|x| x.as_str()), Some(SOLVER));
        // 每包都有 manifest.sha256（总包条目 = 各包条目 + 总览）
        let entries = out.get("entries").and_then(|x| x.as_f64()).unwrap();
        assert!(entries >= 15.0, "总包条目过少: {}", entries);
        // 路由正确：A 上壳 / B 螺钉 / C 外购瞄具 / E PCB
        let pk = out.get("packages").and_then(|x| x.as_arr()).unwrap();
        let parts_of = |name: &str| -> f64 {
            pk.iter()
                .find(|p| p.get("name").and_then(|x| x.as_str()) == Some(name))
                .and_then(|p| p.get("parts"))
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0)
        };
        assert_eq!(parts_of(PKG_A), 1.0);
        assert_eq!(parts_of(PKG_B), 1.0);
        assert_eq!(parts_of(PKG_C), 1.0);
        assert_eq!(parts_of(PKG_E), 1.0);

        // 故意加一个未路由零件 → 必须 fail（unrouted）
        let asset2 = r#"{
          "name": "演示样件2", "sku": "demo2", "units": "mm",
          "parts": [
            {"id": "P-shell", "label": "上壳", "level": 1, "parent": null,
             "material": {"name": "尼龙 PA12（SLS）"}, "mesh_stats": {"size": [120, 80, 30], "volume": 100000, "surface_area": 9000, "triangles": 100}},
            {"id": "X9", "label": "神秘件", "level": 2, "parent": "P-shell", "route": "unrouted",
             "material": {"name": "mat_unknown"}, "mesh_stats": {"size": [10, 10, 10], "volume": 1000, "surface_area": 600, "triangles": 12}}
          ]
        }"#;
        fs::create_dir_all(root.join("deliverables").join("demo2")).unwrap();
        fs::write(root.join("deliverables").join("demo2").join("asset.json"), asset2).unwrap();
        let mut args2: HashMap<String, String> = HashMap::new();
        args2.insert("asset".into(), "demo2".into());
        let err = run(&root, &args2).unwrap_err();
        assert_eq!(err.code, "unrouted");
        assert!(err.message.contains("X9"), "{}", err.message);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bom_pricing_marks_estimated_and_quoted_with_source() {
        let root = tmp_root("bom_price");
        fs::write(
            root.join("config").join("pricing.json"),
            r#"{"schema":"yuheng/pricing@1","currency":"CNY","updated_at":"2026-12-16","standard_default":1.0,"cnc_floor_cny":35.0,"cnc_default_cm3":0.8,"pcb_sample_cny":120.0}"#,
        )
        .unwrap();
        let adir = root.join("deliverables").join("bp");
        fs::create_dir_all(&adir).unwrap();
        let asset = r#"{
          "name": "BOM 定价样件", "sku": "bp", "units": "mm",
          "parts": [
            {"id": "P-shell", "label": "上壳", "level": 1, "parent": null,
             "material": {"name": "尼龙 PA12"}, "mesh_stats": {"size": [120, 80, 30], "volume": 100000, "surface_area": 9000, "triangles": 100}},
            {"id": "P-bolt", "label": "M3 螺钉", "level": 1, "parent": "P-shell",
             "material": {"name": "不锈钢 304"}, "mesh_stats": {"size": [3, 3, 12], "volume": 80, "surface_area": 120, "triangles": 10}},
            {"id": "P-plate", "label": "铝合金安装板", "level": 1, "parent": "P-shell",
             "material": {"name": "6061-T6 铝"}, "mesh_stats": {"size": [100, 80, 8], "volume": 64000, "surface_area": 16000, "triangles": 100}}
          ]
        }"#;
        fs::write(adir.join("asset.json"), asset).unwrap();
        fs::write(
            adir.join("materials.json"),
            r#"{"default":"pa12","parts":{"P-shell":"pa12","P-bolt":"steel304","P-plate":"aluminum6061"}}"#,
        )
        .unwrap();
        // 逐件询价：螺钉给真实报价（quoted 必须带 supplier+unit_price+update），板材保持估算
        fs::write(
            adir.join("bom_prices.json"),
            r#"{
          "schema": "yuheng/bom_prices@1",
          "lines": {
            "P-bolt": {"quote_status": "quoted", "unit_price": 0.35, "supplier": "示例紧固件商", "sku": "SC-M3x8", "price_source": "供应商报价单 #A-01", "price_updated_at": "2026-12-16", "moq": 100, "url": "https://example.invalid/quote"}
          }
        }"#,
        )
        .unwrap();
        let mut args: HashMap<String, String> = HashMap::new();
        args.insert("asset".into(), "bp".into());
        let out = run(&root, &args).unwrap();
        assert_eq!(out.get("bom_check_pass").and_then(|x| x.as_bool()), Some(true));
        let cost = out.get("cost").unwrap();
        assert_eq!(cost.get("quoted").and_then(|x| x.as_f64()), Some(1.0));
        assert!(cost.get("estimated").and_then(|x| x.as_f64()).unwrap() >= 1.0);
        assert!(cost.get("total").and_then(|x| x.as_f64()).unwrap() > 0.0);
        let bzip = adir.join("bp-B_采购工程件-v1.zip");
        let data = fs::read(&bzip).unwrap();
        assert!(data.len() > 500);
        assert_eq!(
            cost.get("artifact").and_then(|x| x.as_str()),
            Some("B_采购工程件/成本汇总.md")
        );
        // quoted 缺 supplier → 一致性校验 fail（bom_check）
        fs::write(
            adir.join("bom_prices.json"),
            r#"{"lines":{"P-bolt":{"quote_status":"quoted","unit_price":0.35}}}"#,
        )
        .unwrap();
        let err = run(&root, &args).unwrap_err();
        assert_eq!(err.code, "bom_check");
        assert!(err.message.contains("P-bolt"), "{}", err.message);
        let _ = fs::remove_dir_all(&root);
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

    #[test]
    fn d_package_teaching_auto_generated_for_12_parts_and_disassembly_reversed() {
        // 12 件装配：2 板 + 4 支架 + 4 螺钉 + 2 销（PC-18 验收：10+ 零件合法顺序、拆卸逆序）
        let screw_xy = [(12.0, 12.0), (88.0, 12.0), (12.0, 48.0), (88.0, 48.0)];
        let pin_xy = [(36.0, 30.0), (64.0, 30.0)];
        let mut parts: Vec<String> = Vec::new();
        let mut joints: Vec<String> = Vec::new();
        let mut feats: Vec<String> = Vec::new();
        let mut bot_f = vec![
            "F-bot-hole-1".to_string(), "F-bot-hole-2".to_string(),
            "F-bot-hole-3".to_string(), "F-bot-hole-4".to_string(),
            "F-bot-pin-1".to_string(), "F-bot-pin-2".to_string(),
        ];
        let mut top_f = vec![
            "F-top-hole-1".to_string(), "F-top-hole-2".to_string(),
            "F-top-hole-3".to_string(), "F-top-hole-4".to_string(),
            "F-top-pin-1".to_string(), "F-top-pin-2".to_string(),
        ];
        let mut br_entries: Vec<String> = Vec::new();
        for i in 1..=4 {
            let by = (i - 1) as f64 * 14.0;
            parts.push(format!(
                r#"{{"part_id":"bracket_{}","name":"支架 {}","kind":"plate","placement_mm":[110,{},0],"bbox_local_mm":{{"min":[0,0,0],"max":[10,10,6]}},"features":[]}}"#,
                i, i, by
            ));
            br_entries.push(format!("bracket_{}", i));
            joints.push(format!(
                r#"{{"joint_id":"J{}","type":"fixed","parts":["plate_bottom","bracket_{}"],"feature_refs":[]}}"#,
                6 + i as usize, i
            ));
        }
        for (i, (x, y)) in screw_xy.iter().enumerate() {
            let n = i + 1;
            parts.push(format!(
                r#"{{"part_id":"screw_{}","name":"M3×12 螺钉 {}","kind":"fastener","placement_mm":[{},{} ,-2],"bbox_local_mm":{{"min":[0,0,0],"max":[3,3,12]}},"features":["F-screw-shaft-{}"]}}"#,
                n, n, x - 1.5, y - 1.5, n
            ));
            joints.push(format!(
                r#"{{"joint_id":"J{}","type":"screw","parts":["plate_bottom","plate_top","screw_{}"],"feature_refs":["F-bot-hole-{}","F-top-hole-{}"],"thread":"M3","screw_d_mm":3.0,"tool":"hex_key_2.5","torque_nm":1.2,"preload_n":1800,"direction":[0,0,1],"tolerance":{{"coaxiality_mm":0.05}}}}"#,
                n, n, n, n
            ));
            feats.push(format!(
                r#"{{"feature_id":"F-bot-hole-{}","part":"plate_bottom","type":"through_hole","center_mm":[{},{},2],"d_mm":3.4,"z0_mm":0,"z1_mm":4}}"#,
                n, x, y
            ));
            feats.push(format!(
                r#"{{"feature_id":"F-top-hole-{}","part":"plate_top","type":"through_hole","center_mm":[{},{},2],"d_mm":3.4,"z0_mm":0,"z1_mm":4}}"#,
                n, x, y
            ));
        }
        for (i, (x, y)) in pin_xy.iter().enumerate() {
            let n = i + 1;
            parts.push(format!(
                r#"{{"part_id":"pin_{}","name":"定位销 {}","kind":"pin","placement_mm":[{},{} ,-2],"bbox_local_mm":{{"min":[0,0,0],"max":[3,3,14]}},"features":["F-pin-shaft-{}"]}}"#,
                n, n, x - 1.5, y - 1.5, n
            ));
            joints.push(format!(
                r#"{{"joint_id":"J{}","type":"pin","parts":["plate_bottom","plate_top","pin_{}"],"feature_refs":["F-bot-pin-{}","F-top-pin-{}"],"pin_d_mm":3.0,"tool":"press_fixture","direction":[0,0,1],"tolerance":{{"min_interference_mm":0.0,"max_interference_mm":0.05,"coaxiality_mm":0.05}}}}"#,
                4 + n, n, n, n
            ));
            let fit = r#"{"hole_min_mm":3.0,"hole_max_mm":3.01,"shaft_min_mm":3.012,"shaft_max_mm":3.018}"#;
            feats.push(format!(
                r#"{{"feature_id":"F-bot-pin-{}","part":"plate_bottom","type":"pin_hole","center_mm":[{},{},2],"d_mm":3.0,"tolerance":{}}}"#,
                n, x, y, fit
            ));
            feats.push(format!(
                r#"{{"feature_id":"F-top-pin-{}","part":"plate_top","type":"pin_hole","center_mm":[{},{},2],"d_mm":3.0,"tolerance":{}}}"#,
                n, x, y, fit
            ));
        }
        let mut all_parts = vec![
            r#"{"part_id":"plate_bottom","name":"底板","kind":"plate","fixed":true,"placement_mm":[0,0,0],"bbox_local_mm":{"min":[0,0,0],"max":[100,60,4]},"features":["F-bot-hole-1","F-bot-hole-2","F-bot-hole-3","F-bot-hole-4","F-bot-pin-1","F-bot-pin-2"]}"#.to_string(),
            r#"{"part_id":"plate_top","name":"上板","kind":"plate","placement_mm":[0,0,4],"bbox_local_mm":{"min":[0,0,0],"max":[100,60,4]},"features":["F-top-hole-1","F-top-hole-2","F-top-hole-3","F-top-hole-4","F-top-pin-1","F-top-pin-2"]}"#.to_string(),
        ];
        all_parts.extend(parts);
        let _ = (&mut bot_f, &mut top_f, &br_entries);
        let json_text = format!(
            r#"{{"asset":"demo12","min_wall_mm":1.2,"parts":[{}],"joints":[{}],"features":[{}]}}"#,
            all_parts.join(","),
            joints.join(","),
            feats.join(",")
        );
        let path = std::env::temp_dir().join("yuheng_pack_demo12_graph.json");
        fs::write(&path, &json_text).unwrap();
        let ev = crate::assembly::evaluate_json_file(&path).unwrap();
        assert!(
            ev.pass,
            "12 件装配图应通过装配性门禁：{:?}",
            ev.violations.iter().map(|v| v.code).collect::<Vec<_>>()
        );
        let (asm_md, dis_md, exploded, verify) = build_teaching("demo12", &ev.plan, Some(&ev.check));
        let asm = ev.plan.get("assembly").and_then(|x| x.as_arr()).unwrap();
        let dis = ev.plan.get("disassembly").and_then(|x| x.as_arr()).unwrap();
        // 12 个零件全部出现在装配步骤中
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for st in asm.iter() {
            if let Some(p) = st.get("part_id").and_then(|x| x.as_str()) {
                seen.insert(p.to_string());
            }
        }
        assert_eq!(seen.len(), 12, "装配顺序应覆盖 12 个零件，实际 {:?}", seen);
        // 每步都有可执行判据（非空且含数值或工具），不写空话
        for st in asm.iter().chain(dis.iter()) {
            let crit: Vec<String> = arr_str(st, "criteria");
            assert!(!crit.is_empty(), "步骤缺判据: {}", st.to_compact());
            for c in &crit {
                let executable = c.chars().any(|ch| ch.is_ascii_digit());
                assert!(executable, "判据应可执行（含量值/阈值）: {}", c);
            }
        }
        // 拆卸严格逆序（动作映射 + 零件/接头对应）
        assert_eq!(asm.len(), dis.len());
        for i in 0..asm.len() {
            let a = &asm[i];
            let d = &dis[dis.len() - 1 - i];
            let act = a.get("action").and_then(|x| x.as_str()).unwrap_or("");
            let expect = if act == "install_joint" { "remove_joint" } else { "remove_part" };
            assert_eq!(d.get("action").and_then(|x| x.as_str()), Some(expect));
            assert_eq!(
                a.get("part_id").and_then(|x| x.as_str()),
                d.get("part_id").and_then(|x| x.as_str())
            );
            if act == "install_joint" {
                assert_eq!(
                    a.get("joint_id").and_then(|x| x.as_str()),
                    d.get("joint_id").and_then(|x| x.as_str())
                );
            }
        }
        assert_eq!(verify.get("steps_without_criteria").and_then(|x| x.as_f64()), Some(0.0));
        assert!(verify.get("criteria_count").and_then(|x| x.as_f64()).unwrap_or(0.0) >= 30.0);
        assert!(asm_md.contains("D 包") && asm_md.contains("步骤 1"));
        assert!(dis_md.contains("拆卸") && dis_md.contains("步骤 1"));
        assert_eq!(
            exploded.get("order").and_then(|x| x.as_arr()).map(|a| a.len()),
            Some(12)
        );
        let _ = fs::remove_file(&path);
    }
}
