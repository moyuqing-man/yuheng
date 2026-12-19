//! PCB 设计（M5）：器件库 → 原理图/网表/BOM/ERC → 布局布线 → Gerber/钻孔 → DFM → 制造包。
//!
//! 为什么是原生 Rust：`engine/skills/**` 里的 Python 脚本硬编码了别的板的网表与
//! 系统 KiCad 封装路径，既不能服务「充放电板」，也进不了 `cargo test`。这里用零依赖
//! 的最小实现覆盖同一条链路，产物仍按工业格式写（RS-274X / Excellon / store-zip），
//! 能直接进 DFM 与下游工厂。
//!
//! 板型：TP4056 单节锂电线性充电板（USB-C 输入 5V → 4.2V，默认 1A）。
//! 布局是固定坐标（本插件只服务这一种拓扑），布线是 0.5mm 栅格上的两层 A*；
//! 布不通就如实报失败，绝不产出假 Gerber。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use yuheng_daemon::fsutil;
use yuheng_daemon::json::Json;
use yuheng_daemon::security::sha256_hex;

use crate::tools::ToolError;

fn terr(code: &'static str, msg: impl Into<String>) -> ToolError {
    ToolError::new(code, msg)
}

fn arg<'a>(args: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    args.get(key)
        .map(|s| s.as_str())
        .filter(|s| !s.trim().is_empty())
}

fn arg_or<'a>(args: &'a HashMap<String, String>, key: &str, default: &'a str) -> &'a str {
    arg(args, key).unwrap_or(default)
}

/* ------------------------------ 板与工艺常量 ------------------------------ */

pub const BOARD_W_MM: f32 = 30.0;
pub const BOARD_H_MM: f32 = 22.0;
pub const GRID_MM: f32 = 0.5;
pub const TRACE_MM: f32 = 0.25;
pub const CLEARANCE_MM: f32 = 0.2;
pub const VIA_D_MM: f32 = 0.6;
pub const VIA_DRILL_MM: f32 = 0.3;
pub const EDGE_MARGIN_MM: f32 = 0.3;

/// 网络顺序固定：先电源后信号，产物与测试都按这个顺序。
pub const NET_ORDER: &[&str] = &["VBUS", "GND", "PROG", "CHRG", "LED_A", "BAT"];

fn net_kind(net: &str) -> &'static str {
    match net {
        "VBUS" | "GND" | "BAT" => "power",
        _ => "signal",
    }
}

/* ------------------------------ 器件库 ------------------------------ */

/// 一个器件规格（`pcb.lib` 的查询目标；也是布局/封装的单一事实来源）。
pub struct PartDef {
    pub key: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub package: &'static str,
    pub pins: u32,
    pub pitch_mm: f32,
    pub body_mm: (f32, f32),
    pub mount: &'static str,
    pub tags: &'static [&'static str],
    pub note: &'static str,
}

pub const PARTS: &[PartDef] = &[
    PartDef {
        key: "TP4056",
        name: "TP4056 单节锂电线性充电管理",
        category: "ic",
        package: "SOP-8",
        pins: 8,
        pitch_mm: 1.27,
        body_mm: (3.9, 4.9),
        mount: "smd",
        tags: &["充电", "charger", "锂电", "linear", "1a", "ic"],
        note: "1 TEMP / 2 PROG / 3 GND / 4 VCC / 5 BAT / 6 STDBY / 7 CHRG / 8 CE",
    },
    PartDef {
        key: "USB-C-6P",
        name: "USB-C 6P 母座（供电用）",
        category: "connector",
        package: "USB-C-6P",
        pins: 6,
        pitch_mm: 1.2,
        body_mm: (9.0, 3.5),
        mount: "smd",
        tags: &["usb", "type-c", "接口", "输入", "5v", "connector"],
        note: "只接 VBUS/GND；CC1/CC2/D+/D- 悬空（A-to-C 线可充电，C-to-C 需 5.1k CC 下拉）",
    },
    PartDef {
        key: "JST-PH-2P",
        name: "JST-PH 2P 电池座",
        category: "connector",
        package: "JST-PH-2P",
        pins: 2,
        pitch_mm: 2.0,
        body_mm: (4.0, 6.0),
        mount: "smd",
        tags: &["电池", "battery", "接头", "connector"],
        note: "1 BAT / 2 GND（注意电池极性：先确认线序再接）",
    },
    PartDef {
        key: "R-0603",
        name: "贴片电阻 0603",
        category: "resistor",
        package: "0603",
        pins: 2,
        pitch_mm: 1.4,
        body_mm: (1.6, 0.8),
        mount: "smd",
        tags: &["电阻", "resistor", "0603", "限流", "prog"],
        note: "1/10W，用于 PROG 设定充电电流与 LED 限流",
    },
    PartDef {
        key: "LED-0603",
        name: "贴片发光二极管 0603",
        category: "led",
        package: "0603",
        pins: 2,
        pitch_mm: 1.4,
        body_mm: (1.6, 0.8),
        mount: "smd",
        tags: &["led", "指示灯", "发光", "充电指示"],
        note: "1 阳极（接限流电阻）/ 2 阴极（接 GND）",
    },
    PartDef {
        key: "C-0805",
        name: "贴片电容 0805 10uF",
        category: "capacitor",
        package: "0805",
        pins: 2,
        pitch_mm: 2.0,
        body_mm: (2.0, 1.25),
        mount: "smd",
        tags: &["电容", "capacitor", "0805", "10uf", "滤波", "去耦"],
        note: "输入/输出各一只，靠近 IC 引脚放置",
    },
    PartDef {
        key: "R-0805",
        name: "贴片电阻 0805",
        category: "resistor",
        package: "0805",
        pins: 2,
        pitch_mm: 1.9,
        body_mm: (2.0, 1.25),
        mount: "smd",
        tags: &["电阻", "resistor", "0805"],
        note: "需要更大功耗时替代 0603",
    },
    PartDef {
        key: "C-0603",
        name: "贴片电容 0603 100nF",
        category: "capacitor",
        package: "0603",
        pins: 2,
        pitch_mm: 1.4,
        body_mm: (1.6, 0.8),
        mount: "smd",
        tags: &["电容", "capacitor", "0603", "100nf", "去耦"],
        note: "高频去耦，可与 10uF 并联",
    },
];

fn part_json(p: &PartDef) -> Json {
    let mut o = Json::obj();
    o.set("key", Json::Str(p.key.into()));
    o.set("name", Json::Str(p.name.into()));
    o.set("category", Json::Str(p.category.into()));
    o.set("package", Json::Str(p.package.into()));
    o.set("pins", Json::Num(p.pins as f64));
    o.set("pitch_mm", Json::Num(p.pitch_mm as f64));
    o.set("body_mm", Json::Num(p.body_mm.0 as f64));
    o.set("mount", Json::Str(p.mount.into()));
    o.set("tags", Json::Arr(p.tags.iter().map(|t| Json::Str(t.to_string())).collect()));
    o.set("note", Json::Str(p.note.into()));
    o
}

/// `pcb.lib`：按关键词/分类查器件库（只读）。
pub fn pcb_lib(_root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let query = arg(args, "query").unwrap_or("").trim().to_ascii_lowercase();
    let category = arg(args, "category").unwrap_or("").trim().to_ascii_lowercase();
    let limit = arg(args, "limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(40)
        .clamp(1, 100);
    let mut hits: Vec<Json> = Vec::new();
    for p in PARTS {
        if !category.is_empty() && p.category != category {
            continue;
        }
        let mut score = 0;
        if !query.is_empty() {
            let hay = format!("{} {} {}", p.key, p.name, p.tags.join(" ")).to_ascii_lowercase();
            for tok in query.split(|c: char| c.is_whitespace() || c == ',' || c == '，') {
                let t = tok.trim();
                if t.is_empty() {
                    continue;
                }
                if p.key.to_ascii_lowercase().contains(t) {
                    score += 3;
                } else if hay.contains(t) {
                    score += 1;
                }
            }
            if score == 0 {
                continue;
            }
        }
        let mut o = part_json(p);
        o.set("score", Json::Num(score as f64));
        hits.push(o);
    }
    let total = hits.len();
    hits.truncate(limit);
    let mut out = Json::obj();
    out.set("query", Json::Str(query));
    out.set("category", Json::Str(category));
    out.set("total", Json::Num(total as f64));
    out.set("parts", Json::Arr(hits));
    out.set(
        "note",
        Json::Str("器件库只收录本插件充电板用得到的封装；要新器件先在 PARTS 里登记再布线。".into()),
    );
    Ok(out)
}

/* ------------------------------ 规格解析 ------------------------------ */

#[derive(Debug, Clone)]
pub struct SpecParams {
    pub board: String,
    pub raw: String,
    pub vin: f32,
    pub vbat: f32,
    /// 实际充电电流（mA），已按 E24 电阻回算。
    pub ichg_ma: f32,
    pub rprog: String,
    pub warnings: Vec<String>,
}

/// E24 常用电阻值（kΩ），PROG 电阻只从这里选。
const E24_K: &[f32] = &[
    0.68, 0.75, 0.82, 0.91, 1.0, 1.1, 1.2, 1.3, 1.5, 1.6, 1.8, 2.0, 2.2, 2.4, 2.7, 3.0, 3.3, 3.6,
    3.9, 4.3, 4.7, 5.1, 5.6, 6.2, 6.8, 7.5, 8.2, 9.1, 10.0, 12.0,
];

fn fmt_kohm(r: f32) -> String {
    if (r - r.round()).abs() < 0.001 {
        format!("{}k", r.round() as i32)
    } else {
        format!("{:.1}k", r)
    }
}

/// 找「数字紧跟单位」的最后一处，如 `1A` / `500mA`；找不到返回 None。
fn number_before(text: &str, unit: &str) -> Option<f32> {
    let bytes = text.as_bytes();
    let mut best: Option<f32> = None;
    let mut start = 0usize;
    while let Some(pos) = text[start..].find(unit) {
        let at = start + pos;
        // 单位前面必须是数字（可带小数点）
        let mut s = at;
        while s > 0 && (bytes[s - 1].is_ascii_digit() || bytes[s - 1] == b'.') {
            s -= 1;
        }
        if s < at {
            if let Ok(v) = text[s..at].trim().parse::<f32>() {
                best = Some(v);
            }
        }
        start = at + unit.len();
    }
    best
}

/// 解析用户的一句话规格；只认 TP4056 线性充电拓扑，超范围的明确拒绝（不假装能做）。
pub fn parse_spec(raw: &str, board: &str) -> Result<SpecParams, ToolError> {
    let text = raw.trim();
    let lower = text.to_ascii_lowercase();
    if lower.contains("boost") || lower.contains("buck") || text.contains("升压") || text.contains("降压")
    {
        return Err(terr(
            "pcb",
            "pcb-design 当前只做 TP4056 线性充电板（USB 5V → 4.2V 锂电）；升压/降压输出不在本轮范围。要电源变换请走 hardware.productchain 交付链，或先确认板型再扩展 pcbgen。",
        ));
    }
    let mut warnings: Vec<String> = Vec::new();
    let mut ichg_ma = 1000.0f32;
    if let Some(v) = number_before(text, "mA") {
        ichg_ma = v;
    } else if let Some(v) = number_before(text, "A") {
        ichg_ma = v * 1000.0;
    }
    if ichg_ma > 1000.0 {
        warnings.push(format!(
            "请求充电电流 {:.0}mA 超过 TP4056 线性充电的散热上限，按 1000mA 生成",
            ichg_ma
        ));
        ichg_ma = 1000.0;
    }
    if ichg_ma < 100.0 {
        warnings.push(format!(
            "充电电流 {:.0}mA 过小，按 100mA 生成（PROG 电阻上限 12k）",
            ichg_ma
        ));
        ichg_ma = 100.0;
    }
    // I = 1200 / R(kΩ) mA → R = 1200 / I
    let want_k = 1200.0 / ichg_ma;
    let snapped = E24_K
        .iter()
        .copied()
        .min_by(|a, b| {
            (a - want_k)
                .abs()
                .partial_cmp(&(b - want_k).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(1.2);
    let rprog = fmt_kohm(snapped);
    let ichg_ma = (1200.0 / snapped).round();
    let vbat = if text.contains("3.6") { 3.6 } else { 3.7 };
    if text.is_empty() {
        warnings.push("没有给规格，按默认 5V/1A/3.7V 生成".into());
    }
    Ok(SpecParams {
        board: board.to_string(),
        raw: text.to_string(),
        vin: 5.0,
        vbat,
        ichg_ma,
        rprog,
        warnings,
    })
}

/* ------------------------------ 设计数据 ------------------------------ */

pub struct Placement {
    pub refer: &'static str,
    pub part: &'static str,
    pub value: String,
    pub package: &'static str,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub note: &'static str,
}

/// 一个焊盘；`net` 为空表示 NC，必须在 `nc_reason` 里写清为什么悬空。
pub struct Pad {
    pub pad: &'static str,
    pub net: &'static str,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub nc_reason: &'static str,
}

pub struct Design {
    pub params: SpecParams,
    pub parts: Vec<Placement>,
    pub pads: Vec<Pad>,
}

fn pad(pad: &'static str, net: &'static str, x: f32, y: f32, w: f32, h: f32) -> Pad {
    Pad { pad, net, x, y, w, h, nc_reason: "" }
}

fn nc_pad(pad: &'static str, x: f32, y: f32, w: f32, h: f32, reason: &'static str) -> Pad {
    Pad { pad, net: "", x, y, w, h, nc_reason: reason }
}

/// 固定布局：USB-C 在左、TP4056 居中、电池座在右，滤波电容贴着 IC。
pub fn build_design(params: SpecParams) -> Design {
    let parts = vec![
        Placement {
            refer: "J1",
            part: "USB-C-6P",
            value: "USB-C 5V".into(),
            package: "USB-C-6P",
            x: 2.0,
            y: 3.0,
            w: 9.0,
            h: 3.5,
            note: "输入接口，只接 VBUS/GND",
        },
        Placement {
            refer: "U1",
            part: "TP4056",
            value: "TP4056".into(),
            package: "SOP-8",
            x: 13.0,
            y: 8.0,
            w: 3.9,
            h: 4.9,
            note: "线性充电管理",
        },
        Placement {
            refer: "R1",
            part: "R-0603",
            value: params.rprog.clone(),
            package: "0603",
            x: 9.8,
            y: 10.74,
            w: 1.6,
            h: 0.8,
            note: "PROG 电阻：Ibat = 1200 / R(kΩ) mA",
        },
        Placement {
            refer: "R2",
            part: "R-0603",
            value: "1k".into(),
            package: "0603",
            x: 18.7,
            y: 10.74,
            w: 1.6,
            h: 0.8,
            note: "充电指示灯限流（约 1.7mA）",
        },
        Placement {
            refer: "D1",
            part: "LED-0603",
            value: "RED".into(),
            package: "0603",
            x: 21.1,
            y: 10.74,
            w: 1.6,
            h: 0.8,
            note: "CHRG 指示灯：充电中亮",
        },
        Placement {
            refer: "C1",
            part: "C-0805",
            value: "10uF".into(),
            package: "0805",
            x: 10.0,
            y: 14.0,
            w: 2.0,
            h: 1.25,
            note: "VBUS 输入去耦",
        },
        Placement {
            refer: "C2",
            part: "C-0805",
            value: "10uF".into(),
            package: "0805",
            x: 20.4,
            y: 15.0,
            w: 2.0,
            h: 1.25,
            note: "BAT 输出去耦",
        },
        Placement {
            refer: "J2",
            part: "JST-PH-2P",
            value: "BAT".into(),
            package: "JST-PH-2P",
            x: 24.8,
            y: 3.0,
            w: 4.0,
            h: 6.0,
            note: "电池座：1=BAT 2=GND",
        },
    ];
    let mut pads = vec![
        // J1 USB-C：1 VBUS / 2 GND / 3-6 悬空
        pad("J1.1", "VBUS", 3.0, 6.7, 0.6, 1.2),
        pad("J1.2", "GND", 4.2, 6.7, 0.6, 1.2),
        nc_pad("J1.3", 5.4, 6.7, 0.6, 1.2, "CC1 悬空：A-to-C 线不需要；改 C-to-C 供电时补 5.1k 下拉"),
        nc_pad("J1.4", 6.6, 6.7, 0.6, 1.2, "D+ 悬空：本板无 USB 数据功能"),
        nc_pad("J1.5", 7.8, 6.7, 0.6, 1.2, "D- 悬空：本板无 USB 数据功能"),
        nc_pad("J1.6", 9.0, 6.7, 0.6, 1.2, "CC2 悬空：同 CC1，A-to-C 线不需要"),
        // U1 TP4056 SOP-8：1 TEMP 2 PROG 3 GND 4 VCC / 5 BAT 6 STDBY 7 CHRG 8 CE
        pad("U1.1", "GND", 12.55, 12.41, 1.4, 0.6),
        pad("U1.2", "PROG", 12.55, 11.14, 1.4, 0.6),
        pad("U1.3", "GND", 12.55, 9.87, 1.4, 0.6),
        pad("U1.4", "VBUS", 12.55, 8.60, 1.4, 0.6),
        pad("U1.5", "BAT", 17.35, 8.60, 1.4, 0.6),
        nc_pad("U1.6", 17.35, 9.87, 1.4, 0.6, "STDBY 悬空：只做单灯充电指示，不用充满指示"),
        pad("U1.7", "CHRG", 17.35, 11.14, 1.4, 0.6),
        pad("U1.8", "VBUS", 17.35, 12.41, 1.4, 0.6),
        // R1 PROG 电阻
        pad("R1.1", "PROG", 11.2, 11.14, 0.8, 0.8),
        pad("R1.2", "GND", 9.8, 11.14, 0.8, 0.8),
        // R2 LED 限流
        pad("R2.1", "CHRG", 18.7, 11.14, 0.8, 0.8),
        pad("R2.2", "LED_A", 20.1, 11.14, 0.8, 0.8),
        // D1 指示灯
        pad("D1.1", "LED_A", 21.5, 11.14, 0.8, 0.8),
        pad("D1.2", "GND", 22.9, 11.14, 0.8, 0.8),
        // C1 输入去耦
        pad("C1.1", "VBUS", 10.5, 14.0, 1.0, 1.25),
        pad("C1.2", "GND", 12.5, 14.0, 1.0, 1.25),
        // C2 输出去耦
        pad("C2.1", "BAT", 20.4, 15.0, 1.0, 1.25),
        pad("C2.2", "GND", 22.4, 15.0, 1.0, 1.25),
        // J2 电池座
        pad("J2.1", "BAT", 26.6, 5.0, 1.0, 1.5),
        pad("J2.2", "GND", 26.6, 7.0, 1.0, 1.5),
    ];
    pads.sort_by(|a, b| a.pad.cmp(b.pad));
    Design { params, parts, pads }
}

fn pads_of<'a>(d: &'a Design, net: &str) -> Vec<&'a Pad> {
    d.pads.iter().filter(|p| p.net == net).collect()
}

fn net_pad_count(d: &Design, net: &str) -> usize {
    d.pads.iter().filter(|p| p.net == net).count()
}

/* ------------------------------ BOM / 网表 / 原理图 ------------------------------ */

fn bom_csv(d: &Design) -> String {
    let mut out = String::from("ref,value,package,part,description\n");
    for p in &d.parts {
        out.push_str(&format!(
            "{},{},{},{},{}\n",
            p.refer, p.value, p.package, p.part, p.note
        ));
    }
    out.push_str(&format!(
        "# {} · {} 个器件 · {} 个焊盘（{} 个接入网络）\n",
        d.params.board,
        d.parts.len(),
        d.pads.len(),
        d.pads.iter().filter(|p| !p.net.is_empty()).count()
    ));
    out
}

fn netlist_json(d: &Design) -> Json {
    let mut parts: Vec<Json> = Vec::new();
    for p in &d.parts {
        let mut o = Json::obj();
        o.set("ref", Json::Str(p.refer.into()));
        o.set("part", Json::Str(p.part.into()));
        o.set("value", Json::Str(p.value.clone()));
        o.set("package", Json::Str(p.package.into()));
        o.set(
            "pads",
            Json::Arr(
                d.pads
                    .iter()
                    .filter(|x| x.pad.starts_with(&format!("{}.", p.refer)))
                    .map(|x| Json::Str(x.pad.into()))
                    .collect(),
            ),
        );
        parts.push(o);
    }
    let mut nets: Vec<Json> = Vec::new();
    for name in NET_ORDER {
        let members: Vec<&Pad> = pads_of(d, name);
        let mut o = Json::obj();
        o.set("name", Json::Str((*name).into()));
        o.set("kind", Json::Str(net_kind(name).into()));
        o.set("members", Json::Arr(members.iter().map(|p| Json::Str(p.pad.into())).collect()));
        o.set("pads", Json::Num(members.len() as f64));
        nets.push(o);
    }
    let nc: Vec<Json> = d
        .pads
        .iter()
        .filter(|p| p.net.is_empty())
        .map(|p| {
            let mut o = Json::obj();
            o.set("pad", Json::Str(p.pad.into()));
            o.set("reason", Json::Str(p.nc_reason.into()));
            o
        })
        .collect();
    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng/pcb-netlist@1".into()));
    out.set("board", Json::Str(d.params.board.clone()));
    out.set("spec", Json::Str(d.params.raw.clone()));
    out.set("vin_v", Json::Num(d.params.vin as f64));
    out.set("battery_v", Json::Num(d.params.vbat as f64));
    out.set("ichg_ma", Json::Num(d.params.ichg_ma as f64));
    out.set("rprog", Json::Str(d.params.rprog.clone()));
    out.set("part_count", Json::Num(d.parts.len() as f64));
    out.set("pad_count", Json::Num(d.pads.len() as f64));
    out.set(
        "connected_pads",
        Json::Num(d.pads.iter().filter(|p| !p.net.is_empty()).count() as f64),
    );
    out.set("parts", Json::Arr(parts));
    out.set("nets", Json::Arr(nets));
    out.set("nc", Json::Arr(nc));
    out.set(
        "warnings",
        Json::Arr(d.params.warnings.iter().map(|w| Json::Str(w.clone())).collect()),
    );
    out
}

fn schematic_json(d: &Design) -> Json {
    let mut parts: Vec<Json> = Vec::new();
    for p in &d.parts {
        let pins: Vec<Json> = d
            .pads
            .iter()
            .filter(|x| x.pad.starts_with(&format!("{}.", p.refer)))
            .map(|x| {
                let mut o = Json::obj();
                o.set("pin", Json::Str(x.pad.into()));
                o.set(
                    "net",
                    Json::Str(if x.net.is_empty() { "NC".to_string() } else { x.net.to_string() }),
                );
                o.set("x_mm", Json::Num(x.x as f64));
                o.set("y_mm", Json::Num(x.y as f64));
                o
            })
            .collect();
        let mut o = Json::obj();
        o.set("ref", Json::Str(p.refer.into()));
        o.set("value", Json::Str(p.value.clone()));
        o.set("package", Json::Str(p.package.into()));
        o.set("pins", Json::Arr(pins));
        parts.push(o);
    }
    let mut nets: Vec<Json> = Vec::new();
    for name in NET_ORDER {
        let mut o = Json::obj();
        o.set("name", Json::Str((*name).into()));
        o.set("members", Json::Arr(pads_of(d, name).iter().map(|p| Json::Str(p.pad.into())).collect()));
        nets.push(o);
    }
    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng/pcb-schematic@1".into()));
    out.set("board", Json::Str(d.params.board.clone()));
    out.set("style", Json::Str("net-label".into()));
    out.set("parts", Json::Arr(parts));
    out.set("nets", Json::Arr(nets));
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 网表标签式原理图：器件画成方块，焊盘画成小圆并标网络名。
fn schematic_svg(d: &Design) -> String {
    const SCALE: f32 = 14.0;
    const MARGIN: f32 = 24.0;
    let w = BOARD_W_MM * SCALE + MARGIN * 2.0;
    let h = BOARD_H_MM * SCALE + MARGIN * 2.0 + 40.0;
    let px = |x: f32| MARGIN + x * SCALE;
    let py = |y: f32| MARGIN + (BOARD_H_MM - y) * SCALE;
    let mut s = String::new();
    s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{:.0}\" height=\"{:.0}\" viewBox=\"0 0 {:.0} {:.0}\">\n",
        w, h, w, h
    ));
    s.push_str("<rect width=\"100%\" height=\"100%\" fill=\"#0f1419\"/>\n");
    s.push_str("<g font-family=\"Consolas,monospace\" font-size=\"9\">\n");
    s.push_str(&format!(
        "<text x=\"{:.0}\" y=\"16\" fill=\"#7ee787\" font-size=\"12\">{}</text>\n",
        MARGIN,
        xml_escape(&format!("{} · {} · {} 器件 / {} 网络", d.params.board, d.params.raw, d.parts.len(), NET_ORDER.len()))
    ));
    // 器件框
    for p in &d.parts {
        let x = px(p.x);
        let y = py(p.y + p.h);
        s.push_str(&format!(
            "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"none\" stroke=\"#58a6ff\" stroke-width=\"1\"/>\n",
            x,
            y,
            p.w * SCALE,
            p.h * SCALE
        ));
        s.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"#58a6ff\">{}</text>\n",
            x + 2.0,
            y + 10.0,
            xml_escape(&format!("{} {}", p.refer, p.value))
        ));
    }
    // 焊盘与网络名
    for pad in &d.pads {
        let x = px(pad.x);
        let y = py(pad.y);
        let color = if pad.net.is_empty() {
            "#6e7681"
        } else if net_kind(pad.net) == "power" {
            "#f0883e"
        } else {
            "#7ee787"
        };
        s.push_str(&format!(
            "<circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"2.2\" fill=\"{}\"/>\n",
            x, y, color
        ));
        let label = if pad.net.is_empty() { "NC" } else { pad.net };
        s.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\">{}</text>\n",
            x + 4.0,
            y - 3.0,
            color,
            xml_escape(label)
        ));
    }
    s.push_str("</g>\n</svg>\n");
    s
}

/* ------------------------------ ERC ------------------------------ */

fn erc_json(d: &Design) -> Json {
    let mut checks: Vec<Json> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut push = |id: &str, ok: bool, detail: String, errors: &mut Vec<String>| {
        let mut o = Json::obj();
        o.set("id", Json::Str(id.into()));
        o.set("ok", Json::Bool(ok));
        o.set("detail", Json::Str(detail.clone()));
        checks.push(o);
        if !ok {
            errors.push(format!("{}: {}", id, detail));
        }
    };

    let refs: HashSet<&str> = d.parts.iter().map(|p| p.refer).collect();
    push(
        "erc.parts_present",
        d.parts.len() == 8 && refs.len() == 8,
        format!("{} 个器件 / {} 个唯一位号", d.parts.len(), refs.len()),
        &mut errors,
    );

    let mut owner: HashMap<&str, usize> = HashMap::new();
    let mut dup: Vec<&str> = Vec::new();
    for p in &d.pads {
        *owner.entry(p.pad).or_insert(0) += 1;
    }
    for (k, v) in &owner {
        if *v > 1 {
            dup.push(k);
        }
    }
    push(
        "erc.pads_unique",
        dup.is_empty(),
        if dup.is_empty() { "焊盘编号无重复".into() } else { format!("重复焊盘：{:?}", dup) },
        &mut errors,
    );

    // 每个焊盘要么属于恰好一个网络，要么是带理由的 NC
    let unknown: Vec<&str> = d
        .pads
        .iter()
        .filter(|p| !p.net.is_empty() && !NET_ORDER.contains(&p.net))
        .map(|p| p.pad)
        .collect();
    push(
        "erc.pads_assigned",
        unknown.is_empty(),
        if unknown.is_empty() {
            format!("{} 个焊盘全部归属已知网络或显式 NC", d.pads.len())
        } else {
            format!("焊盘指向未知网络：{:?}", unknown)
        },
        &mut errors,
    );

    let nc_no_reason: Vec<&str> = d
        .pads
        .iter()
        .filter(|p| p.net.is_empty() && p.nc_reason.trim().is_empty())
        .map(|p| p.pad)
        .collect();
    push(
        "erc.nc_reason",
        nc_no_reason.is_empty(),
        if nc_no_reason.is_empty() {
            format!("{} 个 NC 焊盘都写了理由", d.pads.iter().filter(|p| p.net.is_empty()).count())
        } else {
            format!("NC 焊盘缺理由：{:?}", nc_no_reason)
        },
        &mut errors,
    );

    let lonely: Vec<&str> = NET_ORDER
        .iter()
        .copied()
        .filter(|n| net_pad_count(d, n) < 2)
        .collect();
    push(
        "erc.net_size",
        lonely.is_empty(),
        if lonely.is_empty() { "每个网络至少 2 个焊盘".into() } else { format!("单端网络：{:?}", lonely) },
        &mut errors,
    );

    let power_ok = net_pad_count(d, "VBUS") >= 3 && net_pad_count(d, "GND") >= 4 && net_pad_count(d, "BAT") >= 2;
    push(
        "erc.power_nets",
        power_ok,
        format!(
            "VBUS {} / GND {} / BAT {} 个焊盘",
            net_pad_count(d, "VBUS"),
            net_pad_count(d, "GND"),
            net_pad_count(d, "BAT")
        ),
        &mut errors,
    );

    let has_cap = |refer: &str, hot: &str| {
        d.pads.iter().any(|p| p.pad.starts_with(&format!("{}.", refer)) && p.net == hot)
            && d.pads.iter().any(|p| p.pad.starts_with(&format!("{}.", refer)) && p.net == "GND")
    };
    let decouple_ok = has_cap("C1", "VBUS") && has_cap("C2", "BAT");
    push(
        "erc.decoupling",
        decouple_ok,
        format!("C1 跨 VBUS/GND = {}，C2 跨 BAT/GND = {}", has_cap("C1", "VBUS"), has_cap("C2", "BAT")),
        &mut errors,
    );

    let conn_ok = d
        .pads
        .iter()
        .any(|p| p.pad == "J2.1" && p.net == "BAT")
        && d.pads.iter().any(|p| p.pad == "J2.2" && p.net == "GND");
    push(
        "erc.battery_connector",
        conn_ok,
        format!("J2 电池座 1=BAT / 2=GND = {}", conn_ok),
        &mut errors,
    );

    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng/pcb-erc@1".into()));
    out.set("board", Json::Str(d.params.board.clone()));
    out.set("ok", Json::Bool(errors.is_empty()));
    out.set("checks", Json::Arr(checks));
    out.set("errors", Json::Arr(errors.iter().map(|e| Json::Str(e.clone())).collect()));
    out.set(
        "warnings",
        Json::Arr(d.params.warnings.iter().map(|w| Json::Str(w.clone())).collect()),
    );
    out
}

/* ------------------------------ 产物落盘 ------------------------------ */

/// 输出目录只允许一层普通目录名，避免借 out 参数越界。
fn clean_out(raw: &str) -> String {
    let name: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
        .collect();
    if name.is_empty() || name == "." || name == ".." {
        "pcb".to_string()
    } else {
        name
    }
}

fn write_artifact(root: &Path, rel: &str, data: &[u8]) -> Result<(), ToolError> {
    if let Some(parent) = Path::new(rel).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(root.join(parent))
                .map_err(|e| terr("io", format!("建目录失败 {}：{}", parent.display(), e)))?;
        }
    }
    let path = fsutil::safe_new_path(root, rel)?;
    fs::write(&path, data).map_err(|e| terr("io", format!("写 {} 失败：{}", rel, e)))
}

fn rel_of(out: &str, name: &str) -> String {
    format!("{}/{}", out, name)
}

fn out_path(root: &Path, out: &str) -> PathBuf {
    root.join(out)
}

/* ------------------------------ pcb.sch ------------------------------ */

/// `pcb.sch`：输入一句话规格，产出 BOM / 网表 / 原理图（svg+json）/ ERC（写类，走审批）。
pub fn pcb_sch(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let out = clean_out(arg_or(args, "out", "pcb"));
    let board = arg_or(args, "board", "charge-1s");
    let spec = arg(args, "spec").unwrap_or("");
    let params = parse_spec(spec, board)?;
    let d = build_design(params);
    let erc = erc_json(&d);
    let ok = erc.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);

    write_artifact(root, &rel_of(&out, "bom.csv"), bom_csv(&d).as_bytes())?;
    write_artifact(root, &rel_of(&out, "netlist.json"), netlist_json(&d).to_pretty().as_bytes())?;
    write_artifact(
        root,
        &rel_of(&out, "schematic.json"),
        schematic_json(&d).to_pretty().as_bytes(),
    )?;
    write_artifact(root, &rel_of(&out, "schematic.svg"), schematic_svg(&d).as_bytes())?;
    write_artifact(root, &rel_of(&out, "erc.json"), erc.to_pretty().as_bytes())?;

    if !ok {
        let first = erc
            .get("errors")
            .and_then(|x| x.as_arr())
            .and_then(|a| a.first())
            .and_then(|x| x.as_str())
            .unwrap_or("未知错误");
        return Err(terr(
            "pcb",
            format!("ERC 未通过（详见 {}/erc.json）：{}", out, first),
        ));
    }

    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("board", Json::Str(d.params.board.clone()));
    o.set("out", Json::Str(out.clone()));
    o.set("parts", Json::Num(d.parts.len() as f64));
    o.set("pads", Json::Num(d.pads.len() as f64));
    o.set(
        "connected_pads",
        Json::Num(d.pads.iter().filter(|p| !p.net.is_empty()).count() as f64),
    );
    o.set("nets", Json::Num(NET_ORDER.len() as f64));
    o.set("ichg_ma", Json::Num(d.params.ichg_ma as f64));
    o.set("rprog", Json::Str(d.params.rprog.clone()));
    o.set(
        "files",
        Json::Arr(
            ["bom.csv", "netlist.json", "schematic.json", "schematic.svg", "erc.json"]
                .iter()
                .map(|f| Json::Str(rel_of(&out, f)))
                .collect(),
        ),
    );
    o.set("erc", erc);
    o.set(
        "warnings",
        Json::Arr(d.params.warnings.iter().map(|w| Json::Str(w.clone())).collect()),
    );
    Ok(o)
}

/* ------------------------------ pcb.route ------------------------------ */

/// `pcb.route`：读 netlist.json，做布局 + 两层 A* 布线，写 board.json 与 Gerber/钻孔（写类）。
pub fn pcb_route(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let out = clean_out(arg_or(args, "out", "pcb"));
    let netlist = fsutil::read_json(&out_path(root, &out).join("netlist.json")).map_err(|_| {
        terr(
            "pcb",
            format!("找不到 {}/netlist.json，先跑 pcb.sch 出网表", out),
        )
    })?;
    let board = netlist
        .get("board")
        .and_then(|x| x.as_str())
        .unwrap_or("charge-1s")
        .to_string();
    let spec = netlist.get("spec").and_then(|x| x.as_str()).unwrap_or("");
    let d = build_design(parse_spec(spec, &board)?);

    // 网表与几何必须对得上，否则说明产物被改过
    let file_nets: Vec<String> = netlist
        .get("nets")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|n| n.get("name").and_then(|x| x.as_str()).map(|s| s.to_string()))
        .collect();
    let want: Vec<String> = NET_ORDER.iter().map(|s| s.to_string()).collect();
    if file_nets != want {
        return Err(terr(
            "pcb",
            format!("netlist.json 的网络（{:?}）与当前设计（{:?}）不一致，请重跑 pcb.sch", file_nets, want),
        ));
    }

    let routing = route_design(&d);
    let boardj = board_json(&d, &routing);
    write_artifact(root, &rel_of(&out, "board.json"), boardj.to_pretty().as_bytes())?;
    if !routing.failed.is_empty() {
        let names: Vec<String> = routing.failed.iter().map(|f| f.net.to_string()).collect();
        return Err(terr(
            "pcb",
            format!(
                "布线未全通：{} 个网络失败（{}）；已写 {}/board.json 供检查，未生成 Gerber",
                routing.failed.len(),
                names.join(" / "),
                out
            ),
        ));
    }

    let (top, bottom, outline, drill) = gerbers(&d, &routing);
    write_artifact(root, &rel_of(&out, "gerber/top.gbr"), top.as_bytes())?;
    write_artifact(root, &rel_of(&out, "gerber/bottom.gbr"), bottom.as_bytes())?;
    write_artifact(root, &rel_of(&out, "gerber/outline.gbr"), outline.as_bytes())?;
    write_artifact(root, &rel_of(&out, "gerber/drill.drl"), drill.as_bytes())?;

    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("out", Json::Str(out.clone()));
    o.set("board", Json::Str(d.params.board.clone()));
    o.set("size_mm", Json::Str(format!("{}x{}", BOARD_W_MM, BOARD_H_MM)));
    o.set("layers", Json::Num(2.0));
    o.set("nets", Json::Num(NET_ORDER.len() as f64));
    o.set("routed_nets", Json::Num(NET_ORDER.len() as f64));
    o.set("segments", Json::Num(routing.segments as f64));
    o.set("vias", Json::Num(routing.vias.len() as f64));
    o.set(
        "trace_len_mm",
        Json::Num(((routing.length_mm * 10.0).round() / 10.0) as f64),
    );
    o.set(
        "files",
        Json::Arr(
            ["board.json", "gerber/top.gbr", "gerber/bottom.gbr", "gerber/outline.gbr", "gerber/drill.drl"]
                .iter()
                .map(|f| Json::Str(rel_of(&out, f)))
                .collect(),
        ),
    );
    Ok(o)
}

/* ------------------------------ 布线栅格与 A* ------------------------------ */

fn net_idx(net: &str) -> u16 {
    NET_ORDER
        .iter()
        .position(|n| *n == net)
        .map(|i| i as u16 + 1)
        .unwrap_or(u16::MAX)
}

fn cell_xy(i: usize, j: usize) -> (f32, f32) {
    ((i as f32 + 0.5) * GRID_MM, (j as f32 + 0.5) * GRID_MM)
}

/// 栅格中心落在矩形内的那些格子（焊盘占位用）。
fn cells_of_rect(cols: usize, rows: usize, x: f32, y: f32, w: f32, h: f32) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if cols == 0 || rows == 0 {
        return out;
    }
    let x0 = x - w / 2.0;
    let x1 = x + w / 2.0;
    let y0 = y - h / 2.0;
    let y1 = y + h / 2.0;
    let i0 = (x0 / GRID_MM).floor().max(0.0) as usize;
    let i1 = ((x1 / GRID_MM).floor().max(0.0) as usize).min(cols - 1);
    let j0 = (y0 / GRID_MM).floor().max(0.0) as usize;
    let j1 = ((y1 / GRID_MM).floor().max(0.0) as usize).min(rows - 1);
    for i in i0..=i1 {
        let cx = (i as f32 + 0.5) * GRID_MM;
        if cx <= x0 || cx >= x1 {
            continue;
        }
        for j in j0..=j1 {
            let cy = (j as f32 + 0.5) * GRID_MM;
            if cy <= y0 || cy >= y1 {
                continue;
            }
            out.push((i, j));
        }
    }
    out
}

struct Grid {
    cols: usize,
    rows: usize,
    /// 0 = 空闲；否则是占用它的网络下标（u16::MAX = NC 焊盘，谁也走不了）。
    owner: Vec<u16>,
    /// 0 = 任何网络都能走；否则只允许该网络（焊盘外扩一环，保证间距）。
    pass_for: Vec<u16>,
}

impl Grid {
    fn new(cols: usize, rows: usize) -> Grid {
        Grid {
            cols,
            rows,
            owner: vec![0; cols * rows * 2],
            pass_for: vec![0; cols * rows * 2],
        }
    }

    fn idx(&self, layer: usize, i: usize, j: usize) -> usize {
        (layer * self.rows + j) * self.cols + i
    }

    /// 边界只留 1 格（0.5mm），再留就贴板边了。
    fn passable(&self, layer: usize, i: usize, j: usize, net: u16) -> bool {
        if i == 0 || j == 0 || i + 1 >= self.cols || j + 1 >= self.rows {
            return false;
        }
        let k = self.idx(layer, i, j);
        let o = self.owner[k];
        if o != 0 && o != net {
            return false;
        }
        let p = self.pass_for[k];
        p == 0 || p == net
    }
}

fn nearest_cell(connected: &HashSet<(usize, usize, usize)>, from: (usize, usize)) -> (usize, usize) {
    let mut best = from;
    let mut best_d = usize::MAX;
    for (_, i, j) in connected {
        let d = i.abs_diff(from.0) + j.abs_diff(from.1);
        if d < best_d {
            best_d = d;
            best = (*i, *j);
        }
    }
    best
}

/// 两层 A*：同层四邻代价 1，换层（过孔）代价 6；找到任一同网已连栅格即停。
fn astar(
    grid: &Grid,
    net: u16,
    start: (usize, usize, usize),
    goals: &HashSet<(usize, usize, usize)>,
    target: (usize, usize),
) -> Option<Vec<(usize, usize, usize)>> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    let w = grid.cols;
    let encode = |l: usize, i: usize, j: usize| -> u32 { (l * grid.rows * w + j * w + i) as u32 };
    let decode = |n: u32| -> (usize, usize, usize) {
        let n = n as usize;
        let l = n / (grid.rows * w);
        let rest = n % (grid.rows * w);
        (l, rest % w, rest / w)
    };
    let h = |i: usize, j: usize| -> u32 {
        (i.abs_diff(target.0) + j.abs_diff(target.1)) as u32
    };

    let start_n = encode(start.0, start.1, start.2);
    let mut best: HashMap<u32, u32> = HashMap::new();
    let mut parent: HashMap<u32, u32> = HashMap::new();
    let mut heap: BinaryHeap<Reverse<(u32, u32, u32)>> = BinaryHeap::new();
    best.insert(start_n, 0);
    heap.push(Reverse((h(start.1, start.2), 0, start_n)));
    let mut expanded = 0usize;

    while let Some(Reverse((_, gc, cur))) = heap.pop() {
        if best.get(&cur).copied().unwrap_or(u32::MAX) < gc {
            continue;
        }
        let (l, i, j) = decode(cur);
        if goals.contains(&(l, i, j)) {
            let mut path = vec![cur];
            let mut c = cur;
            while let Some(p) = parent.get(&c) {
                path.push(*p);
                c = *p;
            }
            path.reverse();
            return Some(path.into_iter().map(decode).collect());
        }
        expanded += 1;
        if expanded > 400_000 {
            return None;
        }
        for (di, dj) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
            let ni = i as i32 + di;
            let nj = j as i32 + dj;
            if ni < 0 || nj < 0 {
                continue;
            }
            let (ni, nj) = (ni as usize, nj as usize);
            if !grid.passable(l, ni, nj, net) {
                continue;
            }
            let n = encode(l, ni, nj);
            let ng = gc + 1;
            if ng < best.get(&n).copied().unwrap_or(u32::MAX) {
                best.insert(n, ng);
                parent.insert(n, cur);
                heap.push(Reverse((ng + h(ni, nj), ng, n)));
            }
        }
        // 过孔：两层都得能走，避免把孔打在别家焊盘上
        let nl = 1 - l;
        if grid.passable(nl, i, j, net) && grid.passable(0, i, j, net) && grid.passable(1, i, j, net) {
            let n = encode(nl, i, j);
            let ng = gc + 6;
            if ng < best.get(&n).copied().unwrap_or(u32::MAX) {
                best.insert(n, ng);
                parent.insert(n, cur);
                heap.push(Reverse((ng + h(i, j), ng, n)));
            }
        }
    }
    None
}

/* ------------------------------ 布线结果 ------------------------------ */

struct Trace {
    net: &'static str,
    layer: u8,
    points: Vec<(f32, f32)>,
}

struct Via {
    net: &'static str,
    x: f32,
    y: f32,
}

struct Failure {
    net: &'static str,
    pad: &'static str,
    reason: String,
}

struct Routing {
    traces: Vec<Trace>,
    vias: Vec<Via>,
    cells: Vec<(&'static str, u8, usize, usize)>,
    failed: Vec<Failure>,
    segments: usize,
    length_mm: f32,
}

fn simplify(points: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::new();
    for p in points {
        if out.len() >= 2 {
            let a = out[out.len() - 2];
            let b = out[out.len() - 1];
            let straight_x = (a.0 - b.0).abs() < 0.001 && (b.0 - p.0).abs() < 0.001;
            let straight_y = (a.1 - b.1).abs() < 0.001 && (b.1 - p.1).abs() < 0.001;
            if straight_x || straight_y {
                out.pop();
            }
        }
        if let Some(q) = out.last() {
            if (q.0 - p.0).abs() < 0.001 && (q.1 - p.1).abs() < 0.001 {
                continue;
            }
        }
        out.push(p);
    }
    out
}

fn push_trace(routing: &mut Routing, net: &'static str, layer: u8, raw: Vec<(f32, f32)>) {
    let points = simplify(raw);
    if points.len() < 2 {
        return;
    }
    routing.segments += points.len() - 1;
    for w in points.windows(2) {
        routing.length_mm += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
    }
    routing.traces.push(Trace { net, layer, points });
}

fn path_to_traces(routing: &mut Routing, net: &'static str, path: &[(usize, usize, usize)]) {
    let mut run: Vec<(f32, f32)> = Vec::new();
    let mut layer = path[0].0;
    for &(l, i, j) in path {
        let (x, y) = cell_xy(i, j);
        if l != layer {
            if !run.is_empty() {
                let done = std::mem::take(&mut run);
                push_trace(routing, net, layer as u8, done);
            }
            routing.vias.push(Via { net, x, y });
            layer = l;
        }
        let dup = run
            .last()
            .map(|q| (q.0 - x).abs() < 0.001 && (q.1 - y).abs() < 0.001)
            .unwrap_or(false);
        if !dup {
            run.push((x, y));
        }
    }
    if !run.is_empty() {
        push_trace(routing, net, layer as u8, run);
    }
}

/// 两层迷宫布线：按焊盘数从小到大布，失败如实记录（不假装布通）。
fn route_design(d: &Design) -> Routing {
    let cols = (BOARD_W_MM / GRID_MM).round() as usize;
    let rows = (BOARD_H_MM / GRID_MM).round() as usize;
    let mut grid = Grid::new(cols, rows);
    let mut pad_cells: HashMap<&'static str, Vec<(usize, usize)>> = HashMap::new();

    for p in &d.pads {
        let cells = cells_of_rect(cols, rows, p.x, p.y, p.w, p.h);
        let own = if p.net.is_empty() { u16::MAX } else { net_idx(p.net) };
        for (i, j) in &cells {
            for l in 0..2 {
                let k = grid.idx(l, *i, *j);
                grid.owner[k] = own;
            }
        }
        pad_cells.insert(p.pad, cells);
    }
    // 焊盘外扩一环：只允许本网络通过，保证 0.2mm 间距
    for p in &d.pads {
        let own = if p.net.is_empty() { u16::MAX } else { net_idx(p.net) };
        let mut ring: HashSet<(usize, usize)> = HashSet::new();
        for (i, j) in &pad_cells[p.pad] {
            for di in -1i32..=1 {
                for dj in -1i32..=1 {
                    let ni = *i as i32 + di;
                    let nj = *j as i32 + dj;
                    if ni <= 0 || nj <= 0 || ni + 1 >= cols as i32 || nj + 1 >= rows as i32 {
                        continue;
                    }
                    ring.insert((ni as usize, nj as usize));
                }
            }
        }
        for (i, j) in ring {
            for l in 0..2 {
                let k = grid.idx(l, i, j);
                if grid.owner[k] != 0 {
                    continue;
                }
                let cur = grid.pass_for[k];
                if cur == 0 {
                    grid.pass_for[k] = own;
                } else if cur != own {
                    grid.pass_for[k] = u16::MAX;
                }
            }
        }
    }

    let mut routing = Routing {
        traces: Vec::new(),
        vias: Vec::new(),
        cells: Vec::new(),
        failed: Vec::new(),
        segments: 0,
        length_mm: 0.0,
    };
    let mut nets: Vec<&'static str> = NET_ORDER.to_vec();
    nets.sort_by_key(|n| net_pad_count(d, n));

    for net in nets {
        let pads = pads_of(d, net);
        let nidx = net_idx(net);
        let mut connected: HashSet<(usize, usize, usize)> = HashSet::new();
        if let Some(first) = pads.first() {
            for (i, j) in &pad_cells[first.pad] {
                connected.insert((0, *i, *j));
            }
        }
        for pad in pads.iter().skip(1) {
            let start_cells = match pad_cells.get(pad.pad) {
                Some(c) if !c.is_empty() => c.clone(),
                _ => {
                    routing.failed.push(Failure {
                        net,
                        pad: pad.pad,
                        reason: "焊盘太小，栅格上没有可用单元".into(),
                    });
                    continue;
                }
            };
            if start_cells.iter().any(|(i, j)| connected.contains(&(0, *i, *j))) {
                for (i, j) in &start_cells {
                    connected.insert((0, *i, *j));
                }
                continue;
            }
            let target = nearest_cell(&connected, start_cells[0]);
            let mut path: Option<Vec<(usize, usize, usize)>> = None;
            for (i, j) in &start_cells {
                if let Some(p) = astar(&grid, nidx, (0, *i, *j), &connected, target) {
                    path = Some(p);
                    break;
                }
            }
            match path {
                Some(p) => {
                    for &(l, i, j) in &p {
                        let k = grid.idx(l, i, j);
                        grid.owner[k] = nidx;
                        connected.insert((l, i, j));
                    }
                    // 同一焊盘的其余栅格也视为已连（物理上就是一块铜）
                    for (i, j) in &start_cells {
                        connected.insert((0, *i, *j));
                    }
                    path_to_traces(&mut routing, net, &p);
                }
                None => routing.failed.push(Failure {
                    net,
                    pad: pad.pad,
                    reason: format!(
                        "从 {} 找不到通到本网络已连区域的路（已连 {} 格）",
                        pad.pad,
                        connected.len()
                    ),
                }),
            }
        }
        for (l, i, j) in &connected {
            routing.cells.push((net, *l as u8, *i, *j));
        }
    }
    routing
}

/* ------------------------------ board.json ------------------------------ */

fn layer_name(layer: u8) -> &'static str {
    if layer == 0 {
        "top"
    } else {
        "bottom"
    }
}

fn board_json(d: &Design, r: &Routing) -> Json {
    let mut placements: Vec<Json> = Vec::new();
    for p in &d.parts {
        let mut o = Json::obj();
        o.set("ref", Json::Str(p.refer.into()));
        o.set("value", Json::Str(p.value.clone()));
        o.set("package", Json::Str(p.package.into()));
        o.set("x_mm", Json::Num(p.x as f64));
        o.set("y_mm", Json::Num(p.y as f64));
        o.set("w_mm", Json::Num(p.w as f64));
        o.set("h_mm", Json::Num(p.h as f64));
        o.set("layer", Json::Str("top".into()));
        placements.push(o);
    }
    let pads: Vec<Json> = d
        .pads
        .iter()
        .map(|p| {
            let mut o = Json::obj();
            o.set("id", Json::Str(p.pad.into()));
            o.set("ref", Json::Str(p.pad.split('.').next().unwrap_or("").into()));
            o.set("net", Json::Str(p.net.into()));
            o.set("x_mm", Json::Num(p.x as f64));
            o.set("y_mm", Json::Num(p.y as f64));
            o.set("w_mm", Json::Num(p.w as f64));
            o.set("h_mm", Json::Num(p.h as f64));
            o.set("layer", Json::Str("top".into()));
            if p.net.is_empty() {
                o.set("nc_reason", Json::Str(p.nc_reason.into()));
            }
            o
        })
        .collect();
    let traces: Vec<Json> = r
        .traces
        .iter()
        .map(|t| {
            let mut o = Json::obj();
            o.set("net", Json::Str(t.net.into()));
            o.set("layer", Json::Str(layer_name(t.layer).into()));
            o.set("width_mm", Json::Num(TRACE_MM as f64));
            o.set(
                "points",
                Json::Arr(
                    t.points
                        .iter()
                        .map(|(x, y)| Json::Arr(vec![Json::Num(*x as f64), Json::Num(*y as f64)]))
                        .collect(),
                ),
            );
            o
        })
        .collect();
    let vias: Vec<Json> = r
        .vias
        .iter()
        .map(|v| {
            let mut o = Json::obj();
            o.set("net", Json::Str(v.net.into()));
            o.set("x_mm", Json::Num(v.x as f64));
            o.set("y_mm", Json::Num(v.y as f64));
            o.set("d_mm", Json::Num(VIA_D_MM as f64));
            o.set("drill_mm", Json::Num(VIA_DRILL_MM as f64));
            o
        })
        .collect();
    let cells: Vec<Json> = r
        .cells
        .iter()
        .map(|(net, layer, i, j)| {
            let mut o = Json::obj();
            o.set("net", Json::Str((*net).into()));
            o.set("layer", Json::Str(layer_name(*layer).into()));
            o.set("i", Json::Num(*i as f64));
            o.set("j", Json::Num(*j as f64));
            o
        })
        .collect();
    let failed: Vec<Json> = r
        .failed
        .iter()
        .map(|f| {
            let mut o = Json::obj();
            o.set("net", Json::Str(f.net.into()));
            o.set("pad", Json::Str(f.pad.into()));
            o.set("reason", Json::Str(f.reason.clone()));
            o
        })
        .collect();

    let mut board = Json::obj();
    board.set("name", Json::Str(d.params.board.clone()));
    board.set("width_mm", Json::Num(BOARD_W_MM as f64));
    board.set("height_mm", Json::Num(BOARD_H_MM as f64));
    board.set("layers", Json::Num(2.0));
    board.set("grid_mm", Json::Num(GRID_MM as f64));
    board.set("trace_width_mm", Json::Num(TRACE_MM as f64));
    board.set("clearance_mm", Json::Num(CLEARANCE_MM as f64));
    board.set("via_d_mm", Json::Num(VIA_D_MM as f64));
    board.set("via_drill_mm", Json::Num(VIA_DRILL_MM as f64));
    board.set("edge_margin_mm", Json::Num(EDGE_MARGIN_MM as f64));

    let mut stats = Json::obj();
    stats.set("nets", Json::Num(NET_ORDER.len() as f64));
    stats.set(
        "routed",
        Json::Num((NET_ORDER.len() - r.failed.len()) as f64),
    );
    stats.set("segments", Json::Num(r.segments as f64));
    stats.set("vias", Json::Num(r.vias.len() as f64));
    stats.set(
        "trace_len_mm",
        Json::Num(((r.length_mm * 10.0).round() / 10.0) as f64),
    );
    stats.set("failed", Json::Arr(failed));

    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng/pcb-board@1".into()));
    out.set("board", board);
    out.set("placements", Json::Arr(placements));
    out.set("pads", Json::Arr(pads));
    out.set("traces", Json::Arr(traces));
    out.set("vias", Json::Arr(vias));
    out.set("route_cells", Json::Arr(cells));
    out.set("stats", stats);
    out
}

/* ------------------------------ Gerber / Excellon ------------------------------ */

fn gco(v: f32) -> i64 {
    (v * 1_000_000.0).round() as i64
}

/// RS-274X 的孔径表：同一个描述只定义一次，编号从 D10 起。
#[derive(Default)]
struct Apertures {
    list: Vec<(String, u32)>,
}

impl Apertures {
    fn code(&mut self, desc: String) -> u32 {
        if let Some((_, c)) = self.list.iter().find(|(d, _)| *d == desc) {
            return *c;
        }
        let c = 10 + self.list.len() as u32;
        self.list.push((desc, c));
        c
    }

    fn header(&self) -> String {
        let mut s = String::from("%FSLAX46Y46*%\n%MOMM*%\n%LPD*%\n");
        for (desc, code) in &self.list {
            s.push_str(&format!("%ADD{}{}*%\n", code, desc));
        }
        s.push_str("G01*\n");
        s
    }
}

fn gerber_layer(r: &Routing, layer: u8) -> String {
    let mut ap = Apertures::default();
    let trace_code = ap.code(format!("C,{:.6}", TRACE_MM));
    let via_code = ap.code(format!("C,{:.6}", VIA_D_MM));
    let mirror = |x: f32| if layer == 0 { x } else { BOARD_W_MM - x };

    let mut s = ap.header();
    for v in &r.vias {
        s.push_str(&format!("D{}*\n", via_code));
        s.push_str(&format!("X{}Y{}D03*\n", gco(mirror(v.x)), gco(v.y)));
    }
    for t in r.traces.iter().filter(|t| t.layer == layer) {
        if t.points.len() < 2 {
            continue;
        }
        s.push_str(&format!("D{}*\n", trace_code));
        let (x0, y0) = t.points[0];
        s.push_str(&format!("X{}Y{}D02*\n", gco(mirror(x0)), gco(y0)));
        for (x, y) in t.points.iter().skip(1) {
            s.push_str(&format!("X{}Y{}D01*\n", gco(mirror(*x)), gco(*y)));
        }
    }
    s.push_str("M02*\n");
    s
}

fn gerber_top(d: &Design, r: &Routing) -> String {
    let mut ap = Apertures::default();
    let trace_code = ap.code(format!("C,{:.6}", TRACE_MM));
    let via_code = ap.code(format!("C,{:.6}", VIA_D_MM));
    let mut pad_codes: Vec<(u32, f32, f32)> = Vec::new();
    for p in &d.pads {
        let code = ap.code(format!("R,{:.6}X{:.6}", p.w, p.h));
        pad_codes.push((code, p.x, p.y));
    }
    let mut s = ap.header();
    for (code, x, y) in pad_codes {
        s.push_str(&format!("D{}*\n", code));
        s.push_str(&format!("X{}Y{}D03*\n", gco(x), gco(y)));
    }
    for v in &r.vias {
        s.push_str(&format!("D{}*\n", via_code));
        s.push_str(&format!("X{}Y{}D03*\n", gco(v.x), gco(v.y)));
    }
    for t in r.traces.iter().filter(|t| t.layer == 0) {
        if t.points.len() < 2 {
            continue;
        }
        s.push_str(&format!("D{}*\n", trace_code));
        let (x0, y0) = t.points[0];
        s.push_str(&format!("X{}Y{}D02*\n", gco(x0), gco(y0)));
        for (x, y) in t.points.iter().skip(1) {
            s.push_str(&format!("X{}Y{}D01*\n", gco(*x), gco(*y)));
        }
    }
    s.push_str("M02*\n");
    s
}

fn gerber_outline() -> String {
    let mut s = String::from("%FSLAX46Y46*%\n%MOMM*%\n%LPD*%\n%ADD10C,0.150000*%\nG01*\nD10*\n");
    let corners = [
        (0.0f32, 0.0f32),
        (BOARD_W_MM, 0.0),
        (BOARD_W_MM, BOARD_H_MM),
        (0.0, BOARD_H_MM),
        (0.0, 0.0),
    ];
    for (i, (x, y)) in corners.iter().enumerate() {
        s.push_str(&format!(
            "X{}Y{}D0{}*\n",
            gco(*x),
            gco(*y),
            if i == 0 { 2 } else { 1 }
        ));
    }
    s.push_str("M02*\n");
    s
}

fn excellon(r: &Routing) -> String {
    let mut s = String::from("M48\n;yuheng pcb router\nFMAT,2\nMETRIC\n");
    s.push_str(&format!("T1C{:.3}\n", VIA_DRILL_MM));
    s.push_str("%\nG90\nG05\nT1\n");
    for v in &r.vias {
        s.push_str(&format!("X{:.3}Y{:.3}\n", v.x, v.y));
    }
    s.push_str("M30\n");
    s
}

fn gerbers(d: &Design, r: &Routing) -> (String, String, String, String) {
    (gerber_top(d, r), gerber_layer(r, 1), gerber_outline(), excellon(r))
}

/* ------------------------------ DFM ------------------------------ */

fn num_of(v: Option<&Json>, default: f64) -> f64 {
    v.and_then(|x| x.as_f64()).unwrap_or(default)
}

fn str_of<'a>(v: Option<&'a Json>, default: &'a str) -> &'a str {
    v.and_then(|x| x.as_str()).unwrap_or(default)
}

struct PadGeo {
    id: String,
    net: String,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

struct TraceGeo {
    net: String,
    layer: String,
    width: f32,
    points: Vec<(f32, f32)>,
}

fn point_rect_dist(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32) -> f32 {
    let dx = ((px - x).abs() - w / 2.0).max(0.0);
    let dy = ((py - y).abs() - h / 2.0).max(0.0);
    (dx * dx + dy * dy).sqrt()
}

fn rect_gap(a: &PadGeo, b: &PadGeo) -> f32 {
    let dx = ((a.x - b.x).abs() - (a.w + b.w) / 2.0).max(0.0);
    let dy = ((a.y - b.y).abs() - (a.h + b.h) / 2.0).max(0.0);
    (dx * dx + dy * dy).sqrt()
}

/// DFM 检查：从 board.json 复算，不改文件（`pcb.dfm` 是只读工具）。
pub fn dfm_json(board: &Json) -> Json {
    let b = board.get("board");
    let width = num_of(b.and_then(|x| x.get("width_mm")), BOARD_W_MM as f64) as f32;
    let height = num_of(b.and_then(|x| x.get("height_mm")), BOARD_H_MM as f64) as f32;
    let grid_mm = num_of(b.and_then(|x| x.get("grid_mm")), GRID_MM as f64) as f32;
    let clearance = num_of(b.and_then(|x| x.get("clearance_mm")), CLEARANCE_MM as f64) as f32;
    let edge_min = num_of(b.and_then(|x| x.get("edge_margin_mm")), EDGE_MARGIN_MM as f64) as f32;
    let via_d = num_of(b.and_then(|x| x.get("via_d_mm")), VIA_D_MM as f64) as f32;
    let via_drill = num_of(b.and_then(|x| x.get("via_drill_mm")), VIA_DRILL_MM as f64) as f32;

    let pads: Vec<PadGeo> = board
        .get("pads")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|p| PadGeo {
            id: str_of(p.get("id"), "").to_string(),
            net: str_of(p.get("net"), "").to_string(),
            x: num_of(p.get("x_mm"), 0.0) as f32,
            y: num_of(p.get("y_mm"), 0.0) as f32,
            w: num_of(p.get("w_mm"), 0.0) as f32,
            h: num_of(p.get("h_mm"), 0.0) as f32,
        })
        .collect();
    let traces: Vec<TraceGeo> = board
        .get("traces")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|t| {
            let points = t
                .get("points")
                .and_then(|x| x.as_arr())
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|p| match p {
                    Json::Arr(v) if v.len() == 2 => Some((
                        v[0].as_f64().unwrap_or(0.0) as f32,
                        v[1].as_f64().unwrap_or(0.0) as f32,
                    )),
                    _ => None,
                })
                .collect();
            TraceGeo {
                net: str_of(t.get("net"), "").to_string(),
                layer: str_of(t.get("layer"), "top").to_string(),
                width: num_of(t.get("width_mm"), TRACE_MM as f64) as f32,
                points,
            }
        })
        .collect();
    let cells: Vec<(String, String, usize, usize)> = board
        .get("route_cells")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| {
            (
                str_of(c.get("net"), "").to_string(),
                str_of(c.get("layer"), "top").to_string(),
                num_of(c.get("i"), 0.0) as usize,
                num_of(c.get("j"), 0.0) as usize,
            )
        })
        .collect();
    let failed = board
        .get("stats")
        .and_then(|s| s.get("failed"))
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();

    let mut rules: Vec<Json> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut add = |id: &str, ok: bool, detail: String, errors: &mut Vec<String>| {
        let mut o = Json::obj();
        o.set("id", Json::Str(id.into()));
        o.set("ok", Json::Bool(ok));
        o.set("detail", Json::Str(detail.clone()));
        rules.push(o);
        if !ok {
            errors.push(format!("{}: {}", id, detail));
        }
    };

    // 1 · 最小线宽
    let min_w = traces
        .iter()
        .map(|t| t.width)
        .fold(f32::MAX, f32::min);
    let min_w = if traces.is_empty() { 0.0 } else { min_w };
    add(
        "dfm.trace_width",
        min_w >= 0.15,
        format!("最小线宽 {:.3}mm（下限 0.150）", min_w),
        &mut errors,
    );

    // 2 · 焊盘间距（不同网络）
    let mut min_pad_gap = f32::MAX;
    for i in 0..pads.len() {
        for j in (i + 1)..pads.len() {
            if pads[i].net == pads[j].net || pads[i].net.is_empty() || pads[j].net.is_empty() {
                continue;
            }
            min_pad_gap = min_pad_gap.min(rect_gap(&pads[i], &pads[j]));
        }
    }
    let min_pad_gap = if min_pad_gap == f32::MAX { 99.0 } else { min_pad_gap };
    add(
        "dfm.pad_spacing",
        min_pad_gap + 1e-3 >= clearance,
        format!("最小焊盘间距 {:.3}mm（下限 {:.3}）", min_pad_gap, clearance),
        &mut errors,
    );

    // 3 · 走线与别家焊盘/走线的间距（同层）
    let mut min_gap = f32::MAX;
    for t in &traces {
        for (x, y) in &t.points {
            for p in &pads {
                if p.net == t.net || p.net.is_empty() || t.layer != "top" {
                    continue;
                }
                let d = point_rect_dist(*x, *y, p.x, p.y, p.w, p.h) - t.width / 2.0;
                min_gap = min_gap.min(d);
            }
        }
    }
    for i in 0..cells.len() {
        for j in (i + 1)..cells.len() {
            let (ref ni, ref li, ii, ji) = cells[i];
            let (ref nj, ref lj, ij, jj) = cells[j];
            if ni == nj || li != lj {
                continue;
            }
            let d = (((ii as f32 - ij as f32).powi(2) + (ji as f32 - jj as f32).powi(2)).sqrt())
                * grid_mm
                - TRACE_MM;
            min_gap = min_gap.min(d);
        }
    }
    let min_gap = if min_gap == f32::MAX { 99.0 } else { min_gap };
    add(
        "dfm.clearance",
        min_gap + 1e-3 >= clearance,
        format!("最小间距 {:.3}mm（下限 {:.3}）", min_gap, clearance),
        &mut errors,
    );

    // 4 · 板边距
    let mut min_edge = f32::MAX;
    for p in &pads {
        let d = (p.x - p.w / 2.0)
            .min(width - p.x - p.w / 2.0)
            .min(p.y - p.h / 2.0)
            .min(height - p.y - p.h / 2.0);
        min_edge = min_edge.min(d);
    }
    for t in &traces {
        for (x, y) in &t.points {
            let d = (*x - t.width / 2.0)
                .min(width - *x - t.width / 2.0)
                .min(*y - t.width / 2.0)
                .min(height - *y - t.width / 2.0);
            min_edge = min_edge.min(d);
        }
    }
    let min_edge = if min_edge == f32::MAX { 99.0 } else { min_edge };
    add(
        "dfm.edge_margin",
        min_edge + 1e-3 >= edge_min,
        format!("最小板边距 {:.3}mm（下限 {:.3}）", min_edge, edge_min),
        &mut errors,
    );

    // 5 · 钻孔与环宽
    let annular = (via_d - via_drill) / 2.0;
    let drill_ok = via_drill + 1e-3 >= 0.3 && annular + 1e-3 >= 0.13;
    add(
        "dfm.drill_ring",
        drill_ok,
        format!("过孔 Ø{:.2}/钻 Ø{:.2}，环宽 {:.3}mm（下限 0.130）", via_d, via_drill, annular),
        &mut errors,
    );

    // 6 · 连通性（route_cells 上做 BFS，含过孔换层）
    let mut by_net: HashMap<&str, HashSet<(usize, usize, u8)>> = HashMap::new();
    for (net, layer, i, j) in &cells {
        let l = if layer == "bottom" { 1u8 } else { 0u8 };
        by_net.entry(net.as_str()).or_default().insert((*i, *j, l));
    }
    let mut unconnected: Vec<String> = Vec::new();
    let mut nets: Vec<&str> = by_net.keys().copied().collect();
    nets.sort();
    for net in &nets {
        let set = match by_net.get(net) {
            Some(s) if !s.is_empty() => s,
            _ => {
                unconnected.push(format!("{}: 没有布线栅格", net));
                continue;
            }
        };
        let mut seen: HashSet<(usize, usize, u8)> = HashSet::new();
        let mut queue: Vec<(usize, usize, u8)> = vec![*set.iter().next().unwrap()];
        while let Some((i, j, l)) = queue.pop() {
            if !seen.insert((i, j, l)) {
                continue;
            }
            let push = |c: (usize, usize, u8), queue: &mut Vec<(usize, usize, u8)>| {
                if set.contains(&c) && !seen.contains(&c) {
                    queue.push(c);
                }
            };
            push((i + 1, j, l), &mut queue);
            push((i.saturating_sub(1), j, l), &mut queue);
            push((i, j + 1, l), &mut queue);
            push((i, j.saturating_sub(1), l), &mut queue);
            push((i, j, 1 - l), &mut queue);
        }
        for p in pads.iter().filter(|p| p.net == *net) {
            let cell = ((p.x / grid_mm) as usize, (p.y / grid_mm) as usize);
            let hit = (0u8..2).any(|l| seen.contains(&(cell.0, cell.1, l)));
            if !hit {
                unconnected.push(format!("{} 未连到 {} 的布线", p.id, net));
            }
        }
    }
    let conn_ok = unconnected.is_empty() && failed.is_empty() && !nets.is_empty();
    add(
        "dfm.connectivity",
        conn_ok,
        if conn_ok {
            format!("{} 个网络全部连通", nets.len())
        } else {
            format!(
                "未连通：{}，布线失败 {} 条",
                unconnected.join("；"),
                failed.len()
            )
        },
        &mut errors,
    );

    let mut summary = Json::obj();
    summary.set("min_trace_width_mm", Json::Num(min_w as f64));
    summary.set("min_pad_gap_mm", Json::Num(min_pad_gap as f64));
    summary.set("min_clearance_mm", Json::Num(min_gap as f64));
    summary.set("min_edge_mm", Json::Num(min_edge as f64));
    summary.set("min_drill_mm", Json::Num(via_drill as f64));
    summary.set("annular_ring_mm", Json::Num(annular as f64));
    summary.set("nets", Json::Num(nets.len() as f64));
    summary.set("unrouted", Json::Num(failed.len() as f64));

    let mut out = Json::obj();
    out.set("schema", Json::Str("yuheng/pcb-dfm@1".into()));
    out.set("board", Json::Str(str_of(b.and_then(|x| x.get("name")), "unknown").into()));
    out.set("ok", Json::Bool(errors.is_empty()));
    out.set("rules", Json::Arr(rules));
    out.set("errors", Json::Arr(errors.iter().map(|e| Json::Str(e.clone())).collect()));
    out.set("summary", summary);
    out
}

/// `pcb.dfm`：只读，返回 JSON，不写盘。
pub fn pcb_dfm(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let out = clean_out(arg_or(args, "out", "pcb"));
    let path = out_path(root, &out).join("board.json");
    let board = fsutil::read_json(&path).map_err(|_| {
        terr(
            "pcb",
            format!("找不到 {}/board.json，先跑 pcb.route 出布线与 Gerber", out),
        )
    })?;
    let mut dfm = dfm_json(&board);
    dfm.set("out", Json::Str(out));
    Ok(dfm)
}

/* ------------------------------ 制造包（store zip） ------------------------------ */

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for b in data {
        crc ^= *b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// 不压缩 zip（store）：时间戳固定 1980-01-01，同样输入永远出同样字节。
fn zip_store(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in files {
        let crc = crc32(data);
        let offset = out.len() as u32;
        push_u32(&mut out, 0x0403_4b50);
        push_u16(&mut out, 20);
        push_u16(&mut out, 0x0800);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0x0021);
        push_u32(&mut out, crc);
        push_u32(&mut out, data.len() as u32);
        push_u32(&mut out, data.len() as u32);
        push_u16(&mut out, name.len() as u16);
        push_u16(&mut out, 0);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        push_u32(&mut central, 0x0201_4b50);
        push_u16(&mut central, 20);
        push_u16(&mut central, 20);
        push_u16(&mut central, 0x0800);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0x0021);
        push_u32(&mut central, crc);
        push_u32(&mut central, data.len() as u32);
        push_u32(&mut central, data.len() as u32);
        push_u16(&mut central, name.len() as u16);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u32(&mut central, 0);
        push_u32(&mut central, offset);
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    push_u32(&mut out, 0x0605_4b50);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, files.len() as u16);
    push_u16(&mut out, files.len() as u16);
    push_u32(&mut out, cd_size);
    push_u32(&mut out, cd_offset);
    push_u16(&mut out, 0);
    out
}

const PACK_FILES: &[&str] = &[
    "bom.csv",
    "netlist.json",
    "schematic.json",
    "schematic.svg",
    "erc.json",
    "board.json",
    "gerber/top.gbr",
    "gerber/bottom.gbr",
    "gerber/outline.gbr",
    "gerber/drill.drl",
    "dfm.json",
];

/// `pcb.pack`：先复算 DFM（不过就拒绝打包），再打 store zip + manifest（sha256）。
pub fn pcb_pack(root: &Path, args: &HashMap<String, String>) -> Result<Json, ToolError> {
    let out = clean_out(arg_or(args, "out", "pcb"));
    let board = fsutil::read_json(&out_path(root, &out).join("board.json")).map_err(|_| {
        terr(
            "pcb",
            format!("找不到 {}/board.json，先跑 pcb.route 再打包", out),
        )
    })?;
    let dfm = dfm_json(&board);
    let dfm_ok = dfm.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
    write_artifact(root, &rel_of(&out, "dfm.json"), dfm.to_pretty().as_bytes())?;
    if !dfm_ok {
        let first = dfm
            .get("errors")
            .and_then(|x| x.as_arr())
            .and_then(|a| a.first())
            .and_then(|x| x.as_str())
            .unwrap_or("未知问题");
        return Err(terr(
            "pcb",
            format!("DFM 未通过，拒绝打制造包（详见 {}/dfm.json）：{}", out, first),
        ));
    }

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut missing: Vec<&str> = Vec::new();
    for name in PACK_FILES {
        let rel = rel_of(&out, name);
        match fs::read(root.join(&rel)) {
            Ok(bytes) => entries.push(((*name).to_string(), bytes)),
            Err(_) => missing.push(name),
        }
    }
    if !missing.is_empty() {
        return Err(terr(
            "pcb",
            format!("制造包缺文件：{}；先跑 pcb.sch / pcb.route", missing.join("、")),
        ));
    }

    let zip = zip_store(&entries);
    write_artifact(root, &rel_of(&out, "fab-package.zip"), &zip)?;

    let files: Vec<Json> = entries
        .iter()
        .map(|(name, bytes)| {
            let mut o = Json::obj();
            o.set("name", Json::Str(name.clone()));
            o.set("path", Json::Str(rel_of(&out, name)));
            o.set("bytes", Json::Num(bytes.len() as f64));
            o.set("sha256", Json::Str(sha256_hex(bytes)));
            o
        })
        .collect();
    let total: usize = entries.iter().map(|(_, b)| b.len()).sum();
    let mut manifest = Json::obj();
    manifest.set("schema", Json::Str("yuheng/pcb-manifest@1".into()));
    manifest.set("board", Json::Str(str_of(board.get("board").and_then(|x| x.get("name")), "unknown").into()));
    manifest.set("package", Json::Str(rel_of(&out, "fab-package.zip")));
    manifest.set("package_bytes", Json::Num(zip.len() as f64));
    manifest.set("package_sha256", Json::Str(sha256_hex(&zip)));
    manifest.set("file_count", Json::Num(entries.len() as f64));
    manifest.set("total_bytes", Json::Num(total as f64));
    manifest.set("files", Json::Arr(files));
    write_artifact(root, &rel_of(&out, "manifest.json"), manifest.to_pretty().as_bytes())?;

    let mut o = Json::obj();
    o.set("ok", Json::Bool(true));
    o.set("out", Json::Str(out.clone()));
    o.set("package", Json::Str(rel_of(&out, "fab-package.zip")));
    o.set("package_bytes", Json::Num(zip.len() as f64));
    o.set("file_count", Json::Num(entries.len() as f64));
    o.set("total_bytes", Json::Num(total as f64));
    o.set("manifest", Json::Str(rel_of(&out, "manifest.json")));
    o.set("dfm_ok", Json::Bool(true));
    o.set(
        "files",
        Json::Arr(entries.iter().map(|(n, _)| Json::Str(rel_of(&out, n))).collect()),
    );
    Ok(o)
}

/* ------------------------------ 单测 ------------------------------ */

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yuheng-pcb-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn amap(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn lib_query_finds_charger_parts() {
        let root = tmp_root("lib");
        let v = pcb_lib(&root, &amap(&[("query", "充电")])).unwrap();
        let keys: Vec<String> = v
            .get("parts")
            .and_then(|x| x.as_arr())
            .unwrap()
            .iter()
            .filter_map(|p| p.get("key").and_then(|x| x.as_str()).map(|s| s.to_string()))
            .collect();
        assert!(keys.contains(&"TP4056".to_string()), "keys={:?}", keys);

        let v = pcb_lib(&root, &amap(&[("category", "resistor")])).unwrap();
        assert_eq!(v.get("total").and_then(|x| x.as_f64()), Some(2.0));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn spec_rejects_boost_and_clamps_current() {
        let err = parse_spec("做个 5V 升压输出板", "b").unwrap_err();
        assert!(err.message.contains("线性充电"), "err={}", err.message);

        // 1200mA 超过 TP4056 散热上限，按 1A 处理；Rprog = 1200/1000 = 1.2k
        let p = parse_spec("TP4056 充电板，1200mA", "b").unwrap();
        assert_eq!(p.ichg_ma, 1000.0);
        assert_eq!(p.rprog, "1.2k");
        assert!(p.warnings.iter().any(|w| w.contains("1000mA")));

        // 500mA → 2.4k
        let p = parse_spec("500mA 充电", "b").unwrap();
        assert_eq!(p.rprog, "2.4k");
        assert!((p.ichg_ma - 500.0).abs() < 1.0);
    }

    #[test]
    fn netlist_is_self_consistent() {
        let d = build_design(parse_spec("TP4056 充放电板 1A", "charge-1s").unwrap());
        assert_eq!(d.parts.len(), 8);
        assert_eq!(d.pads.len(), 26);
        let connected = d.pads.iter().filter(|p| !p.net.is_empty()).count();
        assert_eq!(connected, 21);

        // 每个焊盘只属于一个网络；NC 必须写理由
        let mut seen: HashSet<&str> = HashSet::new();
        for p in &d.pads {
            assert!(seen.insert(p.pad), "焊盘 {} 重复", p.pad);
            if p.net.is_empty() {
                assert!(!p.nc_reason.trim().is_empty(), "{} 是 NC 却没有理由", p.pad);
            } else {
                assert!(NET_ORDER.contains(&p.net), "{} 指向未知网络 {}", p.pad, p.net);
            }
        }
        for net in NET_ORDER {
            assert!(net_pad_count(&d, net) >= 2, "{} 少于两个焊盘", net);
        }
        assert_eq!(net_pad_count(&d, "GND"), 8);

        let nl = netlist_json(&d);
        assert_eq!(nl.get("pad_count").and_then(|x| x.as_f64()), Some(26.0));
        assert_eq!(nl.get("nets").and_then(|x| x.as_arr()).unwrap().len(), 6);
        assert_eq!(
            nl.get("nc").and_then(|x| x.as_arr()).unwrap().len(),
            5,
            "J1.3–J1.6 与 U1.6 共 5 个 NC"
        );
        let erc = erc_json(&d);
        assert_eq!(erc.get("ok").and_then(|x| x.as_bool()), Some(true), "ERC 应通过");
    }

    #[test]
    fn schematic_writes_all_files() {
        let root = tmp_root("sch");
        let v = pcb_sch(&root, &amap(&[("spec", "TP4056 充电板，1A"), ("out", "pcb")])).unwrap();
        assert_eq!(v.get("ok").and_then(|x| x.as_bool()), Some(true));
        for f in ["bom.csv", "netlist.json", "schematic.json", "schematic.svg", "erc.json"] {
            let p = root.join("pcb").join(f);
            assert!(p.is_file(), "缺 {}", f);
            assert!(fs::metadata(&p).unwrap().len() > 0, "{} 为空", f);
        }
        let svg = fs::read_to_string(root.join("pcb").join("schematic.svg")).unwrap();
        assert!(svg.starts_with("<?xml"));
        assert!(svg.contains("<svg"));
        assert!(svg.contains("VBUS"));
        let bom = fs::read_to_string(root.join("pcb").join("bom.csv")).unwrap();
        assert!(bom.starts_with("ref,value,package,part,description"));
        assert!(bom.contains("TP4056"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn route_routes_every_net_and_emits_gerber() {
        let d = build_design(parse_spec("TP4056 充电板 1A", "charge-1s").unwrap());
        let r = route_design(&d);
        assert!(
            r.failed.is_empty(),
            "布线失败：{:?}",
            r.failed.iter().map(|f| format!("{} {}", f.net, f.reason)).collect::<Vec<_>>()
        );
        assert!(r.segments > 0);
        assert!(r.traces.iter().any(|t| t.layer == 0));
        // 每个网络都要有走线（GND 8 个焊盘，必须串起来）
        for net in NET_ORDER {
            assert!(r.traces.iter().any(|t| t.net == *net), "{} 没有走线", net);
        }

        let (top, bottom, outline, drill) = gerbers(&d, &r);
        for (name, g) in [("top", &top), ("bottom", &bottom), ("outline", &outline)] {
            assert!(g.starts_with("%FSLAX46Y46*%"), "{} 缺 Gerber 头", name);
            assert!(g.contains("%MOMM*%"));
            assert!(g.contains("M02*"), "{} 缺 M02 结束符", name);
        }
        assert!(top.contains("%ADD10C,0.250000*%"), "顶层应有 0.25 走线孔径");
        assert!(top.contains("D03*"), "顶层应有焊盘 flash");
        assert!(outline.contains("X30000000Y22000000D01*"), "板框应是 30x22");
        assert!(drill.starts_with("M48"));
        assert!(drill.contains("METRIC"));
        assert!(drill.contains("M30"));

        let board = board_json(&d, &r);
        assert_eq!(board.get("schema").and_then(|x| x.as_str()), Some("yuheng/pcb-board@1"));
        assert_eq!(
            board
                .get("stats")
                .and_then(|s| s.get("routed"))
                .and_then(|x| x.as_f64()),
            Some(6.0)
        );
    }

    #[test]
    fn dfm_passes_on_generated_board() {
        let d = build_design(parse_spec("TP4056 充电板 1A", "charge-1s").unwrap());
        let r = route_design(&d);
        let dfm = dfm_json(&board_json(&d, &r));
        let rules: Vec<String> = dfm
            .get("rules")
            .and_then(|x| x.as_arr())
            .unwrap()
            .iter()
            .map(|x| {
                format!(
                    "{}={} {}",
                    x.get("id").and_then(|y| y.as_str()).unwrap_or("?"),
                    x.get("ok").and_then(|y| y.as_bool()).unwrap_or(false),
                    x.get("detail").and_then(|y| y.as_str()).unwrap_or("")
                )
            })
            .collect();
        assert_eq!(
            dfm.get("ok").and_then(|x| x.as_bool()),
            Some(true),
            "DFM 应通过：{:?}",
            rules
        );
        let s = dfm.get("summary").unwrap();
        assert!(s.get("min_trace_width_mm").and_then(|x| x.as_f64()).unwrap() > 0.2);
        assert!(s.get("min_clearance_mm").and_then(|x| x.as_f64()).unwrap() >= 0.2);
        assert!(s.get("min_edge_mm").and_then(|x| x.as_f64()).unwrap() >= 0.3);
    }

    #[test]
    fn dfm_is_read_only_and_needs_board() {
        let root = tmp_root("dfm-missing");
        let err = pcb_dfm(&root, &amap(&[("out", "pcb")])).unwrap_err();
        assert!(err.message.contains("pcb.route"), "err={}", err.message);
        assert!(!root.join("pcb").exists(), "pcb.dfm 不该建目录");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pack_creates_readable_zip_and_manifest() {
        let root = tmp_root("pack");
        let args = amap(&[("spec", "TP4056 充电板 1A"), ("out", "pcb")]);
        pcb_sch(&root, &args).unwrap();
        pcb_route(&root, &args).unwrap();
        let v = pcb_pack(&root, &args).unwrap();
        assert_eq!(v.get("ok").and_then(|x| x.as_bool()), Some(true));
        let zip_path = root.join("pcb").join("fab-package.zip");
        let zip = fs::read(&zip_path).unwrap();
        assert!(zip.starts_with(b"PK\x03\x04"), "不是 zip");
        assert_eq!(&zip[zip.len() - 22..zip.len() - 18], b"PK\x05\x06", "缺 EOCD");
        let count = u16::from_le_bytes([zip[zip.len() - 12], zip[zip.len() - 11]]);
        assert_eq!(count as usize, PACK_FILES.len());
        let text = String::from_utf8_lossy(&zip);
        for name in ["bom.csv", "gerber/top.gbr", "gerber/drill.drl", "dfm.json"] {
            assert!(text.contains(name), "包里缺 {}", name);
        }

        let manifest = fsutil::read_json(&root.join("pcb").join("manifest.json")).unwrap();
        assert_eq!(
            manifest.get("package_sha256").and_then(|x| x.as_str()),
            Some(sha256_hex(&zip).as_str())
        );
        for f in manifest.get("files").and_then(|x| x.as_arr()).unwrap() {
            let rel = f.get("path").and_then(|x| x.as_str()).unwrap();
            let bytes = fs::read(root.join(rel)).unwrap();
            assert_eq!(
                f.get("sha256").and_then(|x| x.as_str()),
                Some(sha256_hex(&bytes).as_str()),
                "{} 摘要不符",
                rel
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn crc32_matches_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn clean_project_end_to_end() {
        let root = tmp_root("e2e");
        // 干净项目：只有这一句话，5 个工具按顺序跑
        let args = amap(&[("spec", "我想设计一块 PCB，充放电变压就行"), ("out", "pcb")]);
        pcb_sch(&root, &args).unwrap();
        pcb_route(&root, &args).unwrap();
        let dfm = pcb_dfm(&root, &amap(&[("out", "pcb")])).unwrap();
        assert_eq!(dfm.get("ok").and_then(|x| x.as_bool()), Some(true));
        let packed = pcb_pack(&root, &args).unwrap();
        assert_eq!(packed.get("file_count").and_then(|x| x.as_f64()), Some(11.0));

        let mut produced = 0;
        for f in PACK_FILES.iter().chain(["manifest.json", "fab-package.zip"].iter()) {
            let p = root.join("pcb").join(f);
            assert!(p.is_file(), "端到端缺 {}", f);
            produced += 1;
        }
        assert_eq!(produced, 13);
        let _ = fs::remove_dir_all(&root);
    }
}
